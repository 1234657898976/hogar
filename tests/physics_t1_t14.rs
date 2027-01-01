use agar2_v2_sim::bots::BotSystem;
use agar2_v2_sim::config::{mass_to_radius, radius_to_mass, BotConfig, WorldConfig};
use agar2_v2_sim::world::{EntityKind, VirusSubtype, World};
use std::path::Path;

fn load_base_cfg() -> WorldConfig {
    let mut cfg = WorldConfig::load(Path::new("data/world.json")).expect("load data/world.json");
    // Keep tests deterministic and isolated unless overridden
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    cfg.player_decay_rate = 0.0;
    cfg
}

#[test]
fn t01_eat_food_mass_conservation() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 100.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    let fid = w.spawn_food_at(5000.0, 5000.0, 2.0, true);
    w.step();
    assert!(!w.entities.iter().any(|e| e.id == fid));
    assert!((w.player_total_mass(p) - 102.0).abs() < 1e-6);
}

#[test]
fn t02_eat_ejected_mass_conservation() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 100.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    let eid = w.spawn_ejected_at(5000.0, 5000.0, 13.0);
    w.step();
    assert!(!w.entities.iter().any(|e| e.id == eid));
    assert!((w.player_total_mass(p) - 113.0).abs() < 1e-6);
}

#[test]
fn t03_eat_ratio_below_115_no_eat() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p1 = w.add_player("H", false);
    let p2 = w.add_player("P", false);
    // r=114 vs r=100 => ratio 1.14 < 1.15
    w.spawn_player_cell_at(p1, 5000.0, 5000.0, radius_to_mass(114.0), 0.0);
    w.spawn_player_cell_at(p2, 5000.0, 5000.0, radius_to_mass(100.0), 0.0);
    w.set_player_input(p1, 5000.0, 5000.0);
    w.set_player_input(p2, 5000.0, 5000.0);
    w.step();
    assert_eq!(w.player_cell_count(p1), 1);
    assert_eq!(w.player_cell_count(p2), 1);
}

#[test]
fn t04_eat_ratio_at_115_eats() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p1 = w.add_player("H", false);
    let p2 = w.add_player("P", false);
    let m1 = radius_to_mass(115.0);
    let m2 = radius_to_mass(100.0);
    // r=115 vs r=100 => ratio 1.15 >= 1.15, dist=0 < 115 - 100/3
    w.spawn_player_cell_at(p1, 5000.0, 5000.0, m1, 0.0);
    w.spawn_player_cell_at(p2, 5000.0, 5000.0, m2, 0.0);
    w.set_player_input(p1, 5000.0, 5000.0);
    w.set_player_input(p2, 5000.0, 5000.0);
    w.step();
    assert_eq!(w.player_cell_count(p1), 1);
    assert_eq!(w.player_cell_count(p2), 0);
    assert!((w.player_total_mass(p1) - (m1 + m2)).abs() < 1e-6);
}

#[test]
fn t05_simultaneous_competition_deterministic() {
    let cfg = load_base_cfg();
    let run = || {
        let mut w = World::new_empty(cfg.clone());
        let p1 = w.add_player("A", false);
        let p2 = w.add_player("B", false);
        w.spawn_player_cell_at(p1, 5000.0, 5000.0, 100.0, 0.0);
        w.spawn_player_cell_at(p2, 5000.0, 5000.0, 100.0, 0.0);
        w.set_player_input(p1, 5000.0, 5000.0);
        w.set_player_input(p2, 5000.0, 5000.0);
        w.spawn_food_at(5000.0, 5000.0, 5.0, true);
        w.step();
        (w.player_total_mass(p1), w.player_total_mass(p2))
    };
    let (a1, b1) = run();
    let (a2, b2) = run();
    assert_eq!(a1, a2);
    assert_eq!(b1, b2);
    assert!((a1 + b1 - 205.0).abs() < 1e-6);
    assert!((a1 - 105.0).abs() < 1e-6 || (b1 - 105.0).abs() < 1e-6);
}

#[test]
fn t06_eject_cost_loss_and_cooldown() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 200.0, 0.0);
    w.set_player_input(p, 6000.0, 5000.0);
    w.request_eject(p);
    w.step(); // tick 1 at 0.025s -> ejects
    w.request_eject(p);
    w.step(); // tick 2 at 0.050s -> dt=0.025 < cooldown 0.04s -> blocked
    let ejected_count = w
        .entities
        .iter()
        .filter(|e| matches!(e.kind, EntityKind::Ejected))
        .count();
    assert_eq!(ejected_count, 1);
    assert!((w.player_total_mass(p) - 182.0).abs() < 1e-6);
}

