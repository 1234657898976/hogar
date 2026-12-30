package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"sync"
	"sync/atomic"
	"time"
)

type SimMetrics struct {
	Node     string  `json:"node"`
	Role     string  `json:"role"`
	Frozen   bool    `json:"frozen"`
	Tick     uint64  `json:"tick"`
	TickMs   float64 `json:"tickMs"`
	Entities int     `json:"entities"`
	Players  int     `json:"players"`
	Humans   int     `json:"humans"`
}

type SimNodeStatus struct {
	Key       string     `json:"key"`
	Addr      string     `json:"addr"`
	Connected bool       `json:"connected"`
	Active    bool       `json:"active"`
	Metrics   SimMetrics `json:"metrics"`
}

type simNode struct {
	key  string
	link *SimLink

	mu        sync.RWMutex
	metrics   SimMetrics
	waitState map[uint64]chan []byte
	waitAck   map[uint64]chan bool
}

func newSimNode(key, addr, gwName string) *simNode {
	n := &simNode{
		key:       key,
		link:      NewSimLink(addr, gwName),
		waitState: make(map[uint64]chan []byte),
		waitAck:   make(map[uint64]chan bool),
	}
	return n
}

type SimRouter struct {
	primary      *simNode
	secondary    *simNode
	autoFailover bool

	activeMu sync.RWMutex
	active   string // "primary" or "secondary"

	switchMu       sync.Mutex
	nextHandoffID  atomic.Uint64
	lastSwitchAt   atomic.Int64
	lastSwitchFrom atomic.Value
	lastSwitchTo   atomic.Value

	cpMu                sync.RWMutex
	lastCheckpoint      []byte
	lastCheckpointBytes atomic.Int64
	lastCheckpointAt    atomic.Int64
}

func NewSimRouter(primaryAddr, secondaryAddr, gwName string, autoFailover bool) *SimRouter {
	r := &SimRouter{
		primary:      newSimNode("primary", primaryAddr, gwName),
		autoFailover: autoFailover,
		active:       "primary",
	}
	r.wireNode(r.primary)
	if secondaryAddr != "" {
		r.secondary = newSimNode("secondary", secondaryAddr, gwName)
		r.wireNode(r.secondary)
	}
	return r
}

func (r *SimRouter) wireNode(n *simNode) {
	n.link.onControl = func(subtype byte, body string) {
		if subtype == ctrlMetrics {
			var m SimMetrics
			if json.Unmarshal([]byte(body), &m) == nil {
				n.mu.Lock()
				n.metrics = m
				n.mu.Unlock()
			}
		}
	}
	n.link.onShardState = func(handoffID uint64, blob []byte) {
		copied := make([]byte, len(blob))
		copy(copied, blob)
		if handoffID == 0 {
			// Periodic warm-standby snapshot from active node
			r.activeMu.RLock()
			isActive := r.active == n.key
			r.activeMu.RUnlock()
			if isActive && len(copied) > 0 {
				r.cpMu.Lock()
				r.lastCheckpoint = copied
				r.cpMu.Unlock()
				r.lastCheckpointBytes.Store(int64(len(copied)))
				r.lastCheckpointAt.Store(time.Now().Unix())
			}
			return
		}
		n.mu.RLock()
		ch := n.waitState[handoffID]
		n.mu.RUnlock()
		if ch != nil {
			select {
			case ch <- copied:
			default:
			}
		}
	}
	n.link.onShardAck = func(handoffID uint64, ok bool) {
		n.mu.RLock()
		ch := n.waitAck[handoffID]
		n.mu.RUnlock()
		if ch != nil {
			select {
			case ch <- ok:
			default:
			}
		}
	}
	n.link.onDisconnect = func() bool {
		if !r.autoFailover || r.secondary == nil {
			return false
		}
		r.activeMu.RLock()
		wasActive := r.active == n.key
		r.activeMu.RUnlock()
		if !wasActive {
			return false
		}
		other := "secondary"
		if n.key == "secondary" {
			other = "primary"
		}
		otherNode := r.getNode(other)
		if otherNode == nil || !otherNode.link.IsConnected() {
			return false
		}
		if err := r.failoverTo(n.key, other); err != nil {
			log.Printf("[cluster] auto-failover %s -> %s failed: %v", n.key, other, err)
			return false
		}
		return true
	}
}

