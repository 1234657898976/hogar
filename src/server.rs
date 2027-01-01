//! Real-time 40 TPS simulation server over INTLINK v1.1 + CLIENT-WIRE v2.0.

use crate::bots::BotSystem;
use crate::checkpoint::{load_from_file, merge_into, restore_into, save_snapshot, CheckpointWriter};
use crate::config::{mass_to_radius, BotConfig, WorldConfig};
use crate::intlink::{
    decode_control, decode_hello, encode_control, encode_frame, encode_hello, FrameReader,
    CTRL_CHAT_BROADCAST, CTRL_GLOBAL_LB, CTRL_HANDOFF_ABORT, CTRL_HANDOFF_COMMIT,
    CTRL_HANDOFF_PREPARE, CTRL_METRICS, CTRL_REGISTER, CTRL_SESSION_BIND, CTRL_SHARD_MAP,
    CTRL_WORLD_RESET, MSG_BOUNDARY_SYNC, MSG_CLOSE, MSG_CONTROL, MSG_DATA, MSG_ENTITY_MIGRATE,
    MSG_HEARTBEAT, MSG_HELLO, MSG_OPEN, MSG_SHARD_ACK, MSG_SHARD_LOAD, MSG_SHARD_MERGE,
    MSG_SHARD_STATE, ROLE_SIM,
};
use crate::json::{parse as parse_json, Value as JsonValue};
use crate::wire::{
    compute_proof, decode_input, decode_join, encode_close, encode_event, encode_pong,
    encode_snapshot, Cursor, EventMsg, SessionCipher, SkinSpec, SnapEntity, SnapshotMsg,
    WelcomeMsg, OP_CHAT, OP_INPUT, OP_JOIN, OP_PING, OP_SPECTATE, PROTO_VERSION, SNAP_FLAG_FULL,
};
use crate::world::{
    Entity, EntityId, EntityKind, GhostEntity, MigratedPlayer, MigrationBatch, PlayerId,
    PlayerState, ShardAssignment, ShardBounds, VirusSubtype, World,
};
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
    ShardMerge { gw_id: u64, handoff_id: u64, blob: Vec<u8> },
    BoundarySync { src_shard_id: u16, payload: Vec<u8> },
    EntityMigrate { gw_id: u64, payload: Vec<u8> },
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

struct GlobalLbCache {
    entries: Vec<(PlayerId, String, u32)>,
    alive: usize,
    dead: usize,
    spect: usize,
    total: usize,
    bots: usize,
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
    pub world_cfg_path: Option<PathBuf>,
    pub bots_cfg_path: Option<PathBuf>,
    pub bots_names_path: Option<PathBuf>,
    pub bots_skins_dir: Option<PathBuf>,
    pub web_skins_dir: Option<PathBuf>,
    pub bot_override: Option<usize>,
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

    let mut world = if opts.standby {
        World::new_empty(cfg.clone())
    } else {
        World::new(cfg.clone())
    };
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
    let mut map_hash = fnv1a_str(&format!(
        "{}:{}:{}",
        world.cfg.name, world.cfg.width, world.cfg.height
    ));

