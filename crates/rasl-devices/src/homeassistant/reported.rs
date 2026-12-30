//! [`ReportedNode`]: a value from the graph that Home Assistant shows as an entity's state
//! (a binary sensor, a sensor), or that rasl publishes for any client (`MqttOut`). One
//! lifecycle for all: read the input at `fps`, publish on change, retained (unless the model
//! says otherwise), and again on every connect. What differs is a [`Reported`] model: its
//! input, how a frame becomes a value, and the value's payload.

use std::any::Any;
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::mailbox::{mailbox, Mailbox};
use rasl_graph::{
    BaseNodeConfig, ConfigValue, Counter, InputPortSpec, Node, NodeBase, NodeConfigError,
    NodeContext, NodeCount, NodeError, OutputPortSpec, PortIo, PortSpecs, Problems, TickContext,
    Wiring,
};
use rasl_units::Frequency;
use serde::de::DeserializeOwned;

use super::entity::{
    entity_node_schema, parse_entity_node, Component, EntityConfig, EntityIdentity, HassEntity,
    StatePublisher,
};

/// One kind of reported entity. Every method is pure; [`ReportedNode`] does the I/O.
pub trait Reported: Sized + Send + Sync + 'static {
    /// Its own settings, beside the base and entity settings.
    type Settings: DeserializeOwned + schemars::JsonSchema;
    /// What it reports; two equal values publish once. Read into in place
    /// ([`Reported::read`]), so a value that holds a buffer keeps it.
    type Value: Clone + Default + PartialEq + Send + Sync + 'static;
    /// Its Home Assistant platform.
    const COMPONENT: Component;
    /// Its input's name.
    const INPUT: &'static str;
    /// The default of its `fps` setting, as the schema shows it (`10hz`).
    const DEFAULT_FPS: &'static str;

    /// Check the settings and build the model.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    fn from_settings(settings: Self::Settings) -> Result<Self, NodeConfigError>;

    /// How often it reads its input.
    fn fps(&self) -> Frequency;

    /// Its discovery config; `None` for a component Home Assistant does not discover
    /// ([`Component::discovered`]).
    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value>;

    /// Its input's spec.
    fn input(&self) -> InputPortSpec;

    /// The value a frame of its input carries, written into `into` (which holds the value
    /// read before). Runs in `pull`: no allocation in the steady state (a buffer may grow).
    fn read(&self, data: &Array2<f32>, into: &mut Self::Value);

    /// The state payload of `value`.
    fn payload(&self, value: &Self::Value) -> Vec<u8>;

    /// Whether its state is published retained (the default: yes).
    fn retain(&self) -> bool {
        true
    }
}

/// The value last read and the value last published, shared by the publishing task and the
/// connection callback.
struct Values<V> {
    /// The value last read; `None` before the first frame.
    value: Option<V>,
    /// The value last queued for the broker (a dropped publish does not count).
    published: Option<V>,
    /// Whether `value` still has to be counted as sent: it is, once the broker has it.
    uncounted: bool,
    sent: Counter,
    problems: Problems,
}

/// A value that never reached the broker: it could not be published before the next one came.
const NOT_PUBLISHED: &str = "mqtt_state_not_published";

impl<V: Clone + PartialEq> Values<V> {
    /// Take the value the pull read, and publish it if the broker has another.
    fn take<R: Reported<Value = V>>(
        &mut self,
        value: Option<V>,
        model: &R,
        publisher: &StatePublisher,
    ) {
        if std::mem::replace(&mut self.uncounted, true) {
            self.problems.count(NOT_PUBLISHED);
        }
        self.value = value;
        if self.value == self.published {
            self.count_sent();
        } else if publisher.connected() {
            self.publish(model, publisher);
        }
    }

    fn count_sent(&mut self) {
        if std::mem::take(&mut self.uncounted) {
            self.sent.inc();
        }
    }

    /// Publish the value last read, if there is one (on a connect, and on a change),
    /// retained as the model says.
    fn publish<R: Reported<Value = V>>(&mut self, model: &R, publisher: &StatePublisher) {
        if let Some(value) = &self.value {
            let payload = model.payload(value);
            let queued = if model.retain() {
                publisher.publish_state(&payload)
            } else {
                publisher.publish_event(&payload)
            };
            if queued {
                self.published = Some(value.clone());
                self.count_sent();
            }
        }
    }
}

