package main

import (
	"bufio"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"sync"
	"sync/atomic"
	"time"
)

const (
	intlinkMaxFrame = 8 * 1024 * 1024
	intlinkProtoVer = 1

	roleGateway = 1
	roleSim     = 2

	msgHello      = 0x01
	msgHeartbeat  = 0x02
	msgOpen       = 0x03
	msgData       = 0x04
	msgClose      = 0x05
	msgShardState    = 0x06
	msgShardAck      = 0x07
	msgControl       = 0x08
	msgBoundarySync  = 0x09
	msgEntityMigrate = 0x0A
	msgShardLoad     = 0x0B
	msgShardMerge    = 0x0C

	ctrlHandoffPrepare = 6
	ctrlHandoffCommit  = 7
	ctrlHandoffAbort   = 8
	ctrlMetrics        = 10
	ctrlWorldReset     = 11
	ctrlShardMap       = 12
	ctrlGlobalLB       = 13
	ctrlChatBroadcast  = 14
	ctrlSessionBind    = 15

	closeReasonMigrating byte = 10
)

func encodeControlPayload(subtype byte, jsonBody string) ([]byte, error) {
	jb := []byte(jsonBody)
	if len(jb) > 65535 {
		return nil, errors.New("control json too large")
	}
	p := make([]byte, 3+len(jb))
	p[0] = subtype
	binary.BigEndian.PutUint16(p[1:3], uint16(len(jb)))
	copy(p[3:], jb)
	return p, nil
}

func decodeControlPayload(payload []byte) (byte, string, error) {
	if len(payload) < 3 {
		return 0, "", errors.New("control payload truncated")
	}
	subtype := payload[0]
	jlen := int(binary.BigEndian.Uint16(payload[1:3]))
	if len(payload) < 3+jlen {
		return 0, "", errors.New("control json truncated")
	}
	return subtype, string(payload[3 : 3+jlen]), nil
}

type intlinkFrame struct {
	MsgType byte
	ConnID  uint64
	Payload []byte
}

func putUvarint(b []byte, v uint64) []byte {
	for {
		c := byte(v & 0x7F)
		v >>= 7
		if v != 0 {
			c |= 0x80
		}
		b = append(b, c)
		if v == 0 {
			return b
		}
	}
}

func readUvarint(data []byte) (uint64, int, error) {
	var res uint64
	var shift uint
	for i, b := range data {
		res |= uint64(b&0x7F) << shift
		if b&0x80 == 0 {
			return res, i + 1, nil
		}
		shift += 7
		if shift >= 64 {
			return 0, 0, errors.New("varint overflow")
		}
	}
	return 0, 0, errors.New("truncated varint")
}

func encodeIntlinkFrame(msgType byte, connID uint64, payload []byte) ([]byte, error) {
	body := make([]byte, 0, 1+10+len(payload))
	body = append(body, msgType)
	body = putUvarint(body, connID)
	body = append(body, payload...)
	if len(body) > intlinkMaxFrame {
		return nil, fmt.Errorf("intlink frame too large: %d", len(body))
	}
	out := make([]byte, 4+len(body))
	binary.BigEndian.PutUint32(out[0:4], uint32(len(body)))
	copy(out[4:], body)
	return out, nil
}

func readIntlinkFrame(r io.Reader) (intlinkFrame, error) {
	var hdr [4]byte
	if _, err := io.ReadFull(r, hdr[:]); err != nil {
		return intlinkFrame{}, err
	}
	bodyLen := int(binary.BigEndian.Uint32(hdr[:]))
	if bodyLen <= 0 || bodyLen > intlinkMaxFrame {
		return intlinkFrame{}, fmt.Errorf("invalid intlink frame length: %d", bodyLen)
	}
	body := make([]byte, bodyLen)
	if _, err := io.ReadFull(r, body); err != nil {
		return intlinkFrame{}, err
	}
	msgType := body[0]
	connID, used, err := readUvarint(body[1:])
	if err != nil {
		return intlinkFrame{}, err
	}
	return intlinkFrame{
		MsgType: msgType,
		ConnID:  connID,
		Payload: body[1+used:],
	}, nil
}

type SimLink struct {
	addr string
	name string

	mu        sync.Mutex
	conn      net.Conn
	sendCh    chan []byte
	connected atomic.Bool

	connsMu sync.RWMutex
	conns   map[uint64]func(msgType byte, payload []byte)

	nextID atomic.Uint64
	stopCh chan struct{}

	onControl       func(subtype byte, body string)
	onShardState    func(handoffID uint64, blob []byte)
	onShardAck      func(handoffID uint64, ok bool)
	onBoundarySync  func(targetShardID uint64, payload []byte)
	onEntityMigrate func(targetShardID uint64, payload []byte)
	onShardLoad     func(payload []byte)
	onConnect       func()
	onDisconnect    func() bool
}

