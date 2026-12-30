package main

import (
	"bufio"
	"crypto/sha1"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	wsGUID          = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
	wsMaxFrameBytes = 16384
)

type wsConn struct {
	netConn net.Conn
	br      *bufio.Reader
	wmu     sync.Mutex
	closed  atomic.Bool
}

func upgradeWS(w http.ResponseWriter, r *http.Request) (*wsConn, error) {
	if !strings.EqualFold(r.Header.Get("Upgrade"), "websocket") {
		http.Error(w, "expected websocket upgrade", http.StatusBadRequest)
		return nil, errors.New("missing upgrade header")
	}
	key := strings.TrimSpace(r.Header.Get("Sec-WebSocket-Key"))
	if key == "" {
		http.Error(w, "missing websocket key", http.StatusBadRequest)
		return nil, errors.New("missing Sec-WebSocket-Key")
	}
	h := sha1.Sum([]byte(key + wsGUID))
	accept := base64.StdEncoding.EncodeToString(h[:])

	hj, ok := w.(http.Hijacker)
	if !ok {
		http.Error(w, "hijacking not supported", http.StatusInternalServerError)
		return nil, errors.New("not hijackable")
	}
	nc, rw, err := hj.Hijack()
	if err != nil {
		return nil, err
	}
	if tc, ok := nc.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
	}
	resp := "HTTP/1.1 101 Switching Protocols\r\n" +
		"Upgrade: websocket\r\n" +
		"Connection: Upgrade\r\n" +
		"Sec-WebSocket-Accept: " + accept + "\r\n\r\n"
	if _, err := rw.WriteString(resp); err != nil {
		_ = nc.Close()
		return nil, err
	}
	if err := rw.Flush(); err != nil {
		_ = nc.Close()
		return nil, err
	}
	return &wsConn{netConn: nc, br: rw.Reader}, nil
}

func (c *wsConn) ReadMessage(maxBytes int) (opcode byte, payload []byte, err error) {
	var h [2]byte
	if _, err = io.ReadFull(c.br, h[:]); err != nil {
		return 0, nil, err
	}
	opcode = h[0] & 0x0F
	masked := (h[1] & 0x80) != 0
	length := uint64(h[1] & 0x7F)
	switch length {
	case 126:
		var ext [2]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return 0, nil, err
		}
		length = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return 0, nil, err
		}
		length = binary.BigEndian.Uint64(ext[:])
	}
	if int(length) > maxBytes || length > uint64(maxBytes) {
		// Drain a small bounded amount of the rejected frame so the client
		// reliably receives our 4003 Close frame instead of a TCP RST.
		if length <= 65536 {
			drain := int64(length)
			if masked {
				drain += 4
			}
			_, _ = io.CopyN(io.Discard, c.br, drain)
		}
		return opcode, nil, errors.New("frame too large")
	}
	var mask [4]byte
	if masked {
		if _, err = io.ReadFull(c.br, mask[:]); err != nil {
			return 0, nil, err
		}
	}
	payload = make([]byte, int(length))
	if length > 0 {
		if _, err = io.ReadFull(c.br, payload); err != nil {
			return 0, nil, err
		}
		if masked {
			for i := range payload {
				payload[i] ^= mask[i%4]
			}
		}
	}
	return opcode, payload, nil
}

func (c *wsConn) WriteFrame(opcode byte, payload []byte) error {
	if c.closed.Load() {
		return errors.New("ws closed")
	}
	var hdr [10]byte
	hdr[0] = 0x80 | (opcode & 0x0F)
	n := len(payload)
	hl := 2
	switch {
	case n <= 125:
		hdr[1] = byte(n)
	case n <= 65535:
		hdr[1] = 126
		binary.BigEndian.PutUint16(hdr[2:4], uint16(n))
		hl = 4
	default:
		hdr[1] = 127
		binary.BigEndian.PutUint64(hdr[2:10], uint64(n))
		hl = 10
	}
	c.wmu.Lock()
	defer c.wmu.Unlock()
	_ = c.netConn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	total := hl + n
	var stackBuf [2058]byte
	var frame []byte
	if total <= len(stackBuf) {
		frame = stackBuf[:total]
	} else {
		frame = make([]byte, total)
	}
	copy(frame[:hl], hdr[:hl])
	if n > 0 {
		copy(frame[hl:], payload)
	}
	_, err := c.netConn.Write(frame)
	return err
}

func (c *wsConn) CloseWithCode(code uint16, reason string) {
	if !c.closed.CompareAndSwap(false, true) {
		return
	}
	rb := []byte(reason)
	if len(rb) > 64 {
		rb = rb[:64]
	}
	p := make([]byte, 2+len(rb))
	binary.BigEndian.PutUint16(p[0:2], code)
	copy(p[2:], rb)
	c.wmu.Lock()
	frame := make([]byte, 2+len(p))
	frame[0] = 0x88
	frame[1] = byte(len(p))
	copy(frame[2:], p)
	_ = c.netConn.SetWriteDeadline(time.Now().Add(1 * time.Second))
	_, _ = c.netConn.Write(frame)
	c.wmu.Unlock()
	_ = c.netConn.Close()
}

func (c *wsConn) Close() {
	if c.closed.CompareAndSwap(false, true) {
		_ = c.netConn.Close()
	}
}
