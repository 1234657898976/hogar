# HOGAR (High-speed Ogar)

**HOGAR: Scaling Browser-Based Real-Time Multiplayer Games on Constrained Hardware**

- **Author**: Sheng-Hong Guo (`Independent Researcher`, Kaohsiung, Taiwan) — `913223qaz@gmail.com`
- **License**: **GNU AGPLv3** + **Commercial Dual License** (see [`LICENSE`](LICENSE) and [`COMMERCIAL_LICENSE.md`](COMMERCIAL_LICENSE.md))
- **Artifact Status**: Reproducible source code, default loopback configs, automated test suites, and benchmark harness (secrets, private keys, and deployment-specific credentials excluded).

## Architecture Overview
- **Authoritative Simulation Engine (`src/`)**: Pure safe Rust (`#![forbid(unsafe_code)]`, 40 TPS), `SpatialGrid` with incremental bucket resets, parallel snapshot encoding (`std::thread::scope`), `Widest-Gap` connectivity-based dynamic cluster planner (`src/cluster.rs`), stride-64 disjoint sharding IDs, live boundary ghost sync / migration, and FNV-1a warm checkpoints (`merge_into`).
- **Edge Gateway (`gateway/`)**: Go server implementing binary `INTLINK v1.1`, `CLIENT-WIRE v2` routing, live multi-slave `Widest-Gap` BSP coordinator (`gateway/shard_planner.go`, `RoutedConn`), WebRTC DataChannel support (`pion/webrtc/v4`), SSRF-safe `/skin-fetch`, per-IP connection caps, frame rate limiting, and synchronous warm-checkpoint auto-failover (`WS 4010`).
- **Multi-Worker Browser Client (`web/`)**: Three `OffscreenCanvas` Web Workers supporting automatic WebGL2 / Canvas 2D selection, live `renderScale` (`100% / 75% / 50%`), and hybrid transport toggle.
- **Zero-Dependency Load Generator (`gateway/cmd/loadtest/`)**: Supports `wss://`, `-proto agar2` (with `-debug` plaintext ablation flag), and `-proto moe`.

## Prerequisites
- Rust toolchain (tested on Rust 1.85+)
- Go toolchain (tested on Go 1.24+, matching `gateway/go.mod`)

## Quick Start (Run Live Full Stack)
Default configs (`data/services.json`, `data/client.json`, `data/world.json`, `data/backends.json`) bind safely to `127.0.0.1` and require **no** `secrets.json` for local testing.

1. Build the Rust simulation engine and Go gateway:
```bash
cargo build --release
cd gateway && go build -o ../gateway-bin . && cd ..
```
2. Terminal 1 — Start the simulation node:
```bash
./target/release/agar2-v2-sim --serve
```
3. Terminal 2 — Start the edge gateway:
```bash
./gateway-bin -data data -web web
```
4. Open `http://127.0.0.1:3030` in your browser (or check `http://127.0.0.1:3030/stats`).

## Paper-to-Artifact Reproducibility Matrix

| Paper Result | Command / Notes |
| :--- | :--- |
| Rust physics, wire, clustering & sharding unit tests (46 tests) | `cargo test --release` |
| **Table 3 / Figure 4** (`Widest-Gap` vs. Grid 2x2/4x4 vs. Quadtree) | `cargo test --release --test wire_intlink_cluster cluster_algorithm_comparison_report -- --nocapture` |
| **Table 4** (Live multi-slave `Widest-Gap` sharding & crash isolation) | `cargo build --release && cd gateway && go test -v -run "TestWidestGapBSPPlanner\|TestLiveMultiSlave" ./...` |
| **10,000-BOT scaling benchmark** (40 TPS) | `cargo build --release && ./target/release/agar2-v2-sim --bench-bots` |
| **Figure 5** (WebRTC P2P & sudden-kill failover) | `cargo build --release && cd gateway && go test -v -run "TestSuddenCrashAutoFailoverUserImpact\|TestLiveMasterSlaveDynamicSwitch\|TestWebRTCP2POfferDisabledAndRoundtrip" ./...` |
| **Full Go integration tests** | `cargo build --release && cd gateway && go test -v ./...` |
| **Table 2 / Figure 2** (2-core ARM64 saturation & RSS RAM) | See Linux CPU pinning + RSS commands below using `data/world_bench_25k.json` |
| **Figure 3** (Ablation A0–A3 at N = 2,000) | Toggle `--debug` (sim + `-debug` loadtest) and `workers` in `data/world_bench_25k.json` |

### Reproducing Table 2, Figure 2 & Figure 3 (Linux Two-Core Isolation + Memory RSS)
Raise file descriptors first and build the load generator:
```bash
ulimit -n 65536
cargo build --release
cd gateway && go build -o ../gateway-bin . && go build -o ../loadtest ./cmd/loadtest && cd ..
```

Start the server pinned to cores `0,1` on the identical `25,000 x 25,000` benchmark map (0 bots):
```bash
taskset -c 0,1 ./target/release/agar2-v2-sim --serve --config data/world_bench_25k.json --bots 0 &
SIM_PID=$!
taskset -c 0,1 ./gateway-bin -data data -web web -max-ip-conns 10000 -rate-limit 10000 &
GW_PID=$!
```

Run the load generator pinned to cores `2,3` (example: N = 2,000 encrypted; add `--debug` to sim and `-debug` to `loadtest` for plaintext ablation **A1**/**A3**):
```bash
taskset -c 2,3 ./loadtest -proto agar2 -url ws://127.0.0.1:3030/ws \
  -clients 2000 -ramp-sec 4 -duration-sec 10 -input-hz 5 \
  -split-every-sec 8 -eject-every-sec 6
```

Measure resident set size (RSS) memory for Table 2 and Figure 2(b):
```bash
ps -o pid,rss,vsz,comm -p $SIM_PID,$GW_PID
awk '/VmRSS/ {print}' /proc/$SIM_PID/status /proc/$GW_PID/status
```
(`rss` and `VmRSS` are reported in KiB; divide by `1024` for MB.)

When finished, stop the background test processes:
```bash
kill $GW_PID $SIM_PID
```

## Commercial Licensing
HOGAR is freely available for academic, research, and AGPLv3-compliant open-source use under the full **GNU Affero General Public License v3.0** (see [`LICENSE`](LICENSE)). For closed-source or proprietary commercial licensing without AGPLv3 obligations, please contact **Sheng-Hong Guo** (`913223qaz@gmail.com`). See [`COMMERCIAL_LICENSE.md`](COMMERCIAL_LICENSE.md) for details.
