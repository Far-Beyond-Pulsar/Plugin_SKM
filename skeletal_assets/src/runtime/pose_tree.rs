//! Boxes around groups of similar poses, so a pose search skips the groups
//! that cannot hold the answer instead of measuring every pose.
//!
//! The tree only ever *skips*: what survives is measured by the caller with
//! the index's own cost, so the answer is the one a full scan would give.
//! Boxes are in the features' own units and channel weights are applied while
//! searching, so changing a weight does not invalidate the tree.

/// Poses in one leaf.
const LEAF: usize = 16;
/// Children of one box.
const WIDE: usize = 4;
/// Numbers compared at once.
const LANES: usize = 8;

/// The order poses are grouped in, and a box around every group.
///
/// `levels[0]` holds a box per [`LEAF`] poses of `order`, each level above it a
/// box per [`WIDE`] boxes below, up to a single one. A box is its lowest
/// values, then its highest.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PoseTree {
    dims: usize,
    order: Vec<u32>,
    levels: Vec<Vec<f32>>,
}

/// What a search measures and keeps; the tree asks it before opening a group.
pub(super) trait Visit {
    /// Nothing whose distance is above this can be part of the answer.
    fn limit(&self) -> f32;
    fn pose(&mut self, entry: usize);
}

impl PoseTree {
    /// Group the rows of `features` by likeness: halve on the feature that
    /// varies most, counted in `unit`s, until a group fits a leaf.
    pub(super) fn build(features: &[f32], dims: usize, unit: &[f32]) -> Self {
        let count = features.len() / dims.max(1);
        let mut order: Vec<u32> = (0..count as u32).collect();
        split(&mut order, features, dims, unit);
        Self::from_order(order, features, dims)
    }

    /// The tree of a stored [`Self::order`]. Any permutation of the poses
    /// gives right answers; the caller checks that it is one.
    pub(super) fn from_order(order: Vec<u32>, features: &[f32], dims: usize) -> Self {
        let row = |i: u32| &features[i as usize * dims..(i as usize + 1) * dims];
        let mut levels = vec![boxes(order.chunks(LEAF), dims, |group, low, high| {
            group.iter().for_each(|&i| grow(low, high, row(i), row(i)));
        })];
        while let Some(below) = levels.last().filter(|l| dims > 0 && l.len() > 2 * dims) {
            let above = boxes(below.chunks(WIDE * 2 * dims), dims, |group, low, high| {
                for child in group.chunks(2 * dims) {
                    grow(low, high, &child[..dims], &child[dims..]);
                }
            });
            levels.push(above);
        }
        Self {
            dims,
            order,
            levels,
        }
    }

    pub(super) fn order(&self) -> &[u32] {
        &self.order
    }

    /// Hand `visit` every pose that may be within its limit of `query`, the
    /// most promising groups first. `scale` is what each squared difference
    /// counts for.
    pub(super) fn search(
        &self,
        features: &[f32],
        query: &[f32],
        scale: &[f32],
        visit: &mut impl Visit,
    ) {
        if self.order.is_empty() {
            return;
        }
        if self.dims == 0 {
            return (0..self.order.len()).for_each(|entry| visit.pose(entry));
        }
        let ask = Ask {
            tree: self,
            features,
            query,
            scale,
        };
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2.
            return unsafe { ask.descend_avx2(visit) };
        }
        ask.descend(self.levels.len() - 1, 0, visit);
    }
}

struct Ask<'a> {
    tree: &'a PoseTree,
    features: &'a [f32],
    query: &'a [f32],
    scale: &'a [f32],
}

