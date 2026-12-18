//! [`HassLightNode`] (`HassLight`): a light in Home Assistant whose settings drive the graph.
//! A port of `rasl/devices/homeassistant/light.py` (mcurcio/rasl PR 26).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rasl_graph::ports::names::{is_port_name, names_of_block};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, Fps, InputPortSpec, Node, NodeBase,
    NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortSpecs, Pusher,
};
use rasl_signal::{Frame, MatrixPayload, Metadata, Payload, Tags, BOOL, MATRIX};
use serde::Deserialize;

use super::discovery::light_discovery;
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig, HassEntity,
    StatePublisher,
};
use super::light_state::{apply_light_command, decode_light_state, encode_light_state, LightState};
use crate::common::value_error;
use crate::mqtt::{MessageHandler, MqttMessage};

/// Output names an effect may not take.
pub const RESERVED_PORTS: [&str; 2] = ["on", "brightness"];

/// `HassLight`'s own settings, beside the base and entity settings ([`parse_entity_node`]). The schema's descriptions are Python's.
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

impl HassLightConfig {
    /// Refuse an effect that is not a port name, is named `on` or `brightness`, or is named
    /// twice.
    fn check(&self) -> Result<(), NodeConfigError> {
        for (i, effect) in self.effects.iter().enumerate() {
            if !is_port_name(effect) {
                return Err(value_error(
                    "effects",
                    format!("effect '{effect}' is not a port name (a letter or _, then letters, digits and _)"),
                ));
            }
            if RESERVED_PORTS.contains(&effect.as_str()) {
                return Err(value_error(
                    "effects",
                    format!("effect '{effect}' is taken by an output; name it otherwise"),
                ));
            }
            if self.effects[..i].contains(effect) {
                return Err(value_error(
                    "effects",
                    format!("effect '{effect}' is named twice"),
                ));
            }
        }
        Ok(())
    }
}

/// Where the outputs go, and what each frame carries besides its payload.
struct Outputs {
    on: Option<Pusher>,
    brightness: Option<Pusher>,
    effects: Vec<Option<Pusher>>,
    topic: Arc<str>,
    metadata: Arc<Metadata>,
    clock: NodeContext,
}

/// The light as its callbacks share it: the state, whether it is the node's own yet, and
/// where it is written.
struct Core {
    id: String,
    effects: Vec<String>,
    /// The state, and whether it is the node's own (restored or commanded); until then it
    /// publishes none.
    state: Mutex<(LightState, bool)>,
    outputs: Outputs,
    /// Cleared at stop: a callback still in flight writes and publishes nothing more.
    active: AtomicBool,
    span: tracing::Span,
}

fn flag(value: bool) -> Payload {
    MatrixPayload::of_type(
        &BOOL,
        Array2::from_elem((1, 1), if value { 1.0 } else { 0.0 }),
        Tags::default(),
    )
    .expect("a bool is a matrix")
    .into()
}

impl Core {
    /// Write `state` to every output, as one batch (published together at the next tick
    /// start).
    fn write(&self, state: &LightState) {
        let o = &self.outputs;
        let now = o.clock.now();
        let frame = |payload: Payload| {
            Frame::with_all(Arc::clone(&o.topic), now, payload, Arc::clone(&o.metadata))
        };
        let mut batch: Vec<(Pusher, Frame)> = Vec::with_capacity(2 + self.effects.len());
        if let Some(p) = &o.on {
            batch.push((p.clone(), frame(flag(state.on))));
        }
        if let Some(p) = &o.brightness {
            let level = Array2::from_elem((1, 1), state.level() as f32);
            batch.push((p.clone(), frame(MatrixPayload::new(level).into())));
        }
        for (effect, pusher) in self.effects.iter().zip(&o.effects) {
            if let Some(p) = pusher {
                let selected = state.effect.as_deref() == Some(effect.as_str());
                batch.push((p.clone(), frame(flag(selected))));
            }
        }
        if let Err(refused) = Pusher::push_all(batch) {
            // No room for a batch: each frame on its own, which never refuses
            for (pusher, frame) in refused.frames {
                pusher.push(frame);
            }
        }
    }

