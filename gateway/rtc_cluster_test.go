package main

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

func TestWebRTCP2POfferDisabledAndRoundtrip(t *testing.T) {
	v2Dir, _ := filepath.Abs("..")
	simBin := filepath.Join(v2Dir, "target", "release", "agar2-v2-sim.exe")
	if _, err := os.Stat(simBin); err != nil {
		t.Skipf("sim binary not built yet: %v", err)
	}

	// Free port for sim
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	simAddr := ln.Addr().String()
	_ = ln.Close()

	cmd := exec.Command(simBin,
		"--serve",
		"--node-name", "rtc-test-sim",
		"--listen", simAddr,
		"--bots", "5",
		"--config", filepath.Join(v2Dir, "data", "world.json"),
		"--bots-config", filepath.Join(v2Dir, "data", "bots", "behavior.json"),
		"--bots-names", filepath.Join(v2Dir, "data", "bots", "names.txt"),
		"--bots-skins", filepath.Join(v2Dir, "data", "bots", "skins"),
		"--web-skins", filepath.Join(v2Dir, "web", "skins"),
	)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = cmd.Process.Kill(); _, _ = cmd.Process.Wait() }()

	router := NewSimRouter(simAddr, "", "rtc-gw", false)
	router.Start()
	defer router.Stop()
	waitForTrue(t, 5*time.Second, router.IsConnected, "router connected to sim")

	p2p := NewP2PManager(false, []string{"stun:stun.l.google.com:19302"})
	auth, _ := NewAdminAuth("pw")
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(filepath.Join(v2Dir, "data"), filepath.Join(v2Dir, "web"), ServicesConfig{RateLimitFramesPerSec: 120}, router, p2p, auth, st, NewIPConnTracker(8), "")
	ts := httptest.NewServer(mux)
	defer ts.Close()

	// 1. Disabled -> 403
	resp, err := http.Post(ts.URL+"/rtc-offer", "application/json", bytes.NewBufferString(`{"type":"offer","sdp":"v=0"}`))
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("expected 403 when p2p disabled, got %d", resp.StatusCode)
	}

	// 2. Enable P2P -> real WebRTC DataChannel handshake with agar2-v2-sim
	p2p.SetEnabled(true)
	se := webrtc.SettingEngine{}
	se.SetICETimeouts(5*time.Second, 10*time.Second, 2*time.Second)
	clientAPI := webrtc.NewAPI(webrtc.WithSettingEngine(se))
	pc, err := clientAPI.NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = pc.Close() }()

	dc, err := pc.CreateDataChannel("agar2", nil)
	if err != nil {
		t.Fatal(err)
	}
	opened := make(chan struct{}, 1)
	msgs := make(chan []byte, 16)
	dc.OnOpen(func() {
		select {
		case opened <- struct{}{}:
		default:
		}
	})
	dc.OnMessage(func(m webrtc.DataChannelMessage) {
		cp := make([]byte, len(m.Data))
		copy(cp, m.Data)
		msgs <- cp
	})

	offer, err := pc.CreateOffer(nil)
	if err != nil {
		t.Fatal(err)
	}
	gather := webrtc.GatheringCompletePromise(pc)
	if err := pc.SetLocalDescription(offer); err != nil {
		t.Fatal(err)
	}
	select {
	case <-gather:
	case <-time.After(3 * time.Second):
	}
	reqBody, _ := json.Marshal(map[string]string{"type": "offer", "sdp": pc.LocalDescription().SDP})
	resp, err = http.Post(ts.URL+"/rtc-offer", "application/json", bytes.NewReader(reqBody))
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200 from /rtc-offer, got %d", resp.StatusCode)
	}
	var ans webrtc.SessionDescription
	if err := json.NewDecoder(resp.Body).Decode(&ans); err != nil {
		t.Fatal(err)
	}
	if err := pc.SetRemoteDescription(ans); err != nil {
		t.Fatal(err)
	}

	select {
	case <-opened:
	case <-time.After(6 * time.Second):
		t.Fatal("timed out waiting for WebRTC DataChannel open")
	}

	// Send plaintext CLIENT-WIRE v2 HELLO
	hello := buildTestHello(0x5AF3C0DE, 0x1122334455667788, 0)
	if err := dc.Send(hello); err != nil {
		t.Fatal(err)
	}
	select {
	case welcome := <-msgs:
		if len(welcome) < 40 || welcome[3] != 0x10 {
			t.Fatalf("expected OP_WELCOME (0x10), got len=%d op=0x%x", len(welcome), welcome[3])
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for OP_WELCOME over WebRTC DataChannel")
	}
	if st.p2pActiveConns.Load() < 1 {
		t.Fatalf("expected p2pActiveConns >= 1, got %d", st.p2pActiveConns.Load())
	}
}

