//! Threshold: true once a matrix has stayed below a level for a while. A port of
//! `nodes/effects/threshold.py`.

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{Frame, MatrixPayload, BOOL, MATRIX};
use rasl_units::Duration;
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, mean_f32, node_accessors, parse, schema, stamp, NodeBase,
};

/// How the matrix becomes one number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    /// The largest value anywhere in it.
    #[default]
    Max,
    /// The average of all its values.
    Mean,
}

fn zero() -> Duration {
    Duration::from_seconds(0.0).expect("0 s is a duration")
}

/// Settings of a Threshold node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThresholdConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Values strictly below this count as below; 0 to 1.
    pub level: f64,
    /// `max` or `mean`.
    #[serde(default)]
    pub measure: Measure,
    /// How long the input must stay below `level` before the output turns true.
    #[serde(default = "zero")]
    pub below_for: Duration,
    /// How long the input must stay at or above `level` before the output turns false.
    #[serde(default = "zero")]
    pub above_for: Duration,
}

crate::support::with_base!(ThresholdConfig);

impl ThresholdConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a missing `level` or one outside 0..1.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("level", c.level, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Writes true once the input has stayed below `level` for `below_for`, and false once it
/// has stayed at or above it for `above_for`. No picture (before the first frame, or no new
/// frame for `below_for`) counts as dark. See the Python docstring for the full rules.
pub struct ThresholdNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    level: f64,
    measure: Measure,
    below_for: f64,
    above_for: f64,
    started: bool,
    state: bool,
    last_stamp: Option<f64>,
    held: Option<(f64, f64)>,
    since_frame: f64,
    was_below: Option<bool>,
    below_run: f64,
    above_run: f64,
    /// The values of the frame reduced, and the output's header: kept so a pull allocates
    /// nothing.
    values: Vec<f32>,
    header: rasl_graph::FrameHeader,
}

