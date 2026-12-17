//! Allocate: a string's lights shared out among a few colours by their shares, each light
//! keeping its colour. A port of `nodes/effects/allocate.py`.

use std::cmp::Ordering;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::rng::Generator;
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, entropy_seed, header, keeps_type, matrix_of, node_accessors, parse,
    retag, schema, stamp, sum_f64, MakeFrame, NodeBase,
};

/// A light that belongs to no row.
const UNASSIGNED: i64 = -1;

/// The indices of `items` sorted by `key` descending, ties to the lower index (numpy's
/// `argsort(-key, kind="stable")`).
fn descending(items: &mut [usize], key: impl Fn(usize) -> f64) {
    // Unstable, with the index as the tie-break: the order a stable sort of ascending
    // indices gives, without the stable sort's buffer
    items.sort_unstable_by(|&a, &b| {
        (-key(a))
            .partial_cmp(&-key(b))
            .unwrap_or(Ordering::Equal)
            .then(a.cmp(&b))
    });
}

/// Whole numbers of lights for `quotas` (non-negative, summing to a whole number), kept near
/// `current`.
///
/// Each result is the quota rounded down or up and the results sum to the quotas' sum
/// (rounded). A row keeps its count while that count is its quota rounded either way; only
/// as many rows as the sum needs move by one, the largest remainders up and those furthest
/// over their quota down (ties to the lower row). A quota within a millionth of the total
/// of a whole number counts as that number.
pub fn apportion(quotas: &[f64], current: &[i64]) -> Vec<i64> {
    let mut scratch = Apportion::default();
    apportion_into(quotas, current, &mut scratch);
    scratch.counts
}

/// The working arrays of [`apportion_into`], kept so a pull allocates nothing.
#[derive(Debug, Default)]
pub struct Apportion {
    low: Vec<i64>,
    high: Vec<i64>,
    room: Vec<usize>,
    /// The counts [`apportion`] gives.
    pub counts: Vec<i64>,
}

/// [`apportion`] into `scratch.counts`, allocating only when the arrays outgrow their
/// capacity.
pub fn apportion_into(quotas: &[f64], current: &[i64], scratch: &mut Apportion) {
    let total = sum_f64(quotas).round_ties_even() as i64;
    let slack = 1e-6 * total.max(1) as f64;
    let Apportion {
        low,
        high,
        room,
        counts,
    } = scratch;
    low.clear();
    low.extend(quotas.iter().map(|q| (q + slack).floor() as i64));
    high.clear();
    high.extend(
        quotas
            .iter()
            .zip(low.iter())
            .map(|(q, &l)| ((q - slack).ceil() as i64).max(l)),
    );
    counts.clear();
    counts.extend(
        current
            .iter()
            .zip(low.iter().zip(high.iter()))
            .map(|(&c, (&l, &h))| c.max(l).min(h)),
    );
    let short = total - counts.iter().sum::<i64>();
    if short > 0 {
        room.clear();
        room.extend((0..counts.len()).filter(|&i| counts[i] < high[i]));
        descending(room, |i| quotas[i] - counts[i] as f64);
        for &i in room.iter().take(short as usize) {
            counts[i] += 1;
        }
    } else if short < 0 {
        room.clear();
        room.extend((0..counts.len()).filter(|&i| counts[i] > low[i]));
        descending(room, |i| counts[i] as f64 - quotas[i]);
        for &i in room.iter().take((-short) as usize) {
            counts[i] -= 1;
        }
    }
}

/// Settings of an Allocate node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AllocateConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Number of lights in the output, at least 1.
    pub count: i64,
    /// Seed for the random picks; unset draws differently each start.
    #[serde(default)]
    pub seed: Option<u64>,
}

crate::support::with_base!(AllocateConfig);

impl AllocateConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `count` or one below 1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("count", c.count as f64, 1.0)?;
        Ok(c)
    }
}