func TestLiveMasterSlaveDynamicSwitch(t *testing.T) {
	v2Dir, _ := filepath.Abs("..")
	simBin := filepath.Join(v2Dir, "target", "release", "agar2-v2-sim.exe")
	if _, err := os.Stat(simBin); err != nil {
		t.Skipf("sim binary not built yet: %v", err)
	}

	freePort := func() string {
		l, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		a := l.Addr().String()
		_ = l.Close()
		return a
	}
	primAddr := freePort()
	secAddr := freePort()

	startSim := func(addr, role, name string) *exec.Cmd {
		c := exec.Command(simBin,
			"--serve",
			"--role", role,
			"--node-name", name,
			"--listen", addr,
			"--bots", "5",
			"--config", filepath.Join(v2Dir, "data", "world.json"),
			"--bots-config", filepath.Join(v2Dir, "data", "bots", "behavior.json"),
			"--bots-names", filepath.Join(v2Dir, "data", "bots", "names.txt"),
			"--bots-skins", filepath.Join(v2Dir, "data", "bots", "skins"),
			"--web-skins", filepath.Join(v2Dir, "web", "skins"),
		)
		if err := c.Start(); err != nil {
			t.Fatal(err)
		}
		return c
	}

	pCmd := startSim(primAddr, "primary", "sim-a")
	defer func() { _ = pCmd.Process.Kill(); _, _ = pCmd.Process.Wait() }()
	sCmd := startSim(secAddr, "standby", "sim-b")
	defer func() { _ = sCmd.Process.Kill(); _, _ = sCmd.Process.Wait() }()

	router := NewSimRouter(primAddr, secAddr, "cluster-gw", true)
	router.Start()
	defer router.Stop()

	waitForTrue(t, 5*time.Second, func() bool {
		ns := router.NodeStatuses()
		return len(ns) == 2 && ns[0].Connected && ns[1].Connected
	}, "both primary and secondary connected")

	// Wait briefly for primary to advance a few ticks and emit metrics
	time.Sleep(400 * time.Millisecond)

	// Planned switch: primary -> secondary
	if err := router.SwitchActive("secondary"); err != nil {
		t.Fatalf("SwitchActive(secondary) failed: %v", err)
	}
	if router.ActiveKey() != "secondary" {
		t.Fatalf("expected active=secondary, got %s", router.ActiveKey())
	}
	if router.LastCheckpointBytes() <= 100 {
		t.Fatalf("expected checkpoint bytes > 100, got %d", router.LastCheckpointBytes())
	}

	// Verify secondary actually advances ticks after taking over
	time.Sleep(1200 * time.Millisecond)
	ns := router.NodeStatuses()
	if ns[1].Metrics.Frozen || ns[1].Metrics.Tick == 0 {
		t.Fatalf("expected secondary active & ticking, got %+v", ns[1].Metrics)
	}

	// Switch back: secondary -> primary
	if err := router.SwitchActive("primary"); err != nil {
		t.Fatalf("SwitchActive(primary) failed: %v", err)
	}
	if router.ActiveKey() != "primary" {
		t.Fatalf("expected active=primary, got %s", router.ActiveKey())
	}
	time.Sleep(1200 * time.Millisecond)
	ns = router.NodeStatuses()
	if ns[0].Metrics.Frozen || ns[0].Metrics.Role != "active" {
		t.Fatalf("expected primary resumed active, got %+v", ns[0].Metrics)
	}
	if !ns[1].Metrics.Frozen {
		t.Fatalf("expected secondary frozen in standby after switch back, got %+v", ns[1].Metrics)
	}
	fmt.Printf("[cluster-test] handoff ok: cp=%d bytes, primary tick=%d, secondary standby tick=%d\n",
		router.LastCheckpointBytes(), ns[0].Metrics.Tick, ns[1].Metrics.Tick)
}

func waitForTrue(t *testing.T, timeout time.Duration, fn func() bool, desc string) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if fn() {
			return
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for: %s", desc)
}

