//! [`HassEventNode`] (`HassEvent`): bools in the graph whose rising edges Home Assistant sees
//! as events of one entity.

use std::any::Any;

use rasl_graph::mailbox::{queue, Queue};
use rasl_graph::{
    ports::names::{labeled_names_of_block, LabeledName},
    register_node, BaseNodeConfig, ConfigValue, Counter, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeContext, NodeCount, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo,
    PortSpecs, Problems, TickContext, Wiring,
};
use rasl_signal::rose;
use rasl_units::Frequency;
use serde::Deserialize;

use super::discovery::{event_discovery, event_payload};
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig, HassEntity,
};
use super::ports::Choices;
use crate::common::{flag_input, is_true};

/// An event the broker never got: it was unreachable, or its session's queue full.
const DROPPED: &str = "hass_event_dropped";

/// How many edges the publishing task may fall behind by before the pull holds them back
/// (they are then published type by type, never lost).
const QUEUED_EDGES: usize = 256;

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
    #[serde(deserialize_with = "labeled_names_of_block")]
    #[schemars(
        with = "Vec<String>",
        description = "Event type names, as a block, each optionally followed by the label Home Assistant shows: event_types { cue_changed \"Cue changed\"; night; }. Each name is a bool input whose rising edge is that event; each label is the event_type Home Assistant sees"
    )]
    pub event_types: Vec<LabeledName>,
    /// Home Assistant's device class.
    #[serde(default)]
    #[schemars(description = "button, doorbell or motion: Home Assistant's event device class")]
    pub device_class: Option<EventDeviceClass>,
    /// How often it reads its inputs.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its inputs (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// `HassEvent`'s own settings, checked.
#[derive(Debug, Clone)]
pub struct EventSettings {
    /// The event types: each name an input, each label what Home Assistant sees.
    pub event_types: Choices,
    /// Home Assistant's device class.
    pub device_class: Option<EventDeviceClass>,
    /// How often it reads its inputs.
    pub fps: Frequency,
}

/// An event entity in Home Assistant (MQTT discovery) with one event type per name in
/// `event_types`, each a bool input (1 element; a matrix counts as true when any value is
/// not 0), and each shown in Home Assistant by its label (the name when it has none).
///
/// `fps` times a second it reads its inputs; each input that was false at the pull before
/// and is true now fires its event: `{"event_type": "<label>"}` on the state topic, not
/// retained (Home Assistant discards a replayed retained event). It sees only what its pulls
/// see: a pulse that rises and falls between two pulls is missed, and an input's first frame
/// never fires. Events fired while the broker is unreachable are dropped.
///
/// Events are published in the order the pulls saw them; edges one pull sees together have
/// no order of their own and are published in input order. The pull hands each edge to the
/// node's publishing task through a queue ([`QUEUED_EDGES`] long); if the task falls that far
/// behind, the pull holds further edges back as counts and hands them on, type by type in
/// input order, once there is room, so no edge is lost.
pub struct HassEventNode {
    base: NodeBase,
    entity: HassEntity,
    event_types: Choices,
    fps: Frequency,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Each input's value at the last pull that read it.
    last: Vec<Option<bool>>,
    /// Each type's edges held back while the queue was full.
    held: Vec<u64>,
    /// Where `pull` puts each edge (the type's index), while started.
    edges: Option<Queue<u16>>,
    /// Edges seen, and the events of them handed to the session.
    offered: Counter,
    sent: Counter,
    problems: Problems,
}

impl HassEventNode {
    /// A node from its settings (as [`HassEventNode::parse`] gives them).
    pub fn new((base, config, own): (BaseNodeConfig, EntityConfig, EventSettings)) -> Self {
        let discovery = event_discovery(
            &config.identity,
            own.event_types.labels(),
            own.device_class.map(EventDeviceClass::as_str),
        );
        let mut inputs = PortSpecs::empty();
        for name in own.event_types.names() {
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
            held: vec![0; n],
            edges: None,
            offered: Counter::default(),
            sent: Counter::default(),
            problems: Problems::new(&[DROPPED]),
        }
    }

    /// Parse and check the settings: at least one event type, each a port name, none twice,
    /// no two showing the same label ([`Choices::new`]).
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, EventSettings), NodeConfigError> {
        let (base, config, own): (BaseNodeConfig, EntityConfig, HassEventConfig) =
            parse_entity_node(Component::Event, value)?;
        let event_types = Choices::new("event_types", "event type", own.event_types, &[], true)?;
        if event_types.len() > usize::from(u16::MAX) {
            return Err(crate::common::value_error(
                "event_types",
                "name at most 65535 event types",
            ));
        }
        Ok((
            base,
            config,
            EventSettings {
                event_types,
                device_class: own.device_class,
                fps: own.fps,
            },
        ))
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
    /// the edges `pull` queues, in order.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.entity.open(ctx, std::sync::Arc::new(|_| {})).await?;
        let Some(publisher) = self.entity.publisher().cloned() else {
            return Err(NodeError::new("the entity closed while opening"));
        };
        let n = self.event_types.len();
        self.last = vec![None; n];
        self.held = vec![0; n];
        let (edges, mut reader) = queue(QUEUED_EDGES, ctx.bell());
        self.edges = Some(edges);
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.sent);
        self.problems.report(ctx);
        let (sent, problems) = (self.sent.clone(), self.problems.clone());
        let messages: Vec<Vec<u8>> = self
            .event_types
            .labels()
            .iter()
            .map(|t| event_payload(t))
            .collect();
        ctx.start_background(async move {
            while let Some(i) = reader.next().await {
                if publisher.publish_event(&messages[usize::from(i)]) {
                    sent.inc();
                } else {
                    problems.count(DROPPED);
                }
            }
        });
        Ok(())
    }

    /// Hand on the edges held back (type by type), then read every input and hand on each
    /// rising edge, in input order; an edge that finds the queue full is held back. Never
    /// waits, locks or allocates.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(edges) = &mut self.edges else {
            return Ok(());
        };
        let mut holding = false;
        for (i, held) in self.held.iter_mut().enumerate() {
            while *held > 0 && edges.put(i as u16).is_ok() {
                *held -= 1;
            }
            holding |= *held > 0;
        }
        for (i, name) in self.event_types.names().iter().enumerate() {
            let Some(frame) = io.read(name)? else {
                continue;
            };
            let Some(matrix) = frame.payload().as_matrix() else {
                continue;
            };
            let now = is_true(matrix.data());
            if rose(self.last[i], now) {
                self.offered.inc();
                // Behind edges held back, an edge waits too, so none overtakes them
                if holding || edges.put(i as u16).is_err() {
                    self.held[i] += 1;
                    holding = true;
                }
            }
            self.last[i] = Some(now);
        }
        Ok(())
    }

    /// Close the entity (its share of the session); the runtime cancels the publishing task.
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.edges = None;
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
