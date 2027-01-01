//! Full-state compact binary checkpoint with FNV-1a checksum and non-blocking async writer.

use crate::rng::Rng;
use crate::world::{Entity, EntityKind, PlayerState, VirusSubtype, World};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

const MAGIC: &[u8; 4] = b"AG2C";
const VERSION: u16 = 1;

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn save_snapshot(world: &World) -> Vec<u8> {
    let mut body = Vec::with_capacity(64 + world.entities.len() * 48 + world.players.len() * 64);
    body.extend_from_slice(MAGIC);
    body.extend_from_slice(&VERSION.to_be_bytes());
    body.extend_from_slice(&world.tick.to_be_bytes());
    body.extend_from_slice(&world.sim_time.to_be_bytes());
    body.extend_from_slice(&world.next_entity_id.to_be_bytes());
    body.extend_from_slice(&world.next_player_id.to_be_bytes());
    body.extend_from_slice(&world.food_rng.state().to_be_bytes());
    body.extend_from_slice(&world.virus_rng.state().to_be_bytes());
    body.extend_from_slice(&world.game_rng.state().to_be_bytes());

    body.extend_from_slice(&(world.players.len() as u32).to_be_bytes());
    for p in world.players.values() {
        body.extend_from_slice(&p.id.to_be_bytes());
        let nb = p.name.as_bytes();
        let nlen = nb.len().min(64) as u8;
        body.push(nlen);
        body.extend_from_slice(&nb[..nlen as usize]);
        body.push(u8::from(p.is_bot));
        body.extend_from_slice(&p.target_x.to_be_bytes());
        body.extend_from_slice(&p.target_y.to_be_bytes());
        body.extend_from_slice(&p.reconnect_token.to_be_bytes());
    }

    let live: Vec<&Entity> = world.entities.iter().filter(|e| !e.removed).collect();
    body.extend_from_slice(&(live.len() as u32).to_be_bytes());
    for e in live {
        body.extend_from_slice(&e.id.to_be_bytes());
        body.extend_from_slice(&e.x.to_be_bytes());
        body.extend_from_slice(&e.y.to_be_bytes());
        body.extend_from_slice(&e.mass.to_be_bytes());
        body.extend_from_slice(&e.boost_dist.to_be_bytes());
        body.extend_from_slice(&e.boost_dx.to_be_bytes());
        body.extend_from_slice(&e.boost_dy.to_be_bytes());
        match e.kind {
            EntityKind::Player {
                owner, born_sec, ..
            } => {
                body.push(0);
                body.extend_from_slice(&owner.to_be_bytes());
                body.extend_from_slice(&born_sec.to_be_bytes());
            }
            EntityKind::Food { extra } => {
                body.push(1);
                body.push(u8::from(extra));
            }
            EntityKind::Virus {
                subtype,
                feeder_acc_sec,
            } => {
                body.push(2);
                body.push(subtype as u8);
                body.extend_from_slice(&feeder_acc_sec.to_be_bytes());
            }
            EntityKind::Ejected => {
                body.push(3);
            }
        }
    }

    let hash = fnv1a_64(&body);
    body.extend_from_slice(&hash.to_be_bytes());
    body
}

