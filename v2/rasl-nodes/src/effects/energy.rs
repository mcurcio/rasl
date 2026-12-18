//! Energy: how fast a picture changes, and when it cuts to a new scene. A port of
//! `nodes/effects/energy.py`.

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{share, BOOL, MATRIX};
use rasl_units::Duration;
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, mean_f32, node_accessors, parse, schema, stamp, Eased, NodeBase,
};

/// Seconds without a new frame after which the energy heads for 0.
const STALE_S: f64 = 0.25;

fn ms(milliseconds: f64) -> Duration {
    Duration::from_seconds(milliseconds / 1000.0).expect("a positive duration")
}

/// Settings of an Energy node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnergyConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Scales the raw change into 0..1 (clipped); above 0.
    #[serde(default = "EnergyConfig::default_gain")]
    pub gain: f64,
    /// Time constant of the exponential smoothing of energy; 0 s turns it off.
    #[serde(default = "EnergyConfig::default_smoothing")]
    pub smoothing: Duration,
    /// Raw change per new frame at or above which a scene cut fires; 0 to 1.
    #[serde(default = "EnergyConfig::default_cut_level")]
    pub cut_level: f64,
    /// How long the cut output stays true.
    #[serde(default = "EnergyConfig::default_cut_hold")]
    pub cut_hold: Duration,
}

crate::support::with_base!(EnergyConfig);

impl EnergyConfig {
    fn default_gain() -> f64 {
        4.0
    }
    fn default_smoothing() -> Duration {
        ms(500.0)
    }
    fn default_cut_level() -> f64 {
        0.25
    }
    fn default_cut_hold() -> Duration {
        ms(300.0)
    }

    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::gt("gain", c.gain, 0.0)?;
        check::range("cut_level", c.cut_level, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Measures how fast the input picture changes (`energy`, smoothed, 0..1) and flags a
/// hard cut (`cut`, held for `cut_hold`). Both outputs are written on every pull.
pub struct EnergyNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Eases over a reload's transition ([`Eased`]); the other settings step.
    gain: Eased,
    smoothing: f64,
    cut_level: f64,
    cut_hold: f64,
    started: bool,
    last_stamp: Option<f64>,
    previous: Option<Array2<f32>>,
    raw: f64,
    since_frame: f64,
    energy: f64,
    cut_left: f64,
    /// This frame's differences, and the two outputs' headers: kept so a pull allocates
    /// nothing.
    diff: Vec<f32>,
    energy_header: rasl_graph::FrameHeader,
    cut_header: rasl_graph::FrameHeader,
}

impl EnergyNode {
    /// A node with these settings.
    pub fn new(config: &EnergyConfig) -> Self {
        let mut node = Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([
                (
                    "energy",
                    OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(1)),
                ),
                ("cut", OutputPortSpec::new(&BOOL).count(CountSpec::Fixed(1))),
            ]),
            diff: Vec::new(),
            energy_header: header(
                &NodeBase::new(&config.base),
                &format!("energy.{}", config.base.id).into(),
                0.0,
                &MATRIX,
            ),
            cut_header: header(
                &NodeBase::new(&config.base),
                &format!("energy.{}", config.base.id).into(),
                0.0,
                &BOOL,
            ),
            gain: Eased::new(config.gain),
            smoothing: 0.0,
            cut_level: 0.0,
            cut_hold: 0.0,
            started: false,
            last_stamp: None,
            previous: None,
            raw: 0.0,
            since_frame: 0.0,
            energy: 0.0,
            cut_left: 0.0,
        };
        node.apply_settings(config, 0.0);
        node
    }

    fn apply_settings(&mut self, config: &EnergyConfig, seconds: f64) {
        self.gain.retarget(config.gain, seconds);
        self.smoothing = config.smoothing.seconds();
        self.cut_level = config.cut_level;
        self.cut_hold = config.cut_hold.seconds();
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&EnergyConfig::parse(value)?)))
    }

    /// Take a new frame's values; set the raw change and return whether it is a cut.
    fn observe(&mut self, values: &Array2<f32>) -> bool {
        // The previous frame is kept in one array, refilled where it is
        let Some(previous) = self.previous.as_mut() else {
            self.previous = Some(values.clone());
            self.raw = 0.0;
            return false;
        };
        if previous.dim() != values.dim() {
            *previous = values.clone();
            self.raw = 0.0;
            return true;
        }
        self.diff.clear();
        self.diff.extend(
            values
                .iter()
                .zip(previous.iter())
                .map(|(a, b)| (a - b).abs())
                .filter(|d| !d.is_nan()),
        );
        previous.assign(values);
        self.raw = if self.diff.is_empty() {
            0.0
        } else {
            f64::from(mean_f32(&self.diff))
        };
        self.raw >= self.cut_level
    }
}

