//! Real-time 40 TPS simulation server over INTLINK v1.1 + CLIENT-WIRE v2.0.

use crate::bots::BotSystem;
use crate::checkpoint::{load_from_file, restore_into, save_snapshot, CheckpointWriter};
use crate::config::{BotConfig, WorldConfig};
use crate::intlink::{
    decode_control, decode_hello, encode_control, encode_frame, encode_hello, FrameReader,
    CTRL_HANDOFF_ABORT, CTRL_HANDOFF_COMMIT, CTRL_HANDOFF_PREPARE, CTRL_METRICS, CTRL_REGISTER,
    MSG_CLOSE, MSG_CONTROL, MSG_DATA, MSG_HEARTBEAT, MSG_HELLO, MSG_OPEN, MSG_SHARD_ACK,
    MSG_SHARD_STATE, ROLE_SIM,
};
use crate::wire::{
    compute_proof, decode_input, decode_join, encode_close, encode_event, encode_pong,
    encode_snapshot, Cursor, EventMsg, SessionCipher, SkinSpec, SnapEntity, SnapshotMsg,
    WelcomeMsg, OP_CHAT, OP_INPUT, OP_JOIN, OP_PING, OP_SPECTATE, PROTO_VERSION, SNAP_FLAG_FULL,
};
use crate::world::{EntityId, EntityKind, PlayerId, VirusSubtype, World};
use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const POS_QUANT: u16 = 4;

fn fnv1a_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn unix_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

enum InEvent {
    NewGateway(u64, Sender<Vec<u8>>),
    GatewayClosed(u64),
    Open { gw_id: u64, conn_id: u64 },
    Data { gw_id: u64, conn_id: u64, raw: Vec<u8> },
    Close { gw_id: u64, conn_id: u64 },
    Control { gw_id: u64, conn_id: u64, payload: Vec<u8> },
    ShardState { gw_id: u64, handoff_id: u64, blob: Vec<u8> },
}

fn random_vibrant_color(rng: &mut crate::rng::Rng) -> [u8; 3] {
    // Matches MOE Server.js:394-406 vibrant RGB permutation
    let c = (rng.next_u64() & 0xFF) as u8;
    match rng.next_u64() % 6 {
        0 => [0xFF, 0x07, c],
        1 => [0xFF, c, 0x07],
        2 => [0x07, 0xFF, c],
        3 => [0x07, c, 0xFF],
        4 => [c, 0xFF, 0x07],
        _ => [c, 0x07, 0xFF],
    }
}

fn bot_color_rgb(pid: PlayerId) -> [u8; 3] {
    let mut rng = crate::rng::Rng::new(pid.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7);
    random_vibrant_color(&mut rng)
}

fn is_loopback_listen(addr: &str) -> bool {
    let host = addr
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(addr)
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    host == "127.0.0.1" || host == "localhost" || host == "::1"
}

fn sanitize_skin(spec: SkinSpec) -> SkinSpec {
    match spec {
        SkinSpec::Url(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.len() > 500
                || trimmed.chars().any(|c| c.is_control())
            {
                return SkinSpec::None;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                if trimmed.chars().any(|c| c.is_whitespace()) {
                    return SkinSpec::None;
                }
                return SkinSpec::Url(trimmed.to_string());
            }
            if lower.starts_with("/bot-skins/") {
                let file = &trimmed["/bot-skins/".len()..];
                if !file.is_empty()
                    && !file.contains("..")
                    && !file.contains('/')
                    && !file.contains('\\')
                    && !file.contains('?')
                    && !file.contains('#')
                    && is_safe_image_ext(&lower)
                {
                    return SkinSpec::Url(trimmed.to_string());
                }
                return SkinSpec::None;
            }
            if trimmed.len() <= 64
                && !trimmed.contains("..")
                && !trimmed.contains('/')
                && !trimmed.contains('\\')
                && !trimmed.contains(':')
                && !trimmed.contains('<')
                && !trimmed.contains('>')
            {
                return SkinSpec::Url(trimmed.to_string());
            }
            SkinSpec::None
        }
        other => other,
    }
}

fn is_safe_image_ext(lower: &str) -> bool {
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
}

pub fn load_bot_skins(bots_skins_dir: &std::path::Path, web_skins_dir: &std::path::Path) -> Vec<String> {
    let list_file = bots_skins_dir.join("skins.txt");
    if let Ok(raw) = std::fs::read_to_string(&list_file) {
        let items: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .map(ToOwned::to_owned)
            .collect();
        if !items.is_empty() {
            return items;
        }
    }
    if let Ok(rd) = std::fs::read_dir(bots_skins_dir) {
        let mut custom = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let lower = name.to_ascii_lowercase();
                    if is_safe_image_ext(&lower) {
                        custom.push(format!("/bot-skins/{name}"));
                    }
                }
            }
        }
        if !custom.is_empty() {
            custom.sort();
            return custom;
        }
    }
    let mut builtin = Vec::new();
    if let Ok(rd) = std::fs::read_dir(web_skins_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let (Some(ext), Some(stem)) = (
                    p.extension().and_then(|s| s.to_str()),
                    p.file_stem().and_then(|s| s.to_str()),
                ) {
                    if ext.eq_ignore_ascii_case("png") && !stem.is_empty() {
                        builtin.push(stem.to_string());
                    }
                }
            }
        }
    }
    builtin.sort();
    builtin
}

fn pick_bot_skin(
    skins: &[String],
    skin_chance: f64,
    used_meta: &HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    rng: &mut crate::rng::Rng,
) -> SkinSpec {
    if skins.is_empty() || skin_chance <= 0.0 || rng.next_f64() >= skin_chance {
        return SkinSpec::None;
    }
    let used: HashSet<&str> = used_meta
        .values()
        .filter_map(|(_, s)| match s {
            SkinSpec::Url(u) => Some(u.as_str()),
            _ => None,
        })
        .collect();
    let unused: Vec<&String> = skins.iter().filter(|s| !used.contains(s.as_str())).collect();
    if !unused.is_empty() {
        let idx = (rng.next_u64() as usize) % unused.len();
        return SkinSpec::Url(unused[idx].clone());
    }
    let idx = (rng.next_u64() as usize) % skins.len();
    SkinSpec::Url(skins[idx].clone())
}

struct WorldRecorder {
    writer: std::io::BufWriter<std::fs::File>,
    width: f64,
    height: f64,
    frames_since_flush: u32,
}

