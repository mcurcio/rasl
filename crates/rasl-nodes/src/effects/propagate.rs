//! Propagate: delays each row more than the one before, turning a change into a wave. A
//! port of `nodes/effects/propagate.py`.

use std::collections::VecDeque;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::MATRIX;
use rasl_units::Duration;
use serde::Deserialize;

use crate::support::{
    clone_payload_like, header, keeps_type, matrix_of, node_accessors, parse, retag, schema, stamp,
    Eased, MakeFrame, NodeBase,
};

/// Settings of a Propagate node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PropagateConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The delay of the last row; row i waits `spread x i / (N - 1)`.
    pub spread: Duration,
    /// When true the delay grows from the last row back to the first.
    #[serde(default)]
    pub reverse: bool,
}

crate::support::with_base!(PropagateConfig);

/// Row `i` of the output is row `i` of the input as it was `spread x i / (N - 1)` ago
/// (reversed with `reverse`): the newest input held at or before that moment, the oldest
/// held when none is. Time is the sum of the ticks' `dt`. A change of shape clears the
/// history; a pull with no frame writes nothing. Frames are stamped with the tick's wall time.
pub struct PropagateNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    topic: Arc<str>,
    /// Seconds; eases over a reload's transition ([`Eased`]), so the rows' delays glide.
    spread: Eased,
    reverse: bool,
    now: f64,
    started: bool,
    /// The input at each pull, oldest first, as copies: holding the input's own buffer
    /// would keep it from its output, which would then allocate a new one every tick.
    history: VecDeque<(f64, Array2<f32>)>,
    /// Copies let go of, refilled before any new one is made.
    spare: Vec<Array2<f32>>,
    /// Whether the history has been sized for the spread at the pull rate seen (done once
    /// per shape, at the first pull with a time step).
    sized: bool,
    /// `i / (N - 1)` per row.
    weights: Vec<f64>,
    header: rasl_graph::FrameHeader,
}

/// numpy's `searchsorted(times, value, side="right")`: how many times are at or before `value`.
fn after(times: &VecDeque<(f64, Array2<f32>)>, value: f64) -> usize {
    times.partition_point(|(t, _)| *t <= value)
}

impl PropagateNode {
    /// A node with these settings.
    pub fn new(config: &PropagateConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).same_as(&["input"]))]),
            topic: format!("propagate.{}", config.base.id).into(),
            spread: Eased::new(config.spread.seconds()),
            reverse: config.reverse,
            now: 0.0,
            started: false,
            history: VecDeque::new(),
            spare: Vec::new(),
            sized: false,
            weights: Vec::new(),
            header: header(
                &NodeBase::new(&config.base),
                &format!("propagate.{}", config.base.id).into(),
                0.0,
                &MATRIX,
            ),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&parse(value)?)))
    }

    /// Frames in the history.
    pub fn held(&self) -> usize {
        self.history.len()
    }

    /// Drop frames older than the newest one at or before `now - spread` (it is kept).
    fn trim(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let keep_from = after(&self.history, self.now - self.spread.value()) as i64 - 1;
        if keep_from > 0 {
            let spare = &mut self.spare;
            spare.extend(self.history.drain(..keep_from as usize).map(|(_, d)| d));
        }
    }
}

/// The most frames the history is sized for ahead of time (beyond that it grows as needed).
const MAX_PRESIZED: usize = 4096;

/// The most bytes of history made ahead of time in one pull (16 MiB), so a long spread on a
/// wide input is not one burst of hundreds of megabytes on the show thread; beyond it the
/// history grows a frame per pull as needed.
const MAX_PRESIZED_BYTES: usize = 16 << 20;

