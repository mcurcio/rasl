//! [`PressNode`]: a Home Assistant entity that Home Assistant presses (a button, a scene),
//! coming out of the graph as a bool that is true for one frame per press.
//!
//! - [`HassButtonNode`] (`HassButton`): a button; output `pressed`.
//! - [`HassSceneNode`] (`HassScene`): a scene; output `activated`.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, FrameHeader, InputPortSpec, Node,
    NodeBase, NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo,
    PortSpecs, TickContext, Wiring,
};
use rasl_signal::{Tags, BOOL};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::discovery::{button_discovery, scene_discovery, PAYLOAD_ON, PAYLOAD_PRESS};
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig,
    EntityIdentity, HassEntity,
};
use crate::mqtt::{MessageHandler, MqttMessage};

/// One kind of pressable entity.
pub trait Pressable: Sized + Send + Sync + 'static {
    /// Its own settings, beside the base and entity settings.
    type Settings: DeserializeOwned + schemars::JsonSchema;
    /// Its Home Assistant platform.
    const COMPONENT: Component;
    /// Its output's name.
    const OUTPUT: &'static str;
    /// Its output's description.
    const DESCRIPTION: &'static str;
    /// The command payload that presses it.
    const PAYLOAD: &'static [u8];

    /// Check the settings and build the model.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    fn from_settings(settings: Self::Settings) -> Result<Self, NodeConfigError>;

    /// Its discovery config.
    fn discovery(&self, identity: &EntityIdentity) -> serde_json::Value;
}

/// Whether a command is a press: `message` is `payload`, and was published while subscribed
/// (a retained command, which the broker replays on subscribe, never presses, so a restart
/// never presses).
pub fn is_press(message: &MqttMessage, payload: &[u8]) -> bool {
    !message.retained && message.payload == payload
}

/// An entity in Home Assistant (MQTT discovery) that Home Assistant presses: its one output
/// (bool, 1 element, pulled) is true on the node's first pull after a press and false
/// otherwise, so every press is a rising edge. Several presses before one pull count as one;
/// a press is kept until the node is pulled. A press that arrives while the output is true
/// (pressed again right after a press) waits one pull: that pull writes false and the next
/// writes true, so an edge-triggered reader (a CueStack's `go`) sees each press. A retained
/// command, or one whose payload is not the press payload, is ignored (the latter logged).
/// It has no state topic and publishes only its discovery config.
///
/// Home Assistant's presses arrive on the session's task; the pull only swaps a flag.
pub struct PressNode<P: Pressable> {
    base: NodeBase,
    entity: HassEntity,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    /// Set by a press, cleared by the pull that reports it.
    pending: Arc<AtomicBool>,
    /// The value the last pull wrote.
    wrote: bool,
    header: FrameHeader,
    _model: std::marker::PhantomData<P>,
}

impl<P: Pressable> PressNode<P> {
    /// A node from its settings (as [`PressNode::parse`] gives them).
    pub fn new((base, config, model): (BaseNodeConfig, EntityConfig, P)) -> Self {
        let discovery = model.discovery(&config.identity);
        let node_base = NodeBase::new(&base);
        let header = FrameHeader {
            topic: P::COMPONENT.frame_topic(&base.id).into(),
            timestamp: 0.0,
            payload_type: &BOOL,
            tags: Tags::default(),
            metadata: Arc::clone(node_base.metadata_arc()),
        };
        Self {
            base: node_base,
            entity: HassEntity::new(config, Some(&discovery)),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                P::OUTPUT,
                OutputPortSpec::new(&BOOL)
                    .count(CountSpec::Fixed(1))
                    .components(1)
                    .describe(P::DESCRIPTION),
            )]),
            pending: Arc::new(AtomicBool::new(false)),
            wrote: false,
            header,
            _model: std::marker::PhantomData,
        }
    }

    /// Parse and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn parse(
        value: &ConfigValue,
    ) -> Result<(BaseNodeConfig, EntityConfig, P), NodeConfigError> {
        let (base, config, settings): (BaseNodeConfig, EntityConfig, P::Settings) =
            parse_entity_node(P::COMPONENT, value)?;
        Ok((base, config, P::from_settings(settings)?))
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
        entity_node_schema::<P::Settings>(P::COMPONENT)
    }
}

#[async_trait::async_trait]
impl<P: Pressable> Node for PressNode<P> {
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

