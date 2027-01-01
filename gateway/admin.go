package main

import (
	"bytes"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

type loginLimiter struct {
	mu       sync.Mutex
	failures map[string][]time.Time
}

const (
	maxLoginFailures = 5
	loginWindow      = 5 * time.Minute
)

func newLoginLimiter() *loginLimiter {
	return &loginLimiter{failures: make(map[string][]time.Time)}
}

func (l *loginLimiter) IsLocked(ip string) bool {
	now := time.Now()
	cutoff := now.Add(-loginWindow)
	l.mu.Lock()
	defer l.mu.Unlock()
	list := l.failures[ip]
	keep := list[:0]
	for _, t := range list {
		if t.After(cutoff) {
			keep = append(keep, t)
		}
	}
	if len(keep) == 0 {
		delete(l.failures, ip)
		return false
	}
	l.failures[ip] = keep
	return len(keep) >= maxLoginFailures
}

func (l *loginLimiter) RecordFailure(ip string) {
	now := time.Now()
	cutoff := now.Add(-loginWindow)
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.failures) > 1024 {
		for k, list := range l.failures {
			if len(list) == 0 || list[len(list)-1].Before(cutoff) {
				delete(l.failures, k)
			}
		}
	}
	list := l.failures[ip]
	keep := list[:0]
	for _, t := range list {
		if t.After(cutoff) {
			keep = append(keep, t)
		}
	}
	l.failures[ip] = append(keep, now)
}

func (l *loginLimiter) Clear(ip string) {
	l.mu.Lock()
	delete(l.failures, ip)
	l.mu.Unlock()
}

func setAdminSecHeaders(w http.ResponseWriter) {
	w.Header().Set("X-Frame-Options", "DENY")
	w.Header().Set("X-Content-Type-Options", "nosniff")
}

type AdminAuth struct {
	password   string
	signingKey []byte
}

func NewAdminAuth(password string) (*AdminAuth, error) {
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		return nil, err
	}
	return &AdminAuth{
		password:   password,
		signingKey: key,
	}, nil
}

func isLoopbackListen(addr string) bool {
	host, _, err := net.SplitHostPort(addr)
	if err != nil {
		host = addr
	}
	host = strings.Trim(strings.ToLower(host), "[]")
	if host == "127.0.0.1" || host == "localhost" || host == "::1" {
		return true
	}
	if ip := net.ParseIP(host); ip != nil && ip.IsLoopback() {
		return true
	}
	return false
}

func validateAdminSecurity(listenAddr, password string) error {
	if !isLoopbackListen(listenAddr) && strings.TrimSpace(password) == "" {
		return fmt.Errorf("refusing to bind %s with empty adminPassword in data/secrets.json", listenAddr)
	}
	return nil
}

func (a *AdminAuth) signSession(expUnix int64) string {
	payload := fmt.Sprintf("admin:%d", expUnix)
	mac := hmac.New(sha256.New, a.signingKey)
	mac.Write([]byte(payload))
	sig := hex.EncodeToString(mac.Sum(nil))
	return payload + "." + sig
}

func (a *AdminAuth) verifySession(token string) bool {
	parts := strings.SplitN(token, ".", 2)
	if len(parts) != 2 {
		return false
	}
	payload, sigHex := parts[0], parts[1]
	mac := hmac.New(sha256.New, a.signingKey)
	mac.Write([]byte(payload))
	expected := hex.EncodeToString(mac.Sum(nil))
	if subtle.ConstantTimeCompare([]byte(sigHex), []byte(expected)) != 1 {
		return false
	}
	var exp int64
	if _, err := fmt.Sscanf(payload, "admin:%d", &exp); err != nil {
		return false
	}
	return time.Now().Unix() < exp
}

func (a *AdminAuth) IsAuthorized(r *http.Request) bool {
	if auth := r.Header.Get("Authorization"); strings.HasPrefix(auth, "Bearer ") {
		tok := strings.TrimPrefix(auth, "Bearer ")
		if a.password != "" && subtle.ConstantTimeCompare([]byte(tok), []byte(a.password)) == 1 {
			return true
		}
		if a.verifySession(tok) {
			return true
		}
	}
	if c, err := r.Cookie("agar2_admin"); err == nil {
		if a.verifySession(c.Value) {
			return true
		}
	}
	return false
}