    /// Publish the state, once it is the node's own.
    fn publish_own(&self, publisher: &StatePublisher) {
        let message = {
            let guard = self.state.lock().expect("light state");
            let (state, settled) = &*guard;
            settled.then(|| encode_light_state(state))
        };
        if let Some(message) = message {
            publisher.publish_state(&message);
        }
    }

    /// Apply Home Assistant's command, write the outputs and echo the state.
    fn on_command(&self, message: &MqttMessage, publisher: &StatePublisher) {
        if !self.active.load(Ordering::SeqCst) {
            return;
        }
        let mut guard = self.state.lock().expect("light state");
        match apply_light_command(&guard.0, &message.payload, &self.effects) {
            Ok(state) => {
                self.write(&state);
                *guard = (state, true);
            }
            Err(e) => {
                tracing::warn!(parent: &self.span, event = "hass_light_command_refused",
                    error = %e, entity = %self.id);
                return;
            }
        }
        drop(guard);
        self.publish_own(publisher);
    }

    /// Take the first retained state message, before any command, as the state to restore;
    /// ignore every other one (the node's own echoes).
    fn on_state(&self, message: &MqttMessage, publisher: &StatePublisher) {
        if self.active.load(Ordering::SeqCst) && message.retained {
            self.restore(&message.payload, "broker", publisher);
        }
    }

    /// Take `retained` (a state message, from `source`) as the light's state, write it to the
    /// outputs and publish it, unless the state is already the node's own or the message
    /// cannot be read. Returns whether it was taken.
    fn restore(&self, retained: &[u8], source: &str, publisher: &StatePublisher) -> bool {
        let mut guard = self.state.lock().expect("light state");
        if guard.1 {
            return false;
        }
        match decode_light_state(retained, &self.effects) {
            Ok(state) => {
                tracing::info!(parent: &self.span, event = "hass_light_restored", source,
                    on = state.on, brightness = state.brightness, effect = ?state.effect);
                self.write(&state);
                *guard = (state, true);
            }
            Err(e) => {
                tracing::warn!(parent: &self.span, event = "hass_light_restore_refused",
                    source, error = %e, entity = %self.id);
                return false;
            }
        }
        drop(guard);
        // What was restored may differ from what was retained (an effect since removed)
        self.publish_own(publisher);
        true
    }
}

/// A light in Home Assistant (MQTT discovery, JSON schema) with on/off, brightness and one
/// effect per name in `effects`. What Home Assistant sets comes out as outputs, all pushed
/// (written as commands arrive, published at the start of the next tick):
///
/// - `on`: bool, 1 element. Whether the light is on.
/// - `brightness`: matrix, 1 element, 1 column. The output level, 0 to 1: the level set
///   while on, 0 while off, so multiplying a look by it blacks the look out when the light
///   is off.
/// - one output per effect, named as the effect: bool, 1 element, true for the effect
///   selected and false for the others, whether the light is on or off. Each can drive a
///   `Crossfade` selector or mask a `Math`.
///
/// It echoes every change back to Home Assistant on its state topic, retained. At start it
/// takes its last setting as its state: after a live reload, the state the node it replaces
/// last published, which the shared session remembers ([`StatePublisher::last_state`]);
/// after a restart of rasl, the first retained state message the broker sends, if one
/// arrives before any command, with the initial state (on, full, first effect) on the
/// outputs until then. After that its own state is the truth, republished on every
/// reconnect. It publishes no state of its own until it has restored one or taken a command,
/// so a first run never overwrites a retained setting. A broker outage leaves the outputs as
/// they are.
pub struct HassLightNode {
    base: NodeBase,
    entity: HassEntity,
    effects: Vec<String>,
    outputs: PortSpecs<OutputPortSpec>,
    inputs: PortSpecs<InputPortSpec>,
    core: Option<Arc<Core>>,
}

