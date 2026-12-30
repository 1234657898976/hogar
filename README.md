# AGAR2 V2

**Scaling Browser-Based Real-Time Multiplayer Games on Constrained Hardware: Zero-Ghost Dynamic Clustering, Hybrid Transport, and Sub-100 ms Crash Failover**

- **Author**: Sheng-Hong Guo (`Independent Researcher`, Kaohsiung, Taiwan) — `913223qaz@gmail.com`
- **License**: **GNU AGPLv3** + **Commercial Dual License** (see [`LICENSE`](LICENSE) and [`COMMERCIAL_LICENSE.md`](COMMERCIAL_LICENSE.md))
- **Artifact Status**: Reproducible source code, automated test suites, and benchmark harness (secrets, private keys, and deployment-specific credentials excluded).

## Architecture Overview
- **Authoritative Simulation Engine (`src/`)**: Pure safe Rust (`#![forbid(unsafe_code)]`, 40 TPS), `SpatialGrid` with incremental bucket resets, parallel snapshot encoding (`std::thread::scope`), `Widest-Gap` connectivity-based dynamic cluster planner (`src/cluster.rs`), and FNV-1a warm checkpoints.
- **Edge Gateway (`gateway/`)**: Go server implementing binary `INTLINK v1.1`, `CLIENT-WIRE v2` routing, WebRTC DataChannel support (`pion/webrtc/v4`), SSRF-safe `/skin-fetch`, per-IP connection caps, frame rate limiting, and synchronous warm-checkpoint auto-failover (`WS 4010`).
- **Multi-Worker Browser Client (`web/`)**: Three `OffscreenCanvas` Web Workers supporting automatic WebGL2 / Canvas 2D selection, live `renderScale` (`100% / 75% / 50%`), and hybrid transport toggle.
- **Zero-Dependency Load Generator (`gateway/cmd/loadtest/`)**: Supports `wss://`, `-proto agar2` (with `-debug` plaintext ablation flag), and `-proto moe`.

## Prerequisites
- Rust toolchain (tested on Rust 1.85+)
- Go toolchain (tested on Go 1.22+)

## Reproducing Tests & Benchmarks

### 1. Rust Physics, Wire, and Clustering Suites (40 tests)
```bash
cargo test --release
```
Print the `Widest-Gap` vs. `Grid 2x2/4x4` vs. `Quadtree` comparison table (Table 3 / Figure 4):
```bash
cargo test --release --test wire_intlink_cluster cluster_algorithm_comparison_report -- --nocapture
```

### 2. Extreme AI BOT Benchmark (up to 10,000 bots at 40 TPS)
```bash
cargo build --release
./target/release/agar2-v2-sim --bench-bots
```

### 3. Go Gateway, WebRTC P2P & Sudden-Kill Auto-Failover Tests (Figure 5)
```bash
cd gateway
go test -v -run "TestSuddenCrashAutoFailoverUserImpact|TestLiveMasterSlaveDynamicSwitch|TestWebRTCP2POfferDisabledAndRoundtrip" ./...
```

### 4. Build the Load Generator (`loadtest`)
```bash
cd gateway
go build -o ../loadtest ./cmd/loadtest
```
Example (plaintext ablation on local server):
```bash
./loadtest -proto agar2 -debug -url ws://127.0.0.1:6699/ws -clients 2000 -ramp-sec 4 -duration-sec 10 -input-hz 5
```

## Commercial Licensing
AGAR2 V2 is freely available for academic, research, and AGPLv3-compliant open-source use. For closed-source or proprietary commercial licensing without AGPLv3 obligations, please contact **Sheng-Hong Guo** (`913223qaz@gmail.com`).