func NewSimLink(addr, name string) *SimLink {
	return &SimLink{
		addr:   addr,
		name:   name,
		conns:  make(map[uint64]func(byte, []byte)),
		stopCh: make(chan struct{}),
	}
}

func (s *SimLink) IsConnected() bool {
	return s.connected.Load()
}

func (s *SimLink) Start() {
	go s.loop()
}

func (s *SimLink) Stop() {
	select {
	case <-s.stopCh:
	default:
		close(s.stopCh)
	}
	s.mu.Lock()
	if s.conn != nil {
		_ = s.conn.Close()
		s.conn = nil
	}
	s.mu.Unlock()
}

func (s *SimLink) RegisterConn(onFrame func(byte, []byte)) (uint64, error) {
	if !s.connected.Load() {
		return 0, errors.New("sim offline")
	}
	id := s.nextID.Add(1)
	s.connsMu.Lock()
	s.conns[id] = onFrame
	s.connsMu.Unlock()
	return id, nil
}

func (s *SimLink) RegisterExistingConn(id uint64, onFrame func(byte, []byte)) error {
	if !s.connected.Load() {
		return errors.New("sim offline")
	}
	s.connsMu.Lock()
	s.conns[id] = onFrame
	s.connsMu.Unlock()
	return nil
}

func (s *SimLink) TakeConn(id uint64) func(byte, []byte) {
	s.connsMu.Lock()
	cb := s.conns[id]
	delete(s.conns, id)
	s.connsMu.Unlock()
	return cb
}

func (s *SimLink) UnregisterConn(id uint64) {
	s.connsMu.Lock()
	delete(s.conns, id)
	s.connsMu.Unlock()
}

func (s *SimLink) ConnCount() int {
	s.connsMu.RLock()
	n := len(s.conns)
	s.connsMu.RUnlock()
	return n
}

func (s *SimLink) Send(msgType byte, connID uint64, payload []byte) error {
	pkt, err := encodeIntlinkFrame(msgType, connID, payload)
	if err != nil {
		return err
	}
	s.mu.Lock()
	ch := s.sendCh
	c := s.conn
	if c == nil || ch == nil {
		s.mu.Unlock()
		return errors.New("sim offline")
	}
	select {
	case ch <- pkt:
		s.mu.Unlock()
		return nil
	default:
		s.mu.Unlock()
		return errors.New("simlink send queue full")
	}
}

func (s *SimLink) SendOpen(connID uint64, remoteAddr string) error {
	if len(remoteAddr) > 255 {
		remoteAddr = remoteAddr[:255]
	}
	p := make([]byte, 1+len(remoteAddr))
	p[0] = byte(len(remoteAddr))
	copy(p[1:], remoteAddr)
	return s.Send(msgOpen, connID, p)
}

func (s *SimLink) SendClose(connID uint64, reason byte) error {
	return s.Send(msgClose, connID, []byte{reason})
}

func (s *SimLink) SendControl(connID uint64, subtype byte, jsonBody string) error {
	p, err := encodeControlPayload(subtype, jsonBody)
	if err != nil {
		return err
	}
	return s.Send(msgControl, connID, p)
}

func (s *SimLink) SendShardState(handoffID uint64, blob []byte) error {
	return s.Send(msgShardState, handoffID, blob)
}

func (s *SimLink) SendShardMerge(handoffID uint64, blob []byte) error {
	return s.Send(msgShardMerge, handoffID, blob)
}

func (s *SimLink) SendRawFrame(msgType byte, connID uint64, payload []byte) error {
	return s.Send(msgType, connID, payload)
}

func (s *SimLink) CloseAllConns(reason byte) {
	s.connsMu.Lock()
	cbs := make([]func(byte, []byte), 0, len(s.conns))
	for id, cb := range s.conns {
		cbs = append(cbs, cb)
		delete(s.conns, id)
	}
	s.connsMu.Unlock()
	for _, cb := range cbs {
		cb(msgClose, []byte{reason})
	}
}

