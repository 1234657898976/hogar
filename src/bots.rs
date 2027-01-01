use crate::config::BotConfig;
use crate::world::{EntityKind, PlayerId, VirusSubtype, World};
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::path::Path;

pub struct BotSystem {
    pub cfg: BotConfig,
    names: Vec<String>,
    bot_ids: Vec<PlayerId>,
    next_name_idx: usize,
    next_decide_at: BTreeMap<PlayerId, f64>,
    respawn_at: BTreeMap<PlayerId, f64>,
    split_cooldown_until: BTreeMap<PlayerId, f64>,
    wander: BTreeMap<PlayerId, (f64, f64)>,
    quota_override: Option<usize>,
    query_buf: Vec<usize>,
}

impl BotSystem {
    pub fn new(cfg: BotConfig, names: Vec<String>) -> Self {
        Self {
            cfg,
            names,
            bot_ids: Vec::new(),
            next_name_idx: 0,
            next_decide_at: BTreeMap::new(),
            respawn_at: BTreeMap::new(),
            split_cooldown_until: BTreeMap::new(),
            wander: BTreeMap::new(),
            quota_override: None,
            query_buf: Vec::new(),
        }
    }

    pub fn set_quota_override(&mut self, quota: Option<usize>) {
        self.quota_override = quota;
    }

    pub fn adopt_bot(&mut self, pid: PlayerId, sim_time: f64, rng: &mut crate::rng::Rng) {
        if !self.bot_ids.contains(&pid) {
            self.bot_ids.push(pid);
        }
        self.respawn_at.remove(&pid);
        self.next_decide_at
            .entry(pid)
            .or_insert(sim_time + rng.range_f64(0.0, self.cfg.decision_interval_sec.max(0.05)));
        self.wander.entry(pid).or_insert_with(|| {
            let angle = rng.range_f64(0.0, TAU);
            (angle, sim_time + rng.range_f64(2.0, 4.0))
        });
    }

    pub fn release_bot(&mut self, pid: PlayerId) {
        self.bot_ids.retain(|&id| id != pid);
        self.next_decide_at.remove(&pid);
        self.respawn_at.remove(&pid);
        self.split_cooldown_until.remove(&pid);
        self.wander.remove(&pid);
    }

    pub fn load_names(path: &Path) -> Vec<String> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    pub fn desired_bot_count(&self, human_count: usize) -> usize {
        if !self.cfg.enabled || self.cfg.count == 0 {
            return 0;
        }
        if let Some(q) = self.quota_override {
            return q;
        }
        if self.cfg.max_total_players > 0 {
            self.cfg
                .count
                .min(self.cfg.max_total_players.saturating_sub(human_count))
        } else {
            self.cfg.count
        }
    }

    fn pick_random_name(&mut self, world: &mut World) -> String {
        if self.names.is_empty() {
            let idx = self.next_name_idx;
            self.next_name_idx += 1;
            return format!("BOT-{}", idx + 1);
        }
        let used: std::collections::HashSet<&str> = self
            .bot_ids
            .iter()
            .filter_map(|pid| world.players.get(pid).map(|p| p.name.as_str()))
            .collect();
        let unused: Vec<&str> = self
            .names
            .iter()
            .map(String::as_str)
            .filter(|n| !used.contains(n))
            .collect();
        let pool = if unused.is_empty() {
            self.names
                .iter()
                .map(String::as_str)
                .collect::<Vec<&str>>()
        } else {
            unused
        };
        let pick = (world.game_rng.next_u64() as usize) % pool.len();
        pool[pick].to_string()
    }

    fn spawn_one(&mut self, world: &mut World, stagger: f64) -> PlayerId {
        let name = self.pick_random_name(world);
        let pid = world.add_player(name, true);
        world.spawn_player(pid, None, None);
        self.bot_ids.push(pid);
        self.next_decide_at.insert(pid, world.sim_time + stagger);
        let angle = world.game_rng.range_f64(0.0, TAU);
        let turn_at = world.sim_time + world.game_rng.range_f64(2.0, 4.0);
        self.wander.insert(pid, (angle, turn_at));
        pid
    }

