//! [`HassStateNode`] (`HassState`): follows an on/off entity that Home Assistant owns (a
//! toggle helper, a switch, a binary sensor), read from the states Home Assistant's MQTT
//! Statestream integration publishes. The other direction of
//! [`super::reported`]: Home Assistant holds the state and rasl only reads it, so the node
//! publishes nothing and restores nothing.
//!
//! Owner, 2026-12-24: "hass should own the switch and rasl is just a consumer", and "rasl
//! should track the entities via mqtt".
//!
//! Statestream publishes an entity's state as plain text on
//! `<base_topic>/<domain>/<object_id>/state`, retained, at every change (not when Home
//! Assistant starts). The broker's retained message is therefore the state after a restart of
//! rasl; across a live reload the shared [`TopicValue`] keeps it. An entity that comes back from a
//! restart of Home Assistant with another state than the last published is not seen until it next
//! changes.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rasl_graph::node::config::{node_config_schema, parse_node_config};
use rasl_graph::{
    get_node_type, register_node, BaseNodeConfig, ConfigValue, Counter, InputPortSpec, Node,
    NodeBase, NodeConfigError, NodeContext, NodeCount, NodeError, NodeKind, NodeType,
    OutputPortSpec, PlanView, PlanWarning, PortSpecs, Wiring,
};
use rasl_signal::Frame;
use serde::Deserialize;

use super::entity::{is_topic_levels, Component};
use super::ports::{flag, flag_output};
use super::topic_value::{Fold, Held, TopicSource, TopicValue};
use crate::mqtt::{cleartext_password_warning, BrokerConfig};

/// The name of its output.
pub const ON: &str = "on";

/// The resource kind of a followed on/off state.
pub const STATE_KIND: &str = "homeassistant.state";

const NODE_TYPE: &str = "HassStateNode";

fn default_base_topic() -> String {
    "homeassistant".into()
}

/// `HassState`'s own settings, beside the base settings.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Config")]
pub struct HassStateConfig {
    /// The entity's id in Home Assistant, `<domain>.<object_id>`.
    #[schemars(
        regex(pattern = r"^[a-z0-9_]+\.[a-z0-9_]+$"),
        description = "The entity to follow, by its id in Home Assistant (e.g. 'input_boolean.movie_mode')"
    )]
    pub entity_id: String,
    /// Where Statestream publishes.
    #[serde(default = "default_base_topic")]
    #[schemars(
        regex(pattern = r"^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$"),
        description = "The base_topic of Home Assistant's mqtt_statestream"
    )]
    pub base_topic: String,
}

/// `<base_topic>/<domain>/<object_id>/state`: where Statestream publishes the state of
/// `entity_id`; `None` if that is not an entity id.
pub fn state_topic(base_topic: &str, entity_id: &str) -> Option<String> {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    let (domain, object_id) = entity_id.split_once('.')?;
    (part(domain) && part(object_id)).then(|| format!("{base_topic}/{domain}/{object_id}/state"))
}

/// What a state message says: on or off, or `None` when Home Assistant has no state to give
/// (`unavailable`, `unknown`, or the empty message that clears a retained one).
///
/// # Errors
/// Why it is none of these: the entity is not an on/off one.
pub fn read_on_off(payload: &[u8]) -> Result<Option<bool>, String> {
    match payload {
        b"on" => Ok(Some(true)),
        b"off" => Ok(Some(false)),
        b"unavailable" | b"unknown" | b"" => Ok(None),
        other => Err(format!(
            "{:?} is neither on nor off",
            String::from_utf8_lossy(other)
        )),
    }
}

/// Keeps the last on or off; a message that is neither changes nothing, and a run of
/// unreadable ones is logged once.
fn follow(entity_id: String, refusals: Counter) -> Fold<bool> {
    let refused = AtomicBool::new(false);
    Box::new(move |on, message| match read_on_off(&message.payload) {
        Ok(state) => {
            refused.store(false, Ordering::SeqCst);
            state.filter(|new| *new != on)
        }
        Err(e) => {
            refusals.inc();
            if !refused.swap(true, Ordering::SeqCst) {
                tracing::warn!(event = "hass_state_refused", entity = %entity_id, error = %e);
            }
            None
        }
    })
}

/// Follows an on/off entity Home Assistant owns: its `on` output (bool, pushed) is the last
/// `on` or `off` Home Assistant's MQTT Statestream published for `entity_id`. False until one
/// has been read; `unavailable`, `unknown` and a lost connection leave it as it was. It never
/// publishes. The state arrives on the session's task, which pushes it; the node has no pull.
pub struct HassStateNode {
    base: NodeBase,
    broker: BrokerConfig,
    entity_id: String,
    topic: String,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    held: Option<Held<bool>>,
}