#[test]
fn t07_split_mass_conservation_and_40tps_vs_25tps_range() {
    let run_with_rate = |rate: u32| -> (f64, f64) {
        let mut cfg = load_base_cfg();
        cfg.tick_rate = rate;
        let mut w = World::new_empty(cfg);
        let p = w.add_player("A", false);
        w.spawn_player_cell_at(p, 5000.0, 5000.0, 200.0, 0.0);
        w.set_player_input(p, 20000.0, 5000.0);
        w.request_split(p);
        w.step(); // trigger split (direction +x)
        let total_mass = w.player_total_mass(p);
        assert_eq!(w.player_cell_count(p), 2);
        let child_id = w
            .entities
            .iter()
            .filter(|e| matches!(e.kind, EntityKind::Player { owner, .. } if owner == p))
            .map(|e| e.id)
            .max()
            .unwrap();
        // Let boost + steering travel for 1.0 real second toward +x
        for _ in 0..rate {
            w.step();
        }
        let end_x = w.entities.iter().find(|e| e.id == child_id).unwrap().x;
        (total_mass, end_x - 5000.0)
    };
    let (m40, d40) = run_with_rate(40);
    let (m25, d25) = run_with_rate(25);
    assert!((m40 - 200.0).abs() < 1e-6);
    assert!((m25 - 200.0).abs() < 1e-6);
    let rel_diff = (d40 - d25).abs() / d25.max(1.0);
    assert!(rel_diff < 0.02, "d40={d40}, d25={d25}, rel_diff={rel_diff}");
}

#[test]
fn t08_rigid_collision_and_recombine() {
    let mut cfg = load_base_cfg();
    cfg.player_recombine_sec = 30.0;
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    let c1 = w.spawn_player_cell_at(p, 5000.0, 5000.0, 100.0, 0.0);
    let c2 = w.spawn_player_cell_at(p, 5050.0, 5000.0, 100.0, 0.0);
    w.set_player_input(p, 5025.0, 5000.0);
    // Advance past 0.52s newborn grace (25 ticks @ 40 TPS = 0.625s)
    for _ in 0..25 {
        w.step();
    }
    assert_eq!(w.player_cell_count(p), 2);
    let e1 = w.entities.iter().find(|e| e.id == c1).unwrap();
    let e2 = w.entities.iter().find(|e| e.id == c2).unwrap();
    let d = ((e2.x - e1.x).powi(2) + (e2.y - e1.y).powi(2)).sqrt();
    assert!(d >= e1.radius + e2.radius - 2.0, "should push apart, d={d}");

    // Switch recombine_sec to 0 and let them merge
    w.cfg.player_recombine_sec = 0.0;
    for _ in 0..10 {
        w.step();
    }
    assert_eq!(w.player_cell_count(p), 1);
    assert!((w.player_total_mass(p) - 200.0).abs() < 1e-6);
}

#[test]
fn t09_green_virus_pop_and_feed_shoot() {
    let mut cfg = load_base_cfg();
    cfg.virus_max_mass = 102.0;
    cfg.virus_min_mass = 100.0;
    let mut w = World::new_empty(cfg);

    // Part 1: pop
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 500.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    w.spawn_virus_at(5000.0, 5000.0, 100.0, VirusSubtype::Split);
    w.step();
    assert!(w.player_cell_count(p) > 1);
    assert!(w.player_cell_count(p) <= w.cfg.virus_max_cells);
    assert!((w.player_total_mass(p) - 600.0).abs() < 1e-6);

    // Part 2: feed to shoot same-type green virus
    let vid = w.spawn_virus_at(8000.0, 8000.0, 100.0, VirusSubtype::Split);
    let eid = w.spawn_ejected_at(8000.0, 8000.0, 13.0);
    w.entities.iter_mut().find(|e| e.id == eid).unwrap().set_boost(100.0, 0.0);
    w.step();
    let green_viruses: Vec<_> = w
        .entities
        .iter()
        .filter(|e| matches!(e.kind, EntityKind::Virus { subtype: VirusSubtype::Split, .. }))
        .collect();
    assert_eq!(green_viruses.len(), 2);
    let original = green_viruses.iter().find(|e| e.id == vid).unwrap();
    assert!((original.mass - 100.0).abs() < 1e-6);
}

