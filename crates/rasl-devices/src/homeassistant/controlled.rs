//! [`ControlledNode`]: a Home Assistant entity whose state Home Assistant sets and rasl keeps
//! (a light, a switch, a select, a number). One lifecycle for all of them, the light's:
//! restore before command, echo every change retained, republish on reconnect, keep the state
//! across a live reload. What differs between them is a [`Controlled`] model: its settings,
//! messages, outputs and the optional `current` input that lets the graph set the state.
//! With `current` connected the graph is the source of truth and nothing is restored.

use std::any::Any;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::mailbox::{mailbox, Mailbox};
use rasl_graph::{
    BaseNodeConfig, ConfigValue, Counter, InputPortSpec, Node, NodeBase, NodeConfigError,
    NodeContext, NodeCount, NodeError, OutputPortSpec, PortIo, PortSpecs, Problems, Pusher,
    TickContext, Wiring,
};
use rasl_signal::{Frame, Metadata, Payload};
use rasl_units::Frequency;
use serde::de::DeserializeOwned;

use super::entity::{
    entity_node_schema, parse_entity_node, Component, EntityConfig, EntityIdentity, HassEntity,
    StatePublisher,
};
use crate::mqtt::{MessageHandler, MqttMessage};

/// The name of the input through which the graph sets a controlled entity's state.
pub const CURRENT: &str = "current";

/// What a command did: the new state, and a note to log when the command was adjusted to
/// fit (a number clamped to its range).
#[derive(Debug, Clone, PartialEq)]
pub struct Commanded<S> {
    /// The state after the command.
    pub state: S,
    /// Why the state differs from what the command asked, if it does.
    pub adjusted: Option<String>,
}

impl<S> Commanded<S> {
    /// `state`, exactly as asked.
    pub fn exact(state: S) -> Self {
        Self {
            state,
            adjusted: None,
        }
    }
}

/// The `current` input of a model that has one.
#[derive(Debug, Clone)]
pub struct CurrentInput {
    /// Its spec.
    pub spec: InputPortSpec,
    /// How often the node reads it while it is connected.
    pub fps: Frequency,
}

/// One kind of controlled entity: its settings, its messages and its outputs. Every method
/// is pure; [`ControlledNode`] does the I/O.
pub trait Controlled: Sized + Send + Sync + 'static {
    /// Its own settings, beside the base and entity settings.
    type Settings: DeserializeOwned + schemars::JsonSchema;
    /// What Home Assistant sets.
    type State: Clone + PartialEq + fmt::Debug + Send + 'static;
    /// Its Home Assistant platform.
    const COMPONENT: Component;

    /// Check the settings and build the model.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    fn from_settings(settings: Self::Settings) -> Result<Self, NodeConfigError>;

    /// Adjust the node type's JSON Schema (a default the schema cannot derive).
    fn adjust_schema(schema: &mut serde_json::Value) {
        let _ = schema;
    }

    /// Its discovery config; `None` for a component Home Assistant does not discover
    /// ([`Component::discovered`]).
    fn discovery(&self, identity: &EntityIdentity) -> Option<serde_json::Value>;

    /// Its outputs, every one pushed, in the order [`Controlled::payloads`] fills them.
    fn outputs(&self) -> PortSpecs<OutputPortSpec>;

    /// Its `current` input, if it has one.
    fn current(&self) -> Option<CurrentInput> {
        None
    }

    /// The state before Home Assistant, a retained message or the graph has set one.
    fn initial(&self) -> Self::State;

    /// The state after Home Assistant's command `payload`.
    ///
    /// # Errors
    /// Why the command cannot be read; it changes nothing.
    fn command(
        &self,
        state: &Self::State,
        payload: &[u8],
    ) -> Result<Commanded<Self::State>, String>;

    /// The state a retained state message records, against the settings now.
    ///
    /// # Errors
    /// Why the message cannot be read.
    fn decode(&self, payload: &[u8]) -> Result<Self::State, String>;

    /// The state message for `state`.
    fn encode(&self, state: &Self::State) -> Vec<u8>;

    /// One payload per output, in the order of [`Controlled::outputs`].
    fn payloads(&self, state: &Self::State) -> Vec<Payload>;

    /// The value a `current` frame carries (its first element; a bool input's any-not-0).
    fn read_current(&self, data: &Array2<f32>) -> f32 {
        data.iter().next().copied().unwrap_or(f32::NAN)
    }

    /// The state the `current` value `value` sets.
    ///
    /// # Errors
    /// Why the value cannot be a state (out of range); it changes nothing.
    fn state_of_current(&self, value: f32) -> Result<Self::State, String> {
        Err(format!("{value} cannot set this entity"))
    }
}