impl HassStateNode {
    /// Parse and check the settings, and read rasl's broker connection from its environment
    /// ([`BrokerConfig::from_env`]).
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting, or, on the node, the environment variable that
    /// is missing or wrong.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let (base, config): (BaseNodeConfig, HassStateConfig) = parse_node_config(value)?;
        if !is_topic_levels(&config.base_topic) {
            return Err(NodeConfigError::field(
                "base_topic",
                "String should match pattern '^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$'",
            ));
        }
        let topic = state_topic(&config.base_topic, &config.entity_id).ok_or_else(|| {
            NodeConfigError::field(
                "entity_id",
                r"String should match pattern '^[a-z0-9_]+\.[a-z0-9_]+$'",
            )
        })?;
        let broker = BrokerConfig::from_env().map_err(|e| NodeConfigError::node(e.0))?;
        Ok(Self {
            base: NodeBase::new(&base),
            broker,
            entity_id: config.entity_id,
            topic,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                ON,
                flag_output("Whether the entity is on; false until its state has been read"),
            )]),
            held: None,
        })
    }

    /// Build a node from its settings: the node type's build function.
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the setting.
    pub fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::parse(value)?))
    }

    /// The node type's JSON Schema.
    pub fn schema() -> serde_json::Value {
        node_config_schema::<HassStateConfig>()
    }

    /// rasl's connection.
    pub fn broker(&self) -> &BrokerConfig {
        &self.broker
    }

    async fn release(&mut self) {
        if let Some(held) = self.held.take() {
            held.release().await;
        }
    }
}

#[async_trait::async_trait]
impl Node for HassStateNode {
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

    /// External: Home Assistant sets it.
    fn time_model(&self, _wiring: &Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::External
    }

    /// Take hold of the entity's state and write it to the output, without waiting for the
    /// broker.
    async fn start(&mut self, ctx: &NodeContext) -> Result<(), NodeError> {
        self.release().await;
        let refused = Counter::default();
        let source = TopicSource {
            broker: self.broker.clone(),
            topic: self.topic.clone(),
            initial: || false,
            fold: follow(self.entity_id.clone(), refused.clone()),
            refused,
        };
        let mut held = TopicValue::hold(ctx, STATE_KIND, source)
            .await
            .map_err(|e| NodeError::new(e.0))?;
        ctx.report(
            NodeCount::Problem("hass_state_refused"),
            held.value().refused(),
        );
        if let Some(pusher) = ctx.pusher(ON) {
            let topic: Arc<str> = format!("homeassistant.state.{}", self.base.id()).into();
            let metadata = Arc::clone(self.base.metadata_arc());
            let clock = ctx.clone();
            held.watch(Box::new(move |on| {
                pusher.push(Frame::with_all(
                    Arc::clone(&topic),
                    clock.now(),
                    flag(on),
                    Arc::clone(&metadata),
                ));
            }));
        }
        self.held = Some(held);
        Ok(())
    }

    /// Stop writing the state and let go of it.
    async fn stop(&mut self, _ctx: &NodeContext) -> Result<(), NodeError> {
        self.release().await;
        Ok(())
    }

    fn type_name(&self) -> &'static str {
        NODE_TYPE
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `rasl/mqtt-cleartext-password` on the plan's first `HassState` node, when no other MQTT node
/// is there to carry it ([`super::entity::entity_conflicts`] warns on the first of those).
fn plan_warnings(plan: &dyn PlanView, node_ids: &[&str]) -> Vec<PlanWarning> {
    let types: Vec<(&str, &str)> = plan
        .node_ids()
        .into_iter()
        .filter_map(|id| Some((id, plan.node_type(id)?)))
        .collect();
    if types
        .iter()
        .any(|(_, ty)| Component::of_node_type(ty).is_some())
    {
        return Vec::new();
    }
    types
        .iter()
        .find(|(_, ty)| get_node_type(ty).is_some_and(|t| t.name == NODE_TYPE))
        .filter(|(id, _)| node_ids.contains(id))
        .and_then(|(id, _)| cleartext_password_warning(&BrokerConfig::from_env().ok()?, id))
        .into_iter()
        .collect()
}

register_node!(NodeType::new(
    NODE_TYPE,
    NodeKind::Source,
    HassStateNode::build,
    HassStateNode::schema
)
.with_aliases(&["HassState"])
.with_plan_warnings(plan_warnings));

#[cfg(test)]
mod tests;
