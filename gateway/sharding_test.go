package main

import (
	"encoding/binary"
	"fmt"
	"math"
	"net"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"
)

func TestWidestGapBSPPlanner(t *testing.T) {
	var pts []PlayerLoadPoint
	for i := 0; i < 20; i++ {
		pts = append(pts, PlayerLoadPoint{
			PlayerID: uint64(i + 1),
			X:        1400 + float64(i*15),
			Y:        5000 + float64((i%5)*20),
			MaxR:     50,
			Cells:    1,
			IsHuman:  true,
		})
		pts = append(pts, PlayerLoadPoint{
			PlayerID: uint64(i + 101),
			X:        8400 + float64(i*15),
			Y:        5000 + float64((i%5)*20),
			MaxR:     50,
			Cells:    1,
			IsHuman:  true,
		})
	}
	slots := []ShardSlot{
		{ID: 0, Key: "shard-0", Weight: 1},
		{ID: 1, Key: "shard-1", Weight: 1},
	}
	boxes, changed := PlanWidestGapBSP(pts, slots, 10000, 10000, 120, 1000, 50, 20, nil, true)
	if !changed || len(boxes) != 2 {
		t.Fatalf("expected 2 boxes with changed=true, got len=%d changed=%v", len(boxes), changed)
	}
	if boxes[0].MaxX <= 2000 || boxes[0].MaxX >= 8000 {
		t.Fatalf("expected vertical cut inside widest gap (2000..8000), got %v", boxes[0].MaxX)
	}
	if boxes[0].FoodQuota+boxes[1].FoodQuota != 1000 ||
		boxes[0].VirusQuota+boxes[1].VirusQuota != 50 ||
		boxes[0].BotQuota+boxes[1].BotQuota != 20 {
		t.Fatalf("quota sum mismatch: %+v %+v", boxes[0], boxes[1])
	}

	prev := map[uint16]ShardBox{0: boxes[0], 1: boxes[1]}
	_, changedAgain := PlanWidestGapBSP(pts, slots, 10000, 10000, 120, 1000, 50, 20, prev, false)
	if changedAgain {
		t.Fatal("expected hysteresis changed=false on balanced layout")
	}

	for _, n := range []int{3, 4} {
		sl := make([]ShardSlot, n)
		for i := 0; i < n; i++ {
			sl[i] = ShardSlot{ID: uint16(i), Key: fmt.Sprintf("shard-%d", i), Weight: 1}
		}
		bs, ch := PlanWidestGapBSP(pts, sl, 10000, 10000, 120, 1000, 50, 20, nil, true)
		if !ch || len(bs) != n {
			t.Fatalf("n=%d: expected %d boxes, got %d (ch=%v)", n, n, len(bs), ch)
		}
		sf, sv, sb := 0, 0, 0
		for _, b := range bs {
			sf += b.FoodQuota
			sv += b.VirusQuota
			sb += b.BotQuota
		}
		if sf != 1000 || sv != 50 || sb != 20 {
			t.Fatalf("n=%d: quota sum mismatch food=%d virus=%d bot=%d", n, sf, sv, sb)
		}
	}
}