/// Where the outputs go, and what each frame carries besides its payload.
struct Outputs {
    pushers: Vec<Option<Pusher>>,
    topic: Arc<str>,
    metadata: Arc<Metadata>,
    clock: NodeContext,
}

/// The entity as its callbacks share it: the state, whether it is the node's own yet, and
/// where it is written.
struct Core<M: Controlled> {
    id: String,
    model: Arc<M>,
    /// The state, and whether it is the node's own (restored, commanded or set by `current`);
    /// until then a retained state may still replace it.
    state: Mutex<(M::State, bool)>,
    outputs: Outputs,
    /// Whether `current` is connected: the graph is the source of truth, and no retained or
    /// remembered state is restored.
    graph_owns: bool,
    /// Set once the node has subscribed to its state topic: from then on a publish follows
    /// the subscription, so the broker hands over any retained state before it takes the
    /// node's own (unless it refuses the subscription: bead rasl-akgt).
    subscribed: AtomicBool,
    /// Cleared at stop: a callback still in flight writes and publishes nothing more.
    active: AtomicBool,
    /// Set once a `current` value is refused, cleared when one is taken: a run of refused
    /// values is logged once.
    current_refused: AtomicBool,
    /// Set once a command is refused, cleared when one is taken: a run of refused commands
    /// is logged once.
    command_refused: AtomicBool,
    span: tracing::Span,
    problems: Problems,
}

impl<M: Controlled> Core<M> {
    /// Write `state` to every output, as one batch (published together at the next tick
    /// start).
    fn write(&self, state: &M::State) {
        let o = &self.outputs;
        let now = o.clock.now();
        let batch: Vec<(Pusher, Frame)> = o
            .pushers
            .iter()
            .zip(self.model.payloads(state))
            .filter_map(|(pusher, payload)| {
                let frame =
                    Frame::with_all(Arc::clone(&o.topic), now, payload, Arc::clone(&o.metadata));
                pusher.clone().map(|p| (p, frame))
            })
            .collect();
        if let Err(refused) = Pusher::push_all(batch) {
            // No room for a batch: each frame on its own, which never refuses
            for (pusher, frame) in refused.frames {
                pusher.push(frame);
            }
        }
    }

    /// Publish the state once the node has subscribed to its state topic: its own, or, for
    /// an entity Home Assistant shows ([`Component::discovered`]), the initial one too, so
    /// Home Assistant never shows unknown while the outputs carry a state. The broker sends a
    /// retained state to the subscription before it takes this publish, so a retained state
    /// still arrives and, while the state is not the node's own, replaces it
    /// ([`Core::restore`]).
    fn publish_own(&self, publisher: &StatePublisher) {
        if !self.subscribed.load(Ordering::SeqCst) {
            return;
        }
        let message = {
            let guard = self.state.lock().expect("entity state");
            let (state, settled) = &*guard;
            (*settled || M::COMPONENT.discovered()).then(|| self.model.encode(state))
        };
        if let Some(message) = message {
            publisher.publish_state(&message);
        }
    }

    /// Make `state` the node's own: write the outputs and publish it, unless it is already
    /// the node's own state.
    fn take(&self, state: M::State, publisher: &StatePublisher) {
        let mut guard = self.state.lock().expect("entity state");
        if guard.1 && guard.0 == state {
            return;
        }
        self.write(&state);
        *guard = (state, true);
        drop(guard);
        self.publish_own(publisher);
    }

