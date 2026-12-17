//! TwinkleEffect: TwinkleFOX-style modulation of incoming colours. A port of
//! `nodes/effects/twinkle.py`.
//!
//! Each pixel gets a random phase offset and speed multiplier, so the pixels twinkle out of
//! step. `brightness` scales each colour's light by the envelope (fade to black); `whiteness`
//! lowers OkHSL saturation by it (fade to white).

use std::sync::Arc;

use ndarray::Array2;
use rasl_color::light::{scale_light_in_place, srgb_decode, Factor, LIGHT_TYPES};
use rasl_color::payloads::{default_encoding, model_of, model_of_type, new_generic_color};
use rasl_color::{convert_finite_into, Model, COLOR, OKHSL, RGB};
use rasl_graph::ports::spec::Keeps;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, FrameHeader, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::rng::Generator;
use rasl_signal::{PayloadType, Tags};
use serde::Deserialize;

use crate::effects::waveform;
use crate::support::{
    check, matrix_of, mod_f32, mod_f64, node_accessors, parse, resized_at, schema, stamp_from,
    Eased, NodeBase, Phase,
};

/// How the envelope changes a colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TwinkleMode {
    /// Scale each colour's light by the envelope: fade to black.
    Brightness,
    /// Lower OkHSL saturation by the envelope: fade to white.
    Whiteness,
}

fn default_seed() -> u64 {
    42
}
fn brightness() -> TwinkleMode {
    TwinkleMode::Brightness
}
fn default_frequency() -> f64 {
    0.3
}
fn default_attack() -> f64 {
    0.33
}
fn one() -> f64 {
    1.0
}
fn three() -> f64 {
    3.0
}
fn one_harmonic() -> i64 {
    1
}

/// Settings of a TwinkleEffect node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TwinkleConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Random seed for deterministic per-pixel values.
    #[serde(default = "default_seed")]
    pub seed: u64,
    /// `brightness` (fade to black) or `whiteness` (fade to white).
    #[serde(default = "brightness")]
    pub mode: TwinkleMode,
    /// Base twinkle frequency in Hz, 0.01..10.
    #[serde(default = "default_frequency")]
    pub frequency_hz: f64,
    /// Fraction of a cycle for the attack (rise), 0.1..0.9.
    #[serde(default = "default_attack")]
    pub attack_ratio: f64,
    /// Least speed multiplier, 0.1..10.
    #[serde(default = "one")]
    pub min_speed: f64,
    /// Most speed multiplier, 0.1..10.
    #[serde(default = "three")]
    pub max_speed: f64,
    /// Envelope cycles per cycle of the `cycle` input, when it is connected: a whole number,
    /// 1 to 1000, so the envelope stays continuous when the cycle wraps.
    #[serde(default = "one_harmonic")]
    pub harmonic: i64,
}

crate::support::with_base!(TwinkleConfig);

impl TwinkleConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("frequency_hz", c.frequency_hz, 0.01, 10.0)?;
        check::range("attack_ratio", c.attack_ratio, 0.1, 0.9)?;
        check::range("min_speed", c.min_speed, 0.1, 10.0)?;
        check::range("max_speed", c.max_speed, 0.1, 10.0)?;
        check::range("harmonic", c.harmonic as f64, 1.0, 1000.0)?;
        Ok(c)
    }
}

/// The attack-decay envelope of `phase` (wrapped into 0..1 first), float32 as numpy computes it.
pub fn attack_decay_wave(phase: &[f32], attack_ratio: f64) -> Vec<f32> {
    let wrapped: Vec<f32> = phase.iter().map(|&p| mod_f32(p, 1.0)).collect();
    waveform::attack_decay_wave(&wrapped, attack_ratio)
}