impl ThresholdNode {
    /// A node with these settings.
    pub fn new(config: &ThresholdConfig) -> Self {
        let mut node = Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([("input", InputPortSpec::new(&MATRIX))]),
            outputs: PortSpecs::new([(
                "below",
                OutputPortSpec::new(&BOOL).count(CountSpec::Fixed(1)),
            )]),
            values: Vec::new(),
            header: header(
                &NodeBase::new(&config.base),
                &format!("threshold.{}", config.base.id).into(),
                0.0,
                &BOOL,
            ),
            level: 0.0,
            measure: Measure::Max,
            below_for: 0.0,
            above_for: 0.0,
            started: false,
            state: false,
            last_stamp: None,
            held: None,
            since_frame: 0.0,
            was_below: None,
            below_run: 0.0,
            above_run: 0.0,
        };
        node.apply_settings(config);
        node
    }

    fn apply_settings(&mut self, config: &ThresholdConfig) {
        self.level = config.level;
        self.measure = config.measure;
        self.below_for = config.below_for.seconds();
        self.above_for = config.above_for.seconds();
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&ThresholdConfig::parse(value)?)))
    }

    /// The frame's (max, mean), NaN values left out; (0, 0) when no number is left.
    fn reduce(payload: &MatrixPayload, values: &mut Vec<f32>) -> (f64, f64) {
        values.clear();
        values.extend(payload.data().iter().copied().filter(|v| !v.is_nan()));
        if values.is_empty() {
            return (0.0, 0.0);
        }
        let largest = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        (f64::from(largest), f64::from(mean_f32(values)))
    }

    fn held_below(&self) -> bool {
        match self.held {
            None => true,
            Some((largest, mean)) => {
                (if self.measure == Measure::Max {
                    largest
                } else {
                    mean
                }) < self.level
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for ThresholdNode {
    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = *update
            .downcast::<ThresholdConfig>()
            .expect("update gives a ThresholdConfig");
        self.apply_settings(&c);
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let dt = if self.started { tick.dt } else { 0.0 };
        let frame: Option<Frame> = io.read("input")?.cloned();
        let no_picture = match frame {
            Some(frame) if Some(frame.timestamp()) != self.last_stamp => {
                self.last_stamp = Some(frame.timestamp());
                self.since_frame = 0.0;
                self.held = Some(Self::reduce(
                    matrix_of(&frame, self.base.id())?,
                    &mut self.values,
                ));
                false
            }
            _ => {
                self.since_frame += dt;
                self.since_frame >= self.below_for
            }
        };

        let below = self.held_below() || no_picture;
        if below {
            self.above_run = 0.0;
            self.below_run = if self.was_below == Some(true) {
                self.below_run + dt
            } else {
                0.0
            };
            if no_picture {
                self.below_run = self.below_run.max(self.since_frame);
            }
        } else {
            self.below_run = 0.0;
            self.above_run = if self.was_below == Some(false) {
                self.above_run + dt
            } else {
                0.0
            };
        }
        self.was_below = Some(below);

        if self.started {
            if !self.state && below && self.below_run >= self.below_for {
                self.state = true;
            } else if self.state && !below && self.above_run >= self.above_for {
                self.state = false;
            }
        }
        self.started = true;

        // A 1 x 1 flag, filled in its buffer
        let value = if self.state { 1.0 } else { 0.0 };
        stamp(&mut self.header, &self.base, tick.wall_time);
        io.acquire_with("below", 1, Some(1))?.buf.fill(value);
        io.commit("below", &self.header)
    }
}

/// The reload check ([`NodeType::with_update`]): every change is taken in place.
fn update(_old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    Ok(UpdatePlan::InPlace(Box::new(ThresholdConfig::parse(new)?)))
}

register_node!(NodeType::new(
    "ThresholdNode",
    NodeKind::Transform,
    ThresholdNode::build,
    schema::<ThresholdConfig>
)
.with_update(update)
.with_continuous(&["below_for", "above_for"])
.with_aliases(&["Threshold"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::Array2;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    const DT: f64 = 0.25;

    /// Pulls one node on a clock that moves by `DT`, stamping each new frame with it.
    struct Driver {
        node: ThresholdNode,
        config: serde_json::Value,
        io: TestIo,
        t: f64,
        pulls: u64,
    }

    impl Driver {
        fn new(settings: serde_json::Value) -> Self {
            let mut config = json!({"id": "th"});
            config
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            let node = ThresholdNode::new(&ThresholdConfig::parse(&config).unwrap());
            let io = TestIo::for_node(&node);
            Self {
                node,
                config,
                io,
                t: 0.0,
                pulls: 0,
            }
        }

        fn pull(&mut self, values: Option<&[f32]>) -> bool {
            self.pull_matrix(values.map(col))
        }

        fn pull_matrix(&mut self, input: Option<MatrixPayload>) -> bool {
            if self.pulls > 0 {
                self.t += DT;
            }
            if let Some(input) = input {
                self.io.set("input", frame(self.t, input));
            }
            let dt = if self.pulls > 0 { DT } else { 0.0 };
            rasl_graph::testing::pull(&mut self.node, &tick(self.pulls, self.t, dt), &mut self.io)
                .unwrap();
            self.pulls += 1;
            let out = self.io.last("below").unwrap();
            assert_eq!(out.payload().payload_type(), &BOOL);
            assert_eq!(data(out).dim(), (1, 1));
            data(out)[[0, 0]] == 1.0
        }

        fn run(&mut self, seconds: f64, values: Option<&[f32]>) -> Vec<bool> {
            (0..(seconds / DT) as usize)
                .map(|_| self.pull(values))
                .collect()
        }

        fn update(&mut self, settings: serde_json::Value) {
            let mut config = json!({"id": "th"});
            config
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            assert!(matches!(
                reload("ThresholdNode", &mut self.node, &self.config, &config),
                Reloaded::Applied
            ));
            self.config = config;
        }
    }

    #[test]
    fn test_below_for_long_enough_turns_true_and_shorter_stays_false() {
        let mut d = Driver::new(json!({"level": 0.1, "below_for": "1s"}));
        assert!(!d.pull(Some(&[0.5])));
        assert!(!d.pull(Some(&[0.05])));
        assert_eq!(d.run(1.0, Some(&[0.05])), [false, false, false, true]);

        let mut short = Driver::new(json!({"level": 0.1, "below_for": "1s"}));
        short.pull(Some(&[0.5]));
        short.pull(Some(&[0.05]));
        assert_eq!(short.run(0.75, Some(&[0.05])), [false, false, false]);
        assert!(!short.pull(Some(&[0.5])));
    }

    #[test]
    fn test_true_turns_false_only_after_above_for_and_a_short_spike_keeps_it_true() {
        let mut d = Driver::new(json!({"level": 0.1, "above_for": "1s"}));
        assert!(!d.pull(Some(&[0.0])));
        assert!(d.pull(Some(&[0.0])));
        d.pull(Some(&[0.9]));
        assert_eq!(d.run(0.5, Some(&[0.9])), [true, true]);
        assert!(d.pull(Some(&[0.0])));
        d.pull(Some(&[0.9]));
        assert_eq!(d.run(1.0, Some(&[0.9])), [true, true, true, false]);
    }

    #[test]
    fn test_level_itself_counts_as_above() {
        let mut d = Driver::new(json!({"level": 0.5}));
        d.pull(Some(&[0.5]));
        assert!(!d.pull(Some(&[0.5])));
    }

    #[test]
    fn test_max_and_mean_differ_on_one_bright_channel() {
        let frame = [0.9, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut by_max = Driver::new(json!({"level": 0.1, "measure": "max"}));
        let mut by_mean = Driver::new(json!({"level": 0.1, "measure": "mean"}));
        by_max.pull(Some(&frame));
        by_mean.pull(Some(&frame));
        assert!(!by_max.pull(Some(&frame)));
        assert!(by_mean.pull(Some(&frame)));
    }

    #[test]
    fn test_no_new_frames_count_as_below_and_resumed_frames_turn_it_false() {
        let mut d = Driver::new(json!({"level": 0.1, "below_for": "1s", "above_for": "0.5s"}));
        assert!(!d.pull(Some(&[0.9])));
        assert_eq!(d.run(1.0, None), [false, false, false, true]);
        assert_eq!(d.run(1.0, None), [true; 4]);
        d.pull(Some(&[0.9]));
        assert_eq!(d.run(0.5, Some(&[0.9])), [true, false]);
    }

    #[test]
    fn test_between_frames_the_last_value_holds_when_pulled_faster_than_the_source() {
        let mut d = Driver::new(json!({"level": 0.1, "below_for": "2s", "above_for": "1s"}));
        let dark: Vec<bool> = (0..12)
            .map(|n| d.pull(if n % 2 == 0 { Some(&[0.0][..]) } else { None }))
            .collect();
        assert_eq!(dark.iter().position(|&b| b), Some(8));
        let bright: Vec<bool> = (0..8)
            .map(|n| d.pull(if n % 2 == 0 { Some(&[0.9][..]) } else { None }))
            .collect();
        assert_eq!(bright, [true, true, true, true, false, false, false, false]);
    }

    #[test]
    fn test_an_empty_matrix_and_an_all_nan_matrix_count_as_dark() {
        for data in [Array2::zeros((0, 1)), Array2::from_elem((3, 1), f32::NAN)] {
            let mut d = Driver::new(json!({"level": 0.1}));
            d.pull(Some(&[0.9]));
            assert!(d.pull_matrix(Some(MatrixPayload::new(data))));
        }
    }

    #[test]
    fn test_nan_values_are_left_out_of_the_measure() {
        let mut d = Driver::new(json!({"level": 0.1}));
        d.pull(Some(&[0.0]));
        assert!(!d.pull_matrix(Some(col(&[f32::NAN, 0.9]))));
        let mut m = Driver::new(json!({"level": 0.5, "measure": "mean"}));
        m.pull(Some(&[0.0]));
        assert!(!m.pull_matrix(Some(col(&[f32::NAN, 0.9, 0.8]))));
    }

    #[test]
    fn test_a_new_level_applies_to_the_held_frame_without_a_new_one() {
        let mut d = Driver::new(json!({"level": 0.9}));
        d.pull(Some(&[0.5]));
        assert!(d.pull(Some(&[0.5])));
        d.update(json!({"level": 0.1, "below_for": "10s"}));
        assert!(!d.pull(None));
    }

    #[test]
    fn test_before_the_first_frame_the_input_is_dark() {
        let mut d = Driver::new(json!({"level": 0.1, "below_for": "1s"}));
        assert!(!d.pull(None));
        assert_eq!(d.run(1.0, None), [false, false, false, true]);
    }

    #[test]
    fn test_a_frame_with_the_same_timestamp_is_not_new() {
        let mut d = Driver::new(json!({"level": 0.1, "below_for": "0.5s"}));
        d.pull(Some(&[0.9]));
        let stale = d.io.read("input").unwrap().unwrap().clone();
        d.io.set("input", stale.with_payload(stale.payload().clone()));
        assert!(!d.pull(None));
        d.io.set("input", stale.with_payload(stale.payload().clone()));
        assert!(d.pull(None));
    }

    #[test]
    fn test_update_config_keeps_the_state() {
        let mut d = Driver::new(json!({"level": 0.1}));
        d.pull(Some(&[0.0]));
        assert!(d.pull(Some(&[0.0])));
        d.update(json!({"level": 0.1, "above_for": "10s"}));
        assert_eq!(d.run(1.0, Some(&[0.9])), [true; 4]);
    }

    #[test]
    fn test_level_is_required_and_bounded() {
        assert!(ThresholdConfig::parse(&json!({"id": "th"})).is_err());
        assert!(ThresholdConfig::parse(&json!({"id": "th", "level": 1.5})).is_err());
    }
}
