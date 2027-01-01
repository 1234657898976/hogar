package main

import (
	"bytes"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestSSRFBlocksPrivateAndMetadataIPs(t *testing.T) {
	blocked := []string{
		"127.0.0.1",
		"10.0.0.1",
		"172.16.5.4",
		"192.168.1.1",
		"100.64.0.1",
		"169.254.169.254",
		"0.0.0.0",
		"::1",
		"fc00::1",
		"fe80::1",
		"::ffff:127.0.0.1",
	}
	for _, s := range blocked {
		ip := net.ParseIP(s)
		if !isBlockedIP(ip) {
			t.Errorf("expected IP %s to be blocked", s)
		}
	}
	allowed := []string{"8.8.8.8", "1.1.1.1", "93.184.216.34"}
	for _, s := range allowed {
		ip := net.ParseIP(s)
		if isBlockedIP(ip) {
			t.Errorf("expected IP %s to be allowed", s)
		}
	}
	if !isBlockedHostLiteral("localhost") || !isBlockedHostLiteral("metadata.google.internal") {
		t.Errorf("expected localhost/metadata hosts to be blocked")
	}
}

func TestAdminSecurityAndAuthFlow(t *testing.T) {
	if err := validateAdminSecurity("0.0.0.0:3030", ""); err == nil {
		t.Fatal("expected non-loopback with empty password to fail")
	}
	if err := validateAdminSecurity("127.0.0.1:3030", ""); err != nil {
		t.Fatalf("loopback empty password should be allowed: %v", err)
	}
	if err := validateAdminSecurity("0.0.0.0:3030", "secret123"); err != nil {
		t.Fatalf("non-loopback with password should be allowed: %v", err)
	}

	tmp := t.TempDir()
	_ = os.WriteFile(filepath.Join(tmp, "backends.json"), []byte(`[]`), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "secrets.json"), []byte(`{"adminPassword":"pw"}`), 0o644)

	auth, _ := NewAdminAuth("testpass")
	router := NewSimRouter("127.0.0.1:1", "", "t", false)
	p2p := NewP2PManager(true, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(tmp, tmp, ServicesConfig{RateLimitFramesPerSec: 120}, router, p2p, auth, st, NewIPConnTracker(8), "")

	// Static allowlist must block /data/secrets.json
	req := httptest.NewRequest(http.MethodGet, "/data/secrets.json", nil)
	rw := httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusNotFound && rw.Code != http.StatusForbidden {
		t.Fatalf("expected secrets.json to be blocked, got %d", rw.Code)
	}

	// Unauthenticated admin status -> 401
	req = httptest.NewRequest(http.MethodGet, "/admin/api/status", nil)
	rw = httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401, got %d", rw.Code)
	}

	// Wrong password -> 401
	req = httptest.NewRequest(http.MethodPost, "/admin/api/login", bytes.NewBufferString(`{"password":"wrong"}`))
	rw = httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 for wrong pw, got %d", rw.Code)
	}

	// Correct password -> 200 with cookie -> status returns 200
	req = httptest.NewRequest(http.MethodPost, "/admin/api/login", bytes.NewBufferString(`{"password":"testpass"}`))
	rw = httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusOK {
		t.Fatalf("expected 200 for right pw, got %d", rw.Code)
	}
	cookies := rw.Result().Cookies()
	req = httptest.NewRequest(http.MethodGet, "/admin/api/status", nil)
	for _, c := range cookies {
		req.AddCookie(c)
	}
	rw = httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusOK {
		t.Fatalf("expected 200 with session cookie, got %d", rw.Code)
	}
	var status map[string]any
	if err := json.Unmarshal(rw.Body.Bytes(), &status); err != nil {
		t.Fatalf("invalid status json: %v", err)
	}
}

func TestIntlinkRoundtrip(t *testing.T) {
	raw, err := encodeIntlinkFrame(msgData, 42, []byte("hello"))
	if err != nil {
		t.Fatal(err)
	}
	f, err := readIntlinkFrame(bytes.NewReader(raw))
	if err != nil {
		t.Fatal(err)
	}
	if f.MsgType != msgData || f.ConnID != 42 || string(f.Payload) != "hello" {
		t.Fatalf("unexpected frame: %+v", f)
	}
}

