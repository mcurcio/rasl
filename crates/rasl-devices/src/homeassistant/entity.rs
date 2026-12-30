//! One Home Assistant entity on MQTT: its settings, its topics, and its link to the broker.
//! A port of `rasl/devices/homeassistant/entity.py` (mcurcio/rasl PR 26).
//!
//! Every rasl entity follows one topic layout (`<client_id>` is rasl's, `MQTT_CLIENT_ID`;
//! `<object_id>` the node's, by default its id):
//!
//! - `<discovery_prefix>/<component>/<client_id>/<object_id>/config`: the discovery config,
//!   retained, published on every connect
//! - `<client_id>/<object_id>/state`: the entity's state, retained (an event's, not retained;
//!   a button and a scene have none)
//! - `<client_id>/<object_id>/set`: commands from Home Assistant (the components that take
//!   them, [`Component::takes_commands`])
//! - `<client_id>/status`: `online` / `offline`, the session's
//!   ([`BrokerConfig::status_topic`]), shared by every entity on it as the availability topic
//!
//! Home Assistant groups a rasl's entities under one device named after its client id; an
//! entity's `unique_id` there is `<client_id>_<object_id>`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rasl_graph::node::config::{node_config_schema, parse_config, parse_node_config};
use rasl_graph::{
    get_node_type, BaseNodeConfig, ConfigValue, NodeConfigError, NodeContext, NodeError, PlanView,
    PlanWarning, Problems,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::mqtt::settings::{is_topic_segment, TOPIC_SEGMENT_PATTERN};
use crate::mqtt::{
    acquire_session, cleartext_password_warning, BrokerConfig, MessageHandler, MqttSession,
    PublishOutcome, SessionLease, Subscription,
};

/// What one of rasl's MQTT nodes is, one per node type: a Home Assistant MQTT platform rasl
/// publishes (discovered by Home Assistant), or a plain exchange of values on the same topic
/// layout that Home Assistant does not discover ([`Component::discovered`]: `MqttIn`,
/// `MqttOut`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Component {
    /// `HassLight`.
    Light,
    /// `HassBinarySensor`.
    BinarySensor,
    /// `HassButton`.
    Button,
    /// `HassScene`.
    Scene,
    /// `HassSwitch`.
    Switch,
    /// `HassSelect`.
    Select,
    /// `HassNumber`.
    Number,
    /// `HassSensor`.
    Sensor,
    /// `HassEvent`.
    Event,
    /// `MqttIn`: values Home Assistant (or any client) sets; no discovery.
    MqttIn,
    /// `MqttOut`: values the graph publishes; no discovery.
    MqttOut,
}

impl Component {
    /// Every component.
    pub const ALL: [Component; 11] = [
        Component::Light,
        Component::BinarySensor,
        Component::Button,
        Component::Scene,
        Component::Switch,
        Component::Select,
        Component::Number,
        Component::Sensor,
        Component::Event,
        Component::MqttIn,
        Component::MqttOut,
    ];

