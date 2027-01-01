#![forbid(unsafe_code)]

use agar2_v2_sim::bots::BotSystem;
use agar2_v2_sim::config::{BotConfig, WorldConfig};
use agar2_v2_sim::server::{load_bot_skins, run_server, ServerOptions};
use agar2_v2_sim::wire::{
    encode_snapshot, parse_hex_magic, DEFAULT_NET_MAGIC, SnapEntity, SnapshotMsg, SNAP_FLAG_FULL,
};
use agar2_v2_sim::world::{EntityKind, VirusSubtype, World};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cfg_path = PathBuf::from("data/world.json");
    let mut bots_path = PathBuf::from("data/bots/behavior.json");
    let mut names_path = PathBuf::from("data/bots/names.txt");
    let mut bots_skins_dir = PathBuf::from("data/bots/skins");
    let mut web_skins_dir = PathBuf::from("web/skins");
    let mut listen_addr = String::from("127.0.0.1:3031");
    let mut net_magic = DEFAULT_NET_MAGIC;
    let mut debug_mode = false;
    let mut serve = false;
    let mut bench = false;
    let mut bench_bots = false;
    let mut demo_ticks: u64 = 0;
    let mut bot_override: Option<usize> = None;
    let mut cp_path: Option<PathBuf> = None;
    let mut cp_ticks: u64 = 100;
    let mut standby = false;
    let mut node_name = String::from("sim-primary");
    let mut record_path: Option<PathBuf> = None;
    let mut record_every: u64 = 2;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--serve" => {
                serve = true;
                i += 1;
            }
            "--bench" => {
                bench = true;
                i += 1;
            }
            "--bench-bots" => {
                bench_bots = true;
                i += 1;
            }
            "--debug" => {
                debug_mode = true;
                i += 1;
            }
            "--config" if i + 1 < args.len() => {
                cfg_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--bots-config" if i + 1 < args.len() => {
                bots_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--bots-names" if i + 1 < args.len() => {
                names_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--bots-skins" if i + 1 < args.len() => {
                bots_skins_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--web-skins" if i + 1 < args.len() => {
                web_skins_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--bots" if i + 1 < args.len() => {
                bot_override = args[i + 1].parse().ok();
                i += 2;
            }
            "--listen" if i + 1 < args.len() => {
                listen_addr = args[i + 1].clone();
                i += 2;
            }
            "--net-magic" if i + 1 < args.len() => {
                match parse_hex_magic(&args[i + 1]) {
                    Ok(m) => net_magic = m,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                i += 2;
            }
            "--checkpoint" if i + 1 < args.len() => {
                cp_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--checkpoint-ticks" if i + 1 < args.len() => {
                cp_ticks = args[i + 1].parse().unwrap_or(100);
                i += 2;
            }
            "--role" if i + 1 < args.len() => {
                standby = args[i + 1].eq_ignore_ascii_case("standby")
                    || args[i + 1].eq_ignore_ascii_case("slave")
                    || args[i + 1].eq_ignore_ascii_case("secondary")
                    || args[i + 1].eq_ignore_ascii_case("shard");
                i += 2;
            }
            "--node-name" if i + 1 < args.len() => {
                node_name = args[i + 1].clone();
                i += 2;
            }
            "--record" if i + 1 < args.len() => {
                record_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--record-every" if i + 1 < args.len() => {
                record_every = args[i + 1].parse().unwrap_or(2).max(1);
                i += 2;
            }
            "--demo-ticks" if i + 1 < args.len() => {
                demo_ticks = args[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            _ => i += 1,
        }
    }

    let cfg = match WorldConfig::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(1);
        }
    };
    let mut bot_cfg = match BotConfig::load(&bots_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bot config error: {e}");
            std::process::exit(1);
        }
    };
    if let Some(n) = bot_override {
        bot_cfg.enabled = n > 0;
        bot_cfg.count = n;
    }
    let names = BotSystem::load_names(&names_path);

    if serve {
        let bot_skins = load_bot_skins(&bots_skins_dir, &web_skins_dir);
        println!("[sim] loaded {} bot skins", bot_skins.len());
        let opts = ServerOptions {
            listen_addr,
            net_magic,
            debug_identity: debug_mode,
            checkpoint_path: cp_path,
            checkpoint_ticks: cp_ticks,
            max_ticks: None,
            bot_skins,
            node_name,
            standby,
            record_path,
            record_every,
            world_cfg_path: Some(cfg_path),
            bots_cfg_path: Some(bots_path),
            bots_names_path: Some(names_path),
            bots_skins_dir: Some(bots_skins_dir),
            web_skins_dir: Some(web_skins_dir),
            bot_override,
            stop: Arc::new(AtomicBool::new(false)),
        };
        if let Err(e) = run_server(cfg, bot_cfg, names, opts) {
            eprintln!("server error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if bench_bots {
        run_bench_bots(cfg, bot_cfg, names);
        return;
    }

    if bench {
        run_bench(cfg, bot_cfg, names);
        return;
    }

    let workers = cfg.workers.resolve();
    let mut world = World::new(cfg);
    let mut bots = BotSystem::new(bot_cfg, names);
    bots.spawn_initial(&mut world);

    if demo_ticks == 0 {
        println!(
            "AGAR2 V2 sim ready: world={} ({}x{}), tickRate={}, workers={}, food={}, virus={}, bots={}",
            world.cfg.name,
            world.cfg.width,
            world.cfg.height,
            world.cfg.tick_rate,
            workers,
            world.natural_food_count,
            world.virus_count,
            bots.bot_ids().len(),
        );
        return;
    }

    let start = Instant::now();
    for _ in 0..demo_ticks {
        bots.update(&mut world);
        world.step();
    }
    let elapsed = start.elapsed();
    let avg_ms = elapsed.as_secs_f64() * 1000.0 / (demo_ticks as f64);
    println!(
        "demo complete: ticks={}, elapsed={:.2}ms, avg={:.3}ms/tick, entities={}, food={}, virus={}, hash=0x{:016x}",
        demo_ticks,
        elapsed.as_secs_f64() * 1000.0,
        avg_ms,
        world.entities.len(),
        world.natural_food_count,
        world.virus_count,
        world.state_hash(),
    );
}

fn run_bench(cfg: WorldConfig, mut bot_cfg: BotConfig, names: Vec<String>) {
    bot_cfg.enabled = true;
    bot_cfg.count = 500;
    let ticks = 400usize;
    let mut world = World::new(cfg);
    let mut bots = BotSystem::new(bot_cfg, names);
    bots.spawn_initial(&mut world);

    let mut times_ms = Vec::with_capacity(ticks);
    let mut qbuf = Vec::new();
    let mut snap_bytes_total = 0usize;
    let mut snap_count = 0usize;
    let mut snap_time_ms = 0.0f64;
    let mut client_known: Vec<std::collections::HashMap<u64, (i32, i32, u64)>> =
        (0..100).map(|_| std::collections::HashMap::new()).collect();

    for t in 0..ticks {
        let t0 = Instant::now();
        bots.update(&mut world);
        world.step();
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        times_ms.push(dt_ms);

        // Encode 100 client delta snapshots every 2 ticks (20 Hz), matching server.rs world-quantized key
        if t % 2 == 0 {
            world.ensure_grid();
            let s0 = Instant::now();
            for (ci, &pid) in bots.bot_ids().iter().take(100).enumerate() {
                let known = &mut client_known[ci];
                let full = known.is_empty();
                let (vx, vy, scale, hw, hh) = world.player_view_bounds(pid);
                world.query_aabb(vx - hw, vy - hh, vx + hw, vy + hh, &mut qbuf);
                let mut vis = std::collections::HashSet::with_capacity(qbuf.len() + 8);
                let mut ents = Vec::with_capacity(qbuf.len().min(64));
                for &idx in &qbuf {
                    let e = &world.entities[idx];
                    if e.removed || !vis.insert(e.id) {
                        continue;
                    }
                    let wxq = (e.x / 4.0).round() as i32;
                    let wyq = (e.y / 4.0).round() as i32;
                    let mass10 = (e.mass * 10.0).round() as u64;
                    let prev = known.get(&e.id).copied();
                    let is_new = prev.is_none();
                    if !full && prev == Some((wxq, wyq, mass10)) {
                        continue;
                    }
                    known.insert(e.id, (wxq, wyq, mass10));
                    let (etype, is_mine, vsub) = match e.kind {
                        EntityKind::Player { owner, .. } => (0, owner == pid, VirusSubtype::Split),
                        EntityKind::Food { .. } => (1, false, VirusSubtype::Split),
                        EntityKind::Virus { subtype, .. } => (2, false, subtype),
                        EntityKind::Ejected => (3, false, VirusSubtype::Split),
                    };
                    ents.push(SnapEntity {
                        id: e.id,
                        entity_type: etype,
                        is_new,
                        is_mine,
                        owner_player_id: if etype == 0 && is_new { Some(pid) } else { None },
                        virus_subtype: vsub,
                        invulnerable: false,
                        dx: ((e.x - vx) / 4.0).round().clamp(-32768.0, 32767.0) as i16,
                        dy: ((e.y - vy) / 4.0).round().clamp(-32768.0, 32767.0) as i16,
                        mass10,
                    });
                }
                let removed: Vec<u64> = if full {
                    Vec::new()
                } else {
                    known.keys().copied().filter(|id| !vis.contains(id)).collect()
                };
                for rid in &removed {
                    known.remove(rid);
                }
                let snap = SnapshotMsg {
                    seq: t as u16,
                    flags: if full { SNAP_FLAG_FULL } else { 0 },
                    view_xq: (vx / 4.0).round().clamp(0.0, 65535.0) as u16,
                    view_yq: (vy / 4.0).round().clamp(0.0, 65535.0) as u16,
                    view_scale_q: (scale * 10000.0).round() as u16,
                    processed_input: 0,
                    entities: ents,
                    removed_ids: removed,
                };
                let (bytes, _) = encode_snapshot(&snap);
                snap_bytes_total += bytes.len();
                snap_count += 1;
            }
            snap_time_ms += s0.elapsed().as_secs_f64() * 1000.0;
        }
    }

    times_ms.sort_by(|a, b| a.total_cmp(b));
    let avg = times_ms.iter().sum::<f64>() / (times_ms.len() as f64);
    let p95 = times_ms[(times_ms.len() * 95) / 100];
    let p99 = times_ms[(times_ms.len() * 99) / 100];
    let max = *times_ms.last().unwrap_or(&0.0);
    let avg_snap_bytes = snap_bytes_total as f64 / (snap_count.max(1) as f64);
    let avg_snap_encode_ms = snap_time_ms / ((ticks / 2).max(1) as f64);

    println!(
        "BENCH 500-BOT (ticks={ticks}, entities={}, food={}, virus={}):",
        world.entities.len(),
        world.natural_food_count,
        world.virus_count
    );
    println!(
        "  sim tick: avg={avg:.3}ms, p95={p95:.3}ms, p99={p99:.3}ms, max={max:.3}ms (40TPS budget=25ms, target=8ms)"
    );
    println!(
        "  snapshots (100 clients @ 20Hz): avg_bytes={avg_snap_bytes:.1}B/snap, batch_encode={avg_snap_encode_ms:.3}ms/20Hz-tick"
    );
}

fn run_bench_bots(mut cfg: WorldConfig, mut bot_cfg: BotConfig, names: Vec<String>) {
    cfg.width = 100_000.0;
    cfg.height = 100_000.0;
    cfg.grid_cell_size = 1024.0;
    cfg.food_amount = 30_000;
    cfg.virus_amount = 400;
    cfg.virus_natural_max_amount = 600;
    cfg.virus_max_amount = 2_000;
    cfg.player_start_mass = 100.0;
    bot_cfg.enabled = true;
    bot_cfg.max_total_players = 0;

    let tiers = [500usize, 1000, 2000, 4000, 6000, 8000, 10_000];
    let ticks = 160usize;
    println!("BENCH-BOTS HUGE MAP (100000x100000, food=30000, virus=400, startMass=100, ticks={ticks}):");
    println!("  {:>6} | {:>8} | {:>8} | {:>8} | {:>8} | {:>8} | 40TPS", "bots", "entities", "avg_ms", "p95_ms", "p99_ms", "max_ms");
    for n in tiers {
        let mut bc = bot_cfg.clone();
        bc.count = n;
        let mut world = World::new(cfg.clone());
        let mut bots = BotSystem::new(bc, names.clone());
        bots.spawn_initial(&mut world);

        let mut times_ms = Vec::with_capacity(ticks);
        for _ in 0..ticks {
            let t0 = Instant::now();
            bots.update(&mut world);
            world.step();
            times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        times_ms.sort_by(|a, b| a.total_cmp(b));
        let avg = times_ms.iter().sum::<f64>() / (times_ms.len() as f64);
        let p95 = times_ms[(times_ms.len() * 95) / 100];
        let p99 = times_ms[(times_ms.len() * 99) / 100];
        let max = *times_ms.last().unwrap_or(&0.0);
        let status = if avg <= 25.0 { "OK" } else { "OVER" };
        println!(
            "  {:>6} | {:>8} | {:>8.3} | {:>8.3} | {:>8.3} | {:>8.3} | {}",
            n,
            world.entities.len(),
            avg,
            p95,
            p99,
            max,
            status
        );
        if avg > 50.0 {
            break;
        }
    }
}
