//! Smooth: exponential smoothing of frames, with an optional slew limit. A port of
//! `nodes/effects/smooth.py`.

use ndarray::Array2;
use rasl_color::payloads::model_of;
use rasl_color::{difference, difference_at, wrap_hue, wrap_hues, Model};
use rasl_graph::node::registry::PlanView;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PlanWarning, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::smoothing::share_each;
use rasl_signal::{share, Frame, MATRIX};
use rasl_units::Duration;
use serde::Deserialize;

use crate::support::{
    check, clone_payload_like, like, matrix_of, node_accessors, np_resize, parse, schema,
    type_like, NodeBase,
};

/// When the output moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Steps {
    /// Every pull, by the tick's time.
    Tick,
    /// Only on a new input frame (a new timestamp), by the tick time since the last new one.
    Frame,
}

fn fifty_ms() -> Duration {
    Duration::from_seconds(0.05).expect("a duration")
}
fn zero() -> Duration {
    Duration::from_seconds(0.0).expect("a duration")
}
fn tick_steps() -> Steps {
    Steps::Tick
}

/// Settings of a Smooth node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SmoothConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Response time (`50ms`, `1s`); `0ms` disables smoothing.
    #[serde(default = "fifty_ms")]
    pub smooth_period: Duration,
    /// Shortest time a full-scale change (0 to 1) may take; `0ms` disables.
    #[serde(default = "zero")]
    pub slew_period: Duration,
    /// If the difference is at or below this, the previous output is reused; 0 or more.
    #[serde(default)]
    pub bypass_epsilon: f64,
    /// `tick` or `frame`.
    #[serde(default = "tick_steps")]
    pub steps: Steps,
}

crate::support::with_base!(SmoothConfig);

impl SmoothConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a bad duration or a negative `bypass_epsilon`.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("bypass_epsilon", c.bypass_epsilon, 0.0)?;
        Ok(c)
    }
}

/// The extra follow rate: none, one for all, or one per value.
enum Rate {
    One(f64),
    Each(Vec<f32>),
}

/// Exponentially smooths frames, with an optional slew limit, a `reset` mask and an extra
/// follow `rate` (a feedback port). A colour frame eases in its own model, a hue column the
/// short way round; a frame of another shape or model passes through and restarts the state.
/// See the Python node for every rule.
pub struct SmoothNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    tau: f64,
    slew: f64,
    bypass_epsilon: f64,
    steps: Steps,
    state: Option<Array2<f32>>,
    /// The colour model of the state; `None` for plain numbers.
    model: Option<Model>,
    last_stamp: Option<f64>,
    /// The timestamp last written.
    out_stamp: Option<f64>,
    /// `steps frame`: tick time since the last new input frame, seconds.
    since: f64,
    /// This pull's rates and reset mask, and the output's header: kept so a pull
    /// allocates nothing.
    rates: Vec<f32>,
    mask: Vec<bool>,
    /// A copy of the state that a checked type's check runs on.
    checked: Array2<f32>,
    header: rasl_graph::FrameHeader,
}

/// The rate this pull reads: one for all, or one per value (in `SmoothNode::rates`).
#[derive(Clone, Copy)]
enum RateNow {
    One(f64),
    Each,
}