#[async_trait::async_trait]
impl Node for EnergyNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = *update
            .downcast::<EnergyConfig>()
            .expect("update gives a EnergyConfig");
        self.apply_settings(&c, seconds);
    }

    fn fading(&self) -> bool {
        self.gain.is_fading()
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let dt = if self.started { tick.dt } else { 0.0 };
        let gain = self.gain.at(tick.t);
        self.cut_left = (self.cut_left - dt).max(0.0);

        let mut cut = false;
        match io.read("input")?.cloned() {
            Some(frame) if Some(frame.timestamp()) != self.last_stamp => {
                self.last_stamp = Some(frame.timestamp());
                self.since_frame = 0.0;
                cut = self.observe(matrix_of(&frame, self.base.id())?.data());
            }
            _ => self.since_frame += dt,
        }

        let target = if self.since_frame >= STALE_S {
            0.0
        } else {
            (gain * self.raw).min(1.0)
        };
        if self.smoothing <= 0.0 {
            self.energy = target;
        } else {
            self.energy += (target - self.energy) * share(dt, self.smoothing, 0.0);
        }
        if cut {
            self.cut_left = self.cut_hold;
        }
        self.started = true;

        // Two 1 x 1 frames, filled in their buffers: the energy, and the cut flag
        let flag = if cut || self.cut_left > 0.0 { 1.0 } else { 0.0 };
        stamp(&mut self.energy_header, &self.base, tick.wall_time);
        stamp(&mut self.cut_header, &self.base, tick.wall_time);
        io.acquire_with("energy", 1, Some(1))?
            .buf
            .fill(self.energy as f32);
        io.commit("energy", &self.energy_header)?;
        io.acquire_with("cut", 1, Some(1))?.buf.fill(flag);
        io.commit("cut", &self.cut_header)
    }
}

