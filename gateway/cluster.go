package main

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"math"
	"sort"
	"sync"
	"sync/atomic"
	"time"
)

type SimMetrics struct {
	Node               string  `json:"node"`
	Role               string  `json:"role"`
	Frozen             bool    `json:"frozen"`
	Tick               uint64  `json:"tick"`
	TickMs             float64 `json:"tickMs"`
	Entities           int     `json:"entities"`
	Players            int     `json:"players"`
	Humans             int     `json:"humans"`
	MapOccupancy       float64 `json:"mapOccupancy"`
	MaxPlayerOccupancy float64 `json:"maxPlayerOccupancy"`
	CanSpawn           bool    `json:"canSpawn"`
	AutoResetThreshold float64 `json:"autoResetThreshold"`
	AutoResetCount     uint64  `json:"autoResetCount"`
	ShardID            uint16  `json:"shardId"`
	ShardEpoch         uint32  `json:"shardEpoch"`
	MigrationsIn       uint64  `json:"migrationsIn"`
	MigrationsOut      uint64  `json:"migrationsOut"`
}

type SimNodeStatus struct {
	Key       string     `json:"key"`
	ShardID   uint16     `json:"shardId"`
	Addr      string     `json:"addr"`
	Connected bool       `json:"connected"`
	Active    bool       `json:"active"`
	Box       *ShardBox  `json:"box,omitempty"`
	Metrics   SimMetrics `json:"metrics"`
}

type localLBEntry struct {
	ID    uint64 `json:"id"`
	Name  string `json:"name"`
	Score uint32 `json:"score"`
}

type localLBReport struct {
	ShardID      uint16         `json:"shardId"`
	PlayersTotal int            `json:"playersTotal"`
	PlayersAlive int            `json:"playersAlive"`
	PlayersDead  int            `json:"playersDead"`
	PlayersSpect int            `json:"playersSpect"`
	BotsTotal    int            `json:"botsTotal"`
	Entries      []localLBEntry `json:"entries"`
}

type ShardWorldParams struct {
	Width        float64
	Height       float64
	TotalFood    int
	TotalVirus   int
	TotalBots    int
	RebalanceSec int
	Margin       float64
}

type simNode struct {
	key     string
	shardID uint16
	link    *SimLink

	mu        sync.RWMutex
	metrics   SimMetrics
	waitState map[uint64]chan []byte
	waitAck   map[uint64]chan bool
}

func newSimNode(key string, shardID uint16, addr, gwName string) *simNode {
	return &simNode{
		key:       key,
		shardID:   shardID,
		link:      NewSimLink(addr, gwName),
		waitState: make(map[uint64]chan []byte),
		waitAck:   make(map[uint64]chan bool),
	}
}

// RoutedConn wraps a client connection routed through SimRouter.
// In sharded mode it supports transparent zero-disconnect live migration across shards
// and token-aware reconnect routing on OP_HELLO.
type RoutedConn struct {
	id         uint64
	router     *SimRouter
	node       atomic.Pointer[simNode]
	onFrame    func(byte, []byte)
	remoteAddr string
	opened     atomic.Bool
	closed     atomic.Bool
	sendMu     sync.Mutex
}

func (rc *RoutedConn) ID() uint64 { return rc.id }

func (rc *RoutedConn) SendOpen(remoteAddr string) error {
	rc.sendMu.Lock()
	defer rc.sendMu.Unlock()
	if rc.closed.Load() {
		return errors.New("connection closed")
	}
	rc.remoteAddr = remoteAddr
	if rc.router.IsSharded() {
		// Defer MSG_OPEN until first OP_HELLO arrives so we can route reconnectToken deterministically.
		return nil
	}
	n := rc.node.Load()
	if n == nil {
		return errors.New("sim offline")
	}
	rc.opened.Store(true)
	return n.link.SendOpen(rc.id, remoteAddr)
}