    pub fn spawn_initial(&mut self, world: &mut World) {
        let target = self.desired_bot_count(0);
        if target == 0 {
            return;
        }
        for i in 0..target {
            let stagger =
                ((i as f64) / (target.max(1) as f64)) * self.cfg.decision_interval_sec;
            self.spawn_one(world, stagger);
        }
    }

    /// Dynamically spawns or retires bots so `human_count + bots <= max_total_players`
    /// (when `max_total_players > 0`). Returns `(spawned, retired)` PlayerId lists.
    pub fn reconcile_population(
        &mut self,
        world: &mut World,
        human_count: usize,
    ) -> (Vec<PlayerId>, Vec<PlayerId>) {
        let target = self.desired_bot_count(human_count);
        let mut spawned = Vec::new();
        let mut retired = Vec::new();
        if self.bot_ids.len() < target {
            let need = target - self.bot_ids.len();
            for i in 0..need {
                let stagger =
                    ((i as f64) / (need.max(1) as f64)) * self.cfg.decision_interval_sec;
                spawned.push(self.spawn_one(world, stagger));
            }
        } else if self.bot_ids.len() > target {
            let excess = self.bot_ids.len() - target;
            // Prefer retiring dead bots first, then smallest total mass bots.
            let mut ranked: Vec<(u8, f64, PlayerId)> = self
                .bot_ids
                .iter()
                .map(|&pid| {
                    let cells = world.player_cell_count(pid);
                    let rank = if cells == 0 { 0u8 } else { 1u8 };
                    let mass = if cells == 0 {
                        0.0
                    } else {
                        world.player_total_mass(pid)
                    };
                    (rank, mass, pid)
                })
                .collect();
            ranked.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for &(_, _, pid) in ranked.iter().take(excess) {
                self.next_decide_at.remove(&pid);
                self.respawn_at.remove(&pid);
                self.split_cooldown_until.remove(&pid);
                self.wander.remove(&pid);
                world.remove_player(pid);
                retired.push(pid);
            }
            let retired_set: std::collections::HashSet<PlayerId> = retired.iter().copied().collect();
            self.bot_ids.retain(|id| !retired_set.contains(id));
        }
        (spawned, retired)
    }

    pub fn bot_ids(&self) -> &[PlayerId] {
        &self.bot_ids
    }

    pub fn reload_config(&mut self, cfg: BotConfig, names: Option<Vec<String>>) {
        self.cfg = cfg;
        if let Some(n) = names {
            if !n.is_empty() {
                self.names = n;
            }
        }
    }

    /// Rebuilds internal bot scheduling state from the current world (after checkpoint restore/handoff).
    pub fn sync_from_world(&mut self, world: &mut World) {
        self.bot_ids.clear();
        self.next_decide_at.clear();
        self.respawn_at.clear();
        self.split_cooldown_until.clear();
        self.wander.clear();
        let ids: Vec<PlayerId> = world
            .players
            .values()
            .filter(|p| p.is_bot)
            .map(|p| p.id)
            .collect();
        let total = ids.len().max(1) as f64;
        for (i, pid) in ids.into_iter().enumerate() {
            self.bot_ids.push(pid);
            let stagger = ((i as f64) / total) * self.cfg.decision_interval_sec;
            self.next_decide_at.insert(pid, world.sim_time + stagger);
            let angle = world.game_rng.range_f64(0.0, TAU);
            let turn_at = world.sim_time + world.game_rng.range_f64(2.0, 4.0);
            self.wander.insert(pid, (angle, turn_at));
        }
    }