    /// The platform's name in topics and discovery (`light`, `binary_sensor`, ...;
    /// `mqtt_in` and `mqtt_out` for the undiscovered ones).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::BinarySensor => "binary_sensor",
            Self::Button => "button",
            Self::Scene => "scene",
            Self::Switch => "switch",
            Self::Select => "select",
            Self::Number => "number",
            Self::Sensor => "sensor",
            Self::Event => "event",
            Self::MqttIn => "mqtt_in",
            Self::MqttOut => "mqtt_out",
        }
    }

    /// The node type that is this component (its registered name).
    pub const fn node_type(self) -> &'static str {
        match self {
            Self::Light => "HassLightNode",
            Self::BinarySensor => "HassBinarySensorNode",
            Self::Button => "HassButtonNode",
            Self::Scene => "HassSceneNode",
            Self::Switch => "HassSwitchNode",
            Self::Select => "HassSelectNode",
            Self::Number => "HassNumberNode",
            Self::Sensor => "HassSensorNode",
            Self::Event => "HassEventNode",
            Self::MqttIn => "MqttInNode",
            Self::MqttOut => "MqttOutNode",
        }
    }

    /// Whether Home Assistant discovers it: it has a discovery topic and config, and takes the
    /// entity settings ([`EntitySettings`]). False for `MqttIn` and `MqttOut`, which take only
    /// `object_id` ([`TopicSettings`]).
    pub const fn discovered(self) -> bool {
        !matches!(self, Self::MqttIn | Self::MqttOut)
    }

    /// The topic label of the frames a node of this kind writes:
    /// `homeassistant.<component>.<node id>`, or `mqtt.<component>.<node id>` for one Home
    /// Assistant does not discover.
    pub fn frame_topic(self, node_id: &str) -> String {
        let family = if self.discovered() {
            "homeassistant"
        } else {
            "mqtt"
        };
        format!("{family}.{}.{node_id}", self.as_str())
    }

    /// Whether Home Assistant sends this component commands (it has a command topic).
    pub const fn takes_commands(self) -> bool {
        matches!(
            self,
            Self::Light
                | Self::Button
                | Self::Scene
                | Self::Switch
                | Self::Select
                | Self::Number
                | Self::MqttIn
        )
    }

    /// Whether its discovery config names a state topic: every component but the button and
    /// the scene, which Home Assistant gives no state.
    pub const fn has_state_topic(self) -> bool {
        !matches!(self, Self::Button | Self::Scene)
    }

    /// Whether Home Assistant refuses `entity_category: config` for it (sensors may only be
    /// `diagnostic`).
    pub const fn diagnostic_only(self) -> bool {
        matches!(self, Self::BinarySensor | Self::Sensor)
    }

    /// The component a registered node type name (or alias) is, if any.
    pub fn of_node_type(name: &str) -> Option<Self> {
        let name = get_node_type(name).map_or(name, |t| t.name);
        Self::ALL.into_iter().find(|c| c.node_type() == name)
    }
}

/// Where Home Assistant files an entity besides its main controls (`entity_category`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EntityCategory {
    /// A setting of the device.
    Config,
    /// Information about the device.
    Diagnostic,
}

impl EntityCategory {
    /// Its name in discovery.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Diagnostic => "diagnostic",
        }
    }
}

/// How Home Assistant shows an entity, the same for every component: the discovery keys
/// `icon`, `entity_category` and `enabled_by_default`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityOptions {
    /// Its icon (`mdi:<name>`); `None` is the component's own.
    pub icon: Option<String>,
    /// Its category; `None` puts it among the device's controls or sensors.
    pub entity_category: Option<EntityCategory>,
    /// False adds it disabled.
    pub enabled_by_default: bool,
}

fn default_discovery_prefix() -> String {
    "homeassistant".into()
}

fn default_true() -> bool {
    true
}

/// What an icon setting may be: Home Assistant's `<set>:<name>` (`mdi:television`).
const ICON_PATTERN: &str = "^[a-z0-9_-]+:[a-z0-9_-]+$";

/// Whether `s` matches [`ICON_PATTERN`].
fn is_icon(s: &str) -> bool {
    let word = |w: &str| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    };
    s.split_once(':')
        .is_some_and(|(set, name)| word(set) && word(name))
}

