//! One Home Assistant entity on MQTT: its settings, its topics, and its link to the broker.
//! A port of `rasl/devices/homeassistant/entity.py` (mcurcio/rasl PR 26).
//!
//! Every rasl entity follows one topic layout (`<client_id>` is the broker setting,
//! `<object_id>` the node's, by default its id):
//!
//! - `<discovery_prefix>/<component>/<client_id>/<object_id>/config`: the discovery config,
//!   retained, published on every connect
//! - `<client_id>/<object_id>/state`: the entity's state, retained
//! - `<client_id>/<object_id>/set`: commands from Home Assistant (lights only)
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
    PlanWarning,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::mqtt::settings::{is_topic_segment, TOPIC_SEGMENT_PATTERN};
use crate::mqtt::{
    acquire_session, broker_warnings, BrokerConfig, MessageHandler, MqttBrokerSettings,
    MqttSession, SessionLease, Subscription,
};

/// The Home Assistant MQTT platforms rasl publishes, one per node type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Component {
    /// `HassLight`.
    Light,
    /// `HassBinarySensor`.
    BinarySensor,
}

impl Component {
    /// Every component.
    pub const ALL: [Component; 2] = [Component::Light, Component::BinarySensor];

    /// The platform's name in topics and discovery (`light`, `binary_sensor`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::BinarySensor => "binary_sensor",
        }
    }

    /// The node type that is this component (its registered name).
    pub const fn node_type(self) -> &'static str {
        match self {
            Self::Light => "HassLightNode",
            Self::BinarySensor => "HassBinarySensorNode",
        }
    }

    /// The component a registered node type name (or alias) is, if any.
    pub fn of_node_type(name: &str) -> Option<Self> {
        let name = get_node_type(name).map_or(name, |t| t.name);
        Self::ALL.into_iter().find(|c| c.node_type() == name)
    }
}

fn default_discovery_prefix() -> String {
    "homeassistant".into()
}

/// The entity's own settings, read beside the broker's (Python's `HassEntitySettings` less
/// `MqttBrokerSettings`). The schema's descriptions are Python's.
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
}

/// The topics of one entity (see the module for the layout).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityTopics {
    /// Where its discovery config goes.
    pub discovery: String,
    /// Where its state goes, retained.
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
    /// The broker setting; names the device and starts every topic.
    pub client_id: String,
    /// Its id within this rasl.
    pub object_id: String,
    /// The name Home Assistant shows.
    pub name: String,
    /// Its topics.
    pub topics: EntityTopics,
}

impl EntityIdentity {
    /// `<client_id>_<object_id>`: the entity's id in Home Assistant.
    pub fn unique_id(&self) -> String {
        format!("{}_{}", self.client_id, self.object_id)
    }
}

/// The identity and topics of the entity a node with these settings and `node_id` is.
/// `object_id` and `name` default to `node_id`. A light gets a command topic; a binary
/// sensor does not.
pub fn entity_identity(
    component: Component,
    broker: &BrokerConfig,
    settings: &EntitySettings,
    node_id: &str,
) -> EntityIdentity {
    let object_id = settings.object_id.clone().unwrap_or_else(|| node_id.into());
    let base = format!("{}/{object_id}", broker.client_id);
    let topics = EntityTopics {
        discovery: format!(
            "{}/{}/{}/{object_id}/config",
            settings.discovery_prefix,
            component.as_str(),
            broker.client_id
        ),
        state: format!("{base}/state"),
        command: (component == Component::Light).then(|| format!("{base}/set")),
        availability: broker.status_topic(),
    };
    EntityIdentity {
        component,
        client_id: broker.client_id.clone(),
        object_id,
        name: settings.name.clone().unwrap_or_else(|| node_id.into()),
        topics,
    }
}

/// What a Home Assistant node's settings give: its connection and its identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityConfig {
    /// The connection.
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

