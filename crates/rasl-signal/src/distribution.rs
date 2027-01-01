//! Distributions of rows: a cloud of points that takes on the distribution of a weighted set
//! of rows by moving as little as it can (sliced optimal transport).
//!
//! In one dimension the least movement that turns one set of numbers into another keeps
//! their order: the lowest point goes to the lowest value, and so on. [`Cloud::step`] does
//! that along each axis of a few randomly turned sets of axes; over a few steps with new axes
//! the cloud's distribution becomes the rows' in every direction (iterative distribution
//! transfer: Pitié, Kokaram and Dahyot, 2007).
//!
//! The axes must change from step to step: with a fixed few the cloud stops short, between
//! the rows. The price is that a point whose rank lies on the border between two distant
//! values is sent now to one, now to the other. Averaging several sets in a step keeps that
//! small ([`SETS`]).

use ndarray::{ArrayView2, ArrayViewMut2};

use crate::rng::Generator;

/// How many random sets of axes one step averages. More is stiller and costs as much more:
/// on rows that hold still, 4 leave about a fifth as many wandering points as 1.
pub const SETS: usize = 4;

/// `count` points of some width that follow the distribution of a weighted set of rows.
///
/// A point keeps its identity: it moves through the space of the rows, and where the rows
/// hold still it comes to rest, but for a few points on the border between two values. Only the rows' values and shares count, never
/// their order.
pub struct Cloud {
    count: usize,
    rng: Generator,
    /// The points, `count` x `width`, row by row; empty before [`Cloud::place`].
    points: Vec<f64>,
    width: usize,
    /// Each point's turn among points that are level, so that a point's index never decides
    /// where it goes.
    turn: Vec<u32>,
    // Working arrays, kept so that a step allocates nothing once they have grown
    /// The rows that count: finite, with a share above 0.
    used: Vec<u32>,
    /// The lowest and highest value of the rows that count, per column.
    span: Vec<(f64, f64)>,
    axes: Vec<f64>,
    /// How far each point moves in this step, `count` x `width`.
    moves: Vec<f64>,
    /// The rows along one axis, lowest first, each with its share.
    rows_along: Vec<(f64, f64)>,
    /// The points along one axis, lowest first, each with its index.
    points_along: Vec<(f64, u32)>,
}

impl Cloud {
    /// A cloud of `count` points, its random draws from `rng`.
    pub fn new(count: usize, mut rng: Generator) -> Self {
        let mut turn: Vec<u32> = (0..count as u32).collect();
        rng.shuffle(&mut turn);
        Self {
            count,
            rng,
            points: Vec::new(),
            width: 0,
            turn,
            used: Vec::new(),
            span: Vec::new(),
            axes: Vec::new(),
            moves: Vec::new(),
            rows_along: Vec::new(),
            points_along: Vec::with_capacity(count),
        }
    }

    /// How wide the points are, or `None` before the first placing.
    pub fn width(&self) -> Option<usize> {
        (!self.points.is_empty()).then_some(self.width)
    }

    /// Forget where the points are: the next [`Cloud::follow`] places them again.
    pub fn clear(&mut self) {
        self.points.clear();
    }

    /// Move the points `part` of the way (0..1) toward the distribution of `rows`, each
    /// counting for its share; the first time, or when the rows' width changed, place them on
    /// the rows outright.
    ///
    /// A row counts when its values are finite and its share is a finite number above 0; rows
    /// past the end of `shares` do not count. When no row counts, nothing moves. Whether any
    /// point moved.
    ///
    /// A point never leaves the range of values, column by column, of the rows and its own
    /// last place.
    pub fn follow(&mut self, rows: ArrayView2<'_, f32>, shares: &[f64], part: f64) -> bool {
        self.used.clear();
        for (i, (row, share)) in rows.rows().into_iter().zip(shares).enumerate() {
            if *share > 0.0 && share.is_finite() && row.iter().all(|v| v.is_finite()) {
                self.used.push(i as u32);
            }
        }
        if self.used.is_empty() || self.count == 0 || rows.ncols() == 0 {
            return false;
        }
        if self.points.is_empty() || self.width != rows.ncols() {
            self.place(rows, shares);
            true
        } else {
            part > 0.0 && self.step(rows, shares, part)
        }
    }

