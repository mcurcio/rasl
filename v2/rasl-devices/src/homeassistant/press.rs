//! [`PressNode`]: a Home Assistant entity that Home Assistant presses (a button, a scene),
//! coming out of the graph as the count of its presses.
//!
//! - [`PressCount`]: the press count of one entity, a shared resource with one subscription
//!   to the entity's command topic: it outlives the restart of a node that holds it.
//! - [`HassButtonNode`] (`HassButton`): a button; output `pressed`.
//! - [`HassSceneNode`] (`HassScene`): a scene; output `activated`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, InputPortSpec, Lease, Node, NodeBase,
    NodeConfigError, NodeContext, NodeError, NodeKind, NodeType, OutputPortSpec, PortSpecs,
    ResourceError, ResourceKey, Wiring,
};
use rasl_signal::{Frame, RollingCounter, COUNTER};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::discovery::{button_discovery, scene_discovery, PAYLOAD_ON, PAYLOAD_PRESS};
use super::entity::{
    entity_conflicts, entity_node_schema, parse_entity_node, Component, EntityConfig,
    EntityIdentity, HassEntity,
};
use crate::mqtt::{acquire_session, MessageHandler, MqttMessage, SessionLease, Subscription};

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

/// The resource kind of a press count.
pub const PRESS_COUNT_KIND: &str = "homeassistant.press";

/// Told the count when it starts watching, then after every press.
pub type CountWatcher = Box<dyn Fn(RollingCounter) + Send + Sync>;

/// The count and who watches it, under one lock.
struct Counted {
    count: RollingCounter,
    watchers: Vec<(u64, CountWatcher)>,
    next_id: u64,
}

/// The presses of one entity since its count opened: a shared resource per entity (its
/// broker and command topic), held by every node that is that entity, so a node's restart,
/// which takes it up before the old node lets go (make-before-break), keeps the count and
/// its source, and no press is lost or counted twice between the two. It subscribes to the
/// command topic once, whoever holds it; a retained command never counts. It opens at 0 of
/// a new source ([`RollingCounter::start`]) and closes when the last node lets go, so
/// another entity, or the same one after nobody held it, is a new source.
pub struct PressCount {
    counted: Mutex<Counted>,
    session: Mutex<Option<(SessionLease, Subscription)>>,
}

impl PressCount {
    /// The key of the press count of the entity `config` names.
    pub fn key(component: Component, config: &EntityConfig) -> ResourceKey {
        let mut params = vec![
            component.as_str().to_string(),
            config.identity.topics.command.clone().unwrap_or_default(),
        ];
        params.extend(config.broker.key_params());
        ResourceKey {
            kind: PRESS_COUNT_KIND.into(),
            params,
        }
    }

    /// A hold on the press count of the entity `config` names, which counts commands that
    /// are `payload`, opened (on its own share of the session) if nobody holds it.
    ///
    /// # Errors
    /// [`ResourceError`] if the entity has no command topic, or the session cannot be opened.
    pub async fn acquire(
        ctx: &NodeContext,
        component: Component,
        config: &EntityConfig,
        payload: &'static [u8],
    ) -> Result<(Lease, Arc<PressCount>), ResourceError> {
        let key = Self::key(component, config);
        let what = key.to_string();
        let (opener, config) = (ctx.clone(), config.clone());
        let lease = ctx
            .acquire(
                key,
                Box::new(move || {
                    Box::pin(async move {
                        Self::open(&opener, &config, payload)
                            .await
                            .map(|c| c as Arc<dyn Any + Send + Sync>)
                    })
                }),
                Box::new(|shared| {
                    Box::pin(async move {
                        if let Ok(count) = shared.downcast::<PressCount>() {
                            count.close().await;
                        }
                    })
                }),
            )
            .await?;
        match lease.get::<PressCount>() {
            Some(count) => Ok((lease, count)),
            None => {
                lease.release().await;
                Err(ResourceError(format!("{what} holds something else")))
            }
        }
    }

    async fn open(
        ctx: &NodeContext,
        config: &EntityConfig,
        payload: &'static [u8],
    ) -> Result<Arc<PressCount>, ResourceError> {
        let command = config
            .identity
            .topics
            .command
            .clone()
            .ok_or_else(|| ResourceError("a pressable entity has a command topic".into()))?;
        let session = acquire_session(ctx, &config.broker).await?;
        let count = Arc::new(PressCount {
            counted: Mutex::new(Counted {
                count: RollingCounter::start(),
                watchers: Vec::new(),
                next_id: 0,
            }),
            session: Mutex::new(None),
        });
        // The handler holds the count weakly: the resource, not its subscription, keeps it
        let weak = Arc::downgrade(&count);
        let entity = config.identity.unique_id();
        let handler: MessageHandler = Arc::new(move |m| {
            if is_press(m, payload) {
                if let Some(count) = weak.upgrade() {
                    count.press();
                }
            } else if !m.retained {
                tracing::warn!(event = "hass_command_refused", entity = %entity,
                    error = %format!("{:?} is not {:?}", String::from_utf8_lossy(&m.payload),
                        String::from_utf8_lossy(payload)));
            }
        });
        match session.session().subscribe(&command, handler) {
            Ok(subscription) => {
                *count.session.lock().expect("press count session") = Some((session, subscription));
                Ok(count)
            }
            Err(e) => {
                session.release().await;
                Err(ResourceError(e.0))
            }
        }
    }