impl WorldRecorder {
    fn create(path: &std::path::Path, width: f64, height: f64, fps: u16) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let f = std::fs::File::create(path)
            .map_err(|e| format!("create recorder {}: {e}", path.display()))?;
        let mut writer = std::io::BufWriter::with_capacity(256 * 1024, f);
        let mut hdr = [0u8; 18];
        hdr[0..4].copy_from_slice(b"A2RC");
        hdr[4..6].copy_from_slice(&1u16.to_le_bytes());
        hdr[6..10].copy_from_slice(&(width as f32).to_le_bytes());
        hdr[10..14].copy_from_slice(&(height as f32).to_le_bytes());
        hdr[14..16].copy_from_slice(&fps.to_le_bytes());
        hdr[16..18].copy_from_slice(&0u16.to_le_bytes());
        writer
            .write_all(&hdr)
            .map_err(|e| format!("write recorder header: {e}"))?;
        Ok(Self {
            writer,
            width: width.max(1.0),
            height: height.max(1.0),
            frames_since_flush: 0,
        })
    }

    fn write_frame(
        &mut self,
        world: &World,
        player_meta: &HashMap<PlayerId, ([u8; 3], SkinSpec)>,
        tick_ms: f64,
    ) {
        let mut humans = 0u32;
        let mut bots = 0u32;
        for p in world.players.values() {
            if p.is_bot {
                bots = bots.saturating_add(1);
            } else if p.connected || !p.cell_ids.is_empty() {
                humans = humans.saturating_add(1);
            }
        }
        let mut ent_count = 0u32;
        for e in &world.entities {
            if !e.removed {
                ent_count = ent_count.saturating_add(1);
            }
        }
        let mut fhdr = [0u8; 24];
        fhdr[0..8].copy_from_slice(&world.tick.to_le_bytes());
        fhdr[8..12].copy_from_slice(&(tick_ms as f32).to_le_bytes());
        fhdr[12..16].copy_from_slice(&humans.to_le_bytes());
        fhdr[16..20].copy_from_slice(&bots.to_le_bytes());
        fhdr[20..24].copy_from_slice(&ent_count.to_le_bytes());
        if self.writer.write_all(&fhdr).is_err() {
            return;
        }
        const FOOD_RGB: [[u8; 3]; 6] = [
            [0xFF, 0x55, 0x55],
            [0xFF, 0xAA, 0x33],
            [0xFF, 0xDD, 0x33],
            [0x55, 0xDD, 0x66],
            [0x33, 0xBB, 0xFF],
            [0xBB, 0x66, 0xFF],
        ];
        let mut rec = [0u8; 10];
        for e in &world.entities {
            if e.removed {
                continue;
            }
            let (kind, rgb) = match e.kind {
                EntityKind::Player { owner, .. } => {
                    let c = player_meta
                        .get(&owner)
                        .map(|(col, _)| *col)
                        .unwrap_or_else(|| bot_color_rgb(owner));
                    (0u8, c)
                }
                EntityKind::Food { .. } => (1u8, FOOD_RGB[(e.id as usize) % FOOD_RGB.len()]),
                EntityKind::Virus { subtype, .. } => match subtype {
                    VirusSubtype::Split => (2u8, [0x33, 0xFF, 0x33]),
                    VirusSubtype::Push => (4u8, [0x33, 0x99, 0xFF]),
                    VirusSubtype::Feeder => (5u8, [0xCC, 0x44, 0xFF]),
                },
                EntityKind::Ejected => (3u8, FOOD_RGB[(e.id as usize) % FOOD_RGB.len()]),
            };
            let xq = ((e.x / self.width) * 65535.0).round().clamp(0.0, 65535.0) as u16;
            let yq = ((e.y / self.height) * 65535.0).round().clamp(0.0, 65535.0) as u16;
            let rq = (e.radius * 2.0).round().clamp(1.0, 65535.0) as u16;
            rec[0] = kind;
            rec[1..3].copy_from_slice(&xq.to_le_bytes());
            rec[3..5].copy_from_slice(&yq.to_le_bytes());
            rec[5..7].copy_from_slice(&rq.to_le_bytes());
            rec[7] = rgb[0];
            rec[8] = rgb[1];
            rec[9] = rgb[2];
            if self.writer.write_all(&rec).is_err() {
                return;
            }
        }
        self.frames_since_flush += 1;
        if self.frames_since_flush >= 20 {
            self.frames_since_flush = 0;
            let _ = self.writer.flush();
        }
    }

    fn flush(&mut self) {
        let _ = self.writer.flush();
    }
}

struct ClientSession {
    gw_id: u64,
    conn_id: u64,
    player_id: Option<PlayerId>,
    cipher: Option<SessionCipher>,
    out_seq: u16,
    last_in_wire_seq: Option<u16>,
    last_ack_seq: u16,
    last_ack_at: f64,
    last_input_seq: u16,
    last_input_at: f64,
    last_chat_at: f64,
    last_view_anchor: Option<(f64, f64)>,
    skin: SkinSpec,
    color_rgb: [u8; 3],
    known_entities: HashMap<EntityId, (i32, i32, u64)>,
    known_players: HashSet<PlayerId>,
    alive_notified: bool,
}

impl ClientSession {
    fn new(gw_id: u64, conn_id: u64, now: f64) -> Self {
        Self {
            gw_id,
            conn_id,
            player_id: None,
            cipher: None,
            out_seq: 1,
            last_in_wire_seq: None,
            last_ack_seq: 0,
            last_ack_at: now,
            last_input_seq: 0,
            last_input_at: now,
            last_chat_at: -10.0,
            last_view_anchor: None,
            skin: SkinSpec::None,
            color_rgb: [0x33, 0xAA, 0xFF],
            known_entities: HashMap::new(),
            known_players: HashSet::new(),
            alive_notified: false,
        }
    }

    fn next_seq(&mut self) -> u16 {
        let s = self.out_seq;
        self.out_seq = self.out_seq.wrapping_add(1);
        s
    }
}

pub struct ServerOptions {
    pub listen_addr: String,
    pub net_magic: u32,
    pub debug_identity: bool,
    pub checkpoint_path: Option<PathBuf>,
    pub checkpoint_ticks: u64,
    pub max_ticks: Option<u64>,
    pub bot_skins: Vec<String>,
    pub node_name: String,
    pub standby: bool,
    pub record_path: Option<PathBuf>,
    pub record_every: u64,
    pub stop: Arc<AtomicBool>,
}