pub fn restore_into(world: &mut World, data: &[u8]) -> Result<(), String> {
    if data.len() < 14 {
        return Err("checkpoint too short".into());
    }
    let payload_len = data.len() - 8;
    let body = &data[..payload_len];
    let expected = u64::from_be_bytes(data[payload_len..].try_into().unwrap());
    let actual = fnv1a_64(body);
    if actual != expected {
        return Err(format!("checkpoint checksum mismatch: expected {expected:#x}, got {actual:#x}"));
    }

    let mut cur = 0usize;
    let read_exact = |cur: &mut usize, n: usize| -> Result<&[u8], String> {
        if *cur + n > body.len() {
            return Err("checkpoint truncated".into());
        }
        let s = &body[*cur..*cur + n];
        *cur += n;
        Ok(s)
    };
    let read_u8 = |cur: &mut usize| -> Result<u8, String> { Ok(read_exact(cur, 1)?[0]) };
    let read_u16 = |cur: &mut usize| -> Result<u16, String> {
        Ok(u16::from_be_bytes(read_exact(cur, 2)?.try_into().unwrap()))
    };
    let read_u32 = |cur: &mut usize| -> Result<u32, String> {
        Ok(u32::from_be_bytes(read_exact(cur, 4)?.try_into().unwrap()))
    };
    let read_u64 = |cur: &mut usize| -> Result<u64, String> {
        Ok(u64::from_be_bytes(read_exact(cur, 8)?.try_into().unwrap()))
    };
    let read_f64 = |cur: &mut usize| -> Result<f64, String> {
        Ok(f64::from_be_bytes(read_exact(cur, 8)?.try_into().unwrap()))
    };

    if read_exact(&mut cur, 4)? != MAGIC {
        return Err("checkpoint magic mismatch".into());
    }
    let ver = read_u16(&mut cur)?;
    if ver != VERSION {
        return Err(format!("unsupported checkpoint version: {ver}"));
    }

    let tick = read_u64(&mut cur)?;
    let sim_time = read_f64(&mut cur)?;
    let next_entity_id = read_u64(&mut cur)?;
    let next_player_id = read_u64(&mut cur)?;
    let food_seed = read_u64(&mut cur)?;
    let virus_seed = read_u64(&mut cur)?;
    let game_seed = read_u64(&mut cur)?;

    let pcount = read_u32(&mut cur)? as usize;
    let mut players = std::collections::BTreeMap::new();
    for _ in 0..pcount {
        let id = read_u64(&mut cur)?;
        let nlen = read_u8(&mut cur)? as usize;
        let name = std::str::from_utf8(read_exact(&mut cur, nlen)?)
            .map_err(|_| "invalid player name utf8".to_string())?
            .to_string();
        let is_bot = read_u8(&mut cur)? != 0;
        let target_x = read_f64(&mut cur)?;
        let target_y = read_f64(&mut cur)?;
        let reconnect_token = read_u64(&mut cur)?;
        players.insert(
            id,
            PlayerState {
                id,
                name,
                is_bot,
                connected: is_bot, // human players reconnect via token
                disconnected_at_sec: if is_bot { None } else { Some(sim_time) },
                spectate: false,
                target_x,
                target_y,
                last_eject_sec: None,
                pending_split: false,
                pending_eject: false,
                cell_ids: Vec::new(),
                cell_indices: Vec::new(),
                reconnect_token,
                alive_prev: false,
                last_migrated_sec: -10.0,
            },
        );
    }

    let ecount = read_u32(&mut cur)? as usize;
    let mut entities = Vec::with_capacity(ecount);
    let mut natural_food_count = 0usize;
    let mut extra_food_count = 0usize;
    let mut virus_count = 0usize;
    let invuln_until = sim_time + world.cfg.rollback_invuln_sec;

    for _ in 0..ecount {
        let id = read_u64(&mut cur)?;
        let x = read_f64(&mut cur)?;
        let y = read_f64(&mut cur)?;
        let mass = read_f64(&mut cur)?;
        let boost_dist = read_f64(&mut cur)?;
        let boost_dx = read_f64(&mut cur)?;
        let boost_dy = read_f64(&mut cur)?;
        let tag = read_u8(&mut cur)?;
        let kind = match tag {
            0 => {
                let owner = read_u64(&mut cur)?;
                let born_sec = read_f64(&mut cur)?;
                if let Some(p) = players.get_mut(&owner) {
                    p.cell_ids.push(id);
                    p.cell_indices.push(entities.len());
                    p.alive_prev = true;
                }
                EntityKind::Player {
                    owner,
                    born_sec,
                    can_remerge: false,
                    invuln_until,
                }
            }
            1 => {
                let extra = read_u8(&mut cur)? != 0;
                if extra {
                    extra_food_count += 1;
                } else {
                    natural_food_count += 1;
                }
                EntityKind::Food { extra }
            }
            2 => {
                let subtype = VirusSubtype::from_index(read_u8(&mut cur)? as usize);
                let feeder_acc_sec = read_f64(&mut cur)?;
                virus_count += 1;
                EntityKind::Virus {
                    subtype,
                    feeder_acc_sec,
                }
            }
            3 => EntityKind::Ejected,
            other => return Err(format!("unknown entity tag in checkpoint: {other}")),
        };
        let mut e = Entity {
            id,
            kind,
            x,
            y,
            mass: 0.0,
            radius: 0.0,
            boost_dist,
            boost_dx,
            boost_dy,
            removed: false,
        };
        e.set_mass(mass);
        entities.push(e);
    }

    world.tick = tick;
    world.sim_time = sim_time;
    world.next_entity_id = next_entity_id;
    world.next_player_id = next_player_id;
    world.food_rng = Rng::from_state(food_seed);
    world.virus_rng = Rng::from_state(virus_seed);
    world.game_rng = Rng::from_state(game_seed);
    world.players = players;
    world.entities = entities;
    world.natural_food_count = natural_food_count;
    world.extra_food_count = extra_food_count;
    world.virus_count = virus_count;
    world.rebuild_grid();
    Ok(())
}

