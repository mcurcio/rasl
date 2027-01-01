//! MatchDistribution: rows that take on the distribution of a weighted set of rows, each
//! moving as little as it can.

use std::sync::Arc;

use rasl_color::payloads::{model_of, HSBK, HSL, HSV, OKHSL, OKHSV, OKLCH};
use rasl_color::Model;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::distribution::Cloud;
use rasl_signal::rng::Generator;
use rasl_signal::{share, MATRIX};
use rasl_units::Duration;
use serde::Deserialize;

use crate::support::{
    blank_header, check, clone_payload_like, entropy_seed, keeps_type, matrix_of, node_accessors,
    parse, retag, schema, stamp, MakeFrame, NodeBase,
};

fn default_period() -> Duration {
    Duration::from_seconds(0.07).expect("a duration")
}

/// Settings of a MatchDistribution node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchDistributionConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Number of rows in the output, at least 1.
    pub count: i64,
    /// Response time (`70ms`, `1s`): how fast the rows follow a change; `0ms` follows at once
    /// and is never quite still.
    #[serde(default = "default_period")]
    pub smooth_period: Duration,
    /// Seed for the random draws; unset draws differently each start.
    #[serde(default)]
    pub seed: Option<u64>,
}

crate::support::with_base!(MatchDistributionConfig);

impl MatchDistributionConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `count`, one below 1 or a bad duration.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("count", c.count as f64, 1.0)?;
        Ok(c)
    }
}

/// `count` rows spread over the values of `rows` as `rows` themselves are, each counting for
/// its share ([`Cloud`]). An output row keeps moving from where it was, toward the nearest
/// arrangement with that distribution, so a picture whose parts only change places moves
/// nothing. The smoothing is part of the move, not a Smooth after it: only small steps, each
/// along axes drawn anew, bring the rows to rest. A reload that changes `count` or `seed` rebuilds the node.
pub struct MatchDistributionNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
    count: usize,
    period: f64,
    cloud: Cloud,
    /// The colour model the points are in; `None` for plain numbers.
    model: Option<Model>,
    /// The newest of the inputs' stamps at the last pull, and the stamp last written.
    last_stamp: Option<f64>,
    out_stamp: f64,
    shares: Vec<f64>,
    header: rasl_graph::FrameHeader,
}

impl MatchDistributionNode {
    /// A node with these settings.
    pub fn new(config: &MatchDistributionConfig) -> Self {
        let count = config.count as usize;
        let base = NodeBase::new(&config.base);
        let mut rows = InputPortSpec::new(&MATRIX).describe(
            "n rows of any type, a few values wide, whose values are positions, such as OKLab \
             colours; not a colour with a hue angle",
        );
        // A hue is an angle: the distance from 0.99 to 0.01 turns is not 0.98
        rows.refuses = vec![&HSL, &HSV, &OKHSL, &OKHSV, &HSBK, &OKLCH];
        Self {
            header: blank_header(&base, &MATRIX),
            base,
            inputs: PortSpecs::new([
                ("rows", rows),
                (
                    "shares",
                    InputPortSpec::new(&MATRIX).components(1).describe(
                        "How much each row counts, n x 1, 0 or more; NaN and negative read as 0",
                    ),
                ),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .same_as(&["rows"])
                    .count(CountSpec::Fixed(count))
                    .describe("count rows spread as the input rows are: rows' type and width"),
            )]),
            topic: format!("match_distribution.{}", config.base.id).into(),
            count,
            period: config.smooth_period.seconds(),
            cloud: Cloud::new(
                count,
                Generator::new(config.seed.map_or_else(entropy_seed, u128::from)),
            ),
            model: None,
            last_stamp: None,
            out_stamp: 0.0,
            shares: Vec::new(),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&MatchDistributionConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for MatchDistributionNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        if let Ok(config) = update.downcast::<MatchDistributionConfig>() {
            self.period = config.smooth_period.seconds();
        }
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(rows), Some(shares)) = (io.read("rows")?.cloned(), io.read("shares")?.cloned())
        else {
            return Ok(());
        };
        let payload = matrix_of(&rows, self.base.id())?;
        // Places in one model mean nothing in another
        let model = model_of(payload);
        if self.model != model {
            self.model = model;
            self.cloud.clear();
        }
        let data = payload.data();
        self.shares.clear();
        self.shares.extend(
            matrix_of(&shares, self.base.id())?
                .data()
                .iter()
                .map(|&v| f64::from(v)),
        );
        let moved = self
            .cloud
            .follow(data.view(), &self.shares, share(tick.dt, self.period, 0.0));