impl SmoothNode {
    /// A node with these settings.
    pub fn new(config: &SmoothConfig) -> Self {
        let mut node = Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                ("input", InputPortSpec::new(&MATRIX)),
                (
                    "reset",
                    InputPortSpec::new(&MATRIX)
                        .describe("Optional boolean/mask to clear accumulator"),
                ),
                (
                    "rate",
                    InputPortSpec::new(&MATRIX)
                        .describe(
                            "Optional extra follow rate per second, added to the baseline 1 / \
                             smooth_period: one value for all, or one per value; does nothing \
                             while smooth_period is 0; read from the previous tick (feedback)",
                        )
                        .feedback(),
                ),
            ]),
            outputs: PortSpecs::new([("output", OutputPortSpec::new(&MATRIX).same_as(&["input"]))]),
            tau: 0.0,
            slew: 0.0,
            bypass_epsilon: 0.0,
            steps: Steps::Tick,
            state: None,
            model: None,
            last_stamp: None,
            out_stamp: None,
            since: 0.0,
            rates: Vec::new(),
            mask: Vec::new(),
            checked: Array2::zeros((0, 0)),
            header: crate::support::blank_header(&NodeBase::new(&config.base), &MATRIX),
        };
        node.apply_settings(config);
        node
    }

    fn apply_settings(&mut self, config: &SmoothConfig) {
        self.tau = config.smooth_period.seconds();
        self.slew = config.slew_period.seconds();
        self.bypass_epsilon = config.bypass_epsilon;
        self.steps = config.steps;
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&SmoothConfig::parse(value)?)))
    }

    /// One `rasl/smooth-rate-unused` warning for each Smooth whose `rate` is connected while
    /// its `smooth_period` is 0.
    fn plan_warnings(plan: &dyn PlanView, node_ids: &[&str]) -> Vec<PlanWarning> {
        #[derive(Deserialize)]
        struct Period {
            #[serde(default = "fifty_ms")]
            smooth_period: Duration,
        }
        node_ids
            .iter()
            .filter(|id| {
                let rate = plan
                    .edges()
                    .iter()
                    .any(|e| &*e.target == **id && &*e.target_port == "rate");
                let off = plan
                    .node_config(id)
                    .and_then(|c| serde_json::from_value::<Period>(c.clone()).ok())
                    .is_some_and(|p| p.smooth_period.seconds() <= 0.0);
                rate && off
            })
            .map(|id| PlanWarning {
                node_id: (*id).to_string(),
                code: "rasl/smooth-rate-unused".to_string(),
                message: format!(
                    "'{id}' has rate connected but smooth_period 0: smoothing is off, so rate \
                     does nothing; give smooth_period a time above 0 for rate to add to 1 / \
                     smooth_period"
                ),
            })
            .collect()
    }

    fn read_rate(&self, io: &dyn PortIo, size: usize) -> Result<Rate, NodeError> {
        let Some(frame) = io.read("rate")? else {
            return Ok(Rate::One(0.0));
        };
        let raw: Vec<f32> = matrix_of(frame, self.base.id())?
            .data()
            .iter()
            .copied()
            .collect();
        if raw.len() == 1 {
            return Ok(Rate::One(f64::from(raw[0])));
        }
        if raw.len() != size {
            return Err(NodeError::new(format!(
                "Smooth's rate has {} values; it takes 1 (for all) or {size} (one per value)",
                raw.len()
            )));
        }
        Ok(Rate::Each(raw))
    }

    /// The reset mask over `length` values, or `None` when nothing is selected.
    fn reset_mask(frame: Option<&Frame>, length: usize) -> Option<Vec<bool>> {
        let raw: Vec<f32> = frame?
            .payload()
            .as_matrix()?
            .data()
            .iter()
            .copied()
            .collect();
        match raw.len() {
            0 => None,
            1 if raw[0] == 0.0 => None,
            1 => Some(vec![true; length]),
            n => {
                let raw = if n == length {
                    raw
                } else {
                    np_resize(&raw, length)
                };
                let mask: Vec<bool> = raw.iter().map(|&v| v != 0.0).collect();
                mask.iter().any(|&m| m).then_some(mask)
            }
        }
    }

    /// Move the state towards `target` by one step of `dt` seconds; the new state.
    fn blend(
        &mut self,
        target: &Array2<f32>,
        dt: f64,
        rate: &Rate,
    ) -> Result<Array2<f32>, NodeError> {
        let model = self.model;
        let state = self.state.as_mut().expect("a state");
        let fail = |e: rasl_color::ColorError| NodeError::new(e.to_string());
        let mut delta = difference(target.view(), state.view(), model).map_err(fail)?;
        if self.bypass_epsilon > 0.0 {
            let most = delta.iter().fold(0.0f32, |m, &d| {
                if m.is_nan() || d.is_nan() {
                    f32::NAN
                } else {
                    m.max(d.abs())
                }
            });
            if f64::from(most) <= self.bypass_epsilon {
                return Ok(state.clone());
            }
        }
        match rate {
            Rate::Each(rates) => {
                let shares = share_each(dt, self.tau, rates);
                for (d, s) in delta.iter_mut().zip(shares) {
                    *d *= s;
                }
            }
            Rate::One(rate) => {
                let alpha = share(dt, self.tau, *rate);
                if alpha <= 0.0 {
                    return Ok(state.clone());
                }
                if alpha < 1.0 {
                    let alpha = alpha as f32;
                    delta.mapv_inplace(|d| d * alpha);
                }
            }
        }
        if self.slew > 0.0 {
            // The most a value may move in this step: the share of a full-scale change that
            // dt is of the slew period, so the limit is the same however often it is pulled
            let limit = (dt / self.slew) as f32;
            delta.mapv_inplace(|d| clip(d, limit));
        }
        *state += &delta;
        *state = wrap_hues(state.view(), model).map_err(fail)?;
        Ok(state.clone())
    }
}

/// `np.clip(d, -limit, limit)` for one value: the lower bound first, then the upper, so a
/// negative `limit` (a negative `dt`) gives `limit` as numpy does instead of panicking as
/// `f32::clamp` would; NaN stays NaN.
fn clip(d: f32, limit: f32) -> f32 {
    if d.is_nan() {
        return d;
    }
    let low = if d < -limit { -limit } else { d };
    if low > limit {
        limit
    } else {
        low
    }
}

#[async_trait::async_trait]
impl Node for SmoothNode {
    /// Yes, and there is nothing to shift: it reads only the wall clock (`tick.t`, `dt`),
    /// never show time, so a move to another show clock leaves it as it is (Matt,
    /// 2026-12-17: keep it running rather than restart it).
    fn rebases_show_time(&self) -> bool {
        true
    }

    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = *update
            .downcast::<SmoothConfig>()
            .expect("update gives a SmoothConfig");
        self.apply_settings(&c);
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.steps == Steps::Frame {
            self.since += tick.dt;
        }
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let model = model_of(payload);
        let cols = payload.channels();
        let reshapes = payload.payload_type().ancestry().any(|ty| {
            ty.domain == "color" && ty.model.is_some() && ty.components.is_some_and(|w| w != cols)
        });
        if reshapes || model.is_some_and(|m| m.components() != cols) {
            return self.pull_general(tick, io);
        }
        self.pull_in_place(tick, &frame, payload, model, io)
    }
}

