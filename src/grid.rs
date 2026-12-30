use crate::world::Entity;

pub struct SpatialGrid {
    cell_size: f64,
    cols: usize,
    rows: usize,
    buckets: Vec<Vec<usize>>,
    active_buckets: Vec<usize>,
    seen: Vec<u32>,
    stamp: u32,
}

impl SpatialGrid {
    pub fn new(world_w: f64, world_h: f64, cell_size: f64) -> Self {
        let cell_size = cell_size.max(16.0);
        let cols = (world_w / cell_size).ceil().max(1.0) as usize;
        let rows = (world_h / cell_size).ceil().max(1.0) as usize;
        let total = cols.saturating_mul(rows);
        Self {
            cell_size,
            cols,
            rows,
            buckets: (0..total).map(|_| Vec::new()).collect(),
            active_buckets: Vec::new(),
            seen: Vec::new(),
            stamp: 0,
        }
    }

    pub fn rebuild(&mut self, entities: &[Entity]) {
        for b_idx in self.active_buckets.drain(..) {
            self.buckets[b_idx].clear();
        }
        if self.seen.len() < entities.len() {
            self.seen.resize(entities.len(), 0);
        }
        for (idx, e) in entities.iter().enumerate() {
            if e.removed {
                continue;
            }
            let (x0, y0, x1, y1) =
                self.cell_range(e.x - e.radius, e.y - e.radius, e.x + e.radius, e.y + e.radius);
            for cy in y0..=y1 {
                let row_off = cy * self.cols;
                for cx in x0..=x1 {
                    let b_idx = row_off + cx;
                    if self.buckets[b_idx].is_empty() {
                        self.active_buckets.push(b_idx);
                    }
                    self.buckets[b_idx].push(idx);
                }
            }
        }
    }

    pub fn insert_one(&mut self, idx: usize, e: &Entity) {
        if self.seen.len() <= idx {
            self.seen.resize(idx + 1, 0);
        }
        let (x0, y0, x1, y1) =
            self.cell_range(e.x - e.radius, e.y - e.radius, e.x + e.radius, e.y + e.radius);
        for cy in y0..=y1 {
            let row_off = cy * self.cols;
            for cx in x0..=x1 {
                let b_idx = row_off + cx;
                if self.buckets[b_idx].is_empty() {
                    self.active_buckets.push(b_idx);
                }
                self.buckets[b_idx].push(idx);
            }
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
        out.clear();
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen.fill(0);
            self.stamp = 1;
        }
        let stamp = self.stamp;
        let (x0, y0, x1, y1) = self.cell_range(min_x, min_y, max_x, max_y);
        for cy in y0..=y1 {
            let row_off = cy * self.cols;
            for cx in x0..=x1 {
                for &idx in &self.buckets[row_off + cx] {
                    if self.seen[idx] != stamp {
                        self.seen[idx] = stamp;
                        out.push(idx);
                    }
                }
            }
        }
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
        out.clear();
        *stamp = stamp.wrapping_add(1);
        if *stamp == 0 {
            seen.fill(0);
            *stamp = 1;
        }
        let st = *stamp;
        let (x0, y0, x1, y1) = self.cell_range(min_x, min_y, max_x, max_y);
        for cy in y0..=y1 {
            let row_off = cy * self.cols;
            for cx in x0..=x1 {
                for &idx in &self.buckets[row_off + cx] {
                    if idx < seen.len() && seen[idx] != st {
                        seen[idx] = st;
                        out.push(idx);
                    }
                }
            }
        }
    }

    #[inline]
    fn cell_range(&self, min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> (usize, usize, usize, usize) {
        let x0 = (min_x / self.cell_size).floor().max(0.0) as usize;
        let y0 = (min_y / self.cell_size).floor().max(0.0) as usize;
        let x1 = (max_x / self.cell_size).floor().max(0.0) as usize;
        let y1 = (max_y / self.cell_size).floor().max(0.0) as usize;
        let max_c = self.cols.saturating_sub(1);
        let max_r = self.rows.saturating_sub(1);
        (x0.min(max_c), y0.min(max_r), x1.min(max_c), y1.min(max_r))
    }
}