    /// Apply Home Assistant's command, write the outputs and echo the state. A refused
    /// command changes nothing, and a run of them is logged once.
    fn on_command(&self, message: &MqttMessage, publisher: &StatePublisher) {
        if !self.active.load(Ordering::SeqCst) {
            return;
        }
        let mut guard = self.state.lock().expect("entity state");
        match self.model.command(&guard.0, &message.payload) {
            Ok(commanded) => {
                self.command_refused.store(false, Ordering::SeqCst);
                if let Some(note) = &commanded.adjusted {
                    self.problems.count("hass_command_adjusted");
                    tracing::warn!(parent: &self.span, event = "hass_command_adjusted",
                        entity = %self.id, note = %note);
                }
                self.write(&commanded.state);
                *guard = (commanded.state, true);
            }
            Err(e) => {
                self.problems.count("hass_command_refused");
                if !self.command_refused.swap(true, Ordering::SeqCst) {
                    tracing::warn!(parent: &self.span, event = "hass_command_refused",
                        error = %e, entity = %self.id);
                }
                return;
            }
        }
        drop(guard);
        self.publish_own(publisher);
    }

    /// Take the first retained state message, before any command or `current` value, as the
    /// state to restore; ignore every other one (the node's own echoes), and every one while
    /// the graph owns the state.
    fn on_state(&self, message: &MqttMessage, publisher: &StatePublisher) {
        if self.active.load(Ordering::SeqCst) && message.retained {
            self.restore(&message.payload, "broker", publisher);
        }
    }

    /// Take `retained` (a state message, from `source`) as the state, write it to the
    /// outputs and publish it, unless the graph owns the state, the state is already the
    /// node's own or the message cannot be read. Returns whether it was taken.
    fn restore(&self, retained: &[u8], source: &str, publisher: &StatePublisher) -> bool {
        if self.graph_owns {
            return false;
        }
        let mut guard = self.state.lock().expect("entity state");
        if guard.1 {
            return false;
        }
        match self.model.decode(retained) {
            Ok(state) => {
                tracing::info!(parent: &self.span, event = "hass_restored", source,
                    entity = %self.id, state = ?state);
                self.write(&state);
                *guard = (state, true);
            }
            Err(e) => {
                self.problems.count("hass_restore_refused");
                tracing::warn!(parent: &self.span, event = "hass_restore_refused",
                    source, error = %e, entity = %self.id);
                return false;
            }
        }
        drop(guard);
        // What was restored may differ from what was retained (an option since removed)
        self.publish_own(publisher);
        true
    }

    /// Take a changed `current` value as the state; a refused one is logged once per run of
    /// refused values. Returns whether it took it.
    fn on_current(&self, value: f32, publisher: &StatePublisher) -> bool {
        if !self.active.load(Ordering::SeqCst) {
            return false;
        }
        match self.model.state_of_current(value) {
            Ok(state) => {
                self.current_refused.store(false, Ordering::SeqCst);
                self.take(state, publisher);
                true
            }
            Err(e) => {
                self.problems.count("hass_current_refused");
                if !self.current_refused.swap(true, Ordering::SeqCst) {
                    tracing::warn!(parent: &self.span, event = "hass_current_refused",
                        error = %e, entity = %self.id);
                }
                false
            }
        }
    }
}

/// What `pull` keeps to hand a changed `current` value to the node's task.
#[derive(Default)]
struct CurrentReader {
    /// Where `pull` puts a changed value, while started.
    changes: Option<Mailbox<f32>>,
    /// The bits of the value last put (bits, so a NaN equals itself).
    last_put: Option<u32>,
    /// Changed values handed to the task, and replaced before it took them.
    offered: Counter,
    skipped: Counter,
}