impl SmoothNode {
    /// The pull with the state updated where it is and copied into the output's buffer:
    /// the same numbers, bit for bit, as [`SmoothNode::pull_general`], allocating nothing
    /// but a new state (a frame of a new shape or model).
    fn pull_in_place(
        &mut self,
        tick: &TickContext,
        frame: &Frame,
        payload: &rasl_signal::MatrixPayload,
        model: Option<Model>,
        io: &mut dyn PortIo,
    ) -> Result<(), NodeError> {
        let data = payload.data();
        let rate = self.read_rate_into(&*io, data.len())?;

        let initialized = match &mut self.state {
            Some(s) if s.dim() == data.dim() && self.model == model => false,
            Some(s) if s.len() == data.len() && self.model == model => {
                // Another shape of the same size: refilled where it is
                let (values, _) = std::mem::take(s).into_raw_vec_and_offset();
                *s = Array2::from_shape_vec(data.dim(), values).expect("same size");
                s.assign(data);
                true
            }
            _ => {
                self.state = Some(data.clone());
                self.model = model;
                true
            }
        };
        let new = Some(frame.timestamp()) != self.last_stamp;
        self.last_stamp = Some(frame.timestamp());

        let mut reset_applied = false;
        if Self::reset_mask_into(io.read("reset")?, data.len(), &mut self.mask) {
            let state = self.state.as_mut().expect("a state");
            for ((s, &d), &m) in state.iter_mut().zip(data.iter()).zip(&self.mask) {
                if m {
                    *s = d;
                }
            }
            reset_applied = true;
        }

        let step = match self.steps {
            Steps::Tick => tick.dt,
            Steps::Frame => {
                let step = self.since;
                if new || initialized {
                    self.since = 0.0;
                }
                step
            }
        };

        let mut moved_alone = false; // steps tick: the output moved with no new input frame
        if (initialized && !reset_applied) || (self.steps == Steps::Frame && !new) {
            // The state as it is
        } else {
            let moved = self.blend_in_place(data, step, rate)?;
            if !new {
                moved_alone = moved;
            }
        }

        // A new input frame's stamp is passed on; an output that moved on its own is stamped
        // with the tick's time, so a reader that waits for a new stamp sees it
        if new || self.out_stamp.is_none() {
            self.out_stamp = Some(frame.timestamp());
        } else if moved_alone {
            self.out_stamp = Some(tick.wall_time);
        }
        like(&mut self.header, frame, payload);
        self.header.timestamp = self.out_stamp.expect("set above");
        let state = self.state.as_ref().expect("a state");
        if payload.payload_type().validate.is_some() {
            // A checked type (a hue table) holds the state only if it passes the check
            self.header.payload_type = type_like(payload, state, &mut self.checked)
                .expect("no colour type of another width reaches the in-place pull");
        }
        let mut out = io
            .acquire_with("output", state.nrows(), Some(state.ncols()))?
            .buf;
        out.assign(state);
        io.commit("output", &self.header)
    }

    /// [`SmoothNode::read_rate`] into `self.rates`, allocating only when the rates outgrow
    /// it.
    fn read_rate_into(&mut self, io: &dyn PortIo, size: usize) -> Result<RateNow, NodeError> {
        let Some(frame) = io.read("rate")? else {
            return Ok(RateNow::One(0.0));
        };
        let raw = matrix_of(frame, self.base.id())?.data();
        if raw.len() == 1 {
            return Ok(RateNow::One(f64::from(
                *raw.iter().next().expect("one value"),
            )));
        }
        if raw.len() != size {
            return Err(NodeError::new(format!(
                "Smooth's rate has {} values; it takes 1 (for all) or {size} (one per value)",
                raw.len()
            )));
        }
        self.rates.clear();
        self.rates.extend(raw.iter().copied());
        Ok(RateNow::Each)
    }

    /// [`SmoothNode::reset_mask`] into `mask`: whether anything is selected.
    fn reset_mask_into(frame: Option<&Frame>, length: usize, mask: &mut Vec<bool>) -> bool {
        let Some(raw) = frame
            .and_then(|f| f.payload().as_matrix())
            .map(|m| m.data())
        else {
            return false;
        };
        let n = raw.len();
        match n {
            0 => false,
            1 if *raw.iter().next().expect("one value") == 0.0 => false,
            1 => {
                mask.clear();
                mask.resize(length, true);
                true
            }
            _ => {
                // np.resize: the values repeated in order to `length`
                mask.clear();
                mask.extend(raw.iter().cycle().take(length).map(|&v| v != 0.0));
                mask.iter().any(|&m| m)
            }
        }
    }

    /// [`SmoothNode::blend`] on the state where it is; whether any value changed (as
    /// `!=` reads it: a NaN always has).
    fn blend_in_place(
        &mut self,
        target: &Array2<f32>,
        dt: f64,
        rate: RateNow,
    ) -> Result<bool, NodeError> {
        let model = self.model;
        let state = self.state.as_mut().expect("a state");
        let unchanged = |state: &Array2<f32>| state.iter().any(|v| v.is_nan());
        if self.bypass_epsilon > 0.0 {
            let mut most = 0.0f32;
            for ((idx, &s), &t) in state.indexed_iter().zip(target.iter()) {
                let d = difference_at(t, s, model, idx.1);
                most = if most.is_nan() || d.is_nan() {
                    f32::NAN
                } else {
                    most.max(d.abs())
                };
            }
            if f64::from(most) <= self.bypass_epsilon {
                return Ok(unchanged(state));
            }
        }
        let alpha = match rate {
            RateNow::Each => None,
            RateNow::One(rate) => {
                let alpha = share(dt, self.tau, rate);
                if alpha <= 0.0 {
                    return Ok(unchanged(state));
                }
                Some(alpha)
            }
        };
        let limit = (self.slew > 0.0).then(|| (dt / self.slew) as f32);
        let mut moved = false;
        for (k, ((idx, s), &t)) in state.indexed_iter_mut().zip(target.iter()).enumerate() {
            let mut d = difference_at(t, *s, model, idx.1);
            match alpha {
                None => d *= share(dt, self.tau, f64::from(self.rates[k])) as f32,
                Some(alpha) if alpha < 1.0 => d *= alpha as f32,
                Some(_) => {}
            }
            if let Some(limit) = limit {
                d = clip(d, limit);
            }
            let mut v = *s + d;
            if model.is_some_and(|m| m.hue_columns().contains(&idx.1)) {
                v = wrap_hue(v);
            }
            moved |= v != *s || v.is_nan();
            *s = v;
        }
        Ok(moved)
    }