/// Merges a checkpoint snapshot into an existing live world without clearing surviving entities.
/// Used for partial-outage shard recovery (`MSG_SHARD_MERGE`). Returns merged human `(player_id, reconnect_token)` pairs.
pub fn merge_into(world: &mut World, data: &[u8]) -> Result<Vec<(crate::world::PlayerId, u64)>, String> {
    if data.len() < 14 {
        return Err("checkpoint too short".into());
    }
    let payload_len = data.len() - 8;
    let body = &data[..payload_len];
    let expected = u64::from_be_bytes(data[payload_len..].try_into().unwrap());
    let actual = fnv1a_64(body);
    if actual != expected {
        return Err(format!(
            "checkpoint checksum mismatch: expected {expected:#x}, got {actual:#x}"
        ));
    }

    let mut cur = 0usize;
    let read_exact = |cur: &mut usize, n: usize| -> Result<&[u8], String> {
        if *cur + n > body.len() {
            return Err("checkpoint truncated".into());
        }
        let s = &body[*cur..*cur + n];
        *cur += n;
        Ok(s)
    };
    let read_u8 = |cur: &mut usize| -> Result<u8, String> { Ok(read_exact(cur, 1)?[0]) };
    let read_u16 = |cur: &mut usize| -> Result<u16, String> {
        Ok(u16::from_be_bytes(read_exact(cur, 2)?.try_into().unwrap()))
    };
    let read_u32 = |cur: &mut usize| -> Result<u32, String> {
        Ok(u32::from_be_bytes(read_exact(cur, 4)?.try_into().unwrap()))
    };
    let read_u64 = |cur: &mut usize| -> Result<u64, String> {
        Ok(u64::from_be_bytes(read_exact(cur, 8)?.try_into().unwrap()))
    };
    let read_f64 = |cur: &mut usize| -> Result<f64, String> {
        Ok(f64::from_be_bytes(read_exact(cur, 8)?.try_into().unwrap()))
    };

    if read_exact(&mut cur, 4)? != MAGIC {
        return Err("checkpoint magic mismatch".into());
    }
    let ver = read_u16(&mut cur)?;
    if ver != VERSION {
        return Err(format!("unsupported checkpoint version: {ver}"));
    }

    let _tick = read_u64(&mut cur)?;
    let _sim_time = read_f64(&mut cur)?;
    let next_entity_id = read_u64(&mut cur)?;
    let next_player_id = read_u64(&mut cur)?;
    let _food_seed = read_u64(&mut cur)?;
    let _virus_seed = read_u64(&mut cur)?;
    let _game_seed = read_u64(&mut cur)?;

    let mut merged_humans = Vec::new();
    let pcount = read_u32(&mut cur)? as usize;
    for _ in 0..pcount {
        let id = read_u64(&mut cur)?;
        let nlen = read_u8(&mut cur)? as usize;
        let name = std::str::from_utf8(read_exact(&mut cur, nlen)?)
            .map_err(|_| "invalid player name utf8".to_string())?
            .to_string();
        let is_bot = read_u8(&mut cur)? != 0;
        let target_x = read_f64(&mut cur)?;
        let target_y = read_f64(&mut cur)?;
        let reconnect_token = read_u64(&mut cur)?;
        if !world.players.contains_key(&id) {
            if !is_bot && reconnect_token != 0 {
                merged_humans.push((id, reconnect_token));
            }
            world.players.insert(
                id,
                PlayerState {
                    id,
                    name,
                    is_bot,
                    connected: is_bot,
                    disconnected_at_sec: if is_bot { None } else { Some(world.sim_time) },
                    spectate: false,
                    target_x,
                    target_y,
                    last_eject_sec: None,
                    pending_split: false,
                    pending_eject: false,
                    cell_ids: Vec::new(),
                    cell_indices: Vec::new(),
                    reconnect_token,
                    alive_prev: false,
                    last_migrated_sec: -10.0,
                },
            );
        }
    }

    let mut existing_ids: std::collections::HashSet<u64> = world
        .entities
        .iter()
        .filter(|e| !e.removed)
        .map(|e| e.id)
        .collect();
    let invuln_until = world.sim_time + world.cfg.rollback_invuln_sec;
    let ecount = read_u32(&mut cur)? as usize;
    for _ in 0..ecount {
        let id = read_u64(&mut cur)?;
        let x = read_f64(&mut cur)?;
        let y = read_f64(&mut cur)?;
        let mass = read_f64(&mut cur)?;
        let boost_dist = read_f64(&mut cur)?;
        let boost_dx = read_f64(&mut cur)?;
        let boost_dy = read_f64(&mut cur)?;
        let tag = read_u8(&mut cur)?;
        let kind = match tag {
            0 => {
                let owner = read_u64(&mut cur)?;
                let born_sec = read_f64(&mut cur)?;
                EntityKind::Player {
                    owner,
                    born_sec,
                    can_remerge: false,
                    invuln_until,
                }
            }
            1 => EntityKind::Food {
                extra: read_u8(&mut cur)? != 0,
            },
            2 => {
                let subtype = VirusSubtype::from_index(read_u8(&mut cur)? as usize);
                let feeder_acc_sec = read_f64(&mut cur)?;
                EntityKind::Virus {
                    subtype,
                    feeder_acc_sec,
                }
            }
            3 => EntityKind::Ejected,
            other => return Err(format!("unknown entity tag in checkpoint: {other}")),
        };
        if !existing_ids.insert(id) {
            continue;
        }
        match kind {
            EntityKind::Player { owner, .. } => {
                if let Some(p) = world.players.get_mut(&owner) {
                    p.cell_ids.push(id);
                    p.cell_indices.push(world.entities.len());
                    p.alive_prev = true;
                }
            }
            EntityKind::Food { extra: false } => world.natural_food_count += 1,
            EntityKind::Food { extra: true } => world.extra_food_count += 1,
            EntityKind::Virus { .. } => world.virus_count += 1,
            EntityKind::Ejected => {}
        }
        let mut e = Entity {
            id,
            kind,
            x,
            y,
            mass: 0.0,
            radius: 0.0,
            boost_dist,
            boost_dx,
            boost_dy,
            removed: false,
        };
        e.set_mass(mass);
        world.entities.push(e);
    }

    world.align_next_ids(next_entity_id, next_player_id);
    world.rebuild_grid();
    Ok(merged_humans)
}

pub fn load_from_file(world: &mut World, path: &Path) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    restore_into(world, &data)
}

pub struct CheckpointWriter {
    tx: Option<SyncSender<Vec<u8>>>,
    handle: Option<JoinHandle<()>>,
}

impl CheckpointWriter {
    pub fn spawn(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(2);
        let handle = thread::spawn(move || {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("bin.tmp");
            while let Ok(blob) = rx.recv() {
                if std::fs::write(&tmp, &blob).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        });
        Self {
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    pub fn try_submit(&self, blob: Vec<u8>) -> bool {
        self.tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(blob).is_ok())
    }
}

impl Drop for CheckpointWriter {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