/// Applies a TwinkleFOX-style twinkle to colours.
///
/// Brightness mode scales light in the colour's own model when that model can
/// ([`LIGHT_TYPES`], the type the plan carries on `out`) and writes that model; any other
/// model, or a plain k x 3 matrix (read as sRGB), is converted to sRGB. The light is scaled by
/// `srgb_decode(envelope)`, so the largest sRGB channel follows the envelope. Whiteness mode
/// writes OkHSL.
///
/// Each pixel's phase is integrated on the node's show clock ([`Phase`]) at `frequency_hz`
/// times its speed multiplier, plus its offset: Python's `frac(t · f · speed + offset)` bit
/// for bit on the root clock with no reload. A reload takes `frequency_hz` and
/// `attack_ratio` in place (a change of `seed`, `mode`, `min_speed` or `max_speed` restarts
/// it): over the reload's transition the frequency eases and integrates, keeping every
/// pixel's phase, and `attack_ratio` eases ([`Eased`]); `harmonic` steps.
///
/// With the `cycle` input connected (a Cycle's phases, repeated over the pixels as
/// `np.resize` does), the node's own frequency and speed multipliers are set aside: pixel
/// `i`'s phase is `frac(harmonic · cycle_i + offset_i)`, so twinkles fed by one Cycle keep
/// in step with it, each at its own offset.
pub struct TwinkleEffectNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    seed: u64,
    mode: TwinkleMode,
    phase: Phase,
    attack_ratio: Eased,
    harmonic: f64,
    min_speed: f64,
    max_speed: f64,
    /// Per pixel: phase offsets in [0, 1) and speed multipliers, for `pixels` pixels.
    phase_offsets: Vec<f32>,
    speed_multipliers: Vec<f32>,
    pixels: Option<usize>,
    /// This pull's envelope and light factors, kept so a pull allocates nothing.
    envelope: Vec<f32>,
    factors: Vec<f64>,
    /// The header of the frame committed, and the output type its tags were made for.
    header: FrameHeader,
    header_for: Option<&'static PayloadType>,
}

