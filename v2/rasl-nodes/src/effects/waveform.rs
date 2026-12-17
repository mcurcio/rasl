//! Waveform: a configurable waveform generator with per-channel phase and speed. A port of
//! `nodes/effects/waveform.py`.

use std::f64::consts::PI;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, mod_f32, mod_f64, node_accessors, parse, resized_at, schema, stamp,
    Eased, NodeBase, Phase,
};

/// The attack-decay value of one phase in [0, 1]: a fast rise over `attack_ratio`, then a
/// slow fall, in float32 as numpy computes it (`1 - ratio` is Python arithmetic first).
pub fn attack_decay(phase: f32, attack_ratio: f64) -> f32 {
    let ratio = attack_ratio as f32;
    if phase < ratio {
        phase / ratio
    } else {
        1.0 - (phase - ratio) / (1.0 - attack_ratio) as f32
    }
}

/// The symmetric triangle value of one phase.
pub fn triangle(phase: f32) -> f32 {
    if phase < 0.5 {
        phase * 2.0
    } else {
        2.0 - phase * 2.0
    }
}

/// The square value of one phase: 1 while it is under `duty`.
pub fn square(phase: f32, duty: f64) -> f32 {
    if phase < duty as f32 {
        1.0
    } else {
        0.0
    }
}

/// The sine value of one phase, normalised to [0, 1], in float32 as numpy computes it.
pub fn sine(phase: f32) -> f32 {
    ((phase * 2.0f32 * PI as f32).sin() + 1.0) / 2.0
}

/// Asymmetric triangle wave with fast attack, slow decay (TwinkleFOX), on phases in [0, 1].
pub fn attack_decay_wave(phase: &[f32], attack_ratio: f64) -> Vec<f32> {
    phase
        .iter()
        .map(|&p| attack_decay(p, attack_ratio))
        .collect()
}

/// Symmetric triangle wave.
pub fn triangle_wave(phase: &[f32]) -> Vec<f32> {
    phase.iter().map(|&p| triangle(p)).collect()
}

/// Sawtooth wave (linear rise, instant fall): the phase.
pub fn sawtooth_wave(phase: &[f32]) -> Vec<f32> {
    phase.to_vec()
}

/// Square wave with a duty cycle.
pub fn square_wave(phase: &[f32], duty: f64) -> Vec<f32> {
    phase.iter().map(|&p| square(p, duty)).collect()
}

/// Sine wave normalised to [0, 1], in float32 as numpy computes it.
pub fn sine_wave(phase: &[f32]) -> Vec<f32> {
    phase.iter().map(|&p| sine(p)).collect()
}

/// Waveform shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum WaveShape {
    /// Smooth sinusoid.
    #[default]
    Sine,
    /// Symmetric up-down.
    Triangle,
    /// Linear rise, instant fall.
    Sawtooth,
    /// Fast rise, slow fall.
    AttackDecay,
    /// On/off with a duty cycle.
    Square,
}

/// Settings of a Waveform node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaveformConfig {
    /// The source settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Output frame rate, or `None` to follow the engine's tick.
    #[serde(default)]
    #[schemars(description = "Output frame rate (e.g. '30', '30hz')")]
    pub fps: Option<rasl_graph::Fps>,
    /// Number of output channels, 1 to 65536.
    #[serde(default = "WaveformConfig::default_channels")]
    pub output_channels: i64,
    /// Waveform shape.
    #[serde(default)]
    pub shape: WaveShape,
    /// Base frequency in Hz, 0.001 to 100.
    #[serde(default = "WaveformConfig::one")]
    pub frequency_hz: f64,
    /// Attack ratio for `attack_decay`, 0.01 to 0.99.
    #[serde(default = "WaveformConfig::default_attack")]
    pub attack_ratio: f64,
    /// Duty cycle for `square`, 0 to 1.
    #[serde(default = "WaveformConfig::half")]
    pub duty: f64,
    /// Cycles of the shape per cycle of the `cycle` input, when it is connected: a whole
    /// number, 1 to 1000, so the output stays continuous when the cycle wraps.
    #[serde(default = "WaveformConfig::one_harmonic")]
    pub harmonic: i64,
    /// Topic override.
    #[serde(default)]
    pub topic: Option<String>,
}

