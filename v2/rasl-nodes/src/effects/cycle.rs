//! Cycle and CycleBlend (time model T5): phase as a signal. A Cycle emits each channel's
//! phase in [0, 1) from its integrated cycles ([`Phase`]) on its show clock; Waveform's and
//! Twinkle's `cycle` input follows it, so one Cycle keeps several shapes in step. CycleBlend
//! moves smoothly from one cycle to another. Rust only: Python has neither.
//!
//! Phase crosses a port as float32: in [0, 1) that is about 6e-8 of a cycle, well below
//! anything visible, which is why phase travels through ports and time does not.

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, mod_f64, node_accessors, parse, resized_at, schema, stamp, Eased,
    NodeBase, Phase,
};

/// The fraction of `cycles` in [0, 1) as float32: a value that rounds up to 1 in float32 is 0.
pub fn phase_of(cycles: f64) -> f32 {
    let p = mod_f64(cycles, 1.0) as f32;
    if p >= 1.0 {
        0.0
    } else {
        p
    }
}

/// The shortest signed way from one phase to another: in [-0.5, 0.5).
pub fn shortest(d: f64) -> f64 {
    mod_f64(d + 0.5, 1.0) - 0.5
}

/// Settings of a Cycle node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CycleConfig {
    /// The source settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output frame rate, or `None` to follow the engine's tick.
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<rasl_graph::Fps>,
    /// Number of output channels, 1 to 65536.
    #[serde(default = "CycleConfig::one_channel")]
    pub output_channels: i64,
    /// Cycles per second of show time, 0.001 to 100.
    #[serde(default = "CycleConfig::one")]
    pub frequency_hz: f64,
    /// Topic override.
    #[serde(default)]
    pub topic: Option<String>,
}

crate::support::with_base!(CycleConfig);

impl CycleConfig {
    fn one_channel() -> i64 {
        1
    }
    fn one() -> f64 {
        1.0
    }

    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("output_channels", c.output_channels as f64, 1.0, 65536.0)?;
        check::range("frequency_hz", c.frequency_hz, 0.001, 100.0)?;
        Ok(c)
    }
}

/// Source node that emits each channel's phase in [0, 1) at `frequency_hz` times the
/// channel's `speed` (an optional input, repeated as `np.resize` does), integrated on its
/// show clock: neither a speed change nor a reload's frequency change jumps it. A reload
/// takes `frequency_hz` in place, easing it over the transition; a change of
/// `output_channels`, `fps` or `topic` restarts it.
pub struct CycleNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    header: rasl_graph::FrameHeader,
    channels: usize,
    phase: Phase,
}