impl TwinkleEffectNode {
    /// A node with these settings; `out` is the model the mode computes in.
    pub fn new(config: &TwinkleConfig) -> Self {
        let out = match config.mode {
            TwinkleMode::Brightness => {
                let mut out = OutputPortSpec::new(&RGB).same_as(&["input"]);
                out.keeps = Some(Keeps::OneOf(LIGHT_TYPES.to_vec()));
                out
            }
            TwinkleMode::Whiteness => OutputPortSpec::new(&OKHSL).count_of("input"),
        };
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                ("input", InputPortSpec::new(&COLOR)),
                ("cycle", InputPortSpec::new(&rasl_signal::MATRIX)),
            ])
            .with_default("input"),
            outputs: PortSpecs::new([("out", out)]),
            seed: config.seed,
            mode: config.mode,
            phase: Phase::new(config.frequency_hz, 0),
            attack_ratio: Eased::new(config.attack_ratio),
            harmonic: config.harmonic as f64,
            min_speed: config.min_speed,
            max_speed: config.max_speed,
            phase_offsets: Vec::new(),
            speed_multipliers: Vec::new(),
            pixels: None,
            envelope: Vec::new(),
            factors: Vec::new(),
            header: FrameHeader {
                topic: Arc::from(""),
                timestamp: 0.0,
                payload_type: &RGB,
                tags: Tags::default(),
                metadata: Arc::new(rasl_signal::Metadata::default()),
            },
            header_for: None,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&TwinkleConfig::parse(value)?)))
    }

    /// Draw the per-pixel values for `pixels` pixels, as numpy does from `seed` and `seed + 1`.
    fn initialize_for_size(&mut self, pixels: usize) {
        if self.pixels == Some(pixels) {
            return;
        }
        self.pixels = Some(pixels);
        self.phase.resize(pixels);
        self.phase_offsets = Generator::new(u128::from(self.seed)).random_f32_n(pixels);
        // float32 draws times Python floats: numpy casts the floats to float32
        let spread = (self.max_speed - self.min_speed) as f32;
        let low = self.min_speed as f32;
        self.speed_multipliers = Generator::new(u128::from(self.seed) + 1)
            .random_f32_n(pixels)
            .into_iter()
            .map(|v| v * spread + low)
            .collect();
    }

    /// The per-pixel phase offsets and speed multipliers last drawn.
    pub fn per_pixel(&self) -> (&[f32], &[f32]) {
        (&self.phase_offsets, &self.speed_multipliers)
    }

    /// Each pixel's envelope at this tick: show time `tick.show.t`, a reload's eases on
    /// `tick.t`. The phase is float64 until after the modulo: show time grows for as long as
    /// the process runs, and a float32 product loses the fraction.
    fn envelope(&mut self, tick: &TickContext, cycle: Option<&Array2<f32>>) {
        let s = tick.show.t;
        let attack_ratio = self.attack_ratio.at(tick.t);
        let speeds = &self.speed_multipliers;
        let pixels = speeds.len();
        self.phase.advance(s, tick.t, |i| f64::from(speeds[i]));
        self.envelope.clear();
        for (i, (&speed, &offset)) in self
            .speed_multipliers
            .iter()
            .zip(&self.phase_offsets)
            .enumerate()
        {
            let cycles = match cycle {
                Some(cycle) => self.harmonic * f64::from(resized_at(cycle, i, pixels)),
                None => self.phase.cycles(i, s, f64::from(speed)),
            };
            let phase = mod_f64(cycles + f64::from(offset), 1.0) as f32;
            // attack_decay_wave: wrapped into 0..1 again, as numpy computes it
            self.envelope
                .push(waveform::attack_decay(mod_f32(phase, 1.0), attack_ratio));
        }
    }

    /// The header for a frame of type `ty` (the target model's labels, `encoding` the
    /// input's or the type's own), carrying `frame`'s topic, timestamp and metadata. The
    /// labels are made again only when the type or the encoding changes.
    fn header_for(
        &mut self,
        ty: &'static PayloadType,
        encoding: Option<&Arc<str>>,
        frame: &rasl_signal::Frame,
    ) -> &FrameHeader {
        let model = model_of_type(ty).expect("a model's own type");
        let same_type = self.header_for.is_some_and(|t| std::ptr::eq(t, ty));
        let same_encoding = match (encoding, self.header.tags.encoding.as_ref()) {
            (Some(want), Some(have)) => Arc::ptr_eq(want, have) || **want == **have,
            (None, Some(have)) => **have == *default_encoding(ty),
            _ => false,
        };
        if !same_type || !same_encoding {
            self.header.payload_type = ty;
            self.header.tags = Tags {
                model: Some(Arc::from(model.name())),
                encoding: Some(
                    encoding.map_or_else(|| Arc::from(default_encoding(ty)), Arc::clone),
                ),
            };
            self.header_for = Some(ty);
        }
        stamp_from(&mut self.header, frame);
        &self.header
    }
}