func TestAdminBruteForceLockoutAndImageContentType(t *testing.T) {
	if !isAllowedImageContentType("image/png") || !isAllowedImageContentType("image/gif; charset=binary") {
		t.Fatal("expected image/* content types to be allowed")
	}
	if isAllowedImageContentType("text/html; charset=utf-8") || isAllowedImageContentType("") {
		t.Fatal("expected non-image content types to be rejected")
	}

	tmp := t.TempDir()
	_ = os.WriteFile(filepath.Join(tmp, "backends.json"), []byte(`[]`), 0o644)
	auth, _ := NewAdminAuth("correct-pw")
	router := NewSimRouter("127.0.0.1:1", "", "t", false)
	p2p := NewP2PManager(true, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(tmp, tmp, ServicesConfig{RateLimitFramesPerSec: 120}, router, p2p, auth, st, NewIPConnTracker(8), "")

	for i := 0; i < maxLoginFailures; i++ {
		req := httptest.NewRequest(http.MethodPost, "/admin/api/login", bytes.NewBufferString(`{"password":"bad"}`))
		req.RemoteAddr = "203.0.113.10:12345"
		rw := httptest.NewRecorder()
		mux.ServeHTTP(rw, req)
		if rw.Code != http.StatusUnauthorized {
			t.Fatalf("attempt %d: expected 401, got %d", i+1, rw.Code)
		}
	}
	// 6th attempt must be locked out with 429
	req := httptest.NewRequest(http.MethodPost, "/admin/api/login", bytes.NewBufferString(`{"password":"correct-pw"}`))
	req.RemoteAddr = "203.0.113.10:12345"
	rw := httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusTooManyRequests {
		t.Fatalf("expected 429 lockout after %d failures, got %d", maxLoginFailures, rw.Code)
	}
}

func TestBotSkinsStaticRoute(t *testing.T) {
	tmp := t.TempDir()
	botSkins := filepath.Join(tmp, "bots", "skins")
	_ = os.MkdirAll(botSkins, 0o755)
	_ = os.WriteFile(filepath.Join(botSkins, "sample.png"), []byte("pngdata"), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "backends.json"), []byte(`[]`), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "secrets.json"), []byte(`{"adminPassword":"secret"}`), 0o644)

	auth, _ := NewAdminAuth("secret")
	router := NewSimRouter("127.0.0.1:1", "", "t", false)
	p2p := NewP2PManager(true, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(tmp, tmp, ServicesConfig{RateLimitFramesPerSec: 120}, router, p2p, auth, st, NewIPConnTracker(8), "")

	req := httptest.NewRequest(http.MethodGet, "/bot-skins/sample.png", nil)
	rw := httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusOK || rw.Header().Get("X-Content-Type-Options") != "nosniff" {
		t.Fatalf("expected 200 + nosniff for /bot-skins/sample.png, got %d headers=%v", rw.Code, rw.Header())
	}

	req = httptest.NewRequest(http.MethodGet, "/bot-skins/../../secrets.json", nil)
	rw = httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code == http.StatusOK {
		t.Fatal("path traversal via /bot-skins/ must never return 200")
	}
}

func TestAdminConfigStripsUTF8BOMAndSkipsInvalid(t *testing.T) {
	tmp := t.TempDir()
	bom := []byte{0xEF, 0xBB, 0xBF}
	_ = os.WriteFile(filepath.Join(tmp, "world.json"), []byte(`{"serverName":"HOGAR Server","width":60000}`), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "backends.json"), append(bom, []byte(`[{"id":"main"}]`)...), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "client.json"), []byte(`{broken json`), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "secrets.json"), []byte(`{"adminPassword":"secret"}`), 0o644)

	auth, _ := NewAdminAuth("secret")
	router := NewSimRouter("127.0.0.1:1", "", "t", false)
	p2p := NewP2PManager(true, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(tmp, tmp, ServicesConfig{RateLimitFramesPerSec: 120}, router, p2p, auth, st, NewIPConnTracker(8), "")

	req := httptest.NewRequest(http.MethodGet, "/admin/api/config", nil)
	req.Header.Set("Authorization", "Bearer secret")
	rw := httptest.NewRecorder()
	mux.ServeHTTP(rw, req)
	if rw.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rw.Code)
	}
	var got map[string]any
	if err := json.Unmarshal(rw.Body.Bytes(), &got); err != nil {
		t.Fatalf("expected valid json from /admin/api/config, got err=%v body=%s", err, rw.Body.String())
	}
	if _, ok := got["world"]; !ok {
		t.Fatalf("expected world key in response: %v", got)
	}
	if _, ok := got["backends"]; !ok {
		t.Fatalf("expected backends key (with BOM stripped) in response: %v", got)
	}
	if _, ok := got["client"]; ok {
		t.Fatalf("expected malformed client.json to be skipped, got: %v", got["client"])
	}
}
