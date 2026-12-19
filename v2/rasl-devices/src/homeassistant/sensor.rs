//! [`HassSensorNode`] (`HassSensor`): a number in the graph, shown in Home Assistant as a
//! sensor.

use ndarray::Array2;
use rasl_graph::{register_node, CountSpec, InputPortSpec, NodeConfigError, NodeKind, NodeType};
use rasl_signal::MATRIX;
use rasl_units::Frequency;
use serde::Deserialize;

use super::discovery::{sensor_discovery, SensorDiscovery, PAYLOAD_UNKNOWN};
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::reported::{Reported, ReportedNode};
use crate::common::value_error;

fn default_fps() -> Frequency {
    Frequency::from_hz(2.0).expect("2 Hz is a frequency")
}

/// Home Assistant's sensor state classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateClass {
    /// A value now (a temperature, a level).
    Measurement,
    /// An angle now, in degrees.
    MeasurementAngle,
    /// A total that may go up and down.
    Total,
    /// A total that only goes up, or restarts from 0.
    TotalIncreasing,
}

impl StateClass {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Measurement => "measurement",
            Self::MeasurementAngle => "measurement_angle",
            Self::Total => "total",
            Self::TotalIncreasing => "total_increasing",
        }
    }
}

/// `HassSensor`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassSensorConfig {
    /// The unit Home Assistant shows.
    #[serde(default)]
    #[schemars(
        length(min = 1),
        description = "The unit Home Assistant shows (e.g. '%'); with a device_class, one of the units Home Assistant allows for it"
    )]
    pub unit_of_measurement: Option<String>,
    /// Home Assistant's sensor device class.
    #[serde(default)]
    #[schemars(
        regex(pattern = "^[a-z0-9_]+$"),
        description = "Home Assistant's sensor device class (e.g. 'illuminance'); Home Assistant checks it"
    )]
    pub device_class: Option<String>,
    /// Home Assistant's state class.
    #[serde(default)]
    #[schemars(
        description = "measurement, measurement_angle, total or total_increasing: how Home Assistant keeps statistics of it"
    )]
    pub state_class: Option<StateClass>,
    /// Decimals Home Assistant shows.
    #[serde(default)]
    #[schemars(description = "How many decimals Home Assistant shows")]
    pub suggested_display_precision: Option<u32>,
    /// How often it reads its input.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its input (e.g. '2', '2hz')")]
    pub fps: Frequency,
}

/// Whether `s` is a device class: lowercase letters, digits and `_`.
pub(crate) fn is_device_class(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Refuse a `device_class` that is not lowercase letters, digits and `_`.
pub(crate) fn check_device_class(value: Option<&str>) -> Result<(), NodeConfigError> {
    match value {
        Some(class) if !is_device_class(class) => Err(NodeConfigError::field(
            "device_class",
            "String should match pattern '^[a-z0-9_]+$'",
        )),
        _ => Ok(()),
    }
}

/// A sensor's value: `None` while unknown (the input is NaN or infinite).
pub type SensorValue = Option<f32>;

/// The value a sensor's input frame carries: its first element, `None` when that is not
/// finite.
pub fn sensor_value(data: &Array2<f32>) -> SensorValue {
    data.iter().next().copied().filter(|v| v.is_finite())
}

/// The state payload of `value`: the shortest decimal text that reads back as the same
/// float32 (`0.25`, `3`), or `None` ([`PAYLOAD_UNKNOWN`]), which Home Assistant shows as
/// unknown.
pub fn sensor_payload(value: SensorValue) -> Vec<u8> {
    match value {
        Some(v) => v.to_string().into_bytes(),
        None => PAYLOAD_UNKNOWN.to_vec(),
    }
}

/// The sensor as a reported entity.
#[derive(Debug, Clone)]
pub struct Sensor {
    settings: HassSensorConfig,
}

impl Reported for Sensor {
    type Settings = HassSensorConfig;
    type Value = SensorValue;
    const COMPONENT: Component = Component::Sensor;
    const INPUT: &'static str = "value";
    const DEFAULT_FPS: &'static str = "2hz";

    /// Refuse an empty unit and a device class that is not one word.
    fn from_settings(settings: HassSensorConfig) -> Result<Self, NodeConfigError> {
        if settings.unit_of_measurement.as_deref() == Some("") {
            return Err(value_error(
                "unit_of_measurement",
                "the unit may not be empty",
            ));
        }
        check_device_class(settings.device_class.as_deref())?;
        Ok(Self { settings })
    }

    fn fps(&self) -> Frequency {
        self.settings.fps
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        let s = &self.settings;
        Some(sensor_discovery(
            identity,
            &SensorDiscovery {
                unit_of_measurement: s.unit_of_measurement.as_deref(),
                device_class: s.device_class.as_deref(),
                state_class: s.state_class.map(StateClass::as_str),
                suggested_display_precision: s.suggested_display_precision,
            },
        ))
    }

    fn input(&self) -> InputPortSpec {
        InputPortSpec::new(&MATRIX)
            .count(CountSpec::Fixed(1))
            .describe("The value to show")
    }

    fn read(data: &Array2<f32>, into: &mut SensorValue) {
        *into = sensor_value(data);
    }

    fn payload(&self, value: &SensorValue) -> Vec<u8> {
        sensor_payload(*value)
    }
}

/// A sensor in Home Assistant (MQTT discovery) that shows the `value` input (1 element),
/// read `fps` times a second (default 2 Hz), as decimal text; NaN or infinite is published
/// as `None`, which Home Assistant shows as unknown. The lifecycle is [`ReportedNode`]'s.
pub type HassSensorNode = ReportedNode<Sensor>;

register_node!(NodeType::new(
    Component::Sensor.node_type(),
    NodeKind::Sink,
    HassSensorNode::build,
    HassSensorNode::schema
)
.with_aliases(&["HassSensor"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
