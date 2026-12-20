//! [`HassSelectNode`] (`HassSelect`): a select in Home Assistant (one of a list of options)
//! whose choice drives the graph, and that the graph can set.

use rasl_graph::{
    ports::names::{labeled_names_of_block, LabeledName},
    register_node, CountSpec, InputPortSpec, NodeConfigError, NodeKind, NodeType, OutputPortSpec,
    PortSpecs,
};
use rasl_signal::{Payload, MATRIX};
use rasl_units::Frequency;
use serde::Deserialize;

use super::controlled::{Commanded, Controlled, ControlledNode, CurrentInput};
use super::discovery::select_discovery;
use super::entity::{entity_conflicts, Component, EntityIdentity};
use super::ports::{level, level_output, push_selection_outputs, selection_flags, Choices};
use super::switch::default_current_fps;

/// The output that is the selected option's index.
pub const INDEX: &str = "index";

/// `HassSelect`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassSelectConfig {
    /// The options, in the order Home Assistant lists them; each is an output.
    #[serde(deserialize_with = "labeled_names_of_block")]
    #[schemars(
        with = "Vec<String>",
        description = "Option names, as a block, each optionally followed by the label Home Assistant shows: options { movie \"Movie night\"; ambient; }. Each name is an output and each label an entry in Home Assistant's list, in this order; the first is the initial choice"
    )]
    pub options: Vec<LabeledName>,
    /// How often it reads `current`, while connected.
    #[serde(default = "default_current_fps")]
    #[schemars(
        description = "How often it reads its current input, while connected (e.g. '10', '10hz')"
    )]
    pub fps: Frequency,
}

/// The index of the option a command or state message names by its label (`labels`).
///
/// # Errors
/// A payload that is not one of `labels`, as written.
pub fn select_payload(payload: &[u8], labels: &[String]) -> Result<usize, String> {
    labels
        .iter()
        .position(|o| o.as_bytes() == payload)
        .ok_or_else(|| {
            format!(
                "{:?} is not one of {labels:?}",
                String::from_utf8_lossy(payload)
            )
        })
}

/// The option index a `current` value selects: the value rounded (halves away from 0).
///
/// # Errors
/// A value that is not finite or rounds outside `0..count`.
pub fn select_index(value: f32, count: usize) -> Result<usize, String> {
    let rounded = value.round();
    if rounded.is_finite() && rounded >= 0.0 && (rounded as usize) < count {
        Ok(rounded as usize)
    } else {
        Err(format!(
            "current {value} is not an option index, 0 to {}",
            count.saturating_sub(1)
        ))
    }
}

/// The select as a controlled entity: its options.
#[derive(Debug, Clone)]
pub struct Select {
    options: Choices,
    fps: Frequency,
}

impl Controlled for Select {
    type Settings = HassSelectConfig;
    type State = usize;
    const COMPONENT: Component = Component::Select;

    /// Refuse no options, or an option that is not a port name, is named `index`, is named
    /// twice, or shows the same label as another ([`Choices::new`]).
    fn from_settings(settings: HassSelectConfig) -> Result<Self, NodeConfigError> {
        Ok(Self {
            options: Choices::new("options", "option", settings.options, &[INDEX], true)?,
            fps: settings.fps,
        })
    }

    fn adjust_schema(schema: &mut serde_json::Value) {
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!("10hz");
        }
    }

    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value> {
        Some(select_discovery(identity, self.options.labels()))
    }

    fn outputs(&self) -> PortSpecs<OutputPortSpec> {
        let mut outputs =
            PortSpecs::new([(INDEX, level_output("The selected option's index, from 0"))]);
        push_selection_outputs(&mut outputs, self.options.names());
        outputs
    }

    fn current(&self) -> Option<CurrentInput> {
        Some(CurrentInput {
            spec: InputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(1))
                .describe("The option index the graph selects (rounded): a change selects it"),
            fps: self.fps,
        })
    }

    /// The first option.
    fn initial(&self) -> usize {
        0
    }

    fn command(&self, _state: &usize, payload: &[u8]) -> Result<Commanded<usize>, String> {
        select_payload(payload, self.options.labels()).map(Commanded::exact)
    }

    /// An option no longer among them becomes the first one.
    fn decode(&self, payload: &[u8]) -> Result<usize, String> {
        if std::str::from_utf8(payload).is_err() {
            return Err("a select state is UTF-8 text".into());
        }
        Ok(select_payload(payload, self.options.labels()).unwrap_or(0))
    }

    fn encode(&self, state: &usize) -> Vec<u8> {
        self.options.labels()[*state].clone().into_bytes()
    }

    fn payloads(&self, state: &usize) -> Vec<Payload> {
        let mut payloads = vec![level(*state as f32)];
        let names = self.options.names();
        payloads.extend(selection_flags(names, Some(names[*state].as_str())));
        payloads
    }

    fn state_of_current(&self, value: f32) -> Result<usize, String> {
        select_index(value, self.options.len())
    }
}

/// A select in Home Assistant: outputs `index` and one bool per option (pushed), optional
/// input `current`. The lifecycle is [`ControlledNode`]'s; its initial state is the first
/// option.
pub type HassSelectNode = ControlledNode<Select>;

register_node!(NodeType::new(
    Component::Select.node_type(),
    NodeKind::Transform,
    HassSelectNode::build,
    HassSelectNode::schema
)
.with_aliases(&["HassSelect"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
