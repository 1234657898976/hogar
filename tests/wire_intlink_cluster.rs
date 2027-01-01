use agar2_v2_sim::checkpoint::{restore_into, save_snapshot};
use agar2_v2_sim::cluster::{ClusterConfig, ClusterPlanner, PlayerClusterPoint};
use agar2_v2_sim::config::{BotConfig, WorldConfig};
use agar2_v2_sim::intlink::{
    encode_frame, encode_hello, encode_open, FrameReader, MSG_DATA, MSG_HEARTBEAT, MSG_HELLO,
    MSG_OPEN, ROLE_GATEWAY,
};
use agar2_v2_sim::server::{run_server, ServerOptions};
use agar2_v2_sim::sha256::sha256;
use agar2_v2_sim::wire::{
    compute_proof, decode_event, decode_hello, decode_input, decode_join, decode_snapshot,
    decode_welcome, encode_chat_c2s, encode_event, encode_hello as wire_encode_hello,
    encode_input, encode_join, encode_ping, encode_snapshot, unwrap_frame, wrap_plain_frame,
    Cursor, EventMsg, HelloMsg, InputMsg, JoinMsg, SessionCipher, SkinSpec, SnapEntity,
    SnapshotMsg, DEFAULT_NET_MAGIC, OP_EVENT, OP_PING, OP_PONG, OP_SNAPSHOT, OP_WELCOME,
    PROTO_VERSION, SNAP_FLAG_FULL, SNAP_FLAG_TRUNCATED,
};
use agar2_v2_sim::world::{EntityKind, VirusSubtype, World};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn load_cfg() -> WorldConfig {
    let mut cfg = WorldConfig::load(Path::new("data/world.json")).unwrap();
    cfg.food_amount = 10;
    cfg.virus_amount = 2;
    cfg
}