#[async_trait::async_trait]
impl Node for TwinkleEffectNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = update
            .downcast::<TwinkleConfig>()
            .expect("the reload check gives a TwinkleConfig");
        self.phase.retarget(c.frequency_hz, seconds);
        self.attack_ratio.retarget(c.attack_ratio, seconds);
        self.harmonic = c.harmonic as f64;
    }

    /// Yes: its phase is anchored in show time ([`Phase::rebase`]).
    fn rebases_show_time(&self) -> bool {
        true
    }

    /// Shift the phase's anchors so it carries on without a jump on the new clock.
    fn rebase_show_time(&mut self, from: f64, to: f64) {
        self.phase.rebase(from, to);
    }

    /// Pure: per-pixel draws from a fixed seed, enveloped by show time, while no reload has
    /// moved its phase (or whenever `cycle` is connected); Stateful once one has.
    fn time_model(&self, wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        let cycle = wiring.inputs.iter().any(|p| &**p == "cycle");
        if cycle || self.phase.at_start() {
            rasl_graph::TimeModel::Pure
        } else {
            rasl_graph::TimeModel::Stateful
        }
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("input")?.cloned() else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return io.write("out", frame); // passed on: not this node's data
        };
        // A plain matrix is read as sRGB
        let model = model_of(matrix).unwrap_or(Model::Srgb);
        let data = matrix.data();
        // Pixels as the input's rows (a single column too, as Python counts them)
        let pixels = data.nrows();
        if pixels == 0 {
            return Ok(());
        }
        let fail = |id: &str, e: rasl_color::ColorError| {
            NodeError::new(format!("TwinkleEffect {id}: {e}"))
        };
        // A single column is regrouped into colours (new_generic_color's rules, which refuse
        // any other width): a copy, only for a shape the plan rarely makes
        let regrouped;
        let data = if data.ncols() == model.components() {
            data
        } else {
            let encoding = matrix.tags().encoding.as_deref().unwrap_or("srgb");
            regrouped = new_generic_color(model, data.clone(), Some(encoding))
                .map_err(|e| fail(self.base.id(), e))?;
            regrouped.data()
        };
        self.initialize_for_size(pixels);
        let cycle = io.read("cycle")?.cloned();
        let cycle = match cycle.as_ref() {
            Some(f) => Some(matrix_of(f, self.base.id())?.data()),
            None => None,
        };
        self.envelope(tick, cycle);
        match self.mode {
            TwinkleMode::Brightness => {
                // The plan gives the model: the input's own when its light scales there, else
                // sRGB. Scaling linear light keeps the hue; srgb_decode(envelope) makes the
                // largest sRGB channel follow the envelope
                let target: &'static PayloadType = io
                    .carries("out")
                    .filter(|ty| LIGHT_TYPES.iter().any(|t| std::ptr::eq(*t, *ty)))
                    .unwrap_or(&RGB);
                let target_model = model_of_type(target).expect("a light type has a model");
                self.factors.clear();
                self.factors
                    .extend(self.envelope.iter().map(|&e| srgb_decode(f64::from(e))));
                let mut out = io.acquire_with("out", data.nrows(), Some(3))?.buf;
                // as_model: converted (a non-finite row as NaN), then scaled in place
                convert_finite_into(data.view(), model, target_model, out.view_mut())
                    .map_err(|e| fail(self.base.id(), e))?;
                scale_light_in_place(target_model, out, Factor::PerRow(&self.factors))
                    .map_err(|e| fail(self.base.id(), e))?;
                let header = self.header_for(target, None, &frame);
                io.commit("out", header)
            }
            TwinkleMode::Whiteness => {
                let mut out = io.acquire_with("out", data.nrows(), Some(3))?.buf;
                if model == Model::Okhsl {
                    out.assign(data);
                } else {
                    convert_finite_into(data.view(), model, Model::Okhsl, out.view_mut())
                        .map_err(|e| fail(self.base.id(), e))?;
                }
                for (mut row, &e) in out.rows_mut().into_iter().zip(&self.envelope) {
                    row[1] *= 1.0 - e;
                }
                // new_color(OKHSL, .., the input's encoding, else srgb: OKHSL's own)
                let encoding = matrix.tags().encoding.as_ref();
                let header = self.header_for(&OKHSL, encoding, &frame);
                io.commit("out", header)
            }
        }
    }
}