func (rc *RoutedConn) SendData(payload []byte) error {
	rc.sendMu.Lock()
	defer rc.sendMu.Unlock()
	if rc.closed.Load() {
		return errors.New("connection closed")
	}
	if rc.router.IsSharded() && !rc.opened.Load() {
		target := rc.router.pickNodeForHello(payload)
		if target == nil || !target.link.IsConnected() {
			return errors.New("sim offline")
		}
		if err := target.link.RegisterExistingConn(rc.id, rc.onFrame); err != nil {
			return err
		}
		rc.node.Store(target)
		rc.opened.Store(true)
		if err := target.link.SendOpen(rc.id, rc.remoteAddr); err != nil {
			return err
		}
		return target.link.Send(msgData, rc.id, payload)
	}
	n := rc.node.Load()
	if n == nil {
		return errors.New("sim offline")
	}
	return n.link.Send(msgData, rc.id, payload)
}

func (rc *RoutedConn) Close(reason byte) {
	if !rc.closed.CompareAndSwap(false, true) {
		return
	}
	rc.router.unregisterRoutedConn(rc.id)
	n := rc.node.Load()
	if n != nil {
		n.link.UnregisterConn(rc.id)
		if rc.opened.Load() {
			_ = n.link.SendClose(rc.id, reason)
		}
	}
}

type SimRouter struct {
	primary      *simNode
	secondary    *simNode
	gwName       string
	autoFailover bool

	clusterMode string // "standby" (default) or "sharded"
	worldParams ShardWorldParams

	activeMu sync.RWMutex
	active   string // "primary" or "secondary" (standby mode)

	switchMu       sync.Mutex
	nextHandoffID  atomic.Uint64
	nextConnID     atomic.Uint64
	lastSwitchAt   atomic.Int64
	lastSwitchFrom atomic.Value
	lastSwitchTo   atomic.Value

	cpMu                sync.RWMutex
	lastCheckpoint      []byte
	lastCheckpointBytes atomic.Int64
	lastCheckpointAt    atomic.Int64

	// Sharded mode state
	shardMu          sync.RWMutex
	shards           map[uint16]*simNode
	shardBoxes       map[uint16]ShardBox
	shardCheckpoints map[uint16][]byte
	shardLoads       map[uint16][]PlayerLoadPoint
	shardLBs         map[uint16]localLBReport
	shardEpoch       uint32
	nextShardID      uint16
	routedConns      map[uint64]*RoutedConn
	tokenShard       map[uint64]uint16
	connToken        map[uint64]uint64
	rebalanceCh      chan bool
	stopCh           chan struct{}
	stopOnce         sync.Once
}

func NewSimRouter(primaryAddr, secondaryAddr, gwName string, autoFailover bool) *SimRouter {
	r := &SimRouter{
		primary:          newSimNode("primary", 0, primaryAddr, gwName),
		gwName:           gwName,
		autoFailover:     autoFailover,
		clusterMode:      "standby",
		active:           "primary",
		shards:           make(map[uint16]*simNode),
		shardBoxes:       make(map[uint16]ShardBox),
		shardCheckpoints: make(map[uint16][]byte),
		shardLoads:       make(map[uint16][]PlayerLoadPoint),
		shardLBs:         make(map[uint16]localLBReport),
		routedConns:      make(map[uint64]*RoutedConn),
		tokenShard:       make(map[uint64]uint16),
		connToken:        make(map[uint64]uint64),
		rebalanceCh:      make(chan bool, 8),
		stopCh:           make(chan struct{}),
		nextShardID:      1,
	}
	r.shards[0] = r.primary
	r.wireNode(r.primary)
	if secondaryAddr != "" {
		r.secondary = newSimNode("secondary", 1, secondaryAddr, gwName)
		r.wireNode(r.secondary)
	}
	return r
}