    /// Put each point on a row, each row taking as many points as its share, the points in
    /// random order.
    fn place(&mut self, rows: ArrayView2<'_, f32>, shares: &[f64]) {
        self.width = rows.ncols();
        self.points.clear();
        self.points.resize(self.count * self.width, 0.0);
        let total: f64 = self.used.iter().map(|&i| shares[i as usize]).sum();
        // turn is a random order of the points: points_along holds them in that order
        self.points_along.clear();
        self.points_along.extend(
            self.turn
                .iter()
                .enumerate()
                .map(|(i, &t)| (f64::from(t), i as u32)),
        );
        self.points_along
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let (mut at, mut sum) = (0, shares[self.used[0] as usize]);
        for (rank, &(_, point)) in self.points_along.iter().enumerate() {
            let quantile = (rank as f64 + 0.5) / self.count as f64 * total;
            while sum < quantile && at + 1 < self.used.len() {
                at += 1;
                sum += shares[self.used[at] as usize];
            }
            let row = rows.row(self.used[at] as usize);
            let point = point as usize * self.width;
            for (p, v) in self.points[point..point + self.width].iter_mut().zip(row) {
                *p = f64::from(*v);
            }
        }
    }

    /// One step: along each of `width` random axes at right angles, the point of each rank
    /// heads for the rows' value at that rank; the move is the mean over [`SETS`] sets of axes.
    /// Whether any point moved.
    fn step(&mut self, rows: ArrayView2<'_, f32>, shares: &[f64], part: f64) -> bool {
        let width = self.width;
        self.span.clear();
        self.span.resize(width, (f64::INFINITY, f64::NEG_INFINITY));
        for &i in &self.used {
            for (s, &v) in self.span.iter_mut().zip(rows.row(i as usize)) {
                *s = (s.0.min(f64::from(v)), s.1.max(f64::from(v)));
            }
        }
        self.axes.clear();
        for _ in 0..SETS {
            random_axes(&mut self.rng, width, &mut self.axes);
        }
        let part = part / SETS as f64;
        self.moves.clear();
        self.moves.resize(self.points.len(), 0.0);
        for axis in self.axes.chunks_exact(width) {
            self.rows_along.clear();
            self.rows_along.extend(self.used.iter().map(|&i| {
                let along: f64 = rows
                    .row(i as usize)
                    .iter()
                    .zip(axis)
                    .map(|(&v, a)| f64::from(v) * a)
                    .sum();
                (along, shares[i as usize])
            }));
            self.rows_along.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            self.points_along.clear();
            self.points_along.extend(
                self.points
                    .chunks_exact(width)
                    .enumerate()
                    .map(|(i, p)| (p.iter().zip(axis).map(|(v, a)| v * a).sum(), i as u32)),
            );
            let turn = &self.turn;
            self.points_along.sort_unstable_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| turn[a.1 as usize].cmp(&turn[b.1 as usize]))
            });
            let total: f64 = self.rows_along.iter().map(|r| r.1).sum();
            let (mut at, mut sum) = (0, self.rows_along[0].1);
            for (rank, &(along, point)) in self.points_along.iter().enumerate() {
                let quantile = (rank as f64 + 0.5) / self.count as f64 * total;
                while sum < quantile && at + 1 < self.rows_along.len() {
                    at += 1;
                    sum += self.rows_along[at].1;
                }
                let by = self.rows_along[at].0 - along;
                let point = point as usize * width;
                for (m, a) in self.moves[point..point + width].iter_mut().zip(axis) {
                    *m += by * a;
                }
            }
        }
        let mut moved = false;
        let spans = self.span.iter().cycle();
        for ((p, m), s) in self.points.iter_mut().zip(&self.moves).zip(spans) {
            // The moves along the axes add up, which can carry a point past every row
            let to = (*p + part * m).clamp(s.0.min(*p), s.1.max(*p));
            moved |= to != *p;
            *p = to;
        }
        moved
    }

    /// The points into `out` (`count` rows), or 0 where there are none of its width.
    pub fn write_into(&self, mut out: ArrayViewMut2<'_, f32>) {
        if self.width() != Some(out.ncols()) {
            out.fill(0.0);
            return;
        }
        for (o, p) in out.iter_mut().zip(&self.points) {
            *o = *p as f32;
        }
    }
}