/// The reload check ([`NodeType::with_update`]): a change of `seed`, `mode`, `min_speed` or
/// `max_speed` restarts the node (they draw or shape every pixel); `frequency_hz` and
/// `attack_ratio` are taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (TwinkleConfig::parse(old)?, TwinkleConfig::parse(new)?);
    if c.seed != o.seed
        || c.mode != o.mode
        || c.min_speed != o.min_speed
        || c.max_speed != o.max_speed
    {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "TwinkleEffectNode",
    NodeKind::Transform,
    TwinkleEffectNode::build,
    schema::<TwinkleConfig>
)
.with_update(update)
.with_continuous(&["frequency_hz", "attack_ratio"])
.with_aliases(&["TwinkleEffect"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::array;
    use rasl_color::{as_model, convert, new_color, LINEAR, OKLAB};
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use rasl_signal::Payload;
    use serde_json::json;

    fn twinkle(settings: serde_json::Value) -> TwinkleEffectNode {
        TwinkleEffectNode::new(&TwinkleConfig::parse(&with_id("tw", settings)).unwrap())
    }

    fn run(
        node: &mut TwinkleEffectNode,
        input: MatrixPayload,
        carries: Option<&'static PayloadType>,
        t: f64,
    ) -> MatrixPayload {
        let mut io = TestIo::for_node(node);
        io.set("input", frame(0.0, input));
        if let Some(ty) = carries {
            io.set_carries("out", ty);
        }
        rasl_graph::testing::pull(&mut *node, &tick(0, t, 0.0), &mut io).unwrap();
        io.last("out")
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .clone()
    }

    fn within_ulps(got: &[f32], want: &[f32]) {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            let ulps = (g.to_bits() as i64 - w.to_bits() as i64).abs();
            assert!(ulps <= 4 || (g - w).abs() <= 1e-6, "{got:?} vs {want:?}");
        }
    }

    fn picture() -> Array2<f32> {
        array![[0.8, 0.2, 0.1], [0.1, 0.6, 0.3], [0.2, 0.3, 0.9]]
    }

    const SEVEN: &str = r#"{"seed": 7, "frequency_hz": 1, "min_speed": 1, "max_speed": 3}"#;

    #[test]
    fn test_attack_decay_wave_at_zero() {
        assert!(attack_decay_wave(&[0.0], 0.33)[0].abs() <= 0.01);
    }

    #[test]
    fn test_attack_decay_wave_at_peak() {
        assert!((attack_decay_wave(&[0.33], 0.33)[0] - 1.0).abs() <= 0.01);
    }

    #[test]
    fn test_attack_decay_wave_at_end() {
        assert!(attack_decay_wave(&[0.999], 0.33)[0].abs() <= 0.05);
    }

    #[test]
    fn test_attack_decay_asymmetry() {
        let r = attack_decay_wave(&[0.165, 0.665], 0.33);
        assert!((r[0] - 0.5).abs() <= 0.05 && (r[1] - 0.5).abs() <= 0.05);
    }

    #[test]
    fn test_config_defaults() {
        let c = TwinkleConfig::parse(&with_id("test", json!({}))).unwrap();
        assert_eq!(
            (
                c.seed,
                c.mode,
                c.frequency_hz,
                c.attack_ratio,
                c.min_speed,
                c.max_speed
            ),
            (42, TwinkleMode::Brightness, 0.3, 0.33, 1.0, 3.0)
        );
    }

    #[test]
    fn test_config_custom() {
        let c = TwinkleConfig::parse(&with_id(
            "test",
            json!({"seed": 12345, "frequency_hz": 0.5, "attack_ratio": 0.25,
                   "min_speed": 0.5, "max_speed": 2.0}),
        ))
        .unwrap();
        assert_eq!(
            (
                c.seed,
                c.frequency_hz,
                c.attack_ratio,
                c.min_speed,
                c.max_speed
            ),
            (12345, 0.5, 0.25, 0.5, 2.0)
        );
    }

    #[test]
    fn test_deterministic_with_same_seed() {
        let mut a = twinkle(json!({"seed": 42}));
        let mut b = twinkle(json!({"seed": 42}));
        a.initialize_for_size(100);
        b.initialize_for_size(100);
        assert_eq!(a.per_pixel(), b.per_pixel());
    }

    #[test]
    fn test_twinkle_different_seed_different_values() {
        let mut a = twinkle(json!({"seed": 42}));
        let mut b = twinkle(json!({"seed": 99}));
        a.initialize_for_size(100);
        b.initialize_for_size(100);
        assert_ne!(a.per_pixel().0, b.per_pixel().0);
    }

    #[test]
    #[allow(clippy::excessive_precision)] // numpy's float32 values, written as Python prints them
    fn test_per_pixel_values_and_output_match_numpy() {
        // Recorded from the Python node (numpy 2.3.5) by fixtures/recorded.py: seed 7, three
        // pixels, t = 0.37 s
        let mut node = twinkle(serde_json::from_str(SEVEN).unwrap());
        let out = run(
            &mut node,
            new_color(&RGB, picture(), None).unwrap(),
            None,
            0.37,
        );
        assert_eq!(
            node.per_pixel().0,
            [
                0.944_904_923_439_025_9,
                0.625_095_427_036_285_4,
                0.684_179_902_076_721_2
            ]
        );
        assert_eq!(
            node.per_pixel().1,
            [
                2.439_098_834_991_455,
                1.653_944_492_340_088,
                1.469_011_664_390_564
            ]
        );
        assert!(std::ptr::eq(out.payload_type(), &RGB));
        within_ulps(
            out.data().as_slice().unwrap(),
            &[
                0.174_191_638_827_323_9,
                0.018_151_452_764_868_736,
                0.005_495_548_248_291_016,
                0.058_619_860_559_701_92,
                0.425_135_552_883_148_2,
                0.205_226_138_234_138_5,
                0.125_081_494_450_569_15,
                0.195_701_688_528_060_9,
                0.619_422_793_388_366_7,
            ],
        );
        let mut node = twinkle(json!({"seed": 7, "frequency_hz": 1, "min_speed": 1,
                                      "max_speed": 3, "mode": "whiteness"}));
        let out = run(
            &mut node,
            new_color(&RGB, picture(), None).unwrap(),
            None,
            0.37,
        );
        assert!(std::ptr::eq(out.payload_type(), &OKHSL));
        within_ulps(
            out.data().as_slice().unwrap(),
            &[
                0.088_886_559_009_552,
                0.649_079_024_791_717_5,
                0.486_413_955_688_476_56,
                0.418_858_617_544_174_2,
                0.199_752_137_064_933_78,
                0.536_371_290_683_746_3,
                0.746_187_329_292_297_4,
                0.278_281_897_306_442_26,
                0.427_662_819_623_947_14,
            ],
        );
    }

    /// The brightness of one white pixel at scheduler time `t` seconds.
    fn twinkle_envelope(t: f64) -> f32 {
        let mut node = twinkle(json!({"frequency_hz": 1.0, "min_speed": 3.0, "max_speed": 3.0}));
        let white = new_color(&RGB, Array2::ones((1, 3)), None).unwrap();
        run(&mut node, white, None, t).data()[[0, 0]]
    }

    #[test]
    fn test_twinkle_is_the_same_after_long_uptime() {
        for days in [1.0, 7.0, 30.0] {
            let offsets: Vec<f64> = (0..8).map(|i| f64::from(i) / 60.0).collect();
            let at_start: Vec<f32> = offsets.iter().map(|&x| twinkle_envelope(x)).collect();
            let later: Vec<f32> = offsets
                .iter()
                .map(|&x| twinkle_envelope(days * 86_400.0 + x))
                .collect();
            for (a, b) in later.iter().zip(&at_start) {
                assert!((a - b).abs() <= 1e-4, "{later:?} vs {at_start:?}");
            }
            let mut rounded: Vec<i64> = later.iter().map(|v| (v * 1000.0).round() as i64).collect();
            rounded.sort_unstable();
            rounded.dedup();
            assert_eq!(rounded.len(), 8); // each frame moves
        }
    }

    #[test]
    fn test_twinkle_writes_the_model_its_mode_computes_in() {
        // Node-level: the plan's carried type stands in for the graph (its rule is S4's)
        let oklab = new_color(
            &OKLAB,
            array![[0.6, 0.1, 0.05], [0.8, -0.05, 0.1], [0.45, 0.02, -0.12]],
            None,
        )
        .unwrap();
        let srgb = new_color(&RGB, picture(), None).unwrap();
        let linear = as_model(&Payload::Matrix(srgb.clone()), &LINEAR).unwrap();
        let hsl = as_model(&Payload::Matrix(srgb.clone()), &rasl_color::HSL).unwrap();
        let plain = MatrixPayload::new(picture());
        let cases: [(
            &str,
            MatrixPayload,
            Option<&'static PayloadType>,
            &'static PayloadType,
        ); 7] = [
            ("brightness", oklab.clone(), Some(&OKLAB), &OKLAB),
            ("brightness", linear, Some(&LINEAR), &LINEAR),
            ("brightness", srgb.clone(), Some(&RGB), &RGB),
            ("brightness", hsl, Some(&RGB), &RGB),
            ("brightness", plain, None, &RGB),
            ("whiteness", oklab, Some(&OKHSL), &OKHSL),
            ("whiteness", srgb, Some(&OKHSL), &OKHSL),
        ];
        for (mode, input, carries, expected) in cases {
            let mut node = twinkle(json!({"mode": mode, "seed": 7, "frequency_hz": 1,
                                          "min_speed": 1, "max_speed": 3}));
            let out = run(&mut node, input, carries, 0.37);
            assert!(
                std::ptr::eq(out.payload_type(), expected),
                "{mode}: {}",
                out.payload_type().class_name
            );
            assert_eq!(out.data().dim(), (3, 3));
        }
    }

    #[test]
    fn test_twinkle_brightness_keeps_each_hue_and_its_largest_channel_follows_the_envelope() {
        let srgb = new_color(&RGB, picture(), None).unwrap();
        let sources: [(MatrixPayload, &'static PayloadType); 3] = [
            (
                new_color(
                    &OKLAB,
                    array![[0.6, 0.1, 0.05], [0.8, -0.05, 0.1], [0.45, 0.02, -0.12]],
                    None,
                )
                .unwrap(),
                &OKLAB,
            ),
            (
                as_model(&Payload::Matrix(srgb.clone()), &LINEAR).unwrap(),
                &LINEAR,
            ),
            (srgb, &RGB),
        ];
        let decode = |v: f64| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        for (fed, ty) in sources {
            let mut node = twinkle(serde_json::from_str(SEVEN).unwrap());
            let out = run(&mut node, fed.clone(), Some(ty), 0.37);
            node.envelope(&tick(0, 0.37, 0.0), None);
            let envelope = node.envelope.clone();
            let model = model_of(&fed).unwrap();
            let srgb_in = convert(fed.data().view(), model, Model::Srgb).unwrap();
            let srgb_out = convert(out.data().view(), model, Model::Srgb).unwrap();
            let (lo, hi) = envelope
                .iter()
                .fold((1.0f32, 0.0f32), |(l, h), &e| (l.min(e), h.max(e)));
            assert!(0.05 < lo && hi < 0.95); // a mid-fade frame
            for (i, &level) in envelope.iter().enumerate() {
                let lin_in: Vec<f64> = srgb_in
                    .row(i)
                    .iter()
                    .map(|&v| decode(f64::from(v)))
                    .collect();
                let lin_out: Vec<f64> = srgb_out
                    .row(i)
                    .iter()
                    .map(|&v| decode(f64::from(v)))
                    .collect();
                let peak_in = lin_in.iter().copied().fold(f64::MIN, f64::max);
                let peak_out = lin_out.iter().copied().fold(f64::MIN, f64::max);
                let want = peak_in * decode(f64::from(level));
                assert!(
                    (peak_out - want).abs() <= 1e-6 + 2e-4 * want.abs(),
                    "{peak_out} vs {want}"
                );
                for (o, i) in lin_out.iter().zip(&lin_in) {
                    assert!((o / peak_out - i / peak_in).abs() <= 2e-4);
                }
            }
        }
    }
}