// ConfigureSharding enables true multi-slave dynamic parallel sharding.
func (r *SimRouter) ConfigureSharding(params ShardWorldParams, slaveAddrs []string) {
	if params.Width <= 0 {
		params.Width = 60000
	}
	if params.Height <= 0 {
		params.Height = 60000
	}
	if params.RebalanceSec <= 0 {
		params.RebalanceSec = 2
	}
	if params.Margin <= 0 {
		params.Margin = 120
	}
	r.shardMu.Lock()
	r.clusterMode = "sharded"
	r.worldParams = params
	for _, addr := range slaveAddrs {
		addr = trimAddr(addr)
		if addr == "" {
			continue
		}
		sid := r.nextShardID
		r.nextShardID++
		key := fmt.Sprintf("shard-%d", sid)
		n := newSimNode(key, sid, addr, r.gwName)
		r.shards[sid] = n
		r.wireNode(n)
	}
	r.shardMu.Unlock()
}

// AddShardNode dynamically adds a new shard slave at runtime (even after Start).
func (r *SimRouter) AddShardNode(addr string) (uint16, error) {
	addr = trimAddr(addr)
	if addr == "" {
		return 0, errors.New("empty shard address")
	}
	r.shardMu.Lock()
	if r.clusterMode != "sharded" {
		r.shardMu.Unlock()
		return 0, errors.New("router is not in sharded mode")
	}
	sid := r.nextShardID
	r.nextShardID++
	key := fmt.Sprintf("shard-%d", sid)
	n := newSimNode(key, sid, addr, r.gwName)
	r.shards[sid] = n
	r.wireNode(n)
	r.shardMu.Unlock()
	n.link.Start()
	r.triggerRebalance(true)
	return sid, nil
}

func (r *SimRouter) IsSharded() bool {
	r.shardMu.RLock()
	defer r.shardMu.RUnlock()
	return r.clusterMode == "sharded"
}

func (r *SimRouter) ClusterMode() string {
	r.shardMu.RLock()
	defer r.shardMu.RUnlock()
	return r.clusterMode
}

func (r *SimRouter) ShardEpoch() uint32 {
	r.shardMu.RLock()
	defer r.shardMu.RUnlock()
	return r.shardEpoch
}

func (r *SimRouter) triggerRebalance(force bool) {
	select {
	case r.rebalanceCh <- force:
	default:
	}
}