/// A Home Assistant entity (MQTT discovery) whose state Home Assistant sets, as one of
/// `M`'s outputs, every one pushed (written as commands arrive, published at the start of
/// the next tick).
///
/// It echoes every change back to Home Assistant on its state topic, retained.
///
/// Without `current` connected, at start it takes its last state: after a live reload, the
/// state the node it replaces last published, which the shared session remembers
/// ([`StatePublisher::last_state`]); after a restart of rasl, the first retained state
/// message the broker sends, if one arrives before any command, with `M`'s initial state on
/// the outputs until then. After that its own state is the truth, republished on every
/// reconnect. On every connect an entity Home Assistant shows publishes the state it has,
/// the initial one included, so Home Assistant never shows unknown (one it does not discover,
/// `MqttIn`, publishes none until the state is its own, so a first run never overwrites a
/// retained setting); it subscribes to its state topic first, so the broker sends any
/// retained state before it takes the initial one, and the retained state then replaces it
/// (Home Assistant shows the initial state for that moment). If the broker refuses that
/// subscription, the initial state replaces the retained one (bead rasl-akgt). A broker outage leaves the
/// outputs as they are.
///
/// When `M` has a `current` input and the plan connects it, the graph is the source of
/// truth: the node restores nothing (neither the broker's retained state nor the session's
/// memory across a live reload), and the first `current` value it reads becomes the state,
/// published to Home Assistant. It reads `current` `fps` times a second; each change becomes
/// the state (published, and the outputs follow it), so Home Assistant shows what the graph
/// does. A command from Home Assistant still sets the state, until the graph's next change.
/// The pull only hands a changed value to the node's task through a mailbox; the task sets
/// the state, off the show thread.
pub struct ControlledNode<M: Controlled> {
    base: NodeBase,
    entity: HassEntity,
    model: Arc<M>,
    outputs: PortSpecs<OutputPortSpec>,
    inputs: PortSpecs<InputPortSpec>,
    fps: Option<Frequency>,
    core: Option<Arc<Core<M>>>,
    current: CurrentReader,
}

impl<M: Controlled> ControlledNode<M> {
    /// A node from its settings (as [`ControlledNode::parse`] gives them).
    pub fn new((base, config, model): (BaseNodeConfig, EntityConfig, M)) -> Self {
        let discovery = model.discovery(&config.identity);
        let current = model.current();
        let inputs = match &current {
            Some(input) => PortSpecs::new([(CURRENT, input.spec.clone())]),
            None => PortSpecs::empty(),
        };
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, discovery.as_ref()),
            outputs: model.outputs(),
            inputs,
            fps: current.map(|c| c.fps),
            model: Arc::new(model),
            core: None,
            current: CurrentReader::default(),
        }
    }

    /// Parse and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, M), NodeConfigError> {
        let (base, config, settings): (BaseNodeConfig, EntityConfig, M::Settings) =
            parse_entity_node(M::COMPONENT, value)?;
        Ok((base, config, M::from_settings(settings)?))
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

    /// The node type's JSON Schema.
    pub fn schema() -> serde_json::Value {
        let mut schema = entity_node_schema::<M::Settings>(M::COMPONENT);
        M::adjust_schema(&mut schema);
        schema
    }

    /// Open the entity, take the state to start from (the session's memory of it, else the
    /// initial state), write it, then subscribe to the command and state topics.
    async fn open(
        &mut self,
        ctx: &NodeContext,
        core: &Arc<Core<M>>,
    ) -> Result<StatePublisher, NodeError> {
        let on_connected = Arc::clone(core);
        self.entity
            .open(
                ctx,
                Arc::new(move |publisher: &StatePublisher| on_connected.publish_own(publisher)),
            )
            .await?;
        let publisher = self
            .entity
            .publisher()
            .cloned()
            .ok_or_else(|| NodeError::new("the entity closed while opening"))?;
        let restored = publisher
            .last_state()
            .is_some_and(|last| core.restore(&last, "session", &publisher));
        if !restored {
            core.write(&self.model.initial());
        }
        let topics = self.entity.config().identity.topics.clone();
        let command = topics
            .command
            .ok_or_else(|| NodeError::new("a controlled entity has a command topic"))?;
        let (c, p) = (Arc::clone(core), publisher.clone());
        let on_command: MessageHandler = Arc::new(move |m| c.on_command(m, &p));
        self.entity.subscribe(&command, on_command)?;
        let (c, p) = (Arc::clone(core), publisher.clone());
        let on_state: MessageHandler = Arc::new(move |m| c.on_state(m, &p));
        self.entity.subscribe(&topics.state, on_state)?;
        // Subscribed: a session already connected publishes the state now (behind the
        // subscription); one that connects later does on its connect
        core.subscribed.store(true, Ordering::SeqCst);
        core.publish_own(&publisher);
        Ok(publisher)
    }
}