/// The entity's own settings (Python's `HassEntitySettings` less `MqttBrokerSettings`: the
/// broker is rasl's, from its environment). The schema's descriptions are Python's.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntitySettings {
    /// Home Assistant's MQTT discovery prefix.
    #[serde(default = "default_discovery_prefix")]
    #[schemars(
        regex(pattern = r"^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$"),
        description = "Home Assistant's MQTT discovery prefix"
    )]
    pub discovery_prefix: String,
    /// The entity's topic level and id within this rasl; `None` is the node id.
    #[serde(default)]
    #[schemars(
        regex(pattern = "^[A-Za-z0-9_-]+$"),
        description = "The entity's topic level and id within this rasl; unset is the node id"
    )]
    pub object_id: Option<String>,
    /// The name Home Assistant shows; `None` is the node id.
    #[serde(default)]
    #[schemars(
        length(min = 1),
        description = "The name Home Assistant shows; unset is the node id"
    )]
    pub name: Option<String>,
    /// The icon Home Assistant shows; `None` is the component's own.
    #[serde(default)]
    #[schemars(
        regex(pattern = "^[a-z0-9_-]+:[a-z0-9_-]+$"),
        description = "The icon Home Assistant shows (e.g. 'mdi:television'); unset is the entity type's own"
    )]
    pub icon: Option<String>,
    /// Where Home Assistant files the entity; `None` is among the device's main entities.
    #[serde(default)]
    #[schemars(
        description = "config or diagnostic: where Home Assistant files the entity; unset is among the device's main entities. Sensors may only be diagnostic"
    )]
    pub entity_category: Option<EntityCategory>,
    /// False adds the entity to Home Assistant disabled.
    #[serde(default = "default_true")]
    #[schemars(description = "false adds the entity to Home Assistant disabled")]
    pub enabled_by_default: bool,
}

/// The only setting of a node Home Assistant does not discover (`MqttIn`, `MqttOut`): its
/// topic level. The schema's description is [`EntitySettings::object_id`]'s.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TopicSettings {
    /// The node's topic level within this rasl; `None` is the node id.
    #[serde(default)]
    #[schemars(
        regex(pattern = "^[A-Za-z0-9_-]+$"),
        description = "The topic level within this rasl (rasl/<object_id>/state and /set); unset is the node id"
    )]
    pub object_id: Option<String>,
}

impl From<TopicSettings> for EntitySettings {
    /// The entity settings of a node with only a topic level: every other one its default.
    fn from(topic: TopicSettings) -> Self {
        Self {
            discovery_prefix: default_discovery_prefix(),
            object_id: topic.object_id,
            name: None,
            icon: None,
            entity_category: None,
            enabled_by_default: true,
        }
    }
}

/// The topics of one entity (see the module for the layout).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityTopics {
    /// Where its discovery config goes; `None` for a component Home Assistant does not
    /// discover.
    pub discovery: Option<String>,
    /// Where its state goes, retained (an event's, not retained). In the layout for every
    /// entity; named in discovery only when [`Component::has_state_topic`].
    pub state: String,
    /// Where Home Assistant sends commands; `None` for an entity that takes none.
    pub command: Option<String>,
    /// The session's status topic.
    pub availability: String,
}

/// Who an entity is to Home Assistant, and where it lives on the broker.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityIdentity {
    /// Its platform.
    pub component: Component,
    /// rasl's client id; names the device and starts every topic.
    pub client_id: String,
    /// Its id within this rasl.
    pub object_id: String,
    /// The name Home Assistant shows.
    pub name: String,
    /// Its topics.
    pub topics: EntityTopics,
    /// How Home Assistant shows it.
    pub options: EntityOptions,
}

impl EntityIdentity {
    /// `<client_id>_<object_id>`: the entity's id in Home Assistant.
    pub fn unique_id(&self) -> String {
        format!("{}_{}", self.client_id, self.object_id)
    }
}

/// The identity and topics of the entity a node with these settings and `node_id` is.
/// `object_id` and `name` default to `node_id`. A component that takes commands
/// ([`Component::takes_commands`]) gets a command topic.
pub fn entity_identity(
    component: Component,
    broker: &BrokerConfig,
    settings: &EntitySettings,
    node_id: &str,
) -> EntityIdentity {
    let object_id = settings.object_id.clone().unwrap_or_else(|| node_id.into());
    let base = format!("{}/{object_id}", broker.client_id);
    let topics = EntityTopics {
        discovery: component.discovered().then(|| {
            format!(
                "{}/{}/{}/{object_id}/config",
                settings.discovery_prefix,
                component.as_str(),
                broker.client_id
            )
        }),
        state: format!("{base}/state"),
        command: component.takes_commands().then(|| format!("{base}/set")),
        availability: broker.status_topic(),
    };
    EntityIdentity {
        component,
        client_id: broker.client_id.clone(),
        object_id,
        name: settings.name.clone().unwrap_or_else(|| node_id.into()),
        topics,
        options: EntityOptions {
            icon: settings.icon.clone(),
            entity_category: settings.entity_category,
            enabled_by_default: settings.enabled_by_default,
        },
    }
}

