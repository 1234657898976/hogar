package main

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

const (
	maxSkinURLLen  = 500
	maxProxyBytes  = 10 * 1024 * 1024
	maxRedirects   = 5
	proxyTimeout   = 15 * time.Second
	skinRatePerMin = 60
)

func isAllowedImageContentType(ct string) bool {
	ct = strings.ToLower(strings.TrimSpace(ct))
	if idx := strings.IndexByte(ct, ';'); idx >= 0 {
		ct = strings.TrimSpace(ct[:idx])
	}
	return strings.HasPrefix(ct, "image/")
}

func isBlockedIP(ip net.IP) bool {
	if ip == nil {
		return true
	}
	if v4 := ip.To4(); v4 != nil {
		a, b := v4[0], v4[1]
		if a == 0 || a == 10 || a == 127 || a >= 224 {
			return true
		}
		if a == 169 && b == 254 {
			return true
		}
		if a == 172 && b >= 16 && b <= 31 {
			return true
		}
		if a == 192 && b == 168 {
			return true
		}
		if a == 100 && b >= 64 && b <= 127 {
			return true // CGNAT 100.64.0.0/10
		}
		return false
	}
	if ip.IsLoopback() || ip.IsUnspecified() || ip.IsMulticast() || ip.IsLinkLocalUnicast() || ip.IsLinkLocalMulticast() || ip.IsPrivate() {
		return true
	}
	return false
}

func isBlockedHostLiteral(host string) bool {
	h := strings.ToLower(strings.Trim(strings.TrimSpace(host), "[]"))
	if h == "" || h == "localhost" || h == "ip6-localhost" || h == "ip6-loopback" || strings.HasSuffix(h, ".localhost") {
		return true
	}
	if strings.Contains(h, "metadata.google") || strings.Contains(h, "169.254.169.254") || strings.Contains(h, "metadata.aws") {
		return true
	}
	if ip := net.ParseIP(h); ip != nil {
		return isBlockedIP(ip)
	}
	return false
}

type skinRateLimiter struct {
	mu      sync.Mutex
	buckets map[string][]time.Time
}

func newSkinRateLimiter() *skinRateLimiter {
	return &skinRateLimiter{buckets: make(map[string][]time.Time)}
}

func (l *skinRateLimiter) Allow(ip string) bool {
	now := time.Now()
	cutoff := now.Add(-1 * time.Minute)
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.buckets) > 1024 {
		for k, b := range l.buckets {
			if len(b) == 0 || b[len(b)-1].Before(cutoff) {
				delete(l.buckets, k)
			}
		}
	}
	list := l.buckets[ip]
	keep := list[:0]
	for _, t := range list {
		if t.After(cutoff) {
			keep = append(keep, t)
		}
	}
	if len(keep) >= skinRatePerMin {
		l.buckets[ip] = keep
		return false
	}
	l.buckets[ip] = append(keep, now)
	return true
}

func resolveSafeIP(ctx context.Context, host string) (net.IP, error) {
	if isBlockedHostLiteral(host) {
		return nil, fmt.Errorf("host blocked")
	}
	h := strings.Trim(strings.TrimSpace(host), "[]")
	if ip := net.ParseIP(h); ip != nil {
		if isBlockedIP(ip) {
			return nil, fmt.Errorf("ip blocked")
		}
		return ip, nil
	}
	addrs, err := net.DefaultResolver.LookupIPAddr(ctx, h)
	if err != nil || len(addrs) == 0 {
		return nil, fmt.Errorf("dns lookup failed")
	}
	for _, a := range addrs {
		if isBlockedIP(a.IP) {
			return nil, fmt.Errorf("resolved ip blocked")
		}
	}
	return addrs[0].IP, nil
}