/// Shares `count` lights out among the input rows by their shares; each light keeps its
/// row, and a change of shares moves the fewest lights it can, picked at random. See the
/// Python docstring for the full rules. A reload that changes `count` or `seed` rebuilds
/// the node (Python's `restart_on_change`).
pub struct AllocateNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
    count: usize,
    rng: Generator,
    /// Each light's row, or [`UNASSIGNED`].
    row: Vec<i64>,
    /// The working arrays of a pull, and the output's header: kept so a pull allocates
    /// nothing while the shares hold.
    weights: Vec<f64>,
    current: Vec<i64>,
    quotas: Vec<f64>,
    target: Apportion,
    free: Vec<i64>,
    mine: Vec<i64>,
    picks: Vec<i64>,
    hash: Vec<u64>,
    pool: Vec<i64>,
    header: rasl_graph::FrameHeader,
}

impl AllocateNode {
    /// A node with these settings.
    pub fn new(config: &AllocateConfig) -> Self {
        let count = config.count as usize;
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                (
                    "colors",
                    InputPortSpec::new(&MATRIX).describe(
                        "k rows of any type and width (colours of any model, scalars, ...); kept as they are",
                    ),
                ),
                (
                    "shares",
                    InputPortSpec::new(&MATRIX)
                        .describe("k non-negative shares, k x 1; NaN and negative read as 0"),
                ),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .same_as(&["colors"])
                    .count(CountSpec::Fixed(count))
                    .describe("One row of colors per light: colors' type and width"),
            )]),
            topic: format!("allocate.{}", config.base.id).into(),
            count,
            rng: Generator::new(config.seed.map_or_else(entropy_seed, u128::from)),
            row: vec![UNASSIGNED; count],
            weights: Vec::new(),
            current: Vec::new(),
            quotas: Vec::new(),
            target: Apportion::default(),
            // Sized for the most lights a reallocation moves, so it never grows on the show
            free: Vec::with_capacity(count),
            mine: Vec::with_capacity(count),
            picks: Vec::with_capacity(count),
            // numpy's hash set for a draw of up to `count`: the mask covering 1.2 x count
            hash: Vec::with_capacity(((1.2 * count as f64) as usize + 1).next_power_of_two()),
            pool: Vec::with_capacity(count),
            header: header(
                &NodeBase::new(&config.base),
                &format!("allocate.{}", config.base.id).into(),
                0.0,
                &rasl_signal::MATRIX,
            ),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&AllocateConfig::parse(value)?)))
    }

    /// Each light's row, -1 for a free light.
    pub fn rows(&self) -> &[i64] {
        &self.row
    }

    /// Move the fewest lights so each row's count matches `shares` as [`apportion`] rounds it.
    fn reallocate(&mut self, shares: &[f64]) {
        let k = shares.len();
        for r in &mut self.row {
            if *r >= k as i64 {
                *r = UNASSIGNED;
            }
        }
        let current = &mut self.current;
        current.clear();
        current.resize(k, 0);
        for &r in &self.row {
            if r >= 0 {
                current[r as usize] += 1;
            }
        }
        let total = sum_f64(shares);
        if total > 0.0 {
            self.quotas.clear();
            self.quotas
                .extend(shares.iter().map(|s| s / total * self.count as f64));
            apportion_into(&self.quotas, current, &mut self.target);
        } else {
            self.target.counts.clear();
            self.target.counts.resize(k, 0);
        }
        let target = &self.target.counts;

        let free = &mut self.free;
        free.clear();
        free.extend((0..self.count as i64).filter(|&i| self.row[i as usize] < 0));
        for r in 0..k {
            if current[r] > target[r] {
                let mine = &mut self.mine;
                mine.clear();
                mine.extend((0..self.count as i64).filter(|&i| self.row[i as usize] == r as i64));
                // never more than the row holds: current[r] counts these lights
                self.rng
                    .choice_indices_into(
                        mine.len(),
                        (current[r] - target[r]) as usize,
                        &mut self.picks,
                        &mut self.hash,
                    )
                    .expect("a row gives up at most the lights it has");
                free.extend(self.picks.iter().map(|&i| mine[i as usize]));
            }
        }
        // A permutation of no free light draws nothing
        let pool = &mut self.pool;
        self.rng.permutation_of_into(free, pool);
        for &light in pool.iter() {
            self.row[light as usize] = UNASSIGNED;
        }
        let mut start = 0usize;
        for r in 0..k {
            if target[r] > current[r] {
                let need = (target[r] - current[r]) as usize;
                for &light in &self.pool[start..start + need] {
                    self.row[light as usize] = r as i64;
                }
                start += need;
            }
        }
    }
}