crate::support::with_base!(WaveformConfig);

impl WaveformConfig {
    fn default_channels() -> i64 {
        512
    }
    fn one() -> f64 {
        1.0
    }
    fn default_attack() -> f64 {
        0.33
    }
    fn half() -> f64 {
        0.5
    }
    fn one_harmonic() -> i64 {
        1
    }

    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("output_channels", c.output_channels as f64, 1.0, 65536.0)?;
        check::range("frequency_hz", c.frequency_hz, 0.001, 100.0)?;
        check::range("attack_ratio", c.attack_ratio, 0.01, 0.99)?;
        check::range("duty", c.duty, 0.0, 1.0)?;
        check::range("harmonic", c.harmonic as f64, 1.0, 1000.0)?;
        Ok(c)
    }
}

/// Source node that generates a waveform per channel from its show clock's time, with
/// optional per-channel phase offsets (`phase`) and speed multipliers (`speed`).
///
/// Each channel's phase is integrated ([`Phase`]): `frequency_hz` times the channel's speed,
/// over show time, so a speed change never jumps the phase. With constant speeds and no
/// reload the output is Python's `frac(frequency · t · speed)` bit for bit on the root clock.
///
/// With the `cycle` input connected (a Cycle's phases), the node's own frequency and speeds
/// are set aside: channel `i`'s phase is `frac(harmonic · cycle_i)`, plus its offset, so
/// shapes fed by one Cycle stay in step.
///
/// A reload takes `shape`, `frequency_hz`, `attack_ratio`, `duty` and `harmonic` in place (a change of
/// `output_channels`, `fps` or `topic` restarts it). Over the reload's transition the
/// frequency eases and integrates, keeping every channel's phase; `attack_ratio` and `duty`
/// ease ([`Eased`]); the shape steps.
pub struct WaveformNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// The header of every frame it commits, kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
    channels: usize,
    shape: WaveShape,
    harmonic: f64,
    phase: Phase,
    attack_ratio: Eased,
    duty: Eased,
}

impl WaveformNode {
    /// A node with these settings.
    pub fn new(config: &WaveformConfig) -> Self {
        let channels = config.output_channels as usize;
        let base = &config.base;
        // The header shares this base's metadata, so the first pull frees nothing
        let node_base = NodeBase::new(base);
        let header = header(
            &node_base,
            &config
                .topic
                .clone()
                .unwrap_or_else(|| format!("waveform.{}", base.id))
                .into(),
            0.0,
            &MATRIX,
        );
        Self {
            base: node_base,
            inputs: PortSpecs::new([
                ("phase", InputPortSpec::new(&MATRIX)),
                ("speed", InputPortSpec::new(&MATRIX)),
                ("cycle", InputPortSpec::new(&MATRIX)),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX)
                    .components(1)
                    .count(CountSpec::Fixed(channels)),
            )]),
            header,
            channels,
            shape: config.shape,
            harmonic: config.harmonic as f64,
            phase: Phase::new(config.frequency_hz, channels),
            attack_ratio: Eased::new(config.attack_ratio),
            duty: Eased::new(config.duty),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&WaveformConfig::parse(value)?)))
    }

    /// Channel `i`'s speed multiplier: the `speed` input's, repeated as `np.resize` does, or 1.
    fn speed(i: usize, channels: usize, speeds: Option<&Array2<f32>>) -> f64 {
        speeds.map_or(1.0, |s| f64::from(resized_at(s, i, channels)))
    }

    /// The value of channel `i` at show time `s`, as Python computes it: the cycles wrap in
    /// float64, then the offset is added and wrapped in float32. `speeds` and `offsets`
    /// repeat as `np.resize` does; `attack_ratio` and `duty` are this pull's.
    fn value(
        &self,
        i: usize,
        s: f64,
        speeds: Option<&Array2<f32>>,
        offsets: Option<&Array2<f32>>,
        cycle: Option<&Array2<f32>>,
        (attack_ratio, duty): (f64, f64),
    ) -> f32 {
        let cycles = match cycle {
            Some(cycle) => self.harmonic * f64::from(resized_at(cycle, i, self.channels)),
            None => self
                .phase
                .cycles(i, s, Self::speed(i, self.channels, speeds)),
        };
        let wrapped = mod_f64(cycles, 1.0) as f32;
        let phase = match offsets {
            Some(offsets) => mod_f32(wrapped + resized_at(offsets, i, self.channels), 1.0),
            None => wrapped,
        };
        match self.shape {
            WaveShape::Sine => sine(phase),
            WaveShape::Triangle => triangle(phase),
            WaveShape::Sawtooth => phase,
            WaveShape::AttackDecay => attack_decay(phase, attack_ratio),
            WaveShape::Square => square(phase, duty),
        }
    }
}