impl CycleNode {
    /// A node with these settings.
    pub fn new(config: &CycleConfig) -> Self {
        let channels = config.output_channels as usize;
        let base = NodeBase::new(&config.base);
        let topic = config
            .topic
            .clone()
            .unwrap_or_else(|| format!("cycle.{}", config.base.id));
        let header = header(&base, &topic.into(), 0.0, &MATRIX);
        Self {
            base,
            inputs: PortSpecs::new([("speed", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .components(1)
                    .count(CountSpec::Fixed(channels)),
            )]),
            header,
            channels,
            phase: Phase::new(config.frequency_hz, channels),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&CycleConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for CycleNode {
    node_accessors!();

    /// Yes: its phase is anchored in show time ([`Phase::rebase`]).
    fn rebases_show_time(&self) -> bool {
        true
    }

    /// Shift the phase's anchors so it carries on without a jump on the new clock.
    fn rebase_show_time(&mut self, from: f64, to: f64) {
        self.phase.rebase(from, to);
    }

    /// Pure in show time while `speed` is not connected and no reload has moved its phase;
    /// Stateful otherwise.
    fn time_model(&self, wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        if !wiring.inputs.iter().any(|p| &**p == "speed") && self.phase.at_start() {
            rasl_graph::TimeModel::Pure
        } else {
            rasl_graph::TimeModel::Stateful
        }
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = update
            .downcast::<CycleConfig>()
            .expect("the reload check gives a CycleConfig");
        self.phase.retarget(c.frequency_hz, seconds);
    }

    /// Fills the output's buffer in place: nothing allocates.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let s = tick.show.t;
        let speed = io.read("speed")?.cloned();
        let speeds = speed
            .as_ref()
            .map(|f| matrix_of(f, self.base.id()))
            .transpose()?
            .map(|m| m.data());
        let channels = self.channels;
        let speed_of = |i: usize| speeds.map_or(1.0, |s| f64::from(resized_at(s, i, channels)));
        self.phase.advance(s, tick.t, speed_of);
        let mut out = io.acquire("out", self.channels)?.buf;
        for (i, v) in out.iter_mut().enumerate() {
            *v = phase_of(self.phase.cycles(i, s, speed_of(i)));
        }
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.commit("out", &self.header)
    }
}

fn update_cycle(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (CycleConfig::parse(old)?, CycleConfig::parse(new)?);
    if c.output_channels != o.output_channels || c.fps != o.fps || c.topic != o.topic {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "CycleNode",
    NodeKind::Source,
    CycleNode::build,
    schema::<CycleConfig>
)
.with_update(update_cycle)
.with_continuous(&["frequency_hz"])
.with_aliases(&["Cycle"]));

/// Settings of a CycleBlend node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CycleBlendConfig {
    /// The node settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// How far from `a` (0) to `b` (1), when the `mix` input has no frame; 0 to 1.
    #[serde(default)]
    pub mix: f64,
}

crate::support::with_base!(CycleBlendConfig);

impl CycleBlendConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("mix", c.mix, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Blends two cycles (phases in [0, 1), inputs `a` and `b`) by `mix` (a 1 x 1 input, else
/// the setting): `frac(a + mix · d)`, where `d` is `b − a` kept unwrapped from pull to pull
/// (each pull adds the shortest change of each), so a mix ramp moves the output's frequency
/// smoothly from `a`'s to `b`'s without spinning. `d` is re-wrapped to the shortest way
/// whenever the mix is exactly 0 or 1, where that changes nothing.
///
/// Each input may move less than half a cycle between pulls: a Cycle faster than half the
/// rate that pulls the blend aliases. With `b` missing the output is `a`; with `a` missing
/// there is no output. The `mix` setting eases over a reload's transition.
pub struct CycleBlendNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    header: rasl_graph::FrameHeader,
    mix: Eased,
    /// Per channel: the unwrapped `b − a`, and the last `a` and `b` seen.
    d: Vec<f64>,
    last: Vec<(f64, f64)>,
}

impl CycleBlendNode {
    /// A node with these settings.
    pub fn new(config: &CycleBlendConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let header = header(
            &base,
            &format!("cycle_blend.{}", config.base.id).into(),
            0.0,
            &MATRIX,
        );
        Self {
            base,
            inputs: PortSpecs::new([
                ("a", InputPortSpec::new(&MATRIX)),
                ("b", InputPortSpec::new(&MATRIX)),
                ("mix", InputPortSpec::new(&MATRIX)),
            ]),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX).count_of("a"))]),
            header,
            mix: Eased::new(config.mix),
            d: Vec::new(),
            last: Vec::new(),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&CycleBlendConfig::parse(value)?)))
    }
}

#[async_trait::async_trait]
impl Node for CycleBlendNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = update
            .downcast::<CycleBlendConfig>()
            .expect("the reload check gives a CycleBlendConfig");
        self.mix.retarget(c.mix, seconds);
    }

    /// Allocates nothing, except when the channel count changes.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let setting = self.mix.at(tick.t);
        let (a, b, mix) = (
            io.read("a")?.cloned(),
            io.read("b")?.cloned(),
            io.read("mix")?.cloned(),
        );
        let Some(a) = a else { return Ok(()) };
        // The frames are held by handle (no copy), so a pull allocates nothing
        let id = self.base.id();
        let a = matrix_of(&a, id)?.data();
        let b = b
            .as_ref()
            .map(|f| matrix_of(f, id))
            .transpose()?
            .map(|m| m.data());
        let mix = match mix.as_ref().map(|f| matrix_of(f, id)).transpose()? {
            Some(m) => f64::from(m.data().iter().next().copied().unwrap_or(0.0)).clamp(0.0, 1.0),
            None => setting,
        };
        let n = a.len();
        let fresh = self.d.len() != n;
        if fresh {
            self.d.clear();
            self.d.resize(n, 0.0);
            self.last.clear();
            self.last.resize(n, (0.0, 0.0));
        }
        let mut out = io.acquire("out", n)?.buf;
        for (i, (v, &ai)) in out.iter_mut().zip(a.iter()).enumerate() {
            let ai = f64::from(ai);
            let Some(b) = b else {
                *v = phase_of(ai);
                continue;
            };
            let bi = f64::from(resized_at(b, i, n));
            let (la, lb) = self.last[i];
            let d = if fresh {
                shortest(bi - ai)
            } else {
                self.d[i] + shortest(bi - lb) - shortest(ai - la)
            };
            let d = if mix == 0.0 || mix == 1.0 {
                shortest(d)
            } else {
                d
            };
            self.d[i] = d;
            self.last[i] = (ai, bi);
            *v = phase_of(ai + mix * d);
        }
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.commit("out", &self.header)
    }
}