#[test]
fn t10_blue_virus_pops_player_and_eject_pushes_without_multiplying() {
    let mut cfg = load_base_cfg();
    cfg.virus_max_mass = 102.0;
    cfg.virus_min_mass = 100.0;
    let mut w = World::new_empty(cfg);
    // Big player eating blue virus MUST pop/split
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 500.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    w.spawn_virus_at(5000.0, 5000.0, 100.0, VirusSubtype::Push);
    w.step();
    assert!(w.player_cell_count(p) > 1, "big player eating blue virus should pop");

    // Small player near blue virus is NOT pushed away
    let p_small = w.add_player("Small", false);
    let sid = w.spawn_player_cell_at(p_small, 2000.0, 2000.0, 100.0, 0.0);
    w.set_player_input(p_small, 2000.0, 2000.0);
    w.spawn_virus_at(2050.0, 2000.0, 100.0, VirusSubtype::Push);
    w.step();
    let sx = w.entities.iter().find(|e| e.id == sid).unwrap().x;
    assert!((sx - 2000.0).abs() < 1e-6, "small player should not be pushed by blue virus, sx={sx}");

    // Feeding W into blue virus pushes it along eject angle WITHOUT multiplying
    let eid = w.spawn_ejected_at(8000.0, 8000.0, 13.0);
    let vid2 = w.spawn_virus_at(8000.0, 8000.0, 100.0, VirusSubtype::Push);
    w.entities.iter_mut().find(|e| e.id == eid).unwrap().set_boost(100.0, 0.0);
    w.step();
    w.step();
    let blue_viruses: Vec<_> = w
        .entities
        .iter()
        .filter(|e| matches!(e.kind, EntityKind::Virus { subtype: VirusSubtype::Push, .. }))
        .collect();
    assert_eq!(blue_viruses.len(), 2, "blue virus must not multiply when fed");
    let pushed = blue_viruses.iter().find(|e| e.id == vid2).unwrap();
    assert!(pushed.x > 8000.0, "blue virus should be pushed right, x={}", pushed.x);
    assert!((pushed.mass - 100.0).abs() < 1e-6, "blue virus mass should stay at virus_min_mass");
}

#[test]
fn t11_purple_feeder_extra_food_quota_isolation() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 10;
    cfg.feeder_min_mass = 222.0;
    cfg.feeder_spawn_interval_sec = 0.05;
    cfg.feeder_spawn_amount = 2;
    let mut w = World::new(cfg);
    assert_eq!(w.natural_food_count, 10);

    let vid = w.spawn_virus_at(10000.0, 10000.0, 260.0, VirusSubtype::Feeder);
    // Step enough for feeder to emit extra food
    for _ in 0..5 {
        w.step();
    }
    let extra_ids: Vec<_> = w
        .entities
        .iter()
        .filter(|e| matches!(e.kind, EntityKind::Food { extra: true }))
        .map(|e| e.id)
        .collect();
    assert!(!extra_ids.is_empty(), "feeder should emit extra food");
    assert_eq!(w.natural_food_count, 10);

    // Move a player over the extra food to eat it; natural_food_count must remain 10
    let (fx, fy) = {
        let f = w.entities.iter().find(|e| e.id == extra_ids[0]).unwrap();
        (f.x, f.y)
    };
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, fx, fy, 100.0, 0.0);
    w.set_player_input(p, fx, fy);
    w.step();
    assert_eq!(w.natural_food_count, 10);
    let _ = vid;
}

#[test]
fn t12_decay_one_second_parity() {
    let mut cfg = load_base_cfg();
    cfg.player_decay_rate = 0.005;
    cfg.player_decay_cap = 0.0;
    cfg.tick_rate = 40;
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 1000.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    for _ in 0..40 {
        w.step();
    }
    let m = w.player_total_mass(p);
    assert!((m - 995.0).abs() < 0.01, "expected ~995.0, got {m}");
}

#[test]
fn t13_player_bot_grow_disabled() {
    let mut cfg = load_base_cfg();
    cfg.player_bot_grow = false;
    let mut w = World::new_empty(cfg);
    let big = w.add_player("Big", false);
    let tiny = w.add_player("Tiny", false);
    let big_mass = radius_to_mass(260.0);
    let tiny_mass = radius_to_mass(40.0);
    w.spawn_player_cell_at(big, 5000.0, 5000.0, big_mass, 0.0);
    w.spawn_player_cell_at(tiny, 5000.0, 5000.0, tiny_mass, 0.0);
    w.set_player_input(big, 5000.0, 5000.0);
    w.set_player_input(tiny, 5000.0, 5000.0);
    w.step();
    assert_eq!(w.player_cell_count(tiny), 0);
    assert!((w.player_total_mass(big) - big_mass).abs() < 1e-6);
}

#[test]
fn t14_rollback_invulnerability_window() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let big = w.add_player("Big", false);
    let rec = w.add_player("Recovered", false);
    w.spawn_player_cell_at(big, 5000.0, 5000.0, 500.0, 0.0);
    w.spawn_player_cell_at(rec, 5000.0, 5000.0, 100.0, 2.0);
    w.set_player_input(big, 5000.0, 5000.0);
    w.set_player_input(rec, 5000.0, 5000.0);

    // Within 1.0s (40 ticks @ 40 TPS) -> still invulnerable
    for _ in 0..40 {
        w.step();
    }
    assert_eq!(w.player_cell_count(rec), 1);

    // After 2.0s total (45 more ticks) -> vulnerable and eaten
    for _ in 0..45 {
        w.step();
    }
    assert_eq!(w.player_cell_count(rec), 0);
}