func buildTestHello(magic uint32, clientRand uint64, reconnectTok uint64) []byte {
	var cBuf [8]byte
	binary.BigEndian.PutUint64(cBuf[:], clientRand)
	proof := wireComputeProof(clientRand, magic)
	out := make([]byte, 3+22)
	out[0] = 0
	out[1] = 0
	out[2] = 0
	out[3] = 0x00 // OP_HELLO
	out[4] = 2    // PROTO_VERSION
	copy(out[5:13], cBuf[:])
	binary.BigEndian.PutUint32(out[13:17], proof)
	binary.BigEndian.PutUint64(out[17:25], reconnectTok)
	return out
}

type foWSClient struct {
	conn net.Conn
	br   *bufio.Reader
}

func dialFailoverWS(t *testing.T, wsURL string) *foWSClient {
	t.Helper()
	addr := strings.TrimPrefix(wsURL, "http://")
	addr = strings.TrimPrefix(addr, "ws://")
	conn, err := net.DialTimeout("tcp", addr, 3*time.Second)
	if err != nil {
		t.Fatalf("dial ws %s: %v", addr, err)
	}
	key := base64.StdEncoding.EncodeToString([]byte("failover-testkey"))
	req := fmt.Sprintf("GET /ws HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\nOrigin: http://127.0.0.1\r\n\r\n", addr, key)
	if _, err := conn.Write([]byte(req)); err != nil {
		_ = conn.Close()
		t.Fatalf("ws handshake write: %v", err)
	}
	br := bufio.NewReaderSize(conn, 4096)
	resp, err := http.ReadResponse(br, nil)
	if err != nil || resp.StatusCode != 101 {
		_ = conn.Close()
		t.Fatalf("ws upgrade failed: resp=%v err=%v", resp, err)
	}
	return &foWSClient{conn: conn, br: br}
}

func (c *foWSClient) writeBin(payload []byte) error {
	n := len(payload)
	hdr := make([]byte, 0, 14)
	hdr = append(hdr, 0x82)
	if n < 126 {
		hdr = append(hdr, 0x80|byte(n))
	} else if n < 65536 {
		hdr = append(hdr, 0x80|126, byte(n>>8), byte(n))
	} else {
		var l [8]byte
		binary.BigEndian.PutUint64(l[:], uint64(n))
		hdr = append(hdr, 0x80|127)
		hdr = append(hdr, l[:]...)
	}
	mask := [4]byte{0x12, 0x34, 0x56, 0x78}
	hdr = append(hdr, mask[:]...)
	buf := make([]byte, len(hdr)+n)
	copy(buf, hdr)
	for i := 0; i < n; i++ {
		buf[len(hdr)+i] = payload[i] ^ mask[i&3]
	}
	_ = c.conn.SetWriteDeadline(time.Now().Add(3 * time.Second))
	_, err := c.conn.Write(buf)
	return err
}

func (c *foWSClient) readFrame(timeout time.Duration) (opcode byte, payload []byte, closeCode uint16, err error) {
	_ = c.conn.SetReadDeadline(time.Now().Add(timeout))
	var h2 [2]byte
	if _, err = io.ReadFull(c.br, h2[:]); err != nil {
		return 0, nil, 0, err
	}
	opcode = h2[0] & 0x0F
	masked := h2[1]&0x80 != 0
	plen := uint64(h2[1] & 0x7F)
	switch plen {
	case 126:
		var b [2]byte
		if _, err = io.ReadFull(c.br, b[:]); err != nil {
			return 0, nil, 0, err
		}
		plen = uint64(binary.BigEndian.Uint16(b[:]))
	case 127:
		var b [8]byte
		if _, err = io.ReadFull(c.br, b[:]); err != nil {
			return 0, nil, 0, err
		}
		plen = binary.BigEndian.Uint64(b[:])
	}
	var mask [4]byte
	if masked {
		if _, err = io.ReadFull(c.br, mask[:]); err != nil {
			return 0, nil, 0, err
		}
	}
	payload = make([]byte, plen)
	if _, err = io.ReadFull(c.br, payload); err != nil {
		return 0, nil, 0, err
	}
	if masked {
		for i := range payload {
			payload[i] ^= mask[i&3]
		}
	}
	if opcode == 0x08 && len(payload) >= 2 {
		closeCode = binary.BigEndian.Uint16(payload[:2])
	}
	return opcode, payload, closeCode, nil
}

type foCipher struct {
	key      [32]byte
	encodeOp [256]byte
	decodeOp [256]byte
}