/// What a Home Assistant node's settings give: rasl's connection and the node's identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityConfig {
    /// The connection, from rasl's environment ([`BrokerConfig::from_env`]).
    pub broker: BrokerConfig,
    /// The entity.
    pub identity: EntityIdentity,
}

/// The names of `T`'s settings, from its schema.
fn setting_names<T: schemars::JsonSchema>() -> Vec<String> {
    let schema = serde_json::to_value(schemars::schema_for!(T)).expect("a schema is JSON");
    schema["properties"]
        .as_object()
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default()
}

/// Take `T`'s settings out of `map` and read them.
fn take<T: DeserializeOwned + schemars::JsonSchema>(
    map: &mut serde_json::Map<String, ConfigValue>,
) -> Result<T, NodeConfigError> {
    let mut own = serde_json::Map::new();
    for name in setting_names::<T>() {
        if let Some(value) = map.remove(&name) {
            own.insert(name, value);
        }
    }
    parse_config(&ConfigValue::Object(own))
}

/// Read a Home Assistant node's settings: the base settings, the entity's
/// ([`EntitySettings`]; only [`TopicSettings`] for a component Home Assistant does not
/// discover) and the node's own `T` (which refuses any setting neither names),
/// checked; and rasl's broker connection, from its environment ([`BrokerConfig::from_env`]).
///
/// # Errors
/// [`NodeConfigError`] naming the setting; with `object_id` unset, a node id that is not one
/// topic level (a quoted or nested id may hold `/`, which would change the entity's topics);
/// or, on the node, the environment variable that is missing or wrong (`MQTT_HOST` unset).
pub fn parse_entity_node<T: DeserializeOwned>(
    component: Component,
    value: &ConfigValue,
) -> Result<(BaseNodeConfig, EntityConfig, T), NodeConfigError> {
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| NodeConfigError::node("a node's settings are a map"))?;
    let entity: EntitySettings = if component.discovered() {
        take(&mut map)?
    } else {
        take::<TopicSettings>(&mut map)?.into()
    };
    let (base, own): (BaseNodeConfig, T) = parse_node_config(&ConfigValue::Object(map))?;
    let segment = format!("String should match pattern '{TOPIC_SEGMENT_PATTERN}'");
    if entity
        .object_id
        .as_deref()
        .is_some_and(|o| !is_topic_segment(o))
    {
        return Err(NodeConfigError::field("object_id", segment));
    }
    if !is_topic_levels(&entity.discovery_prefix) {
        return Err(NodeConfigError::field(
            "discovery_prefix",
            "String should match pattern '^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$'",
        ));
    }
    if entity.name.as_deref() == Some("") {
        return Err(NodeConfigError::field(
            "name",
            "String should have at least 1 character",
        ));
    }
    if entity.icon.as_deref().is_some_and(|i| !is_icon(i)) {
        return Err(NodeConfigError::field(
            "icon",
            format!("String should match pattern '{ICON_PATTERN}'"),
        ));
    }
    if component.diagnostic_only() && entity.entity_category == Some(EntityCategory::Config) {
        return Err(NodeConfigError::field(
            "entity_category",
            format!(
                "Value error, a {} may only be diagnostic (Home Assistant refuses config)",
                component.as_str()
            ),
        ));
    }
    if entity.object_id.is_none() && !is_topic_segment(&base.id) {
        return Err(NodeConfigError::node(format!(
            "Value error, node id '{}' cannot be a topic level (letters, digits, _ and - only); set object_id",
            base.id
        )));
    }
    let broker = BrokerConfig::from_env().map_err(|e| NodeConfigError::node(e.0))?;
    let identity = entity_identity(component, &broker, &entity, &base.id);
    Ok((base, EntityConfig { broker, identity }, own))
}