/// Read a Home Assistant node's settings: the base settings, the broker's
/// ([`MqttBrokerSettings`]), the entity's ([`EntitySettings`]) and the node's own `T` (which
/// refuses any setting none of these name), checked.
///
/// # Errors
/// [`NodeConfigError`] naming the setting; with `object_id` unset, a node id that is not one
/// topic level (a quoted or nested id may hold `/`, which would change the entity's topics).
pub fn parse_entity_node<T: DeserializeOwned>(
    component: Component,
    value: &ConfigValue,
) -> Result<(BaseNodeConfig, EntityConfig, T), NodeConfigError> {
    let mut map = value
        .as_object()
        .cloned()
        .ok_or_else(|| NodeConfigError::node("a node's settings are a map"))?;
    let broker: MqttBrokerSettings = take(&mut map)?;
    let entity: EntitySettings = take(&mut map)?;
    let (base, own): (BaseNodeConfig, T) = parse_node_config(&ConfigValue::Object(map))?;
    let broker = broker.broker_config()?;
    let segment = format!("String should match pattern '{TOPIC_SEGMENT_PATTERN}'");
    if entity
        .object_id
        .as_deref()
        .is_some_and(|o| !is_topic_segment(o))
    {
        return Err(NodeConfigError::field("object_id", segment));
    }
    if !is_discovery_prefix(&entity.discovery_prefix) {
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
    if entity.object_id.is_none() && !is_topic_segment(&base.id) {
        return Err(NodeConfigError::node(format!(
            "Value error, node id '{}' cannot be a topic level (letters, digits, _ and - only); set object_id",
            base.id
        )));
    }
    let identity = entity_identity(component, &broker, &entity, &base.id);
    Ok((base, EntityConfig { broker, identity }, own))
}

/// Whether `s` is a discovery prefix: topic levels joined by `/`.
fn is_discovery_prefix(s: &str) -> bool {
    s.split('/').all(is_topic_segment)
}

/// The JSON Schema of a Home Assistant node type's settings: the base, broker and entity
/// settings, and `T`'s.
pub fn entity_node_schema<T: schemars::JsonSchema>() -> serde_json::Value {
    let mut schema = node_config_schema::<T>();
    for part in [
        serde_json::to_value(schemars::schema_for!(MqttBrokerSettings)).expect("JSON"),
        serde_json::to_value(schemars::schema_for!(EntitySettings)).expect("JSON"),
    ] {
        if let (Some(properties), Some(theirs)) = (
            schema["properties"].as_object_mut(),
            part["properties"].as_object(),
        ) {
            for (name, property) in theirs {
                properties.insert(name.clone(), property.clone());
            }
        }
        if let (Some(required), Some(theirs)) = (
            schema["required"].as_array_mut(),
            part["required"].as_array(),
        ) {
            for name in theirs {
                if !required.contains(name) {
                    required.push(name.clone());
                }
            }
        }
    }
    schema
}

/// Where an entity's topics are: the broker's host and port, the client id, the object id.
type EntityPlace<'a> = (&'a str, u16, &'a str, &'a str);

