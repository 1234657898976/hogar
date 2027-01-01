use crate::config::{mass_to_radius, WorldConfig};
use crate::grid::SpatialGrid;
use crate::rng::Rng;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::TAU;

pub type EntityId = u64;
pub type PlayerId = u64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShardBounds {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl ShardBounds {
    #[inline]
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    #[inline]
    pub fn contains_expanded(&self, x: f64, y: f64, margin: f64) -> bool {
        x >= self.min_x - margin
            && x <= self.max_x + margin
            && y >= self.min_y - margin
            && y <= self.max_y + margin
    }

    #[inline]
    pub fn intersects_aabb(&self, min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> bool {
        self.min_x <= max_x && self.max_x >= min_x && self.min_y <= max_y && self.max_y >= min_y
    }

    #[inline]
    pub fn intersect(&self, other: &ShardBounds) -> Option<ShardBounds> {
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if min_x <= max_x && min_y <= max_y {
            Some(ShardBounds {
                min_x,
                min_y,
                max_x,
                max_y,
            })
        } else {
            None
        }
    }

    #[inline]
    pub fn expanded(&self, margin: f64, world_w: f64, world_h: f64) -> ShardBounds {
        ShardBounds {
            min_x: (self.min_x - margin).max(0.0),
            min_y: (self.min_y - margin).max(0.0),
            max_x: (self.max_x + margin).min(world_w),
            max_y: (self.max_y + margin).min(world_h),
        }
    }

    #[inline]
    pub fn sq_dist_to_point(&self, x: f64, y: f64) -> f64 {
        let dx = if x < self.min_x {
            self.min_x - x
        } else if x > self.max_x {
            x - self.max_x
        } else {
            0.0
        };
        let dy = if y < self.min_y {
            self.min_y - y
        } else if y > self.max_y {
            y - self.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
}

#[derive(Clone, Debug)]
pub struct ShardAssignment {
    pub id: u16,
    pub bounds: ShardBounds,
    pub food_quota: usize,
    pub virus_quota: usize,
    pub bot_quota: usize,
}

#[derive(Clone, Debug)]
pub struct GhostEntity {
    pub id: EntityId,
    pub kind: EntityKind,
    pub x: f64,
    pub y: f64,
    pub mass: f64,
    pub radius: f64,
    pub src_shard_id: u16,
}

#[derive(Clone, Debug)]
pub struct MigratedPlayer {
    pub state: PlayerState,
    pub cells: Vec<Entity>,
}

#[derive(Clone, Debug, Default)]
pub struct MigrationBatch {
    pub players: Vec<MigratedPlayer>,
    pub loose_entities: Vec<Entity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirusSubtype {
    Split = 0,
    Push = 1,
    Feeder = 2,
}

impl VirusSubtype {
    pub fn from_index(idx: usize) -> Self {
        match idx {
            1 => VirusSubtype::Push,
            2 => VirusSubtype::Feeder,
            _ => VirusSubtype::Split,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum EntityKind {
    Player {
        owner: PlayerId,
        born_sec: f64,
        can_remerge: bool,
        invuln_until: f64,
    },
    Food {
        extra: bool,
    },
    Virus {
        subtype: VirusSubtype,
        feeder_acc_sec: f64,
    },
    Ejected,
}

#[derive(Clone, Debug)]
pub struct Entity {
    pub id: EntityId,
    pub kind: EntityKind,
    pub x: f64,
    pub y: f64,
    pub mass: f64,
    pub radius: f64,
    pub boost_dist: f64,
    pub boost_dx: f64,
    pub boost_dy: f64,
    pub removed: bool,
}

impl Entity {
    pub fn set_mass(&mut self, mass: f64) {
        self.mass = mass.max(0.0);
        self.radius = mass_to_radius(self.mass);
    }

    pub fn set_boost(&mut self, distance: f64, angle: f64) {
        self.boost_dist = distance.max(0.0);
        self.boost_dx = angle.cos();
        self.boost_dy = angle.sin();
    }

    pub fn is_moving(&self) -> bool {
        self.boost_dist >= 0.5
    }
}

#[derive(Clone, Debug)]
pub struct PlayerState {
    pub id: PlayerId,
    pub name: String,
    pub is_bot: bool,
    pub connected: bool,
    pub disconnected_at_sec: Option<f64>,
    pub spectate: bool,
    pub target_x: f64,
    pub target_y: f64,
    pub last_eject_sec: Option<f64>,
    pub pending_split: bool,
    pub pending_eject: bool,
    pub cell_ids: Vec<EntityId>,
    pub cell_indices: Vec<usize>,
    pub reconnect_token: u64,
    pub alive_prev: bool,
    pub last_migrated_sec: f64,
}

pub struct World {
    pub cfg: WorldConfig,
    pub tick: u64,
    pub sim_time: f64,
    pub next_entity_id: EntityId,
    pub next_player_id: PlayerId,
    pub entities: Vec<Entity>,
    pub players: BTreeMap<PlayerId, PlayerState>,
    pub natural_food_count: usize,
    pub extra_food_count: usize,
    pub virus_count: usize,
    pub food_rng: Rng,
    pub virus_rng: Rng,
    pub game_rng: Rng,
    pub shard_id: u16,
    pub shard_bounds: ShardBounds,
    pub id_stride: u64,
    pub food_quota: usize,
    pub virus_quota: usize,
    pub ghost_by_shard: HashMap<u16, Vec<GhostEntity>>,
    grid: SpatialGrid,
    grid_dirty: bool,
    query_buf: Vec<usize>,
    eat_candidates: Vec<(EntityId, EntityId, usize, usize, f64)>,
    rigid_pairs_buf: Vec<(usize, usize, f64)>,
    auto_splits_buf: Vec<(usize, PlayerId)>,
}

impl World {
    pub fn new(cfg: WorldConfig) -> Self {
        let mut w = Self::new_empty(cfg);
        let food_target = w.cfg.food_amount;
        for _ in 0..food_target {
            w.spawn_natural_food();
        }
        let virus_target = w.cfg.virus_amount;
        for _ in 0..virus_target {
            w.spawn_natural_virus();
        }
        w.rebuild_grid();
        w
    }

    pub fn new_empty(cfg: WorldConfig) -> Self {
        let seed = cfg.seed;
        let full_bounds = ShardBounds {
            min_x: 0.0,
            min_y: 0.0,
            max_x: cfg.width,
            max_y: cfg.height,
        };
        let food_quota = cfg.food_amount;
        let virus_quota = cfg.virus_amount;
        let grid = SpatialGrid::new(cfg.width, cfg.height, cfg.grid_cell_size);
        Self {
            cfg,
            tick: 0,
            sim_time: 0.0,
            next_entity_id: 1,
            next_player_id: 1,
            entities: Vec::new(),
            players: BTreeMap::new(),
            natural_food_count: 0,
            extra_food_count: 0,
            virus_count: 0,
            food_rng: Rng::new(seed ^ 0x4f1b_bcd7_1111_0001),
            virus_rng: Rng::new(seed ^ 0x9e37_79b9_2222_0002),
            game_rng: Rng::new(seed ^ 0xd1b5_4a32_3333_0003),
            shard_id: 0,
            shard_bounds: full_bounds,
            id_stride: 1,
            food_quota,
            virus_quota,
            ghost_by_shard: HashMap::new(),
            grid,
            grid_dirty: true,
            query_buf: Vec::new(),
            eat_candidates: Vec::new(),
            rigid_pairs_buf: Vec::new(),
            auto_splits_buf: Vec::new(),
        }
    }

    pub fn rebuild_grid(&mut self) {
        self.grid.rebuild(&self.entities);
        self.grid_dirty = false;
    }

    pub fn ensure_grid(&mut self) {
        if self.grid_dirty {
            self.rebuild_grid();
        }
    }

    pub fn query_aabb(
        &mut self,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        out: &mut Vec<usize>,
    ) {
        self.ensure_grid();
        self.grid.query_aabb(min_x, min_y, max_x, max_y, out);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn query_aabb_readonly(
        &self,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        seen: &mut [u32],
        stamp: &mut u32,
        out: &mut Vec<usize>,
    ) {
        self.grid
            .query_aabb_readonly(min_x, min_y, max_x, max_y, seen, stamp, out);
    }

    pub fn player_view_bounds(&self, player_id: PlayerId) -> (f64, f64, f64, f64, f64) {
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        let mut sum_r = 0.0;
        let mut count = 0usize;
        if let Some(p) = self.players.get(&player_id) {
            for &idx in &p.cell_indices {
                if let Some(e) = self.entities.get(idx) {
                    if !e.removed {
                        sum_x += e.x;
                        sum_y += e.y;
                        sum_r += e.radius;
                        count += 1;
                    }
                }
            }
        }
        if count == 0 {
            let is_spect = self
                .players
                .get(&player_id)
                .map(|p| p.spectate)
                .unwrap_or(false);
            if is_spect {
                if let Some((top_pid, _, _)) = self.leaderboard_top(1).into_iter().next() {
                    if top_pid != player_id {
                        let mut sx = 0.0;
                        let mut sy = 0.0;
                        let mut sc = 0usize;
                        if let Some(tp) = self.players.get(&top_pid) {
                            for &idx in &tp.cell_indices {
                                if let Some(e) = self.entities.get(idx) {
                                    if !e.removed {
                                        sx += e.x;
                                        sy += e.y;
                                        sc += 1;
                                    }
                                }
                            }
                        }
                        if sc > 0 {
                            return (sx / (sc as f64), sy / (sc as f64), 0.4, 2400.0, 2400.0);
                        }
                    }
                }
            }
            return (
                self.cfg.width * 0.5,
                self.cfg.height * 0.5,
                0.4,
                2400.0,
                2400.0,
            );
        }
        let cx = sum_x / (count as f64);
        let cy = sum_y / (count as f64);
        let scale = (64.0 / sum_r.max(1.0)).min(1.0).powf(0.4).max(0.15);
        let half = (1400.0 / scale).min(5500.0);
        (cx, cy, scale, half, half)
    }

    pub fn leaderboard_top(&self, limit: usize) -> Vec<(PlayerId, String, u32)> {
        let mut scores: BTreeMap<PlayerId, f64> = BTreeMap::new();
        for e in &self.entities {
            if e.removed {
                continue;
            }
            if let EntityKind::Player { owner, .. } = e.kind {
                *scores.entry(owner).or_insert(0.0) += e.mass;
            }
        }
        let mut list: Vec<(PlayerId, f64)> = scores.into_iter().collect();
        list.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list.into_iter()
            .take(limit)
            .map(|(pid, m)| {
                let name = self
                    .players
                    .get(&pid)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                (pid, name, m.round().min(u32::MAX as f64) as u32)
            })
            .collect()
    }

    #[inline]
    fn align_id(cur: u64, shard_id: u16, stride: u64) -> u64 {
        let stride = stride.max(1);
        let rem = (shard_id as u64) % stride;
        let base = cur.max(1);
        let offset = (base - 1) % stride;
        if offset == rem {
            base
        } else if rem > offset {
            base + (rem - offset)
        } else {
            base + (stride - offset + rem)
        }
    }

    pub fn set_id_allocator(&mut self, shard_id: u16, stride: u64) {
        let stride = stride.max(1);
        self.shard_id = shard_id;
        self.id_stride = stride;
        self.next_entity_id = Self::align_id(self.next_entity_id, shard_id, stride);
        self.next_player_id = Self::align_id(self.next_player_id, shard_id, stride);
    }

    pub fn set_shard_bounds(&mut self, bounds: ShardBounds, food_quota: usize, virus_quota: usize) {
        self.shard_bounds = ShardBounds {
            min_x: bounds.min_x.clamp(0.0, self.cfg.width),
            min_y: bounds.min_y.clamp(0.0, self.cfg.height),
            max_x: bounds.max_x.clamp(0.0, self.cfg.width),
            max_y: bounds.max_y.clamp(0.0, self.cfg.height),
        };
        if self.shard_bounds.max_x < self.shard_bounds.min_x {
            self.shard_bounds.max_x = self.shard_bounds.min_x;
        }
        if self.shard_bounds.max_y < self.shard_bounds.min_y {
            self.shard_bounds.max_y = self.shard_bounds.min_y;
        }
        self.food_quota = food_quota;
        self.virus_quota = virus_quota;
    }

    pub fn set_ghost_entities(&mut self, src_shard_id: u16, list: Vec<GhostEntity>) {
        if list.is_empty() {
            self.ghost_by_shard.remove(&src_shard_id);
        } else {
            self.ghost_by_shard.insert(src_shard_id, list);
        }
    }

    pub fn clear_ghosts_except(&mut self, active_ids: &HashSet<u16>) {
        self.ghost_by_shard.retain(|k, _| active_ids.contains(k));
    }

    #[inline]
    fn alloc_entity_id(&mut self) -> EntityId {
        let id = self.next_entity_id;
        self.next_entity_id += self.id_stride.max(1);
        id
    }

    pub fn add_player(&mut self, name: impl Into<String>, is_bot: bool) -> PlayerId {
        let id = self.next_player_id;
        self.next_player_id += self.id_stride.max(1);
        let token = self.game_rng.next_u64();
        let cx = self.cfg.width * 0.5;
        let cy = self.cfg.height * 0.5;
        self.players.insert(
            id,
            PlayerState {
                id,
                name: name.into(),
                is_bot,
                connected: true,
                disconnected_at_sec: None,
                spectate: false,
                target_x: cx,
                target_y: cy,
                last_eject_sec: None,
                pending_split: false,
                pending_eject: false,
                cell_ids: Vec::new(),
                cell_indices: Vec::new(),
                reconnect_token: token,
                alive_prev: false,
                last_migrated_sec: -10.0,
            },
        );
        id
    }

    pub fn remove_player(&mut self, player_id: PlayerId) {
        if let Some(p) = self.players.remove(&player_id) {
            let mut removed_any = false;
            for idx in p.cell_indices {
                if let Some(e) = self.entities.get_mut(idx) {
                    if !e.removed {
                        e.removed = true;
                        removed_any = true;
                    }
                }
            }
            if removed_any {
                self.grid_dirty = true;
            }
        }
    }

    pub fn spawn_player(
        &mut self,
        player_id: PlayerId,
        spawn_target: Option<(f64, f64)>,
        mass_override: Option<f64>,
    ) -> Option<EntityId> {
        if !self.players.contains_key(&player_id) {
            return None;
        }
        let mass = mass_override.unwrap_or(self.cfg.player_start_mass);
        let radius = mass_to_radius(mass);
        let (x, y) = self.find_safe_spawn(radius, spawn_target);
        let id = self.spawn_player_cell_at(player_id, x, y, mass, 0.0);
        if let Some(p) = self.players.get_mut(&player_id) {
            p.target_x = x;
            p.target_y = y;
            p.spectate = false;
            p.alive_prev = true;
        }
        Some(id)
    }

    pub fn spawn_player_cell_at(
        &mut self,
        player_id: PlayerId,
        x: f64,
        y: f64,
        mass: f64,
        invuln_sec: f64,
    ) -> EntityId {
        let id = self.alloc_entity_id();
        let radius = mass_to_radius(mass);
        let invuln_until = if invuln_sec > 0.0 {
            self.sim_time + invuln_sec
        } else {
            0.0
        };
        let entity = Entity {
            id,
            kind: EntityKind::Player {
                owner: player_id,
                born_sec: self.sim_time,
                can_remerge: false,
                invuln_until,
            },
            x,
            y,
            mass,
            radius,
            boost_dist: 0.0,
            boost_dx: 0.0,
            boost_dy: 0.0,
            removed: false,
        };
        let idx = self.entities.len();
        self.entities.push(entity);
        if !self.grid_dirty {
            self.grid.insert_one(idx, &self.entities[idx]);
        }
        if let Some(p) = self.players.get_mut(&player_id) {
            p.cell_ids.push(id);
            p.cell_indices.push(idx);
            p.alive_prev = true;
        }
        id
    }

    pub fn spawn_food_at(&mut self, x: f64, y: f64, mass: f64, extra: bool) -> EntityId {
        let id = self.alloc_entity_id();
        self.entities.push(Entity {
            id,
            kind: EntityKind::Food { extra },
            x,
            y,
            mass,
            radius: mass_to_radius(mass),
            boost_dist: 0.0,
            boost_dx: 0.0,
            boost_dy: 0.0,
            removed: false,
        });
        if !extra {
            self.natural_food_count += 1;
        } else {
            self.extra_food_count += 1;
        }
        id
    }

    pub fn spawn_natural_food(&mut self) -> EntityId {
        let x = self
            .food_rng
            .range_f64(self.shard_bounds.min_x, self.shard_bounds.max_x);
        let y = self
            .food_rng
            .range_f64(self.shard_bounds.min_y, self.shard_bounds.max_y);
        let mass = if self.cfg.food_mass_grow {
            self.food_rng
                .range_f64(self.cfg.food_min_mass, self.cfg.food_max_mass)
        } else {
            self.cfg.food_min_mass
        };
        self.spawn_food_at(x, y, mass, false)
    }

    pub fn spawn_virus_at(
        &mut self,
        x: f64,
        y: f64,
        mass: f64,
        subtype: VirusSubtype,
    ) -> EntityId {
        let id = self.alloc_entity_id();
        self.entities.push(Entity {
            id,
            kind: EntityKind::Virus {
                subtype,
                feeder_acc_sec: 0.0,
            },
            x,
            y,
            mass,
            radius: mass_to_radius(mass),
            boost_dist: 0.0,
            boost_dx: 0.0,
            boost_dy: 0.0,
            removed: false,
        });
        self.virus_count += 1;
        id
    }

    pub fn spawn_natural_virus(&mut self) -> Option<EntityId> {
        if self.virus_count >= self.cfg.virus_natural_max_amount {
            return None;
        }
        let subtype_idx = self.virus_rng.weighted_index(&self.cfg.virus_weights);
        let subtype = VirusSubtype::from_index(subtype_idx);
        let mass = if subtype == VirusSubtype::Feeder {
            self.cfg.feeder_min_mass
        } else {
            self.cfg.virus_min_mass
        };
        let radius = mass_to_radius(mass);
        let (x, y) = self.find_safe_spawn(radius, None);
        Some(self.spawn_virus_at(x, y, mass, subtype))
    }

    pub fn spawn_ejected_at(&mut self, x: f64, y: f64, mass: f64) -> EntityId {
        let id = self.alloc_entity_id();
        self.entities.push(Entity {
            id,
            kind: EntityKind::Ejected,
            x,
            y,
            mass,
            radius: mass_to_radius(mass),
            boost_dist: 0.0,
            boost_dx: 0.0,
            boost_dy: 0.0,
            removed: false,
        });
        id
    }

    pub fn set_player_input(&mut self, player_id: PlayerId, target_x: f64, target_y: f64) {
        if let Some(p) = self.players.get_mut(&player_id) {
            p.target_x = target_x.clamp(0.0, self.cfg.width);
            p.target_y = target_y.clamp(0.0, self.cfg.height);
        }
    }

    pub fn request_split(&mut self, player_id: PlayerId) {
        if let Some(p) = self.players.get_mut(&player_id) {
            p.pending_split = true;
        }
    }

    pub fn request_eject(&mut self, player_id: PlayerId) {
        if let Some(p) = self.players.get_mut(&player_id) {
            p.pending_eject = true;
        }
    }

    pub fn mark_disconnected(&mut self, player_id: PlayerId) {
        if let Some(p) = self.players.get_mut(&player_id) {
            p.connected = false;
            p.disconnected_at_sec = Some(self.sim_time);
        }
    }

    pub fn reconnect_with_token(&mut self, token: u64) -> Option<PlayerId> {
        if token == 0 {
            return None;
        }
        for p in self.players.values_mut() {
            if p.reconnect_token == token {
                p.connected = true;
                p.disconnected_at_sec = None;
                return Some(p.id);
            }
        }
        None
    }

    pub fn player_total_mass(&self, player_id: PlayerId) -> f64 {
        let Some(p) = self.players.get(&player_id) else {
            return 0.0;
        };
        let mut sum = 0.0;
        for &idx in &p.cell_indices {
            if let Some(e) = self.entities.get(idx) {
                if !e.removed {
                    sum += e.mass;
                }
            }
        }
        sum
    }

    pub fn player_cell_count(&self, player_id: PlayerId) -> usize {
        let Some(p) = self.players.get(&player_id) else {
            return 0;
        };
        let mut cnt = 0usize;
        for &idx in &p.cell_indices {
            if let Some(e) = self.entities.get(idx) {
                if !e.removed {
                    cnt += 1;
                }
            }
        }
        cnt
    }

    pub fn find_safe_spawn(&mut self, radius: f64, near_target: Option<(f64, f64)>) -> (f64, f64) {
        self.ensure_grid();
        let margin_edge = radius.min(self.cfg.width * 0.45).min(self.cfg.height * 0.45);
        let global_min_x = margin_edge;
        let global_max_x = (self.cfg.width - margin_edge).max(global_min_x);
        let global_min_y = margin_edge;
        let global_max_y = (self.cfg.height - margin_edge).max(global_min_y);
        let (min_x, max_x, min_y, max_y) = if near_target.is_some() {
            (global_min_x, global_max_x, global_min_y, global_max_y)
        } else {
            let sx0 = self.shard_bounds.min_x.max(global_min_x).min(global_max_x);
            let sx1 = self.shard_bounds.max_x.max(sx0).min(global_max_x);
            let sy0 = self.shard_bounds.min_y.max(global_min_y).min(global_max_y);
            let sy1 = self.shard_bounds.max_y.max(sy0).min(global_max_y);
            (sx0, sx1, sy0, sy1)
        };
        let safe_margin = 80.0;
        let search_r = radius + safe_margin + mass_to_radius(self.cfg.player_max_mass).max(1600.0);

        let mut buf = std::mem::take(&mut self.query_buf);
        let mut best_x = min_x + (max_x - min_x) * 0.5;
        let mut best_y = min_y + (max_y - min_y) * 0.5;
        let mut best_clearance = f64::NEG_INFINITY;

        // 1. Close random sampling (and expanding rings when spawning near a partner).
        match near_target {
            Some((tx, ty)) => {
                let cx = tx.clamp(min_x, max_x);
                let cy = ty.clamp(min_y, max_y);
                for attempt in 0..32 {
                    let (x, y) = if attempt == 0 {
                        (cx, cy)
                    } else {
                        (
                            (cx + self.game_rng.range_f64(-1000.0, 1000.0)).clamp(min_x, max_x),
                            (cy + self.game_rng.range_f64(-1000.0, 1000.0)).clamp(min_y, max_y),
                        )
                    };
                    let clr = self.min_spawn_clearance(x, y, radius, search_r, &mut buf);
                    if clr >= safe_margin {
                        self.query_buf = buf;
                        return (x, y);
                    }
                    if clr > best_clearance {
                        best_clearance = clr;
                        best_x = x;
                        best_y = y;
                    }
                }
                // Phase 1b: expanding rings around partner so giant/split partners never kick us to (0,0).
                for &dist in &[1400.0, 2000.0, 2800.0, 3800.0, 5200.0, 7200.0] {
                    let base = self.game_rng.range_f64(0.0, std::f64::consts::TAU);
                    for k in 0..12 {
                        let a = base + (k as f64) * (std::f64::consts::TAU / 12.0);
                        let x = (cx + dist * a.cos()).clamp(min_x, max_x);
                        let y = (cy + dist * a.sin()).clamp(min_y, max_y);
                        let clr = self.min_spawn_clearance(x, y, radius, search_r, &mut buf);
                        if clr >= safe_margin {
                            self.query_buf = buf;
                            return (x, y);
                        }
                        if clr > best_clearance {
                            best_clearance = clr;
                            best_x = x;
                            best_y = y;
                        }
                    }
                }
            }
            None => {
                for _ in 0..40 {
                    let x = self.game_rng.range_f64(min_x, max_x);
                    let y = self.game_rng.range_f64(min_y, max_y);
                    let clr = self.min_spawn_clearance(x, y, radius, search_r, &mut buf);
                    if clr >= safe_margin {
                        self.query_buf = buf;
                        return (x, y);
                    }
                    if clr > best_clearance {
                        best_clearance = clr;
                        best_x = x;
                        best_y = y;
                    }
                }
            }
        }

        // 2. Unbiased 8x8 coarse grid fallback.
        let grid_n = 8usize;
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        if let Some((tx, ty)) = near_target {
            let mut best_safe: Option<(f64, f64, f64)> = None;
            for gy in 0..grid_n {
                let fy = (gy as f64 + 0.5) / (grid_n as f64);
                let y = min_y + fy * span_y;
                for gx in 0..grid_n {
                    let fx = (gx as f64 + 0.5) / (grid_n as f64);
                    let x = min_x + fx * span_x;
                    let clr = self.min_spawn_clearance(x, y, radius, search_r, &mut buf);
                    if clr >= safe_margin {
                        let d2 = (x - tx) * (x - tx) + (y - ty) * (y - ty);
                        if best_safe.is_none_or(|(bd2, _, _)| d2 < bd2) {
                            best_safe = Some((d2, x, y));
                        }
                    }
                    if clr > best_clearance {
                        best_clearance = clr;
                        best_x = x;
                        best_y = y;
                    }
                }
            }
            if let Some((_, sx, sy)) = best_safe {
                self.query_buf = buf;
                return (sx, sy);
            }
        } else {
            let total = grid_n * grid_n;
            let start = (self.game_rng.next_u64() as usize) % total;
            for step in 0..total {
                let idx = (start + step * 17) % total;
                let gx = idx % grid_n;
                let gy = idx / grid_n;
                let fx = (gx as f64 + 0.5) / (grid_n as f64);
                let fy = (gy as f64 + 0.5) / (grid_n as f64);
                let x = min_x + fx * span_x;
                let y = min_y + fy * span_y;
                let clr = self.min_spawn_clearance(x, y, radius, search_r, &mut buf);
                if clr >= safe_margin {
                    self.query_buf = buf;
                    return (x, y);
                }
                if clr > best_clearance {
                    best_clearance = clr;
                    best_x = x;
                    best_y = y;
                }
            }
        }

        self.query_buf = buf;
        (best_x, best_y)
    }

    fn min_spawn_clearance(
        &mut self,
        x: f64,
        y: f64,
        radius: f64,
        search_r: f64,
        buf: &mut Vec<usize>,
    ) -> f64 {
        self.grid
            .query_aabb(x - search_r, y - search_r, x + search_r, y + search_r, buf);
        let mut min_clr = f64::INFINITY;
        for &idx in buf.iter() {
            let Some(e) = self.entities.get(idx) else {
                continue;
            };
            if e.removed
                || !matches!(
                    e.kind,
                    EntityKind::Player { .. } | EntityKind::Virus { .. }
                )
            {
                continue;
            }
            let dx = e.x - x;
            let dy = e.y - y;
            let clr = (dx * dx + dy * dy).sqrt() - (e.radius + radius);
            if clr < min_clr {
                min_clr = clr;
            }
        }
        min_clr
    }

    pub fn step(&mut self) {
        let dt = self.cfg.dt();
        self.sim_time += dt;
        self.tick += 1;

        // 1. Handle disconnected players timeout
        let mut timed_out_players = Vec::new();
        for p in self.players.values() {
            if !p.connected {
                if let Some(at) = p.disconnected_at_sec {
                    if self.sim_time - at >= self.cfg.player_disconnect_sec {
                        timed_out_players.push(p.id);
                    }
                }
            }
        }
        for pid in timed_out_players {
            self.remove_player(pid);
        }

        // 2. Process pending player split/eject actions
        let action_ids: Vec<(PlayerId, bool, bool, f64, f64)> = self
            .players
            .values_mut()
            .filter_map(|p| {
                if !p.connected || (!p.pending_split && !p.pending_eject) {
                    return None;
                }
                let do_split = p.pending_split;
                let do_eject = p.pending_eject;
                p.pending_split = false;
                p.pending_eject = false;
                Some((p.id, do_split, do_eject, p.target_x, p.target_y))
            })
            .collect();

        for (pid, do_split, do_eject, tx, ty) in action_ids {
            if do_split {
                self.split_player_cells(pid, tx, ty);
            }
            if do_eject {
                self.eject_player_mass(pid, tx, ty);
            }
        }

        // 3. Move players, apply boost & decay, update remerge, check auto-split
        let boost_frac = 1.0 - (8.0_f64 / 9.0_f64).powf(dt / 0.04);
        #[allow(clippy::manual_is_multiple_of)]
        let do_decay = self.tick % (self.cfg.tick_rate as u64) == 0;
        let max_size_r = mass_to_radius(self.cfg.player_max_mass);
        let mut auto_splits = std::mem::take(&mut self.auto_splits_buf);
        auto_splits.clear();

        let len = self.entities.len();
        for i in 0..len {
            if self.entities[i].removed {
                continue;
            }
            let (kind, x, y, r, mass, boost_dist, boost_dx, boost_dy) = {
                let e = &self.entities[i];
                (
                    e.kind,
                    e.x,
                    e.y,
                    e.radius,
                    e.mass,
                    e.boost_dist,
                    e.boost_dx,
                    e.boost_dy,
                )
            };

            let mut nx = x;
            let mut ny = y;
            let mut nbd = boost_dist;
            let nbx = boost_dx;
            let nby = boost_dy;

            match kind {
                EntityKind::Player {
                    owner,
                    born_sec,
                    can_remerge: _,
                    invuln_until,
                } => {
                    if let Some(p) = self.players.get(&owner) {
                        if p.connected {
                            let dx = p.target_x - nx;
                            let dy = p.target_y - ny;
                            let dist = (dx * dx + dy * dy).sqrt();
                            if dist > 0.0 {
                                let max_step =
                                    2.2 * r.powf(-0.45) * 1000.0 * self.cfg.player_speed * dt;
                                let step = dist.min(max_step);
                                nx += (dx / dist) * step;
                                ny += (dy / dist) * step;
                            }
                        }
                    }

                    if nbd >= 0.5 {
                        let step = nbd * boost_frac;
                        nbd -= step;
                        nx += nbx * step;
                        ny += nby * step;
                    } else {
                        nbd = 0.0;
                    }

                    // Decay (1 Hz cadence matching MOE Server.js:559-560, 612-621)
                    let mut new_mass = mass;
                    if do_decay && self.cfg.player_decay_rate > 0.0 && mass > self.cfg.player_min_mass {
                        let rate = if self.cfg.player_decay_cap > 0.0
                            && mass > self.cfg.player_decay_cap
                        {
                            (self.cfg.player_decay_rate * 10.0).min(0.999)
                        } else {
                            self.cfg.player_decay_rate
                        };
                        new_mass = (mass * (1.0 - rate)).max(self.cfg.player_min_mass);
                    }

                    let age_sec = self.sim_time - born_sec;
                    let new_can_remerge = if self.cfg.player_recombine_sec == 0.0 {
                        nbd < 100.0
                    } else {
                        let req = self.cfg.player_recombine_sec.max(r * 0.2);
                        age_sec >= req
                    };

                    let e = &mut self.entities[i];
                    e.x = nx;
                    e.y = ny;
                    e.boost_dist = nbd;
                    e.boost_dx = nbx;
                    e.boost_dy = nby;
                    e.set_mass(new_mass);
                    e.kind = EntityKind::Player {
                        owner,
                        born_sec,
                        can_remerge: new_can_remerge,
                        invuln_until,
                    };
                    self.clamp_border(i);

                    if self.entities[i].radius >= max_size_r {
                        auto_splits.push((i, owner));
                    }
                }
                EntityKind::Virus {
                    subtype,
                    mut feeder_acc_sec,
                } => {
                    if nbd >= 0.5 {
                        let step = nbd * boost_frac;
                        nbd -= step;
                        nx += nbx * step;
                        ny += nby * step;
                    } else {
                        nbd = 0.0;
                    }

                    let interval = if subtype == VirusSubtype::Feeder {
                        feeder_acc_sec += dt;
                        if mass > self.cfg.feeder_min_mass + 1e-6 {
                            self.cfg.feeder_spawn_interval_sec.min(0.08)
                        } else {
                            self.cfg.feeder_spawn_interval_sec.max(0.5)
                        }
                    } else {
                        feeder_acc_sec = 0.0;
                        f64::INFINITY
                    };

                    let e = &mut self.entities[i];
                    e.x = nx;
                    e.y = ny;
                    e.boost_dist = nbd;
                    e.boost_dx = nbx;
                    e.boost_dy = nby;
                    e.kind = EntityKind::Virus {
                        subtype,
                        feeder_acc_sec,
                    };
                    self.clamp_border(i);

                    if subtype == VirusSubtype::Feeder && feeder_acc_sec >= interval {
                        self.feeder_emit_food(i, interval);
                    }
                }
                EntityKind::Ejected | EntityKind::Food { .. } => {
                    if nbd >= 0.5 {
                        let step = nbd * boost_frac;
                        nbd -= step;
                        nx += nbx * step;
                        ny += nby * step;
                        let e = &mut self.entities[i];
                        e.x = nx;
                        e.y = ny;
                        e.boost_dist = nbd;
                        e.boost_dx = nbx;
                        e.boost_dy = nby;
                        self.clamp_border(i);
                    }
                }
            }
        }

        // Handle auto-split
        for (idx, owner) in auto_splits.drain(..) {
            if self.entities[idx].removed {
                continue;
            }
            if self.player_cell_count(owner) >= self.cfg.player_max_cells
                || self.cfg.mobile_physics
            {
                self.entities[idx].set_mass(self.cfg.player_max_mass);
            } else {
                let (tx, ty) = self
                    .players
                    .get(&owner)
                    .map(|p| (p.target_x, p.target_y))
                    .unwrap_or((self.entities[idx].x, self.entities[idx].y));
                let dx = tx - self.entities[idx].x;
                let dy = ty - self.entities[idx].y;
                let angle = if dx * dx + dy * dy > 1e-6 {
                    dy.atan2(dx)
                } else {
                    0.0
                };
                let half = self.entities[idx].mass * 0.5;
                self.split_single_cell(idx, owner, angle, half, false);
            }
        }
        self.auto_splits_buf = auto_splits;

        // 4. Rebuild spatial grid & collect rigid/eat collisions
        self.rebuild_grid();
        self.eat_candidates.clear();
        let mut query = std::mem::take(&mut self.query_buf);
        let mut rigid_pairs = std::mem::take(&mut self.rigid_pairs_buf);
        rigid_pairs.clear();

        let len = self.entities.len();
        for i in 0..len {
            if self.entities[i].removed {
                continue;
            }
            let (ix, iy, ir, ikind) = (
                self.entities[i].x,
                self.entities[i].y,
                self.entities[i].radius,
                self.entities[i].kind,
            );
            // Skip static food as initiator
            if matches!(ikind, EntityKind::Food { .. }) {
                continue;
            }
            self.grid.query_aabb(ix - ir, iy - ir, ix + ir, iy + ir, &mut query);
            for &j in &query {
                if j == i || self.entities[j].removed {
                    continue;
                }
                let jkind = self.entities[j].kind;
                if j < i && !matches!(jkind, EntityKind::Food { .. }) {
                    continue;
                }
                let dx = self.entities[j].x - ix;
                let dy = self.entities[j].y - iy;
                let d = (dx * dx + dy * dy).sqrt();
                let sum_r = ir + self.entities[j].radius;
                if d >= sum_r {
                    continue;
                }

                // Rigid push checks:
                // 1) Same owner not yet ready to remerge (after 0.52s newborn grace)
                // 2) Blue (Push) virus with any player cell
                // 3) Ejected vs Ejected (when !mobile_physics)
                if let (
                    EntityKind::Player {
                        owner: o1,
                        born_sec: b1,
                        can_remerge: r1,
                        ..
                    },
                    EntityKind::Player {
                        owner: o2,
                        born_sec: b2,
                        can_remerge: r2,
                        ..
                    },
                ) = (ikind, jkind)
                {
                    if o1 == o2 {
                        let age1 = self.sim_time - b1;
                        let age2 = self.sim_time - b2;
                        let min_age = if self.cfg.mobile_physics { 0.04 } else { 0.52 };
                        if age1 < min_age || age2 < min_age {
                            continue;
                        }
                        if !r1 || !r2 {
                            rigid_pairs.push((i, j, 1.0));
                            continue;
                        }
                        self.eat_candidates.push((
                            self.entities[i].id,
                            self.entities[j].id,
                            i,
                            j,
                            d,
                        ));
                        continue;
                    }
                }

                if !self.cfg.mobile_physics
                    && matches!((ikind, jkind), (EntityKind::Ejected, EntityKind::Ejected))
                {
                    rigid_pairs.push((i, j, 1.0));
                    continue;
                }

                self.eat_candidates
                    .push((self.entities[i].id, self.entities[j].id, i, j, d));
            }
        }
        self.query_buf = query;

        // Resolve rigid pushes deterministically
        for (i, j, scale) in rigid_pairs.drain(..) {
            self.resolve_rigid_collision(i, j, scale);
        }
        self.rigid_pairs_buf = rigid_pairs;

        // Resolve eat collisions deterministically by sorted (hunter_id, prey_id)
        let mut cands = std::mem::take(&mut self.eat_candidates);
        for c in &mut cands {
            // Canonicalize so c.2 is the larger entity (hunter)
            if self.entities[c.2].radius < self.entities[c.3].radius {
                std::mem::swap(&mut c.2, &mut c.3);
            }
            c.0 = self.entities[c.2].id;
            c.1 = self.entities[c.3].id;
        }
        cands.sort_unstable_by_key(|c| (c.0, c.1));

        for (_, _, hunter_idx, prey_idx, dist) in cands.drain(..) {
            self.resolve_eat_collision(hunter_idx, prey_idx, dist);
        }
        self.eat_candidates = cands;

        // 5. Maintain natural food & virus quotas (per-shard when sharded)
        while self.natural_food_count < self.food_quota {
            self.spawn_natural_food();
        }
        let virus_target = self.virus_quota.min(self.cfg.virus_natural_max_amount);
        while self.virus_count < virus_target {
            if self.spawn_natural_virus().is_none() {
                break;
            }
        }

        // 6. Compact removed entities & refresh player cell lists
        self.compact_removed();
        self.grid_dirty = true;
    }

    fn clamp_border(&mut self, idx: usize) {
        let e = &mut self.entities[idx];
        let half_r = e.radius * 0.5;
        let max_x = (self.cfg.width - half_r).max(half_r);
        let max_y = (self.cfg.height - half_r).max(half_r);
        if e.x < half_r {
            e.x = half_r;
            e.boost_dx = e.boost_dx.abs();
        } else if e.x > max_x {
            e.x = max_x;
            e.boost_dx = -e.boost_dx.abs();
        }
        if e.y < half_r {
            e.y = half_r;
            e.boost_dy = e.boost_dy.abs();
        } else if e.y > max_y {
            e.y = max_y;
            e.boost_dy = -e.boost_dy.abs();
        }
    }

    fn resolve_rigid_collision(&mut self, i: usize, j: usize, scale: f64) {
        if self.entities[i].removed || self.entities[j].removed {
            return;
        }
        let px = self.entities[j].x - self.entities[i].x;
        let py = self.entities[j].y - self.entities[i].y;
        let d = (px * px + py * py).sqrt();
        let sum_r = self.entities[i].radius + self.entities[j].radius;
        let (nx, ny, push) = if d <= 1e-9 {
            (1.0, 0.0, sum_r * scale)
        } else {
            let p = (sum_r - d) / d * scale;
            if p <= 0.0 {
                return;
            }
            (px, py, p)
        };
        let m1 = self.entities[i].mass.max(1e-9);
        let m2 = self.entities[j].mass.max(1e-9);
        let m_sum = m1 + m2;
        let r1 = push * m1 / m_sum;
        let r2 = push * m2 / m_sum;
        self.entities[i].x -= nx * r2;
        self.entities[i].y -= ny * r2;
        self.entities[j].x += nx * r1;
        self.entities[j].y += ny * r1;
        self.clamp_border(i);
        self.clamp_border(j);
    }

    fn resolve_eat_collision(&mut self, hunter_idx: usize, prey_idx: usize, cached_dist: f64) {
        if self.entities[hunter_idx].removed || self.entities[prey_idx].removed {
            return;
        }
        let h_kind = self.entities[hunter_idx].kind;
        let p_kind = self.entities[prey_idx].kind;
        let h_r = self.entities[hunter_idx].radius;
        let p_r = self.entities[prey_idx].radius;

        // Recompute distance only if either could have moved? Using cached_dist matches MultiOgar eat phase.
        let _ = cached_dist;
        let dx = self.entities[hunter_idx].x - self.entities[prey_idx].x;
        let dy = self.entities[hunter_idx].y - self.entities[prey_idx].y;
        let d = (dx * dx + dy * dy).sqrt();
        let div = if self.cfg.mobile_physics { 20.0 } else { 3.0 };
        if d >= h_r - p_r / div {
            return;
        }

        // Rollback invulnerability: neither eats nor gets eaten
        if let EntityKind::Player { invuln_until, .. } = h_kind {
            if self.sim_time < invuln_until {
                return;
            }
        }
        if let EntityKind::Player { invuln_until, .. } = p_kind {
            if self.sim_time < invuln_until {
                return;
            }
        }

        // Determine if same-owner merge or normal eat
        let same_owner = matches!(
            (h_kind, p_kind),
            (
                EntityKind::Player { owner: o1, .. },
                EntityKind::Player { owner: o2, .. }
            ) if o1 == o2
        );

        if same_owner {
            let (born1, r1) = match h_kind {
                EntityKind::Player {
                    born_sec,
                    can_remerge,
                    ..
                } => (born_sec, can_remerge),
                _ => return,
            };
            let (born2, r2) = match p_kind {
                EntityKind::Player {
                    born_sec,
                    can_remerge,
                    ..
                } => (born_sec, can_remerge),
                _ => return,
            };
            if self.sim_time - born1 < 0.52 || self.sim_time - born2 < 0.52 || !r1 || !r2 {
                return;
            }
            let gain = self.entities[prey_idx].mass;
            let new_mass = self.entities[hunter_idx].mass + gain;
            self.entities[hunter_idx].set_mass(new_mass);
            self.remove_entity(prey_idx);
            return;
        }

        // Radius eat ratio check
        if h_r < p_r * self.cfg.eat_ratio {
            return;
        }

        // Species eat rules
        match (h_kind, p_kind) {
            (EntityKind::Player { owner, .. }, EntityKind::Food { .. }) => {
                let gain = self.entities[prey_idx].mass;
                let new_mass = self.entities[hunter_idx].mass + gain;
                self.entities[hunter_idx].set_mass(new_mass);
                self.remove_entity(prey_idx);
                let _ = owner;
            }
            (EntityKind::Player { .. }, EntityKind::Ejected) => {
                let gain = self.entities[prey_idx].mass;
                let new_mass = self.entities[hunter_idx].mass + gain;
                self.entities[hunter_idx].set_mass(new_mass);
                self.remove_entity(prey_idx);
            }
            (EntityKind::Player { .. }, EntityKind::Player { .. }) => {
                let no_grow = !self.cfg.player_bot_grow && h_r >= 250.0 && p_r <= 41.0;
                if !no_grow {
                    let gain = self.entities[prey_idx].mass;
                    let new_mass = self.entities[hunter_idx].mass + gain;
                    self.entities[hunter_idx].set_mass(new_mass);
                }
                self.remove_entity(prey_idx);
            }
            (
                EntityKind::Player { owner, .. },
                EntityKind::Virus { .. },
            ) => {
                let gain = self.entities[prey_idx].mass;
                let new_mass = self.entities[hunter_idx].mass + gain;
                self.entities[hunter_idx].set_mass(new_mass);
                self.remove_entity(prey_idx);
                self.pop_player_cell_by_virus(hunter_idx, owner);
            }
            (
                EntityKind::Virus {
                    subtype: VirusSubtype::Split,
                    ..
                },
                EntityKind::Ejected,
            ) => {
                if self.virus_count < self.cfg.virus_max_amount {
                    let gain = self.entities[prey_idx].mass;
                    let angle = self.entities[prey_idx]
                        .boost_dy
                        .atan2(self.entities[prey_idx].boost_dx);
                    let new_mass = self.entities[hunter_idx].mass + gain;
                    self.remove_entity(prey_idx);
                    self.entities[hunter_idx].set_mass(new_mass);
                    if new_mass >= self.cfg.virus_max_mass {
                        self.entities[hunter_idx].set_mass(self.cfg.virus_min_mass);
                        let (vx, vy) = (self.entities[hunter_idx].x, self.entities[hunter_idx].y);
                        let new_id = self.spawn_virus_at(
                            vx,
                            vy,
                            self.cfg.virus_min_mass,
                            VirusSubtype::Split,
                        );
                        if let Some(v) = self.entities.iter_mut().find(|e| e.id == new_id) {
                            v.set_boost(self.cfg.virus_shoot_speed, angle);
                        }
                    }
                }
            }
            (
                EntityKind::Virus {
                    subtype: VirusSubtype::Push,
                    ..
                },
                EntityKind::Ejected,
            ) => {
                let angle = self.entities[prey_idx]
                    .boost_dy
                    .atan2(self.entities[prey_idx].boost_dx);
                self.remove_entity(prey_idx);
                self.entities[hunter_idx].set_mass(self.cfg.virus_min_mass);
                self.entities[hunter_idx]
                    .set_boost(self.cfg.virus_shoot_speed * self.cfg.virus_push_scale, angle);
            }
            (
                EntityKind::Virus {
                    subtype: VirusSubtype::Feeder,
                    ..
                },
                EntityKind::Food { .. }
                | EntityKind::Ejected
                | EntityKind::Player { .. }
                | EntityKind::Virus { .. },
            ) => {
                let max_m = self.cfg.feeder_max_mass;
                let is_food = matches!(p_kind, EntityKind::Food { .. });
                let gain = self.entities[prey_idx].mass;
                if max_m == 0.0 || self.entities[hunter_idx].mass < max_m {
                    let new_mass = self.entities[hunter_idx].mass + gain;
                    self.entities[hunter_idx].set_mass(new_mass);
                } else if !is_food {
                    return;
                }
                self.remove_entity(prey_idx);
            }
            _ => {}
        }
    }

    fn remove_entity(&mut self, idx: usize) {
        if self.entities[idx].removed {
            return;
        }
        self.entities[idx].removed = true;
        match self.entities[idx].kind {
            EntityKind::Food { extra: false } => {
                self.natural_food_count = self.natural_food_count.saturating_sub(1);
            }
            EntityKind::Food { extra: true } => {
                self.extra_food_count = self.extra_food_count.saturating_sub(1);
            }
            EntityKind::Virus { .. } => {
                self.virus_count = self.virus_count.saturating_sub(1);
            }
            _ => {}
        }
    }

    fn feeder_emit_food(&mut self, virus_idx: usize, interval: f64) {
        let (vx, vy, mut vmass, subtype) = {
            let e = &self.entities[virus_idx];
            match e.kind {
                EntityKind::Virus { subtype, .. } => (e.x, e.y, e.mass, subtype),
                _ => return,
            }
        };
        let food_r = mass_to_radius(self.cfg.food_min_mass);
        let extra_cap = (self.cfg.food_amount / 4).max(200);
        let excess = (vmass - self.cfg.feeder_min_mass).max(0.0);
        if excess <= 1e-6 {
            if self.extra_food_count < extra_cap {
                let vr = mass_to_radius(vmass);
                let spawn_r = vr + food_r + 2.0;
                let angle = self.game_rng.range_f64(0.0, TAU);
                let fx = (vx + angle.cos() * spawn_r).clamp(0.0, self.cfg.width);
                let fy = (vy + angle.sin() * spawn_r).clamp(0.0, self.cfg.height);
                let fid = self.spawn_food_at(fx, fy, self.cfg.food_min_mass, true);
                let boost = self.game_rng.range_f64(40.0, 85.0);
                if let Some(f) = self.entities.iter_mut().find(|e| e.id == fid) {
                    f.set_boost(boost, angle);
                }
            }
        } else {
            let amount = self.cfg.feeder_spawn_amount + ((excess / 500.0).floor() as usize).min(4);
            let vr = mass_to_radius(vmass);
            let spawn_r = vr + food_r + 2.0;
            for _ in 0..amount {
                if self.extra_food_count >= extra_cap {
                    break;
                }
                let angle = self.game_rng.range_f64(0.0, TAU);
                let fx = (vx + angle.cos() * spawn_r).clamp(0.0, self.cfg.width);
                let fy = (vy + angle.sin() * spawn_r).clamp(0.0, self.cfg.height);
                let fid = self.spawn_food_at(fx, fy, self.cfg.food_min_mass, true);
                let boost = self.game_rng.range_f64(40.0, 85.0);
                if let Some(f) = self.entities.iter_mut().find(|e| e.id == fid) {
                    f.set_boost(boost, angle);
                }
            }
            let base_cost = self.cfg.food_min_mass * 2.0 * (self.cfg.feeder_spawn_amount as f64);
            let prop_shrink = excess * 0.12 * interval;
            vmass = (vmass - base_cost - prop_shrink).max(self.cfg.feeder_min_mass);
        }
        let v = &mut self.entities[virus_idx];
        v.set_mass(vmass);
        v.kind = EntityKind::Virus {
            subtype,
            feeder_acc_sec: 0.0,
        };
    }

    fn pop_player_cell_by_virus(&mut self, cell_idx: usize, owner: PlayerId) {
        let max_cells = if self.cfg.virus_max_cells == 0 {
            self.cfg.player_max_cells
        } else {
            self.cfg.virus_max_cells
        };
        let cur_cells = self.player_cell_count(owner);
        if cur_cells >= max_cells {
            return;
        }
        let mut cells_left = max_cells - cur_cells;
        let split_min = self.cfg.virus_max_popped_mass;
        let cell_mass = self.entities[cell_idx].mass;
        let mut splits: Vec<f64> = Vec::new();

        if self.cfg.virus_equal_pop_size {
            let count = ((cell_mass / split_min).floor() as usize).min(cells_left);
            if count == 0 {
                return;
            }
            let piece = cell_mass / ((1 + count) as f64);
            splits.resize(count, piece);
        } else if cell_mass / (cells_left as f64) < split_min {
            // Powers of 2 monotone splits (Virus.js:46-56)
            let mut count = 2usize;
            let mut piece = cell_mass / (count as f64);
            while piece > split_min && count * 2 < cells_left {
                count *= 2;
                piece = cell_mass / (count as f64);
            }
            let piece = cell_mass / ((count + 1) as f64);
            splits.resize(count, piece);
        } else {
            // Half-half splits (Virus.js:57-71)
            let mut split_mass = cell_mass * 0.5;
            let mut mass_left = cell_mass * 0.5;
            while cells_left > 0 {
                if mass_left / (cells_left as f64) < split_min {
                    let even = mass_left / (cells_left as f64);
                    while cells_left > 0 {
                        splits.push(even);
                        cells_left -= 1;
                    }
                    break;
                }
                while split_mass >= mass_left && cells_left > 0 {
                    split_mass *= 0.5;
                }
                splits.push(split_mass);
                mass_left -= split_mass;
                cells_left -= 1;
            }
        }

        for m in splits {
            let angle = self.game_rng.range_f64(0.0, TAU);
            self.split_single_cell(cell_idx, owner, angle, m, true);
        }
    }

    fn split_player_cells(&mut self, player_id: PlayerId, target_x: f64, target_y: f64) {
        let mut to_split: Vec<usize> = self
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                !e.removed && matches!(e.kind, EntityKind::Player { owner, .. } if owner == player_id)
            })
            .map(|(i, _)| i)
            .collect();
        to_split.sort_unstable_by_key(|&i| self.entities[i].id);

        for idx in to_split {
            if self.player_cell_count(player_id) >= self.cfg.player_max_cells {
                break;
            }
            let m = self.entities[idx].mass;
            if m < self.cfg.player_min_split_mass {
                continue;
            }
            let dx = target_x - self.entities[idx].x;
            let dy = target_y - self.entities[idx].y;
            let angle = if dx * dx + dy * dy < 1.0 {
                0.0
            } else {
                dy.atan2(dx)
            };
            self.split_single_cell(idx, player_id, angle, m * 0.5, false);
        }
    }

    fn split_single_cell(
        &mut self,
        parent_idx: usize,
        owner: PlayerId,
        angle: f64,
        split_mass: f64,
        is_virus_pop: bool,
    ) -> Option<EntityId> {
        let parent_mass = self.entities[parent_idx].mass;
        let remain = parent_mass - split_mass;
        if remain <= 0.0 || remain < self.cfg.player_min_mass - 1e-6 {
            return None;
        }
        let (px, py) = (self.entities[parent_idx].x, self.entities[parent_idx].y);
        self.entities[parent_idx].set_mass(remain.max(self.cfg.player_min_mass));

        let new_r = mass_to_radius(split_mass);
        let speed = if is_virus_pop && self.cfg.virus_pop_split_speed > 0.0 {
            self.cfg.virus_pop_split_speed
        } else {
            self.cfg.split_speed
        };
        let boost = speed * new_r.powf(0.0122);
        let new_id = self.alloc_entity_id();
        let mut child = Entity {
            id: new_id,
            kind: EntityKind::Player {
                owner,
                born_sec: self.sim_time,
                can_remerge: false,
                invuln_until: 0.0,
            },
            x: px,
            y: py,
            mass: split_mass,
            radius: new_r,
            boost_dist: 0.0,
            boost_dx: 0.0,
            boost_dy: 0.0,
            removed: false,
        };
        child.set_boost(boost, angle);
        let idx = self.entities.len();
        self.entities.push(child);
        if let Some(p) = self.players.get_mut(&owner) {
            p.cell_ids.push(new_id);
            p.cell_indices.push(idx);
        }
        Some(new_id)
    }

    fn eject_player_mass(&mut self, player_id: PlayerId, target_x: f64, target_y: f64) {
        if let Some(p) = self.players.get_mut(&player_id) {
            if let Some(last) = p.last_eject_sec {
                if self.sim_time - last < self.cfg.eject_cooldown_sec - 1e-9 {
                    return;
                }
            }
            p.last_eject_sec = Some(self.sim_time);
        } else {
            return;
        }

        let cells: Vec<usize> = self
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                !e.removed && matches!(e.kind, EntityKind::Player { owner, .. } if owner == player_id)
            })
            .map(|(i, _)| i)
            .collect();

        for idx in cells {
            let m = self.entities[idx].mass;
            if m < self.cfg.player_min_eject_mass {
                continue;
            }
            let remain = m - self.cfg.eject_cost;
            if remain < self.cfg.player_min_mass - 1e-6 {
                continue;
            }
            let (px, py, pr) = (
                self.entities[idx].x,
                self.entities[idx].y,
                self.entities[idx].radius,
            );
            self.entities[idx].set_mass(remain.max(self.cfg.player_min_mass));

            let dx = target_x - px;
            let dy = target_y - py;
            let dist = (dx * dx + dy * dy).sqrt();
            let (ux, uy) = if dist > 1.0 {
                (dx / dist, dy / dist)
            } else {
                (1.0, 0.0)
            };
            let spawn_x = (px + ux * pr).clamp(0.0, self.cfg.width);
            let spawn_y = (py + uy * pr).clamp(0.0, self.cfg.height);
            let angle = uy.atan2(ux) + self.game_rng.range_f64(-0.3, 0.3);

            if self.cfg.eject_virus && self.virus_count < self.cfg.virus_max_amount {
                let _vid = self.spawn_virus_at(
                    spawn_x,
                    spawn_y,
                    self.cfg.eject_mass,
                    VirusSubtype::Split,
                );
                if let Some(v) = self.entities.last_mut() {
                    v.set_boost(self.cfg.eject_speed, angle);
                }
            } else {
                let _eid = self.spawn_ejected_at(spawn_x, spawn_y, self.cfg.eject_mass);
                if let Some(e) = self.entities.last_mut() {
                    e.set_boost(self.cfg.eject_speed, angle);
                }
            }
        }
    }

    fn compact_removed(&mut self) {
        if !self.entities.iter().any(|e| e.removed) {
            return;
        }
        self.entities.retain(|e| !e.removed);
        for p in self.players.values_mut() {
            p.cell_ids.clear();
            p.cell_indices.clear();
        }
        for (idx, e) in self.entities.iter().enumerate() {
            if let EntityKind::Player { owner, .. } = e.kind {
                if let Some(p) = self.players.get_mut(&owner) {
                    p.cell_ids.push(e.id);
                    p.cell_indices.push(idx);
                }
            }
        }
        for p in self.players.values_mut() {
            p.alive_prev = !p.cell_ids.is_empty();
        }
    }

    pub fn player_area_ratio(&self) -> f64 {
        let map_area = (self.cfg.width * self.cfg.height).max(1.0);
        let mut cell_area = 0.0f64;
        for e in &self.entities {
            if e.removed {
                continue;
            }
            if matches!(e.kind, EntityKind::Player { .. }) {
                cell_area += std::f64::consts::PI * e.radius * e.radius;
            }
        }
        (cell_area / map_area).max(0.0)
    }

    pub fn max_player_area_ratio(&self) -> f64 {
        let map_area = (self.cfg.width * self.cfg.height).max(1.0);
        let mut by_owner: BTreeMap<PlayerId, f64> = BTreeMap::new();
        for e in &self.entities {
            if e.removed {
                continue;
            }
            if let EntityKind::Player { owner, .. } = e.kind {
                *by_owner.entry(owner).or_insert(0.0) += std::f64::consts::PI * e.radius * e.radius;
            }
        }
        let max_area = by_owner.values().copied().fold(0.0f64, f64::max);
        (max_area / map_area).max(0.0)
    }

    pub fn can_safely_spawn(&mut self, radius: f64) -> bool {
        self.ensure_grid();
        let margin_edge = radius.min(self.cfg.width * 0.45).min(self.cfg.height * 0.45);
        let min_x = margin_edge;
        let max_x = (self.cfg.width - margin_edge).max(min_x);
        let min_y = margin_edge;
        let max_y = (self.cfg.height - margin_edge).max(min_y);
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let search_r = radius + 80.0 + mass_to_radius(self.cfg.player_max_mass).max(1600.0);
        let mut buf = std::mem::take(&mut self.query_buf);
        let grid_n = 10usize;
        let mut found = false;
        'outer: for gy in 0..grid_n {
            let y = min_y + ((gy as f64 + 0.5) / grid_n as f64) * span_y;
            for gx in 0..grid_n {
                let x = min_x + ((gx as f64 + 0.5) / grid_n as f64) * span_x;
                if self.min_spawn_clearance(x, y, radius, search_r, &mut buf) >= 0.0 {
                    found = true;
                    break 'outer;
                }
            }
        }
        self.query_buf = buf;
        found
    }

    pub fn extract_migrations(
        &mut self,
        shards: &[ShardAssignment],
        my_shard_id: u16,
        hysteresis: f64,
        migrate_all_loose: bool,
    ) -> HashMap<u16, MigrationBatch> {
        let mut batches: HashMap<u16, MigrationBatch> = HashMap::new();
        if shards.len() <= 1 {
            return batches;
        }
        let my_bounds = self.shard_bounds;
        let find_target = |x: f64, y: f64| -> Option<u16> {
            for s in shards {
                if s.bounds.contains(x, y) {
                    return Some(s.id);
                }
            }
            shards
                .iter()
                .min_by(|a, b| {
                    a.bounds
                        .sq_dist_to_point(x, y)
                        .total_cmp(&b.bounds.sq_dist_to_point(x, y))
                        .then_with(|| a.id.cmp(&b.id))
                })
                .map(|s| s.id)
        };

        // Gather lower-ID ghost player cells for deterministic collision-boundary safety pull.
        let mut lower_ghost_players: Vec<(f64, f64, f64, u16)> = Vec::new();
        for (&src_id, glist) in &self.ghost_by_shard {
            if src_id >= my_shard_id {
                continue;
            }
            if !shards.iter().any(|s| s.id == src_id) {
                continue;
            }
            for g in glist {
                if let EntityKind::Player { owner, .. } = g.kind {
                    // Never pull toward a stale ghost of a player we already own locally.
                    if self.players.contains_key(&owner) {
                        continue;
                    }
                    lower_ghost_players.push((g.x, g.y, g.radius, src_id));
                }
            }
        }

        const PULL_MARGIN: f64 = 160.0;
        let mut move_players: Vec<(PlayerId, u16)> = Vec::new();
        for (&pid, p) in &self.players {
            let mut sx = 0.0;
            let mut sy = 0.0;
            let mut cnt = 0usize;
            let mut pull_target: Option<u16> = None;
            for &idx in &p.cell_indices {
                if let Some(e) = self.entities.get(idx) {
                    if e.removed {
                        continue;
                    }
                    sx += e.x;
                    sy += e.y;
                    cnt += 1;
                    if !lower_ghost_players.is_empty() {
                        for &(gx, gy, gr, src_id) in &lower_ghost_players {
                            let dx = e.x - gx;
                            let dy = e.y - gy;
                            let thr = e.radius + gr + PULL_MARGIN;
                            if dx * dx + dy * dy <= thr * thr {
                                pull_target = Some(match pull_target {
                                    Some(cur) => cur.min(src_id),
                                    None => src_id,
                                });
                            }
                        }
                    }
                }
            }
            if cnt == 0 {
                continue;
            }
            let cx = sx / (cnt as f64);
            let cy = sy / (cnt as f64);
            let dst = if let Some(pt) = pull_target {
                Some(pt)
            } else if !my_bounds.contains_expanded(cx, cy, hysteresis)
                && (migrate_all_loose || self.sim_time - p.last_migrated_sec >= 0.35)
            {
                find_target(cx, cy)
            } else {
                None
            };
            if let Some(target_id) = dst {
                if target_id != my_shard_id && shards.iter().any(|s| s.id == target_id) {
                    move_players.push((pid, target_id));
                }
            }
        }

        let mut migrated_any = false;
        for (pid, target_id) in move_players {
            if let Some(mut p) = self.players.remove(&pid) {
                let mut cells = Vec::with_capacity(p.cell_indices.len());
                for idx in p.cell_indices.drain(..) {
                    if let Some(e) = self.entities.get_mut(idx) {
                        if !e.removed {
                            cells.push(e.clone());
                            e.removed = true;
                            migrated_any = true;
                        }
                    }
                }
                p.cell_ids.clear();
                batches
                    .entry(target_id)
                    .or_default()
                    .players
                    .push(MigratedPlayer { state: p, cells });
            }
        }

        let len = self.entities.len();
        for idx in 0..len {
            if self.entities[idx].removed {
                continue;
            }
            let is_loose = match self.entities[idx].kind {
                EntityKind::Player { .. } => false,
                EntityKind::Ejected => true,
                EntityKind::Virus { .. } => migrate_all_loose || self.entities[idx].is_moving(),
                EntityKind::Food { .. } => migrate_all_loose,
            };
            if !is_loose {
                continue;
            }
            let (ex, ey) = (self.entities[idx].x, self.entities[idx].y);
            if my_bounds.contains(ex, ey) {
                continue;
            }
            if let Some(target_id) = find_target(ex, ey) {
                if target_id != my_shard_id {
                    let cloned = self.entities[idx].clone();
                    self.remove_entity(idx);
                    batches
                        .entry(target_id)
                        .or_default()
                        .loose_entities
                        .push(cloned);
                    migrated_any = true;
                }
            }
        }

        if migrated_any {
            self.compact_removed();
            self.grid_dirty = true;
        }
        batches
    }

    pub fn ingest_migration(&mut self, batch: MigrationBatch) {
        let mut existing_ids: HashSet<EntityId> = self
            .entities
            .iter()
            .filter(|e| !e.removed)
            .map(|e| e.id)
            .collect();
        let mut max_eid = self.next_entity_id;
        let mut max_pid = self.next_player_id;
        let mut changed = false;

        for mp in batch.players {
            let pid = mp.state.id;
            if pid >= max_pid {
                max_pid = pid.saturating_add(1);
            }
            let mut pstate = mp.state;
            pstate.cell_ids.clear();
            pstate.cell_indices.clear();
            for mut cell in mp.cells {
                if cell.id >= max_eid {
                    max_eid = cell.id.saturating_add(1);
                }
                cell.removed = false;
                if existing_ids.insert(cell.id) {
                    let idx = self.entities.len();
                    pstate.cell_ids.push(cell.id);
                    pstate.cell_indices.push(idx);
                    self.entities.push(cell);
                    changed = true;
                }
            }
            pstate.alive_prev = !pstate.cell_ids.is_empty();
            pstate.last_migrated_sec = self.sim_time;
            self.players.insert(pid, pstate);
        }

        for mut ent in batch.loose_entities {
            if ent.id >= max_eid {
                max_eid = ent.id.saturating_add(1);
            }
            ent.removed = false;
            if !existing_ids.insert(ent.id) {
                continue;
            }
            match ent.kind {
                EntityKind::Food { extra: false } => self.natural_food_count += 1,
                EntityKind::Food { extra: true } => self.extra_food_count += 1,
                EntityKind::Virus { .. } => self.virus_count += 1,
                _ => {}
            }
            self.entities.push(ent);
            changed = true;
        }

        self.next_entity_id = Self::align_id(max_eid, self.shard_id, self.id_stride);
        self.next_player_id = Self::align_id(max_pid, self.shard_id, self.id_stride);
        if changed {
            self.grid_dirty = true;
        }
    }

    pub fn align_next_ids(&mut self, min_entity_id: u64, min_player_id: u64) {
        self.next_entity_id = Self::align_id(
            self.next_entity_id.max(min_entity_id),
            self.shard_id,
            self.id_stride,
        );
        self.next_player_id = Self::align_id(
            self.next_player_id.max(min_player_id),
            self.shard_id,
            self.id_stride,
        );
    }

    pub fn reset_world(&mut self, new_seed: u64) {
        self.entities.clear();
        self.players.retain(|_, p| !p.is_bot);
        let mut max_pid = 0u64;
        for p in self.players.values_mut() {
            if p.id > max_pid {
                max_pid = p.id;
            }
            p.cell_ids.clear();
            p.cell_indices.clear();
            p.disconnected_at_sec = None;
            p.last_eject_sec = None;
            p.alive_prev = false;
        }
        self.next_entity_id = 1;
        self.next_player_id = self.next_player_id.max(max_pid.saturating_add(1));
        self.natural_food_count = 0;
        self.extra_food_count = 0;
        self.virus_count = 0;
        self.food_rng = Rng::new(new_seed ^ 0x4f1b_bcd7_1111_0001);
        self.virus_rng = Rng::new(new_seed ^ 0x9e37_79b9_2222_0002);
        self.game_rng = Rng::new(new_seed ^ 0xd1b5_4a32_3333_0003);
        let food_target = self.cfg.food_amount;
        for _ in 0..food_target {
            self.spawn_natural_food();
        }
        let virus_target = self.cfg.virus_amount;
        for _ in 0..virus_target {
            self.spawn_natural_virus();
        }
        self.rebuild_grid();
    }

    /// Resets the world and optionally applies a freshly loaded `WorldConfig`.
    /// Returns `true` if map dimensions (`width` or `height`) changed.
    pub fn reset_world_with_config(&mut self, new_cfg: Option<WorldConfig>, new_seed: u64) -> bool {
        let mut dims_changed = false;
        if let Some(cfg) = new_cfg {
            dims_changed = (cfg.width - self.cfg.width).abs() > 1e-6
                || (cfg.height - self.cfg.height).abs() > 1e-6;
            let grid_changed = dims_changed
                || (cfg.grid_cell_size - self.cfg.grid_cell_size).abs() > 1e-6;
            self.cfg = cfg;
            if grid_changed {
                self.grid = SpatialGrid::new(
                    self.cfg.width,
                    self.cfg.height,
                    self.cfg.grid_cell_size,
                );
            }
        }
        self.reset_world(new_seed);
        dims_changed
    }

    pub fn state_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, v: u64| {
            *h ^= v;
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(&mut h, self.tick);
        mix(&mut h, self.entities.len() as u64);
        for e in &self.entities {
            mix(&mut h, e.id);
            mix(&mut h, e.x.to_bits());
            mix(&mut h, e.y.to_bits());
            mix(&mut h, e.mass.to_bits());
        }
        h
    }
}