func newFoCipher(cRand, sRand uint64, seed uint32) *foCipher {
	var mat [20]byte
	binary.BigEndian.PutUint64(mat[0:8], cRand)
	binary.BigEndian.PutUint64(mat[8:16], sRand)
	binary.BigEndian.PutUint32(mat[16:20], seed)
	key := sha256.Sum256(mat[:])
	var c foCipher
	c.key = key
	for i := 0; i < 256; i++ {
		c.encodeOp[i] = byte(i)
	}
	var shufIn [39]byte
	copy(shufIn[0:32], key[:])
	copy(shufIn[32:39], "shuffle")
	shufSeed := sha256.Sum256(shufIn[:])
	var counter uint32
	var block [32]byte
	pos := 32
	nextU32 := func() uint32 {
		if pos+4 > 32 {
			var b [36]byte
			copy(b[0:32], shufSeed[:])
			binary.BigEndian.PutUint32(b[32:36], counter)
			block = sha256.Sum256(b[:])
			counter++
			pos = 0
		}
		v := binary.BigEndian.Uint32(block[pos : pos+4])
		pos += 4
		return v
	}
	for i := 255; i >= 1; i-- {
		j := int(nextU32() % uint32(i+1))
		c.encodeOp[i], c.encodeOp[j] = c.encodeOp[j], c.encodeOp[i]
	}
	for canon, wire := range c.encodeOp {
		c.decodeOp[wire] = byte(canon)
	}
	return &c
}

func (c *foCipher) xorStream(seq uint16, pay []byte) {
	var inBuf [38]byte
	copy(inBuf[0:32], c.key[:])
	binary.BigEndian.PutUint16(inBuf[32:34], seq)
	var chunk uint32
	for pos := 0; pos < len(pay); chunk++ {
		binary.BigEndian.PutUint32(inBuf[34:38], chunk)
		ks := sha256.Sum256(inBuf[:])
		end := pos + 32
		if end > len(pay) {
			end = len(pay)
		}
		for i := pos; i < end; i++ {
			pay[i] ^= ks[i-pos]
		}
		pos = end
	}
}

func (c *foCipher) encode(seq uint16, plain []byte) []byte {
	target := len(plain)
	for _, b := range []int{32, 64, 128, 256, 512, 1024, 2048} {
		if b >= len(plain) {
			target = b
			break
		}
	}
	pay := make([]byte, target)
	copy(pay, plain)
	pay[0] = c.encodeOp[pay[0]]
	c.xorStream(seq, pay)
	frame := make([]byte, 3+len(pay))
	frame[0] = 0x01
	binary.BigEndian.PutUint16(frame[1:3], seq)
	copy(frame[3:], pay)
	return frame
}

func (c *foCipher) decode(raw []byte) ([]byte, bool) {
	if len(raw) < 4 || raw[0]&0x01 == 0 {
		return nil, false
	}
	seq := binary.BigEndian.Uint16(raw[1:3])
	pay := make([]byte, len(raw)-3)
	copy(pay, raw[3:])
	c.xorStream(seq, pay)
	pay[0] = c.decodeOp[pay[0]]
	return pay, true
}

func readFoVarint(data []byte, pos int) (uint64, int, bool) {
	var res uint64
	var shift uint
	for pos < len(data) {
		b := data[pos]
		pos++
		res |= uint64(b&0x7F) << shift
		if b&0x80 == 0 {
			return res, pos, true
		}
		shift += 7
	}
	return 0, pos, false
}

func parseFoWelcome(raw []byte) (sRand uint64, seed uint32, ownPid uint64, tok uint64, resumed bool, ok bool) {
	if len(raw) < 3+37+9 || raw[3] != 0x10 {
		return 0, 0, 0, 0, false, false
	}
	p := raw[3:]
	sRand = binary.BigEndian.Uint64(p[1:9])
	seed = binary.BigEndian.Uint32(p[9:13])
	pos := 37
	ownPid, pos, ok = readFoVarint(p, pos)
	if !ok || pos+9 > len(p) {
		return 0, 0, 0, 0, false, false
	}
	tok = binary.BigEndian.Uint64(p[pos : pos+8])
	resumed = p[pos+8] != 0
	return sRand, seed, ownPid, tok, resumed, true
}

func foSnapHasMine(pay []byte) bool {
	if len(pay) < 14 || pay[0] != 0x11 {
		return false
	}
	cnt := int(binary.BigEndian.Uint16(pay[12:14]))
	pos := 14
	for i := 0; i < cnt; i++ {
		var ok bool
		_, pos, ok = readFoVarint(pay, pos)
		if !ok || pos >= len(pay) {
			return false
		}
		eflags := pay[pos]
		pos++
		if eflags&0x08 != 0 {
			return true
		}
		if eflags&0x04 != 0 {
			_, pos, ok = readFoVarint(pay, pos)
			if !ok {
				return false
			}
		}
		if pos+4 > len(pay) {
			return false
		}
		pos += 4
		_, pos, ok = readFoVarint(pay, pos)
		if !ok {
			return false
		}
	}
	return false
}

