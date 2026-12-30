package main

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"crypto/sha1"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

const (
	wireProtoVersion = 2
	wireFlagObf      = 0x01

	wireOpHello    = 0x00
	wireOpJoin     = 0x01
	wireOpInput    = 0x03
	wireOpPing     = 0x04
	wireOpChat     = 0x05
	wireOpWelcome  = 0x10
	wireOpSnapshot = 0x11
	wireOpEvent    = 0x12
	wireOpPong     = 0x13

	wireEvtPlayerInfo  = 0
	wireEvtLeaderboard = 1
	wireEvtChat        = 2
	wireEvtStats       = 5

	wireSnapFull       = 0x01
	wireSnapHasRemoved = 0x04

	wireEFlagNew      = 0x04
	wireEFlagIsMine   = 0x08
	wireEFlagHasOwner = 0x10
)

var wireBuckets = [...]int{32, 64, 128, 256, 512, 1024, 2048}

type wireCipher struct {
	sessionKey [32]byte
	encodeOp   [256]byte
	decodeOp   [256]byte
}

func wireComputeProof(clientRandom uint64, netMagic uint32) uint32 {
	var buf [12]byte
	binary.BigEndian.PutUint64(buf[0:8], clientRandom)
	binary.BigEndian.PutUint32(buf[8:12], netMagic)
	h := sha256.Sum256(buf[:])
	return binary.BigEndian.Uint32(h[0:4])
}

func newWireCipher(clientRandom, serverRandom uint64, sessionSeed uint32) *wireCipher {
	var mat [20]byte
	binary.BigEndian.PutUint64(mat[0:8], clientRandom)
	binary.BigEndian.PutUint64(mat[8:16], serverRandom)
	binary.BigEndian.PutUint32(mat[16:20], sessionSeed)
	key := sha256.Sum256(mat[:])

	c := &wireCipher{sessionKey: key}
	for i := 0; i < 256; i++ {
		c.encodeOp[i] = byte(i)
	}
	var shufIn [39]byte
	copy(shufIn[0:32], key[:])
	copy(shufIn[32:39], "shuffle")
	shufSeed := sha256.Sum256(shufIn[:])

	var counter uint32
	var block [32]byte
	blockPos := 32
	nextU32 := func() uint32 {
		if blockPos+4 > 32 {
			var in [36]byte
			copy(in[0:32], shufSeed[:])
			binary.BigEndian.PutUint32(in[32:36], counter)
			block = sha256.Sum256(in[:])
			counter++
			blockPos = 0
		}
		v := binary.BigEndian.Uint32(block[blockPos : blockPos+4])
		blockPos += 4
		return v
	}
	for i := 255; i >= 1; i-- {
		j := int(nextU32() % uint32(i+1))
		c.encodeOp[i], c.encodeOp[j] = c.encodeOp[j], c.encodeOp[i]
	}
	for canon := 0; canon < 256; canon++ {
		c.decodeOp[c.encodeOp[canon]] = byte(canon)
	}
	return c
}

func (c *wireCipher) applyKeystream(seq uint16, data []byte) {
	var in [38]byte
	copy(in[0:32], c.sessionKey[:])
	binary.BigEndian.PutUint16(in[32:34], seq)
	var chunkIdx uint32
	for pos := 0; pos < len(data); {
		binary.BigEndian.PutUint32(in[34:38], chunkIdx)
		ks := sha256.Sum256(in[:])
		end := pos + 32
		if end > len(data) {
			end = len(data)
		}
		for i := pos; i < end; i++ {
			data[i] ^= ks[i-pos]
		}
		pos = end
		chunkIdx++
	}
}

func (c *wireCipher) encodeFrame(seq uint16, plain []byte) []byte {
	target := len(plain)
	for _, b := range wireBuckets {
		if b >= len(plain) {
			target = b
			break
		}
	}
	payload := make([]byte, target)
	copy(payload, plain)
	payload[0] = c.encodeOp[payload[0]]
	c.applyKeystream(seq, payload)
	frame := make([]byte, 3+len(payload))
	frame[0] = wireFlagObf
	binary.BigEndian.PutUint16(frame[1:3], seq)
	copy(frame[3:], payload)
	return frame
}

func (c *wireCipher) decodeFrame(raw []byte) (uint16, []byte, error) {
	if len(raw) < 4 {
		return 0, nil, errors.New("frame too short")
	}
	if raw[0]&wireFlagObf == 0 {
		return 0, nil, errors.New("expected obfuscated frame")
	}
	seq := binary.BigEndian.Uint16(raw[1:3])
	payload := make([]byte, len(raw)-3)
	copy(payload, raw[3:])
	c.applyKeystream(seq, payload)
	payload[0] = c.decodeOp[payload[0]]
	return seq, payload, nil
}

func wrapPlainWireFrame(seq uint16, payload []byte) []byte {
	out := make([]byte, 3+len(payload))
	out[0] = 0
	binary.BigEndian.PutUint16(out[1:3], seq)
	copy(out[3:], payload)
	return out
}

