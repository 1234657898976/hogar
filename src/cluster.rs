//! Dynamic player-connectivity cluster planner with safest-gap splitting
//! (`計畫書.md` §4.2: vision-connected components, hold hysteresis, split along widest safe gap).

use crate::world::PlayerId;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct ClusterConfig {
    pub view_radius: f64,
    pub lookahead_margin: f64,
    pub hold_ticks: u32,
    pub max_cluster_players: usize,
    pub max_cluster_cells: usize,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            view_radius: 2000.0,
            lookahead_margin: 120.0,
            hold_ticks: 15,
            max_cluster_players: 300,
            max_cluster_cells: 1500,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlayerClusterPoint {
    pub player_id: PlayerId,
    pub x: f64,
    pub y: f64,
    pub max_radius: f64,
    pub cell_count: usize,
}

#[derive(Clone, Debug)]
pub struct ClusterPlan {
    pub clusters: Vec<Vec<PlayerId>>,
    pub overloaded_clusters: Vec<usize>,
}

pub struct ClusterPlanner {
    pub cfg: ClusterConfig,
    pair_hold: BTreeMap<(PlayerId, PlayerId), u32>,
}

impl ClusterPlanner {
    pub fn new(cfg: ClusterConfig) -> Self {
        Self {
            cfg,
            pair_hold: BTreeMap::new(),
        }
    }

    pub fn plan(&mut self, players: &[PlayerClusterPoint]) -> ClusterPlan {
        let n = players.len();
        if n == 0 {
            self.pair_hold.clear();
            return ClusterPlan {
                clusters: Vec::new(),
                overloaded_clusters: Vec::new(),
            };
        }

        // Union-Find for vision-connected components
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }
        fn union(parent: &mut [usize], a: usize, b: usize) {
            let ra = find(parent, a);
            let rb = find(parent, b);
            if ra != rb {
                parent[rb] = ra;
            }
        }

        let mut next_hold = BTreeMap::new();
        let vr = self.cfg.view_radius;
        let margin = self.cfg.lookahead_margin;

        // Sort indices by x for sweep-and-prune
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_unstable_by(|&a, &b| players[a].x.total_cmp(&players[b].x));
        let max_reach = vr + margin;

        for pos_a in 0..n {
            let i = order[pos_a];
            let a = players[i];
            for &j in &order[pos_a + 1..] {
                let b = players[j];
                let dx = b.x - a.x;
                if dx > max_reach + a.max_radius + b.max_radius {
                    break;
                }
                let dy = b.y - a.y;
                let dist = (dx * dx + dy * dy).sqrt();
                let danger_dist = a.max_radius + b.max_radius + margin;
                let vision_dist = vr.max(danger_dist);
                let key = if a.player_id < b.player_id {
                    (a.player_id, b.player_id)
                } else {
                    (b.player_id, a.player_id)
                };

                if dist <= danger_dist {
                    // Imminent collision risk: merge immediately
                    next_hold.insert(key, self.cfg.hold_ticks);
                    union(&mut parent, i, j);
                } else if dist <= vision_dist {
                    let prev = self.pair_hold.get(&key).copied().unwrap_or(0);
                    let cur = (prev + 1).min(self.cfg.hold_ticks);
                    next_hold.insert(key, cur);
                    if cur >= self.cfg.hold_ticks {
                        union(&mut parent, i, j);
                    }
                } else if let Some(&prev) = self.pair_hold.get(&key) {
                    if prev > 1 {
                        next_hold.insert(key, prev - 1);
                        union(&mut parent, i, j);
                    }
                }
            }
        }
        self.pair_hold = next_hold;

        // Group indices by component root
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..n {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(i);
        }

        let mut final_clusters: Vec<Vec<PlayerId>> = Vec::new();
        let mut overloaded: Vec<usize> = Vec::new();

        for group in groups.into_values() {
            self.split_if_overloaded(group, players, &mut final_clusters, &mut overloaded);
        }

        // Deterministic ordering by smallest player_id
        for c in &mut final_clusters {
            c.sort_unstable();
        }
        ClusterPlan {
            clusters: final_clusters,
            overloaded_clusters: overloaded,
        }
    }

    fn split_if_overloaded(
        &self,
        group: Vec<usize>,
        players: &[PlayerClusterPoint],
        out: &mut Vec<Vec<PlayerId>>,
        overloaded: &mut Vec<usize>,
    ) {
        let total_cells: usize = group.iter().map(|&i| players[i].cell_count).sum();
        let is_over = group.len() > self.cfg.max_cluster_players
            || total_cells > self.cfg.max_cluster_cells;
        if !is_over || group.len() <= 1 {
            out.push(group.into_iter().map(|i| players[i].player_id).collect());
            return;
        }

        // Search X and Y projections for the widest safe gap (no cross-cut collision risk)
        if let Some((left, right)) = self.find_widest_safe_split(&group, players) {
            self.split_if_overloaded(left, players, out, overloaded);
            self.split_if_overloaded(right, players, out, overloaded);
        } else {
            // Completely packed blob with no safe gap: keep together & flag overloaded
            let idx = out.len();
            out.push(group.into_iter().map(|i| players[i].player_id).collect());
            overloaded.push(idx);
        }
    }

    fn find_widest_safe_split(
        &self,
        group: &[usize],
        players: &[PlayerClusterPoint],
    ) -> Option<(Vec<usize>, Vec<usize>)> {
        let margin = self.cfg.lookahead_margin;
        let mut best_gap = -1.0_f64;
        let mut best_split: Option<(Vec<usize>, Vec<usize>)> = None;

        for axis in 0..2 {
            let mut sorted = group.to_vec();
            sorted.sort_unstable_by(|&a, &b| {
                let va = if axis == 0 { players[a].x } else { players[a].y };
                let vb = if axis == 0 { players[b].x } else { players[b].y };
                va.total_cmp(&vb)
            });

            // Track prefix maximum reach (coord + max_radius)
            let mut prefix_max = Vec::with_capacity(sorted.len());
            let mut cur_max = f64::NEG_INFINITY;
            for &idx in &sorted {
                let p = players[idx];
                let edge = (if axis == 0 { p.x } else { p.y }) + p.max_radius;
                if edge > cur_max {
                    cur_max = edge;
                }
                prefix_max.push(cur_max);
            }

            // Track suffix minimum reach (coord - max_radius)
            let mut suffix_min = vec![f64::INFINITY; sorted.len()];
            let mut cur_min = f64::INFINITY;
            for pos in (0..sorted.len()).rev() {
                let p = players[sorted[pos]];
                let edge = (if axis == 0 { p.x } else { p.y }) - p.max_radius;
                if edge < cur_min {
                    cur_min = edge;
                }
                suffix_min[pos] = cur_min;
            }

            for cut in 0..sorted.len() - 1 {
                let gap = suffix_min[cut + 1] - prefix_max[cut];
                if gap > margin && gap > best_gap {
                    best_gap = gap;
                    best_split = Some((sorted[..=cut].to_vec(), sorted[cut + 1..].to_vec()));
                }
            }
        }
        best_split
    }
}
