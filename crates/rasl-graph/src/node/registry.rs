//! Node types by name. A port of `graph/node/registry.py`.
//!
//! A node type registers with [`register_node!`](crate::register_node) in the crate that defines it; the
//! registry collects every crate linked into the binary, so the server needs no list.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::edge::Edge;

use super::config::{ConfigValue, NodeConfigError};
use super::{Node, PlanWarning};

/// A node's role (Python's config `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// No inputs; makes frames.
    Source,
    /// Inputs and outputs.
    Transform,
    /// No outputs; consumes frames.
    Sink,
}

/// Builds a node from its settings.
pub type BuildFn = fn(&ConfigValue) -> Result<Box<dyn Node>, NodeConfigError>;
/// A node type's reload check (Python's `restart_on_change` and `update_config`): given the
/// settings a running node was built or last updated from and the new ones, both holding
/// every setting, parse and check the new ones and say whether the node can take them in
/// place. It runs on the control side, never on the show thread, and changes nothing: a
/// reload checks every node first and applies only if all are ready, so a refused reload
/// leaves every node as it was (as Python's does). Compare settings after parsing
/// (`"1000ms"` and `"1s"` are equal); read the node's own with
/// [`super::config::parse_node_config`].
pub type UpdateFn =
    fn(old: &ConfigValue, new: &ConfigValue) -> Result<super::UpdatePlan, NodeConfigError>;

/// The default reload check: rebuild and restart the node on any change.
pub fn restart_on_update(
    old: &ConfigValue,
    new: &ConfigValue,
) -> Result<super::UpdatePlan, NodeConfigError> {
    let _ = (old, new);
    Ok(super::UpdatePlan::Restart)
}

/// The JSON schema of a node type's settings, as the editor shows them.
pub type SchemaFn = fn() -> serde_json::Value;

/// Reads the values written after a node's id on its `node` line (`node Color warm oklch`)
/// into settings (Python's `Config.from_positional(words, written)`): `words` are the
/// values as plain words, `written` as the config wrote them. The error is the message the
/// config shows on that line.
pub type PositionalFn = fn(
    words: &[String],
    written: &[String],
) -> Result<serde_json::Map<String, ConfigValue>, String>;

/// What a node type's plan check sees of a built plan. The graph builder (S4) implements it.
pub trait PlanView {
    /// Every node id in the plan, in plan order.
    fn node_ids(&self) -> Vec<&str>;
    /// The registered type name of a node.
    fn node_type(&self, node_id: &str) -> Option<&str>;
    /// A node's settings as the config gave them.
    fn node_config(&self, node_id: &str) -> Option<&ConfigValue>;
    /// Every edge.
    fn edges(&self) -> &[Edge];
}

/// Warnings about a type's nodes taken together (Python's `plan_warnings` class method):
/// given the plan and the ids of this type's nodes in it.
pub type PlanWarningsFn = fn(plan: &dyn PlanView, node_ids: &[&str]) -> Vec<PlanWarning>;

/// A registered node type. Build one with [`NodeType::new`] and the `with_*` methods, so a
/// field added later has a default and existing registrations keep compiling.
#[non_exhaustive]
pub struct NodeType {
    /// The name configs use (`Twinkle`).
    pub name: &'static str,
    /// Other names configs may use.
    pub aliases: &'static [&'static str],
    /// The node's role.
    pub kind: NodeKind,
    /// Builds a node.
    pub build: BuildFn,
    /// Its settings' schema (Python's `Config.model_json_schema()`): a JSON Schema with
    /// `properties` (base settings included) and `required`, as `schemars` writes it. The
    /// config layer refuses a setting the schema does not list (Python's `extra="forbid"`).
    pub schema: SchemaFn,
    /// Reads values after the id on the node's line; `None` refuses any (Python's default:
    /// "this node type takes no values after its name").
    pub positional: Option<PositionalFn>,
    /// Warnings about this type's nodes taken together; `None` finds none.
    pub plan_warnings: Option<PlanWarningsFn>,
    /// The reload check; by default [`restart_on_update`].
    pub update: UpdateFn,
    /// The settings an in-place update changes without a jump in the node's output (it
    /// eases them over the update's transition, or they act only through time, such as a
    /// smoothing time constant). A change to any other setting taken in place steps, so a
    /// reload with a transition crossfades the sinks below the node instead. None by
    /// default: every in-place change counts as a step.
    pub continuous: &'static [&'static str],
}