func readWireVarint(data []byte, pos int) (uint64, int, error) {
	var res uint64
	var shift uint
	for pos < len(data) {
		b := data[pos]
		pos++
		res |= uint64(b&0x7F) << shift
		if b&0x80 == 0 {
			return res, pos, nil
		}
		shift += 7
		if shift >= 64 {
			return 0, pos, errors.New("varint overflow")
		}
	}
	return 0, pos, errors.New("truncated varint")
}

type wsClient struct {
	conn   net.Conn
	br     *bufio.Reader
	cipher *wireCipher
	outSeq uint16
	posQ   float64
	ownPID uint64
}

func dialWSRaw(addr, path string) (*wsClient, int, error) {
	nc, err := net.DialTimeout("tcp", addr, 3*time.Second)
	if err != nil {
		return nil, 0, err
	}
	var keyBytes [16]byte
	_, _ = rand.Read(keyBytes[:])
	wsKey := base64.StdEncoding.EncodeToString(keyBytes[:])
	req := fmt.Sprintf("GET %s HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n", path, addr, wsKey)
	if _, err := nc.Write([]byte(req)); err != nil {
		_ = nc.Close()
		return nil, 0, err
	}
	br := bufio.NewReader(nc)
	resp, err := http.ReadResponse(br, &http.Request{Method: http.MethodGet})
	if err != nil {
		_ = nc.Close()
		return nil, 0, err
	}
	if resp.StatusCode != http.StatusSwitchingProtocols {
		_ = resp.Body.Close()
		_ = nc.Close()
		return nil, resp.StatusCode, fmt.Errorf("unexpected status %d", resp.StatusCode)
	}
	expected := sha1.Sum([]byte(wsKey + wsGUID))
	if resp.Header.Get("Sec-WebSocket-Accept") != base64.StdEncoding.EncodeToString(expected[:]) {
		_ = nc.Close()
		return nil, resp.StatusCode, errors.New("bad Sec-WebSocket-Accept")
	}
	return &wsClient{conn: nc, br: br, outSeq: 1, posQ: 4.0}, resp.StatusCode, nil
}

func (c *wsClient) Close() { _ = c.conn.Close() }

func (c *wsClient) writeWS(opcode byte, payload []byte) error {
	var hdr [14]byte
	hdr[0] = 0x80 | (opcode & 0x0F)
	n := len(payload)
	hl := 2
	switch {
	case n <= 125:
		hdr[1] = 0x80 | byte(n)
	case n <= 65535:
		hdr[1] = 0x80 | 126
		binary.BigEndian.PutUint16(hdr[2:4], uint16(n))
		hl = 4
	default:
		hdr[1] = 0x80 | 127
		binary.BigEndian.PutUint64(hdr[2:10], uint64(n))
		hl = 10
	}
	var mask [4]byte
	_, _ = rand.Read(mask[:])
	copy(hdr[hl:hl+4], mask[:])
	hl += 4

	buf := make([]byte, hl+n)
	copy(buf[:hl], hdr[:hl])
	for i := 0; i < n; i++ {
		buf[hl+i] = payload[i] ^ mask[i%4]
	}
	_ = c.conn.SetWriteDeadline(time.Now().Add(3 * time.Second))
	_, err := c.conn.Write(buf)
	return err
}

func (c *wsClient) readWS(timeout time.Duration) (opcode byte, payload []byte, closeCode uint16, err error) {
	_ = c.conn.SetReadDeadline(time.Now().Add(timeout))
	var h [2]byte
	if _, err = io.ReadFull(c.br, h[:]); err != nil {
		return 0, nil, 0, err
	}
	opcode = h[0] & 0x0F
	length := uint64(h[1] & 0x7F)
	switch length {
	case 126:
		var ext [2]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return opcode, nil, 0, err
		}
		length = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return opcode, nil, 0, err
		}
		length = binary.BigEndian.Uint64(ext[:])
	}
	payload = make([]byte, int(length))
	if length > 0 {
		if _, err = io.ReadFull(c.br, payload); err != nil {
			return opcode, nil, 0, err
		}
	}
	if opcode == 0x08 && len(payload) >= 2 {
		closeCode = binary.BigEndian.Uint16(payload[0:2])
	}
	return opcode, payload, closeCode, nil
}

func (c *wsClient) handshake(netMagic uint32) error {
	var rbuf [8]byte
	_, _ = rand.Read(rbuf[:])
	clientRand := binary.BigEndian.Uint64(rbuf[:])
	proof := wireComputeProof(clientRand, netMagic)

	hello := make([]byte, 22)
	hello[0] = wireOpHello
	hello[1] = wireProtoVersion
	binary.BigEndian.PutUint64(hello[2:10], clientRand)
	binary.BigEndian.PutUint32(hello[10:14], proof)
	binary.BigEndian.PutUint64(hello[14:22], 0)
	if err := c.writeWS(0x02, wrapPlainWireFrame(0, hello)); err != nil {
		return err
	}
	op, payload, code, err := c.readWS(3 * time.Second)
	if err != nil {
		return err
	}
	if op == 0x08 {
		return fmt.Errorf("closed during handshake: code=%d", code)
	}
	if len(payload) < 3+1+8+4+4+1+1+4+4+8+2 || payload[3] != wireOpWelcome {
		return fmt.Errorf("unexpected welcome payload len=%d op=%x", len(payload), payload)
	}
	p := payload[4:]
	serverRand := binary.BigEndian.Uint64(p[0:8])
	sessionSeed := binary.BigEndian.Uint32(p[8:12])
	posQuant := binary.BigEndian.Uint16(p[34:36])
	ownPID, _, err := readWireVarint(p, 36)
	if err != nil {
		return err
	}
	c.cipher = newWireCipher(clientRand, serverRand, sessionSeed)
	c.posQ = float64(posQuant)
	c.ownPID = ownPID
	return nil
}

