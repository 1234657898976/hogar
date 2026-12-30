package main

import (
	"bufio"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"math"
	mrand "math/rand"
	"net"
	"net/http"
	"net/url"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

type wsConn struct {
	conn net.Conn
	br   *bufio.Reader
	wmu  sync.Mutex
}

func dialWS(rawURL, localIP, origin string) (*wsConn, error) {
	u, err := url.Parse(rawURL)
	if err != nil {
		return nil, err
	}
	host := u.Host
	if !strings.Contains(host, ":") {
		if u.Scheme == "wss" {
			host += ":443"
		} else {
			host += ":80"
		}
	}
	d := net.Dialer{Timeout: 8 * time.Second}
	if localIP != "" {
		d.LocalAddr = &net.TCPAddr{IP: net.ParseIP(localIP)}
	}
	var c net.Conn
	if u.Scheme == "wss" {
		c, err = tls.DialWithDialer(&d, "tcp", host, &tls.Config{ServerName: u.Hostname()})
	} else {
		c, err = d.Dial("tcp", host)
	}
	if err != nil {
		return nil, err
	}
	if tc, ok := c.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
	}
	var keyBytes [16]byte
	_, _ = rand.Read(keyBytes[:])
	key := base64.StdEncoding.EncodeToString(keyBytes[:])
	path := u.RequestURI()
	if path == "" {
		path = "/ws"
	}
	req := fmt.Sprintf("GET %s HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\nOrigin: %s\r\n\r\n",
		path, u.Host, key, origin)
	_ = c.SetDeadline(time.Now().Add(10 * time.Second))
	if _, err := c.Write([]byte(req)); err != nil {
		_ = c.Close()
		return nil, err
	}
	br := bufio.NewReaderSize(c, 4096)
	resp, err := http.ReadResponse(br, nil)
	if err != nil {
		_ = c.Close()
		return nil, err
	}
	if resp.StatusCode != 101 {
		_ = c.Close()
		return nil, fmt.Errorf("ws upgrade failed: %d", resp.StatusCode)
	}
	_ = c.SetDeadline(time.Time{})
	return &wsConn{conn: c, br: br}, nil
}

func (w *wsConn) Close() error {
	return w.conn.Close()
}

func (w *wsConn) writeBinary(payload []byte) error {
	n := len(payload)
	hdr := make([]byte, 0, 14)
	hdr = append(hdr, 0x82) // FIN + binary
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
	var mask [4]byte
	mask[0] = 0x3A
	mask[1] = 0x5C
	mask[2] = 0x91
	mask[3] = 0xE7
	hdr = append(hdr, mask[:]...)
	buf := make([]byte, len(hdr)+n)
	copy(buf, hdr)
	for i := 0; i < n; i++ {
		buf[len(hdr)+i] = payload[i] ^ mask[i&3]
	}
	w.wmu.Lock()
	_ = w.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	_, err := w.conn.Write(buf)
	w.wmu.Unlock()
	return err
}

func (w *wsConn) readMessage(deadline time.Time) ([]byte, error) {
	_ = w.conn.SetReadDeadline(deadline)
	for {
		var h2 [2]byte
		if _, err := io.ReadFull(w.br, h2[:]); err != nil {
			return nil, err
		}
		opcode := h2[0] & 0x0F
		masked := h2[1]&0x80 != 0
		plen := uint64(h2[1] & 0x7F)
		switch plen {
		case 126:
			var b [2]byte
			if _, err := io.ReadFull(w.br, b[:]); err != nil {
				return nil, err
			}
			plen = uint64(binary.BigEndian.Uint16(b[:]))
		case 127:
			var b [8]byte
			if _, err := io.ReadFull(w.br, b[:]); err != nil {
				return nil, err
			}
			plen = binary.BigEndian.Uint64(b[:])
		}
		if plen > 65536 {
			return nil, errors.New("ws frame too large")
		}
		var mask [4]byte
		if masked {
			if _, err := io.ReadFull(w.br, mask[:]); err != nil {
				return nil, err
			}
		}
		data := make([]byte, plen)
		if plen > 0 {
			if _, err := io.ReadFull(w.br, data); err != nil {
				return nil, err
			}
		}
		if masked {
			for i := range data {
				data[i] ^= mask[i&3]
			}
		}
		switch opcode {
		case 0x08:
			return nil, io.EOF
		case 0x09: // ping -> pong
			w.wmu.Lock()
			pong := []byte{0x8A, 0x80, 0, 0, 0, 0}
			_, _ = w.conn.Write(pong)
			w.wmu.Unlock()
			continue
		case 0x0A: // pong
			continue
		case 0x02, 0x01, 0x00:
			return data, nil
		}
	}
}

