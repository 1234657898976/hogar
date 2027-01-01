use agar2_v2_sim::checkpoint::{merge_into, save_snapshot};
use agar2_v2_sim::config::{mass_to_radius, WorldConfig};
use agar2_v2_sim::world::{EntityKind, GhostEntity, ShardAssignment, ShardBounds, World};
use std::collections::HashSet;

fn test_cfg(w: f64, h: f64) -> WorldConfig {
    let mut c = WorldConfig::load(std::path::Path::new("data/world.json")).expect("load data/world.json");
    c.width = w;
    c.height = h;
    c.food_amount = 0;
    c.virus_amount = 0;
    c.grid_cell_size = 1024.0;
    c
}

#[test]
fn t33_shard_id_allocator_disjoint_across_64_shards() {
    let mut seen_eids = HashSet::new();
    let mut seen_pids = HashSet::new();
    for shard_id in 0u16..64 {
        let mut w = World::new_empty(test_cfg(10000.0, 10000.0));
        w.set_id_allocator(shard_id, 64);
        for _ in 0..10 {
            let pid = w.add_player("p", false);
            assert!(
                seen_pids.insert(pid),
                "duplicate player_id {pid} on shard {shard_id}"
            );
            let eid = w.spawn_food_at(500.0, 500.0, 1.0, false);
            assert!(
                seen_eids.insert(eid),
                "duplicate entity_id {eid} on shard {shard_id}"
            );
        }
    }
    assert_eq!(seen_pids.len(), 640);
    assert_eq!(seen_eids.len(), 640);
}

#[test]
fn t34_shard_extract_and_ingest_preserves_state() {
    let shards = vec![
        ShardAssignment {
            id: 0,
            bounds: ShardBounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: 5000.0,
                max_y: 10000.0,
            },
            food_quota: 0,
            virus_quota: 0,
            bot_quota: 0,
        },
        ShardAssignment {
            id: 1,
            bounds: ShardBounds {
                min_x: 5000.0,
                min_y: 0.0,
                max_x: 10000.0,
                max_y: 10000.0,
            },
            food_quota: 0,
            virus_quota: 0,
            bot_quota: 0,
        },
    ];

    let mut s0 = World::new_empty(test_cfg(10000.0, 10000.0));
    s0.set_id_allocator(0, 64);
    s0.set_shard_bounds(shards[0].bounds, 0, 0);

    let mut s1 = World::new_empty(test_cfg(10000.0, 10000.0));
    s1.set_id_allocator(1, 64);
    s1.set_shard_bounds(shards[1].bounds, 0, 0);

    let pid = s0.add_player("Alice", false);
    let token = s0.players[&pid].reconnect_token;
    let eid = s0.spawn_player_cell_at(pid, 5400.0, 3000.0, 120.0, 0.0);
    s0.entities.last_mut().unwrap().set_boost(250.0, 0.2);
    let fid = s0.spawn_food_at(5500.0, 3100.0, 2.0, false);

    let batches = s0.extract_migrations(&shards, 0, 150.0, true);
    assert_eq!(s0.players.len(), 0);
    assert_eq!(s0.entities.len(), 0);
    assert_eq!(s0.natural_food_count, 0);

    let b1 = batches.get(&1).expect("expected migration batch for shard 1").clone();
    assert_eq!(b1.players.len(), 1);
    assert_eq!(b1.loose_entities.len(), 1);

    s1.ingest_migration(b1);
    assert_eq!(s1.players.len(), 1);
    assert_eq!(s1.players[&pid].name, "Alice");
    assert_eq!(s1.players[&pid].reconnect_token, token);
    assert_eq!(s1.player_cell_count(pid), 1);
    assert_eq!(s1.natural_food_count, 1);

    let cell = s1.entities.iter().find(|e| e.id == eid).unwrap();
    assert!((cell.mass - 120.0).abs() < 1e-6);
    assert!((cell.boost_dist - 250.0).abs() < 1e-6);
    assert!(s1.entities.iter().any(|e| e.id == fid));

    // Next allocated ID on s1 must remain strictly aligned to shard 1 mod 64
    let new_eid = s1.spawn_food_at(6000.0, 6000.0, 1.0, false);
    assert_eq!((new_eid - 1) % 64, 1);
    assert_ne!(new_eid, eid);
}