/// An entity in Home Assistant (MQTT discovery) that shows `R`'s input, or (`MqttOut`) a
/// state topic any client reads.
///
/// `fps` times a second it reads its input. When the value differs from the one last
/// published it publishes it to the state topic, retained unless `R` says not, at once while
/// connected. On every connect it publishes the discovery config (when it has one) and then
/// the current value. Before its first
/// frame it publishes no state, so Home Assistant shows the entity as unknown. A broker
/// outage drops what it would publish; the reconnect sends the value then.
///
/// The pull only hands a changed value to the node's publishing task through a mailbox; the
/// task publishes, off the show thread.
pub struct ReportedNode<R: Reported> {
    base: NodeBase,
    entity: HassEntity,
    model: Arc<R>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Where `pull` puts a changed value, while started.
    changes: Option<Mailbox<Option<R::Value>>>,
    /// The value last put in the mailbox.
    last_put: Option<R::Value>,
    /// Changed values handed to the task, published by it, and replaced before it took them.
    offered: Counter,
    sent: Counter,
    skipped: Counter,
    problems: Problems,
    /// Where `pull` reads a frame's value, kept so its buffer is reused.
    read: R::Value,
}

impl<R: Reported> ReportedNode<R> {
    /// A node from its settings (as [`ReportedNode::parse`] gives them).
    pub fn new((base, config, model): (BaseNodeConfig, EntityConfig, R)) -> Self {
        let discovery = model.discovery(&config.identity);
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, discovery.as_ref()),
            inputs: PortSpecs::new([(R::INPUT, model.input())]),
            outputs: PortSpecs::empty(),
            model: Arc::new(model),
            changes: None,
            last_put: None,
            offered: Counter::default(),
            sent: Counter::default(),
            skipped: Counter::default(),
            problems: Problems::new(&[NOT_PUBLISHED]),
            read: R::Value::default(),
        }
    }

    /// Parse and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, R), NodeConfigError> {
        let (base, config, settings): (BaseNodeConfig, EntityConfig, R::Settings) =
            parse_entity_node(R::COMPONENT, value)?;
        Ok((base, config, R::from_settings(settings)?))
    }

    /// Its connection and identity.
    pub fn entity(&self) -> &EntityConfig {
        self.entity.config()
    }

    /// Build a node from its settings: the node type's build function.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(Self::parse(value)?)))
    }

    /// The node type's JSON Schema, with `fps`'s default.
    pub fn schema() -> serde_json::Value {
        let mut schema = entity_node_schema::<R::Settings>(R::COMPONENT);
        if let Some(fps) = schema.pointer_mut("/properties/fps") {
            fps["default"] = serde_json::json!(R::DEFAULT_FPS);
        }
        schema
    }
}

#[async_trait::async_trait]
impl<R: Reported> Node for ReportedNode<R> {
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
        Some(self.model.fps().hz())
    }

    /// External: it reports to Home Assistant.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity, without waiting for the broker, and start the task that publishes
    /// what `pull` reads.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let values = Arc::new(Mutex::new(Values::<R::Value> {
            value: None,
            published: None,
            uncounted: false,
            sent: self.sent.clone(),
            problems: self.problems.clone(),
        }));
        let (on_connected, model) = (Arc::clone(&values), Arc::clone(&self.model));
        self.entity
            .open(
                ctx,
                Arc::new(move |publisher: &StatePublisher| {
                    on_connected
                        .lock()
                        .expect("values")
                        .publish(&*model, publisher);
                }),
            )
            .await?;
        let Some(publisher) = self.entity.publisher().cloned() else {
            return Err(NodeError::new("the entity closed while opening"));
        };
        let (changes, mut reader) = mailbox(None, ctx.bell());
        self.changes = Some(changes);
        self.last_put = None;
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.sent);
        ctx.report(NodeCount::FramesSkipped, &self.skipped);
        self.problems.report(ctx);
        let model = Arc::clone(&self.model);
        ctx.start_background(async move {
            loop {
                let value = reader.next().await.clone();
                values
                    .lock()
                    .expect("values")
                    .take(value, &*model, &publisher);
            }
        });
        Ok(())
    }

    /// Read the input and hand it to the publishing task when it changed. Never waits or
    /// locks; allocates only while a value's buffer grows (a mailbox slot's first value,
    /// a wider frame).
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let Some(frame) = io.read(R::INPUT)? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(());
        };
        self.model.read(matrix.data(), &mut self.read);
        if self.last_put.as_ref() != Some(&self.read) {
            if let Some(changes) = &mut self.changes {
                let read = &self.read;
                self.offered.inc();
                let replaced = changes.put(|slot| match slot {
                    Some(value) => value.clone_from(read),
                    None => *slot = Some(read.clone()),
                });
                if replaced {
                    self.skipped.inc();
                }
                match &mut self.last_put {
                    Some(last) => last.clone_from(read),
                    None => self.last_put = Some(read.clone()),
                }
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

    fn type_name(&self) -> &'static str {
        R::COMPONENT.node_type()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