pub fn run_server(
    cfg: WorldConfig,
    bot_cfg: BotConfig,
    bot_names: Vec<String>,
    opts: ServerOptions,
) -> Result<(), String> {
    let listener = TcpListener::bind(&opts.listen_addr)
        .map_err(|e| format!("bind {}: {e}", opts.listen_addr))?;
    let bound_addr = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;

    let mut world = World::new(cfg.clone());
    if let Some(ref cp_path) = opts.checkpoint_path {
        if cp_path.exists() {
            match load_from_file(&mut world, cp_path) {
                Ok(()) => eprintln!(
                    "[sim] restored checkpoint from {} (tick={}, entities={})",
                    cp_path.display(),
                    world.tick,
                    world.entities.len()
                ),
                Err(e) => eprintln!("[sim] checkpoint ignored ({e}), starting fresh"),
            }
        }
    }
    let mut bots = BotSystem::new(bot_cfg, bot_names);
    let mut frozen = opts.standby;
    if opts.standby {
        eprintln!(
            "[sim] starting in STANDBY mode (node={}, awaiting MSG_SHARD_STATE)",
            opts.node_name
        );
    } else if world.tick == 0 {
        bots.spawn_initial(&mut world);
    } else {
        bots.sync_from_world(&mut world);
    }

    let cp_writer = opts.checkpoint_path.clone().map(CheckpointWriter::spawn);
    let map_hash = fnv1a_str(&format!(
        "{}:{}:{}",
        world.cfg.name, world.cfg.width, world.cfg.height
    ));

    let (ev_tx, ev_rx): (Sender<InEvent>, Receiver<InEvent>) = mpsc::channel();
    let stop_accept = opts.stop.clone();
    let workers_resolved = world.cfg.workers.resolve();
    let tick_rate = world.cfg.tick_rate;

    // Accept thread
    let accept_handle = thread::spawn(move || {
        let mut next_gw_id = 1u64;
        while !stop_accept.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let gw_id = next_gw_id;
                    next_gw_id += 1;
                    let tx = ev_tx.clone();
                    spawn_gateway_reader(gw_id, stream, tx, workers_resolved, tick_rate);
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    });

    let effective_debug = if opts.debug_identity && !is_loopback_listen(&opts.listen_addr) {
        eprintln!(
            "[sim] WARNING: debug_identity forced OFF on non-loopback listen {}",
            opts.listen_addr
        );
        false
    } else {
        opts.debug_identity
    };

    println!(
        "[sim] listening INTLINK on {bound_addr} (world={} {}x{}, tickRate={}, workers={}, bots={}, debug={})",
        world.cfg.name,
        world.cfg.width,
        world.cfg.height,
        world.cfg.tick_rate,
        workers_resolved,
        bots.bot_ids().len(),
        effective_debug,
    );

    let mut gateways: HashMap<u64, Sender<Vec<u8>>> = HashMap::new();
    let mut sessions: HashMap<(u64, u64), ClientSession> = HashMap::new();
    let mut player_meta: HashMap<PlayerId, ([u8; 3], SkinSpec)> = HashMap::new();
    let bot_skin_chance = bots.cfg.skin_chance;
    for &bpid in bots.bot_ids() {
        let color = random_vibrant_color(&mut world.game_rng);
        let skin = pick_bot_skin(&opts.bot_skins, bot_skin_chance, &player_meta, &mut world.game_rng);
        player_meta.insert(bpid, (color, skin));
    }
    let record_every = opts.record_every.max(1);
    let mut recorder: Option<WorldRecorder> = opts.record_path.as_ref().and_then(|p| {
        let fps = (world.cfg.tick_rate as u64 / record_every).max(1) as u16;
        match WorldRecorder::create(p, world.cfg.width, world.cfg.height, fps) {
            Ok(r) => {
                println!("[sim] recording full-map replay to {} ({fps} fps)", p.display());
                Some(r)
            }
            Err(e) => {
                eprintln!("[sim] recorder disabled: {e}");
                None
            }
        }
    });
    let mut query_buf: Vec<usize> = Vec::new();
    let tick_dur = Duration::from_secs_f64(world.cfg.dt());
    let mut next_tick = Instant::now();
    let mut ran_ticks = 0u64;
    let snap_every = (world.cfg.tick_rate / 20).max(1) as u64;
    let lb_every = world.cfg.tick_rate as u64;
    let mut last_tick_ms: f64 = 0.0;
    let mut last_metrics_at = Instant::now() - Duration::from_secs(2);
    let mut last_perf_at = Instant::now();
    let warm_cp_every = (world.cfg.tick_rate * 5).max(1) as u64;
    const MAX_EV_PER_TICK: usize = 4096;

    while !opts.stop.load(Ordering::Relaxed) {
        if let Some(max_t) = opts.max_ticks {
            if ran_ticks >= max_t {
                break;
            }
        }

        let mut active_humans_tick = world
            .players
            .values()
            .filter(|p| !p.is_bot && (p.connected || !p.cell_ids.is_empty()))
            .count();

        let t_drain = Instant::now();
        let mut drained_ev = 0usize;
        // Drain incoming gateway events (bounded per tick so bursts never starve simulation/snapshots)
        while drained_ev < MAX_EV_PER_TICK {
            let Ok(ev) = ev_rx.try_recv() else {
                break;
            };
            drained_ev += 1;
            match ev {
                InEvent::NewGateway(gw_id, tx) => {
                    gateways.insert(gw_id, tx);
                }
                InEvent::GatewayClosed(gw_id) => {
                    gateways.remove(&gw_id);
                    let dead_keys: Vec<(u64, u64)> = sessions
                        .keys()
                        .copied()
                        .filter(|&(g, _)| g == gw_id)
                        .collect();
                    for k in dead_keys {
                        if let Some(s) = sessions.remove(&k) {
                            if let Some(pid) = s.player_id {
                                world.mark_disconnected(pid);
                            }
                        }
                    }
                }
                InEvent::Open { gw_id, conn_id } => {
                    sessions.insert((gw_id, conn_id), ClientSession::new(gw_id, conn_id, world.sim_time));
                }
                InEvent::Close { gw_id, conn_id } => {
                    if let Some(s) = sessions.remove(&(gw_id, conn_id)) {
                        if let Some(pid) = s.player_id {
                            world.mark_disconnected(pid);
                        }
                    }
                }
                InEvent::Data { gw_id, conn_id, raw } => {
                    if !frozen {
                        handle_client_data(
                            &mut world,
                            &gateways,
                            &mut sessions,
                            &mut player_meta,
                            &mut active_humans_tick,
                            gw_id,
                            conn_id,
                            &raw,
                            opts.net_magic,
                            effective_debug,
                            map_hash,
                        );
                    }
                }
                InEvent::Control { gw_id, conn_id, payload } => {
                    if let Ok((subtype, _body)) = decode_control(&payload) {
                        match subtype {
                            CTRL_HANDOFF_PREPARE => {
                                frozen = true;
                                let blob = save_snapshot(&world);
                                if let Some(gw_tx) = gateways.get(&gw_id) {
                                    match encode_frame(MSG_SHARD_STATE, conn_id, &blob) {
                                        Ok(pkt) => {
                                            let _ = gw_tx.send(pkt);
                                        }
                                        Err(e) => {
                                            eprintln!("[sim] handoff prepare encode failed: {e}");
                                            frozen = false;
                                        }
                                    }
                                }
                                eprintln!(
                                    "[sim] handoff PREPARE id={} node={} tick={} bytes={}",
                                    conn_id,
                                    opts.node_name,
                                    world.tick,
                                    blob.len()
                                );
                            }
                            CTRL_HANDOFF_COMMIT => {
                                frozen = true;
                                sessions.clear();
                                eprintln!("[sim] handoff COMMIT id={} node={} -> STANDBY", conn_id, opts.node_name);
                            }
                            CTRL_HANDOFF_ABORT => {
                                frozen = false;
                                eprintln!("[sim] handoff ABORT id={} node={} -> ACTIVE", conn_id, opts.node_name);
                            }
                            _ => {}
                        }
                    }
                }
                InEvent::ShardState { gw_id, handoff_id, blob } => {
                    let ok = match restore_into(&mut world, &blob) {
                        Ok(()) => {
                            bots.sync_from_world(&mut world);
                            player_meta.clear();
                            for &bpid in bots.bot_ids() {
                                let color = random_vibrant_color(&mut world.game_rng);
                                let skin = pick_bot_skin(&opts.bot_skins, bot_skin_chance, &player_meta, &mut world.game_rng);
                                player_meta.insert(bpid, (color, skin));
                            }
                            sessions.clear();
                            frozen = false;
                            eprintln!(
                                "[sim] restored SHARD_STATE id={} node={} tick={} entities={} bots={} -> ACTIVE",
                                handoff_id,
                                opts.node_name,
                                world.tick,
                                world.entities.len(),
                                bots.bot_ids().len()
                            );
                            true
                        }
                        Err(e) => {
                            eprintln!("[sim] SHARD_STATE restore failed id={handoff_id}: {e}");
                            false
                        }
                    };
                    if let Some(gw_tx) = gateways.get(&gw_id) {
                        if let Ok(ack) = encode_frame(MSG_SHARD_ACK, handoff_id, &[u8::from(ok)]) {
                            let _ = gw_tx.send(ack);
                        }
                    }
                }
            }
        }

        // Send 1 Hz CTRL_METRICS to all gateways (even when standby/frozen)
        if last_metrics_at.elapsed() >= Duration::from_secs(1) {
            last_metrics_at = Instant::now();
            let humans = world.players.values().filter(|p| !p.is_bot).count();
            let role_str = if frozen { "standby" } else { "active" };
            let m_json = format!(
                "{{\"node\":\"{}\",\"role\":\"{role_str}\",\"frozen\":{frozen},\"tick\":{},\"tickMs\":{last_tick_ms:.3},\"entities\":{},\"players\":{},\"humans\":{humans}}}",
                opts.node_name.replace('"', ""),
                world.tick,
                world.entities.len(),
                world.players.len(),
            );
            if let Ok(pkt) = encode_control(CTRL_METRICS, &m_json) {
                for gw_tx in gateways.values() {
                    let _ = gw_tx.send(pkt.clone());
                }
            }
        }

        if frozen {
            thread::sleep(Duration::from_millis(10));
            next_tick = Instant::now() + tick_dur;
            continue;
        }

        let drain_ms = t_drain.elapsed().as_secs_f64() * 1000.0;
        let t0 = Instant::now();
        let active_humans = world
            .players
            .values()
            .filter(|p| !p.is_bot && (p.connected || !p.cell_ids.is_empty()))
            .count();
        let (spawned_bots, retired_bots) = bots.reconcile_population(&mut world, active_humans);
        for bpid in spawned_bots {
            let color = random_vibrant_color(&mut world.game_rng);
            let skin = pick_bot_skin(&opts.bot_skins, bot_skin_chance, &player_meta, &mut world.game_rng);
            player_meta.insert(bpid, (color, skin));
        }
        for bpid in retired_bots {
            player_meta.remove(&bpid);
            for sess in sessions.values_mut() {
                sess.known_players.remove(&bpid);
            }
        }
        let respawned_bots = bots.update(&mut world);
        if !respawned_bots.is_empty() {
            for bpid in respawned_bots {
                let new_color = random_vibrant_color(&mut world.game_rng);
                let new_skin = pick_bot_skin(&opts.bot_skins, bot_skin_chance, &player_meta, &mut world.game_rng);
                player_meta.insert(bpid, (new_color, new_skin));
                for sess in sessions.values_mut() {
                    sess.known_players.remove(&bpid);
                }
            }
        }
        world.step();
        last_tick_ms = t0.elapsed().as_secs_f64() * 1000.0;
        ran_ticks += 1;

        if let Some(ref mut rec) = recorder {
            if world.tick % record_every == 0 {
                rec.write_frame(&world, &player_meta, last_tick_ms);
            }
        }

        // Send 20 Hz delta snapshots & death events (parallelized across `workers_resolved` threads)
        let mut snap_ms = 0.0f64;
        let snaps_built = AtomicUsize::new(0);
        let snap_bytes = AtomicUsize::new(0);
        if snap_every > 0 && world.tick % snap_every == 0 && !sessions.is_empty() {
            let t_snap = Instant::now();
            world.ensure_grid();
            // Reset idle player targets sequentially before read-only parallel snapshot encoding.
            for sess in sessions.values() {
                if sess.cipher.is_none() {
                    continue;
                }
                if let Some(pid) = sess.player_id {
                    if world.player_cell_count(pid) > 0 && world.sim_time - sess.last_input_at >= 2.0
                    {
                        let (vx, vy, _, _, _) = world.player_view_bounds(pid);
                        world.set_player_input(pid, vx, vy);
                    }
                }
            }
            let mut sess_vec: Vec<((u64, u64), ClientSession)> = sessions.drain().collect();
            let n_threads = workers_resolved.min(sess_vec.len()).max(1);
            let chunk_size = sess_vec.len().div_ceil(n_threads);
            let ent_len = world.entities.len();
            let world_ref = &world;
            let meta_ref = &player_meta;
            let gw_ref = &gateways;
            let sb_ref = &snaps_built;
            let sbytes_ref = &snap_bytes;
            if n_threads <= 1 {
                let mut qbuf = Vec::new();
                let mut seen = vec![0u32; ent_len];
                let mut stamp = 0u32;
                let mut out_by_gw: HashMap<u64, Vec<u8>> = HashMap::new();
                for (_, sess) in sess_vec.iter_mut() {
                    let Some(pid) = sess.player_id else { continue };
                    if sess.cipher.is_none() || !gw_ref.contains_key(&sess.gw_id) {
                        continue;
                    }
                    let buf = out_by_gw.entry(sess.gw_id).or_default();
                    build_snapshot_frames_for_session(
                        world_ref, sess, pid, meta_ref, &mut qbuf, &mut seen, &mut stamp, buf,
                    );
                    sb_ref.fetch_add(1, Ordering::Relaxed);
                }
                for (gw_id, buf) in out_by_gw {
                    if !buf.is_empty() {
                        sbytes_ref.fetch_add(buf.len(), Ordering::Relaxed);
                        if let Some(tx) = gw_ref.get(&gw_id) {
                            let _ = tx.send(buf);
                        }
                    }
                }
            } else {
                std::thread::scope(|scope| {
                    for chunk in sess_vec.chunks_mut(chunk_size) {
                        scope.spawn(move || {
                            let mut qbuf = Vec::new();
                            let mut seen = vec![0u32; ent_len];
                            let mut stamp = 0u32;
                            let mut out_by_gw: HashMap<u64, Vec<u8>> = HashMap::new();
                            for (_, sess) in chunk.iter_mut() {
                                let Some(pid) = sess.player_id else { continue };
                                if sess.cipher.is_none() || !gw_ref.contains_key(&sess.gw_id) {
                                    continue;
                                }
                                let buf = out_by_gw.entry(sess.gw_id).or_default();
                                build_snapshot_frames_for_session(
                                    world_ref, sess, pid, meta_ref, &mut qbuf, &mut seen,
                                    &mut stamp, buf,
                                );
                                sb_ref.fetch_add(1, Ordering::Relaxed);
                            }
                            for (gw_id, buf) in out_by_gw {
                                if !buf.is_empty() {
                                    sbytes_ref.fetch_add(buf.len(), Ordering::Relaxed);
                                    if let Some(tx) = gw_ref.get(&gw_id) {
                                        let _ = tx.send(buf);
                                    }
                                }
                            }
                        });
                    }
                });
            }
            for (k, v) in sess_vec {
                sessions.insert(k, v);
            }
            let _ = &mut query_buf;
            snap_ms = t_snap.elapsed().as_secs_f64() * 1000.0;
        }
        if sessions.len() >= 50 && last_perf_at.elapsed() >= Duration::from_secs(2) {
            last_perf_at = Instant::now();
            eprintln!(
                "[sim-perf] tick={} sess={} ev={} drain={drain_ms:.2}ms step={last_tick_ms:.2}ms snap={snap_ms:.2}ms snaps={} kb={:.1}",
                world.tick,
                sessions.len(),
                drained_ev,
                snaps_built.load(Ordering::Relaxed),
                snap_bytes.load(Ordering::Relaxed) as f64 / 1024.0
            );
        }

        // Send 1 Hz leaderboard & stats event (batched per gateway)
        if lb_every > 0 && world.tick % lb_every == 0 {
            let entries = world.leaderboard_top(world.cfg.leaderboard_size);
            let lb_payload = encode_event(&EventMsg::Leaderboard { entries });
            let mut players_alive = 0usize;
            let mut players_dead = 0usize;
            let mut players_spect = 0usize;
            let mut bots_total = 0usize;
            for (&p_id, p) in &world.players {
                if p.is_bot {
                    bots_total += 1;
                }
                if p.spectate {
                    players_spect += 1;
                } else if world.player_cell_count(p_id) > 0 {
                    players_alive += 1;
                } else {
                    players_dead += 1;
                }
            }
            let players_total = world.players.len();
            let server_name = world.cfg.server_name.replace('"', "");
            let stats_json = format!(
                "{{\"name\":\"{server_name}\",\"mode\":\"FFA\",\"playersTotal\":{players_total},\"playersLimit\":{},\"playersAlive\":{players_alive},\"playersDead\":{players_dead},\"playersSpect\":{players_spect},\"botsTotal\":{bots_total},\"update\":{last_tick_ms:.3},\"uptime\":{},\"tick\":{},\"entities\":{},\"food\":{},\"virus\":{},\"tickMs\":{last_tick_ms:.3}}}",
                world.cfg.max_players,
                world.sim_time as u64,
                world.tick,
                world.entities.len(),
                world.natural_food_count,
                world.virus_count,
            );
            let stats_payload = encode_event(&EventMsg::Stats { json: stats_json });
            let mut out_by_gw: HashMap<u64, Vec<u8>> = HashMap::new();
            for sess in sessions.values_mut() {
                if let Some(cipher) = sess.cipher.clone() {
                    if !gateways.contains_key(&sess.gw_id) {
                        continue;
                    }
                    let buf = out_by_gw.entry(sess.gw_id).or_default();
                    let seq1 = sess.next_seq();
                    if let Ok(frame) = cipher.encode_frame(seq1, &lb_payload) {
                        if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
                            buf.extend_from_slice(&pkt);
                        }
                    }
                    let seq2 = sess.next_seq();
                    if let Ok(frame) = cipher.encode_frame(seq2, &stats_payload) {
                        if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
                            buf.extend_from_slice(&pkt);
                        }
                    }
                }
            }
            for (gw_id, buf) in out_by_gw {
                if !buf.is_empty() {
                    if let Some(tx) = gateways.get(&gw_id) {
                        let _ = tx.send(buf);
                    }
                }
            }
        }

        // Async checkpoint write
        if opts.checkpoint_ticks > 0 && world.tick % opts.checkpoint_ticks == 0 {
            if let Some(ref writer) = cp_writer {
                let blob = save_snapshot(&world);
                let _ = writer.try_submit(blob);
            }
        }

        // Periodic warm-standby checkpoint push to gateways (conn_id = 0)
        let skip_warm_cp = opts.checkpoint_ticks == 0 && sessions.len() >= 200;
        if !skip_warm_cp && !gateways.is_empty() && warm_cp_every > 0 && world.tick % warm_cp_every == 0 {
            let blob = save_snapshot(&world);
            if let Ok(pkt) = encode_frame(MSG_SHARD_STATE, 0, &blob) {
                for gw_tx in gateways.values() {
                    let _ = gw_tx.send(pkt.clone());
                }
            }
        }

        next_tick += tick_dur;
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick - now);
        } else if now - next_tick > tick_dur * 4 {
            next_tick = now;
        }
    }

    if let Some(ref mut rec) = recorder {
        rec.flush();
    }
    opts.stop.store(true, Ordering::Relaxed);
    let _ = accept_handle.join();
    Ok(())
}

