//! [`HassLightNode`] (`HassLight`): a light in Home Assistant whose settings drive the graph.
//! A port of `rasl/devices/homeassistant/light.py` (mcurcio/rasl PR 26).

use rasl_graph::{
    ports::names::names_of_block, register_node, Fps, NodeConfigError, NodeKind, NodeType,
    OutputPortSpec, PortSpecs,
};
#[cfg(test)]
use rasl_graph::{CountSpec, Node};
use rasl_signal::Payload;
#[cfg(test)]
use rasl_signal::{BOOL, MATRIX};
use serde::Deserialize;

use super::controlled::{Commanded, Controlled, ControlledNode};
use super::discovery::light_discovery;
#[cfg(test)]
use super::entity::EntityConfig;
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::light_state::{apply_light_command, decode_light_state, encode_light_state, LightState};
use super::ports::{
    check_port_names, flag, flag_output, level, level_output, push_selection_outputs,
    selection_flags,
};

/// Output names an effect may not take.
pub const RESERVED_PORTS: [&str; 2] = ["on", "brightness"];

/// `HassLight`'s own settings, beside the base and entity settings. The schema's
/// descriptions are Python's.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassLightConfig {
    /// The effects, in the order Home Assistant lists them; each is an output.
    #[serde(default, deserialize_with = "names_of_block")]
    #[schemars(
        description = "Effect names, as a block: effects { movie; ambient; }. Each is an output and an entry in Home Assistant's effect list, in this order"
    )]
    pub effects: Vec<String>,
    /// A source's frame rate, accepted as every source's is; unused (the outputs are pushed).
    #[serde(default)]
    pub fps: Option<Fps>,
}

/// The light as a controlled entity: its effects.
#[derive(Debug, Clone)]
pub struct Light {
    effects: Vec<String>,
}

impl Controlled for Light {
    type Settings = HassLightConfig;
    type State = LightState;
    const COMPONENT: Component = Component::Light;

    /// Refuse an effect that is not a port name, is named `on` or `brightness`, or is named
    /// twice.
    fn from_settings(settings: HassLightConfig) -> Result<Self, NodeConfigError> {
        check_port_names(
            "effects",
            "effect",
            &settings.effects,
            &RESERVED_PORTS,
            false,
        )?;
        Ok(Self {
            effects: settings.effects,
        })
    }

    fn discovery(&self, identity: &EntityIdentity) -> serde_json::Value {
        light_discovery(identity, &self.effects)
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        let mut outputs = PortSpecs::new([
            ("on", flag_output("Whether the light is on")),
            ("brightness", level_output("The level, 0 to 1; 0 while off")),
        ]);
        push_selection_outputs(&mut outputs, &self.effects);
        outputs
    }

    fn initial(&self) -> LightState {
        LightState::initial(&self.effects)
    }

    fn command(&self, state: &LightState, payload: &[u8]) -> Result<Commanded<LightState>, String> {
        apply_light_command(state, payload, &self.effects)
            .map(Commanded::exact)
            .map_err(|e| e.to_string())
    }

    fn decode(&self, payload: &[u8]) -> Result<LightState, String> {
        decode_light_state(payload, &self.effects).map_err(|e| e.to_string())
    }

    fn encode(&self, state: &LightState) -> Vec<u8> {
        encode_light_state(state)
    }

    fn payloads(&self, state: &LightState) -> Vec<Payload> {
        let mut payloads = vec![flag(state.on), level(state.level() as f32)];
        payloads.extend(selection_flags(&self.effects, state.effect.as_deref()));
        payloads
    }
}

/// A light in Home Assistant (MQTT discovery, JSON schema) with on/off, brightness and one
/// effect per name in `effects`. What Home Assistant sets comes out as outputs, all pushed
/// (the lifecycle is [`ControlledNode`]'s):
///
/// - `on`: bool, 1 element. Whether the light is on.
/// - `brightness`: matrix, 1 element, 1 column. The output level, 0 to 1: the level set
///   while on, 0 while off, so multiplying a look by it blacks the look out when the light
///   is off.
/// - one output per effect, named as the effect: bool, 1 element, true for the effect
///   selected and false for the others, whether the light is on or off. Each can drive a
///   `Crossfade` selector or mask a `Math`.
///
/// Its initial state is on, full, in the first effect.
pub type HassLightNode = ControlledNode<Light>;

register_node!(NodeType::new(
    Component::Light.node_type(),
    NodeKind::Source,
    HassLightNode::build,
    HassLightNode::schema
)
.with_aliases(&["HassLight"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
pub(crate) mod tests;
