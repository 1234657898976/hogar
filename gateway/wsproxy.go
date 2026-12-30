package main

import (
	"crypto/tls"
	"io"
	"net"
	"net/http"
	"strings"
	"time"
)

// makeWSReverseProxy tunnels WebSocket Upgrade requests to external v4 servers
// (e.g. External Legacy Server 127.0.0.1:7777) so HTTPS browsers avoid Mixed Content.
func makeWSReverseProxy(targetAddr string, useTLS bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var upstream net.Conn
		var err error
		if useTLS {
			upstream, err = tls.DialWithDialer(&net.Dialer{Timeout: 8 * time.Second}, "tcp", targetAddr, &tls.Config{
				ServerName: strings.Split(targetAddr, ":")[0],
			})
		} else {
			upstream, err = net.DialTimeout("tcp", targetAddr, 8*time.Second)
		}
		if err != nil {
			http.Error(w, "upstream unavailable", http.StatusBadGateway)
			return
		}
		hj, ok := w.(http.Hijacker)
		if !ok {
			_ = upstream.Close()
			http.Error(w, "hijacking unsupported", http.StatusInternalServerError)
			return
		}
		downstream, _, err := hj.Hijack()
		if err != nil {
			_ = upstream.Close()
			return
		}

		// Forward HTTP upgrade request rewriting Host header
		r.Host = targetAddr
		r.URL.Path = "/"
		if err := r.Write(upstream); err != nil {
			_ = upstream.Close()
			_ = downstream.Close()
			return
		}

		go func() {
			defer upstream.Close()
			defer downstream.Close()
			_, _ = io.Copy(upstream, downstream)
		}()
		go func() {
			defer upstream.Close()
			defer downstream.Close()
			_, _ = io.Copy(downstream, upstream)
		}()
	}
}