/// Whether `s` is topic levels joined by `/` (a discovery prefix, a base topic).
pub(crate) fn is_topic_levels(s: &str) -> bool {
    s.split('/').all(is_topic_segment)
}

/// The JSON Schema of a Home Assistant node type's settings: the base and entity settings
/// (only [`TopicSettings`] for a component Home Assistant does not discover), and `T`'s.
pub fn entity_node_schema<T: schemars::JsonSchema>(component: Component) -> serde_json::Value {
    let mut schema = node_config_schema::<T>();
    let entity = if component.discovered() {
        serde_json::to_value(schemars::schema_for!(EntitySettings))
    } else {
        serde_json::to_value(schemars::schema_for!(TopicSettings))
    }
    .expect("JSON");
    if let (Some(properties), Some(theirs)) = (
        schema["properties"].as_object_mut(),
        entity["properties"].as_object(),
    ) {
        for (name, property) in theirs {
            properties.insert(name.clone(), property.clone());
        }
    }
    schema
}

/// Every load-time warning about Home Assistant nodes, for a node type's plan check.
///
/// - `rasl/mqtt-cleartext-password` ([`cleartext_password_warning`]): rasl's connection
///   sends a password without TLS; warned once, on the plan's first Home Assistant node.
/// - `rasl/ha-object-id`: two entity nodes with one `object_id` share topics, so each
///   overwrites the other's state; every one after the first is warned.
///
/// Every Home Assistant node of the plan is compared, whatever its type; warnings are made
/// only on `node_ids`.
pub fn entity_conflicts(plan: &dyn PlanView, node_ids: &[&str]) -> Vec<PlanWarning> {
    let entities: Vec<(&str, EntityConfig)> = plan
        .node_ids()
        .into_iter()
        .filter_map(|id| {
            let component = Component::of_node_type(plan.node_type(id)?)?;
            let value = plan.node_config(id)?;
            let (_, config, _) =
                parse_entity_node::<serde::de::IgnoredAny>(component, value).ok()?;
            Some((id, config))
        })
        .collect();
    let mut warnings: Vec<PlanWarning> = entities
        .first()
        .filter(|(id, _)| node_ids.contains(id))
        .and_then(|(id, config)| cleartext_password_warning(&config.broker, id))
        .into_iter()
        .collect();
    let mut first: Vec<(&str, &str)> = Vec::new();
    for (node_id, config) in &entities {
        let identity = &config.identity;
        let object_id = identity.object_id.as_str();
        let holder = match first.iter().find(|(o, _)| *o == object_id) {
            Some((_, holder)) => *holder,
            None => {
                first.push((object_id, node_id));
                continue;
            }
        };
        if node_ids.contains(node_id) {
            warnings.push(PlanWarning {
                node_id: (*node_id).to_string(),
                code: "rasl/ha-object-id".into(),
                message: format!(
                    "'{node_id}' and '{holder}' are both entity '{object_id}' of client id '{}', so they overwrite each other's state; give one its own object_id",
                    identity.client_id
                ),
            });
        }
    }
    warnings
}

/// `value` (the setting `setting`) as the whole seconds Home Assistant takes; `None` when
/// unset.
///
/// # Errors
/// [`NodeConfigError`] on `setting` for a duration that is not a whole number of seconds, 1
/// or more.
pub fn whole_seconds(
    setting: &str,
    value: Option<rasl_units::Duration>,
) -> Result<Option<u32>, NodeConfigError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let seconds = value.seconds();
    if seconds < 1.0 || seconds.fract() != 0.0 || seconds > f64::from(u32::MAX) {
        return Err(crate::common::value_error(
            setting,
            format!(
                "{setting} must be a whole number of seconds, 1s or more (Home Assistant counts whole seconds); got {value}"
            ),
        ));
    }
    Ok(Some(seconds as u32))
}

/// Publishes one entity's state on its session: what a node's callbacks are given.
#[derive(Clone)]
pub struct StatePublisher {
    session: Arc<dyn MqttSession>,
    topic: Arc<str>,
}