        // A new input's stamp is passed on; rows that moved on their own are stamped with the
        // tick's time, so a reader that waits for a new stamp sees them (as Smooth does)
        let stamp_at = rows.timestamp().max(shares.timestamp());
        if self.last_stamp != Some(stamp_at) {
            self.last_stamp = Some(stamp_at);
            self.out_stamp = stamp_at;
        } else if moved {
            self.out_stamp = tick.wall_time;
        }
        if !keeps_type(payload, data.ncols()) {
            let mut out = ndarray::Array2::<f32>::zeros((self.count, data.ncols()));
            self.cloud.write_into(out.view_mut());
            let out = clone_payload_like(payload, out);
            return io.write("out", self.base.frame(&self.topic, self.out_stamp, out));
        }
        stamp(&mut self.header, &self.base, self.out_stamp);
        retag(&mut self.header, payload);
        let out = io.acquire_with("out", self.count, Some(data.ncols()))?.buf;
        self.cloud.write_into(out);
        io.commit("out", &self.header)
    }
}

/// The reload check ([`NodeType::with_update`]): `count` and `seed` fix the draw, so a change
/// of either restarts the node; `smooth_period` is taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (
        MatchDistributionConfig::parse(old)?,
        MatchDistributionConfig::parse(new)?,
    );
    if c.count != o.count || c.seed != o.seed {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "MatchDistributionNode",
    NodeKind::Transform,
    MatchDistributionNode::build,
    schema::<MatchDistributionConfig>
)
.with_update(update)
.with_aliases(&["MatchDistribution"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::Array2;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    struct Driver {
        node: MatchDistributionNode,
        io: TestIo,
        n: u64,
        dt: f64,
    }

    impl Driver {
        fn new(settings: serde_json::Value) -> Self {
            let config = MatchDistributionConfig::parse(&with_id("lights", settings)).unwrap();
            let node = MatchDistributionNode::new(&config);
            let io = TestIo::for_node(&node);
            Self {
                node,
                io,
                n: 0,
                dt: 0.025,
            }
        }

        fn again(&mut self) -> Array2<f32> {
            let t = self.n as f64 * self.dt;
            rasl_graph::testing::pull(&mut self.node, &tick(self.n, t, self.dt), &mut self.io)
                .unwrap();
            self.n += 1;
            data(self.io.last("out").unwrap()).clone()
        }

        fn pull(&mut self, rows: MatrixPayload, shares: &[f32]) -> Array2<f32> {
            self.io.set("rows", frame(self.n as f64, rows));
            self.io.set("shares", frame(self.n as f64, col(shares)));
            self.again()
        }
    }

    fn oklab(rows: &[[f32; 3]]) -> MatrixPayload {
        let rows: Vec<&[f32]> = rows.iter().map(|r| &r[..]).collect();
        rasl_color::new_color(&rasl_color::payloads::OKLAB, data_of(&rows), None).unwrap()
    }

    fn data_of(rows: &[&[f32]]) -> Array2<f32> {
        m(rows).data().clone()
    }

    fn near(out: &Array2<f32>, row: [f32; 3]) -> usize {
        out.rows()
            .into_iter()
            .filter(|r| r.iter().zip(row).all(|(a, b)| (a - b).abs() < 0.02))
            .count()
    }

    const A: [f32; 3] = [0.5, 0.2, 0.1];
    const B: [f32; 3] = [0.8, -0.1, -0.2];
    const C: [f32; 3] = [0.3, 0.0, 0.25];

    #[test]
    fn the_rows_follow_the_shares_and_keep_the_type() {
        let mut d = Driver::new(json!({"count": 100, "seed": 1}));
        let out = d.pull(oklab(&[A, B]), &[0.75, 0.25]);
        assert_eq!((near(&out, A), near(&out, B)), (75, 25));
        let payload = d.io.last("out").unwrap().payload().as_matrix().unwrap();
        assert_eq!(payload.payload_type(), &rasl_color::payloads::OKLAB);
        for _ in 0..80 {
            d.pull(oklab(&[A, B, C]), &[0.25, 0.25, 0.5]);
        }
        let out = d.again();
        assert_eq!((near(&out, A), near(&out, B), near(&out, C)), (25, 25, 50));
    }

    #[test]
    fn how_far_it_gets_depends_on_the_time_not_on_the_pulls() {
        let after = |dt: f64, pulls: usize| {
            let mut d = Driver::new(json!({"count": 50, "seed": 1, "smooth_period": "100ms"}));
            d.dt = dt;
            d.pull(col(&[0.0]), &[1.0]);
            (0..pulls)
                .map(|_| d.pull(col(&[1.0]), &[1.0]))
                .last()
                .unwrap()[[0, 0]]
        };
        let want = 1.0 - (-1.0f32).exp();
        assert!((after(0.1, 1) - want).abs() < 1e-5);
        assert!((after(0.01, 10) - want).abs() < 1e-5);
    }

    #[test]
    fn a_period_of_0_follows_at_once() {
        let mut d = Driver::new(json!({"count": 5, "smooth_period": "0ms"}));
        d.pull(col(&[0.0]), &[1.0]);
        assert!(d
            .pull(col(&[3.0]), &[1.0])
            .iter()
            .all(|&v| (v - 3.0).abs() < 1e-6));
    }

    #[test]
    fn the_seed_repeats_the_draw() {
        let run = |seed: u64| {
            let mut d = Driver::new(json!({"count": 60, "seed": seed}));
            d.pull(oklab(&[A, B]), &[1.0, 1.0]);
            d.pull(oklab(&[B, C]), &[1.0, 2.0])
        };
        assert_eq!(run(4), run(4));
        assert_ne!(run(4), run(5));
    }

    #[test]
    fn it_writes_nothing_before_both_inputs_and_0_while_no_row_has_counted() {
        let mut d = Driver::new(json!({"count": 4}));
        d.io.set("rows", frame(0.0, oklab(&[A])));
        rasl_graph::testing::pull(&mut d.node, &tick(0, 0.0, 0.025), &mut d.io).unwrap();
        assert!(d.io.last("out").is_none());
        assert_eq!(d.pull(oklab(&[A]), &[0.0]), Array2::<f32>::zeros((4, 3)));
        let lit = d.pull(oklab(&[A]), &[1.0]);
        assert_eq!(near(&lit, A), 4);
        assert_eq!(d.pull(oklab(&[B]), &[0.0]), lit);
    }

    #[test]
    fn rows_of_another_model_place_the_points_again() {
        let mut d = Driver::new(json!({"count": 6, "smooth_period": "10s"}));
        d.pull(oklab(&[B]), &[1.0]);
        let green = m(&[&[0.1, 0.9, 0.2]]).data().clone();
        let rgb = rasl_color::new_color(&rasl_color::payloads::RGB, green, None).unwrap();
        let out = d.pull(rgb, &[1.0]);
        assert_eq!(near(&out, [0.1, 0.9, 0.2]), 6);
    }

    #[test]
    fn a_type_with_a_check_of_its_own_comes_out_as_a_plain_matrix() {
        let cells = rasl_color::new_color(&rasl_color::payloads::RGB, data_of(&[&A, &C]), None);
        let cells = rasl_color::hue_table::read_cells(&cells.unwrap().into()).unwrap();
        let table = rasl_color::hue_table::measure(&cells, 0.04).unwrap();
        let mut d = Driver::new(json!({"count": 9}));
        let n = table.data().nrows();
        d.pull(table, &vec![1.0; n]);
        let out = d.io.last("out").unwrap().payload().as_matrix().unwrap();
        assert_eq!(out.payload_type(), &MATRIX);
    }

    #[test]
    fn the_stamp_is_the_newer_input_s_and_holds_while_nothing_moves() {
        for (rows, shares) in [(3.0, 8.0), (8.0, 3.0)] {
            let mut d = Driver::new(json!({"count": 2}));
            d.io.set("rows", frame(rows, col(&[0.5])));
            d.io.set("shares", frame(shares, col(&[0.0])));
            for n in 0..2 {
                let now = TickContext::new(n, 0.025 * n as f64, 0.025, 77.0);
                rasl_graph::testing::pull(&mut d.node, &now, &mut d.io).unwrap();
                assert_eq!(d.io.last("out").unwrap().timestamp(), 8.0);
            }
        }
    }

    #[test]
    fn a_new_input_keeps_its_stamp_and_a_move_of_its_own_takes_the_tick_s() {
        let mut d = Driver::new(json!({"count": 4, "smooth_period": "1s"}));
        d.pull(col(&[0.0]), &[1.0]);
        d.pull(col(&[1.0]), &[1.0]);
        assert_eq!(d.io.last("out").unwrap().timestamp(), 1.0);
        let now = TickContext::new(9, 0.2, 0.025, 77.0);
        rasl_graph::testing::pull(&mut d.node, &now, &mut d.io).unwrap();
        assert_eq!(d.io.last("out").unwrap().timestamp(), 77.0);
    }

    #[test]
    fn a_reload_takes_a_new_period_in_place_and_restarts_for_a_count_or_seed() {
        let mut d = Driver::new(json!({"count": 4, "seed": 1, "smooth_period": "10s"}));
        let first = with_id(
            "lights",
            json!({"count": 4, "seed": 1, "smooth_period": "10s"}),
        );
        d.pull(col(&[0.0]), &[1.0]);
        let quick = with_id(
            "lights",
            json!({"count": 4, "seed": 1, "smooth_period": "0ms"}),
        );
        assert!(matches!(
            reload("MatchDistributionNode", &mut d.node, &first, &quick),
            Reloaded::Applied
        ));
        assert!(d.pull(col(&[1.0]), &[1.0]).iter().all(|&v| v == 1.0));
        for changed in [
            json!({"count": 5, "seed": 1}),
            json!({"count": 4, "seed": 2}),
        ] {
            assert!(matches!(
                reload(
                    "MatchDistributionNode",
                    &mut d.node,
                    &first,
                    &with_id("lights", changed)
                ),
                Reloaded::Restart
            ));
        }
    }
}