impl HassLightNode {
    /// A node from its settings (as [`parse_entity_node`] gives them, checked).
    pub fn new((base, config, own): (BaseNodeConfig, EntityConfig, HassLightConfig)) -> Self {
        let discovery = light_discovery(&config.identity, &own.effects);
        let mut outputs = PortSpecs::new([
            (
                "on",
                OutputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .pushed()
                    .describe("Whether the light is on"),
            ),
            (
                "brightness",
                OutputPortSpec::new(&MATRIX)
                    .count(CountSpec::Fixed(1))
                    .components(1)
                    .pushed()
                    .describe("The level, 0 to 1; 0 while off"),
            ),
        ]);
        for effect in &own.effects {
            outputs.push(
                effect.clone(),
                OutputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .pushed()
                    .describe(format!("Whether '{effect}' is selected")),
            );
        }
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, &discovery),
            effects: own.effects,
            outputs,
            inputs: PortSpecs::empty(),
            core: None,
        }
    }

    /// Parse and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, HassLightConfig), NodeConfigError> {
        let parsed: (BaseNodeConfig, EntityConfig, HassLightConfig) =
            parse_entity_node(Component::Light, value)?;
        parsed.2.check()?;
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
        entity_node_schema::<HassLightConfig>()
    }

    /// Open the entity, take the state to start from (the session's memory of it, else the
    /// initial state), write it, then subscribe to the command and state topics.
    async fn open(&mut self, ctx: &NodeContext, core: &Arc<Core>) -> Result<(), NodeError> {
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
            core.write(&LightState::initial(&self.effects));
        }
        let topics = self.entity.config().identity.topics.clone();
        let command = topics
            .command
            .ok_or_else(|| NodeError::new("a light's identity has a command topic"))?;
        let (c, p) = (Arc::clone(core), publisher.clone());
        let on_command: MessageHandler = Arc::new(move |m| c.on_command(m, &p));
        self.entity.subscribe(&command, on_command)?;
        let (c, p) = (Arc::clone(core), publisher);
        let on_state: MessageHandler = Arc::new(move |m| c.on_state(m, &p));
        self.entity.subscribe(&topics.state, on_state)
    }
}

#[async_trait::async_trait]
impl Node for HassLightNode {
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

    /// A pure push source: every output is pushed.
    fn has_pull(&self) -> bool {
        false
    }

    /// External: Home Assistant sets it.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity, write the state it starts from to the outputs (restored from the
    /// session after a live reload, else the initial state) and subscribe to the command and
    /// state topics, without waiting for the broker. A start that fails partway gives back
    /// what it took.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        let id = self.base.id().to_string();
        let initial = LightState::initial(&self.effects);
        let core = Arc::new(Core {
            outputs: Outputs {
                on: ctx.pusher("on"),
                brightness: ctx.pusher("brightness"),
                effects: self.effects.iter().map(|e| ctx.pusher(e)).collect(),
                topic: format!("homeassistant.light.{id}").into(),
                metadata: Arc::new(self.base.metadata().clone()),
                clock: ctx.clone(),
            },
            id,
            effects: self.effects.clone(),
            state: Mutex::new((initial, false)),
            active: AtomicBool::new(true),
            span: ctx.span.clone(),
        });
        self.core = Some(Arc::clone(&core));
        if let Err(e) = self.open(ctx, &core).await {
            self.stop(ctx).await?;
            return Err(e);
        }
        Ok(())
    }

    /// Close the entity (its subscriptions and its share of the session).
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        if let Some(core) = self.core.take() {
            core.active.store(false, Ordering::SeqCst);
        }
        self.entity.close().await;
        Ok(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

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