#[async_trait::async_trait]
impl Node for PropagateNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = *update
            .downcast::<PropagateConfig>()
            .expect("update gives a PropagateConfig");
        self.spread.retarget(c.spread.seconds(), seconds);
        self.reverse = c.reverse;
        self.trim();
    }

    fn fading(&self) -> bool {
        self.spread.is_fading()
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.started {
            self.now += tick.dt;
        }
        self.started = true;
        let spread = self.spread.at(tick.t);

        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let shape = payload.data().dim();
        if self.history.front().is_none_or(|(_, d)| d.dim() != shape) {
            self.spare.clear();
            self.history.clear();
            self.sized = false;
            let rows = shape.0;
            self.weights = if rows > 1 {
                (0..rows).map(|i| i as f64 / (rows - 1) as f64).collect()
            } else {
                vec![0.0; rows]
            };
        }
        if !self.sized && tick.dt > 0.0 {
            // Every frame the spread can reach at this pull rate, made now rather than one
            // per pull for the first `spread` seconds: the history then only recycles. A
            // longer spread or a faster rate later grows it again (a bounded ramp).
            self.sized = true;
            let reach = self.spread.value().max(self.spread.target()) / tick.dt;
            let frame_bytes = (shape.0 * shape.1 * std::mem::size_of::<f32>()).max(1);
            let frames = (reach.ceil() as usize)
                .saturating_add(2)
                .min(MAX_PRESIZED)
                .min(MAX_PRESIZED_BYTES / frame_bytes);
            let have = self.history.len() + self.spare.len();
            self.history.reserve(frames);
            self.spare.reserve(frames);
            for _ in have..frames {
                self.spare.push(Array2::zeros(shape));
            }
        }
        let mut copy = self.spare.pop().unwrap_or_else(|| Array2::zeros(shape));
        copy.assign(payload.data());
        self.history.push_back((self.now, copy));
        self.trim();

        let rows = shape.0;
        if !keeps_type(payload, shape.1) {
            let mut out = Array2::<f32>::zeros(shape);
            self.pick_rows(spread, out.view_mut());
            let out = clone_payload_like(payload, out);
            return io.write("out", self.base.frame(&self.topic, tick.wall_time, out));
        }
        // clone_payload_like's type and labels, the node's own topic and metadata
        stamp(&mut self.header, &self.base, tick.wall_time);
        retag(&mut self.header, payload);
        let out = io.acquire_with("out", rows, Some(shape.1))?.buf;
        self.pick_rows(spread, out);
        io.commit("out", &self.header)
    }
}

impl PropagateNode {
    /// Each row from the frame `spread` times its weight ago.
    fn pick_rows(&self, spread: f64, mut out: ndarray::ArrayViewMut2<'_, f32>) {
        let rows = out.nrows();
        for row in 0..rows {
            let w = if self.reverse {
                self.weights[rows - 1 - row]
            } else {
                self.weights[row]
            };
            let target = self.now - spread * w;
            let pick = (after(&self.history, target) as i64 - 1).max(0) as usize;
            out.row_mut(row).assign(&self.history[pick].1.row(row));
        }
    }
}

/// The reload check ([`NodeType::with_update`]): every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(parse::<PropagateConfig>(
        new,
    )?)))
}