/// The reload check ([`NodeType::with_update`]): every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(EnergyConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "EnergyNode",
    NodeKind::Transform,
    EnergyNode::build,
    schema::<EnergyConfig>
)
.with_update(update)
.with_continuous(&["gain", "smoothing", "cut_hold"])
.with_aliases(&["Energy"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    const DT: f64 = 0.25;

    fn config(settings: serde_json::Value) -> EnergyConfig {
        let mut config = json!({"id": "en"});
        config
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        EnergyConfig::parse(&config).unwrap()
    }

    struct Driver {
        node: EnergyNode,
        io: TestIo,
        dt: f64,
        t: f64,
        pulls: u64,
    }

    enum In {
        Value(f32),
        Array(Array2<f32>),
        None,
    }

    impl Driver {
        fn new(dt: f64, settings: serde_json::Value) -> Self {
            let node = EnergyNode::new(&config(settings));
            let io = TestIo::for_node(&node);
            Self {
                node,
                io,
                dt,
                t: 0.0,
                pulls: 0,
            }
        }

        fn pull(&mut self, input: In) -> (f64, bool) {
            if self.pulls > 0 {
                self.t += self.dt;
            }
            let array = match input {
                In::Value(v) => Some(Array2::from_elem((4, 3), v)),
                In::Array(a) => Some(a),
                In::None => None,
            };
            if let Some(a) = array {
                self.io.set("input", frame(self.t, MatrixPayload::new(a)));
            }
            let dt = if self.pulls > 0 { self.dt } else { 0.0 };
            rasl_graph::testing::pull(&mut self.node, &tick(self.pulls, self.t, dt), &mut self.io)
                .unwrap();
            self.pulls += 1;
            let energy = self.io.last("energy").unwrap();
            let cut = self.io.last("cut").unwrap();
            assert_eq!(cut.payload().payload_type(), &BOOL);
            assert_eq!(data(energy).dim(), (1, 1));
            assert_eq!(data(cut).dim(), (1, 1));
            (f64::from(data(energy)[[0, 0]]), data(cut)[[0, 0]] == 1.0)
        }

        fn v(&mut self, value: f32) -> (f64, bool) {
            self.pull(In::Value(value))
        }
    }

    fn close(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() <= tol, "{a} != {b}");
    }

    #[test]
    fn test_a_static_picture_decays_to_zero() {
        let mut d = Driver::new(DT, json!({"smoothing": "500ms"}));
        d.v(0.0);
        d.v(0.5);
        let energies: Vec<f64> = (0..40).map(|_| d.v(0.5).0).collect();
        assert!(energies[0] < 1.0);
        assert!(energies.windows(2).all(|w| w[1] <= w[0]));
        assert!(*energies.last().unwrap() < 1e-3);
    }

    #[test]
    fn test_a_steady_change_gives_a_steady_energy() {
        let mut d = Driver::new(
            DT,
            json!({"smoothing": "0s", "gain": 2.0, "cut_level": 1.0}),
        );
        d.v(0.0);
        let levels: Vec<f64> = (1..8)
            .map(|n| d.v(0.1 * if n % 2 == 0 { 1.0 } else { -1.0 }).0)
            .collect();
        for level in &levels[1..] {
            close(*level, 0.4, 1e-6);
        }
    }

    #[test]
    fn test_smoothing_moves_towards_the_target() {
        let mut d = Driver::new(
            DT,
            json!({"smoothing": "1s", "gain": 4.0, "cut_level": 1.0}),
        );
        d.v(0.0);
        close(d.v(0.25).0, 1.0 - (-DT).exp(), 1e-6);
    }

    #[test]
    fn test_a_hard_switch_fires_cut_for_the_hold_then_clears() {
        let mut d = Driver::new(DT, json!({"cut_level": 0.25, "cut_hold": "500ms"}));
        assert!(!d.v(0.0).1);
        assert!(!d.v(0.0).1);
        assert!(d.v(1.0).1);
        assert!(d.v(1.0).1);
        assert!(!d.v(1.0).1);
    }

    #[test]
    fn test_a_new_cut_restarts_the_hold() {
        let mut d = Driver::new(DT, json!({"cut_level": 0.25, "cut_hold": "500ms"}));
        d.v(0.0);
        d.v(1.0);
        d.v(1.0);
        assert!(d.v(0.0).1);
        assert!(d.v(0.0).1);
        assert!(!d.v(0.0).1);
    }

    #[test]
    fn test_a_shape_change_is_a_cut() {
        let mut d = Driver::new(DT, json!({"cut_hold": "500ms"}));
        d.v(0.5);
        assert!(d.pull(In::Array(Array2::from_elem((2, 3), 0.5))).1);
    }

    #[test]
    fn test_re_reads_do_not_count() {
        let mut d = Driver::new(0.05, json!({"smoothing": "0s", "cut_level": 1.0}));
        d.v(0.0);
        close(d.v(0.1).0, 0.4, 1e-6);
        for _ in 0..3 {
            close(d.pull(In::None).0, 0.4, 1e-6);
        }
        let mut energy = 1.0;
        for _ in 0..3 {
            energy = d.pull(In::None).0;
        }
        assert_eq!(energy, 0.0);
        let (energy, cut) = d.v(0.1);
        assert!(energy == 0.0 && !cut);
    }

    #[test]
    fn test_a_re_read_never_fires_a_cut() {
        let mut d = Driver::new(DT, json!({"cut_level": 0.25, "cut_hold": "250ms"}));
        d.v(0.0);
        d.v(1.0);
        let states: Vec<bool> = (0..4).map(|_| d.pull(In::None).1).collect();
        assert_eq!(states, [false; 4]);
    }

    #[test]
    fn test_smoothing_follows_dt_not_the_pull_rate() {
        for dt in [0.05, 0.1] {
            let mut d = Driver::new(
                dt,
                json!({"smoothing": "1s", "gain": 1.0, "cut_level": 1.0}),
            );
            d.v(0.0);
            let mut energy = 0.0;
            for n in 1..=((0.5 / dt).round() as usize) {
                energy = d.v(0.2 * (n % 2) as f32).0;
            }
            close(energy, 0.2 * (1.0 - (-0.5f64).exp()), 1e-4);
        }
    }

    #[test]
    fn test_update_config_keeps_state() {
        let mut d = Driver::new(DT, json!({"smoothing": "1s", "cut_hold": "2s"}));
        d.v(0.0);
        let (before, _) = d.v(1.0);
        let settings = json!({"id": "en", "smoothing": "1s", "cut_hold": "2s", "gain": 8.0});
        assert!(matches!(
            reload(
                "EnergyNode",
                &mut d.node,
                &json!({"id": "en", "smoothing": "1s", "cut_hold": "2s"}),
                &settings
            ),
            Reloaded::Applied
        ));
        let (energy, cut) = d.v(1.0);
        assert!(cut);
        assert!(0.0 < energy && energy < before);
    }

    #[test]
    fn test_a_cut_during_the_hold_restarts_it_counted_by_dt() {
        let mut d = Driver::new(0.125, json!({"cut_level": 0.25, "cut_hold": "500ms"}));
        d.v(0.0);
        assert!(d.v(1.0).1);
        d.v(1.0);
        assert!(d.v(0.0).1);
        let states: Vec<bool> = (0..4).map(|_| d.v(0.0).1).collect();
        assert_eq!(states, [true, true, true, false]);
    }

    #[test]
    fn test_a_source_that_refills_one_buffer_still_counts_its_changes() {
        // Frames share data copy-on-write here, so a producer cannot refill a buffer under
        // a reader; the node still sees each frame's own values.
        let mut node = EnergyNode::new(&config(
            json!({"smoothing": "0s", "gain": 1.0, "cut_level": 0.5, "cut_hold": "0s"}),
        ));
        let mut io = TestIo::for_node(&node);
        let mut seen = Vec::new();
        for n in 0..6u64 {
            let t = 0.02 * n as f64;
            let values = Array2::from_elem((4, 3), (n % 2) as f32);
            io.set("input", frame(t, MatrixPayload::new(values)));
            rasl_graph::testing::pull(
                &mut node,
                &tick(n, t, if n > 0 { 0.02 } else { 0.0 }),
                &mut io,
            )
            .unwrap();
            seen.push((
                data(io.last("energy").unwrap())[[0, 0]],
                data(io.last("cut").unwrap())[[0, 0]] == 1.0,
            ));
        }
        let mut expected = vec![(0.0, false)];
        expected.extend([(1.0, true); 5]);
        assert_eq!(seen, expected);
    }

    #[test]
    fn test_the_first_frame_has_no_change_and_energy_is_clipped_to_one() {
        let mut d = Driver::new(
            DT,
            json!({"smoothing": "0s", "gain": 4.0, "cut_level": 1.0}),
        );
        assert_eq!(d.v(1.0).0, 0.0);
        assert_eq!(d.v(0.0).0, 1.0);
    }

    #[test]
    fn test_a_change_exactly_at_cut_level_fires() {
        let mut d = Driver::new(DT, json!({"cut_level": 0.25}));
        d.v(0.0);
        assert!(d.v(0.25).1);
    }

    #[test]
    fn test_nan_values_are_left_out_of_the_change() {
        let mut d = Driver::new(
            DT,
            json!({"smoothing": "0s", "gain": 1.0, "cut_level": 1.0}),
        );
        d.v(0.0);
        let mut half = Array2::from_elem((4, 3), 0.5f32);
        half[[0, 0]] = f32::NAN;
        close(d.pull(In::Array(half)).0, 0.5, 1e-6);
    }
}
