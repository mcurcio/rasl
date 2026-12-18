//! [`HassBinarySensorNode`] (`HassBinarySensor`): a bool in the graph, shown in Home Assistant
//! as a binary sensor. A port of `rasl/devices/homeassistant/binary_sensor.py` (mcurcio/rasl
//! PR 26).

use std::any::Any;
use std::sync::{Arc, Mutex};

use rasl_graph::mailbox::{mailbox, Mailbox};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs,
    TickContext, Wiring,
};
use rasl_signal::BOOL;
use rasl_units::Frequency;
use serde::Deserialize;

use super::discovery::{binary_sensor_discovery, binary_state_payload};
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig, HassEntity,
    StatePublisher,
};

fn default_fps() -> Frequency {
    Frequency::from_hz(10.0).expect("10 Hz is a frequency")
}

/// `HassBinarySensor`'s own settings, beside the base and entity settings
/// ([`parse_entity_node`]).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassBinarySensorConfig {
    /// How often it reads its input.
    #[serde(default = "default_fps")]
    #[schemars(description = "How often it reads its input (e.g. '10', '10hz')")]
    pub fps: Frequency,
}

/// The value last read and the value last published, shared by the publishing task and the
/// connection callback.
#[derive(Default)]
struct Values {
    /// The value last read; `None` before the first frame.
    value: Option<bool>,
    /// The value last queued for the broker (a dropped publish does not count).
    published: Option<bool>,
}

impl Values {
    /// Publish the value last read, if there is one (on a connect, and on a change).
    fn publish(&mut self, publisher: &StatePublisher) {
        if let Some(value) = self.value {
            if publisher.publish_state(binary_state_payload(value)) {
                self.published = Some(value);
            }
        }
    }
}

/// A binary sensor in Home Assistant (MQTT discovery) that shows the `state` input.
///
/// `fps` times a second it reads `state` (bool, 1 element; a matrix is taken as true when
/// any value is not 0). When the value differs from the one last published it publishes `ON`
/// or `OFF` to the state topic, retained, at once while connected. On every connect it
/// publishes the discovery config and then the current value. Before its first frame it
/// publishes no state, so Home Assistant shows the sensor as unknown. A broker outage drops
/// what it would publish; the reconnect sends the value then.
///
/// The pull only hands a changed value to the node's publishing task through a mailbox; the
/// task publishes, off the show thread.
pub struct HassBinarySensorNode {
    base: NodeBase,
    entity: HassEntity,
    fps: Frequency,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Where `pull` puts a changed value, while started.
    changes: Option<Mailbox<Option<bool>>>,
    /// The value last put in the mailbox.
    last_put: Option<bool>,
}

impl HassBinarySensorNode {
    /// A node from its settings (as [`parse_entity_node`] gives them).
    pub fn new(
        (base, config, own): (BaseNodeConfig, EntityConfig, HassBinarySensorConfig),
    ) -> Self {
        let discovery = binary_sensor_discovery(&config.identity);
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, &discovery),
            fps: own.fps,
            inputs: PortSpecs::new([(
                "state",
                InputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .describe("The value to show"),
            )]),
            outputs: PortSpecs::empty(),
            changes: None,
            last_put: None,
        }
    }

    /// Parse and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, HassBinarySensorConfig), NodeConfigError> {
        parse_entity_node(Component::BinarySensor, value)
    }

    /// Its connection and identity.
    pub fn entity(&self) -> &EntityConfig {
        self.entity.config()
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(Self::parse(value)?)))
    }

    fn schema() -> serde_json::Value {
        let mut schema = entity_node_schema::<HassBinarySensorConfig>();
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!("10hz");
        }
        schema
    }
}

#[async_trait::async_trait]
impl Node for HassBinarySensorNode {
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
    /// what `pull` reads.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let values = Arc::new(Mutex::new(Values::default()));
        let on_connected = Arc::clone(&values);
        self.entity
            .open(
                ctx,
                Arc::new(move |publisher: &StatePublisher| {
                    on_connected.lock().expect("values").publish(publisher);
                }),
            )
            .await?;
        let Some(publisher) = self.entity.publisher().cloned() else {
            return Err(NodeError::new("the entity closed while opening"));
        };
        let (changes, mut reader) = mailbox(None, ctx.bell());
        self.changes = Some(changes);
        self.last_put = None;
        ctx.start_background(async move {
            loop {
                let value = *reader.next().await;
                let mut values = values.lock().expect("values");
                values.value = value;
                if values.value != values.published && publisher.connected() {
                    values.publish(&publisher);
                }
            }
        });
        Ok(())
    }

    /// Read `state` and hand it to the publishing task when it changed. Never waits, locks
    /// or allocates.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read("state")? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(());
        };
        let value = Some(matrix.data().iter().any(|&v| v != 0.0));
        if value != self.last_put {
            if let Some(changes) = &mut self.changes {
                changes.put(|slot| *slot = value);
                self.last_put = value;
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
    Component::BinarySensor.node_type(),
    NodeKind::Sink,
    HassBinarySensorNode::build,
    HassBinarySensorNode::schema
)
.with_aliases(&["HassBinarySensor"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
