//! [`HassSwitchNode`] (`HassSwitch`): a switch in Home Assistant whose state drives the graph,
//! and that the graph can set.

use ndarray::Array2;
use rasl_graph::{register_node, NodeConfigError, NodeKind, NodeType, OutputPortSpec, PortSpecs};
use rasl_signal::Payload;
use rasl_units::Frequency;
use serde::Deserialize;

use super::controlled::{Commanded, Controlled, ControlledNode, CurrentInput};
use super::discovery::{binary_state_payload, switch_discovery, PAYLOAD_OFF, PAYLOAD_ON};
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::ports::{flag, flag_output};
use crate::common::{flag_input, is_true};

/// How often a controlled node reads `current` unless its `fps` says otherwise.
pub(crate) fn default_current_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

/// Home Assistant's switch device classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SwitchDeviceClass {
    /// A power outlet.
    Outlet,
    /// A generic switch.
    Switch,
}

impl SwitchDeviceClass {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outlet => "outlet",
            Self::Switch => "switch",
        }
    }
}

/// `HassSwitch`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassSwitchConfig {
    /// Home Assistant's device class.
    #[serde(default)]
    #[schemars(description = "outlet or switch: Home Assistant's switch device class")]
    pub device_class: Option<SwitchDeviceClass>,
    /// How often it reads `current`, while connected.
    #[serde(default = "default_current_fps")]
    #[schemars(
        description = "How often it reads its current input, while connected (e.g. '10', '10hz')"
    )]
    pub fps: Frequency,
}

/// A switch's state or command payload, `ON` or `OFF`, as true or false.
///
/// # Errors
/// Any other payload.
pub fn switch_payload(payload: &[u8]) -> Result<bool, String> {
    match payload {
        p if p == PAYLOAD_ON => Ok(true),
        p if p == PAYLOAD_OFF => Ok(false),
        other => Err(format!(
            "a switch payload is ON or OFF, got {:?}",
            String::from_utf8_lossy(other)
        )),
    }
}

/// The switch as a controlled entity.
#[derive(Debug, Clone)]
pub struct Switch {
    settings: HassSwitchConfig,
}

impl Controlled for Switch {
    type Settings = HassSwitchConfig;
    type State = bool;
    const COMPONENT: Component = Component::Switch;

    fn from_settings(settings: HassSwitchConfig) -> Result<Self, NodeConfigError> {
        Ok(Self { settings })
    }

    fn adjust_schema(schema: &mut serde_json::Value) {
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!("10hz");
        }
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        Some(switch_discovery(
            identity,
            self.settings.device_class.map(SwitchDeviceClass::as_str),
        ))
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        PortSpecs::new([("on", flag_output("Whether the switch is on"))])
    }

    fn current(&self) -> Option<CurrentInput> {
        Some(CurrentInput {
            spec: flag_input("The state the graph sets: a change becomes the switch's state"),
            fps: self.settings.fps,
        })
    }

    /// Off.
    fn initial(&self) -> bool {
        false
    }

    fn command(&self, _state: &bool, payload: &[u8]) -> Result<Commanded<bool>, String> {
        switch_payload(payload).map(Commanded::exact)
    }

    fn decode(&self, payload: &[u8]) -> Result<bool, String> {
        switch_payload(payload)
    }

    fn encode(&self, state: &bool) -> Vec<u8> {
        binary_state_payload(*state).to_vec()
    }

    fn payloads(&self, state: &bool) -> Vec<Payload> {
        vec![flag(*state)]
    }

    fn read_current(&self, data: &Array2<f32>) -> f32 {
        if is_true(data) {
            1.0
        } else {
            0.0
        }
    }

    fn state_of_current(&self, value: f32) -> Result<bool, String> {
        Ok(value != 0.0)
    }
}

/// A switch in Home Assistant: output `on` (bool, pushed), optional input `current`. The
/// lifecycle is [`ControlledNode`]'s; its initial state is off.
pub type HassSwitchNode = ControlledNode<Switch>;

register_node!(NodeType::new(
    Component::Switch.node_type(),
    NodeKind::Transform,
    HassSwitchNode::build,
    HassSwitchNode::schema
)
.with_aliases(&["HassSwitch"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