func requestClientIP(r *http.Request, trustProxy bool) string {
	if trustProxy {
		if cf := strings.TrimSpace(r.Header.Get("CF-Connecting-IP")); cf != "" {
			return cf
		}
		if xr := strings.TrimSpace(r.Header.Get("X-Real-IP")); xr != "" {
			return xr
		}
		if xff := r.Header.Get("X-Forwarded-For"); xff != "" {
			first := strings.TrimSpace(strings.SplitN(xff, ",", 2)[0])
			if first != "" {
				return first
			}
		}
	}
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		return r.RemoteAddr
	}
	return host
}

func makeSkinFetchHandler(trustProxy bool) http.HandlerFunc {
	limiter := newSkinRateLimiter()
	return func(w http.ResponseWriter, r *http.Request) {
		if !limiter.Allow(requestClientIP(r, trustProxy)) {
			http.Error(w, "rate limited", http.StatusTooManyRequests)
			return
		}
		target := r.URL.Query().Get("url")
		if target == "" {
			http.Error(w, "missing url", http.StatusBadRequest)
			return
		}
		if len(target) > maxSkinURLLen {
			http.Error(w, "url too long", http.StatusBadRequest)
			return
		}
		fetchSafeSkin(w, r.Context(), target, 0)
	}
}

func fetchSafeSkin(w http.ResponseWriter, parentCtx context.Context, target string, depth int) {
	if depth > maxRedirects {
		http.Error(w, "too many redirects", http.StatusBadGateway)
		return
	}
	u, err := url.Parse(target)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") {
		http.Error(w, "invalid url", http.StatusBadRequest)
		return
	}
	ctx, cancel := context.WithTimeout(parentCtx, proxyTimeout)
	defer cancel()

	safeIP, err := resolveSafeIP(ctx, u.Hostname())
	if err != nil {
		http.Error(w, err.Error(), http.StatusForbidden)
		return
	}

	port := u.Port()
	if port == "" {
		if u.Scheme == "https" {
			port = "443"
		} else {
			port = "80"
		}
	}
	dialAddr := net.JoinHostPort(safeIP.String(), port)

	dialer := &net.Dialer{Timeout: 8 * time.Second}
	tr := &http.Transport{
		DialContext: func(c context.Context, network, _ string) (net.Conn, error) {
			// Pin connection to the DNS-validated IP to prevent DNS rebinding
			return dialer.DialContext(c, network, dialAddr)
		},
	}
	client := &http.Client{
		Transport: tr,
		Timeout:   proxyTimeout,
		CheckRedirect: func(req *http.Request, via []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		http.Error(w, "bad request", http.StatusBadRequest)
		return
	}
	req.Header.Set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0.0.0 Safari/537.36")
	req.Header.Set("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8")

	resp, err := client.Do(req)
	if err != nil {
		http.Error(w, "upstream error", http.StatusBadGateway)
		return
	}
	defer resp.Body.Close()

	if resp.StatusCode >= 300 && resp.StatusCode < 400 {
		loc := resp.Header.Get("Location")
		if loc == "" {
			http.Error(w, "bad redirect", http.StatusBadGateway)
			return
		}
		next, err := u.Parse(loc)
		if err != nil || len(next.String()) > maxSkinURLLen {
			http.Error(w, "invalid redirect url", http.StatusBadRequest)
			return
		}
		fetchSafeSkin(w, parentCtx, next.String(), depth+1)
		return
	}
	if resp.StatusCode != http.StatusOK {
		http.Error(w, fmt.Sprintf("upstream %d", resp.StatusCode), http.StatusBadGateway)
		return
	}

	ct := resp.Header.Get("Content-Type")
	if !isAllowedImageContentType(ct) {
		http.Error(w, "unsupported media type", http.StatusUnsupportedMediaType)
		return
	}
	w.Header().Set("Content-Type", ct)
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Access-Control-Allow-Origin", "*")
	w.Header().Set("Cache-Control", "public, max-age=300")
	_, _ = io.Copy(w, io.LimitReader(resp.Body, maxProxyBytes))
}