func (r *SimRouter) Start() {
	r.primary.link.Start()
	if r.secondary != nil {
		r.secondary.link.Start()
	}
}

func (r *SimRouter) Stop() {
	r.primary.link.Stop()
	if r.secondary != nil {
		r.secondary.link.Stop()
	}
}

func (r *SimRouter) getNode(key string) *simNode {
	if key == "secondary" {
		return r.secondary
	}
	return r.primary
}

func (r *SimRouter) ActiveKey() string {
	r.activeMu.RLock()
	defer r.activeMu.RUnlock()
	return r.active
}

func (r *SimRouter) activeNode() *simNode {
	return r.getNode(r.ActiveKey())
}

func (r *SimRouter) IsConnected() bool {
	n := r.activeNode()
	return n != nil && n.link.IsConnected()
}

func (r *SimRouter) RegisterConn(onFrame func(byte, []byte)) (uint64, *SimLink, error) {
	n := r.activeNode()
	if n == nil {
		return 0, nil, errors.New("sim offline")
	}
	id, err := n.link.RegisterConn(onFrame)
	if err != nil {
		return 0, nil, err
	}
	return id, n.link, nil
}

func (r *SimRouter) NodeStatuses() []SimNodeStatus {
	act := r.ActiveKey()
	out := make([]SimNodeStatus, 0, 2)
	for _, n := range []*simNode{r.primary, r.secondary} {
		if n == nil {
			continue
		}
		n.mu.RLock()
		m := n.metrics
		n.mu.RUnlock()
		out = append(out, SimNodeStatus{
			Key:       n.key,
			Addr:      n.link.addr,
			Connected: n.link.IsConnected(),
			Active:    act == n.key,
			Metrics:   m,
		})
	}
	return out
}

func (r *SimRouter) LastCheckpointBytes() int64 {
	return r.lastCheckpointBytes.Load()
}

func (r *SimRouter) LastSwitchAt() int64 {
	return r.lastSwitchAt.Load()
}

func (r *SimRouter) failoverTo(fromKey, targetKey string) error {
	r.switchMu.Lock()
	defer r.switchMu.Unlock()
	if r.ActiveKey() != fromKey {
		return nil
	}
	target := r.getNode(targetKey)
	if target == nil || !target.link.IsConnected() {
		return fmt.Errorf("target node %s offline", targetKey)
	}
	r.cpMu.RLock()
	cp := r.lastCheckpoint
	r.cpMu.RUnlock()
	if len(cp) == 0 {
		return errors.New("no warm checkpoint available for failover")
	}
	hid := r.nextHandoffID.Add(1)
	ackCh := make(chan bool, 1)
	target.mu.Lock()
	target.waitAck[hid] = ackCh
	target.mu.Unlock()
	defer func() {
		target.mu.Lock()
		delete(target.waitAck, hid)
		target.mu.Unlock()
	}()
	if err := target.link.SendShardState(hid, cp); err != nil {
		return err
	}
	select {
	case ok := <-ackCh:
		if !ok {
			return errors.New("target rejected failover checkpoint")
		}
	case <-time.After(6 * time.Second):
		return errors.New("failover ack timeout")
	}
	r.activeMu.Lock()
	r.active = targetKey
	r.activeMu.Unlock()
	r.lastSwitchAt.Store(time.Now().Unix())
	r.lastSwitchFrom.Store(fromKey)
	r.lastSwitchTo.Store(targetKey)
	log.Printf("[cluster] FAILOVER %s -> %s complete (cp=%d bytes)", fromKey, targetKey, len(cp))
	return nil
}

