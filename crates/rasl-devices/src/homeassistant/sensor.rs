//! [`HassSensorNode`] (`HassSensor`): a number in the graph, shown in Home Assistant as a
//! sensor.

use ndarray::Array2;
use rasl_graph::ports::names::{labeled_names_of_block, LabeledName};
use rasl_graph::{register_node, CountSpec, InputPortSpec, NodeConfigError, NodeKind, NodeType};
use rasl_signal::MATRIX;
use rasl_units::{Duration, Frequency};
use serde::Deserialize;

use super::discovery::{sensor_discovery, SensorDiscovery, PAYLOAD_UNKNOWN};
use super::entity::{entity_conflicts, whole_seconds, Component, EntityIdentity};
use super::ports::Choices;
use super::reported::{Reported, ReportedNode};
use crate::common::value_error;

/// Home Assistant's sensor device classes
/// (<https://www.home-assistant.io/integrations/sensor/#device-class>), `SensorDeviceClass`
/// in its source.
pub const SENSOR_DEVICE_CLASSES: [&str; 62] = [
    "absolute_humidity",
    "apparent_power",
    "aqi",
    "area",
    "atmospheric_pressure",
    "battery",
    "blood_glucose_concentration",
    "carbon_dioxide",
    "carbon_monoxide",
    "conductivity",
    "current",
    "data_rate",
    "data_size",
    "date",
    "distance",
    "duration",
    "energy",
    "energy_distance",
    "energy_storage",
    "enum",
    "frequency",
    "gas",
    "humidity",
    "illuminance",
    "irradiance",
    "moisture",
    "monetary",
    "nitrogen_dioxide",
    "nitrogen_monoxide",
    "nitrous_oxide",
    "ozone",
    "ph",
    "pm1",
    "pm10",
    "pm25",
    "pm4",
    "power",
    "power_factor",
    "precipitation",
    "precipitation_intensity",
    "pressure",
    "radon",
    "reactive_energy",
    "reactive_power",
    "signal_strength",
    "sound_pressure",
    "speed",
    "sulphur_dioxide",
    "temperature",
    "temperature_delta",
    "timestamp",
    "uptime",
    "volatile_organic_compounds",
    "volatile_organic_compounds_parts",
    "voltage",
    "volume",
    "volume_flow_rate",
    "volume_storage",
    "water",
    "weight",
    "wind_direction",
    "wind_speed",
];

/// The device classes whose state is a date or a time (Home Assistant's
/// `NON_NUMERIC_DEVICE_CLASSES`, less `enum`): a number from the graph cannot be one.
pub const TIME_DEVICE_CLASSES: [&str; 3] = ["date", "timestamp", "uptime"];

/// The device class whose state is one of `options`.
pub const ENUM: &str = "enum";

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
        description = "Home Assistant's sensor device class (e.g. 'illuminance'), any but date, timestamp and uptime; 'enum' with options"
    )]
    pub device_class: Option<String>,
    /// An `enum` sensor's states: the input's rounded value picks one by index.
    #[serde(default, deserialize_with = "labeled_names_of_block")]
    #[schemars(
        with = "Vec<String>",
        description = "With device_class enum, the states, as a block, each optionally followed by the label Home Assistant shows: options { idle; playing \"Playing\"; }. The input, rounded, is the index of the state shown"
    )]
    pub options: Vec<LabeledName>,
    /// How long Home Assistant keeps the state without a new one before it shows unavailable.
    #[serde(default)]
    #[schemars(
        description = "How long Home Assistant keeps a state that is not published again before it shows the sensor unavailable, whole seconds (e.g. '60s'); unset, never"
    )]
    pub expire_after: Option<Duration>,
    /// Whether Home Assistant records every state published, even one equal to the last.
    #[serde(default)]
    #[schemars(
        description = "Home Assistant records every state rasl publishes, even one equal to the last (rasl publishes on change and on every connect)"
    )]
    pub force_update: bool,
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

/// The state an `enum` sensor's input selects: the value rounded (halves away from 0), when
/// it is the index of one of `count` options; else `None` (unknown).
pub fn enum_index(value: SensorValue, count: usize) -> SensorValue {
    let rounded = value?.round();
    (rounded >= 0.0 && (rounded as usize) < count).then_some(rounded)
}