func (s *SimLink) loop() {
	for {
		select {
		case <-s.stopCh:
			return
		default:
		}
		c, err := net.DialTimeout("tcp", s.addr, 3*time.Second)
		if err != nil {
			select {
			case <-s.stopCh:
				return
			case <-time.After(2 * time.Second):
			}
			continue
		}
		if tc, ok := c.(*net.TCPConn); ok {
			_ = tc.SetNoDelay(true)
		}

		// Send HELLO
		nb := []byte(s.name)
		if len(nb) > 255 {
			nb = nb[:255]
		}
		hp := make([]byte, 3+len(nb))
		hp[0] = intlinkProtoVer
		hp[1] = roleGateway
		hp[2] = byte(len(nb))
		copy(hp[3:], nb)
		helloPkt, _ := encodeIntlinkFrame(msgHello, 0, hp)
		if _, err := c.Write(helloPkt); err != nil {
			_ = c.Close()
			time.Sleep(2 * time.Second)
			continue
		}

		sendCh := make(chan []byte, 65536)
		writerDone := make(chan struct{})
		s.mu.Lock()
		s.conn = c
		s.sendCh = sendCh
		s.mu.Unlock()
		s.connected.Store(true)
		log.Printf("[simlink] connected to %s", s.addr)
		if s.onConnect != nil {
			go s.onConnect()
		}

		hbDone := make(chan struct{})
		go func() {
			defer close(writerDone)
			bw := bufio.NewWriterSize(c, 256*1024)
			for {
				var pkt []byte
				select {
				case pkt = <-sendCh:
				case <-hbDone:
					return
				case <-s.stopCh:
					return
				}
				_ = c.SetWriteDeadline(time.Now().Add(5 * time.Second))
				if _, err := bw.Write(pkt); err != nil {
					_ = c.Close()
					return
				}
				// Drain queued frames into the same buffered write/flush batch.
			drain:
				for i := 0; i < 256; i++ {
					select {
					case more := <-sendCh:
						if _, err := bw.Write(more); err != nil {
							_ = c.Close()
							return
						}
					default:
						break drain
					}
				}
				if err := bw.Flush(); err != nil {
					_ = c.Close()
					return
				}
			}
		}()
		go func() {
			tk := time.NewTicker(5 * time.Second)
			defer tk.Stop()
			for {
				select {
				case <-hbDone:
					return
				case <-s.stopCh:
					return
				case <-tk.C:
					if err := s.Send(msgHeartbeat, 0, nil); err != nil {
						return
					}
				}
			}
		}()

		br := bufio.NewReaderSize(c, 512*1024)
		for {
			_ = c.SetReadDeadline(time.Now().Add(20 * time.Second))
			f, err := readIntlinkFrame(br)
			if err != nil {
				break
			}
			if f.MsgType == msgControl {
				if subtype, body, err := decodeControlPayload(f.Payload); err == nil && s.onControl != nil {
					s.onControl(subtype, body)
				}
				continue
			}
			if f.MsgType == msgShardState {
				if s.onShardState != nil {
					s.onShardState(f.ConnID, f.Payload)
				}
				continue
			}
			if f.MsgType == msgShardAck {
				if s.onShardAck != nil {
					ok := len(f.Payload) > 0 && f.Payload[0] == 1
					s.onShardAck(f.ConnID, ok)
				}
				continue
			}
			if f.MsgType == msgBoundarySync {
				if s.onBoundarySync != nil {
					s.onBoundarySync(f.ConnID, f.Payload)
				}
				continue
			}
			if f.MsgType == msgEntityMigrate {
				if s.onEntityMigrate != nil {
					s.onEntityMigrate(f.ConnID, f.Payload)
				}
				continue
			}
			if f.MsgType == msgShardLoad {
				if s.onShardLoad != nil {
					s.onShardLoad(f.Payload)
				}
				continue
			}
			if f.ConnID == 0 {
				continue
			}
			s.connsMu.RLock()
			cb := s.conns[f.ConnID]
			s.connsMu.RUnlock()
			if cb != nil {
				cb(f.MsgType, f.Payload)
			}
		}

		close(hbDone)
		s.connected.Store(false)
		s.mu.Lock()
		if s.conn == c {
			s.conn = nil
			s.sendCh = nil
		}
		s.mu.Unlock()
		_ = c.Close()
		<-writerDone

		// Notify router synchronously before closing connections so failover completes first
		failoverOK := false
		disconnected := s.onDisconnect
		if disconnected != nil {
			failoverOK = disconnected()
		}

		// Notify all active connections with migrating code if failover succeeded
		if failoverOK {
			s.CloseAllConns(closeReasonMigrating)
		} else {
			s.CloseAllConns(2)
		}
		log.Printf("[simlink] disconnected from %s, retrying...", s.addr)

		select {
		case <-s.stopCh:
			return
		case <-time.After(3 * time.Second):
		}
	}
}