#[test]
fn t35_shard_collision_pull_deterministic_lower_id_wins() {
    let shards = vec![
        ShardAssignment {
            id: 0,
            bounds: ShardBounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: 5000.0,
                max_y: 10000.0,
            },
            food_quota: 0,
            virus_quota: 0,
            bot_quota: 0,
        },
        ShardAssignment {
            id: 1,
            bounds: ShardBounds {
                min_x: 5000.0,
                min_y: 0.0,
                max_x: 10000.0,
                max_y: 10000.0,
            },
            food_quota: 0,
            virus_quota: 0,
            bot_quota: 0,
        },
    ];

    let mut s0 = World::new_empty(test_cfg(10000.0, 10000.0));
    s0.set_id_allocator(0, 64);
    s0.set_shard_bounds(shards[0].bounds, 0, 0);
    let p0 = s0.add_player("Left", false);
    s0.spawn_player_cell_at(p0, 4960.0, 5000.0, 100.0, 0.0);

    let mut s1 = World::new_empty(test_cfg(10000.0, 10000.0));
    s1.set_id_allocator(1, 64);
    s1.set_shard_bounds(shards[1].bounds, 0, 0);
    let p1 = s1.add_player("Right", false);
    s1.spawn_player_cell_at(p1, 5040.0, 5000.0, 100.0, 0.0);

    // Populate mutual ghosts
    s0.set_ghost_entities(
        1,
        vec![GhostEntity {
            id: 999,
            kind: EntityKind::Player {
                owner: p1,
                born_sec: 0.0,
                can_remerge: false,
                invuln_until: 0.0,
            },
            x: 5040.0,
            y: 5000.0,
            mass: 100.0,
            radius: mass_to_radius(100.0),
            src_shard_id: 1,
        }],
    );
    s1.set_ghost_entities(
        0,
        vec![GhostEntity {
            id: 998,
            kind: EntityKind::Player {
                owner: p0,
                born_sec: 0.0,
                can_remerge: false,
                invuln_until: 0.0,
            },
            x: 4960.0,
            y: 5000.0,
            mass: 100.0,
            radius: mass_to_radius(100.0),
            src_shard_id: 0,
        }],
    );

    // Shard 0 must NOT pull toward shard 1
    let m0 = s0.extract_migrations(&shards, 0, 150.0, false);
    assert!(m0.is_empty(), "lower-id shard 0 must not migrate to shard 1");

    // Shard 1 MUST pull toward shard 0 so both players collide inside shard 0
    let m1 = s1.extract_migrations(&shards, 1, 150.0, false);
    let b0 = m1.get(&0).expect("shard 1 must pull player into shard 0");
    assert_eq!(b0.players.len(), 1);
    assert_eq!(b0.players[0].state.id, p1);
}

#[test]
fn t36_shard_checkpoint_merge_preserves_existing_and_sets_invuln() {
    let mut cfg = test_cfg(10000.0, 10000.0);
    cfg.rollback_invuln_sec = 2.0;

    let mut s0 = World::new_empty(cfg.clone());
    s0.set_id_allocator(0, 64);
    let p0 = s0.add_player("Survivor", false);
    let e0 = s0.spawn_player_cell_at(p0, 2000.0, 2000.0, 80.0, 0.0);
    s0.sim_time = 10.0;

    let mut s1 = World::new_empty(cfg);
    s1.set_id_allocator(1, 64);
    let p1 = s1.add_player("FromDeadShard", false);
    let tok1 = s1.players[&p1].reconnect_token;
    let e1 = s1.spawn_player_cell_at(p1, 8000.0, 8000.0, 90.0, 0.0);
    let blob = save_snapshot(&s1);

    let merged = merge_into(&mut s0, &blob).expect("merge_into failed");
    assert_eq!(merged, vec![(p1, tok1)]);
    assert!(s0.players.contains_key(&p0));
    assert!(s0.players.contains_key(&p1));
    assert!(s0.entities.iter().any(|e| e.id == e0));

    let merged_cell = s0.entities.iter().find(|e| e.id == e1).expect("merged cell missing");
    match merged_cell.kind {
        EntityKind::Player { invuln_until, .. } => {
            assert!((invuln_until - 12.0).abs() < 1e-6);
        }
        _ => panic!("expected player entity"),
    }
}