const (
	protoVersion      byte = 2
	frameObfuscated   byte = 0x01
	opHello           byte = 0x00
	opJoin            byte = 0x01
	opInput           byte = 0x03
	opPing            byte = 0x04
	opWelcome         byte = 0x10
	opSnapshot        byte = 0x11
	opEvent           byte = 0x12
	opPong            byte = 0x13
	opClose           byte = 0x14
	evtDeath          byte = 4
	snapFlagHasRem    byte = 0x04
	eflagHasOwner     byte = 0x10
	eflagIsMine       byte = 0x08
)

var buckets = []int{32, 64, 128, 256, 512, 1024, 2048}

func computeProof(clientRandom uint64, netMagic uint32) uint32 {
	var buf [12]byte
	binary.BigEndian.PutUint64(buf[0:8], clientRandom)
	binary.BigEndian.PutUint32(buf[8:12], netMagic)
	h := sha256.Sum256(buf[:])
	return binary.BigEndian.Uint32(h[0:4])
}

type sessionCipher struct {
	sessionKey    [32]byte
	encodeOp      [256]byte
	decodeOp      [256]byte
	debugIdentity bool
}

func newSessionCipher(clientRandom, serverRandom uint64, sessionSeed uint32, debug bool) *sessionCipher {
	var mat [20]byte
	binary.BigEndian.PutUint64(mat[0:8], clientRandom)
	binary.BigEndian.PutUint64(mat[8:16], serverRandom)
	binary.BigEndian.PutUint32(mat[16:20], sessionSeed)
	key := sha256.Sum256(mat[:])

	var c sessionCipher
	c.sessionKey = key
	c.debugIdentity = debug
	for i := 0; i < 256; i++ {
		c.encodeOp[i] = byte(i)
		c.decodeOp[i] = byte(i)
	}
	if debug {
		return &c
	}

	var shufIn [39]byte
	copy(shufIn[0:32], key[:])
	copy(shufIn[32:39], "shuffle")
	shuffleSeed := sha256.Sum256(shufIn[:])

	var counter uint32
	var block [32]byte
	blockPos := 32
	nextU32 := func() uint32 {
		if blockPos+4 > 32 {
			var inBuf [36]byte
			copy(inBuf[0:32], shuffleSeed[:])
			binary.BigEndian.PutUint32(inBuf[32:36], counter)
			block = sha256.Sum256(inBuf[:])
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
	for canon, wire := range c.encodeOp {
		c.decodeOp[wire] = byte(canon)
	}
	return &c
}

func (c *sessionCipher) applyKeystream(seq uint16, data []byte) {
	if c.debugIdentity {
		return
	}
	var inBuf [38]byte
	copy(inBuf[0:32], c.sessionKey[:])
	binary.BigEndian.PutUint16(inBuf[32:34], seq)
	var chunk uint32
	for pos := 0; pos < len(data); chunk++ {
		binary.BigEndian.PutUint32(inBuf[34:38], chunk)
		ks := sha256.Sum256(inBuf[:])
		end := pos + 32
		if end > len(data) {
			end = len(data)
		}
		for i := pos; i < end; i++ {
			data[i] ^= ks[i-pos]
		}
		pos = end
	}
}

func (c *sessionCipher) encodeFrame(seq uint16, plain []byte) []byte {
	target := len(plain)
	for _, b := range buckets {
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
	frame[0] = frameObfuscated
	binary.BigEndian.PutUint16(frame[1:3], seq)
	copy(frame[3:], payload)
	return frame
}

func (c *sessionCipher) decodeFrame(raw []byte) (uint16, []byte, bool) {
	if len(raw) < 4 || raw[0]&frameObfuscated == 0 {
		return 0, nil, false
	}
	seq := binary.BigEndian.Uint16(raw[1:3])
	pay := make([]byte, len(raw)-3)
	copy(pay, raw[3:])
	c.applyKeystream(seq, pay)
	pay[0] = c.decodeOp[pay[0]]
	return seq, pay, true
}

func readVarint(data []byte, pos int) (uint64, int, bool) {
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
		if shift >= 64 {
			return 0, pos, false
		}
	}
	return 0, pos, false
}

func encodeHelloPlain(clientRandom uint64, proof uint32) []byte {
	out := make([]byte, 3+22)
	out[0] = 0 // plaintext
	binary.BigEndian.PutUint16(out[1:3], 0)
	out[3] = opHello
	out[4] = protoVersion
	binary.BigEndian.PutUint64(out[5:13], clientRandom)
	binary.BigEndian.PutUint32(out[13:17], proof)
	binary.BigEndian.PutUint64(out[17:25], 0) // reconnect_token
	return out
}

func encodeJoinPlain(name string) []byte {
	nb := []byte(name)
	if len(nb) > 15 {
		nb = nb[:15]
	}
	out := make([]byte, 4+len(nb))
	out[0] = opJoin
	out[1] = 0 // no spawn target
	out[2] = byte(len(nb))
	copy(out[3:3+len(nb)], nb)
	out[3+len(nb)] = 0 // SkinSpec::None
	return out
}

func encodeInputPlain(seq, ack uint16, dx, dy int16, actions byte) []byte {
	var out [10]byte
	out[0] = opInput
	binary.BigEndian.PutUint16(out[1:3], seq)
	binary.BigEndian.PutUint16(out[3:5], ack)
	binary.BigEndian.PutUint16(out[5:7], uint16(dx))
	binary.BigEndian.PutUint16(out[7:9], uint16(dy))
	out[9] = actions
	return out[:]
}

func encodePingPlain(ts uint32) []byte {
	var out [5]byte
	out[0] = opPing
	binary.BigEndian.PutUint32(out[1:5], ts)
	return out[:]
}

func parseSnapshot(pay []byte) (seq uint16, entities int, hasMine bool, ok bool) {
	if len(pay) < 14 || pay[0] != opSnapshot {
		return 0, 0, false, false
	}
	seq = binary.BigEndian.Uint16(pay[1:3])
	flags := pay[3]
	entCount := int(binary.BigEndian.Uint16(pay[12:14]))
	pos := 14
	for i := 0; i < entCount; i++ {
		_, pos, ok = readVarint(pay, pos)
		if !ok || pos >= len(pay) {
			return seq, i, hasMine, false
		}
		eflags := pay[pos]
		pos++
		if eflags&eflagIsMine != 0 {
			hasMine = true
		}
		if eflags&eflagHasOwner != 0 {
			_, pos, ok = readVarint(pay, pos)
			if !ok {
				return seq, i, hasMine, false
			}
		}
		if pos+4 > len(pay) {
			return seq, i, hasMine, false
		}
		pos += 4 // dx, dy
		_, pos, ok = readVarint(pay, pos)
		if !ok {
			return seq, i, hasMine, false
		}
	}
	if flags&snapFlagHasRem != 0 && pos+2 <= len(pay) {
		// valid removed section present
	}
	return seq, entCount, hasMine, true
}

type loadStats struct {
	dialOK       atomic.Int64
	dialFail     atomic.Int64
	active       atomic.Int64
	welcomeOK    atomic.Int64
	inputsSent   atomic.Uint64
	snapsRecv      atomic.Uint64
	snapsBad       atomic.Uint64
	pongsRecv      atomic.Uint64
	eventsRecv     atomic.Uint64
	decodeFail     atomic.Uint64
	welcomeTimeout atomic.Uint64
	bytesIn        atomic.Uint64
	bytesOut       atomic.Uint64
	deaths         atomic.Uint64
	rejoins        atomic.Uint64
	dropped        atomic.Int64

	errMu    sync.Mutex
	firstErr string

	rttMu  sync.Mutex
	rttsMs []float64
}

func (s *loadStats) recordErr(msg string) {
	s.errMu.Lock()
	if s.firstErr == "" {
		s.firstErr = msg
	}
	s.errMu.Unlock()
}

func (s *loadStats) addRTT(ms float64) {
	s.rttMu.Lock()
	if len(s.rttsMs) < 200000 {
		s.rttsMs = append(s.rttsMs, ms)
	}
	s.rttMu.Unlock()
}

func percentile(sorted []float64, p float64) float64 {
	if len(sorted) == 0 {
		return 0
	}
	idx := int(math.Floor(float64(len(sorted)-1) * p))
	if idx < 0 {
		idx = 0
	}
	if idx >= len(sorted) {
		idx = len(sorted) - 1
	}
	return sorted[idx]
}

func parseMagic(s string) uint32 {
	s = strings.TrimPrefix(strings.TrimPrefix(strings.TrimSpace(s), "0x"), "0X")
	b, err := hex.DecodeString(s)
	if err != nil || len(b) != 4 {
		return 0x5AF3C0DE
	}
	return binary.BigEndian.Uint32(b)
}

func runClient(
	id int,
	wsURL string,
	localIP string,
	netMagic uint32,
	debugIdentity bool,
	inputHz int,
	splitEverySec int,
	ejectEverySec int,
	doneCh <-chan struct{},
	st *loadStats,
) {
	conn, err := dialWS(wsURL, localIP, "http://127.0.0.1")
	if err != nil {
		st.dialFail.Add(1)
		return
	}
	defer conn.Close()
	st.dialOK.Add(1)
	st.active.Add(1)
	defer st.active.Add(-1)

	rng := mrand.New(mrand.NewSource(time.Now().UnixNano() + int64(id)*7919))
	clientRandom := rng.Uint64()
	proof := computeProof(clientRandom, netMagic)
	hello := encodeHelloPlain(clientRandom, proof)
	if err := conn.writeBinary(hello); err != nil {
		st.dropped.Add(1)
		return
	}
	st.bytesOut.Add(uint64(len(hello)))

	wraw, err := conn.readMessage(time.Now().Add(15 * time.Second))
	if err != nil || len(wraw) < 4 || wraw[3] != opWelcome {
		st.welcomeTimeout.Add(1)
		if err != nil {
			st.recordErr("welcome: " + err.Error())
		} else {
			st.recordErr(fmt.Sprintf("welcome: unexpected frame len=%d op=%d", len(wraw), func() byte {
				if len(wraw) >= 4 {
					return wraw[3]
				}
				return 0xFF
			}()))
		}
		st.dropped.Add(1)
		return
	}
	st.bytesIn.Add(uint64(len(wraw)))
	serverRandom := binary.BigEndian.Uint64(wraw[4:12])
	sessionSeed := binary.BigEndian.Uint32(wraw[12:16])
	cipher := newSessionCipher(clientRandom, serverRandom, sessionSeed, debugIdentity)
	st.welcomeOK.Add(1)

	var wireSeq atomic.Uint32
	var lastSnapSeq atomic.Uint32
	var inputSeq atomic.Uint32
	var pingStartUnix atomic.Int64
	deadCh := make(chan struct{}, 4)

	sendEnc := func(plain []byte) error {
		s := uint16(wireSeq.Add(1))
		frame := cipher.encodeFrame(s, plain)
		err := conn.writeBinary(frame)
		if err == nil {
			st.bytesOut.Add(uint64(len(frame)))
		}
		return err
	}

	name := fmt.Sprintf("LT-%d", id)
	if err := sendEnc(encodeJoinPlain(name)); err != nil {
		st.dropped.Add(1)
		return
	}

	readStop := make(chan struct{})
	go func() {
		defer close(readStop)
		for {
			msg, err := conn.readMessage(time.Now().Add(20 * time.Second))
			if err != nil {
				st.recordErr("read: " + err.Error())
				return
			}
			st.bytesIn.Add(uint64(len(msg)))
			_, pay, ok := cipher.decodeFrame(msg)
			if !ok || len(pay) == 0 {
				st.decodeFail.Add(1)
				continue
			}
			switch pay[0] {
			case opSnapshot:
				sseq, _, _, ok := parseSnapshot(pay)
				if ok {
					lastSnapSeq.Store(uint32(sseq))
					st.snapsRecv.Add(1)
				} else {
					st.snapsBad.Add(1)
				}
			case opPong:
				st.pongsRecv.Add(1)
				if len(pay) >= 5 {
					start := pingStartUnix.Load()
					if start > 0 {
						ms := float64(time.Now().UnixNano()-start) / 1e6
						if ms >= 0 && ms < 30000 {
							st.addRTT(ms)
						}
					}
				}
			case opEvent:
				st.eventsRecv.Add(1)
				if len(pay) >= 2 && pay[1] == evtDeath {
					st.deaths.Add(1)
					select {
					case deadCh <- struct{}{}:
					default:
					}
				}
			case opClose:
				return
			}
		}
	}()

	if inputHz <= 0 {
		inputHz = 10
	}
	inTick := time.NewTicker(time.Second / time.Duration(inputHz))
	defer inTick.Stop()
	pingTick := time.NewTicker(2 * time.Second)
	defer pingTick.Stop()

	angle := rng.Float64() * 2 * math.Pi
	angVel := (rng.Float64()*0.6 + 0.2)
	if rng.Intn(2) == 0 {
		angVel = -angVel
	}
	nextSplit := time.Now().Add(time.Duration(rng.Intn(splitEverySec+1)+2) * time.Second)
	nextEject := time.Now().Add(time.Duration(rng.Intn(ejectEverySec+1)+1) * time.Second)

	for {
		select {
		case <-doneCh:
			return
		case <-readStop:
			st.dropped.Add(1)
			return
		case <-deadCh:
			if err := sendEnc(encodeJoinPlain(name)); err != nil {
				st.dropped.Add(1)
				return
			}
			st.rejoins.Add(1)
		case <-pingTick.C:
			now := time.Now()
			pingStartUnix.Store(now.UnixNano())
			if err := sendEnc(encodePingPlain(uint32(now.UnixMilli()))); err != nil {
				st.dropped.Add(1)
				return
			}
		case now := <-inTick.C:
			angle += angVel / float64(inputHz)
			dx := int16(math.Cos(angle) * 200.0)
			dy := int16(math.Sin(angle) * 200.0)
			var act byte
			if splitEverySec > 0 && now.After(nextSplit) {
				act |= 0x01
				nextSplit = now.Add(time.Duration(splitEverySec) * time.Second)
			}
			if ejectEverySec > 0 && now.After(nextEject) {
				act |= 0x02
				nextEject = now.Add(time.Duration(ejectEverySec) * time.Second)
			}
			iseq := uint16(inputSeq.Add(1))
			ack := uint16(lastSnapSeq.Load())
			if err := sendEnc(encodeInputPlain(iseq, ack, dx, dy, act)); err != nil {
				st.dropped.Add(1)
				return
			}
			st.inputsSent.Add(1)
		}
	}
}

func fetchSimStatus(url string) string {
	if url == "" {
		return ""
	}
	cl := http.Client{Timeout: 2 * time.Second}
	resp, err := cl.Get(url)
	if err != nil {
		return ""
	}
	defer resp.Body.Close()
	b, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
	var m map[string]any
	if json.Unmarshal(b, &m) == nil {
		if b2, err := json.Marshal(m); err == nil {
			return string(b2)
		}
	}
	return strings.TrimSpace(string(b))
}

func runMOEClient(
	id int,
	wsURL string,
	localIP string,
	inputHz int,
	splitEverySec int,
	ejectEverySec int,
	mapSize float64,
	doneCh <-chan struct{},
	st *loadStats,
) {
	conn, err := dialWS(wsURL, localIP, "http://127.0.0.1")
	if err != nil {
		st.dialFail.Add(1)
		return
	}
	defer conn.Close()
	st.dialOK.Add(1)
	st.active.Add(1)
	defer st.active.Add(-1)

	// MultiOgar v6 handshake: 254 (ver 6) + 255 (key 1)
	if err := conn.writeBinary([]byte{254, 6, 0, 0, 0}); err != nil {
		st.dropped.Add(1)
		return
	}
	if err := conn.writeBinary([]byte{255, 1, 0, 0, 0}); err != nil {
		st.dropped.Add(1)
		return
	}
	st.bytesOut.Add(10)
	st.welcomeOK.Add(1)

	sendPlay := func(name string) error {
		nb := []byte(name)
		pkt := make([]byte, 2+len(nb))
		pkt[0] = 0x00
		copy(pkt[1:], nb)
		pkt[1+len(nb)] = 0
		err := conn.writeBinary(pkt)
		if err == nil {
			st.bytesOut.Add(uint64(len(pkt)))
		}
		return err
	}

	name := fmt.Sprintf("LT-%d", id)
	if err := sendPlay(name); err != nil {
		st.dropped.Add(1)
		return
	}

	var pingStartUnix atomic.Int64
	readStop := make(chan struct{})
	go func() {
		defer close(readStop)
		for {
			msg, err := conn.readMessage(time.Now().Add(20 * time.Second))
			if err != nil {
				st.recordErr("moe read: " + err.Error())
				return
			}
			st.bytesIn.Add(uint64(len(msg)))
			if len(msg) == 0 {
				continue
			}
			switch msg[0] {
			case 0x10:
				st.snapsRecv.Add(1)
			case 0xFE:
				st.pongsRecv.Add(1)
				start := pingStartUnix.Load()
				if start > 0 {
					ms := float64(time.Now().UnixNano()-start) / 1e6
					if ms >= 0 && ms < 30000 {
						st.addRTT(ms)
					}
				}
				if len(msg) > 2 {
					var obj map[string]any
					if json.Unmarshal(msg[1:len(msg)-1], &obj) == nil {
						if ut, ok := obj["update"]; ok {
							st.errMu.Lock()
							st.firstErr = fmt.Sprintf("moe_stats_update=%v players=%v", ut, obj["playersTotal"])
							st.errMu.Unlock()
						}
					}
				}
			default:
				st.eventsRecv.Add(1)
			}
		}
	}()

	if inputHz <= 0 {
		inputHz = 5
	}
	inTick := time.NewTicker(time.Second / time.Duration(inputHz))
	defer inTick.Stop()
	pingTick := time.NewTicker(2 * time.Second)
	defer pingTick.Stop()

	rng := mrand.New(mrand.NewSource(time.Now().UnixNano() + int64(id)*7919))
	cx := mapSize * 0.5
	cy := mapSize * 0.5
	angle := rng.Float64() * 2 * math.Pi
	angVel := rng.Float64()*0.5 + 0.15
	orbitR := mapSize * 0.35
	nextSplit := time.Now().Add(time.Duration(rng.Intn(splitEverySec+1)+2) * time.Second)
	nextEject := time.Now().Add(time.Duration(rng.Intn(ejectEverySec+1)+1) * time.Second)

	for {
		select {
		case <-doneCh:
			return
		case <-readStop:
			st.dropped.Add(1)
			return
		case <-pingTick.C:
			pingStartUnix.Store(time.Now().UnixNano())
			if err := conn.writeBinary([]byte{0xFE}); err != nil {
				st.dropped.Add(1)
				return
			}
			st.bytesOut.Add(1)
		case now := <-inTick.C:
			angle += angVel / float64(inputHz)
			tx := int32(cx + math.Cos(angle)*orbitR)
			ty := int32(cy + math.Sin(angle)*orbitR)
			var mp [13]byte
			mp[0] = 0x10
			binary.LittleEndian.PutUint32(mp[1:5], uint32(tx))
			binary.LittleEndian.PutUint32(mp[5:9], uint32(ty))
			if err := conn.writeBinary(mp[:]); err != nil {
				st.dropped.Add(1)
				return
			}
			st.bytesOut.Add(13)
			st.inputsSent.Add(1)
			if splitEverySec > 0 && now.After(nextSplit) {
				nextSplit = now.Add(time.Duration(splitEverySec) * time.Second)
				_ = conn.writeBinary([]byte{17})
				st.bytesOut.Add(1)
			}
			if ejectEverySec > 0 && now.After(nextEject) {
				nextEject = now.Add(time.Duration(ejectEverySec) * time.Second)
				_ = conn.writeBinary([]byte{21})
				st.bytesOut.Add(1)
			}
		}
	}
}

func main() {
	wsURL := flag.String("url", "ws://127.0.0.1:6699/ws", "WebSocket endpoint")
	wsURLsStr := flag.String("urls", "", "comma-separated WebSocket endpoints (overrides -url)")
	proto := flag.String("proto", "agar2", "protocol: agar2 or moe")
	mapSize := flag.Float64("map-size", 60000, "map width/height for moe steering")
	clients := flag.Int("clients", 500, "concurrent clients")
	rampSec := flag.Int("ramp-sec", 5, "ramp-up duration seconds")
	durSec := flag.Int("duration-sec", 15, "steady-state duration seconds")
	inputHz := flag.Int("input-hz", 10, "OP_INPUT rate per client")
	splitEvery := flag.Int("split-every-sec", 6, "seconds between split actions (0=off)")
	ejectEvery := flag.Int("eject-every-sec", 4, "seconds between eject actions (0=off)")
	magicStr := flag.String("net-magic", "5AF3C0DE", "hex NET_MAGIC")
	debugIdentity := flag.Bool("debug", false, "plaintext debug identity wire mode")
	localIPsStr := flag.String("local-ips", "127.0.0.1,127.0.0.2,127.0.0.3,127.0.0.4", "comma-separated local bind IPs")
	statusURL := flag.String("status-url", "", "optional gateway status JSON URL")
	flag.Parse()

	var localIPs []string
	for _, s := range strings.Split(*localIPsStr, ",") {
		s = strings.TrimSpace(s)
		if s != "" {
			localIPs = append(localIPs, s)
		}
	}
	var urls []string
	if strings.TrimSpace(*wsURLsStr) != "" {
		for _, s := range strings.Split(*wsURLsStr, ",") {
			s = strings.TrimSpace(s)
			if s != "" {
				urls = append(urls, s)
			}
		}
	}
	if len(urls) == 0 {
		urls = []string{*wsURL}
	}

	netMagic := parseMagic(*magicStr)
	var st loadStats
	doneCh := make(chan struct{})
	var wg sync.WaitGroup

	rampDur := time.Duration(*rampSec) * time.Second
	interval := time.Duration(0)
	if *clients > 0 && rampDur > 0 {
		interval = rampDur / time.Duration(*clients)
	}
	start := time.Now()
	fmt.Printf("LOADTEST start: proto=%s target=%d urls=%v ramp=%ds dur=%ds inputHz=%d localIPs=%v\n",
		*proto, *clients, urls, *rampSec, *durSec, *inputHz, localIPs)

	for i := 0; i < *clients; i++ {
		ip := ""
		if len(localIPs) > 0 {
			ip = localIPs[i%len(localIPs)]
		}
		targetURL := urls[i%len(urls)]
		wg.Add(1)
		go func(idx int, lip, turl string) {
			defer wg.Done()
			if strings.EqualFold(*proto, "moe") {
				runMOEClient(idx, turl, lip, *inputHz, *splitEvery, *ejectEvery, *mapSize, doneCh, &st)
			} else {
				runClient(idx, turl, lip, netMagic, *debugIdentity, *inputHz, *splitEvery, *ejectEvery, doneCh, &st)
			}
		}(i, ip, targetURL)
		if interval > 0 {
			time.Sleep(interval)
		}
	}

	steadyStart := time.Now()
	in0 := st.inputsSent.Load()
	sn0 := st.snapsRecv.Load()
	bi0 := st.bytesIn.Load()
	bo0 := st.bytesOut.Load()

	time.Sleep(time.Duration(*durSec) * time.Second)
	steadyDur := time.Since(steadyStart).Seconds()
	in1 := st.inputsSent.Load()
	sn1 := st.snapsRecv.Load()
	bi1 := st.bytesIn.Load()
	bo1 := st.bytesOut.Load()
	activePeak := st.active.Load()
	statusLine := fetchSimStatus(*statusURL)

	close(doneCh)
	wg.Wait()
	totalDur := time.Since(start).Seconds()

	st.rttMu.Lock()
	rtts := append([]float64(nil), st.rttsMs...)
	st.rttMu.Unlock()
	sort.Float64s(rtts)

	fmt.Printf("LOADTEST RESULT (target=%d, total=%.1fs, steady=%.1fs):\n", *clients, totalDur, steadyDur)
	fmt.Printf("  conn: dialOK=%d dialFail=%d welcomeOK=%d welcomeTimeout=%d activeAtEnd=%d dropped=%d deaths=%d rejoins=%d\n",
		st.dialOK.Load(), st.dialFail.Load(), st.welcomeOK.Load(), st.welcomeTimeout.Load(), activePeak, st.dropped.Load(), st.deaths.Load(), st.rejoins.Load())
	fmt.Printf("  rate: inputs/s=%.0f snaps/s=%.0f snapsBad=%d pongs=%d events=%d decodeFail=%d rxMB/s=%.2f txMB/s=%.2f\n",
		float64(in1-in0)/steadyDur,
		float64(sn1-sn0)/steadyDur,
		st.snapsBad.Load(),
		st.pongsRecv.Load(),
		st.eventsRecv.Load(),
		st.decodeFail.Load(),
		float64(bi1-bi0)/(steadyDur*1024*1024),
		float64(bo1-bo0)/(steadyDur*1024*1024))
	fmt.Printf("  rtt:  samples=%d p50=%.2fms p95=%.2fms p99=%.2fms max=%.2fms\n",
		len(rtts),
		percentile(rtts, 0.50),
		percentile(rtts, 0.95),
		percentile(rtts, 0.99),
		percentile(rtts, 1.0))
	st.errMu.Lock()
	fe := st.firstErr
	st.errMu.Unlock()
	if fe != "" {
		fmt.Printf("  firstErr: %s\n", fe)
	}
	if statusLine != "" {
		fmt.Printf("  status: %s\n", statusLine)
	}
}