impl StatePublisher {
    /// Whether the session is connected now.
    pub fn connected(&self) -> bool {
        self.session.connected()
    }

    /// Publish `payload` to the state topic, retained; returns whether it was queued for
    /// the broker. Dropped while disconnected or when the session's queue is full (the
    /// entity's `on_connected` publishes again on the next connect).
    pub fn publish_state(&self, payload: &[u8]) -> bool {
        self.publish(payload, true)
    }

    /// Publish `payload` to the state topic, not retained (an event, which must not replay
    /// to a subscriber that comes later); returns whether it was queued. Dropped while
    /// disconnected or when the session's queue is full, as [`StatePublisher::publish_state`].
    pub fn publish_event(&self, payload: &[u8]) -> bool {
        self.publish(payload, false)
    }

    fn publish(&self, payload: &[u8], retain: bool) -> bool {
        if !self.session.connected() {
            return false;
        }
        // The topic was built from checked settings; a refusal is a bug, logged
        match self.session.publish(&self.topic, payload, retain) {
            Ok(outcome) => outcome == PublishOutcome::Queued,
            Err(e) => {
                tracing::error!(event = "hass_state_refused", topic = %self.topic, error = %e);
                false
            }
        }
    }

    /// The state this rasl last retained on the topic, as the session remembers it
    /// ([`MqttSession::last_retained`]): what the node a live reload replaced last published.
    pub fn last_state(&self) -> Option<Vec<u8>> {
        self.session.last_retained(&self.topic)
    }
}

/// What an open entity holds.
struct Open {
    lease: SessionLease,
    publisher: StatePublisher,
    watch: Subscription,
    subscriptions: Vec<Subscription>,
}

/// A node's link to the broker as one entity: it shares the session, keeps the discovery
/// config published, and publishes and subscribes on the entity's topics. Built in the
/// node's constructor (no I/O); [`HassEntity::open`] in `start`, [`HassEntity::close`] in
/// `stop`.
pub struct HassEntity {
    config: EntityConfig,
    /// Its discovery topic and config (JSON); `None` for one Home Assistant does not discover.
    discovery: Option<(String, Arc<[u8]>)>,
    open: Option<Open>,
    problems: Problems,
}

impl HassEntity {
    /// The entity `config` describes, with its discovery config (sent as JSON), if it has one.
    ///
    /// # Panics
    /// If `discovery` is given for a component Home Assistant does not discover, or not given
    /// for one it does: a programming error.
    pub fn new(config: EntityConfig, discovery: Option<&serde_json::Value>) -> Self {
        let discovery = match (config.identity.topics.discovery.clone(), discovery) {
            (Some(topic), Some(json)) => Some((
                topic,
                serde_json::to_vec(json)
                    .expect("a discovery config is JSON")
                    .into(),
            )),
            (None, None) => None,
            _ => panic!(
                "'{}': a {} {} a discovery config",
                config.identity.object_id,
                config.identity.component.as_str(),
                if config.identity.component.discovered() {
                    "needs"
                } else {
                    "has no"
                }
            ),
        };
        Self {
            config,
            discovery,
            open: None,
            problems: Problems::new(&["hass_entity_offline", "hass_discovery_refused"]),
        }
    }

    /// Its connection and identity.
    pub fn config(&self) -> &EntityConfig {
        &self.config
    }

    /// Whether the session is connected now; false before `open` and after `close`.
    pub fn connected(&self) -> bool {
        self.open.as_ref().is_some_and(|o| o.publisher.connected())
    }

    /// The state publisher, while open.
    pub fn publisher(&self) -> Option<&StatePublisher> {
        self.open.as_ref().map(|o| &o.publisher)
    }