#[test]
fn t15_deterministic_seed_reproducibility() {
    let make = || {
        let mut cfg = load_base_cfg();
        cfg.food_amount = 200;
        cfg.virus_amount = 20;
        cfg.seed = 424242;
        let mut w = World::new(cfg);
        for _ in 0..10 {
            w.step();
        }
        w.state_hash()
    };
    assert_eq!(make(), make());
}

#[test]
fn t16_safe_spawn_and_near_target() {
    let cfg = load_base_cfg();
    let mut w = World::new_empty(cfg);
    let p1 = w.add_player("A", false);
    w.spawn_player_cell_at(p1, 5000.0, 5000.0, 2500.0, 0.0);
    let p2 = w.add_player("B", false);
    let cid = w.spawn_player(p2, Some((5000.0, 5000.0)), Some(100.0)).unwrap();
    let c2 = w.entities.iter().find(|e| e.id == cid).unwrap();
    let dx = c2.x - 5000.0;
    let dy = c2.y - 5000.0;
    assert!(dx.abs() <= 1000.0 && dy.abs() <= 1000.0);
    let dist = (dx * dx + dy * dy).sqrt();
    assert!(dist >= mass_to_radius(2500.0) + mass_to_radius(100.0) - 1e-6);
}

#[test]
fn t17_disconnect_timeout_removes_cells() {
    let mut cfg = load_base_cfg();
    cfg.player_disconnect_sec = 0.5;
    let mut w = World::new_empty(cfg);
    let p = w.add_player("A", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 200.0, 0.0);
    let token = w.players[&p].reconnect_token;
    w.mark_disconnected(p);
    for _ in 0..10 {
        w.step(); // 0.25s < 0.5s
    }
    assert_eq!(w.player_cell_count(p), 1);
    assert_eq!(w.reconnect_with_token(token), Some(p));
    w.mark_disconnected(p);
    for _ in 0..25 {
        w.step(); // 0.625s >= 0.5s
    }
    assert_eq!(w.player_cell_count(p), 0);
}

#[test]
fn t18_bots_forage_and_respawn() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 50;
    let mut w = World::new(cfg);
    let bcfg = BotConfig {
        enabled: true,
        count: 2,
        max_total_players: 0,
        decision_interval_sec: 0.1,
        respawn_delay_sec: 0.25,
        vision_radius: 2000.0,
        fear_radius: 600.0,
        hunt_radius: 500.0,
        split_ratio: 1.4,
        skin_chance: 0.0,
    };
    let mut bots = BotSystem::new(bcfg, vec!["測試BOT".into()]);
    bots.spawn_initial(&mut w);
    let b0 = bots.bot_ids()[0];
    assert_eq!(w.player_cell_count(b0), 1);
    // Kill bot 0 manually
    for e in &mut w.entities {
        if matches!(e.kind, EntityKind::Player { owner, .. } if owner == b0) {
            e.removed = true;
        }
    }
    w.step();
    assert_eq!(w.player_cell_count(b0), 0);
    for _ in 0..20 {
        bots.update(&mut w);
        w.step();
    }
    assert_eq!(w.player_cell_count(b0), 1);
}

#[test]
fn t19_config_rejects_missing_or_invalid_fields() {
    let err = WorldConfig::parse_json(r#"{"name":"x"}"#).unwrap_err();
    assert!(err.contains("missing or invalid"), "unexpected err: {err}");

    let raw = std::fs::read_to_string("data/world.json").unwrap();
    let bad = raw.replace(r#""eatRatio": 1.15"#, r#""eatRatio": 0.9"#);
    let err2 = WorldConfig::parse_json(&bad).unwrap_err();
    assert!(err2.contains("eatRatio"), "unexpected err2: {err2}");
}

#[test]
fn t20_player_spawned_after_food_eats_food() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    let mut w = World::new_empty(cfg);
    // Food MUST be spawned BEFORE player so food index < player index
    let fid = w.spawn_food_at(5000.0, 5000.0, 3.0, false);
    let p = w.add_player("LatePlayer", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 100.0, 0.0);
    w.set_player_input(p, 5000.0, 5000.0);
    w.step();
    assert!(w.entities.iter().all(|e| e.id != fid), "food should be eaten and removed");
    assert!((w.player_total_mass(p) - 103.0).abs() < 1e-6);
}

#[test]
fn t21_all_viruses_no_pop_at_virus_max_cells() {
    let mut cfg = load_base_cfg();
    cfg.virus_max_cells = 2;
    cfg.player_max_cells = 10;
    let mut w = World::new_empty(cfg);
    let p = w.add_player("Capped", false);
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 500.0, 0.0);
    w.spawn_player_cell_at(p, 8000.0, 8000.0, 500.0, 0.0);
    assert_eq!(w.player_cell_count(p), 2);
    for (i, sub) in [VirusSubtype::Split, VirusSubtype::Push, VirusSubtype::Feeder]
        .into_iter()
        .enumerate()
    {
        w.spawn_virus_at(5000.0 + (i as f64) * 5.0, 5000.0, 100.0, sub);
        w.step();
        assert_eq!(w.player_cell_count(p), 2, "virus {sub:?} must not split player at virus_max_cells");
    }
}