/// `width` random directions at right angles, of length 1, row by row onto the end of `axes`,
/// every turn equally likely.
fn random_axes(rng: &mut Generator, width: usize, axes: &mut Vec<f64>) {
    let first = axes.len();
    while axes.len() < first + width * width {
        let start = axes.len();
        for _ in 0..width {
            // Box-Muller: a normal draw; 1 - u is above 0
            let (u, v) = (rng.random_f64(), rng.random_f64());
            axes.push((-2.0 * (1.0 - u).ln()).sqrt() * (std::f64::consts::TAU * v).cos());
        }
        let (done, new) = axes.split_at_mut(start);
        for axis in done[first..].chunks_exact(width) {
            let along: f64 = new.iter().zip(axis).map(|(n, a)| n * a).sum();
            for (n, a) in new.iter_mut().zip(axis) {
                *n -= along * a;
            }
        }
        let length = new.iter().map(|n| n * n).sum::<f64>().sqrt();
        if length < 1e-3 {
            // Almost along the axes before it: draw again
            axes.truncate(start);
            continue;
        }
        for n in new {
            *n /= length;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::{Array1, Array2};

    fn cloud(count: usize) -> Cloud {
        Cloud::new(count, Generator::new(7))
    }

    fn points(cloud: &Cloud, width: usize) -> Array2<f32> {
        let mut out = Array2::zeros((cloud.count, width));
        cloud.write_into(out.view_mut());
        out
    }

    /// `n` rows of a correlated picture: a long thin slanted blob and a small far one.
    fn rows(n: usize, shift: f32) -> Array2<f32> {
        let mut rng = Generator::new(3);
        Array2::from_shape_fn((n, 3), |_| rng.random_f32())
            .rows()
            .into_iter()
            .enumerate()
            .flat_map(|(i, r)| {
                if i % 10 == 0 {
                    [0.9 + 0.02 * r[0], -0.3 + 0.02 * r[1], 0.02 * r[2] + shift]
                } else {
                    [r[0], r[0] * 0.5 + 0.05 * r[1] + shift, 0.1 * r[2]]
                }
            })
            .collect::<Array1<f32>>()
            .into_shape_with_order((n, 3))
            .unwrap()
    }

    /// The mean distance from each row of `a` to the nearest of `b`.
    fn gap(a: &Array2<f32>, b: &Array2<f32>) -> f32 {
        let total: f32 = a
            .rows()
            .into_iter()
            .map(|p| {
                b.rows()
                    .into_iter()
                    .map(|q| p.iter().zip(q).map(|(x, y)| (x - y).powi(2)).sum::<f32>())
                    .fold(f32::MAX, f32::min)
                    .sqrt()
            })
            .sum();
        total / a.nrows() as f32
    }

    fn moved(a: &Array2<f32>, b: &Array2<f32>) -> f32 {
        let d = a - b;
        d.rows()
            .into_iter()
            .map(|r| r.iter().map(|v| v * v).sum::<f32>().sqrt())
            .sum::<f32>()
            / a.nrows() as f32
    }

    #[test]
    fn axes_are_at_right_angles_and_of_length_1_at_any_width() {
        let mut rng = Generator::new(1);
        let mut axes = Vec::new();
        for width in 1..6 {
            for _ in 0..50 {
                axes.clear();
                random_axes(&mut rng, width, &mut axes);
                let m = Array2::from_shape_vec((width, width), axes.clone()).unwrap();
                let off = &m.dot(&m.t()) - &Array2::<f64>::eye(width);
                assert!(off.iter().all(|v| v.abs() < 1e-9), "{width}: {off}");
            }
        }
    }

    #[test]
    fn the_first_placing_gives_each_row_its_share_in_random_order() {
        let rows = ndarray::array![[1.0f32, 0.0], [0.0, 1.0], [5.0, 5.0]];
        let mut c = cloud(400);
        c.follow(rows.view(), &[3.0, 1.0, 0.0], 0.0);
        let p = points(&c, 2);
        let first: Vec<bool> = p.rows().into_iter().map(|r| r == rows.row(0)).collect();
        assert_eq!(first.iter().filter(|&&f| f).count(), 300);
        assert_eq!(
            p.rows().into_iter().filter(|r| r == rows.row(1)).count(),
            100
        );
        let half = first[..200].iter().filter(|&&f| f).count();
        assert!((130..170).contains(&half), "{half}");
    }

    #[test]
    fn in_one_dimension_a_whole_step_is_the_sorted_match() {
        let mut c = cloud(4);
        c.follow(
            ndarray::array![[0.0f32], [1.0], [2.0], [3.0]].view(),
            &[1.0; 4],
            1.0,
        );
        let before = points(&c, 1);
        c.follow(
            ndarray::array![[30.0f32], [0.0], [20.0], [10.0]].view(),
            &[1.0; 4],
            1.0,
        );
        let after = points(&c, 1);
        for (b, a) in before.iter().zip(&after) {
            assert!((a - 10.0 * b).abs() < 1e-5, "{b} went to {a}");
        }
    }

    #[test]
    fn it_takes_on_a_new_distribution_and_then_all_but_holds_still() {
        let (from, to) = (rows(1000, 0.0), rows(1300, 0.4));
        let mut c = cloud(500);
        c.follow(from.view(), &vec![1.0; 1000], 1.0);
        let start = points(&c, 3);
        assert!(gap(&start, &to) > 0.2);
        for _ in 0..40 {
            c.follow(to.view(), &vec![1.0; 1300], 0.5);
        }
        let now = points(&c, 3);
        // both ways: no point far from every row, no row far from every point
        assert!(gap(&now, &to) < 0.02, "{}", gap(&now, &to));
        assert!(gap(&to, &now) < 0.03, "{}", gap(&to, &now));
        let far = now.rows().into_iter().filter(|r| r[1] < 0.0).count();
        assert!((45..=55).contains(&far), "a tenth of the rows: {far}");
        c.follow(to.view(), &vec![1.0; 1300], 0.5);
        assert!(moved(&points(&c, 3), &now) < 0.01);
    }

    #[test]
    fn on_rows_that_hold_still_next_to_no_point_wanders() {
        let mut wandering = 0;
        for seed in 0..10 {
            let mut rng = Generator::new(seed);
            let mut five =
                || Array2::from_shape_fn((5, 3), |(_, c)| rng.random_f32() * [0.7, 0.4, 0.4][c]);
            let (from, to) = (five(), five());
            let shares: Vec<f64> = (0..5).map(|_| rng.random_f64() + 0.05).collect();
            let mut c = Cloud::new(530, Generator::new(seed + 100));
            c.follow(from.view(), &[1.0; 5], 1.0);
            for _ in 0..200 {
                c.follow(to.view(), &shares, 0.3);
            }
            let (mut low, mut high) = (points(&c, 3), points(&c, 3));
            for _ in 0..200 {
                c.follow(to.view(), &shares, 0.3);
                let now = points(&c, 3);
                low.zip_mut_with(&now, |l, v| *l = l.min(*v));
                high.zip_mut_with(&now, |h, v| *h = h.max(*v));
            }
            wandering += (&high - &low)
                .rows()
                .into_iter()
                .filter(|r| r.iter().any(|&v| v > 0.05))
                .count();
        }
        assert!(wandering <= 15, "{wandering} of 5300");
    }

    #[test]
    fn a_cloud_at_rest_says_it_did_not_move() {
        let one = ndarray::array![[0.5f32, 0.25]];
        let mut c = cloud(3);
        assert!(c.follow(one.view(), &[1.0], 1.0));
        assert!(!c.follow(one.view(), &[0.0], 1.0));
        assert!(!c.follow(one.view(), &[1.0], 0.0));
    }

    #[test]
    fn the_order_of_the_rows_does_not_matter() {
        let to = rows(600, 0.2);
        let mut back = to.clone();
        back.invert_axis(ndarray::Axis(0));
        let run = |second: &Array2<f32>| {
            let mut c = cloud(300);
            c.follow(rows(600, 0.0).view(), &vec![1.0; 600], 1.0);
            for _ in 0..10 {
                c.follow(second.view(), &vec![1.0; 600], 0.5);
            }
            points(&c, 3)
        };
        assert!(moved(&run(&to), &run(&back)) < 1e-5);
    }

    #[test]
    fn a_share_weighs_as_that_many_rows() {
        let weighted = ndarray::array![[0.0f32], [1.0]];
        let plain = ndarray::array![[0.0f32], [0.0], [0.0], [1.0]];
        let (mut a, mut b) = (cloud(100), cloud(100));
        for _ in 0..5 {
            a.follow(weighted.view(), &[0.3, 0.1], 0.7);
            b.follow(plain.view(), &[1.0; 4], 0.7);
        }
        assert_eq!(points(&a, 1), points(&b, 1));
        assert_eq!(points(&a, 1).iter().filter(|&&v| v > 0.5).count(), 25);
    }

    #[test]
    fn points_that_were_level_part_without_regard_to_their_index() {
        let mut c = cloud(400);
        c.follow(ndarray::array![[0.5f32, 0.5]].view(), &[1.0], 1.0);
        let two = ndarray::array![[0.0f32, 1.0], [1.0, 0.0]];
        for _ in 0..30 {
            c.follow(two.view(), &[1.0, 1.0], 0.5);
        }
        let p = points(&c, 2);
        let high: Vec<bool> = p.rows().into_iter().map(|r| r[0] > 0.5).collect();
        assert_eq!(high.iter().filter(|&&h| h).count(), 200);
        let half = high[..200].iter().filter(|&&h| h).count();
        assert!((80..120).contains(&half), "{half}");
    }

    #[test]
    fn no_point_passes_the_range_of_the_rows_and_its_last_place() {
        let (a, b) = (rows(300, 0.0), rows(300, 0.4));
        let mut c = cloud(200);
        c.follow(a.view(), &[1.0; 300], 1.0);
        for i in 0..40 {
            let to = if i / 5 % 2 == 0 { &b } else { &a };
            let before = points(&c, 3);
            c.follow(to.view(), &[1.0; 300], 1.0);
            for (now, last) in points(&c, 3).rows().into_iter().zip(before.rows()) {
                for (j, (v, l)) in now.iter().zip(last).enumerate() {
                    let low = to.column(j).iter().copied().fold(*l, f32::min);
                    let high = to.column(j).iter().copied().fold(*l, f32::max);
                    assert!((low..=high).contains(v), "{v} outside {low}..{high}");
                }
            }
        }
    }

    #[test]
    fn a_row_that_is_not_finite_or_has_no_share_does_not_count() {
        let rows = ndarray::array![[0.25f32], [f32::NAN], [9.0], [9.0], [9.0], [9.0], [9.0]];
        let mut c = cloud(10);
        for _ in 0..3 {
            c.follow(
                rows.view(),
                &[1.0, 1.0, 0.0, -1.0, f64::NAN, f64::INFINITY],
                1.0,
            );
        }
        assert!(points(&c, 1).iter().all(|&v| v == 0.25));
    }

    #[test]
    fn nothing_moves_while_no_row_counts_and_a_new_width_places_again() {
        let mut c = cloud(5);
        c.follow(ndarray::array![[1.0f32]].view(), &[0.0], 1.0);
        assert_eq!(c.width(), None);
        assert!(points(&c, 2).iter().all(|&v| v == 0.0));
        c.follow(ndarray::array![[1.0f32]].view(), &[1.0], 0.0);
        c.follow(ndarray::array![[8.0f32]].view(), &[0.0], 1.0);
        assert!(points(&c, 1).iter().all(|&v| v == 1.0));
        c.follow(ndarray::array![[2.0f32, 3.0]].view(), &[1.0], 0.0);
        assert_eq!(c.width(), Some(2));
        assert!(points(&c, 2)
            .rows()
            .into_iter()
            .all(|r| r[0] == 2.0 && r[1] == 3.0));
    }
}