    /// Share the session and watch it, without waiting for the broker.
    ///
    /// On every connect (at once, if the session is already connected) it publishes the
    /// discovery config, retained (when it has one), then calls `on_connected`, where the node publishes its
    /// state. A lost connection is logged (`hass_entity_offline`) and nothing else: the
    /// node keeps running on what it has.
    ///
    /// # Errors
    /// [`NodeError`] if the session cannot be opened: the TLS CA file (`MQTT_TLS_CA`) cannot
    /// be read.
    pub async fn open(
        &mut self,
        ctx: &NodeContext,
        on_connected: Arc<dyn Fn(&StatePublisher) + Send + Sync>,
    ) -> Result<(), NodeError> {
        self.close().await;
        let lease = acquire_session(ctx, &self.config.broker)
            .await
            .map_err(|e| NodeError::new(e.0))?;
        let session = Arc::clone(lease.session());
        let publisher = StatePublisher {
            session: Arc::clone(&session),
            topic: self.config.identity.topics.state.as_str().into(),
        };
        let was_connected = AtomicBool::new(false);
        let listener_publisher = publisher.clone();
        let discovery = self.discovery.clone();
        let unique_id = self.config.identity.unique_id();
        let broker = self.config.broker.describe().to_string();
        let span = ctx.span.clone();
        self.problems.report(ctx);
        let problems = self.problems.clone();
        let watch = session.watch(Arc::new(move |connected| {
            if connected {
                was_connected.store(true, Ordering::SeqCst);
                let session = &listener_publisher.session;
                if let Some((topic, config)) = &discovery {
                    if let Err(e) = session.publish(topic, config, true) {
                        problems.count("hass_discovery_refused");
                        tracing::error!(parent: &span, event = "hass_discovery_refused", error = %e);
                    }
                }
                on_connected(&listener_publisher);
            } else if was_connected.swap(false, Ordering::SeqCst) {
                problems.count("hass_entity_offline");
                tracing::warn!(parent: &span, event = "hass_entity_offline",
                    entity = %unique_id, broker = %broker);
            }
        }));
        self.open = Some(Open {
            lease,
            publisher,
            watch,
            subscriptions: Vec::new(),
        });
        Ok(())
    }

    /// Subscribe `handler` to one of this entity's topics (its state or command topic);
    /// closed by [`HassEntity::close`].
    ///
    /// # Errors
    /// [`NodeError`] if called before `open`, or the topic is not a filter (a bug: the
    /// topics are built from checked settings).
    pub fn subscribe(&mut self, topic: &str, handler: MessageHandler) -> Result<(), NodeError> {
        let unique_id = self.config.identity.unique_id();
        let open = self.open.as_mut().ok_or_else(|| {
            NodeError::new(format!(
                "entity '{unique_id}' subscribed before it was opened"
            ))
        })?;
        let subscription = open
            .lease
            .session()
            .subscribe(topic, handler)
            .map_err(|e| NodeError::new(e.0))?;
        open.subscriptions.push(subscription);
        Ok(())
    }