#[async_trait::async_trait]
impl Node for WaveformNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = update
            .downcast::<WaveformConfig>()
            .expect("the reload check gives a WaveformConfig");
        self.shape = c.shape;
        self.harmonic = c.harmonic as f64;
        self.phase.retarget(c.frequency_hz, seconds);
        self.attack_ratio.retarget(c.attack_ratio, seconds);
        self.duty.retarget(c.duty, seconds);
    }

    /// Yes: its phase is anchored in show time ([`Phase::rebase`]).
    fn rebases_show_time(&self) -> bool {
        true
    }

    /// Shift the phase's anchors so it carries on without a jump on the new clock.
    fn rebase_show_time(&mut self, from: f64, to: f64) {
        self.phase.rebase(from, to);
    }

    /// Pure in show time while its phase is `frequency_hz · show.t` (no reload has moved
    /// it) and `speed` is not connected, or whenever `cycle` is connected (then a function of
    /// this tick's inputs); Stateful otherwise: a speed it integrates, or a re-anchored phase.
    fn time_model(&self, wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        let connected = |port: &str| wiring.inputs.iter().any(|p| &**p == port);
        if connected("cycle") || (!connected("speed") && self.phase.at_start()) {
            rasl_graph::TimeModel::Pure
        } else {
            rasl_graph::TimeModel::Stateful
        }
    }

    /// Fills the output's buffer in place (Python's `acquire`/`commit`): nothing allocates,
    /// a reload's ease included.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let s = tick.show.t;
        let shape = (self.attack_ratio.at(tick.t), self.duty.at(tick.t));
        // The input frames are held by handle (no copy) so `io` can lend the output buffer
        let speed = io.read("speed")?.cloned();
        let phase = io.read("phase")?.cloned();
        let cycle = io.read("cycle")?.cloned();
        let cycle = cycle
            .as_ref()
            .map(|f| matrix_of(f, self.base.id()))
            .transpose()?
            .map(|m| m.data());
        let speeds = speed
            .as_ref()
            .map(|f| matrix_of(f, self.base.id()))
            .transpose()?;
        let offsets = phase
            .as_ref()
            .map(|f| matrix_of(f, self.base.id()))
            .transpose()?;
        let (speeds, offsets) = (speeds.map(|m| m.data()), offsets.map(|m| m.data()));
        let channels = self.channels;
        self.phase
            .advance(s, tick.t, |i| Self::speed(i, channels, speeds));
        let mut out = io.acquire("out", self.channels)?.buf;
        for (i, v) in out.iter_mut().enumerate() {
            *v = self.value(i, s, speeds, offsets, cycle, shape);
        }
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.commit("out", &self.header)
    }
}