    /// Updates all bots and returns the list of bot PlayerIds that respawned this tick.
    pub fn update(&mut self, world: &mut World) -> Vec<PlayerId> {
        let mut respawned = Vec::new();
        if !self.cfg.enabled {
            return respawned;
        }
        let now = world.sim_time;
        let ids = self.bot_ids.clone();
        for pid in ids {
            let alive = world
                .players
                .get(&pid)
                .map(|p| !p.cell_ids.is_empty())
                .unwrap_or(false);
            if !alive {
                let due = *self
                    .respawn_at
                    .entry(pid)
                    .or_insert(now + self.cfg.respawn_delay_sec);
                if now >= due {
                    let new_name = self.pick_random_name(world);
                    if let Some(p) = world.players.get_mut(&pid) {
                        p.name = new_name;
                    }
                    world.spawn_player(pid, None, None);
                    self.respawn_at.remove(&pid);
                    self.next_decide_at.insert(pid, now);
                    self.split_cooldown_until.remove(&pid);
                    let angle = world.game_rng.range_f64(0.0, TAU);
                    let turn_at = now + world.game_rng.range_f64(2.0, 4.0);
                    self.wander.insert(pid, (angle, turn_at));
                    respawned.push(pid);
                }
                continue;
            }
            self.respawn_at.remove(&pid);

            let due = self.next_decide_at.get(&pid).copied().unwrap_or(0.0);
            if now < due {
                continue;
            }
            self.next_decide_at
                .insert(pid, now + self.cfg.decision_interval_sec);
            self.decide_one(world, pid);
        }
        respawned
    }