func makeTempShardDataDir(t *testing.T) string {
	t.Helper()
	tmp := t.TempDir()
	_ = os.MkdirAll(filepath.Join(tmp, "bots", "skins"), 0o755)
	worldJSON := `{
  "name": "shard-test",
  "serverName": "Shard Test",
  "width": 10000,
  "height": 10000,
  "seed": 12345,
  "tickRate": 40,
  "workers": 1,
  "gridCellSize": 1024,
  "foodAmount": 200,
  "foodMinMass": 1.0,
  "foodMaxMass": 3.0,
  "foodMassGrow": true,
  "virusAmount": 10,
  "virusNaturalMaxAmount": 20,
  "virusMaxAmount": 50,
  "virusMinMass": 100.0,
  "virusMaxMass": 102.0,
  "virusMaxPoppedMass": 36.0,
  "virusEqualPopSize": false,
  "virusMaxCells": 16,
  "virusShootSpeed": 780.0,
  "virusPopSplitSpeed": 0.0,
  "virusPushScale": 1.0,
  "feederMinMass": 222.0,
  "feederMaxMass": 0.0,
  "feederSpawnIntervalSec": 1.0,
  "feederSpawnAmount": 1,
  "virusWeights": [1, 1, 1],
  "playerMinMass": 100.0,
  "playerMaxMass": 22500.0,
  "playerStartMass": 200.0,
  "playerMinSplitMass": 35.0,
  "playerMinEjectMass": 35.0,
  "playerMaxCells": 16,
  "playerSpeed": 1.0,
  "playerDecayRate": 0.002,
  "playerDecayCap": 0.0,
  "playerRecombineSec": 30.0,
  "playerDisconnectSec": 30.0,
  "playerBotGrow": true,
  "maxPlayers": 200,
  "leaderboardSize": 20,
  "splitSpeed": 780.0,
  "ejectSpeed": 780.0,
  "ejectMass": 13.0,
  "ejectCost": 18.0,
  "ejectCooldownSec": 0.04,
  "ejectVirus": false,
  "eatRatio": 1.15,
  "mobilePhysics": false,
  "rollbackInvulnSec": 2.0,
  "autoResetFillRatio": 0.0,
  "autoResetHoldSec": 10.0,
  "autoResetWhenNoSpawn": false
}`
	botJSON := `{"enabled":false,"count":0,"maxTotalPlayers":0,"decisionIntervalSec":0.16,"respawnDelaySec":2.0,"visionRadius":2000,"fearRadius":600,"huntRadius":500,"splitRatio":1.4,"skinChance":0}`
	_ = os.WriteFile(filepath.Join(tmp, "world.json"), []byte(worldJSON), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "bots", "behavior.json"), []byte(botJSON), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "bots", "names.txt"), []byte("BotA\nBotB\n"), 0o644)
	_ = os.WriteFile(filepath.Join(tmp, "backends.json"), []byte(`[]`), 0o644)
	return tmp
}

func startShardSim(t *testing.T, simBin, dataDir, v2Dir, addr, role, name string) *exec.Cmd {
	t.Helper()
	cmd := exec.Command(simBin,
		"--serve",
		"--role", role,
		"--node-name", name,
		"--listen", addr,
		"--checkpoint-ticks", "0",
		"--config", filepath.Join(dataDir, "world.json"),
		"--bots-config", filepath.Join(dataDir, "bots", "behavior.json"),
		"--bots-names", filepath.Join(dataDir, "bots", "names.txt"),
		"--bots-skins", filepath.Join(dataDir, "bots", "skins"),
		"--web-skins", filepath.Join(v2Dir, "web", "skins"),
	)
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	return cmd
}

func shardFreeAddr(t *testing.T) string {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	a := l.Addr().String()
	_ = l.Close()
	return a
}

func shardEncodeJoin(name string, spawnX, spawnY float32) []byte {
	nb := []byte(name)
	out := make([]byte, 0, 32)
	out = append(out, 0x01, 0x01, byte(len(nb))) // OP_JOIN, flags=has_spawn_target, nlen
	out = append(out, nb...)
	out = append(out, 0) // SkinSpec::None
	var b [4]byte
	binary.BigEndian.PutUint32(b[:], math.Float32bits(spawnX))
	out = append(out, b[:]...)
	binary.BigEndian.PutUint32(b[:], math.Float32bits(spawnY))
	out = append(out, b[:]...)
	return out
}

func shardSnapHasMine(pay []byte) bool {
	if len(pay) < 14 || pay[0] != 0x11 {
		return false
	}
	cnt := int(binary.BigEndian.Uint16(pay[12:14]))
	pos := 14
	for i := 0; i < cnt; i++ {
		var ok bool
		_, pos, ok = readFoVarint(pay, pos) // id delta
		if !ok || pos >= len(pay) {
			return false
		}
		eflags := pay[pos]
		pos++
		if eflags&0x08 != 0 { // EFLAG_IS_MINE
			return true
		}
		if eflags&0x10 != 0 { // EFLAG_HAS_OWNER
			_, pos, ok = readFoVarint(pay, pos)
			if !ok {
				return false
			}
		}
		if pos+4 > len(pay) { // dx, dy
			return false
		}
		pos += 4
		_, pos, ok = readFoVarint(pay, pos) // mass10
		if !ok {
			return false
		}
	}
	return false
}