#[test]
fn t22_bots_continuously_move_and_eat_food() {
    let mut cfg = load_base_cfg();
    cfg.width = 4000.0;
    cfg.height = 4000.0;
    cfg.food_amount = 200;
    cfg.virus_amount = 0;
    cfg.player_start_mass = 200.0;
    let mut w = World::new(cfg);
    let bcfg = BotConfig {
        enabled: true,
        count: 3,
        max_total_players: 0,
        decision_interval_sec: 0.08,
        respawn_delay_sec: 1.0,
        vision_radius: 2000.0,
        fear_radius: 600.0,
        hunt_radius: 500.0,
        split_ratio: 1.4,
        skin_chance: 0.0,
    };
    let mut bots = BotSystem::new(bcfg, vec!["VecBot".into()]);
    bots.spawn_initial(&mut w);
    let b0 = bots.bot_ids()[0];
    let start_pos = w
        .entities
        .iter()
        .find(|e| matches!(e.kind, EntityKind::Player { owner, .. } if owner == b0))
        .map(|e| (e.x, e.y))
        .unwrap();
    for _ in 0..80 {
        bots.update(&mut w);
        w.step();
    }
    let end_pos = w
        .entities
        .iter()
        .find(|e| matches!(e.kind, EntityKind::Player { owner, .. } if owner == b0))
        .map(|e| (e.x, e.y))
        .unwrap();
    let moved = ((end_pos.0 - start_pos.0).powi(2) + (end_pos.1 - start_pos.1).powi(2)).sqrt();
    assert!(moved > 50.0, "bot should continuously move, moved={moved}");
}

#[test]
fn t23_bot_splits_to_hunt_prey() {
    let mut cfg = load_base_cfg();
    cfg.width = 4000.0;
    cfg.height = 4000.0;
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    let mut w = World::new_empty(cfg);
    let bcfg = BotConfig {
        enabled: true,
        count: 1,
        max_total_players: 0,
        decision_interval_sec: 0.16,
        respawn_delay_sec: 1.0,
        vision_radius: 2000.0,
        fear_radius: 600.0,
        hunt_radius: 500.0,
        split_ratio: 1.4,
        skin_chance: 0.0,
    };
    let mut bots = BotSystem::new(bcfg, vec!["Hunter".into()]);
    let hunter = w.add_player("Hunter", true);
    w.spawn_player_cell_at(hunter, 2000.0, 2000.0, 1600.0, 0.0);
    // Register bot id directly via spawn_initial would spawn extra; place prey right in split window
    let prey = w.add_player("Prey", false);
    w.spawn_player_cell_at(prey, 2600.0, 2000.0, 400.0, 0.0);
    // Use spawn_initial helper with count=1 and relocate its cell
    bots.spawn_initial(&mut w);
    let b0 = bots.bot_ids()[0];
    let b0_idx = w.players[&b0].cell_indices[0];
    w.entities[b0_idx].x = 2000.0;
    w.entities[b0_idx].y = 2000.0;
    w.entities[b0_idx].set_mass(1600.0);
    // Remove unused manual hunter so only b0 hunts prey
    let h_idx = w.players[&hunter].cell_indices[0];
    w.entities[h_idx].removed = true;
    w.step();

    for _ in 0..10 {
        bots.update(&mut w);
        w.step();
        if w.player_cell_count(b0) >= 2 {
            break;
        }
    }
    assert!(w.player_cell_count(b0) >= 2, "bot should split to hunt prey within split range");
}