/// Check a sensor's device class and `options` together: a class Home Assistant has, not a
/// date or time one, `options` given exactly when it is `enum`, and an `enum` sensor without
/// a unit or state class (Home Assistant refuses both).
fn check_sensor_class(settings: &HassSensorConfig) -> Result<(), NodeConfigError> {
    let class = settings.device_class.as_deref();
    if let Some(class) = class {
        if TIME_DEVICE_CLASSES.contains(&class) {
            return Err(value_error(
                "device_class",
                format!(
                    "device class '{class}' is a date or time, which a number from the graph cannot be; use a numeric class (such as 'duration'), 'enum', or none"
                ),
            ));
        }
        if !SENSOR_DEVICE_CLASSES.contains(&class) {
            return Err(value_error(
                "device_class",
                format!(
                    "'{class}' is not one of Home Assistant's sensor device classes (see https://www.home-assistant.io/integrations/sensor/#device-class)"
                ),
            ));
        }
    }
    let is_enum = class == Some(ENUM);
    if is_enum && settings.options.is_empty() {
        return Err(value_error(
            "options",
            "device class enum needs its states: options { idle; playing; }",
        ));
    }
    if !is_enum && !settings.options.is_empty() {
        return Err(value_error(
            "options",
            "options are an enum sensor's states: set device_class enum",
        ));
    }
    if is_enum {
        for (setting, set) in [
            (
                "unit_of_measurement",
                settings.unit_of_measurement.is_some(),
            ),
            ("state_class", settings.state_class.is_some()),
        ] {
            if set {
                return Err(value_error(
                    setting,
                    format!("an enum sensor has no {setting} (Home Assistant refuses one)"),
                ));
            }
        }
    }
    Ok(())
}

/// The sensor as a reported entity.
#[derive(Debug, Clone)]
pub struct Sensor {
    settings: HassSensorConfig,
    /// An `enum` sensor's states; `None` for a numeric sensor.
    options: Option<Choices>,
    expire_after: Option<u32>,
}

impl Reported for Sensor {
    type Settings = HassSensorConfig;
    type Value = SensorValue;
    const COMPONENT: Component = Component::Sensor;
    const INPUT: &'static str = "value";
    const DEFAULT_FPS: &'static str = "2hz";

    /// Refuse an empty unit; a device class that is not Home Assistant's, or is a date or
    /// time one; `options` without device class `enum` or `enum` without them, options as
    /// [`Choices::new`] refuses them, and an `enum` sensor with a unit or state class; an
    /// `expire_after` that is not whole seconds, 1 or more.
    fn from_settings(mut settings: HassSensorConfig) -> Result<Self, NodeConfigError> {
        if settings.unit_of_measurement.as_deref() == Some("") {
            return Err(value_error(
                "unit_of_measurement",
                "the unit may not be empty",
            ));
        }
        check_device_class(settings.device_class.as_deref())?;
        check_sensor_class(&settings)?;
        let written = std::mem::take(&mut settings.options);
        let options = (!written.is_empty())
            .then(|| Choices::new("options", "option", written, &[], true))
            .transpose()?;
        let expire_after = whole_seconds("expire_after", settings.expire_after)?;
        Ok(Self {
            settings,
            options,
            expire_after,
        })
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
                options: self.options.as_ref().map(Choices::labels),
                expire_after: self.expire_after,
                force_update: s.force_update,
            },
        ))
    }

    fn input(&self) -> InputPortSpec {
        InputPortSpec::new(&MATRIX)
            .count(CountSpec::Fixed(1))
            .describe("The value to show")
    }

    /// The first element; for an `enum` sensor, the index it rounds to ([`enum_index`]).
    fn read(&self, data: &Array2<f32>, into: &mut SensorValue) {
        let value = sensor_value(data);
        *into = match &self.options {
            Some(options) => enum_index(value, options.len()),
            None => value,
        };
    }

    /// The value as decimal text; for an `enum` sensor, the label of the option it selects.
    /// Unknown either way is `None`.
    fn payload(&self, value: &SensorValue) -> Vec<u8> {
        match (&self.options, value) {
            (Some(options), Some(index)) => options.labels()[*index as usize].clone().into_bytes(),
            _ => sensor_payload(*value),
        }
    }
}

/// A sensor in Home Assistant (MQTT discovery) that shows the `value` input (1 element),
/// read `fps` times a second (default 2 Hz), as decimal text; NaN or infinite is published
/// as `None`, which Home Assistant shows as unknown. With device class `enum` it shows the
/// label of the option whose index the value rounds to (unknown outside them). The
/// lifecycle is [`ReportedNode`]'s.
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