    /// The pull with new arrays: for a frame whose type a copy would change (a hue table's
    /// check, a colour of another width). `since` has been advanced already.
    fn pull_general(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let payload = matrix_of(&frame, self.base.id())?;
        let data = payload.data().clone();
        let rate = self.read_rate(&*io, data.len())?;
        let model = model_of(payload);

        let initialized = match &self.state {
            Some(s) if s.dim() == data.dim() && self.model == model => false,
            _ => {
                self.state = Some(data.clone());
                self.model = model;
                true
            }
        };
        let new = Some(frame.timestamp()) != self.last_stamp;
        self.last_stamp = Some(frame.timestamp());

        let mut reset_applied = false;
        if let Some(mask) = Self::reset_mask(io.read("reset")?, data.len()) {
            let state = self.state.as_mut().expect("a state");
            for ((s, &d), &m) in state.iter_mut().zip(data.iter()).zip(&mask) {
                if m {
                    *s = d;
                }
            }
            reset_applied = true;
        }

        let step = match self.steps {
            Steps::Tick => tick.dt,
            Steps::Frame => {
                let step = self.since;
                if new || initialized {
                    self.since = 0.0;
                }
                step
            }
        };

        let mut moved_alone = false; // steps tick: the output moved with no new input frame
        let output = if (initialized && !reset_applied) || (self.steps == Steps::Frame && !new) {
            self.state.clone().expect("a state")
        } else if new {
            self.blend(&data, step, &rate)?
        } else {
            let before = self.state.clone().expect("a state");
            let out = self.blend(&data, step, &rate)?;
            moved_alone = out != before;
            out
        };

        // A new input frame's stamp is passed on; an output that moved on its own is stamped
        // with the tick's time, so a reader that waits for a new stamp sees it
        if new || self.out_stamp.is_none() {
            self.out_stamp = Some(frame.timestamp());
        } else if moved_alone {
            self.out_stamp = Some(tick.wall_time);
        }
        let out = frame.with_payload(clone_payload_like(payload, output));
        let stamp = self.out_stamp.expect("set above");
        let out = if out.timestamp() == stamp {
            out
        } else {
            Frame::with_all(
                std::sync::Arc::clone(out.topic_arc()),
                stamp,
                out.payload().clone(),
                out.metadata_arc().clone(),
            )
        };
        io.write("output", out)
    }
}