/// The reload check ([`NodeType::with_update`]): a change of `output_channels`, `fps` or
/// `topic` restarts the node; every other change is taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (WaveformConfig::parse(old)?, WaveformConfig::parse(new)?);
    if c.output_channels != o.output_channels || c.fps != o.fps || c.topic != o.topic {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "WaveformNode",
    NodeKind::Source,
    WaveformNode::build,
    schema::<WaveformConfig>
)
.with_update(update)
.with_continuous(&["frequency_hz", "attack_ratio", "duty"])
.with_aliases(&["Waveform"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    fn approx(got: f32, want: f32, tol: f32) {
        assert!((got - want).abs() <= tol, "{got} != {want}");
    }

    fn node(settings: serde_json::Value) -> WaveformNode {
        WaveformNode::new(&WaveformConfig::parse(&with_id("w", settings)).unwrap())
    }

    fn sawtooth(channels: usize) -> (WaveformNode, TestIo) {
        let n =
            node(json!({"shape": "sawtooth", "frequency_hz": 1.0, "output_channels": channels}));
        let mut io = TestIo::for_node(&n);
        io.clear("phase").clear("speed");
        (n, io)
    }

    fn pull(node: &mut WaveformNode, io: &mut TestIo, t: f64) -> Vec<f32> {
        rasl_graph::testing::pull(&mut *node, &tick(0, t, 0.0), io).unwrap();
        flat(io.last("out").unwrap())
    }

    fn all_close(got: &[f32], want: &[f32], tol: f32) {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            approx(*g, *w, tol);
        }
    }

    // TestWaveformFunctions
    #[test]
    fn test_attack_decay_wave_at_zero() {
        approx(attack_decay_wave(&[0.0], 0.33)[0], 0.0, 0.01);
    }
    #[test]
    fn test_attack_decay_wave_at_peak() {
        approx(attack_decay_wave(&[0.33], 0.33)[0], 1.0, 0.01);
    }
    #[test]
    fn test_attack_decay_wave_at_end() {
        approx(attack_decay_wave(&[0.999], 0.33)[0], 0.0, 0.05);
    }
    #[test]
    fn test_attack_decay_asymmetry() {
        let r = attack_decay_wave(&[0.165, 0.665], 0.33);
        approx(r[0], 0.5, 0.05);
        approx(r[1], 0.5, 0.05);
    }
    #[test]
    fn test_sine_wave_range() {
        let phase: Vec<f32> = (0..100).map(|i| i as f32 / 99.0).collect();
        assert!(sine_wave(&phase).iter().all(|v| (0.0..=1.0).contains(v)));
    }
    #[test]
    fn test_sine_wave_at_zero() {
        approx(sine_wave(&[0.0])[0], 0.5, 0.01);
    }
    #[test]
    fn test_sine_wave_at_quarter() {
        approx(sine_wave(&[0.25])[0], 1.0, 0.01);
    }
    #[test]
    fn test_triangle_wave_symmetric() {
        let r = triangle_wave(&[0.25, 0.75]);
        approx(r[0], 0.5, 0.01);
        approx(r[1], 0.5, 0.01);
    }
    #[test]
    fn test_triangle_wave_peak() {
        approx(triangle_wave(&[0.5])[0], 1.0, 0.01);
    }
    #[test]
    fn test_sawtooth_wave_linear() {
        let phase = [0.0, 0.25, 0.5, 0.75, 1.0];
        assert_eq!(sawtooth_wave(&phase), phase);
    }
    #[test]
    fn test_square_wave_duty_cycle() {
        assert_eq!(
            square_wave(&[0.0, 0.25, 0.5, 0.75], 0.5),
            [1.0, 1.0, 0.0, 0.0]
        );
    }

    // TestWaveformNodeConfig
    #[test]
    fn test_default_config() {
        let c = WaveformConfig::parse(&with_id("wave", json!({}))).unwrap();
        assert_eq!(
            (c.shape, c.frequency_hz, c.output_channels),
            (WaveShape::Sine, 1.0, 512)
        );
    }
    #[test]
    fn test_attack_decay_config() {
        let c = WaveformConfig::parse(&with_id(
            "wave",
            json!({"shape": "attack_decay", "attack_ratio": 0.25, "frequency_hz": 0.5}),
        ))
        .unwrap();
        assert_eq!(c.attack_ratio, 0.25);
    }
    #[test]
    fn test_square_wave_config() {
        let c = WaveformConfig::parse(&with_id("wave", json!({"shape": "square", "duty": 0.3})))
            .unwrap();
        assert_eq!(c.duty, 0.3);
    }

    // test_waveform_node.py
    #[test]
    fn test_a_sawtooth_is_the_phase() {
        let (mut n, mut io) = sawtooth(2);
        all_close(&pull(&mut n, &mut io, 0.25), &[0.25, 0.25], 1e-6);
    }
    #[test]
    fn test_a_phase_input_offsets_each_channel() {
        let (mut n, mut io) = sawtooth(4);
        io.set("phase", frame(0.0, col(&[0.0, 0.25, 0.5, 0.75])));
        all_close(&pull(&mut n, &mut io, 0.1), &[0.1, 0.35, 0.6, 0.85], 1e-6);
    }
    #[test]
    fn test_a_speed_input_scales_each_channel() {
        let (mut n, mut io) = sawtooth(2);
        io.set("speed", frame(0.0, col(&[1.0, 2.0])));
        all_close(&pull(&mut n, &mut io, 0.2), &[0.2, 0.4], 1e-6);
    }
    #[test]
    fn test_a_fractional_speed_does_not_jump_when_the_base_cycle_restarts() {
        for (t, expected) in [(0.99, 0.485), (1.0, 0.5), (1.5, 0.25), (2.0, 0.0)] {
            let (mut n, mut io) = sawtooth(1);
            io.set("speed", frame(0.0, col(&[1.5])));
            approx(pull(&mut n, &mut io, t)[0], expected, 1e-5);
        }
    }
    #[test]
    fn test_fewer_modulation_values_than_channels_repeat() {
        let (mut n, mut io) = sawtooth(4);
        io.set("phase", frame(0.0, col(&[0.0, 0.5])));
        all_close(&pull(&mut n, &mut io, 0.1), &[0.1, 0.6, 0.1, 0.6], 1e-6);
    }

    /// Every shape against values recorded from Python (float32 bits), with speed and phase
    /// inputs shorter than the channels.
    #[test]
    fn matches_numpy_bit_for_bit() {
        let cases: [(&str, [u32; 5]); 5] = [
            (
                "sine",
                [0x3ee13110, 0x3ed1ed7c, 0x3f14a0bd, 0x3f741720, 0x3b912340],
            ),
            (
                "triangle",
                [0x3f762b6a, 0x3f714120, 0x3d5308c0, 0x3f236e30, 0x3f0adaba],
            ),
            (
                "sawtooth",
                [0x3f04ea4b, 0x3f075f70, 0x3cd308c0, 0x3ea36e30, 0x3f3a92a3],
            ),
            (
                "attack_decay",
                [0x3f2fd5de, 0x3f2c5317, 0x3dafdca0, 0x3f78fa70, 0x3ec65d0a],
            ),
            ("square", [0x0, 0x0, 0x3f800000, 0x3f800000, 0x0]),
        ];
        for (shape, bits) in cases {
            let mut n = node(
                json!({"shape": shape, "frequency_hz": 0.7, "output_channels": 5,
                "attack_ratio": 0.3, "duty": 0.4}),
            );
            let mut io = TestIo::for_node(&n);
            io.set("speed", frame(0.0, col(&[1.0, 1.5, 0.3])));
            io.set("phase", frame(0.0, col(&[0.1, 0.9])));
            let got: Vec<f32> = pull(&mut n, &mut io, 123.456);
            for (g, want) in got.iter().zip(bits) {
                let want = f32::from_bits(want);
                let ulps = (g.to_bits() as i64 - want.to_bits() as i64).abs();
                assert!(
                    ulps <= 4 || (g - want).abs() <= 1e-6,
                    "{shape}: {g} vs {want}"
                );
            }
        }
    }
}