func shardEncodeInput(seq uint16, dx, dy int16) []byte {
	var out [10]byte
	out[0] = 0x03 // OP_INPUT
	binary.BigEndian.PutUint16(out[1:3], seq)
	binary.BigEndian.PutUint16(out[3:5], 0)
	binary.BigEndian.PutUint16(out[5:7], uint16(dx))
	binary.BigEndian.PutUint16(out[7:9], uint16(dy))
	out[9] = 0
	return out[:]
}

func connectShardPlayer(t *testing.T, wsURL string, cRand, reconnectTok uint64) (*foWSClient, *foCipher, uint64, uint64, bool) {
	t.Helper()
	ws := dialFailoverWS(t, wsURL)
	if err := ws.writeBin(buildTestHello(0x5AF3C0DE, cRand, reconnectTok)); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	op, pay, _, err := ws.readFrame(4 * time.Second)
	if err != nil || op != 0x02 {
		t.Fatalf("read welcome failed: op=%d err=%v", op, err)
	}
	sRand, seed, pid, tok, resumed, ok := parseFoWelcome(pay)
	if !ok {
		t.Fatalf("parse welcome failed (len=%d)", len(pay))
	}
	return ws, newFoCipher(cRand, sRand, seed), pid, tok, resumed
}

func TestLiveMultiSlaveShardingMigrationAndZeroDisconnect(t *testing.T) {
	v2Dir, _ := filepath.Abs("..")
	simBin := simBinaryPath(t, v2Dir)
	dataDir := makeTempShardDataDir(t)

	addr0 := shardFreeAddr(t)
	addr1 := shardFreeAddr(t)
	p0 := startShardSim(t, simBin, dataDir, v2Dir, addr0, "primary", "shard-0")
	defer func() { _ = p0.Process.Kill(); _, _ = p0.Process.Wait() }()
	p1 := startShardSim(t, simBin, dataDir, v2Dir, addr1, "shard", "shard-1")
	defer func() { _ = p1.Process.Kill(); _, _ = p1.Process.Wait() }()

	router := NewSimRouter(addr0, "", "shard-test-gw", false)
	router.ConfigureSharding(ShardWorldParams{
		Width:        10000,
		Height:       10000,
		TotalFood:    200,
		TotalVirus:   10,
		TotalBots:    0,
		RebalanceSec: 2,
		Margin:       120,
	}, []string{addr1})
	router.Start()
	defer router.Stop()

	waitForTrue(t, 6*time.Second, func() bool {
		ns := router.NodeStatuses()
		return len(ns) == 2 && ns[0].Connected && ns[1].Connected && router.ShardEpoch() >= 1 && ns[0].Box != nil && ns[1].Box != nil
	}, "both shards connected and partitioned")

	auth, _ := NewAdminAuth("pw")
	p2p := NewP2PManager(false, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(dataDir, filepath.Join(v2Dir, "web"), ServicesConfig{RateLimitFramesPerSec: 240}, router, p2p, auth, st, NewIPConnTracker(16), "")
	ts := httptest.NewServer(mux)
	defer ts.Close()

	// Connect Player A on left side (x=4700), Player B on right side (x=5300)
	wsA, cA, pidA, _, _ := connectShardPlayer(t, ts.URL, 0x1111222233334444, 0)
	defer func() { _ = wsA.conn.Close() }()
	wsB, cB, pidB, _, _ := connectShardPlayer(t, ts.URL, 0x5555666677778888, 0)
	defer func() { _ = wsB.conn.Close() }()

	if err := wsA.writeBin(cA.encode(1, shardEncodeJoin("Alpha", 4700, 5000))); err != nil {
		t.Fatal(err)
	}
	if err := wsB.writeBin(cB.encode(1, shardEncodeJoin("Beta", 5300, 5000))); err != nil {
		t.Fatal(err)
	}

	// Move Alpha steadily RIGHT across the x=5000 cut line for 3 seconds (zero disconnects allowed!)
	seenMineAfterStart := 0
	seq := uint16(2)
	deadline := time.Now().Add(3500 * time.Millisecond)
	nextInput := time.Now()
	for time.Now().Before(deadline) {
		if time.Now().After(nextInput) {
			nextInput = time.Now().Add(80 * time.Millisecond)
			if err := wsA.writeBin(cA.encode(seq, shardEncodeInput(seq, 250, 0))); err != nil {
				t.Fatalf("Player A write failed during cross-shard migration: %v", err)
			}
			seq++
		}
		op, pay, closeCode, err := wsA.readFrame(300 * time.Millisecond)
		if err != nil {
			continue
		}
		if op == 0x08 {
			t.Fatalf("Player A disconnected during live shard migration! closeCode=%d", closeCode)
		}
		if op == 0x02 {
			if plain, ok := cA.decode(pay); ok && shardSnapHasMine(plain) {
				seenMineAfterStart++
			}
		}
	}

	ns := router.NodeStatuses()
	totalOut := ns[0].Metrics.MigrationsOut + ns[1].Metrics.MigrationsOut
	totalIn := ns[0].Metrics.MigrationsIn + ns[1].Metrics.MigrationsIn
	t.Logf("[sharding-migrate] pidA=%d pidB=%d snapsMine=%d migOut=%d migIn=%d s0=(%d..%d) s1=(%d..%d)",
		pidA, pidB, seenMineAfterStart, totalOut, totalIn,
		int(ns[0].Box.MinX), int(ns[0].Box.MaxX), int(ns[1].Box.MinX), int(ns[1].Box.MaxX))
	if seenMineAfterStart < 5 {
		t.Fatalf("expected continuous is_mine snapshots for Player A, got %d", seenMineAfterStart)
	}
	if totalOut == 0 || totalIn == 0 {
		t.Fatalf("expected at least one cross-shard migration (out=%d, in=%d)", totalOut, totalIn)
	}
}

func TestLiveMultiSlaveDynamicJoinAndSuddenCrashRecovery(t *testing.T) {
	v2Dir, _ := filepath.Abs("..")
	simBin := simBinaryPath(t, v2Dir)
	dataDir := makeTempShardDataDir(t)

	addr0 := shardFreeAddr(t)
	addr1 := shardFreeAddr(t)
	p0 := startShardSim(t, simBin, dataDir, v2Dir, addr0, "primary", "shard-0")
	defer func() { _ = p0.Process.Kill(); _, _ = p0.Process.Wait() }()

	// Start with 1 shard ONLY
	router := NewSimRouter(addr0, "", "shard-crash-gw", true)
	router.ConfigureSharding(ShardWorldParams{
		Width:        10000,
		Height:       10000,
		TotalFood:    200,
		TotalVirus:   10,
		TotalBots:    0,
		RebalanceSec: 2,
		Margin:       120,
	}, nil)
	router.Start()
	defer router.Stop()

	waitForTrue(t, 5*time.Second, func() bool {
		return router.IsConnected() && router.ShardEpoch() >= 1
	}, "initial shard-0 online")
	initialEpoch := router.ShardEpoch()

	auth, _ := NewAdminAuth("pw")
	p2p := NewP2PManager(false, nil)
	st := &GatewayStats{startedAt: time.Now()}
	mux := buildMux(dataDir, filepath.Join(v2Dir, "web"), ServicesConfig{RateLimitFramesPerSec: 240}, router, p2p, auth, st, NewIPConnTracker(16), "")
	ts := httptest.NewServer(mux)
	defer ts.Close()

	// Connect Player A on shard-0
	wsA, cA, pidA, _, _ := connectShardPlayer(t, ts.URL, 0xAAAA000000000001, 0)
	defer func() { _ = wsA.conn.Close() }()
	_ = wsA.writeBin(cA.encode(1, shardEncodeJoin("Survivor", 2000, 5000)))

	// Dynamically start shard-1 & add to live router
	p1 := startShardSim(t, simBin, dataDir, v2Dir, addr1, "shard", "shard-1")
	if _, err := router.AddShardNode(addr1); err != nil {
		t.Fatalf("AddShardNode failed: %v", err)
	}
	waitForTrue(t, 6*time.Second, func() bool {
		ns := router.NodeStatuses()
		return len(ns) == 2 && ns[0].Connected && ns[1].Connected && router.ShardEpoch() > initialEpoch
	}, "dynamic shard-1 joined and rebalanced")

	// Connect Player B (placed onto least-loaded shard-1 via real-time ConnCount)
	wsB, cB, pidB, tokB, _ := connectShardPlayer(t, ts.URL, 0xBBBB000000000002, 0)
	_ = wsB.writeBin(cB.encode(1, shardEncodeJoin("Victim", 8000, 5000)))
	// Wait 1.6s so a fresh 1 Hz warm checkpoint containing Victim's cell lands in Gateway cache.
	time.Sleep(1600 * time.Millisecond)

	waitForTrue(t, 4*time.Second, func() bool {
		router.shardMu.RLock()
		cpLen := len(router.shardCheckpoints[1])
		router.shardMu.RUnlock()
		return cpLen > 0
	}, "shard-1 warm checkpoint cached on gateway")

	// SUDDEN CRASH: Kill shard-1!
	killAt := time.Now()
	if err := p1.Process.Kill(); err != nil {
		t.Fatalf("kill shard-1: %v", err)
	}
	_, _ = p1.Process.Wait()

	// Verify Player B receives WS 4010 migrating
	got4010 := false
	for i := 0; i < 64; i++ {
		op, _, code, err := wsB.readFrame(3 * time.Second)
		if err != nil {
			break
		}
		if op == 0x08 {
			if code == 4010 {
				got4010 = true
			}
			break
		}
	}
	_ = wsB.conn.Close()
	if !got4010 {
		t.Fatal("expected Player B on killed shard-1 to receive WS 4010 migrating")
	}

	// Verify Player A on surviving shard-0 did NOT disconnect and still gets is_mine snapshots!
	aMineCount := 0
	for i := 0; i < 20; i++ {
		op, pay, code, err := wsA.readFrame(400 * time.Millisecond)
		if err != nil {
			continue
		}
		if op == 0x08 {
			t.Fatalf("Player A on surviving shard-0 disconnected! closeCode=%d", code)
		}
		if op == 0x02 {
			if plain, ok := cA.decode(pay); ok && shardSnapHasMine(plain) {
				aMineCount++
				if aMineCount >= 2 {
					break
				}
			}
		}
	}
	if aMineCount == 0 {
		t.Fatal("expected Player A on surviving shard-0 to continue receiving is_mine snapshots")
	}

	// Reconnect Player B using reconnectToken -> must resume on surviving shard-0 with same pidB!
	wsB2, cB2, pidB2, _, resumedB := connectShardPlayer(t, ts.URL, 0xCCCC000000000003, tokB)
	defer func() { _ = wsB2.conn.Close() }()
	if !resumedB || pidB2 != pidB {
		t.Fatalf("expected Player B resumed=true pid=%d, got resumed=%v pid=%d", pidB, resumedB, pidB2)
	}
	gotMineB2 := false
	for i := 0; i < 30; i++ {
		op, pay, _, err := wsB2.readFrame(500 * time.Millisecond)
		if err != nil {
			break
		}
		if op == 0x02 {
			if plain, ok := cB2.decode(pay); ok && shardSnapHasMine(plain) {
				gotMineB2 = true
				break
			}
		}
	}
	recoverMs := time.Since(killAt).Milliseconds()
	t.Logf("[sharding-crash] pidA=%d (0 disconnects, snaps=%d) | pidB=%d resumed=%v gotMine=%v recoverMs=%d",
		pidA, aMineCount, pidB2, resumedB, gotMineB2, recoverMs)
	if !gotMineB2 {
		t.Fatal("expected resumed Player B to receive is_mine snapshot from surviving shard-0")
	}
}
