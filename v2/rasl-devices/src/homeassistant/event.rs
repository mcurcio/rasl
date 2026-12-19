//! [`HassEventNode`] (`HassEvent`): bools in the graph whose rising edges Home Assistant sees
//! as events of one entity.

use std::any::Any;

use rasl_graph::mailbox::{mailbox, Mailbox};
use rasl_graph::{
    ports::names::names_of_block, register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Node,
    NodeBase, NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo,
    PortSpecs, TickContext, Wiring,
};
use rasl_units::Frequency;
use serde::Deserialize;

use super::discovery::{event_discovery, event_payload};
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig, HassEntity,
};
use super::ports::{check_port_names, flag_input, is_true};

fn default_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

/// Home Assistant's event device classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EventDeviceClass {
    /// A button's presses.
    Button,
    /// A doorbell's rings.
    Doorbell,
    /// Motion seen.
    Motion,
}

impl EventDeviceClass {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Doorbell => "doorbell",
            Self::Motion => "motion",
        }
    }
}

/// `HassEvent`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassEventConfig {
    /// The event types, in the order Home Assistant lists them; each is an input.
    #[serde(deserialize_with = "names_of_block")]
    #[schemars(
        description = "Event type names, as a block: event_types { cue_changed; night; }. Each is a bool input whose rising edge is that event"
    )]
    pub event_types: Vec<String>,
    /// Home Assistant's device class.
    #[serde(default)]
    #[schemars(description = "button, doorbell or motion: Home Assistant's event device class")]
    pub device_class: Option<EventDeviceClass>,
    /// How often it reads its inputs.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its inputs (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// Whether a bool input's reading `now` after `before` is a rising edge: false (or no frame
/// yet) to true. The first frame never is (`before` is `None`), so a start or a live reload
/// never fires an event.
pub fn rose(before: Option<bool>, now: bool) -> bool {
    before == Some(false) && now
}

/// An event entity in Home Assistant (MQTT discovery) with one event type per name in
/// `event_types`, each a bool input (1 element; a matrix counts as true when any value is
/// not 0).
///
/// `fps` times a second it reads its inputs; each input that was false at the pull before
/// and is true now fires its event: `{"event_type": "<name>"}` on the state topic, not
/// retained (Home Assistant discards a replayed retained event). It sees only what its pulls
/// see: a pulse that rises and falls between two pulls is missed, and an input's first frame
/// never fires. Events fired while the broker is unreachable are dropped.
///
/// The pull counts each type's edges and hands the counts to the node's publishing task
/// through a mailbox; the task publishes one message per edge, so no edge is lost however far
/// it falls behind (edges it takes together are published type by type, in input order).
pub struct HassEventNode {
    base: NodeBase,
    entity: HassEntity,
    event_types: Vec<String>,
    fps: Frequency,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Each input's value at the last pull that read it.
    last: Vec<Option<bool>>,
    /// Each type's edges since start.
    counts: Vec<u64>,
    /// Where `pull` puts the counts, while started.
    changes: Option<Mailbox<Vec<u64>>>,
}

impl HassEventNode {
    /// A node from its settings (as [`HassEventNode::parse`] gives them).
    pub fn new((base, config, own): (BaseNodeConfig, EntityConfig, HassEventConfig)) -> Self {
        let discovery = event_discovery(
            &config.identity,
            &own.event_types,
            own.device_class.map(EventDeviceClass::as_str),
        );
        let mut inputs = PortSpecs::empty();
        for name in &own.event_types {
            inputs.push(
                name.clone(),
                flag_input(format!("A rising edge fires '{name}'")),
            );
        }
        let n = own.event_types.len();
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, Some(&discovery)),
            event_types: own.event_types,
            fps: own.fps,
            inputs,
            outputs: PortSpecs::empty(),
            last: vec![None; n],
            counts: vec![0; n],
            changes: None,
        }
    }

    /// Parse and check the settings: at least one event type, each a port name, none twice.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, HassEventConfig), NodeConfigError> {
        let parsed: (BaseNodeConfig, EntityConfig, HassEventConfig) =
            parse_entity_node(Component::Event, value)?;
        check_port_names(
            "event_types",
            "event type",
            &parsed.2.event_types,
            &[],
            true,
        )?;
        Ok(parsed)
    }

    /// Its connection and identity.
    pub fn entity(&self) -> &EntityConfig {
        self.entity.config()
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(Self::parse(value)?)))
    }

    fn schema() -> serde_json::Value {
        let mut schema = entity_node_schema::<HassEventConfig>(Component::Event);
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!("10hz");
        }
        schema
    }
}

#[async_trait::async_trait]
impl Node for HassEventNode {
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }

    fn pull_rate(&self, _wiring: &Wiring) -> Option<f64> {
        Some(self.fps.hz())
    }

    /// External: it reports to Home Assistant.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity, without waiting for the broker, and start the task that publishes
    /// the edges `pull` counts.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.entity.open(ctx, std::sync::Arc::new(|_| {})).await?;
        let Some(publisher) = self.entity.publisher().cloned() else {
            return Err(NodeError::new("the entity closed while opening"));
        };
        let n = self.event_types.len();
        self.last = vec![None; n];
        self.counts = vec![0; n];
        let (changes, mut reader) = mailbox(vec![0u64; n], ctx.bell());
        self.changes = Some(changes);
        let messages: Vec<Vec<u8>> = self.event_types.iter().map(|t| event_payload(t)).collect();
        ctx.start_background(async move {
            let mut published = vec![0u64; n];
            loop {
                let counts = reader.next().await;
                for (i, (&count, done)) in counts.iter().zip(&mut published).enumerate() {
                    for _ in *done..count {
                        publisher.publish_event(&messages[i]);
                    }
                    *done = count;
                }
            }
        });
        Ok(())
    }

    /// Read every input, count its rising edges and hand the counts to the publishing task
    /// when one rose. Never waits, locks or allocates.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let mut fired = false;
        for (i, name) in self.event_types.iter().enumerate() {
            let Some(frame) = io.read(name)? else {
                continue;
            };
            let Some(matrix) = frame.payload().as_matrix() else {
                continue;
            };
            let now = is_true(matrix.data());
            if rose(self.last[i], now) {
                self.counts[i] += 1;
                fired = true;
            }
            self.last[i] = Some(now);
        }
        if fired {
            if let Some(changes) = &mut self.changes {
                let counts = &self.counts;
                changes.put(|slot| slot.copy_from_slice(counts));
            }
        }
        Ok(())
    }

    /// Close the entity (its share of the session); the runtime cancels the publishing task.
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.changes = None;
        self.entity.close().await;
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

register_node!(NodeType::new(
    Component::Event.node_type(),
    NodeKind::Sink,
    HassEventNode::build,
    HassEventNode::schema
)
.with_aliases(&["HassEvent"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