    /// Close every subscription, stop watching and release the session. Publishes nothing:
    /// the entity stays in Home Assistant, unavailable once no session on this client id is
    /// connected. Closing twice does nothing the second time.
    pub async fn close(&mut self) {
        let Some(open) = self.open.take() else {
            return;
        };
        for subscription in &open.subscriptions {
            subscription.close();
        }
        open.watch.close();
        drop(open.publisher);
        open.lease.release().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker() -> BrokerConfig {
        BrokerConfig::from_vars(|name| (name == "MQTT_HOST").then(|| "mqtt.example.lan".into()))
            .unwrap()
    }

    #[test]
    fn test_topics_follow_the_layout() {
        let settings: EntitySettings = serde_json::from_value(serde_json::json!({})).unwrap();
        let light = entity_identity(Component::Light, &broker(), &settings, "living");
        assert_eq!(
            light.topics.discovery.as_deref(),
            Some("homeassistant/light/rasl/living/config")
        );
        assert_eq!(light.topics.state, "rasl/living/state");
        assert_eq!(light.topics.command.as_deref(), Some("rasl/living/set"));
        assert_eq!(light.topics.availability, "rasl/status");
        assert_eq!(light.unique_id(), "rasl_living");
        assert_eq!(light.name, "living");

        let settings: EntitySettings = serde_json::from_value(serde_json::json!({
            "discovery_prefix": "ha/one", "object_id": "tv-1", "name": "TV"
        }))
        .unwrap();
        let sensor = entity_identity(Component::BinarySensor, &broker(), &settings, "tv");
        assert_eq!(
            sensor.topics.discovery.as_deref(),
            Some("ha/one/binary_sensor/rasl/tv-1/config")
        );
        assert_eq!(sensor.topics.state, "rasl/tv-1/state");
        assert_eq!(sensor.topics.command, None);
        assert_eq!(sensor.name, "TV");
    }

    #[test]
    fn test_a_node_id_that_is_not_a_topic_level_needs_an_object_id() {
        crate::mqtt::settings::tests::test_env();
        for id in ["a/b", "a+b", "a b", "left/light"] {
            let value = serde_json::json!({"id": id});
            let e =
                parse_entity_node::<serde::de::IgnoredAny>(Component::Light, &value).unwrap_err();
            assert!(e.message.contains("set object_id"), "{id}: {e}");
            let value = serde_json::json!({"id": id, "object_id": "ok"});
            assert!(parse_entity_node::<serde::de::IgnoredAny>(Component::Light, &value).is_ok());
        }
    }

    #[test]
    fn test_entity_settings_are_checked() {
        crate::mqtt::settings::tests::test_env();
        for (value, field) in [
            (serde_json::json!({"object_id": "a/b"}), "object_id"),
            (
                serde_json::json!({"discovery_prefix": "a//b"}),
                "discovery_prefix",
            ),
            (
                serde_json::json!({"discovery_prefix": "a/+"}),
                "discovery_prefix",
            ),
            (serde_json::json!({"name": ""}), "name"),
        ] {
            let mut map = value.as_object().unwrap().clone();
            map.insert("id".into(), "n".into());
            let e = parse_entity_node::<serde::de::IgnoredAny>(
                Component::Light,
                &ConfigValue::Object(map),
            )
            .unwrap_err();
            assert_eq!(e.field.as_deref(), Some(field), "{value}: {e}");
        }
    }

    #[test]
    fn test_entity_options_are_checked_and_reach_discovery_only_when_set() {
        crate::mqtt::settings::tests::test_env();
        let value = serde_json::json!({
            "id": "n", "icon": "mdi:television", "entity_category": "config", "enabled_by_default": false
        });
        let (_, config, _) =
            parse_entity_node::<serde::de::IgnoredAny>(Component::Switch, &value).unwrap();
        let discovery = super::super::discovery::switch_discovery(&config.identity, None);
        assert_eq!(discovery["icon"], "mdi:television");
        assert_eq!(discovery["entity_category"], "config");
        assert_eq!(discovery["enabled_by_default"], false);
        let (_, plain, _) = parse_entity_node::<serde::de::IgnoredAny>(
            Component::Switch,
            &serde_json::json!({"id": "n"}),
        )
        .unwrap();
        let discovery = super::super::discovery::switch_discovery(&plain.identity, None);
        for key in ["icon", "entity_category", "enabled_by_default"] {
            assert!(discovery.get(key).is_none(), "{key}");
        }
        // Sensors may only be diagnostic; an icon is <set>:<name>
        for (component, value, field) in [
            (
                Component::Sensor,
                serde_json::json!({"id": "n", "entity_category": "config"}),
                "entity_category",
            ),
            (
                Component::BinarySensor,
                serde_json::json!({"id": "n", "entity_category": "config"}),
                "entity_category",
            ),
            (
                Component::Light,
                serde_json::json!({"id": "n", "icon": "television"}),
                "icon",
            ),
            (
                Component::Light,
                serde_json::json!({"id": "n", "icon": "mdi:TV"}),
                "icon",
            ),
        ] {
            let e = parse_entity_node::<serde::de::IgnoredAny>(component, &value).unwrap_err();
            assert_eq!(e.field.as_deref(), Some(field), "{value}: {e}");
        }
        let diagnostic = serde_json::json!({"id": "n", "entity_category": "diagnostic"});
        assert!(parse_entity_node::<serde::de::IgnoredAny>(Component::Sensor, &diagnostic).is_ok());
    }
}