    /// Count a press and tell every watcher.
    fn press(&self) {
        let mut counted = self.counted.lock().expect("press count");
        counted.count = counted.count.advanced(1);
        let count = counted.count;
        for (_, watcher) in &counted.watchers {
            watcher(count);
        }
    }

    /// The count now.
    pub fn count(&self) -> RollingCounter {
        self.counted.lock().expect("press count").count
    }

    /// Tell `watcher` the count now, then after every press, until [`PressCount::unwatch`]:
    /// under one lock, so no press falls between the two.
    pub fn watch(&self, watcher: CountWatcher) -> u64 {
        let mut counted = self.counted.lock().expect("press count");
        watcher(counted.count);
        let id = counted.next_id;
        counted.next_id += 1;
        counted.watchers.push((id, watcher));
        id
    }

    /// Stop telling the watcher `id`; it is never called again once this returns.
    pub fn unwatch(&self, id: u64) {
        self.counted
            .lock()
            .expect("press count")
            .watchers
            .retain(|(w, _)| *w != id);
    }

    /// Unsubscribe and give back the session: the last holder's release runs it.
    async fn close(&self) {
        let session = self.session.lock().expect("press count session").take();
        if let Some((session, subscription)) = session {
            subscription.close();
            session.release().await;
        }
    }
}

/// What a started node holds of its entity's press count.
struct Held {
    lease: Lease,
    count: Arc<PressCount>,
    watch: Option<u64>,
}

/// An entity in Home Assistant (MQTT discovery) that Home Assistant presses: its one output
/// (counter, pushed) is the entity's press count ([`PressCount`]), from the node's start
/// (0 before any press; after a restart, the count the old node had, of the same source),
/// then after every press. A reader takes its steps with a [`rasl_signal::CountReader`]:
/// every press once, whatever its pull rate, and two readers both see each press, except a
/// press before the reader's first pull after it starts or is rewired. A retained
/// command never presses; one whose payload is not the press payload is ignored and logged.
/// It has no state topic and publishes only its discovery config.
///
/// Home Assistant's presses arrive on the session's task, which pushes the count; the node
/// has no pull.
pub struct PressNode<P: Pressable> {
    base: NodeBase,
    entity: HassEntity,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    held: Option<Held>,
    _model: std::marker::PhantomData<P>,
}

impl<P: Pressable> PressNode<P> {
    /// A node from its settings (as [`PressNode::parse`] gives them).
    pub fn new((base, config, model): (BaseNodeConfig, EntityConfig, P)) -> Self {
        let discovery = model.discovery(&config.identity);
        Self {
            base: NodeBase::new(&base),
            entity: HassEntity::new(config, Some(&discovery)),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                P::OUTPUT,
                OutputPortSpec::new(&COUNTER)
                    .pushed()
                    .describe(P::DESCRIPTION),
            )]),
            held: None,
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

    /// The press count it holds, while started.
    pub fn press_count(&self) -> Option<&Arc<PressCount>> {
        self.held.as_ref().map(|h| &h.count)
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

    /// Stop writing the count and let go of it.
    async fn release(&mut self) {
        if let Some(held) = self.held.take() {
            if let Some(id) = held.watch {
                held.count.unwatch(id);
            }
            drop(held.count);
            held.lease.release().await;
        }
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

    /// A pure push source.
    fn has_pull(&self) -> bool {
        false
    }

    /// External: Home Assistant presses it.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Open the entity, take up its press count and write the count to the output, without
    /// waiting for the broker. A start that fails partway gives back what it took.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.release().await;
        self.entity.open(ctx, Arc::new(|_| {})).await?;
        let (lease, count) =
            match PressCount::acquire(ctx, P::COMPONENT, self.entity.config(), P::PAYLOAD).await {
                Ok(held) => held,
                Err(e) => {
                    self.entity.close().await;
                    return Err(NodeError::new(e.0));
                }
            };
        let watch = ctx.pusher(P::OUTPUT).map(|pusher| {
            let topic: Arc<str> = P::COMPONENT.frame_topic(self.base.id()).into();
            let metadata = Arc::clone(self.base.metadata_arc());
            let clock = ctx.clone();
            count.watch(Box::new(move |counted| {
                pusher.push(Frame::with_all(
                    Arc::clone(&topic),
                    clock.now(),
                    counted,
                    Arc::clone(&metadata),
                ));
            }))
        });
        self.held = Some(Held {
            lease,
            count,
            watch,
        });
        Ok(())
    }

    /// Stop writing the count, let go of it, and close the entity (its share of the
    /// session).
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.release().await;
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
    const DESCRIPTION: &'static str = "The button's press count: it advances once per press";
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
    const DESCRIPTION: &'static str =
        "The scene's activation count: it advances once per activation";
    const PAYLOAD: &'static [u8] = PAYLOAD_ON;

    fn from_settings(_settings: HassSceneConfig) -> Result<Self, NodeConfigError> {
        Ok(Self)
    }

    fn discovery(&self, identity: &EntityIdentity) -> serde_json::Value {
        scene_discovery(identity)
    }
}

/// A button in Home Assistant; `pressed` counts its presses ([`PressNode`]).
pub type HassButtonNode = PressNode<Button>;

/// A scene in Home Assistant; `activated` counts its activations ([`PressNode`]).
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
