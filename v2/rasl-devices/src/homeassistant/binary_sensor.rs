//! [`HassBinarySensorNode`] (`HassBinarySensor`): a bool in the graph, shown in Home Assistant
//! as a binary sensor. A port of `rasl/devices/homeassistant/binary_sensor.py` (mcurcio/rasl
//! PR 26).

use ndarray::Array2;
use rasl_graph::{register_node, InputPortSpec, NodeConfigError, NodeKind, NodeType};
#[cfg(test)]
use rasl_graph::{ConfigValue, Node, Wiring};
#[cfg(test)]
use rasl_signal::BOOL;
use rasl_units::Frequency;
use serde::Deserialize;

use super::discovery::{binary_sensor_discovery, binary_state_payload};
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::ports::{flag_input, is_true};
use super::reported::{Reported, ReportedNode};

fn default_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

/// `HassBinarySensor`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassBinarySensorConfig {
    /// How often it reads its input.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its input (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// The binary sensor as a reported entity: `ON` or `OFF`.
#[derive(Debug, Clone)]
pub struct BinarySensor {
    fps: Frequency,
}

impl Reported for BinarySensor {
    type Settings = HassBinarySensorConfig;
    type Value = bool;
    const COMPONENT: Component = Component::BinarySensor;
    const INPUT: &'static str = "state";
    const DEFAULT_FPS: &'static str = "10hz";

    fn from_settings(settings: HassBinarySensorConfig) -> Result<Self, NodeConfigError> {
        Ok(Self { fps: settings.fps })
    }

    fn fps(&self) -> Frequency {
        self.fps
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        Some(binary_sensor_discovery(identity))
    }

    fn input(&self) -> InputPortSpec {
        flag_input("The value to show")
    }

    fn read(data: &Array2<f32>, into: &mut bool) {
        *into = is_true(data);
    }

    fn payload(&self, value: &bool) -> Vec<u8> {
        binary_state_payload(*value).to_vec()
    }
}

/// A binary sensor in Home Assistant (MQTT discovery) that shows the `state` input (bool, 1
/// element; a matrix is taken as true when any value is not 0) as `ON` or `OFF`, read `fps`
/// times a second (default 10 Hz). The lifecycle is [`ReportedNode`]'s.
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