register_node!(NodeType::new(
    "PropagateNode",
    NodeKind::Transform,
    PropagateNode::build,
    schema::<PropagateConfig>
)
.with_update(update)
.with_continuous(&["spread"])
.with_aliases(&["Propagate"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    const DT: f64 = 0.25;

    struct Driver {
        node: PropagateNode,
        io: TestIo,
        dt: f64,
        pulls: u64,
    }

    impl Driver {
        fn new(dt: f64, settings: serde_json::Value) -> Self {
            let node = PropagateNode::new(&parse(&with_id("pr", settings)).unwrap());
            let io = TestIo::for_node(&node);
            Self {
                node,
                io,
                dt,
                pulls: 0,
            }
        }

        fn pull(&mut self, input: Array2<f32>) -> Array2<f32> {
            self.io
                .set("input", frame(self.pulls as f64, MatrixPayload::new(input)));
            let dt = if self.pulls > 0 { self.dt } else { 0.0 };
            let t = self.pulls as f64 * self.dt;
            rasl_graph::testing::pull(
                &mut self.node,
                &TickContext::new(self.pulls, t, dt, 0.0),
                &mut self.io,
            )
            .unwrap();
            self.pulls += 1;
            data(self.io.last("out").unwrap()).clone()
        }

        fn held(&self) -> usize {
            self.node.held()
        }
    }

    fn level(rows: usize, value: f32) -> Array2<f32> {
        Array2::from_elem((rows, 1), value)
    }

    fn column(a: &Array2<f32>) -> Vec<f32> {
        a.column(0).to_vec()
    }

    #[test]
    fn test_step_reaches_row_zero_at_once_and_last_row_after_spread() {
        let mut d = Driver::new(DT, json!({"spread": "1s"}));
        for _ in 0..3 {
            d.pull(level(5, 0.0));
        }
        let outs: Vec<Vec<f32>> = (0..5).map(|_| column(&d.pull(level(5, 1.0)))).collect();
        assert_eq!(outs[0], [1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(outs[1], [1.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(outs[2], [1.0, 1.0, 1.0, 0.0, 0.0]);
        assert_eq!(outs[3], [1.0, 1.0, 1.0, 1.0, 0.0]);
        assert_eq!(outs[4], [1.0, 1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn test_reverse_flips_the_direction() {
        let mut d = Driver::new(DT, json!({"spread": "1s", "reverse": true}));
        for _ in 0..3 {
            d.pull(level(5, 0.0));
        }
        assert_eq!(column(&d.pull(level(5, 1.0))), [0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(column(&d.pull(level(5, 1.0))), [0.0, 0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn test_rows_keep_their_own_values_and_components() {
        let mut d = Driver::new(DT, json!({"spread": "0.5s"}));
        let a = ndarray::arr2(&[[1.0f32, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]);
        let b = &a + 10.0;
        d.pull(a.clone());
        let out = d.pull(b.clone());
        assert_eq!(out.row(0), b.row(0));
        assert_eq!(out.row(1), a.row(1));
        assert_eq!(out.row(2), a.row(2));
    }

    #[test]
    fn test_single_row_has_no_delay() {
        let mut d = Driver::new(DT, json!({"spread": "2s"}));
        d.pull(level(1, 0.0));
        let out = d.pull(level(1, 1.0));
        assert_eq!(out.dim(), (1, 1));
        assert_eq!(out[[0, 0]], 1.0);
    }

    #[test]
    fn test_before_history_exists_shows_the_oldest_frame() {
        let mut d = Driver::new(DT, json!({"spread": "10s"}));
        assert_eq!(column(&d.pull(level(3, 0.5))), [0.5, 0.5, 0.5]);
        assert_eq!(column(&d.pull(level(3, 0.75))), [0.75, 0.5, 0.5]);
    }

    #[test]
    fn test_shape_change_clears_the_history() {
        let mut d = Driver::new(DT, json!({"spread": "1s"}));
        for _ in 0..4 {
            d.pull(level(5, 0.0));
        }
        let out = d.pull(level(3, 1.0));
        assert_eq!(column(&out), [1.0, 1.0, 1.0]);
        assert_eq!(d.held(), 1);
    }

    #[test]
    fn test_shorter_spread_on_reload_trims_the_history() {
        let mut d = Driver::new(DT, json!({"spread": "4s"}));
        for _ in 0..20 {
            d.pull(level(5, 0.0));
        }
        assert_eq!(d.held(), 17);
        assert!(matches!(
            reload(
                "PropagateNode",
                &mut d.node,
                &with_id("pr", json!({"spread": "4s"})),
                &with_id("pr", json!({"spread": "1s"}))
            ),
            Reloaded::Applied
        ));
        assert_eq!(d.held(), 5);
        assert_eq!(column(&d.pull(level(5, 1.0))), [1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(d.held(), 5);
    }

    #[test]
    fn test_history_is_bounded_by_spread_and_rate() {
        let mut d = Driver::new(DT, json!({"spread": "1s"}));
        for _ in 0..500 {
            d.pull(level(5, 0.0));
        }
        assert!(d.held() <= 6);
    }

    #[test]
    fn test_time_comes_from_dt_not_from_pull_count() {
        let mut fast = Driver::new(0.125, json!({"spread": "1s"}));
        let mut slow = Driver::new(0.5, json!({"spread": "1s"}));
        for d in [&mut fast, &mut slow] {
            for _ in 0..2 {
                d.pull(level(3, 0.0));
            }
        }
        let f: Vec<Vec<f32>> = (0..9).map(|_| column(&fast.pull(level(3, 1.0)))).collect();
        let s: Vec<Vec<f32>> = (0..3).map(|_| column(&slow.pull(level(3, 1.0)))).collect();
        assert_eq!(f[0], [1.0, 0.0, 0.0]);
        assert_eq!(f[3], [1.0, 0.0, 0.0]);
        assert_eq!(f[4], [1.0, 1.0, 0.0]);
        assert_eq!(f[7], [1.0, 1.0, 0.0]);
        assert_eq!(f[8], [1.0, 1.0, 1.0]);
        assert_eq!(s[0], [1.0, 0.0, 0.0]);
        assert_eq!(s[1], [1.0, 1.0, 0.0]);
        assert_eq!(s[2], [1.0, 1.0, 1.0]);
    }

    #[test]
    fn test_each_written_frame_carries_the_tick_time() {
        let mut node = PropagateNode::new(&parse(&with_id("pr", json!({"spread": "1s"}))).unwrap());
        let mut io = TestIo::for_node(&node);
        io.set("input", frame(6.0, MatrixPayload::new(level(5, 1.0))));
        let mut stamps = Vec::new();
        for n in 0..3u64 {
            let t = TickContext::new(
                n,
                n as f64 * DT,
                if n > 0 { DT } else { 0.0 },
                10.0 + n as f64,
            );
            rasl_graph::testing::pull(&mut node, &t, &mut io).unwrap();
            stamps.push(io.last("out").unwrap().timestamp());
        }
        assert_eq!(stamps, [10.0, 11.0, 12.0]);
    }

    #[test]
    fn test_time_passes_while_the_input_has_no_frame() {
        let mut node = PropagateNode::new(&parse(&with_id("pr", json!({"spread": "1s"}))).unwrap());
        let mut io = TestIo::for_node(&node);
        let mut pull = |n: u64, value: Option<f32>| -> Vec<f32> {
            match value {
                None => {
                    io.clear("input");
                }
                Some(v) => {
                    io.set("input", frame(n as f64, MatrixPayload::new(level(5, v))));
                }
            }
            let before = io.written("out").len();
            let t = TickContext::new(n, n as f64 * DT, if n > 0 { DT } else { 0.0 }, 0.0);
            rasl_graph::testing::pull(&mut node, &t, &mut io).unwrap();
            if io.written("out").len() == before {
                Vec::new()
            } else {
                column(data(io.last("out").unwrap()))
            }
        };
        for n in 0..4 {
            pull(n, Some(0.0));
        }
        pull(4, Some(0.5));
        for n in 5..8 {
            assert!(pull(n, None).is_empty());
        }
        assert_eq!(pull(8, Some(1.0)), [1.0, 0.5, 0.5, 0.5, 0.5]);
    }

    #[test]
    fn test_propagate_no_frame_writes_nothing() {
        let mut node = PropagateNode::new(&parse(&with_id("pr", json!({"spread": "1s"}))).unwrap());
        let mut io = TestIo::for_node(&node);
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert!(io.last("out").is_none());
    }

    #[test]
    fn test_pull_is_well_under_one_millisecond() {
        let mut d = Driver::new(0.025, json!({"spread": "3s"}));
        let input = Array2::from_shape_fn((530, 3), |(r, c)| ((r * 3 + c) % 7) as f32 / 7.0);
        for _ in 0..200 {
            d.pull(input.clone());
        }
        assert!(d.held() >= 120);
        let mut samples = Vec::new();
        for _ in 0..200 {
            let start = std::time::Instant::now();
            d.pull(input.clone());
            samples.push(start.elapsed().as_secs_f64());
        }
        samples.sort_by(f64::total_cmp);
        // Python's 1 ms budget in release. Debug builds (which CI tests) take about 0.4 ms,
        // and a busy runner pushed that past 1 ms, so they get 3 ms: slack for load, still
        // well under a 25 ms frame
        let budget = if cfg!(debug_assertions) { 0.003 } else { 0.001 };
        assert!(samples[100] < budget, "median {}", samples[100]);
    }
}