impl NodeType {
    /// A node type with no aliases, no positional values and no plan check.
    pub const fn new(name: &'static str, kind: NodeKind, build: BuildFn, schema: SchemaFn) -> Self {
        Self {
            name,
            aliases: &[],
            kind,
            build,
            schema,
            positional: None,
            plan_warnings: None,
            update: restart_on_update,
            continuous: &[],
        }
    }

    /// With a reload check that can take some changes in place.
    pub const fn with_update(mut self, check: UpdateFn) -> Self {
        self.update = check;
        self
    }

    /// With the settings an in-place update changes without a jump ([`NodeType::continuous`]).
    pub const fn with_continuous(mut self, settings: &'static [&'static str]) -> Self {
        self.continuous = settings;
        self
    }

    /// Whether changing `old` to `new` in place steps the node's output: a setting outside
    /// [`NodeType::continuous`] differs between them, or a continuous one is set on one side
    /// only (there is no value to ease from or to, such as a Math constant added or removed).
    pub fn steps(&self, old: &ConfigValue, new: &ConfigValue) -> bool {
        let empty = serde_json::Map::new();
        let (old, new) = (
            old.as_object().unwrap_or(&empty),
            new.as_object().unwrap_or(&empty),
        );
        // A continuous setting left out takes its schema default; with none it is unset
        let schema = (self.schema)();
        let default = |k: &str| schema.pointer(&format!("/properties/{k}/default")).cloned();
        let set = |side: &serde_json::Map<String, ConfigValue>, k: &str| {
            side.get(k)
                .cloned()
                .or_else(|| default(k))
                .is_some_and(|v| !v.is_null())
        };
        old.keys().chain(new.keys()).any(|k| {
            old.get(k) != new.get(k)
                && (!self.continuous.contains(&k.as_str()) || set(old, k) != set(new, k))
        })
    }

    /// With other names configs may use.
    pub const fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    /// With a reader for values after the id.
    pub const fn with_positional(mut self, read: PositionalFn) -> Self {
        self.positional = Some(read);
        self
    }

    /// With a plan check.
    pub const fn with_plan_warnings(mut self, check: PlanWarningsFn) -> Self {
        self.plan_warnings = Some(check);
        self
    }
}

inventory::collect!(NodeType);

/// Register a node type:
/// `register_node!(NodeType::new("Twinkle", NodeKind::Source, Twinkle::build, Twinkle::schema));`
#[macro_export]
macro_rules! register_node {
    ($node_type:expr) => {
        $crate::__inventory::submit! { $node_type }
    };
}

/// Every node type by name and alias.
///
/// # Panics
/// If two types claim one name (a programming error, caught the first time the registry is read).
pub fn node_registry() -> &'static BTreeMap<&'static str, &'static NodeType> {
    static REGISTRY: OnceLock<BTreeMap<&'static str, &'static NodeType>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map: BTreeMap<&'static str, &'static NodeType> = BTreeMap::new();
        for ty in inventory::iter::<NodeType> {
            for name in std::iter::once(&ty.name).chain(ty.aliases.iter()) {
                if let Some(previous) = map.insert(name, ty) {
                    panic!(
                        "node type name {name:?} registered twice ({} and {})",
                        previous.name, ty.name
                    );
                }
            }
        }
        map
    })
}

/// The node type of a name or alias.
pub fn get_node_type(name: &str) -> Option<&'static NodeType> {
    node_registry().get(name).copied()
}

/// Every name and alias, sorted.
pub fn list_node_types() -> Vec<&'static str> {
    node_registry().keys().copied().collect()
}