#[test]
fn t24_square_view_bounds() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    let mut w = World::new_empty(cfg);
    let p = w.add_player("SquareView", false);

    // Dead / spectating player
    let (_, _, _, hw0, hh0) = w.player_view_bounds(p);
    assert!((hw0 - hh0).abs() < 1e-9, "dead/spectate view must be square: {hw0} vs {hh0}");

    // Small, medium, and huge alive player
    w.spawn_player_cell_at(p, 5000.0, 5000.0, 100.0, 0.0);
    for mass in [100.0, 900.0, 25000.0] {
        let idx = w.players[&p].cell_indices[0];
        w.entities[idx].set_mass(mass);
        let (_, _, _, hw, hh) = w.player_view_bounds(p);
        assert!(
            (hw - hh).abs() < 1e-9,
            "mass={mass} view must be square: half_w={hw} half_h={hh}"
        );
    }
}

#[test]
fn t25_purple_feeder_base_emits_and_enlarged_shrinks_faster_when_bigger() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 10;
    cfg.virus_amount = 0;
    cfg.feeder_min_mass = 222.0;
    cfg.feeder_spawn_interval_sec = 1.0;
    cfg.feeder_spawn_amount = 2;
    let mut w = World::new(cfg);

    // 1. Base-size feeder emits extra food within 1.2s while staying at 222.0
    let base_vid = w.spawn_virus_at(5000.0, 5000.0, 222.0, VirusSubtype::Feeder);
    for _ in 0..48 {
        w.step();
    }
    let base_mass = w.entities.iter().find(|e| e.id == base_vid).unwrap().mass;
    assert!((base_mass - 222.0).abs() < 1e-6, "base feeder must stay at min mass, got {base_mass}");
    assert!(w.extra_food_count > 0, "base feeder should emit extra food periodically");
    assert_eq!(w.natural_food_count, 10, "natural_food_count must remain isolated");

    // 2. Enlarged vs huge feeder: both emit & shrink, and bigger shrinks strictly faster
    let med_vid = w.spawn_virus_at(10000.0, 10000.0, 500.0, VirusSubtype::Feeder);
    let big_vid = w.spawn_virus_at(15000.0, 15000.0, 5000.0, VirusSubtype::Feeder);
    let extra_before = w.extra_food_count;
    for _ in 0..20 {
        w.step();
    }
    let med_mass = w.entities.iter().find(|e| e.id == med_vid).unwrap().mass;
    let big_mass = w.entities.iter().find(|e| e.id == big_vid).unwrap().mass;
    let med_loss = 500.0 - med_mass;
    let big_loss = 5000.0 - big_mass;
    assert!(w.extra_food_count > extra_before, "enlarged feeders should emit extra food");
    assert!(med_loss > 0.0, "500-mass feeder should shrink, loss={med_loss}");
    assert!(
        big_loss > med_loss,
        "5000-mass feeder must shrink faster than 500-mass feeder: big_loss={big_loss} vs med_loss={med_loss}"
    );
}

#[test]
fn t26_purple_feeder_eats_covered_food_without_reeating_emitted() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    cfg.feeder_min_mass = 222.0;
    cfg.feeder_spawn_interval_sec = 0.08;
    cfg.feeder_spawn_amount = 2;
    let mut w = World::new_empty(cfg);

    let vid = w.spawn_virus_at(5000.0, 5000.0, 500.0, VirusSubtype::Feeder);
    // Place ground food right inside the feeder's radius
    let covered_fid = w.spawn_food_at(5020.0, 5000.0, 3.0, false);
    w.step();
    assert!(
        w.entities.iter().all(|e| e.id != covered_fid),
        "purple feeder must eat ground food covered inside its radius"
    );

    // Step until it emits extra food; emitted food must survive outside its radius
    for _ in 0..4 {
        w.step();
    }
    let v = w.entities.iter().find(|e| e.id == vid).unwrap();
    let vr = v.radius;
    let extra_food: Vec<_> = w
        .entities
        .iter()
        .filter(|e| matches!(e.kind, EntityKind::Food { extra: true }))
        .collect();
    assert!(!extra_food.is_empty(), "emitted extra food should survive outside feeder");
    for f in extra_food {
        let d = ((f.x - v.x).powi(2) + (f.y - v.y).powi(2)).sqrt();
        assert!(d > vr, "emitted food must spawn outside feeder radius: d={d} vr={vr}");
    }
}