impl Ask<'_> {
    /// [`Self::descend`] from the top, compiled for wider registers. That is
    /// why it is a loop: a recursive call would not be compiled with it.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn descend_avx2(&self, visit: &mut impl Visit) {
        self.descend(self.tree.levels.len() - 1, 0, visit);
    }

    #[inline(always)]
    fn descend(&self, level: usize, node: usize, visit: &mut impl Visit) {
        let dims = self.tree.dims;
        // At most three siblings wait at each level, and 32-bit pose numbers
        // give at most fifteen levels.
        let mut stack = [(0.0f32, 0u32, 0u32); 64];
        stack[0] = (
            self.outside(level, node, f32::INFINITY),
            level as u32,
            node as u32,
        );
        let mut waiting = 1;
        while waiting > 0 {
            waiting -= 1;
            let (bound, level, node) = stack[waiting];
            // Written so that a bound that is not a number is never skipped.
            if bound > visit.limit() {
                continue;
            }
            if level == 0 {
                let first = node as usize * LEAF;
                let last = (first + LEAF).min(self.tree.order.len());
                for &entry in &self.tree.order[first..last] {
                    let entry = entry as usize;
                    let row = &self.features[entry * dims..(entry + 1) * dims];
                    let limit = visit.limit();
                    let near = sum(row, self.query, self.scale, limit);
                    if near > limit {
                        continue;
                    }
                    visit.pose(entry);
                }
                continue;
            }
            let below = level - 1;
            let count = self.tree.levels[below as usize].len() / (2 * dims);
            let first = node as usize * WIDE;
            let start = waiting;
            for child in first..(first + WIDE).min(count) {
                let limit = visit.limit();
                let bound = self.outside(below as usize, child, limit);
                if bound > limit {
                    continue;
                }
                // Nearest on top, so it is opened first.
                let mut at = waiting;
                while at > start && stack[at - 1].0 < bound {
                    stack[at] = stack[at - 1];
                    at -= 1;
                }
                stack[at] = (bound, below, child as u32);
                waiting += 1;
            }
        }
    }

    /// How far the query is from the nearest point of a box.
    #[inline(always)]
    fn outside(&self, level: usize, node: usize, limit: f32) -> f32 {
        let dims = self.tree.dims;
        let b = &self.tree.levels[level][node * 2 * dims..(node + 1) * 2 * dims];
        let (low, high) = b.split_at(dims);
        let mut total = [0.0f32; LANES];
        let whole = dims - dims % LANES;
        for at in (0..whole).step_by(LANES) {
            let (l, h) = (lanes(low, at), lanes(high, at));
            let (q, k) = (lanes(self.query, at), lanes(self.scale, at));
            for i in 0..LANES {
                let d = (l[i] - q[i]).max(q[i] - h[i]).max(0.0);
                total[i] += d * d * k[i];
            }
            if at % (2 * LANES) == LANES && total.iter().sum::<f32>() > limit {
                return f32::INFINITY;
            }
        }
        let mut rest = 0.0;
        for i in whole..dims {
            let d = (low[i] - self.query[i])
                .max(self.query[i] - high[i])
                .max(0.0);
            rest += d * d * self.scale[i];
        }
        total.iter().sum::<f32>() + rest
    }
}

#[inline(always)]
fn lanes(v: &[f32], at: usize) -> &[f32; LANES] {
    v[at..at + LANES].try_into().unwrap()
}

/// The scaled sum of squares of `by(a, q)`.
#[inline(always)]
fn sum(a: &[f32], q: &[f32], scale: &[f32], limit: f32) -> f32 {
    let mut total = [0.0f32; LANES];
    let whole = a.len() - a.len() % LANES;
    for at in (0..whole).step_by(LANES) {
        let (x, y, k) = (lanes(a, at), lanes(q, at), lanes(scale, at));
        for i in 0..LANES {
            let d = x[i] - y[i];
            total[i] += d * d * k[i];
        }
        if at % (2 * LANES) == LANES && total.iter().sum::<f32>() > limit {
            return f32::INFINITY;
        }
    }
    let mut rest = 0.0;
    for i in whole..a.len() {
        let d = a[i] - q[i];
        rest += d * d * scale[i];
    }
    total.iter().sum::<f32>() + rest
}

fn boxes<'a, T: 'a>(
    groups: impl Iterator<Item = &'a [T]>,
    dims: usize,
    fill: impl Fn(&[T], &mut [f32], &mut [f32]),
) -> Vec<f32> {
    let mut out = Vec::with_capacity(groups.size_hint().0 * 2 * dims);
    for group in groups {
        let at = out.len();
        out.resize(at + dims, f32::INFINITY);
        out.resize(at + 2 * dims, f32::NEG_INFINITY);
        let (low, high) = out[at..].split_at_mut(dims);
        fill(group, low, high);
    }
    out
}

fn grow(low: &mut [f32], high: &mut [f32], from: &[f32], to: &[f32]) {
    for i in 0..low.len() {
        low[i] = low[i].min(from[i]);
        high[i] = high[i].max(to[i]);
    }
}

/// Halve until a group fits a leaf. Left halves hold a power of two of leaves,
/// so every aligned run of [`WIDE`] groups is itself a group.
fn split(order: &mut [u32], features: &[f32], dims: usize, unit: &[f32]) {
    let mut rest = order;
    while rest.len() > LEAF {
        let count = rest.len() as f64;
        let mut sums = vec![(0.0f64, 0.0f64); dims];
        for &i in rest.iter() {
            let row = &features[i as usize * dims..(i as usize + 1) * dims];
            for (s, &v) in sums.iter_mut().zip(row) {
                s.0 += v as f64;
                s.1 += v as f64 * v as f64;
            }
        }
        let spread = |d: usize| {
            let (a, b) = sums[d];
            (b - a * a / count) * (unit[d] as f64).powi(2)
        };
        let widest = (0..dims)
            .max_by(|&a, &b| spread(a).total_cmp(&spread(b)))
            .unwrap_or(0);
        let mut half = LEAF;
        while half * 2 < rest.len() {
            half *= 2;
        }
        let value = |i: u32| features[i as usize * dims + widest];
        rest.select_nth_unstable_by(half, |&a, &b| value(a).total_cmp(&value(b)).then(a.cmp(&b)));
        let (left, right) = rest.split_at_mut(half);
        split(left, features, dims, unit);
        rest = right;
    }
    rest.sort_unstable();
}