func (a *AdminAuth) CheckPassword(pw string) bool {
	if a.password == "" {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(pw), []byte(a.password)) == 1
}

var allowedConfigs = map[string]string{
	"world":    "world.json",
	"services": "services.json",
	"bots":     "bots/behavior.json",
	"backends": "backends.json",
	"client":   "client.json",
}

func stripUTF8BOM(raw []byte) []byte {
	return bytes.TrimPrefix(raw, []byte{0xEF, 0xBB, 0xBF})
}

func atomicWriteJSON(path string, raw []byte) error {
	raw = stripUTF8BOM(raw)
	var tmpCheck json.RawMessage
	if err := json.Unmarshal(raw, &tmpCheck); err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, raw, 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func registerAdminRoutes(mux *http.ServeMux, dataDir string, auth *AdminAuth, statsFn func() map[string]any, trustProxy bool, router *SimRouter, p2p *P2PManager) {
	limiter := newLoginLimiter()
	mux.HandleFunc("/admin/api/login", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if r.Method != http.MethodPost {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		ip := requestClientIP(r, trustProxy)
		if limiter.IsLocked(ip) {
			http.Error(w, "too many failed attempts", http.StatusTooManyRequests)
			return
		}
		var body struct {
			Password string `json:"password"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil {
			http.Error(w, "invalid json", http.StatusBadRequest)
			return
		}
		if !auth.CheckPassword(body.Password) {
			limiter.RecordFailure(ip)
			http.Error(w, "invalid password", http.StatusUnauthorized)
			return
		}
		limiter.Clear(ip)
		exp := time.Now().Add(24 * time.Hour).Unix()
		tok := auth.signSession(exp)
		isHTTPS := r.TLS != nil || strings.EqualFold(r.Header.Get("X-Forwarded-Proto"), "https")
		http.SetCookie(w, &http.Cookie{
			Name:     "agar2_admin",
			Value:    tok,
			Path:     "/",
			HttpOnly: true,
			Secure:   isHTTPS,
			SameSite: http.SameSiteLaxMode,
			MaxAge:   86400,
		})
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"ok": true})
	})

	mux.HandleFunc("/admin/api/logout", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		http.SetCookie(w, &http.Cookie{
			Name:     "agar2_admin",
			Value:    "",
			Path:     "/",
			HttpOnly: true,
			MaxAge:   -1,
		})
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"ok": true})
	})

	mux.HandleFunc("/admin/api/status", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if !auth.IsAuthorized(r) {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(statsFn())
	})

	mux.HandleFunc("/admin/api/config", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if !auth.IsAuthorized(r) {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		out := map[string]json.RawMessage{}
		for name, rel := range allowedConfigs {
			raw, err := os.ReadFile(filepath.Join(dataDir, rel))
			if err != nil {
				continue
			}
			raw = bytes.TrimSpace(stripUTF8BOM(raw))
			if !json.Valid(raw) {
				log.Printf("[admin] skipping invalid json config %s (%s)", name, rel)
				continue
			}
			out[name] = json.RawMessage(raw)
		}
		w.Header().Set("Content-Type", "application/json")
		if err := json.NewEncoder(w).Encode(out); err != nil {
			log.Printf("[admin] failed to encode config response: %v", err)
		}
	})

	mux.HandleFunc("/admin/api/config/", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if !auth.IsAuthorized(r) {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		if r.Method != http.MethodPut {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		name := strings.TrimPrefix(r.URL.Path, "/admin/api/config/")
		rel, ok := allowedConfigs[name]
		if !ok {
			http.Error(w, "unknown config", http.StatusNotFound)
			return
		}
		raw, err := io.ReadAll(io.LimitReader(r.Body, 1<<20))
		if err != nil {
			http.Error(w, "read error", http.StatusBadRequest)
			return
		}
		if err := atomicWriteJSON(filepath.Join(dataDir, rel), raw); err != nil {
			http.Error(w, "invalid json: "+err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"ok": true})
	})

	mux.HandleFunc("/admin/api/p2p", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if !auth.IsAuthorized(r) {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		if r.Method != http.MethodPost {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		var body struct {
			Enabled bool `json:"enabled"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil {
			http.Error(w, "invalid json", http.StatusBadRequest)
			return
		}
		if p2p != nil {
			p2p.SetEnabled(body.Enabled)
		}
		svcPath := filepath.Join(dataDir, "services.json")
		if raw, err := os.ReadFile(svcPath); err == nil {
			var m map[string]any
			if json.Unmarshal(raw, &m) == nil {
				m["p2pEnabled"] = body.Enabled
				if out, err := json.MarshalIndent(m, "", "  "); err == nil {
					_ = atomicWriteJSON(svcPath, out)
				}
			}
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"ok": true, "p2pEnabled": body.Enabled})
	})

	mux.HandleFunc("/admin/api/cluster/switch", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		if !auth.IsAuthorized(r) {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		if r.Method != http.MethodPost {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		var body struct {
			Target string `json:"target"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil {
			http.Error(w, "invalid json", http.StatusBadRequest)
			return
		}
		if router == nil {
			http.Error(w, "router unavailable", http.StatusServiceUnavailable)
			return
		}
		if err := router.SwitchActive(body.Target); err != nil {
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusConflict)
			_ = json.NewEncoder(w).Encode(map[string]any{"ok": false, "error": err.Error()})
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"ok": true, "activeSimNode": router.ActiveKey()})
	})

	if enableWorldReset {
		mux.HandleFunc("/admin/api/world/reset", func(w http.ResponseWriter, r *http.Request) {
			setAdminSecHeaders(w)
			if !auth.IsAuthorized(r) {
				http.Error(w, "unauthorized", http.StatusUnauthorized)
				return
			}
			if r.Method != http.MethodPost {
				http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
				return
			}
			if router == nil {
				http.Error(w, "router unavailable", http.StatusServiceUnavailable)
				return
			}
			if err := router.ResetWorld(); err != nil {
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(http.StatusConflict)
				_ = json.NewEncoder(w).Encode(map[string]any{"ok": false, "error": err.Error()})
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"ok": true})
		})

		mux.HandleFunc("/admin/api/cluster/secondary", func(w http.ResponseWriter, r *http.Request) {
			setAdminSecHeaders(w)
			if !auth.IsAuthorized(r) {
				http.Error(w, "unauthorized", http.StatusUnauthorized)
				return
			}
			if r.Method != http.MethodPost {
				http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
				return
			}
			var body struct {
				Addr string `json:"addr"`
			}
			if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&body); err != nil {
				http.Error(w, "invalid json", http.StatusBadRequest)
				return
			}
			if router == nil {
				http.Error(w, "router unavailable", http.StatusServiceUnavailable)
				return
			}
			addr := strings.TrimSpace(body.Addr)
			if err := router.SetSecondaryAddr(addr); err != nil {
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(http.StatusConflict)
				_ = json.NewEncoder(w).Encode(map[string]any{"ok": false, "error": err.Error()})
				return
			}
			svcPath := filepath.Join(dataDir, "services.json")
			if raw, err := os.ReadFile(svcPath); err == nil {
				raw = bytes.TrimPrefix(raw, []byte{0xEF, 0xBB, 0xBF})
				var m map[string]any
				if json.Unmarshal(raw, &m) == nil {
					m["simSecondaryIntlink"] = addr
					if out, err := json.MarshalIndent(m, "", "  "); err == nil {
						_ = atomicWriteJSON(svcPath, append(out, '\n'))
					}
				}
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"ok": true, "simSecondaryIntlink": addr})
		})
	}

	mux.HandleFunc("/root/admin.html", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = w.Write([]byte(adminHTML))
	})

	mux.HandleFunc("/root/stats.html", func(w http.ResponseWriter, r *http.Request) {
		setAdminSecHeaders(w)
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = w.Write([]byte(statsHTML))
	})
}