#[test]
fn sha256_nist_vectors() {
    assert_eq!(
        to_hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        to_hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn wire_v2_cipher_and_all_messages_roundtrip() {
    let cipher = SessionCipher::new(0x1122_3344_5566_7788, 0xAABB_CCDD_EEFF_0011, 9999, false);

    // HELLO
    let hello = HelloMsg {
        proto_version: PROTO_VERSION,
        client_random: 0x1122_3344_5566_7788,
        proof: compute_proof(0x1122_3344_5566_7788, DEFAULT_NET_MAGIC),
        reconnect_token: 42,
    };
    let h_raw = wrap_plain_frame(0, &wire_encode_hello(&hello)).unwrap();
    let (_, _, h_pay) = unwrap_frame(&h_raw).unwrap();
    assert_eq!(decode_hello(h_pay).unwrap(), hello);

    // JOIN with 500-byte URL skin + spawn target
    let url = format!("https://example.com/{}.gif", "a".repeat(470));
    let join = JoinMsg {
        name: "測試玩家".into(),
        skin: SkinSpec::Url(url.clone()),
        spawn_target: Some((1234.5, 6789.0)),
    };
    let j_frame = cipher.encode_frame(1, &encode_join(&join)).unwrap();
    // Bucket padding check (500+ URL fits in 1024 bucket + 3B header)
    assert_eq!(j_frame.len(), 3 + 1024);
    let (_, j_plain) = cipher.decode_frame(&j_frame).unwrap();
    let mut jc = Cursor::new(&j_plain);
    assert_eq!(jc.read_u8().unwrap(), 0x01);
    assert_eq!(decode_join(&mut jc).unwrap(), join);

    // INPUT
    let inp = InputMsg {
        seq: 7,
        ack_seq: 5,
        target_dx: -320,
        target_dy: 450,
        actions: 0x03,
    };
    let i_frame = cipher.encode_frame(2, &encode_input(&inp)).unwrap();
    let (_, i_plain) = cipher.decode_frame(&i_frame).unwrap();
    let mut ic = Cursor::new(&i_plain);
    assert_eq!(ic.read_u8().unwrap(), 0x03);
    assert_eq!(decode_input(&mut ic).unwrap(), inp);

    // SNAPSHOT with huge 36M mass + removed_ids + virus subtype + is_mine
    let snap = SnapshotMsg {
        seq: 12,
        flags: SNAP_FLAG_FULL,
        view_xq: 1000,
        view_yq: 2000,
        view_scale_q: 4000,
        processed_input: 7,
        entities: vec![
            SnapEntity {
                id: 100,
                entity_type: 0,
                is_new: true,
                is_mine: true,
                owner_player_id: Some(9),
                virus_subtype: VirusSubtype::Split,
                invulnerable: true,
                dx: 0,
                dy: 0,
                mass10: 360_000_000, // 36,000,000 mass
            },
            SnapEntity {
                id: 105,
                entity_type: 2,
                is_new: true,
                is_mine: false,
                owner_player_id: None,
                virus_subtype: VirusSubtype::Feeder,
                invulnerable: false,
                dx: 120,
                dy: -80,
                mass10: 2220,
            },
        ],
        removed_ids: vec![50, 52, 88],
    };
    let (s_pay, sent) = encode_snapshot(&snap);
    assert_eq!(sent, vec![100, 105]);
    let s_frame = cipher.encode_frame(12, &s_pay).unwrap();
    let (_, s_plain) = cipher.decode_frame(&s_frame).unwrap();
    let decoded = decode_snapshot(&s_plain).unwrap();
    assert_eq!(decoded.entities, snap.entities);
    assert_eq!(decoded.removed_ids, vec![50, 52, 88]);

    // EVENT PlayerInfo
    let ev = EventMsg::PlayerInfo {
        player_id: 9,
        name: "Alice".into(),
        color_rgb: [10, 200, 30],
        skin: SkinSpec::Builtin(42),
    };
    let e_frame = cipher.encode_frame(13, &encode_event(&ev)).unwrap();
    let (_, e_plain) = cipher.decode_frame(&e_frame).unwrap();
    assert_eq!(decode_event(&e_plain).unwrap(), ev);
}

#[test]
fn wire_v2_snapshot_never_truncates_mine() {
    let mut ents = Vec::new();
    // 50 owned cells (must ALL survive)
    for i in 1..=50 {
        ents.push(SnapEntity {
            id: i,
            entity_type: 0,
            is_new: false,
            is_mine: true,
            owner_player_id: None,
            virus_subtype: VirusSubtype::Split,
            invulnerable: false,
            dx: 1000,
            dy: 1000,
            mass10: 500,
        });
    }
    // 3000 food entities (far exceeds 16KB frame budget)
    for i in 100..3100 {
        ents.push(SnapEntity {
            id: i,
            entity_type: 1,
            is_new: true,
            is_mine: false,
            owner_player_id: None,
            virus_subtype: VirusSubtype::Split,
            invulnerable: false,
            dx: (i % 500) as i16,
            dy: (i / 500) as i16,
            mass10: 20,
        });
    }
    let snap = SnapshotMsg {
        seq: 1,
        flags: SNAP_FLAG_FULL,
        view_xq: 500,
        view_yq: 500,
        view_scale_q: 5000,
        processed_input: 0,
        entities: ents,
        removed_ids: Vec::new(),
    };
    let (payload, sent_ids) = encode_snapshot(&snap);
    assert!(payload.len() <= 16_384 - 3);
    let dec = decode_snapshot(&payload).unwrap();
    assert!(dec.flags & SNAP_FLAG_TRUNCATED != 0);
    let mine_count = dec.entities.iter().filter(|e| e.is_mine).count();
    assert_eq!(mine_count, 50);
    assert_eq!(dec.entities.len(), sent_ids.len());
}

#[test]
fn intlink_chunked_and_coalesced_frames() {
    let mut stream = Vec::new();
    stream.extend_from_slice(&encode_hello(ROLE_GATEWAY, "gw-1").unwrap());
    stream.extend_from_slice(&encode_open(7, "127.0.0.1:5000").unwrap());
    stream.extend_from_slice(&encode_frame(MSG_DATA, 7, &[1, 2, 3, 4, 5]).unwrap());
    stream.extend_from_slice(&encode_frame(MSG_HEARTBEAT, 0, &[]).unwrap());

    let mut reader = FrameReader::new();
    let mut frames = Vec::new();
    for chunk in stream.chunks(3) {
        reader.push(chunk);
        while let Some(f) = reader.next_frame().unwrap() {
            frames.push(f);
        }
    }
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0].msg_type, MSG_HELLO);
    assert_eq!(frames[1].msg_type, MSG_OPEN);
    assert_eq!(frames[1].conn_id, 7);
    assert_eq!(frames[2].msg_type, MSG_DATA);
    assert_eq!(frames[2].payload, vec![1, 2, 3, 4, 5]);
    assert_eq!(frames[3].msg_type, MSG_HEARTBEAT);
}