#[test]
fn t27_auto_split_targets_mouse_direction() {
    let cases = [(1000.0, 1000.0), (-1000.0, -500.0)];
    for (dir_x, dir_y) in cases {
        let mut cfg = load_base_cfg();
        cfg.food_amount = 0;
        cfg.virus_amount = 0;
        cfg.player_max_mass = 2000.0;
        cfg.player_max_cells = 16;
        let mut w = World::new_empty(cfg);
        let pid = w.add_player("AutoSplit", false);
        let cx = 5000.0;
        let cy = 5000.0;
        w.spawn_player_cell_at(pid, cx, cy, 2500.0, 0.0);
        w.set_player_input(pid, cx + dir_x, cy + dir_y);

        w.step();

        let cells: Vec<_> = w
            .entities
            .iter()
            .filter(|e| !e.removed && matches!(e.kind, EntityKind::Player { owner, .. } if owner == pid))
            .collect();
        assert_eq!(cells.len(), 2, "oversized cell must auto-split into 2 cells");
        let child = cells
            .iter()
            .find(|e| e.boost_dist > 0.0)
            .expect("auto-split child must have forward boost");
        let mag_dir = (dir_x * dir_x + dir_y * dir_y).sqrt();
        let mag_b = (child.boost_dx * child.boost_dx + child.boost_dy * child.boost_dy).sqrt();
        let cos_sim = (dir_x * child.boost_dx + dir_y * child.boost_dy) / (mag_dir * mag_b);
        assert!(
            cos_sim > 0.99,
            "auto-split must aim toward mouse ({dir_x},{dir_y}), got boost=({},{}) cos={cos_sim}",
            child.boost_dx,
            child.boost_dy
        );
    }
}

#[test]
fn t28_dynamic_bot_cap_scales_with_humans() {
    let mut cfg = load_base_cfg();
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    cfg.max_players = 25;
    let mut bot_cfg = BotConfig::load(Path::new("data/bots/behavior.json")).unwrap();
    bot_cfg.enabled = true;
    bot_cfg.count = 10;
    bot_cfg.max_total_players = 10;

    let mut w = World::new_empty(cfg);
    let mut bots = BotSystem::new(bot_cfg, Vec::new());
    bots.spawn_initial(&mut w);
    assert_eq!(bots.bot_ids().len(), 10, "0 humans -> 10 bots");

    // Add 4 humans -> bots shrink to 6
    let mut humans = Vec::new();
    for i in 0..4 {
        let p = w.add_player(format!("H{i}"), false);
        w.spawn_player(p, None, Some(100.0));
        humans.push(p);
    }
    let (s, r) = bots.reconcile_population(&mut w, humans.len());
    assert!(s.is_empty());
    assert_eq!(r.len(), 4);
    assert_eq!(bots.bot_ids().len(), 6, "4 humans -> 6 bots");
    assert_eq!(w.players.len(), 10, "humans + bots must equal maxTotalPlayers");

    // Add 6 more humans (total 10) -> bots shrink to 0
    for i in 4..10 {
        let p = w.add_player(format!("H{i}"), false);
        w.spawn_player(p, None, Some(100.0));
        humans.push(p);
    }
    bots.reconcile_population(&mut w, humans.len());
    assert_eq!(bots.bot_ids().len(), 0, "10 humans -> 0 bots");

    // Humans can still grow past maxTotalPlayers up to maxPlayers
    for i in 10..15 {
        let p = w.add_player(format!("H{i}"), false);
        w.spawn_player(p, None, Some(100.0));
        humans.push(p);
    }
    bots.reconcile_population(&mut w, humans.len());
    assert_eq!(bots.bot_ids().len(), 0, "15 humans -> 0 bots (never negative)");

    // Drop back to 7 humans -> bots grow back to 3
    for p in humans.drain(7..) {
        w.remove_player(p);
    }
    let (s2, r2) = bots.reconcile_population(&mut w, humans.len());
    assert_eq!(s2.len(), 3);
    assert!(r2.is_empty());
    assert_eq!(bots.bot_ids().len(), 3, "7 humans -> 3 bots");
    assert_eq!(w.players.len(), 10);
}

#[test]
fn t29_safe_spawn_avoids_giant_cells_and_viruses() {
    let mut cfg = load_base_cfg();
    cfg.width = 6000.0;
    cfg.height = 6000.0;
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    cfg.player_start_mass = 100.0; // r = 100
    let mut w = World::new_empty(cfg);

    // Fill 3 of 4 quadrants with giant players (r = 1200) and a virus
    let g1 = w.add_player("Giant1", false);
    w.spawn_player_cell_at(g1, 1500.0, 1500.0, 14400.0, 0.0);
    let g2 = w.add_player("Giant2", false);
    w.spawn_player_cell_at(g2, 4500.0, 1500.0, 14400.0, 0.0);
    let g3 = w.add_player("Giant3", false);
    w.spawn_player_cell_at(g3, 1500.0, 4500.0, 14400.0, 0.0);
    w.spawn_virus_at(4500.0, 4500.0, 100.0, VirusSubtype::Split);
    w.rebuild_grid();

    let spawn_r = 100.0;
    for i in 0..20 {
        let (x, y) = w.find_safe_spawn(spawn_r, None);
        for e in &w.entities {
            if e.removed {
                continue;
            }
            let d = ((e.x - x).powi(2) + (e.y - y).powi(2)).sqrt();
            assert!(
                d >= e.radius + spawn_r - 1e-6,
                "spawn {i} at ({x:.1},{y:.1}) overlapped entity id={} at ({:.1},{:.1}) r={:.1} d={d:.1}",
                e.id, e.x, e.y, e.radius
            );
        }
    }
}