    /// External: Home Assistant presses it.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity and subscribe to the command topic, without waiting for the broker.
    /// A press from before this start is forgotten.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.pending = Arc::new(AtomicBool::new(false));
        self.wrote = false;
        self.entity.open(ctx, Arc::new(|_| {})).await?;
        let command = self
            .entity
            .config()
            .identity
            .topics
            .command
            .clone()
            .ok_or_else(|| NodeError::new("a pressable entity has a command topic"))?;
        let (pending, span, id) = (
            Arc::clone(&self.pending),
            ctx.span.clone(),
            self.base.id().to_string(),
        );
        let on_command: MessageHandler = Arc::new(move |m| {
            if is_press(m, P::PAYLOAD) {
                pending.store(true, Ordering::SeqCst);
            } else if !m.retained {
                tracing::warn!(parent: &span, event = "hass_command_refused", entity = %id,
                    error = %format!("{:?} is not {:?}", String::from_utf8_lossy(&m.payload),
                        String::from_utf8_lossy(P::PAYLOAD)));
            }
        });
        if let Err(e) = self.entity.subscribe(&command, on_command) {
            self.entity.close().await;
            return Err(e);
        }
        Ok(())
    }

    /// Write true when a press is pending (and clear it), else false; after a true, a
    /// pending press is left for the next pull and this one writes false, so each press is a
    /// rising edge. Never waits, locks or allocates.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let pressed = !self.wrote && self.pending.swap(false, Ordering::SeqCst);
        self.wrote = pressed;
        io.acquire(P::OUTPUT, 1)?
            .buf
            .fill(if pressed { 1.0 } else { 0.0 });
        self.header.timestamp = tick.wall_time;
        io.commit(P::OUTPUT, &self.header)
    }

    /// Close the entity (its subscription and its share of the session).
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.entity.close().await;
        Ok(())
    }

    fn type_name(&self) -> &'static str {
        P::COMPONENT.node_type()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Home Assistant's button device classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ButtonDeviceClass {
    /// Makes a device show where it is.
    Identify,
    /// Restarts a device.
    Restart,
    /// Updates a device.
    Update,
}

impl ButtonDeviceClass {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Identify => "identify",
            Self::Restart => "restart",
            Self::Update => "update",
        }
    }
}

/// `HassButton`'s own settings, beside the base and entity settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassButtonConfig {
    /// Home Assistant's device class.
    #[serde(default)]
    #[schemars(description = "identify, restart or update: Home Assistant's button device class")]
    pub device_class: Option<ButtonDeviceClass>,
}

/// The button as a pressable entity.
#[derive(Debug, Clone)]
pub struct Button {
    device_class: Option<ButtonDeviceClass>,
}

impl Pressable for Button {
    type Settings = HassButtonConfig;
    const COMPONENT: Component = Component::Button;
    const OUTPUT: &'static str = "pressed";
    const DESCRIPTION: &'static str = "True for one frame when the button is pressed";
    const PAYLOAD: &'static [u8] = PAYLOAD_PRESS;

    fn from_settings(settings: HassButtonConfig) -> Result<Self, NodeConfigError> {
        Ok(Self {
            device_class: settings.device_class,
        })
    }

    fn discovery(&self, identity: &EntityIdentity) -> serde_json::Value {
        button_discovery(identity, self.device_class.map(ButtonDeviceClass::as_str))
    }
}

/// `HassScene`'s own settings, beside the base and entity settings: none.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassSceneConfig {}

/// The scene as a pressable entity.
#[derive(Debug, Clone)]
pub struct Scene;

impl Pressable for Scene {
    type Settings = HassSceneConfig;
    const COMPONENT: Component = Component::Scene;
    const OUTPUT: &'static str = "activated";
    const DESCRIPTION: &'static str = "True for one frame when the scene is activated";
    const PAYLOAD: &'static [u8] = PAYLOAD_ON;

    fn from_settings(_settings: HassSceneConfig) -> Result<Self, NodeConfigError> {
        Ok(Self)
    }

    fn discovery(&self, identity: &EntityIdentity) -> serde_json::Value {
        scene_discovery(identity)
    }
}

/// A button in Home Assistant; `pressed` is true for one frame per press ([`PressNode`]).
pub type HassButtonNode = PressNode<Button>;

/// A scene in Home Assistant; `activated` is true for one frame per activation
/// ([`PressNode`]).
pub type HassSceneNode = PressNode<Scene>;

register_node!(NodeType::new(
    Component::Button.node_type(),
    NodeKind::Source,
    HassButtonNode::build,
    HassButtonNode::schema
)
.with_aliases(&["HassButton"])
.with_plan_warnings(entity_conflicts));

register_node!(NodeType::new(
    Component::Scene.node_type(),
    NodeKind::Source,
    HassSceneNode::build,
    HassSceneNode::schema
)
.with_aliases(&["HassScene"])
.with_plan_warnings(entity_conflicts));

#[cfg(test)]
mod tests;