impl AllocateNode {
    /// Each light's row's colour (a row holding NaN or inf as black), or black.
    fn fill(&self, rows: &Array2<f32>, mut out: ndarray::ArrayViewMut2<'_, f32>) {
        for (light, mut target) in out.rows_mut().into_iter().enumerate() {
            let r = self.row[light];
            let source = (r >= 0).then(|| rows.row(r as usize));
            match source {
                Some(source) if source.iter().all(|v| v.is_finite()) => target.assign(&source),
                _ => target.fill(0.0),
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for AllocateNode {
    node_accessors!();

    fn apply_update(&mut self, _update: Box<dyn std::any::Any + Send>) {
        // Only the base settings change in place; commit_update applies them
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(colors), Some(shares)) =
            (io.read("colors")?.cloned(), io.read("shares")?.cloned())
        else {
            return Ok(());
        };
        let payload = matrix_of(&colors, self.base.id())?;
        let rows = payload.data();
        let mut weights = std::mem::take(&mut self.weights);
        weights.clear();
        weights.extend(
            matrix_of(&shares, self.base.id())?
                .data()
                .iter()
                .map(|&v| f64::from(v)),
        );
        let k = rows.nrows().min(weights.len());
        weights.truncate(k);
        for w in &mut weights {
            *w = if w.is_finite() { w.max(0.0) } else { 0.0 };
        }
        self.reallocate(&weights);
        self.weights = weights;

        let stamp_at = colors.timestamp().max(shares.timestamp());
        if !keeps_type(payload, rows.ncols()) {
            let mut out = Array2::<f32>::zeros((self.count, rows.ncols()));
            self.fill(rows, out.view_mut());
            let out = clone_payload_like(payload, out);
            return io.write("out", self.base.frame(&self.topic, stamp_at, out));
        }
        stamp(&mut self.header, &self.base, stamp_at);
        retag(&mut self.header, payload);
        let out = io.acquire_with("out", self.count, Some(rows.ncols()))?.buf;
        self.fill(rows, out);
        io.commit("out", &self.header)
    }
}

/// The reload check ([`NodeType::with_update`]): a change of `count` or `seed` restarts the node
/// (Python's `restart_on_change`); any other change is taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    // Python's restart_on_change: count and seed fix the draw
    let (o, c) = (AllocateConfig::parse(old)?, AllocateConfig::parse(new)?);
    if c.count != o.count || c.seed != o.seed {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "AllocateNode",
    NodeKind::Transform,
    AllocateNode::build,
    schema::<AllocateConfig>
)
.with_update(update)
.with_aliases(&["Allocate"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    const RED: [f32; 3] = [1.0, 0.0, 0.0];
    const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
    const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
    const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

    struct Driver {
        node: AllocateNode,
        io: TestIo,
        n: u64,
    }

    impl Driver {
        fn new(count: usize, seed: Option<u64>) -> Self {
            let node = AllocateNode::new(
                &AllocateConfig::parse(&with_id("lights", json!({"count": count, "seed": seed})))
                    .unwrap(),
            );
            let io = TestIo::for_node(&node);
            Self { node, io, n: 0 }
        }

        fn pull(&mut self, colors: &[[f32; 3]], shares: &[f32]) -> Array2<f32> {
            let rows: Vec<&[f32]> = colors.iter().map(|c| &c[..]).collect();
            self.io.set("colors", frame(self.n as f64, m(&rows)));
            self.io.set("shares", frame(self.n as f64, col(shares)));
            let t = self.n as f64 * 0.025;
            rasl_graph::testing::pull(&mut self.node, &tick(self.n, t, 0.025), &mut self.io)
                .unwrap();
            self.n += 1;
            data(self.io.last("out").unwrap()).clone()
        }

        fn rows(&self) -> Vec<i64> {
            self.node.rows().to_vec()
        }
    }

    fn count(lights: &Array2<f32>, colour: [f32; 3]) -> usize {
        lights
            .rows()
            .into_iter()
            .filter(|r| r.iter().zip(colour).all(|(a, b)| (a - b).abs() <= 1e-6))
            .count()
    }

    fn bincount(rows: &[i64], k: usize) -> Vec<i64> {
        let mut c = vec![0; k];
        for &r in rows {
            if r >= 0 {
                c[r as usize] += 1;
            }
        }
        c
    }

    #[test]
    fn test_apportion_rounds_each_quota_down_or_up_and_keeps_the_sum() {
        assert_eq!(apportion(&[3.0, 3.0, 4.0], &[0, 0, 0]), [3, 3, 4]);
        let counts = apportion(&[2.5, 2.5, 5.0], &[0, 0, 0]);
        assert_eq!(counts.iter().sum::<i64>(), 10);
        let mut rng = Generator::new(0);
        let mut current = vec![0i64; 6];
        for _ in 0..200 {
            let shares: Vec<f64> = rng.random_f64_n(6).iter().map(|v| v.powi(3)).collect();
            let total: f64 = shares.iter().sum();
            let quotas: Vec<f64> = shares.iter().map(|s| s / total * 530.0).collect();
            let new = apportion(&quotas, &current);
            assert_eq!(new.iter().sum::<i64>(), 530);
            assert!(new
                .iter()
                .zip(&quotas)
                .all(|(n, q)| (*n as f64 - q).abs() < 1.0));
            current = new;
        }
    }

    #[test]
    fn test_apportion_keeps_a_count_while_it_is_still_its_quota_rounded_either_way() {
        for quotas in [
            [3.4, 6.6],
            [2.6, 7.4],
            [3.0, 7.0],
            [2.01, 7.99],
            [3.999, 6.001],
        ] {
            assert_eq!(apportion(&quotas, &[3, 7]), [3, 7]);
        }
        assert_eq!(apportion(&[4.2, 5.8], &[3, 7]), [4, 6]);
    }

    #[test]
    fn test_each_colour_gets_its_share_of_the_lights_and_black_turns_lights_off() {
        let lights = Driver::new(530, Some(1)).pull(&[RED, BLUE, BLACK], &[0.3, 0.1, 0.6]);
        assert_eq!(lights.dim(), (530, 3));
        assert_eq!(
            (
                count(&lights, RED),
                count(&lights, BLUE),
                count(&lights, BLACK)
            ),
            (159, 53, 318)
        );
        let lights = Driver::new(530, Some(1)).pull(&[RED, BLUE], &[3.0, 1.0]);
        assert_eq!((count(&lights, RED), count(&lights, BLUE)), (398, 132));
    }

    #[test]
    fn test_a_colour_s_lights_are_scattered_over_the_string() {
        let lights = Driver::new(530, Some(1)).pull(&[RED, BLUE], &[0.5, 0.5]);
        let red: Vec<bool> = lights.rows().into_iter().map(|r| r[0] == 1.0).collect();
        let share = |s: &[bool]| s.iter().filter(|&&b| b).count() as f64 / s.len() as f64;
        assert!(
            (0.4..0.6).contains(&share(&red[..265])) && (0.4..0.6).contains(&share(&red[265..]))
        );
        let runs = red.windows(2).filter(|w| w[0] != w[1]).count();
        assert!(runs > 200);
    }

    #[test]
    fn test_a_share_change_moves_only_the_lights_it_requires() {
        let mut d = Driver::new(530, Some(1));
        let colours = [RED, GREEN, BLUE, BLACK];
        let mut shares = [0.4f64, 0.3, 0.2, 0.1];
        let f32s = |s: &[f64; 4]| s.map(|v| v as f32);
        let before = d.pull(&colours, &f32s(&shares));
        let mut rows_before = d.rows();
        let mut rng = Generator::new(4);
        let mut lights = before.clone();
        for _ in 0..100 {
            for s in &mut shares {
                *s = (*s + (rng.random_f64() - 0.5) * 0.03).max(0.0);
            }
            lights = d.pull(&colours, &f32s(&shares));
            let counts_before = bincount(&rows_before, 4);
            let counts = bincount(&d.rows(), 4);
            let total: f64 = f32s(&shares).iter().map(|&v| f64::from(v)).sum();
            for (c, s) in counts.iter().zip(f32s(&shares)) {
                assert!((*c as f64 - f64::from(s) / total * 530.0).abs() < 1.0);
            }
            let moved = d
                .rows()
                .iter()
                .zip(&rows_before)
                .filter(|(a, b)| a != b)
                .count() as i64;
            let need: i64 = counts
                .iter()
                .zip(&counts_before)
                .map(|(a, b)| (a - b).max(0))
                .sum();
            assert_eq!(moved, need);
            rows_before = d.rows();
        }
        assert_ne!(before, lights);
    }

    #[test]
    fn test_the_lights_that_leave_a_row_are_picked_at_random_along_the_string() {
        let mut d = Driver::new(530, Some(1));
        d.pull(&[RED, BLUE], &[0.5, 0.5]);
        let red: Vec<usize> = (0..530).filter(|&i| d.rows()[i] == 0).collect();
        d.pull(&[RED, BLUE], &[0.25, 0.75]);
        let left: Vec<usize> = red.iter().copied().filter(|&i| d.rows()[i] == 1).collect();
        assert_eq!(left.len(), 132);
        let ranks: Vec<f64> = left
            .iter()
            .map(|l| red.partition_point(|r| r < l) as f64 / red.len() as f64)
            .collect();
        let mean = ranks.iter().sum::<f64>() / ranks.len() as f64;
        assert!(0.35 < mean && mean < 0.65);
        assert!(ranks.iter().copied().fold(1.0, f64::min) < 0.1);
        assert!(ranks.iter().copied().fold(0.0, f64::max) > 0.9);
        let upper = left.iter().filter(|&&l| l >= 265).count() as f64 / left.len() as f64;
        assert!(0.3 < upper && upper < 0.7);
    }

    #[test]
    fn test_a_share_hovering_between_two_counts_moves_no_light() {
        let mut d = Driver::new(100, Some(1));
        d.pull(&[RED, BLUE], &[0.3, 0.7]);
        let rows = d.rows();
        for n in 0..50 {
            let wobble = if n % 2 == 1 { 0.009 } else { -0.009 };
            d.pull(&[RED, BLUE], &[0.3 + wobble, 0.7 - wobble]);
            assert_eq!(d.rows(), rows);
        }
    }

    #[test]
    fn test_a_new_colour_for_a_row_recolours_its_lights_without_moving_any() {
        let mut d = Driver::new(530, Some(1));
        d.pull(&[RED, BLUE], &[0.5, 0.5]);
        let rows = d.rows();
        let lights = d.pull(&[GREEN, BLUE], &[0.5, 0.5]);
        assert_eq!(d.rows(), rows);
        for (light, r) in lights.rows().into_iter().zip(&rows) {
            assert_eq!(light.to_vec() == GREEN, *r == 0);
        }
    }

    #[test]
    fn test_a_row_that_comes_or_goes_in_the_middle_leaves_the_others_lights_alone() {
        let mut d = Driver::new(530, Some(1));
        let four = [RED, GREEN, BLUE, BLACK];
        d.pull(&four, &[0.4, 0.0, 0.4, 0.2]);
        let rows = d.rows();
        d.pull(&four, &[0.3, 0.2, 0.3, 0.2]);
        let moved: Vec<usize> = (0..530).filter(|&i| d.rows()[i] != rows[i]).collect();
        assert_eq!(moved.len(), 106);
        assert!(moved.iter().all(|&i| d.rows()[i] == 1 && rows[i] != 3));
        let rows = d.rows();
        d.pull(&four, &[0.3, 0.0, 0.3, 0.4]);
        let moved: Vec<usize> = (0..530).filter(|&i| d.rows()[i] != rows[i]).collect();
        assert!(moved.iter().all(|&i| rows[i] == 1 && d.rows()[i] == 3));
        let rows = d.rows();
        d.pull(&[RED, GREEN], &[0.5, 0.5]);
        let after = d.rows();
        for (now, then) in after.iter().zip(&rows) {
            if *then < 2 {
                assert_eq!(now, then);
            }
        }
        assert_eq!(bincount(&d.rows(), 2), [265, 265]);
    }

    #[test]
    fn test_the_seed_repeats_the_draw_and_a_reread_moves_nothing() {
        let a = Driver::new(530, Some(7)).pull(&[RED, BLUE], &[0.5, 0.5]);
        let b = Driver::new(530, Some(7)).pull(&[RED, BLUE], &[0.5, 0.5]);
        let c = Driver::new(530, Some(8)).pull(&[RED, BLUE], &[0.5, 0.5]);
        assert!(a == b && a != c);
        let mut d = Driver::new(530, Some(7));
        let first = d.pull(&[RED, BLUE], &[0.5, 0.5]);
        rasl_graph::testing::pull(&mut d.node, &tick(9, 1.0, 0.025), &mut d.io).unwrap();
        assert_eq!(*data(d.io.last("out").unwrap()), first);
    }

    #[test]
    fn test_odd_inputs() {
        let mut d = Driver::new(10, Some(1));
        rasl_graph::testing::pull(&mut d.node, &tick(0, 0.0, 0.0), &mut d.io).unwrap();
        assert!(d.io.last("out").is_none());
        assert_eq!(
            d.pull(&[RED, BLUE], &[0.0, 0.0]),
            Array2::<f32>::zeros((10, 3))
        );
        let lights = d.pull(
            &[RED, [f32::NAN, 0.0, 0.0], BLUE],
            &[-1.0, 0.5, f32::NAN, 0.5],
        );
        assert_eq!(count(&lights, BLACK), 10);
    }

    fn allocate(colors: MatrixPayload, shares: &[f32], stamps: (f64, f64)) -> rasl_signal::Frame {
        let mut node = AllocateNode::new(
            &AllocateConfig::parse(&with_id("lights", json!({"count": 10, "seed": 1}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.set("colors", frame(stamps.0, colors));
        io.set("shares", frame(stamps.1, col(shares)));
        rasl_graph::testing::pull(&mut node, &TickContext::new(0, 0.0, 0.0, 1000.0), &mut io)
            .unwrap();
        io.last("out").unwrap().clone()
    }

    #[test]
    fn test_rows_of_any_width_are_gathered_as_they_are_never_regrouped() {
        let out = allocate(col(&[0.25, 0.75]), &[1.0, 1.0], (1.0, 1.0));
        assert_eq!(out.payload().payload_type(), &MATRIX);
        let mut values = flat(&out);
        values.sort_by(f32::total_cmp);
        assert_eq!(values, [[0.25f32; 5], [0.75; 5]].concat());
        let wide = Array2::from_shape_vec((2, 6), (0..12).map(|v| v as f32).collect()).unwrap();
        let out = allocate(MatrixPayload::new(wide.clone()), &[0.0, 1.0], (1.0, 1.0));
        assert_eq!(data(&out).dim(), (10, 6));
        assert!(data(&out).rows().into_iter().all(|r| r == wide.row(1)));
    }

    #[test]
    fn test_a_row_holding_nan_or_inf_comes_out_0() {
        let rows = m(&[&[f32::NAN, 0.5, 0.5, 1.0], &[f32::INFINITY, 1.0, 1.0, 1.0]]);
        let out = allocate(rows, &[1.0, 1.0], (1.0, 1.0));
        assert_eq!(*data(&out), Array2::<f32>::zeros((10, 4)));
    }

    #[test]
    fn test_stamped_with_the_later_of_its_two_inputs_never_the_wall_clock() {
        assert_eq!(allocate(m(&[&RED]), &[1.0], (3.5, 7.25)).timestamp(), 7.25);
        assert_eq!(allocate(m(&[&RED]), &[1.0], (9.0, 2.0)).timestamp(), 9.0);
        let mut d = Driver::new(530, Some(1));
        d.pull(&[RED], &[1.0]);
        rasl_graph::testing::pull(
            &mut d.node,
            &TickContext::new(9, 1.0, 0.025, 55.0),
            &mut d.io,
        )
        .unwrap();
        assert_eq!(d.io.last("out").unwrap().timestamp(), 0.0);
    }

    #[test]
    fn test_update_config_keeps_the_draw_and_a_new_count_or_seed_takes_a_restart() {
        let mut d = Driver::new(530, Some(3));
        let first = with_id("lights", json!({"count": 530, "seed": 3}));
        d.pull(&[RED, BLUE], &[0.5, 0.5]);
        let rows = d.rows();
        let settings = with_id(
            "lights",
            json!({"count": 530, "seed": 3, "metadata": {"room": "den"}}),
        );
        assert!(matches!(
            reload("AllocateNode", &mut d.node, &first, &settings),
            Reloaded::Applied
        ));
        assert_eq!(d.node.metadata().len(), 1);
        d.pull(&[RED, BLUE], &[0.5, 0.5]);
        assert_eq!(d.rows(), rows);
        for changed in [
            json!({"count": 531, "seed": 3}),
            json!({"count": 530, "seed": 4}),
        ] {
            assert!(matches!(
                reload(
                    "AllocateNode",
                    &mut d.node,
                    &first,
                    &with_id("lights", changed)
                ),
                Reloaded::Restart
            ));
        }
    }

    /// The rows numpy's draws give (recorded from Python by fixtures/recorded.py).
    #[test]
    fn matches_numpy_draw_for_draw() {
        let mut node = AllocateNode::new(
            &AllocateConfig::parse(&with_id("l", json!({"count": 20, "seed": 1}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        let expected: [[i64; 20]; 3] = [
            [2, 0, 2, 2, 2, 2, 2, 0, 2, 2, 0, 0, 1, 2, 2, 2, 0, 1, 0, 2],
            [1, 0, 0, 1, 2, 0, 0, 0, 2, 2, 0, 0, 1, 2, 2, 2, 0, 1, 0, 0],
            [3, 3, 3, 3, 2, 3, 0, 0, 2, 2, 3, 3, 2, 2, 2, 2, 3, 3, 3, 2],
        ];
        let shares: [&[f32]; 3] = [&[0.3, 0.1, 0.6], &[0.5, 0.2, 0.3], &[0.1, 0.0, 0.4, 0.5]];
        for (i, (sh, want)) in shares.iter().zip(expected).enumerate() {
            let k: Vec<f32> = (0..sh.len()).map(|v| v as f32).collect();
            io.set("colors", frame(i as f64, col(&k)));
            io.set("shares", frame(i as f64, col(sh)));
            rasl_graph::testing::pull(&mut node, &tick(i as u64, 0.0, 0.0), &mut io).unwrap();
            assert_eq!(node.rows(), want, "pull {i}");
        }
    }
}