func (r *SimRouter) wireNode(n *simNode) {
	n.link.onConnect = func() {
		if r.IsSharded() {
			r.triggerRebalance(true)
		}
	}
	n.link.onControl = func(subtype byte, body string) {
		switch subtype {
		case ctrlMetrics:
			var m SimMetrics
			if json.Unmarshal([]byte(body), &m) == nil {
				n.mu.Lock()
				n.metrics = m
				n.mu.Unlock()
			}
		case ctrlSessionBind:
			var b struct {
				ConnID         uint64 `json:"connId"`
				PlayerID       uint64 `json:"playerId"`
				ReconnectToken uint64 `json:"reconnectToken"`
			}
			if json.Unmarshal([]byte(body), &b) == nil && b.ReconnectToken != 0 {
				r.shardMu.Lock()
				r.tokenShard[b.ReconnectToken] = n.shardID
				if b.ConnID != 0 {
					r.connToken[b.ConnID] = b.ReconnectToken
				}
				r.shardMu.Unlock()
			}
		case ctrlGlobalLB:
			if !r.IsSharded() {
				return
			}
			var rep localLBReport
			if json.Unmarshal([]byte(body), &rep) == nil {
				r.shardMu.Lock()
				r.shardLBs[n.shardID] = rep
				r.shardMu.Unlock()
			}
		case ctrlChatBroadcast:
			if !r.IsSharded() {
				return
			}
			r.shardMu.RLock()
			peers := make([]*simNode, 0, len(r.shards))
			for _, other := range r.shards {
				if other.shardID != n.shardID && other.link.IsConnected() {
					peers = append(peers, other)
				}
			}
			r.shardMu.RUnlock()
			for _, other := range peers {
				_ = other.link.SendControl(0, ctrlChatBroadcast, body)
			}
		}
	}
	n.link.onShardState = func(handoffID uint64, blob []byte) {
		copied := make([]byte, len(blob))
		copy(copied, blob)
		if handoffID == 0 {
			if r.IsSharded() {
				if len(copied) > 0 {
					r.shardMu.Lock()
					r.shardCheckpoints[n.shardID] = copied
					r.shardMu.Unlock()
					r.lastCheckpointBytes.Store(int64(len(copied)))
					r.lastCheckpointAt.Store(time.Now().Unix())
				}
				return
			}
			// Legacy standby mode periodic warm checkpoint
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
	n.link.onBoundarySync = func(targetShardID uint64, payload []byte) {
		if !r.IsSharded() {
			return
		}
		r.shardMu.RLock()
		dst := r.shards[uint16(targetShardID)]
		r.shardMu.RUnlock()
		if dst != nil && dst.link.IsConnected() {
			copied := make([]byte, len(payload))
			copy(copied, payload)
			_ = dst.link.SendRawFrame(msgBoundarySync, uint64(n.shardID), copied)
		}
	}
	n.link.onEntityMigrate = func(targetShardID uint64, payload []byte) {
		if !r.IsSharded() {
			return
		}
		r.handleEntityMigrate(n, uint16(targetShardID), payload)
	}
	n.link.onShardLoad = func(payload []byte) {
		if !r.IsSharded() {
			return
		}
		pts := decodeShardLoad(payload)
		r.shardMu.Lock()
		r.shardLoads[n.shardID] = pts
		r.shardMu.Unlock()
	}
	n.link.onDisconnect = func() bool {
		if r.IsSharded() {
			return r.handleShardDisconnect(n)
		}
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

func (r *SimRouter) handleEntityMigrate(src *simNode, targetID uint16, payload []byte) {
	if len(payload) < 4 {
		return
	}
	r.shardMu.RLock()
	dst := r.shards[targetID]
	r.shardMu.RUnlock()
	if dst == nil || !dst.link.IsConnected() {
		log.Printf("[cluster] migrate drop: target shard %d offline", targetID)
		return
	}
	copied := make([]byte, len(payload))
	copy(copied, payload)
	// CRITICAL TCP ORDERING: enqueue MSG_ENTITY_MIGRATE onto destination FIRST
	// so dst installs ClientSession before any subsequent client MSG_DATA arrives.
	if err := dst.link.SendRawFrame(msgEntityMigrate, uint64(src.shardID), copied); err != nil {
		log.Printf("[cluster] migrate send to shard %d failed: %v", targetID, err)
		return
	}
	count := int(binary.BigEndian.Uint32(copied[0:4]))
	if count == 0 || 4+count*8 > len(copied) {
		return
	}
	for i := 0; i < count; i++ {
		off := 4 + i*8
		cid := binary.BigEndian.Uint64(copied[off : off+8])
		cb := src.link.TakeConn(cid)
		if cb == nil {
			continue
		}
		if err := dst.link.RegisterExistingConn(cid, cb); err != nil {
			continue
		}
		r.shardMu.Lock()
		if rc, ok := r.routedConns[cid]; ok {
			rc.node.Store(dst)
		}
		if tok, ok := r.connToken[cid]; ok && tok != 0 {
			r.tokenShard[tok] = targetID
		}
		r.shardMu.Unlock()
	}
}

func (r *SimRouter) handleShardDisconnect(dead *simNode) bool {
	r.switchMu.Lock()
	defer r.switchMu.Unlock()

	r.shardMu.Lock()
	delete(r.shardLoads, dead.shardID)
	delete(r.shardLBs, dead.shardID)
	oldBox, hadOldBox := r.shardBoxes[dead.shardID]
	cp := r.shardCheckpoints[dead.shardID]
	delete(r.shardCheckpoints, dead.shardID)

	var alive []*simNode
	for _, s := range r.shards {
		if s.shardID != dead.shardID && s.link.IsConnected() {
			alive = append(alive, s)
		}
	}
	sort.Slice(alive, func(i, j int) bool {
		return alive[i].shardID < alive[j].shardID
	})
	if len(alive) == 0 {
		r.shardMu.Unlock()
		return false
	}

	// Compute new boxes covering remaining live shards
	slots := make([]ShardSlot, 0, len(alive))
	var pts []PlayerLoadPoint
	for _, s := range alive {
		slots = append(slots, ShardSlot{ID: s.shardID, Key: s.key, Weight: 1.0})
		pts = append(pts, r.shardLoads[s.shardID]...)
	}
	boxes, _ := PlanWidestGapBSP(
		pts,
		slots,
		r.worldParams.Width,
		r.worldParams.Height,
		r.worldParams.Margin,
		r.worldParams.TotalFood,
		r.worldParams.TotalVirus,
		r.worldParams.TotalBots,
		nil,
		true,
	)

	// Pick absorbing shard covering the center of dead shard's old box
	absorbing := alive[0]
	if hadOldBox {
		cx := 0.5 * (oldBox.MinX + oldBox.MaxX)
		cy := 0.5 * (oldBox.MinY + oldBox.MaxY)
		for _, b := range boxes {
			if b.Contains(cx, cy) {
				if cand, ok := r.shards[b.ID]; ok && cand.link.IsConnected() {
					absorbing = cand
					break
				}
			}
		}
	}
	// Remap all reconnectTokens pointing to dead shard -> absorbing shard immediately
	for tok, sid := range r.tokenShard {
		if sid == dead.shardID {
			r.tokenShard[tok] = absorbing.shardID
		}
	}
	r.shardMu.Unlock()

	// Send updated SHARD_MAP BEFORE SHARD_MERGE so the absorbing shard already owns
	// the dead shard's bounds and will NOT try to migrate merged players back out to it.
	r.applyShardBoxes(boxes)

	if len(cp) > 0 {
		hid := r.nextHandoffID.Add(1)
		ackCh := make(chan bool, 1)
		absorbing.mu.Lock()
		absorbing.waitAck[hid] = ackCh
		absorbing.mu.Unlock()
		err := absorbing.link.SendShardMerge(hid, cp)
		ok := false
		if err == nil {
			select {
			case ok = <-ackCh:
			case <-time.After(6 * time.Second):
				ok = false
			}
		}
		absorbing.mu.Lock()
		delete(absorbing.waitAck, hid)
		absorbing.mu.Unlock()
		if !ok {
			log.Printf("[cluster] SHARD_MERGE dead=%d -> absorb=%d failed (err=%v)", dead.shardID, absorbing.shardID, err)
		} else {
			log.Printf("[cluster] SHARD_MERGE dead=%d -> absorb=%d complete (cp=%d bytes)", dead.shardID, absorbing.shardID, len(cp))
		}
	}

	return true
}

func (r *SimRouter) applyShardBoxes(boxes []ShardBox) {
	r.shardMu.Lock()
	r.shardEpoch++
	ep := r.shardEpoch
	nextMap := make(map[uint16]ShardBox, len(boxes))
	for _, b := range boxes {
		nextMap[b.ID] = b
	}
	r.shardBoxes = nextMap
	nodes := make([]*simNode, 0, len(boxes))
	for _, b := range boxes {
		if n, ok := r.shards[b.ID]; ok && n.link.IsConnected() {
			nodes = append(nodes, n)
		}
	}
	r.shardMu.Unlock()

	for _, n := range nodes {
		msg := struct {
			Epoch     uint32     `json:"epoch"`
			MyShardID uint16     `json:"myShardId"`
			Shards    []ShardBox `json:"shards"`
		}{
			Epoch:     ep,
			MyShardID: n.shardID,
			Shards:    boxes,
		}
		raw, err := json.Marshal(msg)
		if err == nil {
			_ = n.link.SendControl(0, ctrlShardMap, string(raw))
		}
	}
}

func (r *SimRouter) rebalanceShards(force bool) {
	r.shardMu.RLock()
	if r.clusterMode != "sharded" {
		r.shardMu.RUnlock()
		return
	}
	var alive []*simNode
	var pts []PlayerLoadPoint
	for _, s := range r.shards {
		if s.link.IsConnected() {
			alive = append(alive, s)
			pts = append(pts, r.shardLoads[s.shardID]...)
		}
	}
	params := r.worldParams
	prev := r.shardBoxes
	r.shardMu.RUnlock()

	if len(alive) == 0 {
		return
	}
	sort.Slice(alive, func(i, j int) bool {
		return alive[i].shardID < alive[j].shardID
	})
	slots := make([]ShardSlot, len(alive))
	for i, s := range alive {
		slots[i] = ShardSlot{ID: s.shardID, Key: s.key, Weight: 1.0}
	}
	boxes, changed := PlanWidestGapBSP(
		pts,
		slots,
		params.Width,
		params.Height,
		params.Margin,
		params.TotalFood,
		params.TotalVirus,
		params.TotalBots,
		prev,
		force,
	)
	if changed {
		r.applyShardBoxes(boxes)
	}
}

func (r *SimRouter) broadcastGlobalLB() {
	r.shardMu.RLock()
	if r.clusterMode != "sharded" || len(r.shards) <= 1 {
		r.shardMu.RUnlock()
		return
	}
	var merged []localLBEntry
	total, alive, dead, spect, bots := 0, 0, 0, 0, 0
	for sid, rep := range r.shardLBs {
		n := r.shards[sid]
		if n == nil || !n.link.IsConnected() {
			continue
		}
		merged = append(merged, rep.Entries...)
		total += rep.PlayersTotal
		alive += rep.PlayersAlive
		dead += rep.PlayersDead
		spect += rep.PlayersSpect
		bots += rep.BotsTotal
	}
	var nodes []*simNode
	for _, n := range r.shards {
		if n.link.IsConnected() {
			nodes = append(nodes, n)
		}
	}
	r.shardMu.RUnlock()

	if len(nodes) <= 1 {
		return
	}
	sort.Slice(merged, func(i, j int) bool {
		if merged[i].Score != merged[j].Score {
			return merged[i].Score > merged[j].Score
		}
		return merged[i].ID < merged[j].ID
	})
	if len(merged) > 20 {
		merged = merged[:20]
	}
	out := localLBReport{
		PlayersTotal: total,
		PlayersAlive: alive,
		PlayersDead:  dead,
		PlayersSpect: spect,
		BotsTotal:    bots,
		Entries:      merged,
	}
	raw, err := json.Marshal(out)
	if err != nil {
		return
	}
	for _, n := range nodes {
		_ = n.link.SendControl(0, ctrlGlobalLB, string(raw))
	}
}

func decodeShardLoad(buf []byte) []PlayerLoadPoint {
	if len(buf) < 6 {
		return nil
	}
	cnt := int(binary.BigEndian.Uint32(buf[2:6]))
	if 6+cnt*23 > len(buf) {
		return nil
	}
	out := make([]PlayerLoadPoint, 0, cnt)
	pos := 6
	for i := 0; i < cnt; i++ {
		pid := binary.BigEndian.Uint64(buf[pos : pos+8])
		x := float64(math.Float32frombits(binary.BigEndian.Uint32(buf[pos+8 : pos+12])))
		y := float64(math.Float32frombits(binary.BigEndian.Uint32(buf[pos+12 : pos+16])))
		r := float64(math.Float32frombits(binary.BigEndian.Uint32(buf[pos+16 : pos+20])))
		cells := binary.BigEndian.Uint16(buf[pos+20 : pos+22])
		isHuman := buf[pos+22] != 0
		pos += 23
		out = append(out, PlayerLoadPoint{
			PlayerID: pid,
			X:        x,
			Y:        y,
			MaxR:     r,
			Cells:    cells,
			IsHuman:  isHuman,
		})
	}
	return out
}

func (r *SimRouter) Start() {
	if r.IsSharded() {
		r.shardMu.RLock()
		nodes := make([]*simNode, 0, len(r.shards))
		for _, n := range r.shards {
			nodes = append(nodes, n)
		}
		rebSec := r.worldParams.RebalanceSec
		r.shardMu.RUnlock()
		for _, n := range nodes {
			n.link.Start()
		}
		go func() {
			if rebSec <= 0 {
				rebSec = 2
			}
			rebTk := time.NewTicker(time.Duration(rebSec) * time.Second)
			lbTk := time.NewTicker(1 * time.Second)
			defer rebTk.Stop()
			defer lbTk.Stop()
			for {
				select {
				case <-r.stopCh:
					return
				case force := <-r.rebalanceCh:
					r.rebalanceShards(force)
				case <-rebTk.C:
					r.rebalanceShards(false)
				case <-lbTk.C:
					r.broadcastGlobalLB()
				}
			}
		}()
		return
	}
	r.primary.link.Start()
	if r.secondary != nil {
		r.secondary.link.Start()
	}
}

func (r *SimRouter) Stop() {
	r.stopOnce.Do(func() {
		close(r.stopCh)
	})
	if r.IsSharded() {
		r.shardMu.RLock()
		nodes := make([]*simNode, 0, len(r.shards))
		for _, n := range r.shards {
			nodes = append(nodes, n)
		}
		r.shardMu.RUnlock()
		for _, n := range nodes {
			n.link.Stop()
		}
		return
	}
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
	if r.IsSharded() {
		r.shardMu.RLock()
		defer r.shardMu.RUnlock()
		for _, n := range r.shards {
			if n.link.IsConnected() {
				return true
			}
		}
		return false
	}
	n := r.activeNode()
	return n != nil && n.link.IsConnected()
}

func (r *SimRouter) pickNodeForHello(raw []byte) *simNode {
	var token uint64
	// Verified against src/wire.rs wrap_plain_frame + encode_hello:
	// [flags=0x00(1)][seq(2)][OP_HELLO=0x00(1)][ver(1)][client_rand(8)][proof(4)][reconnect_token(8)]
	if len(raw) >= 25 && raw[0] == 0x00 && raw[3] == 0x00 {
		token = binary.BigEndian.Uint64(raw[17:25])
	}
	r.shardMu.RLock()
	defer r.shardMu.RUnlock()
	if token != 0 {
		if sid, ok := r.tokenShard[token]; ok {
			if n := r.shards[sid]; n != nil && n.link.IsConnected() {
				return n
			}
		}
	}
	// Otherwise pick least-loaded connected shard using real-time connection count
	var best *simNode
	bestConns := int(^uint(0) >> 1)
	for _, n := range r.shards {
		if !n.link.IsConnected() {
			continue
		}
		c := n.link.ConnCount()
		if best == nil || c < bestConns || (c == bestConns && n.shardID < best.shardID) {
			best = n
			bestConns = c
		}
	}
	return best
}

func (r *SimRouter) unregisterRoutedConn(id uint64) {
	r.shardMu.Lock()
	delete(r.routedConns, id)
	delete(r.connToken, id)
	r.shardMu.Unlock()
}

func (r *SimRouter) RegisterConn(onFrame func(byte, []byte)) (*RoutedConn, error) {
	if r.IsSharded() {
		if !r.IsConnected() {
			return nil, errors.New("sim offline")
		}
		id := r.nextConnID.Add(1)
		rc := &RoutedConn{
			id:      id,
			router:  r,
			onFrame: onFrame,
		}
		r.shardMu.Lock()
		r.routedConns[id] = rc
		r.shardMu.Unlock()
		return rc, nil
	}
	n := r.activeNode()
	if n == nil {
		return nil, errors.New("sim offline")
	}
	id, err := n.link.RegisterConn(onFrame)
	if err != nil {
		return nil, err
	}
	rc := &RoutedConn{
		id:      id,
		router:  r,
		onFrame: onFrame,
	}
	rc.node.Store(n)
	return rc, nil
}

func (r *SimRouter) NodeStatuses() []SimNodeStatus {
	if r.IsSharded() {
		r.shardMu.RLock()
		nodes := make([]*simNode, 0, len(r.shards))
		for _, n := range r.shards {
			nodes = append(nodes, n)
		}
		boxes := make(map[uint16]ShardBox, len(r.shardBoxes))
		for k, v := range r.shardBoxes {
			boxes[k] = v
		}
		r.shardMu.RUnlock()
		sort.Slice(nodes, func(i, j int) bool {
			return nodes[i].shardID < nodes[j].shardID
		})
		out := make([]SimNodeStatus, 0, len(nodes))
		for _, n := range nodes {
			n.mu.RLock()
			m := n.metrics
			n.mu.RUnlock()
			var bp *ShardBox
			if b, ok := boxes[n.shardID]; ok {
				bc := b
				bp = &bc
			}
			out = append(out, SimNodeStatus{
				Key:       n.key,
				ShardID:   n.shardID,
				Addr:      n.link.addr,
				Connected: n.link.IsConnected(),
				Active:    n.link.IsConnected(),
				Box:       bp,
				Metrics:   m,
			})
		}
		return out
	}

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
			ShardID:   n.shardID,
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

// SwitchActive performs a planned live checkpoint handoff between primary and secondary (standby mode).
func (r *SimRouter) SwitchActive(targetKey string) error {
	if r.IsSharded() {
		return errors.New("SwitchActive is only available in standby mode; sharded mode rebalances automatically")
	}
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

func (r *SimRouter) ResetWorld() error {
	if r.IsSharded() {
		r.shardMu.RLock()
		nodes := make([]*simNode, 0, len(r.shards))
		for _, n := range r.shards {
			if n.link.IsConnected() {
				nodes = append(nodes, n)
			}
		}
		r.shardMu.RUnlock()
		if len(nodes) == 0 {
			return errors.New("no connected shard nodes")
		}
		var lastErr error
		for _, n := range nodes {
			if err := n.link.SendControl(0, ctrlWorldReset, "{}"); err != nil {
				lastErr = err
			}
		}
		return lastErr
	}
	r.activeMu.RLock()
	active := r.active
	r.activeMu.RUnlock()
	n := r.primary
	if active == "secondary" && r.secondary != nil {
		n = r.secondary
	}
	if n == nil || !n.link.IsConnected() {
		return errors.New("active simulation node is offline")
	}
	return n.link.SendControl(0, ctrlWorldReset, "{}")
}

func (r *SimRouter) SetSecondaryAddr(addr string) error {
	if r.IsSharded() {
		_, err := r.AddShardNode(addr)
		return err
	}
	r.switchMu.Lock()
	defer r.switchMu.Unlock()
	r.activeMu.RLock()
	active := r.active
	r.activeMu.RUnlock()
	if active == "secondary" {
		return errors.New("cannot change secondary address while secondary is active; switch back to primary first")
	}
	if r.secondary != nil {
		r.secondary.link.Stop()
		r.secondary = nil
	}
	addr = trimAddr(addr)
	if addr != "" {
		n := newSimNode("secondary", 1, addr, r.gwName)
		r.wireNode(n)
		r.secondary = n
		n.link.Start()
		log.Printf("[cluster] secondary target updated -> %s", addr)
	} else {
		log.Printf("[cluster] secondary target cleared")
	}
	return nil
}

func trimAddr(s string) string {
	for len(s) > 0 && (s[0] == ' ' || s[0] == '\t' || s[0] == '\r' || s[0] == '\n') {
		s = s[1:]
	}
	for len(s) > 0 && (s[len(s)-1] == ' ' || s[len(s)-1] == '\t' || s[len(s)-1] == '\r' || s[len(s)-1] == '\n') {
		s = s[:len(s)-1]
	}
	return s
}