func (c *wsClient) sendEnc(plain []byte) error {
	seq := c.outSeq
	c.outSeq++
	return c.writeWS(0x02, c.cipher.encodeFrame(seq, plain))
}

func (c *wsClient) sendEncSeq(seq uint16, plain []byte) error {
	return c.writeWS(0x02, c.cipher.encodeFrame(seq, plain))
}

func encodeJoinMsg(name, skinURL string) []byte {
	nb := []byte(name)
	if len(nb) > 15 {
		nb = nb[:15]
	}
	var b bytes.Buffer
	b.WriteByte(wireOpJoin)
	b.WriteByte(0)
	b.WriteByte(byte(len(nb)))
	b.Write(nb)
	if skinURL == "" {
		b.WriteByte(0)
	} else {
		sb := []byte(skinURL)
		b.WriteByte(2)
		var l [2]byte
		binary.BigEndian.PutUint16(l[:], uint16(len(sb)))
		b.Write(l[:])
		b.Write(sb)
	}
	return b.Bytes()
}

func encodeInputMsg(seq, ackSeq uint16, dx, dy int16, actions byte) []byte {
	var buf [10]byte
	buf[0] = wireOpInput
	binary.BigEndian.PutUint16(buf[1:3], seq)
	binary.BigEndian.PutUint16(buf[3:5], ackSeq)
	binary.BigEndian.PutUint16(buf[5:7], uint16(dx))
	binary.BigEndian.PutUint16(buf[7:9], uint16(dy))
	buf[9] = actions
	return buf[:]
}

func encodePingMsg(ts uint32) []byte {
	var buf [5]byte
	buf[0] = wireOpPing
	binary.BigEndian.PutUint32(buf[1:5], ts)
	return buf[:]
}

func encodeChatMsg(text string) []byte {
	tb := []byte(text)
	if len(tb) > 128 {
		tb = tb[:128]
	}
	out := make([]byte, 2+len(tb))
	out[0] = wireOpChat
	out[1] = byte(len(tb))
	copy(out[2:], tb)
	return out
}

type decodedEntity struct {
	id         uint64
	entityType byte
	isNew      bool
	isMine     bool
	dx         int16
	dy         int16
	mass10     uint64
}

type decodedSnap struct {
	seq      uint16
	flags    byte
	viewXQ   uint16
	viewYQ   uint16
	entities []decodedEntity
}

func decodeSnapshotMsg(payload []byte) (decodedSnap, error) {
	var s decodedSnap
	if len(payload) < 14 || payload[0] != wireOpSnapshot {
		return s, errors.New("invalid snapshot header")
	}
	s.seq = binary.BigEndian.Uint16(payload[1:3])
	s.flags = payload[3]
	s.viewXQ = binary.BigEndian.Uint16(payload[4:6])
	s.viewYQ = binary.BigEndian.Uint16(payload[6:8])
	count := int(binary.BigEndian.Uint16(payload[12:14]))
	pos := 14
	var prevID uint64
	for i := 0; i < count; i++ {
		delta, np, err := readWireVarint(payload, pos)
		if err != nil {
			return s, err
		}
		pos = np
		id := prevID + delta
		prevID = id
		if pos >= len(payload) {
			return s, errors.New("truncated eflags")
		}
		ef := payload[pos]
		pos++
		if ef&wireEFlagHasOwner != 0 {
			_, pos, err = readWireVarint(payload, pos)
			if err != nil {
				return s, err
			}
		}
		if pos+4 > len(payload) {
			return s, errors.New("truncated dx/dy")
		}
		dx := int16(binary.BigEndian.Uint16(payload[pos : pos+2]))
		dy := int16(binary.BigEndian.Uint16(payload[pos+2 : pos+4]))
		pos += 4
		mass10, np, err := readWireVarint(payload, pos)
		if err != nil {
			return s, err
		}
		pos = np
		s.entities = append(s.entities, decodedEntity{
			id:         id,
			entityType: ef & 0x03,
			isNew:      ef&wireEFlagNew != 0,
			isMine:     ef&wireEFlagIsMine != 0,
			dx:         dx,
			dy:         dy,
			mass10:     mass10,
		})
	}
	return s, nil
}

func freeLocalAddr(t *testing.T) string {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	addr := ln.Addr().String()
	_ = ln.Close()
	return addr
}

func copyFile(t *testing.T, src, dst string) {
	t.Helper()
	raw, err := os.ReadFile(src)
	if err != nil {
		t.Fatalf("read %s: %v", src, err)
	}
	if err := os.WriteFile(dst, raw, 0o644); err != nil {
		t.Fatalf("write %s: %v", dst, err)
	}
}