/// Every load-time warning about Home Assistant nodes, for a node type's plan check.
///
/// - [`broker_warnings`]: client id conflicts and a password sent without TLS.
/// - `rasl/ha-object-id`: two entity nodes on one broker (host, port) with one `client_id`
///   and one `object_id` share topics, so each overwrites the other's state; every one after
///   the first is warned.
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
    let brokers: Vec<(&str, BrokerConfig)> = entities
        .iter()
        .map(|(id, c)| (*id, c.broker.clone()))
        .collect();
    let mut warnings = broker_warnings(&brokers, node_ids);
    let mut first: Vec<(EntityPlace<'_>, &str)> = Vec::new();
    for (node_id, config) in &entities {
        let (broker, identity) = (&config.broker, &config.identity);
        let key = (
            broker.host.as_str(),
            broker.port,
            identity.client_id.as_str(),
            identity.object_id.as_str(),
        );
        let holder = match first.iter().find(|(k, _)| *k == key) {
            Some((_, holder)) => *holder,
            None => {
                first.push((key, node_id));
                continue;
            }
        };
        if node_ids.contains(node_id) {
            warnings.push(PlanWarning {
                node_id: (*node_id).to_string(),
                code: "rasl/ha-object-id".into(),
                message: format!(
                    "'{node_id}' and '{holder}' are both entity '{}' of client id '{}' on {}:{}, so they overwrite each other's state; give one its own object_id",
                    identity.object_id, identity.client_id, broker.host, broker.port
                ),
            });
        }
    }
    warnings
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

    /// Publish `payload` to the state topic, retained. Dropped while disconnected (the
    /// entity's `on_connected` publishes again).
    pub fn publish_state(&self, payload: &[u8]) {
        if self.session.connected() {
            // The topic was built from checked settings; a refusal is a bug, logged
            if let Err(e) = self.session.publish(&self.topic, payload, true) {
                tracing::error!(event = "hass_state_refused", topic = %self.topic, error = %e);
            }
        }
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
    discovery: Arc<[u8]>,
    open: Option<Open>,
}

impl HassEntity {
    /// The entity `config` describes, with its discovery config (sent as JSON).
    pub fn new(config: EntityConfig, discovery: &serde_json::Value) -> Self {
        let discovery: Arc<[u8]> = serde_json::to_vec(discovery)
            .expect("a discovery config is JSON")
            .into();
        Self {
            config,
            discovery,
            open: None,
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
    /// discovery config, retained, then calls `on_connected`, where the node publishes its
    /// state. A lost connection is logged (`hass_entity_offline`) and nothing else: the
    /// node keeps running on what it has.
    ///
    /// # Errors
    /// [`NodeError`] if the session cannot be opened: the password's environment variable is
    /// not set, or `tls_ca` cannot be read.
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
        let discovery = Arc::clone(&self.discovery);
        let discovery_topic = self.config.identity.topics.discovery.clone();
        let unique_id = self.config.identity.unique_id();
        let broker = self.config.broker.describe().to_string();
        let span = ctx.span.clone();
        let watch = session.watch(Arc::new(move |connected| {
            if connected {
                was_connected.store(true, Ordering::SeqCst);
                let session = &listener_publisher.session;
                if let Err(e) = session.publish(&discovery_topic, &discovery, true) {
                    tracing::error!(parent: &span, event = "hass_discovery_refused", error = %e);
                }
                on_connected(&listener_publisher);
            } else if was_connected.swap(false, Ordering::SeqCst) {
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
        let settings: MqttBrokerSettings =
            serde_json::from_value(serde_json::json!({"broker": "mqtt.example.lan"})).unwrap();
        settings.broker_config().unwrap()
    }

    #[test]
    fn test_topics_follow_the_layout() {
        let settings: EntitySettings = serde_json::from_value(serde_json::json!({})).unwrap();
        let light = entity_identity(Component::Light, &broker(), &settings, "living");
        assert_eq!(
            light.topics.discovery,
            "homeassistant/light/rasl/living/config"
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
            sensor.topics.discovery,
            "ha/one/binary_sensor/rasl/tv-1/config"
        );
        assert_eq!(sensor.topics.state, "rasl/tv-1/state");
        assert_eq!(sensor.topics.command, None);
        assert_eq!(sensor.name, "TV");
    }

    #[test]
    fn test_a_node_id_that_is_not_a_topic_level_needs_an_object_id() {
        for id in ["a/b", "a+b", "a b", "left/light"] {
            let value = serde_json::json!({"id": id, "broker": "b"});
            let e =
                parse_entity_node::<serde::de::IgnoredAny>(Component::Light, &value).unwrap_err();
            assert!(e.message.contains("set object_id"), "{id}: {e}");
            let value = serde_json::json!({"id": id, "broker": "b", "object_id": "ok"});
            assert!(parse_entity_node::<serde::de::IgnoredAny>(Component::Light, &value).is_ok());
        }
    }

    #[test]
    fn test_entity_settings_are_checked() {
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
            map.insert("broker".into(), "b".into());
            let e = parse_entity_node::<serde::de::IgnoredAny>(
                Component::Light,
                &ConfigValue::Object(map),
            )
            .unwrap_err();
            assert_eq!(e.field.as_deref(), Some(field), "{value}: {e}");
        }
    }
}