#[test]
fn cluster_planner_splits_widest_safe_gap_and_flags_packed_overload() {
    let cfg = ClusterConfig {
        view_radius: 2000.0,
        lookahead_margin: 100.0,
        hold_ticks: 2,
        max_cluster_players: 3,
        max_cluster_cells: 100,
    };
    let mut planner = ClusterPlanner::new(cfg);

    // 4 players connected via vision chain, with a wide safe gap between x=1000 and x=2400
    let pts = vec![
        PlayerClusterPoint { player_id: 1, x: 0.0, y: 0.0, max_radius: 100.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 2, x: 1000.0, y: 0.0, max_radius: 100.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 3, x: 2400.0, y: 0.0, max_radius: 100.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 4, x: 3400.0, y: 0.0, max_radius: 100.0, cell_count: 1 },
    ];
    // Run hold_ticks to connect chain
    planner.plan(&pts);
    let plan = planner.plan(&pts);
    assert_eq!(plan.clusters.len(), 2);
    assert!(plan.overloaded_clusters.is_empty());
    assert_eq!(plan.clusters[0], vec![1, 2]);
    assert_eq!(plan.clusters[1], vec![3, 4]);

    // 4 players tightly packed with zero safe gap => stays together and marked overloaded
    let packed = vec![
        PlayerClusterPoint { player_id: 1, x: 100.0, y: 100.0, max_radius: 200.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 2, x: 120.0, y: 100.0, max_radius: 200.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 3, x: 140.0, y: 100.0, max_radius: 200.0, cell_count: 1 },
        PlayerClusterPoint { player_id: 4, x: 160.0, y: 100.0, max_radius: 200.0, cell_count: 1 },
    ];
    let p_plan = planner.plan(&packed);
    assert_eq!(p_plan.clusters.len(), 1);
    assert_eq!(p_plan.overloaded_clusters, vec![0]);
}

#[test]
fn checkpoint_roundtrip_tamper_reject_and_invuln() {
    let cfg = load_cfg();
    let mut w = World::new(cfg.clone());
    let p = w.add_player("Saver", false);
    w.spawn_player_cell_at(p, 4000.0, 4000.0, 300.0, 0.0);
    w.step();
    let mut blob = save_snapshot(&w);

    // Tamper 1 byte -> must fail checksum
    blob[10] ^= 0xFF;
    let mut w_bad = World::new_empty(cfg.clone());
    assert!(restore_into(&mut w_bad, &blob).is_err());

    // Restore valid blob -> matches tick, entity count, and adds 2s invulnerability
    blob[10] ^= 0xFF;
    let mut w2 = World::new_empty(cfg);
    restore_into(&mut w2, &blob).unwrap();
    assert_eq!(w2.tick, w.tick);
    assert_eq!(w2.entities.len(), w.entities.len());
    let p_cell = w2
        .entities
        .iter()
        .find(|e| matches!(e.kind, EntityKind::Player { owner, .. } if owner == p))
        .unwrap();
    match p_cell.kind {
        EntityKind::Player { invuln_until, .. } => {
            assert!(invuln_until >= w2.sim_time + 1.9);
        }
        _ => panic!("expected player cell"),
    }
}