#[test]
fn t30_near_target_spawns_around_giant_partner_not_top_left() {
    let mut cfg = load_base_cfg();
    cfg.width = 60000.0;
    cfg.height = 60000.0;
    cfg.food_amount = 0;
    cfg.virus_amount = 0;
    let mut w = World::new_empty(cfg);

    // Place a giant partner (mass=22500 -> r=1500) far from top-left
    let partner = w.add_player("Partner", false);
    w.spawn_player_cell_at(partner, 40000.0, 40000.0, 22500.0, 0.0);
    w.rebuild_grid();

    let spawn_r = 300.0;
    for i in 0..20 {
        let (x, y) = w.find_safe_spawn(spawn_r, Some((40000.0, 40000.0)));
        let dx = x - 40000.0;
        let dy = y - 40000.0;
        let dist = (dx * dx + dy * dy).sqrt();
        assert!(
            dist >= 1500.0 + spawn_r + 80.0 - 1e-6,
            "spawn {i} at ({x:.1},{y:.1}) too close to giant partner (dist={dist:.1})"
        );
        assert!(
            dist <= 4500.0,
            "spawn {i} at ({x:.1},{y:.1}) jumped far from partner (dist={dist:.1})"
        );
    }
}

#[test]
fn t31_map_occupancy_and_world_reset_preserves_humans() {
    let mut cfg = load_base_cfg();
    cfg.width = 10000.0;
    cfg.height = 10000.0;
    cfg.food_amount = 50;
    cfg.virus_amount = 5;
    let mut w = World::new(cfg);

    let human = w.add_player("Human", false);
    let _bot = w.add_player("BotA", true);
    w.spawn_player_cell_at(human, 5000.0, 5000.0, 10000.0, 0.0); // r = 1000 -> area = pi * 1e6
    let occ = w.player_area_ratio();
    let expected = (std::f64::consts::PI * 1_000_000.0) / 100_000_000.0;
    assert!((occ - expected).abs() < 1e-6, "occ={occ} expected={expected}");
    assert!(
        (w.max_player_area_ratio() - expected).abs() < 1e-6,
        "max single-player ratio matches single owner"
    );
    assert!(w.can_safely_spawn(300.0), "open map allows spawning");

    // Blanket the entire 10000x10000 map with giant cell (r = 8000)
    w.spawn_player_cell_at(human, 5000.0, 5000.0, 640_000.0, 0.0);
    assert!(!w.can_safely_spawn(300.0), "completely covered map blocks spawning");

    w.reset_world(9999);
    assert!(w.players.contains_key(&human), "human player record preserved");
    assert_eq!(w.players.len(), 1, "bot records cleared on reset");
    assert_eq!(w.player_cell_count(human), 0, "human cells cleared");
    assert_eq!(w.natural_food_count, 50, "food respawned");
    assert_eq!(w.virus_count, 5, "viruses respawned");
    assert!((w.player_area_ratio() - 0.0).abs() < 1e-9, "occupancy reset to 0");
    assert!((w.max_player_area_ratio() - 0.0).abs() < 1e-9, "max player occ reset to 0");
    assert!(w.can_safely_spawn(300.0), "reset map allows spawning again");
}

#[test]
fn t32_reset_world_with_new_config_reloads_params() {
    let mut cfg = load_base_cfg();
    cfg.width = 10000.0;
    cfg.height = 10000.0;
    cfg.food_amount = 20;
    cfg.virus_amount = 2;
    let mut w = World::new(cfg.clone());
    let human = w.add_player("Human", false);
    w.spawn_player_cell_at(human, 5000.0, 5000.0, 1000.0, 0.0);

    let mut new_cfg = cfg;
    new_cfg.width = 15000.0;
    new_cfg.height = 12000.0;
    new_cfg.food_amount = 45;
    new_cfg.virus_amount = 6;
    let dims_changed = w.reset_world_with_config(Some(new_cfg), 12345);
    assert!(dims_changed, "dimensions changed should return true");
    assert!(w.players.contains_key(&human), "human preserved across config reload");
    assert_eq!(w.player_cell_count(human), 0, "cells cleared");
    assert!((w.cfg.width - 15000.0).abs() < 1e-6);
    assert!((w.cfg.height - 12000.0).abs() < 1e-6);
    assert_eq!(w.natural_food_count, 45);
    assert_eq!(w.virus_count, 6);

    let same_dims = w.reset_world_with_config(None, 67890);
    assert!(!same_dims, "reset without config change keeps dims");
}