fn update_blend(_: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(CycleBlendConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "CycleBlendNode",
    NodeKind::Transform,
    CycleBlendNode::build,
    schema::<CycleBlendConfig>
)
.with_update(update_blend)
.with_continuous(&["mix"])
.with_aliases(&["CycleBlend"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::{Frame, MatrixPayload};
    use serde_json::json;

    fn col(v: f32) -> Frame {
        Frame::new(
            "c",
            0.0,
            MatrixPayload::new(ndarray::Array2::from_elem((1, 1), v)),
        )
    }

    #[test]
    fn test_phase_of_stays_below_one() {
        assert_eq!(phase_of(0.999_999_999_9), 0.0);
        assert_eq!(phase_of(2.25), 0.25);
        assert_eq!(phase_of(-0.25), 0.75);
    }

    #[test]
    fn test_shortest_way() {
        assert!((shortest(0.9) - -0.1).abs() < 1e-12);
        assert!((shortest(-0.9) - 0.1).abs() < 1e-12);
        assert_eq!(shortest(0.25), 0.25);
    }

    #[test]
    fn test_a_cycle_emits_frequency_times_show_time() {
        let mut node = CycleNode::new(
            &CycleConfig::parse(&with_id("c", json!({"frequency_hz": 0.5}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.clear("speed");
        for n in 0..50 {
            let t = 100.0 + f64::from(n) * 0.1;
            rasl_graph::testing::pull(&mut node, &tick(u64::from(n as u16), t, 0.1), &mut io)
                .unwrap();
            let got = flat(io.last("out").unwrap())[0];
            assert_eq!(got, phase_of(0.5 * t));
        }
    }

    fn blend(mix: f64) -> (CycleBlendNode, TestIo) {
        let node = CycleBlendNode::new(
            &CycleBlendConfig::parse(&with_id("b", json!({"mix": mix}))).unwrap(),
        );
        let mut io = TestIo::for_node(&node);
        io.clear("mix");
        (node, io)
    }

    fn blended(node: &mut CycleBlendNode, io: &mut TestIo, a: f32, b: f32, t: f64) -> f32 {
        io.set("a", col(a)).set("b", col(b));
        rasl_graph::testing::pull(node, &tick(0, t, 0.0), io).unwrap();
        flat(io.last("out").unwrap())[0]
    }

    #[test]
    fn test_a_blend_at_its_ends_is_its_inputs() {
        for (mix, want) in [(0.0, 0.2), (1.0, 0.9)] {
            let (mut node, mut io) = blend(mix);
            assert!((blended(&mut node, &mut io, 0.2, 0.9, 0.0) - want).abs() < 1e-6);
        }
    }

    #[test]
    fn test_a_half_blend_of_two_running_cycles_runs_at_their_mean_frequency_without_spinning() {
        // a runs at 1 Hz, b at 3 Hz, pulled at 20 Hz: the half blend runs at 2 Hz
        let (mut node, mut io) = blend(0.5);
        let dt = 0.05;
        let mut last = None;
        for n in 0..400 {
            let t = f64::from(n) * dt;
            let (a, b) = (phase_of(t), phase_of(3.0 * t + 0.4));
            let v = blended(&mut node, &mut io, a, b, t);
            if let Some(l) = last {
                let step = f64::from(v - l).rem_euclid(1.0) / dt;
                assert!((step - 2.0).abs() < 1e-3, "pull {n}: {step}");
            }
            last = Some(v);
        }
    }

    #[test]
    fn test_the_mix_input_overrides_the_setting() {
        let (mut node, mut io) = blend(0.0);
        io.set("mix", col(1.0));
        assert!((blended(&mut node, &mut io, 0.1, 0.3, 0.0) - 0.3).abs() < 1e-6);
    }

    #[test]
    fn test_without_b_the_output_is_a() {
        let (mut node, mut io) = blend(0.5);
        io.set("a", col(0.7)).clear("b");
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert_eq!(flat(io.last("out").unwrap())[0], 0.7);
    }
}