/// The reload check ([`NodeType::with_update`]): every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    // Taken in place, keeping the smoothed state
    Ok(UpdatePlan::InPlace(Box::new(SmoothConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "SmoothNode",
    NodeKind::Transform,
    SmoothNode::build,
    schema::<SmoothConfig>
)
.with_update(update)
.with_continuous(&["smooth_period", "slew_period"])
.with_aliases(&["Smooth"])
.with_plan_warnings(SmoothNode::plan_warnings));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::array;
    use rasl_color::{new_color, HSBK, HSL, OKLAB, OKLCH, RGB};
    use rasl_graph::testing::TestIo;
    use rasl_signal::{MatrixPayload, PayloadType, BOOL};
    use serde_json::json;

    struct Run {
        node: SmoothNode,
        io: TestIo,
    }

    impl Run {
        fn new(settings: serde_json::Value) -> Self {
            let node = SmoothNode::new(&SmoothConfig::parse(&with_id("smooth", settings)).unwrap());
            let io = TestIo::for_node(&node);
            Self { node, io }
        }

        fn input(&mut self, payload: MatrixPayload, timestamp: f64) -> &mut Self {
            self.io.set("input", frame(timestamp, payload));
            self
        }

        fn pull_at(&mut self, tick: TickContext) -> Result<Frame, NodeError> {
            rasl_graph::testing::pull(&mut self.node, &tick, &mut self.io)?;
            Ok(self.io.last("output").unwrap().clone())
        }

        fn pull(&mut self, dt: f64) -> Frame {
            self.pull_at(TickContext {
                dt,
                ..tick(0, 0.0, dt)
            })
            .unwrap()
        }

        /// Write `data` (stamped `timestamp`) and `rate`, pull by `dt`; the output's values.
        fn step(
            &mut self,
            data: MatrixPayload,
            dt: f64,
            timestamp: f64,
            rate: Option<MatrixPayload>,
        ) -> Array2<f32> {
            self.input(data, timestamp);
            if let Some(rate) = rate {
                self.io.set("rate", frame(0.0, rate));
            }
            data_of(&self.pull(dt))
        }
    }

    fn data_of(frame: &Frame) -> Array2<f32> {
        data(frame).clone()
    }

    fn plain(values: Array2<f32>) -> MatrixPayload {
        MatrixPayload::new(values)
    }

    fn column(values: &[f32]) -> MatrixPayload {
        col(values)
    }

    fn close(got: &Array2<f32>, want: &[f64], atol: f64, rtol: f64) {
        assert_eq!(got.len(), want.len(), "{got}");
        for (g, w) in got.iter().zip(want) {
            assert!(
                (f64::from(*g) - w).abs() <= atol + rtol * w.abs(),
                "{got} vs {want:?}"
            );
        }
    }

    fn bool_one() -> MatrixPayload {
        MatrixPayload::of_type(&BOOL, array![[1.0]], Default::default()).unwrap()
    }

    #[test]
    fn test_smooth_passes_through_first_frame() {
        let mut run = Run::new(json!({}));
        let out = run.step(plain(array![[0.25], [0.75]]), 0.0, 0.0, None);
        close(&out, &[0.25, 0.75], 0.0, 1e-7);
    }

    #[test]
    fn test_smooth_applies_exponential_average() {
        let mut run = Run::new(json!({"smooth_period": "100ms", "bypass_epsilon": 0.0}));
        run.step(plain(array![[0.0]]), 0.0, 0.0, None);
        let out = run.step(plain(array![[1.0]]), 0.05, 0.0, None);
        close(&out, &[1.0 - (-0.05f64 / 0.1).exp()], 1e-6, 0.0);
    }

    #[test]
    fn test_smooth_slew_period_limits_how_fast_a_value_moves() {
        let mut run = Run::new(json!({"smooth_period": "0ms", "slew_period": "2s"}));
        run.step(plain(array![[0.0]]), 0.0, 0.0, None);
        let out = run.step(plain(array![[1.0]]), 0.1, 0.0, None);
        close(&out, &[0.05], 1e-6, 0.0);
    }

    fn mixed_steps() -> Vec<f64> {
        [1.0 / 30.0, 1.0 / 60.0, 1.0 / 60.0, 1.0 / 30.0].repeat(10)
    }

    #[test]
    fn test_smooth_slew_does_not_depend_on_the_pull_rate() {
        for steps in [
            vec![1.0 / 20.0; 20],
            vec![1.0 / 30.0; 30],
            mixed_steps(),
            vec![1.0],
        ] {
            let mut run = Run::new(json!({"smooth_period": "0ms", "slew_period": "4s"}));
            run.step(plain(array![[0.0]]), 0.0, 0.0, None);
            run.input(plain(array![[1.0]]), 0.0);
            let mut out = None;
            for dt in steps {
                out = Some(data_of(&run.pull(dt)));
            }
            close(&out.unwrap(), &[0.25], 1e-5, 0.0); // one second into a four-second fade
        }
    }

    #[test]
    fn test_smooth_period_does_not_depend_on_the_pull_rate() {
        for steps in [vec![1.0 / 20.0; 20], mixed_steps(), vec![1.0]] {
            let mut run = Run::new(json!({"smooth_period": "500ms"}));
            run.step(plain(array![[0.0]]), 0.0, 0.0, None);
            run.input(plain(array![[1.0]]), 0.0);
            let mut out = None;
            for dt in steps {
                out = Some(data_of(&run.pull(dt)));
            }
            close(&out.unwrap(), &[1.0 - (-2.0f64).exp()], 1e-5, 0.0);
        }
    }

    #[test]
    fn test_smooth_periods_are_durations() {
        for (field, value, message) in [
            ("slew_period", json!("-1s"), "a duration cannot be negative"),
            (
                "smooth_period",
                json!(30),
                "a duration needs a unit, such as 30ms or 30s",
            ),
            (
                "smooth_period",
                json!("30hz"),
                "a duration takes a time, such as 50ms or 2s, not a frequency",
            ),
        ] {
            let mut settings = serde_json::Map::new();
            settings.insert(field.to_string(), value);
            let error = SmoothConfig::parse(&with_id("smooth", settings.into())).unwrap_err();
            assert!(error.message.contains(message), "{error:?}");
            assert_eq!(error.field.as_deref(), Some(field), "{error:?}");
        }
    }

    #[test]
    fn test_smooth_reset_bypasses_accumulator() {
        let mut run = Run::new(json!({"smooth_period": "200ms"}));
        run.step(plain(array![[0.0]]), 0.0, 0.0, None);
        run.step(plain(array![[0.5]]), 0.05, 0.0, None);
        run.io.set("reset", frame(0.0, bool_one()));
        let out = run.step(plain(array![[0.9]]), 0.05, 0.0, None);
        close(&out, &[0.9], 0.0, 1e-7);
    }

    #[test]
    fn test_smooth_preserves_color_payload_type() {
        let mut run = Run::new(json!({"smooth_period": "50ms"}));
        run.step(
            new_color(&RGB, array![[0.1, 0.2, 0.3]], None).unwrap(),
            0.0,
            0.0,
            None,
        );
        run.input(new_color(&RGB, array![[0.3, 0.4, 0.5]], None).unwrap(), 0.0);
        let out = run.pull(0.05);
        let p = out.payload().as_matrix().unwrap();
        assert_eq!(model_of(p), Some(Model::Srgb));
        assert!(std::ptr::eq(p.payload_type(), &RGB));
    }

    // TestRate

    #[test]
    fn test_a_single_rate_adds_to_one_over_the_period_for_every_value() {
        let mut run = Run::new(json!({"smooth_period": "1s"}));
        run.step(column(&[0.0, 0.0, 0.0]), 0.0, 0.0, None);
        let out = run.step(column(&[1.0, 0.5, -1.0]), 0.02, 0.0, Some(column(&[40.0])));
        let alpha = 1.0 - (-0.02f64 * 41.0).exp();
        close(&out, &[alpha, 0.5 * alpha, -alpha], 0.0, 1e-5);
    }

    #[test]
    fn test_one_rate_per_value_applies_per_value() {
        let mut run = Run::new(json!({"smooth_period": "500ms"}));
        run.step(column(&[0.0, 0.0, 0.0]), 0.0, 0.0, None);
        let out = run.step(
            column(&[1.0, 1.0, 1.0]),
            0.1,
            0.0,
            Some(column(&[0.0, 8.0, 18.0])),
        );
        let want: Vec<f64> = [0.0, 8.0, 18.0]
            .iter()
            .map(|r: &f64| 1.0 - (-0.1 * (2.0 + r)).exp())
            .collect();
        close(&out, &want, 0.0, 1e-5);
    }

    #[test]
    fn test_a_nan_or_negative_rate_reads_as_zero() {
        for bad in [f32::NAN, -5.0] {
            let mut run = Run::new(json!({"smooth_period": "100ms"}));
            run.step(column(&[0.0, 0.0]), 0.0, 0.0, None);
            let out = run.step(column(&[1.0, 1.0]), 0.05, 0.0, Some(column(&[bad, 10.0])));
            close(
                &out,
                &[1.0 - (-0.5f64).exp(), 1.0 - (-0.05f64 * 20.0).exp()],
                0.0,
                1e-5,
            );
        }
    }

    #[test]
    fn test_with_no_rate_frame_the_rate_is_zero() {
        let mut run = Run::new(json!({"smooth_period": "100ms"}));
        run.step(column(&[0.0]), 0.0, 0.0, None);
        let out = run.step(column(&[1.0]), 0.05, 0.0, None);
        close(&out, &[1.0 - (-0.5f64).exp()], 0.0, 1e-5);
    }

    #[test]
    fn test_a_rate_of_another_size_fails_the_pull() {
        let mut run = Run::new(json!({}));
        run.step(column(&[0.0, 0.0, 0.0]), 0.0, 0.0, None);
        run.input(column(&[1.0, 1.0, 1.0]), 0.0);
        run.io.set("rate", frame(0.0, column(&[1.0, 2.0])));
        let error = run.pull_at(tick(0, 0.0, 0.02)).unwrap_err();
        assert!(error.to_string().contains("rate has 2 values"), "{error}");
    }

    #[test]
    fn test_rate_is_a_feedback_port_and_the_others_are_not() {
        let run = Run::new(json!({}));
        let spec = |name: &str| run.node.inputs().get(name).unwrap().feedback;
        assert!(spec("rate") && !spec("input") && !spec("reset"));
    }

    // TestStepsFrame

    #[test]
    fn test_the_output_moves_only_on_a_new_frame_by_the_time_since_the_last() {
        let mut run = Run::new(json!({"smooth_period": "100ms", "steps": "frame"}));
        close(&run.step(column(&[0.0]), 0.0, 0.0, None), &[0.0], 0.0, 0.0);
        // The same frame re-read: the state is held, whatever the tick time
        run.input(column(&[1.0]), 0.0);
        let held = run.pull(0.02);
        assert_eq!(held.timestamp(), 0.0);
        close(data(&held), &[0.0], 0.0, 0.0);
        // A new frame: one step by the 0.02 + 0.03 s since the last new one
        let out = run.step(column(&[1.0]), 0.03, 0.05, None);
        close(&out, &[1.0 - (-0.5f64).exp()], 0.0, 1e-5);
    }

    #[test]
    fn test_a_held_pull_writes_the_state_with_the_input_frames_timestamp() {
        let mut run = Run::new(json!({"smooth_period": "100ms", "steps": "frame"}));
        run.step(column(&[0.0]), 0.0, 1.0, None);
        let moved = run.step(column(&[1.0]), 0.05, 1.05, None);
        run.input(column(&[1.0]), 1.05);
        let out = run.pull(0.01);
        assert_eq!(out.timestamp(), 1.05);
        assert_eq!(data(&out), &moved);
    }

    #[test]
    fn test_the_first_frame_and_a_change_of_shape_pass_through() {
        let mut run = Run::new(json!({"smooth_period": "1s", "steps": "frame"}));
        close(&run.step(column(&[0.3]), 0.5, 0.0, None), &[0.3], 0.0, 1e-7);
        close(
            &run.step(column(&[0.9, 0.1]), 0.5, 0.5, None),
            &[0.9, 0.1],
            0.0,
            1e-7,
        );
    }

    #[test]
    fn test_reset_still_takes_the_input() {
        let mut run = Run::new(json!({"smooth_period": "1s", "steps": "frame"}));
        run.step(column(&[0.0]), 0.0, 0.0, None);
        run.io.set("reset", frame(0.0, bool_one()));
        let out = run.step(column(&[0.8]), 0.1, 0.1, None);
        close(&out, &[0.8], 0.0, 1e-7);
    }

    #[test]
    fn test_slew_limits_a_frame_step_by_its_elapsed_time() {
        let mut run =
            Run::new(json!({"smooth_period": "0ms", "slew_period": "2s", "steps": "frame"}));
        run.step(column(&[0.0]), 0.0, 0.0, None);
        run.step(column(&[1.0]), 0.05, 0.0, None); // held: no move, time counts
        let out = run.step(column(&[1.0]), 0.05, 0.1, None);
        close(&out, &[0.05], 1e-6, 0.0); // 0.1 s of a 2 s full-scale slew
    }

    #[test]
    fn test_a_single_rate_keeps_a_column_that_sums_to_one_summing_to_one() {
        for steps in ["tick", "frame"] {
            let mut rng = rasl_signal::rng::Generator::new(3);
            let mut run = Run::new(json!({"smooth_period": "1s", "steps": steps}));
            for n in 0..40 {
                let mut picture =
                    Array2::from_shape_vec((362, 7), rng.random_f32_n(362 * 7)).unwrap();
                let sum: f32 = crate::support::sum_f32(picture.column(0).to_vec().as_slice());
                picture.column_mut(0).mapv_inplace(|v| v / sum);
                let rate = column(&[(rng.random_f64() * 60.0) as f32]);
                let dt = if n == 0 { 0.0 } else { 1.0 / 60.0 };
                let out = run.step(plain(picture), dt, f64::from(n) / 40.0, Some(rate));
                assert_eq!(out.dim(), (362, 7));
                let total: f64 = out.column(0).iter().map(|&v| f64::from(v)).sum();
                assert!((total - 1.0).abs() <= 1e-5, "{total}");
            }
        }
    }

    #[test]
    fn test_the_output_keeps_a_subclass_payload_type() {
        // A colour type stands in for Python's ad hoc subclass: the output keeps the input's type
        let mut run = Run::new(json!({"smooth_period": "100ms", "steps": "frame"}));
        run.step(
            new_color(&OKLAB, Array2::zeros((2, 3)), None).unwrap(),
            0.0,
            0.0,
            None,
        );
        run.input(new_color(&OKLAB, Array2::ones((2, 3)), None).unwrap(), 0.1);
        run.io.set("rate", frame(0.0, column(&[3.0])));
        let out = run.pull(0.1);
        assert!(std::ptr::eq(
            out.payload().as_matrix().unwrap().payload_type(),
            &OKLAB
        ));
    }

    /// The hue in `column` after each of `pulls` pulls of `dt` towards `end`, from `start`.
    fn hues(
        run: &mut Run,
        ty: &'static PayloadType,
        start: &[f32],
        end: &[f32],
        column: usize,
        dt: f64,
        pulls: usize,
    ) -> Vec<f32> {
        let row = |v: &[f32]| {
            new_color(
                ty,
                Array2::from_shape_vec((1, v.len()), v.to_vec()).unwrap(),
                None,
            )
            .unwrap()
        };
        run.step(row(start), 0.0, 0.0, None);
        (0..pulls)
            .map(|_| {
                run.input(row(end), 0.0);
                let out = run.pull(dt);
                let p = out.payload().as_matrix().unwrap();
                assert!(std::ptr::eq(p.payload_type(), ty));
                p.data()[[0, column]]
            })
            .collect()
    }

    #[test]
    fn test_a_hue_eases_the_short_way_through_0() {
        let cases: [(&'static PayloadType, Vec<f32>, Vec<f32>, usize); 3] = [
            (&OKLCH, vec![0.7, 0.1, 0.95], vec![0.7, 0.1, 0.05], 2),
            (&HSL, vec![0.95, 0.8, 0.5], vec![0.05, 0.8, 0.5], 0),
            (
                &HSBK,
                vec![0.95, 1.0, 1.0, 0.5],
                vec![0.05, 1.0, 1.0, 0.5],
                0,
            ),
        ];
        for (ty, start, end, column) in cases {
            let mut run = Run::new(json!({"smooth_period": "1s"}));
            let hues = hues(&mut run, ty, &start, &end, column, 0.1, 10);
            for &hue in &hues {
                assert!(
                    (0.0..1.0).contains(&hue) && (hue >= 0.95 || hue <= 0.05),
                    "{hues:?}"
                );
            }
            let want = crate::support::mod_f64(0.95 + (1.0 - (-1.0f64).exp()) * 0.1, 1.0);
            assert!((f64::from(hues[9]) - want).abs() <= 1e-5, "{hues:?}");
        }
    }

    #[test]
    fn test_columns_that_are_not_hues_ease_straight() {
        for ty in [&RGB, &OKLAB] {
            let mut run = Run::new(json!({"smooth_period": "1s"}));
            run.step(
                new_color(ty, array![[0.95, 0.0, 0.05]], None).unwrap(),
                0.0,
                0.0,
                None,
            );
            let out = run.step(
                new_color(ty, array![[0.05, 0.0, 0.95]], None).unwrap(),
                1.0,
                0.0,
                None,
            );
            let k = 1.0 - (-1.0f64).exp();
            close(&out, &[0.95 - k * 0.9, 0.0, 0.05 + k * 0.9], 1e-5, 0.0);
        }
    }

    #[test]
    fn test_a_slew_limited_hue_crosses_0_the_short_way_at_the_slew_rate() {
        // Smoothing off, slew 1 s: at most 0.01 of a turn per 10 ms pull
        let mut run = Run::new(json!({"smooth_period": "0ms", "slew_period": "1s"}));
        let hues = hues(
            &mut run,
            &HSL,
            &[0.98, 1.0, 0.5],
            &[0.02, 1.0, 0.5],
            0,
            0.01,
            5,
        );
        for (h, w) in hues.iter().zip([0.99, 0.0, 0.01, 0.02, 0.02]) {
            assert!((h - w).abs() <= 1e-5, "{hues:?}");
        }
    }

    #[test]
    fn test_a_frame_of_another_model_restarts_the_state() {
        let mut run = Run::new(json!({"smooth_period": "1s"}));
        run.step(
            new_color(&OKLAB, array![[0.5, 0.1, -0.1]], None).unwrap(),
            0.0,
            0.0,
            None,
        );
        let hsl = new_color(&HSL, array![[0.3, 0.6, 0.4]], None).unwrap();
        run.input(hsl.clone(), 0.0);
        let out = run.pull(0.1);
        assert!(std::ptr::eq(
            out.payload().as_matrix().unwrap().payload_type(),
            &HSL
        ));
        assert_eq!(data(&out), hsl.data()); // passed through: not mixed with OKLab
                                            // and a plain matrix after it counts as no model: it restarts the state too
        let flat = plain(array![[0.9, 0.9, 0.9]]);
        run.input(flat.clone(), 0.0);
        assert_eq!(data(&run.pull(0.1)), flat.data());
    }

    #[test]
    fn test_with_steps_tick_an_output_that_moves_between_input_frames_reads_as_new_downstream() {
        // The stamps half of the Python test (the HueHistogram half is S5b's node)
        let mut run = Run::new(json!({"smooth_period": "200ms", "steps": "tick"}));
        let red = new_color(
            &RGB,
            Array2::from_shape_fn((4, 3), |(_, j)| if j == 0 { 1.0 } else { 0.0 }),
            None,
        )
        .unwrap();
        let blue = new_color(
            &RGB,
            Array2::from_shape_fn((4, 3), |(_, j)| if j == 2 { 1.0 } else { 0.0 }),
            None,
        )
        .unwrap();
        let mut stamps = Vec::new();
        for n in 0..40u32 {
            let (payload, stamp) = if n == 0 {
                (red.clone(), 0.0)
            } else {
                (blue.clone(), 0.025)
            };
            run.input(payload, stamp);
            let dt = if n == 0 { 0.0 } else { 0.025 };
            let t = TickContext {
                wall_time: 100.0 + f64::from(n) * 0.025,
                ..tick(u64::from(n), f64::from(n) * 0.025, dt)
            };
            stamps.push(run.pull_at(t).unwrap().timestamp());
        }
        assert_eq!(stamps[..2], [0.0, 0.025]); // a new input frame's own stamp
        let want: Vec<f64> = (2..40).map(|n| 100.0 + f64::from(n) * 0.025).collect();
        assert_eq!(stamps[2..], want[..]); // moved on its own: the tick's time
    }

    #[test]
    fn test_an_output_that_holds_keeps_its_stamp() {
        for steps in ["tick", "frame"] {
            let mut run = Run::new(json!({"smooth_period": "200ms", "steps": steps}));
            let stamps: Vec<f64> = (0..3u32)
                .map(|n| {
                    run.input(column(&[0.5]), 7.0); // one frame, nothing to move towards
                    let t = TickContext {
                        wall_time: 100.0 + f64::from(n),
                        ..tick(u64::from(n), f64::from(n) * 0.025, 0.025)
                    };
                    run.pull_at(t).unwrap().timestamp()
                })
                .collect();
            assert_eq!(stamps, [7.0; 3]);
        }
    }

    /// A plan of two Waveforms and a Smooth `soft` (`smooth_period` `period`), `x` into its
    /// rate when `rate`: what Python's RATE_PLAN builds.
    struct RatePlan {
        config: serde_json::Value,
        edges: Vec<rasl_graph::Edge>,
    }

    impl PlanView for RatePlan {
        fn node_ids(&self) -> Vec<&str> {
            vec!["x", "source", "soft"]
        }
        fn node_type(&self, node_id: &str) -> Option<&str> {
            Some(if node_id == "soft" {
                "Smooth"
            } else {
                "Waveform"
            })
        }
        fn node_config(&self, node_id: &str) -> Option<&ConfigValue> {
            (node_id == "soft").then_some(&self.config)
        }
        fn edges(&self) -> &[rasl_graph::Edge] {
            &self.edges
        }
    }

    fn rate_warnings(period: &str, rate: bool) -> Vec<PlanWarning> {
        let mut edges = vec![rasl_graph::Edge::new("source", "out", "soft", "input")];
        if rate {
            edges.push(rasl_graph::Edge::new("x", "out", "soft", "rate"));
        }
        let plan = RatePlan {
            config: json!({"id": "soft", "smooth_period": period}),
            edges,
        };
        SmoothNode::plan_warnings(&plan, &["soft"])
    }

    #[test]
    fn test_rate_connected_with_smooth_period_0_is_warned() {
        let warnings = rate_warnings("0ms", true);
        assert_eq!(warnings.len(), 1);
        let warning = &warnings[0];
        assert_eq!(
            (warning.node_id.as_str(), warning.code.as_str()),
            ("soft", "rasl/smooth-rate-unused")
        );
        assert_eq!(
            warning.message,
            "'soft' has rate connected but smooth_period 0: smoothing is off, so rate does nothing; \
             give smooth_period a time above 0 for rate to add to 1 / smooth_period"
        );
    }

    #[test]
    fn test_rate_with_a_smooth_period_or_no_rate_is_not_warned() {
        assert!(rate_warnings("50ms", true).is_empty());
        assert!(rate_warnings("0ms", false).is_empty());
    }

    #[test]
    fn clip_matches_numpy_for_a_negative_limit() {
        // np.clip(np.float32([0.5, -0.5, 0.0]), 0.25, -0.25) == [-0.25, -0.25, -0.25]
        for d in [0.5_f32, -0.5, 0.0] {
            assert_eq!(clip(d, -0.25), -0.25);
        }
        assert_eq!(clip(0.5, 0.25), 0.25);
        assert_eq!(clip(-0.5, 0.25), -0.25);
        assert_eq!(clip(0.1, 0.25), 0.1);
        assert!(clip(f32::NAN, 0.25).is_nan());
    }
}