    fn decide_one(&mut self, world: &mut World, pid: PlayerId) {
        // Anchor on bot's largest cell using O(cells_of_bot) cell_indices
        let Some((bx, by, br, cell_count)) = world.players.get(&pid).and_then(|p| {
            let mut best: Option<(f64, f64, f64)> = None;
            let mut cnt = 0usize;
            for &idx in &p.cell_indices {
                if let Some(e) = world.entities.get(idx) {
                    if !e.removed {
                        cnt += 1;
                        if best.is_none_or(|b| e.radius > b.2) {
                            best = Some((e.x, e.y, e.radius));
                        }
                    }
                }
            }
            best.map(|(x, y, r)| (x, y, r, cnt))
        }) else {
            return;
        };

        let now = world.sim_time;
        let vision = self.cfg.vision_radius;
        let vision2 = vision * vision;
        let eat_ratio = world.cfg.eat_ratio;
        let virus_max = if world.cfg.virus_max_cells == 0 {
            world.cfg.player_max_cells
        } else {
            world.cfg.virus_max_cells
        };
        let can_split = cell_count < 8
            && self
                .split_cooldown_until
                .get(&pid)
                .copied()
                .unwrap_or(0.0)
                <= now;

        let mut rx = 0.0_f64;
        let mut ry = 0.0_f64;

        world.query_aabb(
            bx - vision,
            by - vision,
            bx + vision,
            by + vision,
            &mut self.query_buf,
        );
        for &idx in &self.query_buf {
            let e = &world.entities[idx];
            if e.removed {
                continue;
            }
            let dx = e.x - bx;
            let dy = e.y - by;
            let dist_sq = dx * dx + dy * dy;
            if dist_sq > vision2 {
                continue;
            }
            let nr = e.radius;
            let (influence, is_split_target) = match e.kind {
                EntityKind::Player { owner, .. } if owner == pid => continue,
                EntityKind::Player { .. } => {
                    if br > nr * eat_ratio {
                        (nr * 2.5, true)
                    } else if nr > br * eat_ratio {
                        (-nr, false)
                    } else {
                        (-(nr / br) / 3.0, false)
                    }
                }
                EntityKind::Food { .. } => (1.0, false),
                EntityKind::Ejected => {
                    if br > nr * eat_ratio {
                        (nr, false)
                    } else {
                        (0.0, false)
                    }
                }
                EntityKind::Virus { subtype, .. } => {
                    if br > nr * eat_ratio {
                        if cell_count >= virus_max {
                            (nr * 2.5, true)
                        } else {
                            (-1.0, false)
                        }
                    } else if subtype == VirusSubtype::Feeder && nr > br * eat_ratio {
                        (-1.0, false)
                    } else {
                        (0.0, false)
                    }
                }
            };
            if influence == 0.0 {
                continue;
            }

            // Physically scaled split-kill targeting (replaces fixed 400px formula that went negative for br=300)
            if is_split_target && can_split {
                let r_half = br * std::f64::consts::FRAC_1_SQRT_2;
                if r_half > nr * eat_ratio {
                    let min_dist = br * 0.9;
                    let max_dist = (br * 1.1 + world.cfg.split_speed * 0.9).min(vision);
                    if dist_sq >= min_dist * min_dist && dist_sq <= max_dist * max_dist {
                        self.split_cooldown_until.insert(pid, now + 1.2);
                        world.set_player_input(pid, e.x, e.y);
                        world.request_split(pid);
                        return;
                    }
                }
            }

            // Zero-sqrt fast path for all positive-influence entities:
            // dx * (1/d) * (influence/d) == dx * influence / d^2
            if influence > 0.0 {
                let scale = influence / dist_sq.max(1.0);
                rx += dx * scale;
                ry += dy * scale;
            } else {
                let raw_dist = dist_sq.sqrt();
                let distance = (raw_dist - br - nr).max(1.0);
                let inv_dist = if raw_dist > 1e-6 { 1.0 / raw_dist } else { 1.0 };
                let scale = (influence / distance) * inv_dist;
                rx += dx * scale;
                ry += dy * scale;
            }
        }

        // Cross-shard ghost awareness so bots react to players/food/viruses across shard boundaries.
        if !world.ghost_by_shard.is_empty() {
            for g in world.ghost_by_shard.values().flatten() {
                let dx = g.x - bx;
                let dy = g.y - by;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq > vision2 {
                    continue;
                }
                let nr = g.radius;
                let influence = match g.kind {
                    EntityKind::Player { owner, .. } if owner == pid => continue,
                    EntityKind::Player { .. } => {
                        if br > nr * eat_ratio {
                            nr * 2.5
                        } else if nr > br * eat_ratio {
                            -nr
                        } else {
                            -(nr / br) / 3.0
                        }
                    }
                    EntityKind::Food { .. } => 1.0,
                    EntityKind::Ejected => {
                        if br > nr * eat_ratio {
                            nr
                        } else {
                            0.0
                        }
                    }
                    EntityKind::Virus { subtype, .. } => {
                        if br > nr * eat_ratio {
                            if cell_count >= virus_max {
                                nr * 2.5
                            } else {
                                -1.0
                            }
                        } else if subtype == VirusSubtype::Feeder && nr > br * eat_ratio {
                            -1.0
                        } else {
                            0.0
                        }
                    }
                };
                if influence == 0.0 {
                    continue;
                }
                if influence > 0.0 {
                    let scale = influence / dist_sq.max(1.0);
                    rx += dx * scale;
                    ry += dy * scale;
                } else {
                    let raw_dist = dist_sq.sqrt();
                    let distance = (raw_dist - br - nr).max(1.0);
                    let inv_dist = if raw_dist > 1e-6 { 1.0 / raw_dist } else { 1.0 };
                    let scale = (influence / distance) * inv_dist;
                    rx += dx * scale;
                    ry += dy * scale;
                }
            }
        }

        // Gentle border repulsion within 400px of walls so bots don't pin into corners
        let margin = 400.0;
        let w = world.cfg.width;
        let h = world.cfg.height;
        if bx < margin {
            rx += (margin - bx) / margin * 0.5;
        } else if bx > w - margin {
            rx -= (bx - (w - margin)) / margin * 0.5;
        }
        if by < margin {
            ry += (margin - by) / margin * 0.5;
        } else if by > h - margin {
            ry -= (by - (h - margin)) / margin * 0.5;
        }

        let mag = (rx * rx + ry * ry).sqrt();
        let (ux, uy) = if mag < 1e-6 {
            let entry = self.wander.entry(pid).or_insert_with(|| {
                let angle = world.game_rng.range_f64(0.0, TAU);
                (angle, now + world.game_rng.range_f64(2.0, 4.0))
            });
            if now >= entry.1 {
                entry.0 = world.game_rng.range_f64(0.0, TAU);
                entry.1 = now + world.game_rng.range_f64(2.0, 4.0);
            }
            (entry.0.cos(), entry.0.sin())
        } else {
            (rx / mag, ry / mag)
        };

        world.set_player_input(pid, bx + ux * 900.0, by + uy * 900.0);
    }
}