// SwitchActive performs a planned live checkpoint handoff between primary and secondary.
func (r *SimRouter) SwitchActive(targetKey string) error {
	if targetKey != "primary" && targetKey != "secondary" {
		return errors.New("target must be 'primary' or 'secondary'")
	}
	r.switchMu.Lock()
	defer r.switchMu.Unlock()

	srcKey := r.ActiveKey()
	if srcKey == targetKey {
		return nil
	}
	src := r.getNode(srcKey)
	dst := r.getNode(targetKey)
	if dst == nil {
		return fmt.Errorf("node %s is not configured", targetKey)
	}
	if !dst.link.IsConnected() {
		return fmt.Errorf("node %s is offline", targetKey)
	}

	hid := r.nextHandoffID.Add(1)
	var blob []byte
	srcOnline := src != nil && src.link.IsConnected()
	if srcOnline {
		stateCh := make(chan []byte, 1)
		src.mu.Lock()
		src.waitState[hid] = stateCh
		src.mu.Unlock()
		defer func() {
			src.mu.Lock()
			delete(src.waitState, hid)
			src.mu.Unlock()
		}()
		if err := src.link.SendControl(hid, ctrlHandoffPrepare, "{}"); err != nil {
			return fmt.Errorf("prepare %s failed: %w", srcKey, err)
		}
		select {
		case blob = <-stateCh:
		case <-time.After(6 * time.Second):
			_ = src.link.SendControl(hid, ctrlHandoffAbort, "{}")
			return fmt.Errorf("timeout waiting for snapshot from %s", srcKey)
		}
	} else {
		r.cpMu.RLock()
		blob = r.lastCheckpoint
		r.cpMu.RUnlock()
		if len(blob) == 0 {
			return errors.New("source offline and no warm checkpoint available")
		}
	}

	ackCh := make(chan bool, 1)
	dst.mu.Lock()
	dst.waitAck[hid] = ackCh
	dst.mu.Unlock()
	defer func() {
		dst.mu.Lock()
		delete(dst.waitAck, hid)
		dst.mu.Unlock()
	}()
	if err := dst.link.SendShardState(hid, blob); err != nil {
		if srcOnline {
			_ = src.link.SendControl(hid, ctrlHandoffAbort, "{}")
		}
		return fmt.Errorf("send state to %s failed: %w", targetKey, err)
	}
	select {
	case ok := <-ackCh:
		if !ok {
			if srcOnline {
				_ = src.link.SendControl(hid, ctrlHandoffAbort, "{}")
			}
			return fmt.Errorf("target %s failed to restore snapshot", targetKey)
		}
	case <-time.After(8 * time.Second):
		if srcOnline {
			_ = src.link.SendControl(hid, ctrlHandoffAbort, "{}")
		}
		return fmt.Errorf("timeout waiting for ack from %s", targetKey)
	}

	r.cpMu.Lock()
	r.lastCheckpoint = blob
	r.cpMu.Unlock()
	r.lastCheckpointBytes.Store(int64(len(blob)))
	r.lastCheckpointAt.Store(time.Now().Unix())

	if srcOnline {
		_ = src.link.SendControl(hid, ctrlHandoffCommit, "{}")
	}
	r.activeMu.Lock()
	r.active = targetKey
	r.activeMu.Unlock()
	r.lastSwitchAt.Store(time.Now().Unix())
	r.lastSwitchFrom.Store(srcKey)
	r.lastSwitchTo.Store(targetKey)

	if src != nil {
		src.link.CloseAllConns(closeReasonMigrating)
	}
	log.Printf("[cluster] SWITCH %s -> %s complete (handoff=%d, bytes=%d)", srcKey, targetKey, hid, len(blob))
	return nil
}