#[test]
fn live_sim_server_intlink_e2e() {
    // Pick an ephemeral port
    let tmp = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = tmp.local_addr().unwrap();
    drop(tmp);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let cfg = load_cfg();
    let bcfg = BotConfig {
        enabled: false,
        count: 0,
        max_total_players: 0,
        decision_interval_sec: 0.25,
        respawn_delay_sec: 2.0,
        vision_radius: 2000.0,
        fear_radius: 600.0,
        hunt_radius: 500.0,
        split_ratio: 1.4,
        skin_chance: 0.0,
    };
    let srv_thread = thread::spawn(move || {
        let _ = run_server(
            cfg,
            bcfg,
            Vec::new(),
            ServerOptions {
                listen_addr: addr.to_string(),
                net_magic: DEFAULT_NET_MAGIC,
                debug_identity: false,
                checkpoint_path: None,
                checkpoint_ticks: 0,
                max_ticks: None,
                bot_skins: Vec::new(),
                node_name: "test-primary".to_string(),
                standby: false,
                record_path: None,
                record_every: 2,
                world_cfg_path: None,
                bots_cfg_path: None,
                bots_names_path: None,
                bots_skins_dir: None,
                web_skins_dir: None,
                bot_override: None,
                stop: stop_srv,
            },
        );
    });

    // Wait for server socket
    let mut stream = None;
    for _ in 0..40 {
        if let Ok(s) = TcpStream::connect(addr) {
            stream = Some(s);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let mut s = stream.expect("connect to sim");
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

    // INTLINK HELLO + OPEN + CLIENT-WIRE HELLO
    s.write_all(&encode_hello(ROLE_GATEWAY, "test-gw").unwrap()).unwrap();
    s.write_all(&encode_open(1, "127.0.0.1:9999").unwrap()).unwrap();
    let hello = HelloMsg {
        proto_version: PROTO_VERSION,
        client_random: 0x0102_0304_0506_0708,
        proof: compute_proof(0x0102_0304_0506_0708, DEFAULT_NET_MAGIC),
        reconnect_token: 0,
    };
    let h_wire = wrap_plain_frame(0, &wire_encode_hello(&hello)).unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &h_wire).unwrap()).unwrap();

    let mut reader = FrameReader::new();
    let mut buf = [0u8; 8192];
    let mut welcome = None;
    while welcome.is_none() {
        let n = s.read(&mut buf).unwrap();
        reader.push(&buf[..n]);
        while let Some(f) = reader.next_frame().unwrap() {
            if f.msg_type == MSG_DATA && f.conn_id == 1 {
                let (_, _, pay) = unwrap_frame(&f.payload).unwrap();
                if pay[0] == OP_WELCOME {
                    welcome = Some(decode_welcome(pay).unwrap());
                }
            }
        }
    }
    let w = welcome.unwrap();
    assert_eq!(w.tick_rate, 40);
    let cipher = SessionCipher::new(0x0102_0304_0506_0708, w.server_random, w.session_seed, false);

    // Send JOIN + PING + CHAT + INPUT
    let j = cipher
        .encode_frame(
            1,
            &encode_join(&JoinMsg {
                name: "E2E".into(),
                skin: SkinSpec::None,
                spawn_target: None,
            }),
        )
        .unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &j).unwrap()).unwrap();

    let p = cipher.encode_frame(2, &encode_ping(7777)).unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &p).unwrap()).unwrap();

    let ch = cipher.encode_frame(3, &encode_chat_c2s("hi!")).unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &ch).unwrap()).unwrap();

    let inp = cipher
        .encode_frame(
            4,
            &encode_input(&InputMsg {
                seq: 1,
                ack_seq: 0,
                target_dx: 50,
                target_dy: 0,
                actions: 0,
            }),
        )
        .unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &inp).unwrap()).unwrap();

    let mut got_pong = false;
    let mut got_mine_snap = false;
    let mut got_chat = false;
    for _ in 0..30 {
        if got_pong && got_mine_snap && got_chat {
            break;
        }
        let n = s.read(&mut buf).unwrap();
        reader.push(&buf[..n]);
        while let Some(f) = reader.next_frame().unwrap() {
            if f.msg_type == MSG_DATA && f.conn_id == 1 {
                let (_, plain) = cipher.decode_frame(&f.payload).unwrap();
                match plain[0] {
                    OP_PONG => {
                        let ts = u32::from_be_bytes([plain[1], plain[2], plain[3], plain[4]]);
                        assert_eq!(ts, 7777);
                        got_pong = true;
                    }
                    OP_SNAPSHOT => {
                        let snap = decode_snapshot(&plain).unwrap();
                        if snap.entities.iter().any(|e| e.is_mine) {
                            got_mine_snap = true;
                        }
                    }
                    OP_EVENT => {
                        if let Ok(EventMsg::Chat { text, .. }) = decode_event(&plain) {
                            if text == "hi!" {
                                got_chat = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let _ = OP_PING;
    assert!(got_pong, "did not receive PONG");
    assert!(got_mine_snap, "did not receive SNAPSHOT with is_mine");
    assert!(got_chat, "did not receive CHAT echo");

    stop.store(true, Ordering::Relaxed);
    drop(s);
    let _ = srv_thread.join();
}

#[test]
fn wire_v2_rejects_unencrypted_post_handshake_frame() {
    let cipher = SessionCipher::new(0x1111_2222_3333_4444, 0x5555_6666_7777_8888, 1234, false);
    let plain = wrap_plain_frame(1, &[OP_PING, 0, 0, 0, 1]).unwrap();
    assert!(
        cipher.decode_frame(&plain).is_err(),
        "post-handshake decode_frame must reject flags=0 unencrypted frames"
    );
}

#[test]
fn wire_v2_rejects_excess_humans_when_max_players_reached() {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap().to_string();
    drop(probe);

    let mut cfg = load_cfg();
    cfg.max_players = 1;
    let mut bot_cfg = BotConfig::load(Path::new("data/bots/behavior.json")).unwrap();
    bot_cfg.enabled = false;
    bot_cfg.count = 0;
    bot_cfg.max_total_players = 0;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let addr_srv = addr.clone();

    let srv_thread = thread::spawn(move || {
        run_server(
            cfg,
            bot_cfg,
            Vec::new(),
            ServerOptions {
                listen_addr: addr_srv,
                net_magic: DEFAULT_NET_MAGIC,
                debug_identity: false,
                checkpoint_path: None,
                checkpoint_ticks: 0,
                max_ticks: Some(200),
                bot_skins: Vec::new(),
                node_name: "test-maxp".into(),
                standby: false,
                record_path: None,
                record_every: 2,
                world_cfg_path: None,
                bots_cfg_path: None,
                bots_names_path: None,
                bots_skins_dir: None,
                web_skins_dir: None,
                bot_override: None,
                stop: stop_srv,
            },
        )
        .unwrap();
    });

    thread::sleep(Duration::from_millis(80));
    let mut s = TcpStream::connect(&addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(&encode_hello(ROLE_GATEWAY, "test-gw").unwrap()).unwrap();

    // Open conn 1 (should get OP_WELCOME)
    s.write_all(&encode_open(1, "127.0.0.1:1001").unwrap()).unwrap();
    let h1 = HelloMsg {
        proto_version: PROTO_VERSION,
        client_random: 111,
        proof: compute_proof(111, DEFAULT_NET_MAGIC),
        reconnect_token: 0,
    };
    let h1_raw = wrap_plain_frame(0, &wire_encode_hello(&h1)).unwrap();
    s.write_all(&encode_frame(MSG_DATA, 1, &h1_raw).unwrap()).unwrap();

    let mut reader = FrameReader::new();
    let mut buf = [0u8; 4096];
    let mut got_welcome = false;
    for _ in 0..10 {
        if got_welcome {
            break;
        }
        let n = s.read(&mut buf).unwrap();
        reader.push(&buf[..n]);
        while let Some(f) = reader.next_frame().unwrap() {
            if f.msg_type == MSG_DATA && f.conn_id == 1 {
                let (_, _, pay) = unwrap_frame(&f.payload).unwrap();
                if pay[0] == OP_WELCOME {
                    got_welcome = true;
                }
            }
        }
    }
    assert!(got_welcome, "first human should be accepted");

    // Open conn 2 (should be rejected with OP_CLOSE "server full")
    s.write_all(&encode_open(2, "127.0.0.1:1002").unwrap()).unwrap();
    let h2 = HelloMsg {
        proto_version: PROTO_VERSION,
        client_random: 222,
        proof: compute_proof(222, DEFAULT_NET_MAGIC),
        reconnect_token: 0,
    };
    let h2_raw = wrap_plain_frame(0, &wire_encode_hello(&h2)).unwrap();
    s.write_all(&encode_frame(MSG_DATA, 2, &h2_raw).unwrap()).unwrap();

    let mut got_full_close = false;
    for _ in 0..10 {
        if got_full_close {
            break;
        }
        let n = s.read(&mut buf).unwrap();
        reader.push(&buf[..n]);
        while let Some(f) = reader.next_frame().unwrap() {
            if f.msg_type == MSG_DATA && f.conn_id == 2 {
                let (_, _, pay) = unwrap_frame(&f.payload).unwrap();
                if pay[0] == 0x14 && String::from_utf8_lossy(pay).contains("server full") {
                    got_full_close = true;
                }
            }
        }
    }
    assert!(got_full_close, "second human must be rejected with OP_CLOSE server full");

    stop.store(true, Ordering::Relaxed);
    drop(s);
    let _ = srv_thread.join();
}

#[test]
fn cluster_algorithm_comparison_report() {
    use std::collections::HashMap;
    use std::time::Instant;

    struct Lcg(u64);
    impl Lcg {
        fn next_f64(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next_f64()
        }
    }

    fn gen_dist(kind: &str, n: usize, w: f64, seed: u64) -> Vec<PlayerClusterPoint> {
        let mut rng = Lcg(seed);
        let mut pts = Vec::with_capacity(n);
        let centers: Vec<(f64, f64)> = match kind {
            "2-Battle" => vec![(w * 0.25, w * 0.50), (w * 0.75, w * 0.50)],
            "4-Battle" => vec![
                (w * 0.25, w * 0.25),
                (w * 0.75, w * 0.25),
                (w * 0.25, w * 0.75),
                (w * 0.75, w * 0.75),
            ],
            "8-Dense" => (0..8)
                .map(|i| {
                    let row = (i / 4) as f64;
                    let col = (i % 4) as f64;
                    (w * (0.15 + col * 0.233), w * (0.30 + row * 0.40))
                })
                .collect(),
            _ => Vec::new(),
        };
        for i in 0..n {
            let (x, y) = if centers.is_empty() {
                (rng.range(500.0, w - 500.0), rng.range(500.0, w - 500.0))
            } else {
                let (cx, cy) = centers[i % centers.len()];
                let spread = if kind == "8-Dense" { 2600.0 } else { 4200.0 };
                (
                    (cx + rng.range(-spread, spread) + rng.range(-spread, spread)) * 0.5
                        + cx * 0.5,
                    (cy + rng.range(-spread, spread) + rng.range(-spread, spread)) * 0.5
                        + cy * 0.5,
                )
            };
            pts.push(PlayerClusterPoint {
                player_id: (i + 1) as u64,
                x: x.clamp(200.0, w - 200.0),
                y: y.clamp(200.0, w - 200.0),
                max_radius: 120.0,
                cell_count: 1,
            });
        }
        pts
    }

    fn count_cross_pairs(
        pts: &[PlayerClusterPoint],
        owner: &HashMap<u64, usize>,
        vr: f64,
        margin: f64,
    ) -> (usize, usize) {
        let mut order: Vec<usize> = (0..pts.len()).collect();
        order.sort_unstable_by(|&a, &b| pts[a].x.total_cmp(&pts[b].x));
        let max_reach = vr + margin + 240.0;
        let mut total_pairs = 0usize;
        let mut cross_pairs = 0usize;
        for pa in 0..order.len() {
            let a = pts[order[pa]];
            let oa = owner[&a.player_id];
            for &ib in &order[pa + 1..] {
                let b = pts[ib];
                let dx = b.x - a.x;
                if dx > max_reach {
                    break;
                }
                let dy = b.y - a.y;
                let d2 = dx * dx + dy * dy;
                let thresh = vr.max(a.max_radius + b.max_radius + margin);
                if d2 <= thresh * thresh {
                    total_pairs += 1;
                    if owner[&b.player_id] != oa {
                        cross_pairs += 1;
                    }
                }
            }
        }
        (cross_pairs, total_pairs)
    }

    fn static_grid_assign(pts: &[PlayerClusterPoint], w: f64, k: usize) -> (HashMap<u64, usize>, Vec<usize>) {
        let mut owner = HashMap::with_capacity(pts.len());
        let mut counts = vec![0usize; k * k];
        for p in pts {
            let gx = (((p.x / w) * (k as f64)).floor() as usize).min(k - 1);
            let gy = (((p.y / w) * (k as f64)).floor() as usize).min(k - 1);
            let id = gy * k + gx;
            owner.insert(p.player_id, id);
            counts[id] += 1;
        }
        (owner, counts.into_iter().filter(|&c| c > 0).collect())
    }

    fn quadtree_assign(
        pts: &[PlayerClusterPoint],
        w: f64,
        max_cap: usize,
    ) -> (HashMap<u64, usize>, Vec<usize>) {
        let mut owner = HashMap::with_capacity(pts.len());
        let mut counts = Vec::new();
        fn split(
            indices: &[usize],
            pts: &[PlayerClusterPoint],
            bounds: [f64; 4],
            max_cap: usize,
            depth: usize,
            owner: &mut HashMap<u64, usize>,
            counts: &mut Vec<usize>,
        ) {
            if indices.is_empty() {
                return;
            }
            if indices.len() <= max_cap || depth >= 6 {
                let id = counts.len();
                for &i in indices {
                    owner.insert(pts[i].player_id, id);
                }
                counts.push(indices.len());
                return;
            }
            let [x0, y0, x1, y1] = bounds;
            let mx = (x0 + x1) * 0.5;
            let my = (y0 + y1) * 0.5;
            let mut q: [Vec<usize>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            for &i in indices {
                let p = pts[i];
                let qi = (if p.x >= mx { 1 } else { 0 }) + (if p.y >= my { 2 } else { 0 });
                q[qi].push(i);
            }
            split(&q[0], pts, [x0, y0, mx, my], max_cap, depth + 1, owner, counts);
            split(&q[1], pts, [mx, y0, x1, my], max_cap, depth + 1, owner, counts);
            split(&q[2], pts, [x0, my, mx, y1], max_cap, depth + 1, owner, counts);
            split(&q[3], pts, [mx, my, x1, y1], max_cap, depth + 1, owner, counts);
        }
        let all: Vec<usize> = (0..pts.len()).collect();
        split(&all, pts, [0.0, 0.0, w, w], max_cap, 0, &mut owner, &mut counts);
        (owner, counts)
    }

    fn load_ratio(counts: &[usize]) -> f64 {
        if counts.is_empty() {
            return 1.0;
        }
        let max_c = *counts.iter().max().unwrap_or(&1) as f64;
        let avg = (counts.iter().sum::<usize>() as f64) / (counts.len() as f64);
        max_c / avg.max(1.0)
    }

    let w = 60000.0;
    let vr = 2000.0;
    let margin = 120.0;
    let max_cap = 300;
    println!("DIST     | N    | ALG       | PARTS | CROSS_PAIRS | TOTAL_PAIRS | CROSS% | MAX/AVG | PLAN_MS | OVERLOAD");
    for dist in ["Uniform", "2-Battle", "4-Battle", "8-Dense"] {
        for n in [500usize, 1000, 2000, 4000] {
            let pts = gen_dist(dist, n, w, 20261230 + (n as u64));

            // 1. Widest-Gap (our ClusterPlanner)
            let cfg = ClusterConfig {
                view_radius: vr,
                lookahead_margin: margin,
                hold_ticks: 1,
                max_cluster_players: max_cap,
                max_cluster_cells: max_cap * 5,
            };
            let mut planner = ClusterPlanner::new(cfg);
            let t0 = Instant::now();
            let plan = planner.plan(&pts);
            let wg_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let mut wg_owner = HashMap::with_capacity(n);
            let mut wg_counts = Vec::with_capacity(plan.clusters.len());
            for (cid, cl) in plan.clusters.iter().enumerate() {
                wg_counts.push(cl.len());
                for &pid in cl {
                    wg_owner.insert(pid, cid);
                }
            }
            let (wg_cross, total) = count_cross_pairs(&pts, &wg_owner, vr, margin);
            println!(
                "{dist:<8} | {n:<4} | WidestGap | {:<5} | {:<11} | {:<11} | {:>5.2}% | {:>7.2} | {:>7.2} | {}",
                plan.clusters.len(),
                wg_cross,
                total,
                (wg_cross as f64) * 100.0 / (total.max(1) as f64),
                load_ratio(&wg_counts),
                wg_ms,
                plan.overloaded_clusters.len()
            );

            // 2. Static Grid 2x2
            let t1 = Instant::now();
            let (g2_owner, g2_counts) = static_grid_assign(&pts, w, 2);
            let g2_ms = t1.elapsed().as_secs_f64() * 1000.0;
            let (g2_cross, _) = count_cross_pairs(&pts, &g2_owner, vr, margin);
            println!(
                "{dist:<8} | {n:<4} | Grid2x2   | {:<5} | {:<11} | {:<11} | {:>5.2}% | {:>7.2} | {:>7.2} | -",
                g2_counts.len(),
                g2_cross,
                total,
                (g2_cross as f64) * 100.0 / (total.max(1) as f64),
                load_ratio(&g2_counts),
                g2_ms
            );

            // 3. Static Grid 4x4
            let t2 = Instant::now();
            let (g4_owner, g4_counts) = static_grid_assign(&pts, w, 4);
            let g4_ms = t2.elapsed().as_secs_f64() * 1000.0;
            let (g4_cross, _) = count_cross_pairs(&pts, &g4_owner, vr, margin);
            println!(
                "{dist:<8} | {n:<4} | Grid4x4   | {:<5} | {:<11} | {:<11} | {:>5.2}% | {:>7.2} | {:>7.2} | -",
                g4_counts.len(),
                g4_cross,
                total,
                (g4_cross as f64) * 100.0 / (total.max(1) as f64),
                load_ratio(&g4_counts),
                g4_ms
            );

            // 4. Dynamic Quadtree
            let t3 = Instant::now();
            let (qt_owner, qt_counts) = quadtree_assign(&pts, w, max_cap);
            let qt_ms = t3.elapsed().as_secs_f64() * 1000.0;
            let (qt_cross, _) = count_cross_pairs(&pts, &qt_owner, vr, margin);
            println!(
                "{dist:<8} | {n:<4} | Quadtree  | {:<5} | {:<11} | {:<11} | {:>5.2}% | {:>7.2} | {:>7.2} | -",
                qt_counts.len(),
                qt_cross,
                total,
                (qt_cross as f64) * 100.0 / (total.max(1) as f64),
                load_ratio(&qt_counts),
                qt_ms
            );
        }
    }
}