fn spawn_gateway_reader(
    gw_id: u64,
    stream: TcpStream,
    ev_tx: Sender<InEvent>,
    workers: usize,
    tick_rate: u32,
) {
    let _ = stream.set_nodelay(true);
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    let write_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = ev_tx.send(InEvent::NewGateway(gw_id, out_tx.clone()));

    // Writer thread (buffered batch flush)
    thread::spawn(move || {
        let mut bw = std::io::BufWriter::with_capacity(512 * 1024, write_stream);
        while let Ok(first) = out_rx.recv() {
            if bw.write_all(&first).is_err() {
                break;
            }
            for _ in 0..512 {
                match out_rx.try_recv() {
                    Ok(more) => {
                        if bw.write_all(&more).is_err() {
                            return;
                        }
                    }
                    Err(_) => break,
                }
            }
            if bw.flush().is_err() {
                break;
            }
        }
    });

    // Reader thread (64 KB read buffer)
    thread::spawn(move || {
        let mut s = stream;
        let mut reader = FrameReader::new();
        let mut buf = [0u8; 65536];
        let mut greeted = false;
        let mut last_seen = Instant::now();

        loop {
            match s.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    last_seen = Instant::now();
                    reader.push(&buf[..n]);
                    loop {
                        match reader.next_frame() {
                            Ok(Some(frame)) => match frame.msg_type {
                                MSG_HELLO => {
                                    if decode_hello(&frame.payload).is_err() {
                                        return;
                                    }
                                    greeted = true;
                                    if let Ok(h) = encode_hello(ROLE_SIM, "agar2-v2-sim") {
                                        let _ = out_tx.send(h);
                                    }
                                    let reg = format!(
                                        "{{\"role\":\"sim\",\"workers\":{workers},\"tickRate\":{tick_rate}}}"
                                    );
                                    if let Ok(c) = encode_control(CTRL_REGISTER, &reg) {
                                        let _ = out_tx.send(c);
                                    }
                                }
                                MSG_HEARTBEAT if greeted => {
                                    if let Ok(hb) = encode_frame(MSG_HEARTBEAT, 0, &[]) {
                                        let _ = out_tx.send(hb);
                                    }
                                }
                                MSG_OPEN if greeted => {
                                    let _ = ev_tx.send(InEvent::Open {
                                        gw_id,
                                        conn_id: frame.conn_id,
                                    });
                                }
                                MSG_DATA if greeted => {
                                    let _ = ev_tx.send(InEvent::Data {
                                        gw_id,
                                        conn_id: frame.conn_id,
                                        raw: frame.payload,
                                    });
                                }
                                MSG_CLOSE if greeted => {
                                    let _ = ev_tx.send(InEvent::Close {
                                        gw_id,
                                        conn_id: frame.conn_id,
                                    });
                                }
                                MSG_CONTROL if greeted => {
                                    let _ = ev_tx.send(InEvent::Control {
                                        gw_id,
                                        conn_id: frame.conn_id,
                                        payload: frame.payload,
                                    });
                                }
                                MSG_SHARD_STATE if greeted => {
                                    let _ = ev_tx.send(InEvent::ShardState {
                                        gw_id,
                                        handoff_id: frame.conn_id,
                                        blob: frame.payload,
                                    });
                                }
                                _ => {
                                    let _ = ev_tx.send(InEvent::GatewayClosed(gw_id));
                                    return;
                                }
                            },
                            Ok(None) => break,
                            Err(_) => {
                                let _ = ev_tx.send(InEvent::GatewayClosed(gw_id));
                                return;
                            }
                        }
                    }
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    if last_seen.elapsed() > Duration::from_secs(15) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = ev_tx.send(InEvent::GatewayClosed(gw_id));
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_client_data(
    world: &mut World,
    gateways: &HashMap<u64, Sender<Vec<u8>>>,
    sessions: &mut HashMap<(u64, u64), ClientSession>,
    player_meta: &mut HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    active_humans: &mut usize,
    gw_id: u64,
    conn_id: u64,
    raw: &[u8],
    net_magic: u32,
    debug_identity: bool,
    map_hash: u64,
) {
    let Some(gw_tx) = gateways.get(&gw_id) else {
        return;
    };
    let Some(sess) = sessions.get_mut(&(gw_id, conn_id)) else {
        return;
    };

    if sess.cipher.is_none() {
        // Expect plaintext HELLO
        let Ok((_flags, _seq, payload)) = crate::wire::unwrap_frame(raw) else {
            return;
        };
        let Ok(hello) = crate::wire::decode_hello(payload) else {
            let close_raw = crate::wire::wrap_plain_frame(0, &encode_close(0, "bad hello"))
                .unwrap_or_default();
            if let Ok(pkt) = encode_frame(MSG_DATA, conn_id, &close_raw) {
                let _ = gw_tx.send(pkt);
            }
            if let Ok(c) = encode_frame(MSG_CLOSE, conn_id, &[3]) {
                let _ = gw_tx.send(c);
            }
            return;
        };
        let expected_proof = compute_proof(hello.client_random, net_magic);
        if hello.proto_version != PROTO_VERSION || (!debug_identity && hello.proof != expected_proof) {
            let close_raw = crate::wire::wrap_plain_frame(0, &encode_close(0, "invalid proof"))
                .unwrap_or_default();
            if let Ok(pkt) = encode_frame(MSG_DATA, conn_id, &close_raw) {
                let _ = gw_tx.send(pkt);
            }
            if let Ok(c) = encode_frame(MSG_CLOSE, conn_id, &[3]) {
                let _ = gw_tx.send(c);
            }
            return;
        }

        let server_random = world.game_rng.next_u64();
        let session_seed = (world.game_rng.next_u64() & 0xFFFF_FFFF) as u32;
        let (pid, resumed) = match world.reconnect_with_token(hello.reconnect_token) {
            Some(existing) => (existing, true),
            None => {
                if *active_humans >= world.cfg.max_players {
                    let close_raw = crate::wire::wrap_plain_frame(0, &encode_close(2, "server full"))
                        .unwrap_or_default();
                    if let Ok(pkt) = encode_frame(MSG_DATA, conn_id, &close_raw) {
                        let _ = gw_tx.send(pkt);
                    }
                    if let Ok(c) = encode_frame(MSG_CLOSE, conn_id, &[2]) {
                        let _ = gw_tx.send(c);
                    }
                    return;
                }
                *active_humans += 1;
                (world.add_player("", false), false)
            }
        };
        let reconnect_token = world.players[&pid].reconnect_token;

        // Random vibrant player color (MOE Server.js:394-406)
        let color_rgb = random_vibrant_color(&mut world.game_rng);
        sess.player_id = Some(pid);
        sess.alive_notified = resumed && world.player_cell_count(pid) > 0;
        sess.color_rgb = color_rgb;
        player_meta.insert(pid, (color_rgb, SkinSpec::None));
        sess.cipher = Some(SessionCipher::new(
            hello.client_random,
            server_random,
            session_seed,
            debug_identity,
        ));

        let welcome = WelcomeMsg {
            server_random,
            session_seed,
            server_time: unix_secs(),
            tick_rate: world.cfg.tick_rate as u8,
            snap_rate: 20,
            bounds_w: world.cfg.width.round() as u32,
            bounds_h: world.cfg.height.round() as u32,
            map_hash,
            pos_quant: POS_QUANT,
            own_player_id: pid,
            reconnect_token,
            resumed,
        };
        if let Ok(plain) = crate::wire::wrap_plain_frame(0, &crate::wire::encode_welcome(&welcome))
        {
            if let Ok(pkt) = encode_frame(MSG_DATA, conn_id, &plain) {
                let _ = gw_tx.send(pkt);
            }
        }
        return;
    }

    // Encrypted post-handshake frame
    let cipher = sess.cipher.clone().unwrap();
    let Ok((wire_seq, payload)) = cipher.decode_frame(raw) else {
        return;
    };
    if sess.last_in_wire_seq == Some(wire_seq) {
        return; // Anti-replay: reject duplicate wire frame seq
    }
    sess.last_in_wire_seq = Some(wire_seq);
    let mut cur = Cursor::new(&payload);
    let Ok(op) = cur.read_u8() else {
        return;
    };
    let Some(pid) = sess.player_id else {
        return;
    };

    match op {
        OP_JOIN => {
            if let Ok(join) = decode_join(&mut cur) {
                if let Some(p) = world.players.get_mut(&pid) {
                    p.name = join.name.clone();
                    p.spectate = false;
                }
                let clean_skin = sanitize_skin(join.skin);
                sess.skin = clean_skin.clone();
                sess.last_input_at = world.sim_time;
                if world.player_cell_count(pid) == 0 {
                    let target = join.spawn_target.map(|(x, y)| (x as f64, y as f64));
                    world.spawn_player(pid, target, None);
                    sess.color_rgb = random_vibrant_color(&mut world.game_rng);
                    sess.alive_notified = true;
                }
                player_meta.insert(pid, (sess.color_rgb, clean_skin.clone()));
                // Only push PLAYER_INFO to the joining session itself and sessions that already know `pid`.
                // Other sessions receive PLAYER_INFO lazily via `unseen_owners` in `send_snapshot_for_session`.
                let ev = EventMsg::PlayerInfo {
                    player_id: pid,
                    name: join.name,
                    color_rgb: sess.color_rgb,
                    skin: clean_skin,
                };
                let ev_payload = encode_event(&ev);
                for other in sessions.values_mut() {
                    let is_self = other.gw_id == gw_id && other.conn_id == conn_id;
                    if !is_self && !other.known_players.contains(&pid) {
                        continue;
                    }
                    if let (Some(c), Some(tx)) = (other.cipher.clone(), gateways.get(&other.gw_id)) {
                        let s = other.next_seq();
                        if let Ok(frame) = c.encode_frame(s, &ev_payload) {
                            if let Ok(pkt) = encode_frame(MSG_DATA, other.conn_id, &frame) {
                                let _ = tx.send(pkt);
                            }
                        }
                        other.known_players.insert(pid);
                    }
                }
            }
        }
        OP_SPECTATE => {
            if let Ok(mode) = cur.read_u8() {
                if let Some(p) = world.players.get_mut(&pid) {
                    if mode == 0 {
                        p.spectate = true;
                    } else {
                        p.spectate = !p.spectate;
                    }
                }
            }
        }
        OP_INPUT => {
            if let Ok(inp) = decode_input(&mut cur) {
                sess.last_input_seq = inp.seq;
                sess.last_input_at = world.sim_time;
                if inp.ack_seq != sess.last_ack_seq {
                    sess.last_ack_seq = inp.ack_seq;
                    sess.last_ack_at = world.sim_time;
                }
                let (vx, vy) = sess
                    .last_view_anchor
                    .unwrap_or_else(|| {
                        let (x, y, _, _, _) = world.player_view_bounds(pid);
                        (x, y)
                    });
                let mx = vx + (inp.target_dx as f64) * (POS_QUANT as f64);
                let my = vy + (inp.target_dy as f64) * (POS_QUANT as f64);
                world.set_player_input(pid, mx, my);
                if inp.actions & 0x01 != 0 {
                    world.request_split(pid);
                }
                if inp.actions & 0x02 != 0 {
                    world.request_eject(pid);
                }
            }
        }
        OP_PING => {
            if let Ok(ts) = cur.read_u32() {
                let s = sess.next_seq();
                if let Ok(frame) = cipher.encode_frame(s, &encode_pong(ts)) {
                    if let Ok(pkt) = encode_frame(MSG_DATA, conn_id, &frame) {
                        let _ = gw_tx.send(pkt);
                    }
                }
            }
        }
        OP_CHAT => {
            if world.sim_time - sess.last_chat_at < 1.0 {
                return;
            }
            if let Ok(tlen) = cur.read_u8() {
                if let Ok(text) = cur.read_utf8((tlen as usize).min(128)) {
                    sess.last_chat_at = world.sim_time;
                    let ev_payload = encode_event(&EventMsg::Chat {
                        player_id: pid,
                        role_flags: 0,
                        text,
                    });
                    for other in sessions.values_mut() {
                        if let (Some(c), Some(tx)) = (other.cipher.clone(), gateways.get(&other.gw_id)) {
                            let s = other.next_seq();
                            if let Ok(frame) = c.encode_frame(s, &ev_payload) {
                                if let Ok(pkt) = encode_frame(MSG_DATA, other.conn_id, &frame) {
                                    let _ = tx.send(pkt);
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn build_snapshot_frames_for_session(
    world: &World,
    sess: &mut ClientSession,
    pid: PlayerId,
    player_meta: &HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    query_buf: &mut Vec<usize>,
    seen: &mut [u32],
    stamp: &mut u32,
    out_buf: &mut Vec<u8>,
) {
    let Some(cipher) = sess.cipher.clone() else {
        return;
    };
    let (vx, vy, scale, half_w, half_h) = world.player_view_bounds(pid);
    let view_xq = (vx / (POS_QUANT as f64)).round().clamp(0.0, u16::MAX as f64) as u16;
    let view_yq = (vy / (POS_QUANT as f64)).round().clamp(0.0, u16::MAX as f64) as u16;
    let anchor_x = (view_xq as f64) * (POS_QUANT as f64);
    let anchor_y = (view_yq as f64) * (POS_QUANT as f64);
    sess.last_view_anchor = Some((anchor_x, anchor_y));
    let view_scale_q = (scale * 10000.0).round().clamp(1.0, u16::MAX as f64) as u16;

    // Detect player death transition
    let alive_now = world.player_cell_count(pid) > 0;
    if sess.alive_notified && !alive_now {
        sess.alive_notified = false;
        let seq = sess.next_seq();
        if let Ok(frame) = cipher.encode_frame(seq, &encode_event(&EventMsg::Death)) {
            if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
                out_buf.extend_from_slice(&pkt);
            }
        }
    }

    let full = world.sim_time - sess.last_ack_at >= 2.0 || sess.known_entities.is_empty();
    if full {
        sess.known_entities.clear();
        sess.last_ack_at = world.sim_time;
    }

    world.query_aabb_readonly(
        anchor_x - half_w,
        anchor_y - half_h,
        anchor_x + half_w,
        anchor_y + half_h,
        seen,
        stamp,
        query_buf,
    );

    let mut visible_ids: HashSet<EntityId> = HashSet::with_capacity(query_buf.len() + 8);
    let mut ents_out: Vec<SnapEntity> = Vec::with_capacity(query_buf.len() + 8);
    let mut new_states: Vec<(EntityId, (i32, i32, u64))> = Vec::new();
    let mut push_entity = |idx: usize| {
        let e = &world.entities[idx];
        if e.removed || !visible_ids.insert(e.id) {
            return;
        }
        let wxq = (e.x / (POS_QUANT as f64)).round() as i32;
        let wyq = (e.y / (POS_QUANT as f64)).round() as i32;
        let dx = ((e.x - anchor_x) / (POS_QUANT as f64))
            .round()
            .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        let dy = ((e.y - anchor_y) / (POS_QUANT as f64))
            .round()
            .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        let mass10 = (e.mass * 10.0).round().max(1.0) as u64;
        let prev = sess.known_entities.get(&e.id).copied();
        let is_new = prev.is_none();
        let changed = prev.is_none_or(|p| p != (wxq, wyq, mass10));
        if !full && !changed {
            return;
        }
        let (entity_type, is_mine, owner_player_id, virus_subtype, invulnerable) = match e.kind {
            EntityKind::Player {
                owner,
                invuln_until,
                ..
            } => (
                0,
                owner == pid,
                if is_new { Some(owner) } else { None },
                VirusSubtype::Split,
                world.sim_time < invuln_until,
            ),
            EntityKind::Food { .. } => (1, false, None, VirusSubtype::Split, false),
            EntityKind::Virus { subtype, .. } => (2, false, None, subtype, false),
            EntityKind::Ejected => (3, false, None, VirusSubtype::Split, false),
        };
        new_states.push((e.id, (wxq, wyq, mass10)));
        ents_out.push(SnapEntity {
            id: e.id,
            entity_type,
            is_new,
            is_mine,
            owner_player_id,
            virus_subtype,
            invulnerable,
            dx,
            dy,
            mass10,
        });
    };

    for &idx in query_buf.iter() {
        push_entity(idx);
    }
    // Always guarantee own cells are included even if slightly outside query box
    if let Some(p) = world.players.get(&pid) {
        for &idx in &p.cell_indices {
            if idx < world.entities.len() {
                push_entity(idx);
            }
        }
    }

    let removed_ids: Vec<EntityId> = if full {
        Vec::new()
    } else {
        sess.known_entities
            .keys()
            .copied()
            .filter(|id| !visible_ids.contains(id))
            .collect()
    };

    let seq = sess.next_seq();
    let snap = SnapshotMsg {
        seq,
        flags: if full { SNAP_FLAG_FULL } else { 0 },
        view_xq,
        view_yq,
        view_scale_q,
        processed_input: sess.last_input_seq,
        entities: ents_out,
        removed_ids: removed_ids.clone(),
    };
    let (payload, sent_ids) = encode_snapshot(&snap);
    let mut unseen_owners: Vec<PlayerId> = Vec::new();
    let mut seen_owner_set: HashSet<PlayerId> = HashSet::new();
    for e in &snap.entities {
        if e.entity_type == 0 {
            if let Some(owner) = e.owner_player_id {
                if !sess.known_players.contains(&owner) && seen_owner_set.insert(owner) {
                    unseen_owners.push(owner);
                }
            }
        }
    }
    for owner in unseen_owners {
        let (color_rgb, skin) = player_meta
            .get(&owner)
            .cloned()
            .unwrap_or_else(|| (bot_color_rgb(owner), SkinSpec::None));
        let name = world
            .players
            .get(&owner)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let ev_payload = encode_event(&EventMsg::PlayerInfo {
            player_id: owner,
            name,
            color_rgb,
            skin,
        });
        let s = sess.next_seq();
        if let Ok(frame) = cipher.encode_frame(s, &ev_payload) {
            if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
                out_buf.extend_from_slice(&pkt);
            }
        }
        sess.known_players.insert(owner);
    }

    let sent_set: HashSet<EntityId> = sent_ids.into_iter().collect();
    for (id, st) in new_states {
        if sent_set.contains(&id) {
            sess.known_entities.insert(id, st);
        }
    }
    for rid in removed_ids {
        sess.known_entities.remove(&rid);
    }

    if let Ok(frame) = cipher.encode_frame(seq, &payload) {
        if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
            out_buf.extend_from_slice(&pkt);
        }
    }
}