    let (ev_tx, ev_rx): (Sender<InEvent>, Receiver<InEvent>) = mpsc::channel();
    let stop_accept = opts.stop.clone();
    let mut workers_resolved = world.cfg.workers.resolve();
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
    let mut bot_skins = opts.bot_skins.clone();
    let mut bot_skin_chance = bots.cfg.skin_chance;
    for &bpid in bots.bot_ids() {
        let color = random_vibrant_color(&mut world.game_rng);
        let skin = pick_bot_skin(&bot_skins, bot_skin_chance, &player_meta, &mut world.game_rng);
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
    let mut tick_dur = Duration::from_secs_f64(world.cfg.dt());
    let mut next_tick = Instant::now();
    let mut ran_ticks = 0u64;
    let mut snap_every = (world.cfg.tick_rate / 20).max(1) as u64;
    let mut lb_every = world.cfg.tick_rate as u64;
    let mut last_tick_ms: f64 = 0.0;
    let mut last_metrics_at = Instant::now() - Duration::from_secs(2);
    let mut last_perf_at = Instant::now();
    let mut warm_cp_every = (world.cfg.tick_rate * 5).max(1) as u64;
    let mut shard_epoch: u32 = 0;
    let mut my_shard_id: u16 = 0;
    let mut shard_map: Vec<ShardAssignment> = Vec::new();
    let mut ghost_meta: HashMap<PlayerId, (String, [u8; 3], SkinSpec)> = HashMap::new();
    let mut global_lb_cache: Option<GlobalLbCache> = None;
    let mut migrations_in: u64 = 0;
    let mut migrations_out: u64 = 0;
    let mut auto_reset_count: u64 = 0;
    let mut overfull_sec: f64 = 0.0;
    let mut last_occupancy: f64 = world.player_area_ratio();
    let mut last_max_player_occ: f64 = world.max_player_area_ratio();
    let mut last_can_spawn: bool =
        world.can_safely_spawn(mass_to_radius(world.cfg.player_start_mass));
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
                            CTRL_WORLD_RESET if !frozen => {
                                auto_reset_count += 1;
                                overfull_sec = 0.0;
                                let mix = world.cfg.seed
                                    ^ auto_reset_count.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                                    ^ world.tick;
                                let reloaded = perform_world_reset(
                                    &mut world,
                                    &mut bots,
                                    &mut player_meta,
                                    &mut sessions,
                                    &gateways,
                                    &opts,
                                    &mut bot_skins,
                                    mix,
                                    "[系統] 管理員已手動重置地圖並重新載入設定！".to_string(),
                                );
                                if reloaded {
                                    tick_dur = Duration::from_secs_f64(world.cfg.dt());
                                    snap_every = (world.cfg.tick_rate / 20).max(1) as u64;
                                    lb_every = world.cfg.tick_rate as u64;
                                    warm_cp_every = (world.cfg.tick_rate * 5).max(1) as u64;
                                    workers_resolved = world.cfg.workers.resolve();
                                    bot_skin_chance = bots.cfg.skin_chance;
                                    map_hash = fnv1a_str(&format!(
                                        "{}:{}:{}",
                                        world.cfg.name, world.cfg.width, world.cfg.height
                                    ));
                                }
                                last_occupancy = world.player_area_ratio();
                                last_max_player_occ = world.max_player_area_ratio();
                                last_can_spawn = world.can_safely_spawn(mass_to_radius(world.cfg.player_start_mass));
                                eprintln!(
                                    "[sim] manual WORLD_RESET count={} node={} tick={}",
                                    auto_reset_count, opts.node_name, world.tick
                                );
                            }
                            CTRL_SHARD_MAP => {
                                if let Some((ep, sid, assignments)) = parse_shard_map_json(&_body) {
                                    if let Some(me) = assignments.iter().find(|s| s.id == sid).cloned() {
                                        let was_empty_frozen = shard_map.is_empty() && frozen;
                                        shard_epoch = ep;
                                        my_shard_id = sid;
                                        world.set_id_allocator(sid, 64);
                                        world.set_shard_bounds(
                                            me.bounds,
                                            me.food_quota,
                                            me.virus_quota,
                                        );
                                        if assignments.len() > 1 {
                                            bots.set_quota_override(Some(me.bot_quota));
                                        } else {
                                            bots.set_quota_override(None);
                                        }
                                        let active_ids: HashSet<u16> =
                                            assignments.iter().map(|s| s.id).collect();
                                        world.clear_ghosts_except(&active_ids);
                                        if was_empty_frozen {
                                            frozen = false;
                                        }
                                        shard_map = assignments;
                                        if !frozen && shard_map.len() > 1 {
                                            let out_cnt = extract_and_send_migrations(
                                                &mut world,
                                                &mut bots,
                                                &mut sessions,
                                                &mut player_meta,
                                                &gateways,
                                                shard_epoch,
                                                my_shard_id,
                                                &shard_map,
                                                0.0,
                                                true,
                                            );
                                            migrations_out += out_cnt;
                                        }
                                        eprintln!(
                                            "[sim] SHARD_MAP epoch={} myShard={} totalShards={} frozen={} foodQ={} botQ={}",
                                            shard_epoch,
                                            my_shard_id,
                                            shard_map.len(),
                                            frozen,
                                            world.food_quota,
                                            me.bot_quota
                                        );
                                    }
                                }
                            }
                            CTRL_GLOBAL_LB => {
                                if let Some(parsed) = parse_global_lb_json(&_body) {
                                    global_lb_cache = Some(parsed);
                                }
                            }
                            CTRL_CHAT_BROADCAST => {
                                if let Some((sender_pid, text)) = parse_chat_broadcast_json(&_body) {
                                    let ev_payload = encode_event(&EventMsg::Chat {
                                        player_id: sender_pid,
                                        role_flags: 0,
                                        text,
                                    });
                                    for other in sessions.values_mut() {
                                        if let (Some(c), Some(tx)) =
                                            (other.cipher.clone(), gateways.get(&other.gw_id))
                                        {
                                            let s = other.next_seq();
                                            if let Ok(frame) = c.encode_frame(s, &ev_payload) {
                                                if let Ok(pkt) =
                                                    encode_frame(MSG_DATA, other.conn_id, &frame)
                                                {
                                                    let _ = tx.send(pkt);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                InEvent::ShardMerge { gw_id, handoff_id, blob } => {
                    let ok = match merge_into(&mut world, &blob) {
                        Ok(_merged_humans) => {
                            let existing_bots: Vec<PlayerId> = world
                                .players
                                .values()
                                .filter(|p| p.is_bot)
                                .map(|p| p.id)
                                .collect();
                            for bpid in existing_bots {
                                bots.adopt_bot(bpid, world.sim_time, &mut world.game_rng);
                                if !player_meta.contains_key(&bpid) {
                                    let color = random_vibrant_color(&mut world.game_rng);
                                    let skin = pick_bot_skin(
                                        &opts.bot_skins,
                                        bot_skin_chance,
                                        &player_meta,
                                        &mut world.game_rng,
                                    );
                                    player_meta.insert(bpid, (color, skin));
                                }
                            }
                            frozen = false;
                            eprintln!(
                                "[sim] SHARD_MERGE ok id={} node={} tick={} entities={} players={}",
                                handoff_id,
                                opts.node_name,
                                world.tick,
                                world.entities.len(),
                                world.players.len()
                            );
                            true
                        }
                        Err(e) => {
                            eprintln!("[sim] SHARD_MERGE failed id={handoff_id}: {e}");
                            false
                        }
                    };
                    if let Some(gw_tx) = gateways.get(&gw_id) {
                        if let Ok(ack) = encode_frame(MSG_SHARD_ACK, handoff_id, &[u8::from(ok)]) {
                            let _ = gw_tx.send(ack);
                        }
                    }
                }
                InEvent::BoundarySync { src_shard_id, payload } => {
                    if let Some((ghosts, meta)) = decode_boundary_sync(src_shard_id, &payload) {
                        world.set_ghost_entities(src_shard_id, ghosts);
                        for (pid, m) in meta {
                            ghost_meta.insert(pid, m);
                        }
                    }
                }
                InEvent::EntityMigrate { gw_id, payload } => {
                    let count = decode_and_ingest_migration(
                        &mut world,
                        &mut bots,
                        &mut sessions,
                        &mut player_meta,
                        gw_id,
                        &payload,
                    );
                    migrations_in += count;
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
            if !frozen {
                last_occupancy = world.player_area_ratio();
                last_max_player_occ = world.max_player_area_ratio();
                last_can_spawn =
                    world.can_safely_spawn(mass_to_radius(world.cfg.player_start_mass));
                let thresh = world.cfg.auto_reset_fill_ratio;
                let single_over = thresh > 0.0 && last_max_player_occ >= thresh;
                let no_spawn = world.cfg.auto_reset_when_no_spawn && !last_can_spawn;
                if single_over || no_spawn {
                    overfull_sec += 1.0;
                } else {
                    overfull_sec = 0.0;
                }
                if (single_over || no_spawn) && overfull_sec >= world.cfg.auto_reset_hold_sec {
                    auto_reset_count += 1;
                    overfull_sec = 0.0;
                    let pct = (last_max_player_occ * 100.0).round() as u32;
                    let notice = if no_spawn && !single_over {
                        "[系統] 全圖已無安全出生空間，已自動重置地圖！".to_string()
                    } else {
                        format!("[系統] 單一玩家佔地圖達 {pct}%，已自動重置地圖！")
                    };
                    let mix = world.cfg.seed
                        ^ auto_reset_count.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        ^ world.tick;
                    let reloaded = perform_world_reset(
                        &mut world,
                        &mut bots,
                        &mut player_meta,
                        &mut sessions,
                        &gateways,
                        &opts,
                        &mut bot_skins,
                        mix,
                        notice,
                    );
                    if reloaded {
                        tick_dur = Duration::from_secs_f64(world.cfg.dt());
                        snap_every = (world.cfg.tick_rate / 20).max(1) as u64;
                        lb_every = world.cfg.tick_rate as u64;
                        warm_cp_every = (world.cfg.tick_rate * 5).max(1) as u64;
                        workers_resolved = world.cfg.workers.resolve();
                        bot_skin_chance = bots.cfg.skin_chance;
                        map_hash = fnv1a_str(&format!(
                            "{}:{}:{}",
                            world.cfg.name, world.cfg.width, world.cfg.height
                        ));
                    }
                    last_occupancy = world.player_area_ratio();
                    last_max_player_occ = world.max_player_area_ratio();
                    last_can_spawn =
                        world.can_safely_spawn(mass_to_radius(world.cfg.player_start_mass));
                    eprintln!(
                        "[sim] auto WORLD_RESET count={} node={} tick={} maxPlayerOcc={pct}% canSpawn={last_can_spawn}",
                        auto_reset_count, opts.node_name, world.tick
                    );
                }
            }
            let humans = world.players.values().filter(|p| !p.is_bot).count();
            let role_str = if frozen { "standby" } else { "active" };
            let m_json = format!(
                "{{\"node\":\"{}\",\"role\":\"{role_str}\",\"frozen\":{frozen},\"tick\":{},\"tickMs\":{last_tick_ms:.3},\"entities\":{},\"players\":{},\"humans\":{humans},\"mapOccupancy\":{last_occupancy:.4},\"maxPlayerOccupancy\":{last_max_player_occ:.4},\"canSpawn\":{last_can_spawn},\"autoResetThreshold\":{:.4},\"autoResetCount\":{auto_reset_count},\"shardId\":{my_shard_id},\"shardEpoch\":{shard_epoch},\"migrationsIn\":{migrations_in},\"migrationsOut\":{migrations_out}}}",
                opts.node_name.replace('"', ""),
                world.tick,
                world.entities.len(),
                world.players.len(),
                world.cfg.auto_reset_fill_ratio,
            );
            if let Ok(pkt) = encode_control(CTRL_METRICS, &m_json) {
                for gw_tx in gateways.values() {
                    let _ = gw_tx.send(pkt.clone());
                }
            }
            if !frozen && shard_map.len() > 1 {
                let load_buf = encode_shard_load(my_shard_id, &world);
                if let Ok(pkt) = encode_frame(MSG_SHARD_LOAD, my_shard_id as u64, &load_buf) {
                    for gw_tx in gateways.values() {
                        let _ = gw_tx.send(pkt.clone());
                    }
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

        // Multi-slave dynamic migration (cross-boundary & collision-boundary safety pull)
        if shard_map.len() > 1 {
            let out_cnt = extract_and_send_migrations(
                &mut world,
                &mut bots,
                &mut sessions,
                &mut player_meta,
                &gateways,
                shard_epoch,
                my_shard_id,
                &shard_map,
                150.0,
                false,
            );
            migrations_out += out_cnt;
        }

        // Cross-shard boundary ghost sync (20 Hz)
        if shard_map.len() > 1 && snap_every > 0 && world.tick % snap_every == 0 && !gateways.is_empty() {
            send_boundary_syncs(
                &mut world,
                &player_meta,
                &gateways,
                shard_epoch,
                my_shard_id,
                &shard_map,
            );
        }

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
            let gmeta_ref = &ghost_meta;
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
                        world_ref, sess, pid, meta_ref, gmeta_ref, &mut qbuf, &mut seen, &mut stamp,
                        buf,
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
                                    world_ref, sess, pid, meta_ref, gmeta_ref, &mut qbuf,
                                    &mut seen, &mut stamp, buf,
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
            let local_entries = world.leaderboard_top(world.cfg.leaderboard_size);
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
            let local_players_total = world.players.len();
            if shard_map.len() > 1 && !gateways.is_empty() {
                let mut entries_json = String::from("[");
                for (i, (pid, name, score)) in local_entries.iter().enumerate() {
                    if i > 0 {
                        entries_json.push(',');
                    }
                    let esc = name.replace('\\', "\\\\").replace('"', "\\\"");
                    entries_json.push_str(&format!("{{\"id\":{pid},\"name\":\"{esc}\",\"score\":{score}}}"));
                }
                entries_json.push(']');
                let lb_json = format!(
                    "{{\"shardId\":{my_shard_id},\"playersTotal\":{local_players_total},\"playersAlive\":{players_alive},\"playersDead\":{players_dead},\"playersSpect\":{players_spect},\"botsTotal\":{bots_total},\"entries\":{entries_json}}}"
                );
                if let Ok(pkt) = encode_control(CTRL_GLOBAL_LB, &lb_json) {
                    for gw_tx in gateways.values() {
                        let _ = gw_tx.send(pkt.clone());
                    }
                }
            }
            let (entries, players_total, players_alive_out, players_dead_out, players_spect_out, bots_total_out) =
                if shard_map.len() > 1 {
                    if let Some(ref g) = global_lb_cache {
                        (g.entries.clone(), g.total, g.alive, g.dead, g.spect, g.bots)
                    } else {
                        (local_entries, local_players_total, players_alive, players_dead, players_spect, bots_total)
                    }
                } else {
                    (local_entries, local_players_total, players_alive, players_dead, players_spect, bots_total)
                };
            let lb_payload = encode_event(&EventMsg::Leaderboard { entries });
            let server_name = world.cfg.server_name.replace('"', "");
            let stats_json = format!(
                "{{\"name\":\"{server_name}\",\"mode\":\"FFA\",\"playersTotal\":{players_total},\"playersLimit\":{},\"playersAlive\":{players_alive_out},\"playersDead\":{players_dead_out},\"playersSpect\":{players_spect_out},\"botsTotal\":{bots_total_out},\"update\":{last_tick_ms:.3},\"uptime\":{},\"tick\":{},\"entities\":{},\"food\":{},\"virus\":{},\"tickMs\":{last_tick_ms:.3}}}",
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
        // In sharded mode push every 1s (tick_rate ticks) for tight crash rollback window.
        let skip_warm_cp = opts.checkpoint_ticks == 0 && sessions.len() >= 200;
        let cp_mod = if shard_map.len() > 1 {
            world.cfg.tick_rate.max(1) as u64
        } else {
            warm_cp_every
        };
        #[allow(clippy::manual_is_multiple_of)]
        if !skip_warm_cp && !gateways.is_empty() && cp_mod > 0 && world.tick % cp_mod == 0 {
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

#[allow(clippy::too_many_arguments)]
fn perform_world_reset(
    world: &mut World,
    bots: &mut BotSystem,
    player_meta: &mut HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    sessions: &mut HashMap<(u64, u64), ClientSession>,
    gateways: &HashMap<u64, Sender<Vec<u8>>>,
    opts: &ServerOptions,
    bot_skins: &mut Vec<String>,
    new_seed: u64,
    notice: String,
) -> bool {
    let mut reloaded_any = false;
    let new_world_cfg = match opts.world_cfg_path.as_ref() {
        Some(p) => match WorldConfig::load(p) {
            Ok(c) => {
                reloaded_any = true;
                Some(c)
            }
            Err(e) => {
                eprintln!("[sim] world config reload failed (keeping old): {e}");
                None
            }
        },
        None => None,
    };
    if let Some(p) = opts.bots_cfg_path.as_ref() {
        match BotConfig::load(p) {
            Ok(mut bc) => {
                if let Some(n) = opts.bot_override {
                    bc.enabled = n > 0;
                    bc.count = n;
                }
                let new_names = opts
                    .bots_names_path
                    .as_ref()
                    .map(|np| BotSystem::load_names(np));
                bots.reload_config(bc, new_names);
                reloaded_any = true;
            }
            Err(e) => {
                eprintln!("[sim] bot config reload failed (keeping old): {e}");
            }
        }
    }
    if let (Some(bd), Some(wd)) = (opts.bots_skins_dir.as_ref(), opts.web_skins_dir.as_ref()) {
        *bot_skins = load_bot_skins(bd, wd);
    }

    let dims_changed = world.reset_world_with_config(new_world_cfg, new_seed);
    bots.sync_from_world(world);
    player_meta.retain(|pid, _| world.players.contains_key(pid));
    if dims_changed {
        // Ask connected clients to reconnect cleanly so they receive updated map bounds in OP_WELCOME.
        for sess in sessions.values_mut() {
            sess.known_entities.clear();
            sess.known_players.clear();
            sess.alive_notified = false;
            sess.last_view_anchor = None;
            if let Some(tx) = gateways.get(&sess.gw_id) {
                if let Ok(pkt) = encode_frame(MSG_CLOSE, sess.conn_id, &[10]) {
                    let _ = tx.send(pkt);
                }
            }
        }
        return true;
    }

    let ev_payload = encode_event(&EventMsg::Chat {
        player_id: 0,
        role_flags: 1,
        text: notice,
    });
    for sess in sessions.values_mut() {
        sess.known_entities.clear();
        sess.known_players.clear();
        sess.alive_notified = false;
        sess.last_view_anchor = None;
        if let (Some(c), Some(tx)) = (sess.cipher.clone(), gateways.get(&sess.gw_id)) {
            let s = sess.next_seq();
            if let Ok(frame) = c.encode_frame(s, &ev_payload) {
                if let Ok(pkt) = encode_frame(MSG_DATA, sess.conn_id, &frame) {
                    let _ = tx.send(pkt);
                }
            }
        }
    }
    reloaded_any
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
                                MSG_SHARD_MERGE if greeted => {
                                    let _ = ev_tx.send(InEvent::ShardMerge {
                                        gw_id,
                                        handoff_id: frame.conn_id,
                                        blob: frame.payload,
                                    });
                                }
                                MSG_BOUNDARY_SYNC if greeted => {
                                    let _ = ev_tx.send(InEvent::BoundarySync {
                                        src_shard_id: frame.conn_id as u16,
                                        payload: frame.payload,
                                    });
                                }
                                MSG_ENTITY_MIGRATE if greeted => {
                                    let _ = ev_tx.send(InEvent::EntityMigrate {
                                        gw_id,
                                        payload: frame.payload,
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
        let bind_json = format!(
            "{{\"connId\":{conn_id},\"playerId\":{pid},\"reconnectToken\":{reconnect_token}}}"
        );
        if let Ok(pkt) = encode_control(CTRL_SESSION_BIND, &bind_json) {
            let _ = gw_tx.send(pkt);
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
                    let esc = text.replace('\\', "\\\\").replace('"', "\\\"");
                    let bcast = format!("{{\"playerId\":{pid},\"text\":\"{esc}\"}}");
                    if let Ok(pkt) = encode_control(CTRL_CHAT_BROADCAST, &bcast) {
                        let _ = gw_tx.send(pkt);
                    }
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
    ghost_meta: &HashMap<PlayerId, (String, [u8; 3], SkinSpec)>,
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

    // Read-only cross-shard ghost entities inside view box (never marked is_mine).
    let view_min_x = anchor_x - half_w;
    let view_min_y = anchor_y - half_h;
    let view_max_x = anchor_x + half_w;
    let view_max_y = anchor_y + half_h;
    if !world.ghost_by_shard.is_empty() {
        for g in world.ghost_by_shard.values().flatten() {
            if g.x < view_min_x - g.radius
                || g.x > view_max_x + g.radius
                || g.y < view_min_y - g.radius
                || g.y > view_max_y + g.radius
            {
                continue;
            }
            if !visible_ids.insert(g.id) {
                continue;
            }
            let wxq = (g.x / (POS_QUANT as f64)).round() as i32;
            let wyq = (g.y / (POS_QUANT as f64)).round() as i32;
            let dx = ((g.x - anchor_x) / (POS_QUANT as f64))
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            let dy = ((g.y - anchor_y) / (POS_QUANT as f64))
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            let mass10 = (g.mass * 10.0).round().max(1.0) as u64;
            let prev = sess.known_entities.get(&g.id).copied();
            let is_new = prev.is_none();
            let changed = prev.is_none_or(|p| p != (wxq, wyq, mass10));
            if !full && !changed {
                continue;
            }
            let (entity_type, owner_player_id, virus_subtype, invulnerable) = match g.kind {
                EntityKind::Player {
                    owner,
                    invuln_until,
                    ..
                } => (
                    0,
                    if is_new { Some(owner) } else { None },
                    VirusSubtype::Split,
                    world.sim_time < invuln_until,
                ),
                EntityKind::Food { .. } => (1, None, VirusSubtype::Split, false),
                EntityKind::Virus { subtype, .. } => (2, None, subtype, false),
                EntityKind::Ejected => (3, None, VirusSubtype::Split, false),
            };
            new_states.push((g.id, (wxq, wyq, mass10)));
            ents_out.push(SnapEntity {
                id: g.id,
                entity_type,
                is_new,
                is_mine: false,
                owner_player_id,
                virus_subtype,
                invulnerable,
                dx,
                dy,
                mass10,
            });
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
        let (name, color_rgb, skin) = if let Some((c, s)) = player_meta.get(&owner) {
            let n = world
                .players
                .get(&owner)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            (n, *c, s.clone())
        } else if let Some((n, c, s)) = ghost_meta.get(&owner) {
            (n.clone(), *c, s.clone())
        } else {
            let n = world
                .players
                .get(&owner)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            (n, bot_color_rgb(owner), SkinSpec::None)
        };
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

// ---------- Multi-Slave Sharding Helpers ----------

fn parse_shard_map_json(body: &str) -> Option<(u32, u16, Vec<ShardAssignment>)> {
    let val = parse_json(body).ok()?;
    let epoch = val.get("epoch")?.as_f64()? as u32;
    let my_shard_id = val.get("myShardId")?.as_f64()? as u16;
    let arr = val.get("shards")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id")?.as_f64()? as u16;
        let min_x = item.get("minX")?.as_f64()?;
        let min_y = item.get("minY")?.as_f64()?;
        let max_x = item.get("maxX")?.as_f64()?;
        let max_y = item.get("maxY")?.as_f64()?;
        let food_quota = item.get("foodQuota").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
        let virus_quota = item.get("virusQuota").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
        let bot_quota = item.get("botQuota").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
        out.push(ShardAssignment {
            id,
            bounds: ShardBounds {
                min_x,
                min_y,
                max_x,
                max_y,
            },
            food_quota,
            virus_quota,
            bot_quota,
        });
    }
    Some((epoch, my_shard_id, out))
}

fn parse_global_lb_json(body: &str) -> Option<GlobalLbCache> {
    let val = parse_json(body).ok()?;
    let arr = val.get("entries")?.as_array()?;
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item.get("id")?.as_f64()? as u64;
        let name = item.get("name")?.as_str()?.to_string();
        let score = item.get("score")?.as_f64()? as u32;
        entries.push((id, name, score));
    }
    let alive = val.get("playersAlive").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
    let dead = val.get("playersDead").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
    let spect = val.get("playersSpect").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
    let total = val.get("playersTotal").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
    let bots = val.get("botsTotal").and_then(JsonValue::as_f64).unwrap_or(0.0) as usize;
    Some(GlobalLbCache {
        entries,
        alive,
        dead,
        spect,
        total,
        bots,
    })
}

fn parse_chat_broadcast_json(body: &str) -> Option<(PlayerId, String)> {
    let val = parse_json(body).ok()?;
    let pid = val.get("playerId")?.as_f64()? as u64;
    let text = val.get("text")?.as_str()?.to_string();
    Some((pid, text))
}

fn encode_shard_load(shard_id: u16, world: &World) -> Vec<u8> {
    let mut pts: Vec<(u64, f32, f32, f32, u16, u8)> = Vec::new();
    for (&pid, p) in &world.players {
        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut max_r = 0.0f64;
        let mut cnt = 0u16;
        for &idx in &p.cell_indices {
            if let Some(e) = world.entities.get(idx) {
                if !e.removed {
                    sx += e.x;
                    sy += e.y;
                    if e.radius > max_r {
                        max_r = e.radius;
                    }
                    cnt = cnt.saturating_add(1);
                }
            }
        }
        if cnt > 0 {
            pts.push((
                pid,
                (sx / cnt as f64) as f32,
                (sy / cnt as f64) as f32,
                max_r as f32,
                cnt,
                u8::from(!p.is_bot),
            ));
        }
    }
    let mut out = Vec::with_capacity(6 + pts.len() * 23);
    out.extend_from_slice(&shard_id.to_be_bytes());
    out.extend_from_slice(&(pts.len() as u32).to_be_bytes());
    for (pid, x, y, r, cells, is_human) in pts {
        out.extend_from_slice(&pid.to_be_bytes());
        out.extend_from_slice(&x.to_be_bytes());
        out.extend_from_slice(&y.to_be_bytes());
        out.extend_from_slice(&r.to_be_bytes());
        out.extend_from_slice(&cells.to_be_bytes());
        out.push(is_human);
    }
    out
}

fn write_skin(out: &mut Vec<u8>, skin: &SkinSpec) {
    skin.write(out);
}

fn read_skin(buf: &[u8], pos: &mut usize) -> Option<SkinSpec> {
    if *pos >= buf.len() {
        return None;
    }
    let tag = buf[*pos];
    *pos += 1;
    match tag {
        0 => Some(SkinSpec::None),
        1 => {
            if *pos + 2 > buf.len() {
                return None;
            }
            let idx = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]);
            *pos += 2;
            Some(SkinSpec::Builtin(idx))
        }
        2 => {
            if *pos + 2 > buf.len() {
                return None;
            }
            let len = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]) as usize;
            *pos += 2;
            if *pos + len > buf.len() {
                return None;
            }
            let s = std::str::from_utf8(&buf[*pos..*pos + len]).ok()?.to_string();
            *pos += len;
            Some(SkinSpec::Url(s))
        }
        _ => None,
    }
}

fn send_boundary_syncs(
    world: &mut World,
    player_meta: &HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    gateways: &HashMap<u64, Sender<Vec<u8>>>,
    epoch: u32,
    my_shard_id: u16,
    shard_map: &[ShardAssignment],
) {
    const GHOST_MARGIN: f64 = 2800.0;
    world.ensure_grid();
    let my_bounds = world.shard_bounds;
    let w = world.cfg.width;
    let h = world.cfg.height;
    let mut qbuf = Vec::new();

    for nb in shard_map {
        if nb.id == my_shard_id {
            continue;
        }
        let expanded = nb.bounds.expanded(GHOST_MARGIN, w, h);
        let Some(strip) = my_bounds.intersect(&expanded) else {
            continue;
        };
        world.query_aabb(strip.min_x, strip.min_y, strip.max_x, strip.max_y, &mut qbuf);
        let mut ents = Vec::new();
        let mut owners = HashSet::new();
        for &idx in &qbuf {
            let e = &world.entities[idx];
            if e.removed {
                continue;
            }
            ents.push(e);
            if let EntityKind::Player { owner, .. } = e.kind {
                owners.insert(owner);
            }
        }
        let mut out = Vec::with_capacity(14 + owners.len() * 24 + ents.len() * 34);
        out.extend_from_slice(&my_shard_id.to_be_bytes());
        out.extend_from_slice(&epoch.to_be_bytes());
        out.extend_from_slice(&(owners.len() as u32).to_be_bytes());
        for pid in owners {
            out.extend_from_slice(&pid.to_be_bytes());
            let name = world
                .players
                .get(&pid)
                .map(|p| p.name.as_str())
                .unwrap_or("");
            let nb_bytes = name.as_bytes();
            let nlen = nb_bytes.len().min(64) as u8;
            out.push(nlen);
            out.extend_from_slice(&nb_bytes[..nlen as usize]);
            let (col, skin) = player_meta
                .get(&pid)
                .cloned()
                .unwrap_or_else(|| (bot_color_rgb(pid), SkinSpec::None));
            out.extend_from_slice(&col);
            write_skin(&mut out, &skin);
        }
        out.extend_from_slice(&(ents.len() as u32).to_be_bytes());
        for e in ents {
            out.extend_from_slice(&e.id.to_be_bytes());
            out.extend_from_slice(&(e.x as f32).to_be_bytes());
            out.extend_from_slice(&(e.y as f32).to_be_bytes());
            out.extend_from_slice(&(e.mass as f32).to_be_bytes());
            match e.kind {
                EntityKind::Player {
                    owner,
                    invuln_until,
                    ..
                } => {
                    out.push(0);
                    out.extend_from_slice(&owner.to_be_bytes());
                    out.extend_from_slice(&(invuln_until as f32).to_be_bytes());
                }
                EntityKind::Food { extra } => {
                    out.push(1);
                    out.push(u8::from(extra));
                }
                EntityKind::Virus { subtype, .. } => {
                    out.push(2);
                    out.push(subtype as u8);
                }
                EntityKind::Ejected => {
                    out.push(3);
                }
            }
        }
        if let Ok(pkt) = encode_frame(MSG_BOUNDARY_SYNC, nb.id as u64, &out) {
            for gw_tx in gateways.values() {
                let _ = gw_tx.send(pkt.clone());
            }
        }
    }
}

#[allow(clippy::type_complexity)]
fn decode_boundary_sync(
    src_shard_id: u16,
    buf: &[u8],
) -> Option<(Vec<GhostEntity>, Vec<(PlayerId, (String, [u8; 3], SkinSpec))>)> {
    let mut pos = 0usize;
    let read_u8 = |buf: &[u8], pos: &mut usize| -> Option<u8> {
        let b = *buf.get(*pos)?;
        *pos += 1;
        Some(b)
    };
    let read_u16 = |buf: &[u8], pos: &mut usize| -> Option<u16> {
        let s = buf.get(*pos..*pos + 2)?;
        *pos += 2;
        Some(u16::from_be_bytes([s[0], s[1]]))
    };
    let read_u32 = |buf: &[u8], pos: &mut usize| -> Option<u32> {
        let s = buf.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_u64 = |buf: &[u8], pos: &mut usize| -> Option<u64> {
        let s = buf.get(*pos..*pos + 8)?;
        *pos += 8;
        Some(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    };
    let read_f32 = |buf: &[u8], pos: &mut usize| -> Option<f32> {
        Some(f32::from_bits(read_u32(buf, pos)?))
    };

    let _hdr_src = read_u16(buf, &mut pos)?;
    let _epoch = read_u32(buf, &mut pos)?;
    let mcount = read_u32(buf, &mut pos)? as usize;
    let mut metas = Vec::with_capacity(mcount);
    for _ in 0..mcount {
        let pid = read_u64(buf, &mut pos)?;
        let nlen = read_u8(buf, &mut pos)? as usize;
        let name_bytes = buf.get(pos..pos + nlen)?;
        pos += nlen;
        let name = std::str::from_utf8(name_bytes).ok()?.to_string();
        let col = [
            read_u8(buf, &mut pos)?,
            read_u8(buf, &mut pos)?,
            read_u8(buf, &mut pos)?,
        ];
        let skin = read_skin(buf, &mut pos)?;
        metas.push((pid, (name, col, skin)));
    }
    let ecount = read_u32(buf, &mut pos)? as usize;
    let mut ghosts = Vec::with_capacity(ecount);
    for _ in 0..ecount {
        let id = read_u64(buf, &mut pos)?;
        let x = read_f32(buf, &mut pos)? as f64;
        let y = read_f32(buf, &mut pos)? as f64;
        let mass = read_f32(buf, &mut pos)? as f64;
        let tag = read_u8(buf, &mut pos)?;
        let kind = match tag {
            0 => {
                let owner = read_u64(buf, &mut pos)?;
                let invuln_until = read_f32(buf, &mut pos)? as f64;
                EntityKind::Player {
                    owner,
                    born_sec: 0.0,
                    can_remerge: false,
                    invuln_until,
                }
            }
            1 => EntityKind::Food {
                extra: read_u8(buf, &mut pos)? != 0,
            },
            2 => EntityKind::Virus {
                subtype: VirusSubtype::from_index(read_u8(buf, &mut pos)? as usize),
                feeder_acc_sec: 0.0,
            },
            3 => EntityKind::Ejected,
            _ => return None,
        };
        ghosts.push(GhostEntity {
            id,
            kind,
            x,
            y,
            mass,
            radius: mass_to_radius(mass),
            src_shard_id,
        });
    }
    Some((ghosts, metas))
}

#[allow(clippy::too_many_arguments)]
fn extract_and_send_migrations(
    world: &mut World,
    bots: &mut BotSystem,
    sessions: &mut HashMap<(u64, u64), ClientSession>,
    player_meta: &mut HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    gateways: &HashMap<u64, Sender<Vec<u8>>>,
    epoch: u32,
    my_shard_id: u16,
    shard_map: &[ShardAssignment],
    hysteresis: f64,
    migrate_all_loose: bool,
) -> u64 {
    let batches = world.extract_migrations(shard_map, my_shard_id, hysteresis, migrate_all_loose);
    if batches.is_empty() {
        return 0;
    }
    let mut moved_total = 0u64;
    for (target_id, batch) in batches {
        let mut sess_out: Vec<ClientSession> = Vec::new();
        let mut meta_out: Vec<(PlayerId, [u8; 3], SkinSpec)> = Vec::new();
        for mp in &batch.players {
            let pid = mp.state.id;
            if mp.state.is_bot {
                bots.release_bot(pid);
            }
            if let Some((col, skin)) = player_meta.remove(&pid) {
                meta_out.push((pid, col, skin));
            }
            let matching_keys: Vec<(u64, u64)> = sessions
                .iter()
                .filter_map(|(&k, s)| if s.player_id == Some(pid) { Some(k) } else { None })
                .collect();
            for k in matching_keys {
                if let Some(s) = sessions.remove(&k) {
                    sess_out.push(s);
                }
            }
        }
        moved_total += batch.players.len() as u64;
        // Group sessions by gw_id? In single-gateway sharding all live sessions share the gateway.
        let payload = encode_migration_packet(epoch, my_shard_id, &batch, &sess_out, &meta_out);
        if let Ok(pkt) = encode_frame(MSG_ENTITY_MIGRATE, target_id as u64, &payload) {
            if let Some(gw_id) = sess_out.first().map(|s| s.gw_id) {
                if let Some(tx) = gateways.get(&gw_id) {
                    let _ = tx.send(pkt);
                    continue;
                }
            }
            if let Some(tx) = gateways.values().next() {
                let _ = tx.send(pkt);
            }
        }
    }
    moved_total
}

fn encode_migration_packet(
    epoch: u32,
    src_shard_id: u16,
    batch: &MigrationBatch,
    sessions_out: &[ClientSession],
    meta_out: &[(PlayerId, [u8; 3], SkinSpec)],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        64 + sessions_out.len() * 128 + batch.players.len() * 128 + batch.loose_entities.len() * 64,
    );
    // Leading reroute header so Go Gateway can reroute conns without parsing entity data
    out.extend_from_slice(&(sessions_out.len() as u32).to_be_bytes());
    for s in sessions_out {
        out.extend_from_slice(&s.conn_id.to_be_bytes());
    }
    out.extend_from_slice(&epoch.to_be_bytes());
    out.extend_from_slice(&src_shard_id.to_be_bytes());

    out.extend_from_slice(&(meta_out.len() as u32).to_be_bytes());
    for (pid, col, skin) in meta_out {
        out.extend_from_slice(&pid.to_be_bytes());
        out.extend_from_slice(col);
        write_skin(&mut out, skin);
    }

    out.extend_from_slice(&(sessions_out.len() as u32).to_be_bytes());
    for s in sessions_out {
        out.extend_from_slice(&s.conn_id.to_be_bytes());
        out.extend_from_slice(&s.player_id.unwrap_or(0).to_be_bytes());
        if let Some(ref c) = s.cipher {
            let (cr, sr, seed, dbg) = c.params();
            out.push(1);
            out.extend_from_slice(&cr.to_be_bytes());
            out.extend_from_slice(&sr.to_be_bytes());
            out.extend_from_slice(&seed.to_be_bytes());
            out.push(u8::from(dbg));
        } else {
            out.push(0);
        }
        out.extend_from_slice(&s.out_seq.to_be_bytes());
        match s.last_in_wire_seq {
            Some(ws) => {
                out.push(1);
                out.extend_from_slice(&ws.to_be_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(&s.last_ack_seq.to_be_bytes());
        out.extend_from_slice(&s.last_input_seq.to_be_bytes());
        out.extend_from_slice(&s.last_input_at.to_be_bytes());
        match s.last_view_anchor {
            Some((ax, ay)) => {
                out.push(1);
                out.extend_from_slice(&ax.to_be_bytes());
                out.extend_from_slice(&ay.to_be_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(&s.color_rgb);
        write_skin(&mut out, &s.skin);
        out.push(u8::from(s.alive_notified));
    }

    let write_entity = |out: &mut Vec<u8>, e: &Entity| {
        out.extend_from_slice(&e.id.to_be_bytes());
        out.extend_from_slice(&e.x.to_be_bytes());
        out.extend_from_slice(&e.y.to_be_bytes());
        out.extend_from_slice(&e.mass.to_be_bytes());
        out.extend_from_slice(&e.boost_dist.to_be_bytes());
        out.extend_from_slice(&e.boost_dx.to_be_bytes());
        out.extend_from_slice(&e.boost_dy.to_be_bytes());
        match e.kind {
            EntityKind::Player {
                owner,
                born_sec,
                can_remerge,
                invuln_until,
            } => {
                out.push(0);
                out.extend_from_slice(&owner.to_be_bytes());
                out.extend_from_slice(&born_sec.to_be_bytes());
                out.push(u8::from(can_remerge));
                out.extend_from_slice(&invuln_until.to_be_bytes());
            }
            EntityKind::Food { extra } => {
                out.push(1);
                out.push(u8::from(extra));
            }
            EntityKind::Virus {
                subtype,
                feeder_acc_sec,
            } => {
                out.push(2);
                out.push(subtype as u8);
                out.extend_from_slice(&feeder_acc_sec.to_be_bytes());
            }
            EntityKind::Ejected => {
                out.push(3);
            }
        }
    };

    out.extend_from_slice(&(batch.players.len() as u32).to_be_bytes());
    for mp in &batch.players {
        let p = &mp.state;
        out.extend_from_slice(&p.id.to_be_bytes());
        let nb = p.name.as_bytes();
        let nlen = nb.len().min(64) as u8;
        out.push(nlen);
        out.extend_from_slice(&nb[..nlen as usize]);
        out.push(u8::from(p.is_bot));
        out.push(u8::from(p.connected));
        out.push(u8::from(p.spectate));
        out.extend_from_slice(&p.target_x.to_be_bytes());
        out.extend_from_slice(&p.target_y.to_be_bytes());
        out.extend_from_slice(&p.reconnect_token.to_be_bytes());
        out.extend_from_slice(&(mp.cells.len() as u32).to_be_bytes());
        for c in &mp.cells {
            write_entity(&mut out, c);
        }
    }

    out.extend_from_slice(&(batch.loose_entities.len() as u32).to_be_bytes());
    for e in &batch.loose_entities {
        write_entity(&mut out, e);
    }

    out
}

fn decode_and_ingest_migration(
    world: &mut World,
    bots: &mut BotSystem,
    sessions: &mut HashMap<(u64, u64), ClientSession>,
    player_meta: &mut HashMap<PlayerId, ([u8; 3], SkinSpec)>,
    gw_id: u64,
    buf: &[u8],
) -> u64 {
    let mut pos = 0usize;
    let read_u8 = |buf: &[u8], pos: &mut usize| -> Option<u8> {
        let b = *buf.get(*pos)?;
        *pos += 1;
        Some(b)
    };
    let read_u16 = |buf: &[u8], pos: &mut usize| -> Option<u16> {
        let s = buf.get(*pos..*pos + 2)?;
        *pos += 2;
        Some(u16::from_be_bytes([s[0], s[1]]))
    };
    let read_u32 = |buf: &[u8], pos: &mut usize| -> Option<u32> {
        let s = buf.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_u64 = |buf: &[u8], pos: &mut usize| -> Option<u64> {
        let s = buf.get(*pos..*pos + 8)?;
        *pos += 8;
        Some(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    };
    let read_f64 = |buf: &[u8], pos: &mut usize| -> Option<f64> {
        Some(f64::from_bits(read_u64(buf, pos)?))
    };

    let Some(reroute_cnt) = read_u32(buf, &mut pos) else {
        return 0;
    };
    pos = match pos.checked_add((reroute_cnt as usize) * 8) {
        Some(np) if np <= buf.len() => np,
        _ => return 0,
    };
    let Some(_epoch) = read_u32(buf, &mut pos) else {
        return 0;
    };
    let Some(_src_id) = read_u16(buf, &mut pos) else {
        return 0;
    };

    let Some(meta_cnt) = read_u32(buf, &mut pos) else {
        return 0;
    };
    for _ in 0..meta_cnt {
        let Some(pid) = read_u64(buf, &mut pos) else { return 0 };
        let (Some(r), Some(g), Some(b)) = (
            read_u8(buf, &mut pos),
            read_u8(buf, &mut pos),
            read_u8(buf, &mut pos),
        ) else {
            return 0;
        };
        let Some(skin) = read_skin(buf, &mut pos) else { return 0 };
        player_meta.insert(pid, ([r, g, b], skin));
    }

    let Some(sess_cnt) = read_u32(buf, &mut pos) else {
        return 0;
    };
    let mut new_sessions = Vec::with_capacity(sess_cnt as usize);
    for _ in 0..sess_cnt {
        let Some(conn_id) = read_u64(buf, &mut pos) else { return 0 };
        let Some(pid) = read_u64(buf, &mut pos) else { return 0 };
        let Some(has_cipher) = read_u8(buf, &mut pos) else { return 0 };
        let cipher = if has_cipher != 0 {
            let Some(cr) = read_u64(buf, &mut pos) else { return 0 };
            let Some(sr) = read_u64(buf, &mut pos) else { return 0 };
            let Some(seed) = read_u32(buf, &mut pos) else { return 0 };
            let Some(dbg) = read_u8(buf, &mut pos) else { return 0 };
            Some(SessionCipher::new(cr, sr, seed, dbg != 0))
        } else {
            None
        };
        let Some(out_seq) = read_u16(buf, &mut pos) else { return 0 };
        let Some(has_wire_seq) = read_u8(buf, &mut pos) else { return 0 };
        let last_in_wire_seq = if has_wire_seq != 0 {
            Some(match read_u16(buf, &mut pos) {
                Some(v) => v,
                None => return 0,
            })
        } else {
            None
        };
        let Some(last_ack_seq) = read_u16(buf, &mut pos) else { return 0 };
        let Some(last_input_seq) = read_u16(buf, &mut pos) else { return 0 };
        let Some(last_input_at) = read_f64(buf, &mut pos) else { return 0 };
        let Some(has_anchor) = read_u8(buf, &mut pos) else { return 0 };
        let last_view_anchor = if has_anchor != 0 {
            let Some(ax) = read_f64(buf, &mut pos) else { return 0 };
            let Some(ay) = read_f64(buf, &mut pos) else { return 0 };
            Some((ax, ay))
        } else {
            None
        };
        let (Some(r), Some(g), Some(b)) = (
            read_u8(buf, &mut pos),
            read_u8(buf, &mut pos),
            read_u8(buf, &mut pos),
        ) else {
            return 0;
        };
        let Some(skin) = read_skin(buf, &mut pos) else { return 0 };
        let Some(alive_notified) = read_u8(buf, &mut pos) else { return 0 };
        let mut s = ClientSession::new(gw_id, conn_id, world.sim_time);
        s.player_id = if pid != 0 { Some(pid) } else { None };
        s.cipher = cipher;
        s.out_seq = out_seq;
        s.last_in_wire_seq = last_in_wire_seq;
        s.last_ack_seq = last_ack_seq;
        s.last_ack_at = -10.0; // Force SNAP_FLAG_FULL on first tick after migration
        s.last_input_seq = last_input_seq;
        s.last_input_at = last_input_at;
        s.last_view_anchor = last_view_anchor;
        s.color_rgb = [r, g, b];
        s.skin = skin;
        s.alive_notified = alive_notified != 0;
        new_sessions.push(s);
    }

    let read_entity = |buf: &[u8], pos: &mut usize| -> Option<Entity> {
        let id = read_u64(buf, pos)?;
        let x = read_f64(buf, pos)?;
        let y = read_f64(buf, pos)?;
        let mass = read_f64(buf, pos)?;
        let boost_dist = read_f64(buf, pos)?;
        let boost_dx = read_f64(buf, pos)?;
        let boost_dy = read_f64(buf, pos)?;
        let tag = read_u8(buf, pos)?;
        let kind = match tag {
            0 => {
                let owner = read_u64(buf, pos)?;
                let born_sec = read_f64(buf, pos)?;
                let can_remerge = read_u8(buf, pos)? != 0;
                let invuln_until = read_f64(buf, pos)?;
                EntityKind::Player {
                    owner,
                    born_sec,
                    can_remerge,
                    invuln_until,
                }
            }
            1 => EntityKind::Food {
                extra: read_u8(buf, pos)? != 0,
            },
            2 => {
                let subtype = VirusSubtype::from_index(read_u8(buf, pos)? as usize);
                let feeder_acc_sec = read_f64(buf, pos)?;
                EntityKind::Virus {
                    subtype,
                    feeder_acc_sec,
                }
            }
            3 => EntityKind::Ejected,
            _ => return None,
        };
        Some(Entity {
            id,
            kind,
            x,
            y,
            mass,
            radius: mass_to_radius(mass),
            boost_dist,
            boost_dx,
            boost_dy,
            removed: false,
        })
    };

    let Some(pcnt) = read_u32(buf, &mut pos) else {
        return 0;
    };
    let mut batch = MigrationBatch::default();
    let mut adopted_bots = Vec::new();
    for _ in 0..pcnt {
        let Some(pid) = read_u64(buf, &mut pos) else { return 0 };
        let Some(nlen) = read_u8(buf, &mut pos) else { return 0 };
        let Some(nb) = buf.get(pos..pos + nlen as usize) else { return 0 };
        pos += nlen as usize;
        let Ok(name) = std::str::from_utf8(nb).map(ToOwned::to_owned) else { return 0 };
        let Some(is_bot) = read_u8(buf, &mut pos) else { return 0 };
        let Some(connected) = read_u8(buf, &mut pos) else { return 0 };
        let Some(spectate) = read_u8(buf, &mut pos) else { return 0 };
        let Some(target_x) = read_f64(buf, &mut pos) else { return 0 };
        let Some(target_y) = read_f64(buf, &mut pos) else { return 0 };
        let Some(reconnect_token) = read_u64(buf, &mut pos) else { return 0 };
        let Some(ccnt) = read_u32(buf, &mut pos) else { return 0 };
        let mut cells = Vec::with_capacity(ccnt as usize);
        for _ in 0..ccnt {
            let Some(c) = read_entity(buf, &mut pos) else { return 0 };
            cells.push(c);
        }
        if is_bot != 0 {
            adopted_bots.push(pid);
        }
        let has_cells = !cells.is_empty();
        batch.players.push(MigratedPlayer {
            state: PlayerState {
                id: pid,
                name,
                is_bot: is_bot != 0,
                connected: connected != 0,
                disconnected_at_sec: if connected != 0 || is_bot != 0 {
                    None
                } else {
                    Some(world.sim_time)
                },
                spectate: spectate != 0,
                target_x,
                target_y,
                last_eject_sec: None,
                pending_split: false,
                pending_eject: false,
                cell_ids: Vec::new(),
                cell_indices: Vec::new(),
                reconnect_token,
                alive_prev: has_cells,
                last_migrated_sec: world.sim_time,
            },
            cells,
        });
    }

    let Some(lcnt) = read_u32(buf, &mut pos) else {
        return 0;
    };
    for _ in 0..lcnt {
        let Some(e) = read_entity(buf, &mut pos) else { return 0 };
        batch.loose_entities.push(e);
    }

    let migrated_players = batch.players.len() as u64;
    world.ingest_migration(batch);
    for bpid in adopted_bots {
        bots.adopt_bot(bpid, world.sim_time, &mut world.game_rng);
    }
    for s in new_sessions {
        sessions.insert((s.gw_id, s.conn_id), s);
    }
    migrated_players
}
