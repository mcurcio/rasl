//! [`HassBinarySensorNode`] (`HassBinarySensor`): a bool in the graph, shown in Home Assistant
//! as a binary sensor. A port of `rasl/devices/homeassistant/binary_sensor.py` (mcurcio/rasl
//! PR 26).

use ndarray::Array2;
use rasl_graph::{register_node, InputPortSpec, NodeConfigError, NodeKind, NodeType};
#[cfg(test)]
use rasl_graph::{ConfigValue, Node, Wiring};
#[cfg(test)]
use rasl_signal::BOOL;
use rasl_units::{Duration, Frequency};
use serde::Deserialize;

use super::discovery::{binary_sensor_discovery, binary_state_payload, BinarySensorDiscovery};
use super::entity::{entity_conflicts, whole_seconds, Component, EntityIdentity};
use super::reported::{Reported, ReportedNode};
use crate::common::{flag_input, is_true};

fn default_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

/// Home Assistant's binary sensor device classes
/// (<https://www.home-assistant.io/integrations/binary_sensor/#device-class>).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs)]
pub enum BinarySensorDeviceClass {
    Battery,
    BatteryCharging,
    CarbonMonoxide,
    Cold,
    Connectivity,
    Door,
    GarageDoor,
    Gas,
    GlassBreak,
    Heat,
    Light,
    Lock,
    Moisture,
    Motion,
    Moving,
    Occupancy,
    Opening,
    Plug,
    Power,
    Presence,
    Problem,
    Running,
    Safety,
    Smoke,
    Sound,
    Tamper,
    Update,
    Vibration,
    Window,
}

impl BinarySensorDeviceClass {
    /// Its name in discovery.
    pub fn as_str(self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .expect("a device class serializes as its name")
    }
}

/// `HassBinarySensor`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassBinarySensorConfig {
    /// Home Assistant's device class.
    #[serde(default)]
    #[schemars(
        description = "Home Assistant's binary sensor device class (e.g. 'motion', 'door', 'occupancy')"
    )]
    pub device_class: Option<BinarySensorDeviceClass>,
    /// How long Home Assistant keeps the state without a new one before it shows unavailable.
    #[serde(default)]
    #[schemars(
        description = "How long Home Assistant keeps a state that is not published again before it shows the sensor unavailable, whole seconds (e.g. '60s'); unset, never"
    )]
    pub expire_after: Option<Duration>,
    /// How long after ON Home Assistant turns it OFF by itself.
    #[serde(default)]
    #[schemars(
        description = "How long after an ON Home Assistant shows OFF by itself, whole seconds (e.g. '5s'); unset, never"
    )]
    pub off_delay: Option<Duration>,
    /// How often it reads its input.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its input (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// The binary sensor as a reported entity: `ON` or `OFF`.
#[derive(Debug, Clone)]
pub struct BinarySensor {
    fps: Frequency,
    device_class: Option<String>,
    expire_after: Option<u32>,
    off_delay: Option<u32>,
}

impl Reported for BinarySensor {
    type Settings = HassBinarySensorConfig;
    type Value = bool;
    const COMPONENT: Component = Component::BinarySensor;
    const INPUT: &'static str = "state";
    const DEFAULT_FPS: &'static str = "10hz";

    /// Refuse an `expire_after` or `off_delay` that is not a whole number of seconds, 1 or
    /// more (Home Assistant takes whole seconds).
    fn from_settings(settings: HassBinarySensorConfig) -> Result<Self, NodeConfigError> {
        Ok(Self {
            fps: settings.fps,
            device_class: settings.device_class.map(BinarySensorDeviceClass::as_str),
            expire_after: whole_seconds("expire_after", settings.expire_after)?,
            off_delay: whole_seconds("off_delay", settings.off_delay)?,
        })
    }

    fn fps(&self) -> Frequency {
        self.fps
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        Some(binary_sensor_discovery(
            identity,
            &BinarySensorDiscovery {
                device_class: self.device_class.as_deref(),
                expire_after: self.expire_after,
                off_delay: self.off_delay,
            },
        ))
    }

    fn input(&self) -> InputPortSpec {
        flag_input("The value to show")
    }

    fn read(&self, data: &Array2<f32>, into: &mut bool) {
        *into = is_true(data);
    }

    fn payload(&self, value: &bool) -> Vec<u8> {
        binary_state_payload(*value).to_vec()
    }
}

/// A binary sensor in Home Assistant (MQTT discovery) that shows the `state` input (bool, 1
/// element; a matrix is taken as true when any value is not 0) as `ON` or `OFF`, read `fps`
/// times a second (default 10 Hz). Its `device_class`, `expire_after` and `off_delay` are
/// Home Assistant's own, passed on in discovery, and Home Assistant applies them: after
/// `off_delay` it shows OFF by itself, and since rasl publishes on change only, it keeps
/// showing OFF while the input stays true, until the input falls and rises again. The lifecycle is [`ReportedNode`]'s.
pub type HassBinarySensorNode = ReportedNode<BinarySensor>;

register_node!(NodeType::new(
    Component::BinarySensor.node_type(),
    NodeKind::Sink,
    HassBinarySensorNode::build,
    HassBinarySensorNode::schema
)
.with_aliases(&["HassBinarySensor"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
