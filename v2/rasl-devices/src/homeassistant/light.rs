//! [`HassLightNode`] (`HassLight`): a light in Home Assistant whose settings drive the graph.
//! A port of `rasl/devices/homeassistant/light.py` (mcurcio/rasl PR 26).

use rasl_color::COLOR;
#[cfg(test)]
use rasl_graph::Node;
use rasl_graph::{
    ports::names::{labeled_names_of_block, names_of_block, LabeledName},
    register_node, CountSpec, Fps, NodeConfigError, NodeKind, NodeType, OutputPortSpec, PortSpecs,
};
use rasl_signal::Payload;
#[cfg(test)]
use rasl_signal::{BOOL, MATRIX};
use serde::Deserialize;

use super::controlled::{Commanded, Controlled, ControlledNode};
use super::discovery::light_discovery;
#[cfg(test)]
use super::entity::EntityConfig;
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::light_color::LightColors;
use super::light_state::{apply_light_command, decode_light_state, encode_light_state, LightState};
use super::ports::{
    flag, flag_output, level, level_output, push_selection_outputs, selection_flags, Choices,
};

/// Output names an effect may not take.
pub const RESERVED_PORTS: [&str; 2] = ["on", "brightness"];

/// The colour output's name; an effect may not take it either when the light has colour
/// modes.
pub const COLOR_PORT: &str = "color";

/// `HassLight`'s own settings, beside the base and entity settings. The schema's
/// descriptions are Python's.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassLightConfig {
    /// The effects, in the order Home Assistant lists them; each is an output.
    #[serde(default, deserialize_with = "labeled_names_of_block")]
    #[schemars(
        with = "Vec<String>",
        description = "Effect names, as a block, each optionally followed by the label Home Assistant shows: effects { movie \"Movie night\"; ambient; }. Each name is an output and each label an entry in Home Assistant's effect list, in this order"
    )]
    pub effects: Vec<LabeledName>,
    /// The colour modes Home Assistant may set, in the order it lists them; none is a
    /// brightness-only light.
    #[serde(default, deserialize_with = "names_of_block")]
    #[schemars(
        description = "Colour modes, as a block: color_modes { hs; color_temp; }, any of rgb, rgbw, rgbww, hs, xy, color_temp, white (white needs one of rgb, rgbw, rgbww, hs, xy beside it). Adds the color output, whose model is the mode Home Assistant last used; unset, the light has no colour"
    )]
    pub color_modes: Vec<String>,
    /// The warmest colour temperature, kelvin (with `color_temp`).
    #[serde(default)]
    #[schemars(
        description = "The warmest colour temperature Home Assistant offers, in kelvin (1500 to 9000; default 2000). Needs color_temp in color_modes"
    )]
    pub min_kelvin: Option<u32>,
    /// The coolest colour temperature, kelvin (with `color_temp`).
    #[serde(default)]
    #[schemars(
        description = "The coolest colour temperature Home Assistant offers, in kelvin (1500 to 9000; default 6535). Needs color_temp in color_modes"
    )]
    pub max_kelvin: Option<u32>,
    /// A source's frame rate, accepted as every source's is; unused (the outputs are pushed).
    #[serde(default)]
    pub fps: Option<Fps>,
}

/// The light as a controlled entity: its effects and colours.
#[derive(Debug, Clone)]
pub struct Light {
    effects: Choices,
    colors: LightColors,
}

impl Controlled for Light {
    type Settings = HassLightConfig;
    type State = LightState;
    const COMPONENT: Component = Component::Light;

    /// Refuse an effect that is not a port name, is named `on`, `brightness` (or `color`,
    /// with colour modes), is named twice or shows another's label; and colour settings
    /// [`LightColors`] refuses.
    fn from_settings(settings: HassLightConfig) -> Result<Self, NodeConfigError> {
        let colors = LightColors::from_settings(
            &settings.color_modes,
            settings.min_kelvin,
            settings.max_kelvin,
        )?;
        let mut reserved = RESERVED_PORTS.to_vec();
        if !colors.is_empty() {
            reserved.push(COLOR_PORT);
        }
        Ok(Self {
            effects: Choices::new("effects", "effect", settings.effects, &reserved, false)?,
            colors,
        })
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        Some(light_discovery(
            identity,
            self.effects.labels(),
            &self.colors,
        ))
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        let mut outputs = PortSpecs::new([
            ("on", flag_output("Whether the light is on")),
            ("brightness", level_output("The level, 0 to 1; 0 while off")),
        ]);
        if !self.colors.is_empty() {
            outputs.push(
                COLOR_PORT,
                OutputPortSpec::new(&COLOR)
                    .count(CountSpec::Fixed(1))
                    .pushed()
                    .describe(
                        "The colour set, in the model of the mode Home Assistant last used: srgb (rgb, white), rgbw, rgbww, hsv, xyy or hsbk",
                    ),
            );
        }
        push_selection_outputs(&mut outputs, self.effects.names());
        outputs
    }

    fn initial(&self) -> LightState {
        LightState::initial(self.effects.names(), &self.colors)
    }

    fn command(&self, state: &LightState, payload: &[u8]) -> Result<Commanded<LightState>, String> {
        apply_light_command(state, payload, &self.effects, &self.colors)
            .map(Commanded::exact)
            .map_err(|e| e.to_string())
    }

    fn decode(&self, payload: &[u8]) -> Result<LightState, String> {
        decode_light_state(payload, &self.effects, &self.colors).map_err(|e| e.to_string())
    }

    fn encode(&self, state: &LightState) -> Vec<u8> {
        encode_light_state(state, &self.effects)
    }

    fn payloads(&self, state: &LightState) -> Vec<Payload> {
        let mut payloads = vec![flag(state.on), level(state.level() as f32)];
        payloads.extend(state.color.as_ref().map(|c| c.payload()));
        payloads.extend(selection_flags(
            self.effects.names(),
            state.effect.as_deref(),
        ));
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
/// - `color` (only with `color_modes`): a colour, 1 element, in the model of the mode Home
///   Assistant last set it in, unconverted: rgb as `srgb`, rgbw as `rgbw`, rgbww as
///   `rgbww`, hs as `hsv` (value 1), xy as `xyy` (Y the chromaticity's peak in sRGB),
///   color_temp as `hsbk` white, white as `srgb` 1, 1, 1. Its model can change with each
///   command, so the port is the generic colour type; a node that needs one model converts
///   (a sink, `Color`).
/// - one output per effect, named as the effect: bool, 1 element, true for the effect
///   selected and false for the others, whether the light is on or off. Each can drive a
///   `Crossfade` selector or mask a `Math`.
///
/// Its initial state is on, full, in the first effect, white in the first colour mode.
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