func TestLiveFullStackE2E(t *testing.T) {
	binName := "agar2-v2-sim"
	if runtime.GOOS == "windows" {
		binName += ".exe"
	}
	simBin := filepath.Join("..", "target", "release", binName)
	if _, err := os.Stat(simBin); err != nil {
		t.Fatalf("sim binary missing at %s (run cargo build --release first): %v", simBin, err)
	}

	// Mock external proxy target for /ws-ext IP-limit verification
	mockLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer mockLn.Close()
	go func() {
		for {
			c, err := mockLn.Accept()
			if err != nil {
				return
			}
			_ = c.Close()
		}
	}()

	tmpData := t.TempDir()
	const testAdminPW = "e2e-test-password"
	_ = os.WriteFile(filepath.Join(tmpData, "secrets.json"), []byte(`{"adminPassword":"`+testAdminPW+`","clusterToken":""}`), 0o644)
	backendsJSON := fmt.Sprintf(`[
		{"name":"AGAR2 E2E","address":"/ws","endpoint":"/ws","engine":"agar2","statsPort":0},
		{"name":"Ext Mock","address":"/ws-ext","endpoint":"/ws-ext","engine":"ogar","statsPort":0,"proxyTarget":"%s"}
	]`, mockLn.Addr().String())
	_ = os.WriteFile(filepath.Join(tmpData, "backends.json"), []byte(backendsJSON), 0o644)
	copyFile(t, filepath.Join("..", "data", "client.json"), filepath.Join(tmpData, "client.json"))
	copyFile(t, filepath.Join("..", "data", "world.json"), filepath.Join(tmpData, "world.json"))

	simAddr := freeLocalAddr(t)
	cmd := exec.Command(
		simBin,
		"--serve",
		"--listen", simAddr,
		"--config", filepath.Join(tmpData, "world.json"),
		"--bots-config", filepath.Join("..", "data", "bots", "behavior.json"),
		"--bots-names", filepath.Join("..", "data", "bots", "names.txt"),
		"--bots", "20",
	)
	if err := cmd.Start(); err != nil {
		t.Fatalf("start sim: %v", err)
	}
	t.Cleanup(func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	})

	gwLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	gwAddr := gwLn.Addr().String()
	router := NewSimRouter(simAddr, "", "e2e-gateway", false)
	router.Start()
	t.Cleanup(router.Stop)

	auth, err := NewAdminAuth(testAdminPW)
	if err != nil {
		t.Fatal(err)
	}
	p2p := NewP2PManager(true, nil)
	st := &GatewayStats{startedAt: time.Now()}
	svc := ServicesConfig{
		SimIntlinkListen:      simAddr,
		GatewayListen:         gwAddr,
		MaxConnectionsPerIP:   4,
		RateLimitFramesPerSec: 60,
	}
	tracker := NewIPConnTracker(svc.MaxConnectionsPerIP)
	mux := buildMux(tmpData, filepath.Join("..", "web"), svc, router, p2p, auth, st, tracker, "")
	srv := &http.Server{Handler: mux, ReadHeaderTimeout: 10 * time.Second}
	go func() { _ = srv.Serve(gwLn) }()
	t.Cleanup(func() { _ = srv.Close() })

	deadline := time.Now().Add(5 * time.Second)
	for !router.IsConnected() && time.Now().Before(deadline) {
		time.Sleep(25 * time.Millisecond)
	}
	if !router.IsConnected() {
		t.Fatalf("gateway failed to connect to sim on %s", simAddr)
	}

	const netMagic = uint32(0x5AF3C0DE)
	baseURL := "http://" + gwAddr
	client := &http.Client{Timeout: 3 * time.Second}

	t.Run("PublicRoutesAndStaticAllowlist", func(t *testing.T) {
		for _, p := range []string{"/", "/serverlist", "/clientconfig", "/include/gallery.php", "/stats"} {
			resp, err := client.Get(baseURL + p)
			if err != nil {
				t.Fatalf("GET %s: %v", p, err)
			}
			body, _ := io.ReadAll(resp.Body)
			_ = resp.Body.Close()
			if resp.StatusCode != http.StatusOK {
				t.Fatalf("GET %s expected 200, got %d", p, resp.StatusCode)
			}
			if p == "/stats" && !strings.Contains(string(body), `"simConnected":true`) {
				t.Fatalf("expected simConnected:true in /stats, got %s", body)
			}
			if p == "/serverlist" && (!strings.Contains(string(body), `"address"`) || !strings.Contains(string(body), `"endpoint"`)) {
				t.Fatalf("expected address and endpoint in /serverlist, got %s", body)
			}
			if p == "/clientconfig" && !strings.Contains(string(body), `"5AF3C0DE"`) {
				t.Fatalf("expected netMagic in /clientconfig, got %s", body)
			}
		}
		resp, err := client.Get(baseURL + "/data/secrets.json")
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusNotFound {
			t.Fatalf("expected 404 for /data/secrets.json, got %d", resp.StatusCode)
		}
	})

	t.Run("SSRFAndAdminAuthSecurity", func(t *testing.T) {
		for _, target := range []string{
			"http://127.0.0.1/a.png",
			"http://169.254.169.254/latest/meta-data/",
			"http://10.0.0.1/a.png",
		} {
			resp, err := client.Get(baseURL + "/skin-fetch?url=" + target)
			if err != nil {
				t.Fatal(err)
			}
			_ = resp.Body.Close()
			if resp.StatusCode != http.StatusForbidden {
				t.Fatalf("SSRF target %s expected 403, got %d", target, resp.StatusCode)
			}
		}

		resp, err := client.Get(baseURL + "/root/admin.html")
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("expected 200 for /root/admin.html, got %d", resp.StatusCode)
		}
		if resp.Header.Get("X-Frame-Options") != "DENY" || resp.Header.Get("X-Content-Type-Options") != "nosniff" {
			t.Fatalf("missing admin security headers: %v", resp.Header)
		}

		resp, err = client.Get(baseURL + "/admin/api/status")
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusUnauthorized {
			t.Fatalf("expected 401 unauth admin status, got %d", resp.StatusCode)
		}

		// Valid login first (before triggering lockout)
		resp, err = client.Post(baseURL+"/admin/api/login", "application/json", strings.NewReader(`{"password":"`+testAdminPW+`"}`))
		if err != nil {
			t.Fatal(err)
		}
		cookies := resp.Cookies()
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusOK || len(cookies) == 0 {
			t.Fatalf("expected 200 + cookie on valid login, got %d", resp.StatusCode)
		}
		req, _ := http.NewRequest(http.MethodGet, baseURL+"/admin/api/status", nil)
		for _, ck := range cookies {
			req.AddCookie(ck)
		}
		resp, err = client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("expected 200 with valid cookie, got %d", resp.StatusCode)
		}

		// 5 failed logins -> 6th locked out with 429
		for i := 0; i < maxLoginFailures; i++ {
			resp, err = client.Post(baseURL+"/admin/api/login", "application/json", strings.NewReader(`{"password":"wrong"}`))
			if err != nil {
				t.Fatal(err)
			}
			_ = resp.Body.Close()
			if resp.StatusCode != http.StatusUnauthorized {
				t.Fatalf("attempt %d expected 401, got %d", i+1, resp.StatusCode)
			}
		}
		resp, err = client.Post(baseURL+"/admin/api/login", "application/json", strings.NewReader(`{"password":"`+testAdminPW+`"}`))
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusTooManyRequests {
			t.Fatalf("expected 429 lockout on 6th attempt, got %d", resp.StatusCode)
		}
	})

	t.Run("WSBadHelloClosedWith4001", func(t *testing.T) {
		ws, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer ws.Close()
		hello := make([]byte, 22)
		hello[0] = wireOpHello
		hello[1] = wireProtoVersion
		binary.BigEndian.PutUint64(hello[2:10], 12345)
		binary.BigEndian.PutUint32(hello[10:14], 0xDEADBEEF)
		if err := ws.writeWS(0x02, wrapPlainWireFrame(0, hello)); err != nil {
			t.Fatal(err)
		}
		got4001 := false
		for i := 0; i < 5; i++ {
			op, _, code, err := ws.readWS(2 * time.Second)
			if err != nil {
				break
			}
			if op == 0x08 {
				if code == 4001 {
					got4001 = true
				}
				break
			}
		}
		if !got4001 {
			t.Fatal("expected WS close code 4001 for bad HELLO proof")
		}
	})

	t.Run("WSPlaintextPostHandshakeAndReplayRejected", func(t *testing.T) {
		ws, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer ws.Close()
		if err := ws.handshake(netMagic); err != nil {
			t.Fatal(err)
		}

		waitForPong := func(wantTS uint32, wait time.Duration) bool {
			end := time.Now().Add(wait)
			for time.Now().Before(end) {
				rem := time.Until(end)
				if rem <= 0 {
					break
				}
				op, payload, _, err := ws.readWS(rem)
				if err != nil {
					break
				}
				if op != 0x02 {
					continue
				}
				_, plain, err := ws.cipher.decodeFrame(payload)
				if err == nil && len(plain) >= 5 && plain[0] == wireOpPong {
					if binary.BigEndian.Uint32(plain[1:5]) == wantTS {
						return true
					}
				}
			}
			return false
		}

		// Plaintext post-handshake frame must be rejected
		if err := ws.writeWS(0x02, wrapPlainWireFrame(99, encodePingMsg(0x11223344))); err != nil {
			t.Fatal(err)
		}
		if waitForPong(0x11223344, 250*time.Millisecond) {
			t.Fatal("plaintext post-handshake PING must not receive PONG")
		}

		// Valid encrypted PING with seq=1 must succeed
		if err := ws.sendEncSeq(1, encodePingMsg(0xAABBCCDD)); err != nil {
			t.Fatal(err)
		}
		if !waitForPong(0xAABBCCDD, 1*time.Second) {
			t.Fatal("expected PONG for encrypted PING seq=1")
		}

		// Duplicate wire_seq=1 must be dropped
		if err := ws.sendEncSeq(1, encodePingMsg(0xDDEEFF00)); err != nil {
			t.Fatal(err)
		}
		if waitForPong(0xDDEEFF00, 250*time.Millisecond) {
			t.Fatal("duplicate wire_seq replay must not receive PONG")
		}

		// Fresh seq=2 must still succeed
		if err := ws.sendEncSeq(2, encodePingMsg(0x55667788)); err != nil {
			t.Fatal(err)
		}
		if !waitForPong(0x55667788, 1*time.Second) {
			t.Fatal("expected PONG for encrypted PING seq=2")
		}
	})

	t.Run("WSOversizedFrameClosedWith4003", func(t *testing.T) {
		ws, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer ws.Close()
		big := make([]byte, wsMaxFrameBytes+1)
		if err := ws.writeWS(0x02, big); err != nil {
			t.Fatal(err)
		}
		op, _, code, err := ws.readWS(2 * time.Second)
		if err != nil || op != 0x08 || code != 4003 {
			t.Fatalf("expected WS close 4003, got op=%d code=%d err=%v", op, code, err)
		}
	})

	t.Run("WSRateLimitClosedWith4002", func(t *testing.T) {
		ws, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer ws.Close()
		if err := ws.handshake(netMagic); err != nil {
			t.Fatal(err)
		}
		before := st.rateLimited.Load()
		for i := 0; i < 61; i++ {
			if err := ws.sendEnc(encodePingMsg(uint32(i))); err != nil {
				break
			}
		}
		got4002 := false
		deadline := time.Now().Add(2 * time.Second)
		for time.Now().Before(deadline) {
			op, _, code, err := ws.readWS(time.Until(deadline))
			if err != nil {
				break
			}
			if op == 0x08 {
				if code == 4002 {
					got4002 = true
				}
				break
			}
		}
		if !got4002 || st.rateLimited.Load() <= before {
			t.Fatalf("expected WS close 4002 and rateLimited increment (got4002=%v before=%d after=%d)", got4002, before, st.rateLimited.Load())
		}
	})

	t.Run("WSPerIPConnectionLimitOnWSAndProxy", func(t *testing.T) {
		var conns []*wsClient
		for i := 0; i < 4; i++ {
			ws, status, err := dialWSRaw(gwAddr, "/ws")
			if err != nil || status != http.StatusSwitchingProtocols {
				t.Fatalf("conn %d expected 101, got status=%d err=%v", i, status, err)
			}
			conns = append(conns, ws)
		}
		// 5th /ws must be rejected with 429
		if _, status, err := dialWSRaw(gwAddr, "/ws"); status != http.StatusTooManyRequests {
			t.Fatalf("5th /ws expected 429, got status=%d err=%v", status, err)
		}
		// /ws-ext proxy must also be rejected with 429
		if _, status, err := dialWSRaw(gwAddr, "/ws-ext"); status != http.StatusTooManyRequests {
			t.Fatalf("/ws-ext expected 429, got status=%d err=%v", status, err)
		}
		for _, ws := range conns {
			ws.Close()
		}
		// Wait briefly for server goroutines to release slots
		ok := false
		for i := 0; i < 20; i++ {
			ws, status, err := dialWSRaw(gwAddr, "/ws")
			if err == nil && status == http.StatusSwitchingProtocols {
				ws.Close()
				ok = true
				break
			}
			time.Sleep(25 * time.Millisecond)
		}
		if !ok {
			t.Fatal("expected /ws to accept again after closing connections")
		}
	})

	t.Run("GameplaySkinSanitizeDeltaZeroFoodSplitEjectChatIdleStats", func(t *testing.T) {
		// Client A: malicious skin must be stripped
		wsA, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer wsA.Close()
		if err := wsA.handshake(netMagic); err != nil {
			t.Fatal(err)
		}
		if err := wsA.sendEnc(encodeJoinMsg("XSSUser", "javascript:alert(1)")); err != nil {
			t.Fatal(err)
		}
		gotASanitized := false
		deadlineA := time.Now().Add(2 * time.Second)
		for time.Now().Before(deadlineA) && !gotASanitized {
			op, payload, _, err := wsA.readWS(time.Until(deadlineA))
			if err != nil || op != 0x02 {
				continue
			}
			_, plain, err := wsA.cipher.decodeFrame(payload)
			if err != nil || len(plain) < 2 || plain[0] != wireOpEvent || plain[1] != wireEvtPlayerInfo {
				continue
			}
			pid, pos, err := readWireVarint(plain, 2)
			if err != nil || pos >= len(plain) {
				continue
			}
			nlen := int(plain[pos])
			pos++
			if pos+nlen+3+1 > len(plain) {
				continue
			}
			pos += nlen + 3
			skinType := plain[pos]
			if pid == wsA.ownPID {
				if skinType != 0 {
					t.Fatalf("expected malicious javascript: skin sanitized to None (0), got %d", skinType)
				}
				gotASanitized = true
			}
		}
		if !gotASanitized {
			t.Fatal("did not receive EVT_PLAYER_INFO for XSSUser on wsA")
		}

		// Client B: valid skin
		wsB, _, err := dialWSRaw(gwAddr, "/ws")
		if err != nil {
			t.Fatal(err)
		}
		defer wsB.Close()
		if err := wsB.handshake(netMagic); err != nil {
			t.Fatal(err)
		}
		if err := wsB.sendEnc(encodeJoinMsg("GoodSkin", "doge")); err != nil {
			t.Fatal(err)
		}

		gotBValidSkin := false
		gotLeaderboard := false
		gotStats := false
		gotEjected := false
		var chatMsgs []string

		handleEvent := func(plain []byte) {
			if len(plain) < 2 || plain[0] != wireOpEvent {
				return
			}
			switch plain[1] {
			case wireEvtPlayerInfo:
				pid, pos, err := readWireVarint(plain, 2)
				if err != nil || pos >= len(plain) {
					return
				}
				nlen := int(plain[pos])
				pos++
				if pos+nlen+3+1 > len(plain) {
					return
				}
				pos += nlen + 3
				skinType := plain[pos]
				pos++
				skinURL := ""
				if skinType == 2 && pos+2 <= len(plain) {
					sl := int(binary.BigEndian.Uint16(plain[pos : pos+2]))
					pos += 2
					if pos+sl <= len(plain) {
						skinURL = string(plain[pos : pos+sl])
					}
				}
				if pid == wsA.ownPID && skinType == 0 {
					gotASanitized = true
				}
				if pid == wsB.ownPID && skinType == 2 && skinURL == "doge" {
					gotBValidSkin = true
				}
			case wireEvtLeaderboard:
				if len(plain) >= 3 && plain[2] > 0 {
					gotLeaderboard = true
				}
			case wireEvtChat:
				_, pos, err := readWireVarint(plain, 2)
				if err != nil || pos+2 > len(plain) {
					return
				}
				pos++ // roleFlags
				tl := int(plain[pos])
				pos++
				if pos+tl <= len(plain) {
					chatMsgs = append(chatMsgs, string(plain[pos:pos+tl]))
				}
			case wireEvtStats:
				if len(plain) >= 4 {
					jl := int(binary.BigEndian.Uint16(plain[2:4]))
					if 4+jl <= len(plain) {
						var m map[string]any
						if json.Unmarshal(plain[4:4+jl], &m) == nil {
							if _, ok1 := m["playersTotal"]; ok1 {
								if _, ok2 := m["update"]; ok2 {
									gotStats = true
								}
							}
						}
					}
				}
			}
		}

		var inSeq uint16 = 1
		var lastSnapSeq uint16
		var mineCells []decodedEntity
		deltaCount := 0
		staticFoodResent := 0
		seenInitialMine := false
		var startMass10 uint64

		readSnapAndEvents := func(timeout time.Duration) (decodedSnap, bool) {
			end := time.Now().Add(timeout)
			for time.Now().Before(end) {
				rem := time.Until(end)
				if rem <= 0 {
					break
				}
				op, payload, _, err := wsB.readWS(rem)
				if err != nil || op != 0x02 {
					continue
				}
				_, plain, err := wsB.cipher.decodeFrame(payload)
				if err != nil || len(plain) == 0 {
					continue
				}
				if plain[0] == wireOpEvent {
					handleEvent(plain)
					continue
				}
				if plain[0] == wireOpSnapshot {
					s, err := decodeSnapshotMsg(plain)
					if err != nil {
						t.Fatalf("decode snapshot: %v", err)
					}
					lastSnapSeq = s.seq
					return s, true
				}
			}
			return decodedSnap{}, false
		}

		// Collect initial mine snapshot and player info
		deadline := time.Now().Add(3 * time.Second)
		for time.Now().Before(deadline) && (!seenInitialMine || !gotASanitized || !gotBValidSkin) {
			s, ok := readSnapAndEvents(250 * time.Millisecond)
			if !ok {
				continue
			}
			var mines []decodedEntity
			for _, e := range s.entities {
				if e.isMine {
					mines = append(mines, e)
				}
			}
			if len(mines) > 0 && !seenInitialMine {
				seenInitialMine = true
				mineCells = mines
				for _, m := range mines {
					startMass10 += m.mass10
				}
			}
			_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 40, 0, 0))
			inSeq++
		}
		if !gotASanitized {
			t.Fatal("expected malicious javascript: skin to be sanitized to None")
		}
		if !gotBValidSkin {
			t.Fatal("expected valid skin 'doge' to be preserved")
		}
		if !seenInitialMine || startMass10 < 8000 {
			t.Fatalf("expected initial owned cell with mass10>=8000, got %d (seen=%v)", startMass10, seenInitialMine)
		}

		// Delta snapshots while moving: truly unchanged static food must NOT be re-sent
		prevFood := make(map[uint64][3]int64)
		for i := 0; i < 6; i++ {
			_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 40, 0, 0))
			inSeq++
			s, ok := readSnapAndEvents(400 * time.Millisecond)
			if !ok {
				continue
			}
			isDelta := s.flags&wireSnapFull == 0
			if isDelta {
				deltaCount++
			}
			for _, e := range s.entities {
				if e.entityType == 1 {
					key := [3]int64{int64(s.viewXQ) + int64(e.dx), int64(s.viewYQ) + int64(e.dy), int64(e.mass10)}
					if isDelta && !e.isNew {
						if prev, ok := prevFood[e.id]; ok && prev == key {
							staticFoodResent++
						}
					}
					prevFood[e.id] = key
				}
			}
		}
		if deltaCount < 4 {
			t.Fatalf("expected at least 4 delta snapshots, got %d", deltaCount)
		}
		if staticFoodResent != 0 {
			t.Fatalf("expected 0 unchanged static food re-sent in delta snapshots, got %d", staticFoodResent)
		}

		// Split (Space = 0x01)
		_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 40, 0, 0x01))
		inSeq++
		splitOK := false
		knownMine := make(map[uint64]decodedEntity)
		for _, m := range mineCells {
			knownMine[m.id] = m
		}
		endSplit := time.Now().Add(700 * time.Millisecond)
		for time.Now().Before(endSplit) {
			s, ok := readSnapAndEvents(200 * time.Millisecond)
			if !ok {
				continue
			}
			for _, e := range s.entities {
				if e.isMine {
					knownMine[e.id] = e
				}
				if e.entityType == 3 {
					gotEjected = true
				}
			}
			if len(knownMine) >= 2 {
				splitOK = true
				break
			}
			_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 40, 0, 0))
			inSeq++
		}
		if !splitOK {
			t.Fatalf("expected Space split to yield >= 2 owned cells, got %d", len(knownMine))
		}

		// Eject (W = 0x02)
		_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 60, 0, 0x02))
		inSeq++
		endEject := time.Now().Add(700 * time.Millisecond)
		for time.Now().Before(endEject) && !gotEjected {
			s, ok := readSnapAndEvents(200 * time.Millisecond)
			if !ok {
				continue
			}
			for _, e := range s.entities {
				if e.entityType == 3 {
					gotEjected = true
				}
			}
			_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 60, 0, 0))
			inSeq++
		}
		if !gotEjected {
			t.Fatal("expected W eject to spawn entity_type=3")
		}

		// Chat echo + 1/sec throttle
		chatStart := time.Now()
		_ = wsB.sendEnc(encodeChatMsg("e2e-msg-1"))
		_ = wsB.sendEnc(encodeChatMsg("e2e-msg-2"))
		endChat := time.Now().Add(350 * time.Millisecond)
		for time.Now().Before(endChat) {
			_, _ = readSnapAndEvents(120 * time.Millisecond)
		}
		hasMsg := func(want string) bool {
			for _, m := range chatMsgs {
				if m == want {
					return true
				}
			}
			return false
		}
		if !hasMsg("e2e-msg-1") {
			t.Fatalf("expected chat echo e2e-msg-1, got %v", chatMsgs)
		}
		if hasMsg("e2e-msg-2") {
			t.Fatalf("expected e2e-msg-2 to be throttled (1/sec), got %v", chatMsgs)
		}
		time.Sleep(time.Until(chatStart.Add(1150 * time.Millisecond)))
		_ = wsB.sendEnc(encodeChatMsg("e2e-msg-3"))
		endChat2 := time.Now().Add(500 * time.Millisecond)
		for time.Now().Before(endChat2) && !hasMsg("e2e-msg-3") {
			_, _ = readSnapAndEvents(150 * time.Millisecond)
		}
		if !hasMsg("e2e-msg-3") {
			t.Fatalf("expected e2e-msg-3 after throttle window, got %v", chatMsgs)
		}

		// Idle 2s input stop check
		endMove := time.Now().Add(350 * time.Millisecond)
		for time.Now().Before(endMove) {
			_ = wsB.sendEnc(encodeInputMsg(inSeq, lastSnapSeq, 400, 0, 0))
			inSeq++
			_, _ = readSnapAndEvents(60 * time.Millisecond)
		}
		lastInputAt := time.Now()
		var posAt215, posAt265 [2]float64
		has215, has265 := false, false
		for time.Since(lastInputAt) < 2800*time.Millisecond {
			s, ok := readSnapAndEvents(100 * time.Millisecond)
			if !ok {
				continue
			}
			elapsed := time.Since(lastInputAt)
			vx := float64(s.viewXQ) * wsB.posQ
			vy := float64(s.viewYQ) * wsB.posQ
			if !has215 && elapsed >= 2150*time.Millisecond {
				posAt215 = [2]float64{vx, vy}
				has215 = true
			}
			if !has265 && elapsed >= 2650*time.Millisecond {
				posAt265 = [2]float64{vx, vy}
				has265 = true
			}
		}
		if !has215 || !has265 {
			t.Fatalf("did not capture idle centroid samples (has215=%v has265=%v)", has215, has265)
		}
		dx := posAt265[0] - posAt215[0]
		dy := posAt265[1] - posAt215[1]
		drift := dx*dx + dy*dy
		if drift > 40*40 {
			t.Fatalf("expected player to stop after 2s idle input, drifted sqrt(%.1f) px", drift)
		}

		if !gotLeaderboard {
			t.Fatal("expected non-empty EVT_LEADERBOARD")
		}
		if !gotStats {
			t.Fatal("expected valid EVT_STATS JSON")
		}
	})
}