#[async_trait::async_trait]
impl<M: Controlled> Node for ControlledNode<M> {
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

    /// A pure push source without a `current` input; with one, its pull reads it.
    fn has_pull(&self) -> bool {
        self.fps.is_some()
    }

    /// `fps` while `current` is connected; else none of its own.
    fn pull_rate(&self, wiring: &Wiring) -> Option<f64> {
        self.fps
            .filter(|_| wiring.has_input(CURRENT))
            .map(|f| f.hz())
    }

    /// External: Home Assistant sets it.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity, write the state it starts from to the outputs (restored from the
    /// session after a live reload, unless `current` is connected; else the initial state),
    /// subscribe to the command and state topics, and start the task that takes `current`
    /// values, without waiting for the broker. A start that fails partway gives back what it
    /// took.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let id = self.base.id().to_string();
        let core = Arc::new(Core {
            outputs: Outputs {
                pushers: self.outputs.names().map(|name| ctx.pusher(name)).collect(),
                topic: M::COMPONENT.frame_topic(&id).into(),
                metadata: Arc::new(self.base.metadata().clone()),
                clock: ctx.clone(),
            },
            id,
            model: Arc::clone(&self.model),
            state: Mutex::new((self.model.initial(), false)),
            graph_owns: self.fps.is_some() && ctx.wiring.has_input(CURRENT),
            subscribed: AtomicBool::new(false),
            active: AtomicBool::new(true),
            current_refused: AtomicBool::new(false),
            command_refused: AtomicBool::new(false),
            span: ctx.span.clone(),
            problems: Problems::new(&[
                "hass_command_adjusted",
                "hass_command_refused",
                "hass_restore_refused",
                "hass_current_refused",
            ]),
        });
        core.problems.report(ctx);
        self.core = Some(Arc::clone(&core));
        let publisher = match self.open(ctx, &core).await {
            Ok(publisher) => publisher,
            Err(e) => {
                self.stop(ctx).await?;
                return Err(e);
            }
        };
        if self.fps.is_some() {
            let (changes, mut reader) = mailbox(f32::NAN, ctx.bell());
            self.current = CurrentReader {
                changes: Some(changes),
                last_put: None,
                ..CurrentReader::default()
            };
            let sent = Counter::default();
            if core.graph_owns {
                ctx.report(NodeCount::FramesOffered, &self.current.offered);
                ctx.report(NodeCount::FramesSent, &sent);
                ctx.report(NodeCount::FramesSkipped, &self.current.skipped);
            }
            ctx.start_background(async move {
                loop {
                    let value = *reader.next().await;
                    if core.on_current(value, &publisher) {
                        sent.inc();
                    }
                }
            });
        }
        Ok(())
    }

    /// Read `current` and hand it to the node's task when it changed. Never waits, locks or
    /// allocates.
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if self.fps.is_none() {
            return Ok(());
        }
        let Some(frame) = io.read(CURRENT)? else {
            return Ok(());
        };
        let Some(matrix) = frame.payload().as_matrix() else {
            return Ok(());
        };
        let value = self.model.read_current(matrix.data());
        let bits = Some(value.to_bits());
        if bits != self.current.last_put {
            if let Some(changes) = &mut self.current.changes {
                self.current.offered.inc();
                if changes.put(|slot| *slot = value) {
                    self.current.skipped.inc();
                }
                self.current.last_put = bits;
            }
        }
        Ok(())
    }

    /// Close the entity (its subscriptions and its share of the session); the runtime
    /// cancels the task.
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(core) = self.core.take() {
            core.active.store(false, Ordering::SeqCst);
        }
        self.current.changes = None;
        self.entity.close().await;
        Ok(())
    }

    fn type_name(&self) -> &'static str {
        M::COMPONENT.node_type()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