func TestSuddenCrashAutoFailoverUserImpact(t *testing.T) {
	v2Dir, _ := filepath.Abs("..")
	simBin := filepath.Join(v2Dir, "target", "release", "agar2-v2-sim.exe")
	if _, err := os.Stat(simBin); err != nil {
		t.Skipf("sim binary not built yet: %v", err)
	}

	freePort := func() string {
		l, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		a := l.Addr().String()
		_ = l.Close()
		return a
	}
	primAddr := freePort()
	secAddr := freePort()

	startSim := func(addr, role, name string) *exec.Cmd {
		c := exec.Command(simBin,
			"--serve",
			"--role", role,
			"--node-name", name,
			"--listen", addr,
			"--bots", "5",
			"--checkpoint-ticks", "20",
			"--config", filepath.Join(v2Dir, "data", "world.json"),
			"--bots-config", filepath.Join(v2Dir, "data", "bots", "behavior.json"),
			"--bots-names", filepath.Join(v2Dir, "data", "bots", "names.txt"),
			"--bots-skins", filepath.Join(v2Dir, "data", "bots", "skins"),
			"--web-skins", filepath.Join(v2Dir, "web", "skins"),
		)
		if err := c.Start(); err != nil {
			t.Fatal(err)
		}
		return c
	}

	pCmd := startSim(primAddr, "primary", "fo-primary")
	pAlive := true
	defer func() {
		if pAlive && pCmd != nil && pCmd.Process != nil {
			_ = pCmd.Process.Kill()
			_, _ = pCmd.Process.Wait()
		}
	}()
	sCmd := startSim(secAddr, "standby", "fo-secondary")
	sAlive := true
	defer func() {
		if sAlive && sCmd != nil && sCmd.Process != nil {
			_ = sCmd.Process.Kill()
			_, _ = sCmd.Process.Wait()
		}
	}()

	router := NewSimRouter(primAddr, secAddr, "failover-gw", true)
	router.Start()
	defer router.Stop()
	waitForTrue(t, 5*time.Second, func() bool {
		ns := router.NodeStatuses()
		return len(ns) == 2 && ns[0].Connected && ns[1].Connected
	}, "both primary and secondary connected")

	p2p := NewP2PManager(false, nil)
	auth, _ := NewAdminAuth("pw")
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(filepath.Join(v2Dir, "data"), filepath.Join(v2Dir, "web"), ServicesConfig{RateLimitFramesPerSec: 200}, router, p2p, auth, st, NewIPConnTracker(16), "")
	ts := httptest.NewServer(mux)
	defer ts.Close()

	// 1. Connect encrypted player & join
	c1 := dialFailoverWS(t, ts.URL)
	defer func() { _ = c1.conn.Close() }()
	cRand := uint64(0x1122334455667788)
	if err := c1.writeBin(buildTestHello(0x5AF3C0DE, cRand, 0)); err != nil {
		t.Fatal(err)
	}
	_, wraw, _, err := c1.readFrame(4 * time.Second)
	if err != nil {
		t.Fatalf("read initial welcome: %v", err)
	}
	sRand, seed, origPid, tok, resumed, ok := parseFoWelcome(wraw)
	if !ok || resumed || tok == 0 {
		t.Fatalf("unexpected initial welcome: ok=%v pid=%d tok=%d resumed=%v", ok, origPid, tok, resumed)
	}
	cipher1 := newFoCipher(cRand, sRand, seed)
	name := []byte("FailoverTester")
	join := append([]byte{0x01, 0, byte(len(name))}, name...)
	join = append(join, 0) // no skin
	if err := c1.writeBin(cipher1.encode(1, join)); err != nil {
		t.Fatal(err)
	}
	waitMine := func(cl *foWSClient, cp *foCipher, label string) {
		deadline := time.Now().Add(5 * time.Second)
		for time.Now().Before(deadline) {
			op, pay, _, rerr := cl.readFrame(2 * time.Second)
			if rerr != nil {
				t.Fatalf("%s read frame: %v", label, rerr)
			}
			if op != 0x02 {
				continue
			}
			if dec, ok := cp.decode(pay); ok && foSnapHasMine(dec) {
				return
			}
		}
		t.Fatalf("%s timed out waiting for OP_SNAPSHOT with is_mine", label)
	}
	waitMine(c1, cipher1, "initial join")

	// Wait for warm checkpoint that includes our joined player
	prevCPAt := router.lastCheckpointAt.Load()
	waitForTrue(t, 4*time.Second, func() bool {
		return router.LastCheckpointBytes() > 100 && router.lastCheckpointAt.Load() >= prevCPAt
	}, "warm checkpoint after player join")
	time.Sleep(700 * time.Millisecond)
	cpBytes := router.LastCheckpointBytes()

	waitClose4010 := func(cl *foWSClient, label string) {
		deadline := time.Now().Add(5 * time.Second)
		for time.Now().Before(deadline) {
			op, _, code, rerr := cl.readFrame(2 * time.Second)
			if rerr != nil {
				t.Fatalf("%s expected WS close 4010, got err=%v", label, rerr)
			}
			if op == 0x08 {
				if code != 4010 {
					t.Fatalf("%s expected WS close code 4010 (migrating), got %d", label, code)
				}
				return
			}
		}
		t.Fatalf("%s timed out waiting for WS close 4010", label)
	}

	resumeWithToken := func(label string, expectedNode string) (*foWSClient, *foCipher) {
		if router.ActiveKey() != expectedNode {
			t.Fatalf("%s expected active=%s, got %s", label, expectedNode, router.ActiveKey())
		}
		cl := dialFailoverWS(t, ts.URL)
		cr := uint64(0xAABBCCDDEEFF0011)
		if err := cl.writeBin(buildTestHello(0x5AF3C0DE, cr, tok)); err != nil {
			_ = cl.conn.Close()
			t.Fatalf("%s write reconnect hello: %v", label, err)
		}
		_, wr, _, rerr := cl.readFrame(4 * time.Second)
		if rerr != nil {
			_ = cl.conn.Close()
			t.Fatalf("%s read reconnect welcome: %v", label, rerr)
		}
		sr, sd, pid, tok2, res, ok := parseFoWelcome(wr)
		if !ok || !res || pid != origPid || tok2 != tok {
			_ = cl.conn.Close()
			t.Fatalf("%s unexpected resume welcome: ok=%v res=%v pid=%d(want %d) tok match=%v", label, ok, res, pid, origPid, tok2 == tok)
		}
		cp := newFoCipher(cr, sr, sd)
		waitMine(cl, cp, label+" mine snapshot")
		return cl, cp
	}

	// Phase A: Sudden Kill() of Primary Master
	tKill1 := time.Now()
	_ = pCmd.Process.Kill()
	_, _ = pCmd.Process.Wait()
	pAlive = false

	waitClose4010(c1, "phase-A primary-kill")
	tClose1 := time.Since(tKill1)
	c2, _ := resumeWithToken("phase-A primary-kill", "secondary")
	tResume1 := time.Since(tKill1)
	defer func() { _ = c2.conn.Close() }()

	// Phase B: Bring replacement standby primary online, wait for warm checkpoint from active slave, then Kill() active slave
	pCmd2 := startSim(primAddr, "standby", "fo-primary-reborn")
	defer func() {
		if pCmd2 != nil && pCmd2.Process != nil {
			_ = pCmd2.Process.Kill()
			_, _ = pCmd2.Process.Wait()
		}
	}()
	waitForTrue(t, 8*time.Second, func() bool {
		ns := router.NodeStatuses()
		return len(ns) == 2 && ns[0].Connected && ns[1].Connected
	}, "replacement standby primary connected")
	time.Sleep(850 * time.Millisecond)

	tKill2 := time.Now()
	_ = sCmd.Process.Kill()
	_, _ = sCmd.Process.Wait()
	sAlive = false

	waitClose4010(c2, "phase-B slave-kill")
	tClose2 := time.Since(tKill2)
	c3, _ := resumeWithToken("phase-B slave-kill", "primary")
	tResume2 := time.Since(tKill2)
	_ = c3.conn.Close()

	fmt.Printf("[failover-impact] primary-kill: close=%v resume=%v | slave-kill: close=%v resume=%v | cp=%d bytes | pid=%d resumed=true is_mine=true\n",
		tClose1.Round(time.Millisecond), tResume1.Round(time.Millisecond),
		tClose2.Round(time.Millisecond), tResume2.Round(time.Millisecond),
		cpBytes, origPid)
}
