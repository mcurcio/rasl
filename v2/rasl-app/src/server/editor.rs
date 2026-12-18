// The graph editor's part of the GraphQL schema (Python's `rasl/app/server/editor_api.py`):
// the config as written, and edits to it.
//
// The types are the recorded schema's (`v2/parity/schema.graphql`), so the web UI's queries
// stay valid against this server. Viewing and editing the config files is not ported yet
// (Python's `configGraph` is the config as written, `rasl.config.view`, and its version is
// the editor's), so the server says why where Python would answer with them:
//
// - `configGraph` is null without a watched config, as Python's; with one it is an error
//   ([`not_shown`]) naming the file to edit, not a null the web UI would read as "no
//   watched config";
// - `previewEdits` and `applyEdits` answer an outcome with `refused` (index 0, [`NOT_YET`]);
// - `configChanged` yields nothing without a watched config, as Python's; with one it yields
//   the last reload's outcome at once and again each time a reload ends, with `version` the
//   files version (knobly's sha-256 of what the load read), "" when the root cannot be read;
// - `previewNode` answers a node whose `error` is [`NOT_YET`].
//
// `nodeTypes` and `payloadTypes` are answered from the registries the config layer builds
// from. A node type's `summary` is empty: Rust node types carry no docstring.
//
// GraphQL descriptions come from doc comments, and Python's schema has none, so this file
// uses plain comments.
#![allow(
    dead_code,
    reason = "the editor's types are the schema's shape; most are filled only once the config \
              view and edit port lands"
)]

use std::collections::BTreeMap;

use async_graphql::Context;
use async_graphql::{
    Enum, InputObject, InputValueError, InputValueResult, Object, OneofObject, Scalar, ScalarType,
    SimpleObject, Subscription, Value,
};
use futures_util::Stream;

use rasl_config::reload::ChangeEvent;
use rasl_config::FilesVersion;
use rasl_graph::{node_registry, NodeType as Registered};
use rasl_signal::{payload_registry, PayloadType as Payload};

// Why the editor's queries and mutations answer as they do.
pub(crate) const NOT_YET: &str = "Editing is not available in the Rust server yet: it cannot \
                                  read or write the config files";

// Why `configGraph` has no graph while the config is watched: the file to edit instead.
fn not_shown(watched: &std::path::Path) -> String {
    format!(
        "The Rust server cannot show or edit the config here yet. It runs {} and reloads it \
         when the file changes: edit the file, and this page reports each reload.",
        watched.display()
    )
}

// A JSON value (a node type's settings schema).
pub(crate) struct Json(serde_json::Value);

/// The `JSON` scalar type represents JSON values as specified by [ECMA-404](https://ecma-international.org/wp-content/uploads/ECMA-404_2nd_edition_december_2017.pdf).
#[Scalar(
    name = "JSON",
    specified_by_url = "https://ecma-international.org/wp-content/uploads/ECMA-404_2nd_edition_december_2017.pdf"
)]
impl ScalarType for Json {
    fn parse(value: Value) -> InputValueResult<Self> {
        value.into_json().map(Json).map_err(InputValueError::custom)
    }

    fn to_value(&self) -> Value {
        Value::from_json(self.0.clone()).unwrap_or(Value::Null)
    }
}

// -- types -----------------------------------------------------------------------------

#[derive(SimpleObject)]
pub(crate) struct SourcePlace {
    path: String,
    line: i32,
}

#[derive(SimpleObject)]
pub(crate) struct Port {
    name: String,
    types: Vec<String>,
    min_count: Option<i32>,
    max_count: Option<i32>,
    components: Option<i32>,
    default: bool,
    refuses: Vec<String>,
    required_components: Option<i32>,
}

#[derive(SimpleObject)]
pub(crate) struct ConfigNode {
    id: String,
    #[graphql(name = "type")]
    type_name: String,
    place: SourcePlace,
    locked: Option<String>,
    values: String,
    #[graphql(name = "use")]
    uses: Option<String>,
    settings: Vec<Setting>,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
    error: Option<String>,
    plan_nodes: Vec<String>,
    frame: Option<String>,
    within: Option<String>,
    inner: Option<Box<InnerGraph>>,
}

#[derive(SimpleObject)]
pub(crate) struct InnerPort {
    within: String,
    kind: PortKind,
    name: String,
    node: String,
    port: Option<String>,
}

#[derive(SimpleObject)]
pub(crate) struct InnerGraph {
    nodes: Vec<ConfigNode>,
    edges: Vec<ConfigEdge>,
    ports: Vec<InnerPort>,
}

#[derive(SimpleObject)]
pub(crate) struct Definition {
    kind: String,
    name: String,
    values: String,
    uses: i32,
    locked: Option<String>,
}

#[derive(SimpleObject)]
pub(crate) struct Setting {
    key: String,
    index: i32,
    values: String,
    written: String,
    locked: Option<String>,
    definition: Option<Definition>,
    has_block: bool,
}

#[derive(SimpleObject)]
pub(crate) struct PayloadType {
    name: String,
    components: Option<i32>,
    takes: Vec<String>,
    coerces_from: Vec<String>,
}

#[derive(SimpleObject)]
pub(crate) struct ConfigEdge {
    target: String,
    source: String,
    port: Option<String>,
    source_node: Option<String>,
    source_port: Option<String>,
    target_port: Option<String>,
    repeat: Option<i32>,
    repeat_until: Option<i32>,
    place: SourcePlace,
    locked: Option<String>,
}

#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionProblem {
    UnknownNode,
    UnknownPort,
    BadReference,
    UnregisteredType,
    SliceRange,
    Type,
    Count,
    Duplicate,
    Overlap,
    Components,
    NotSliceable,
    Multiple,
}

#[derive(SimpleObject)]
pub(crate) struct Endpoint {
    node: String,
    port: Option<String>,
    slice_start: Option<i32>,
    slice_end: Option<i32>,
}

#[derive(SimpleObject)]
pub(crate) struct Connection {
    problem: ConnectionProblem,
    source: Endpoint,
    target: Endpoint,
    other: Option<Endpoint>,
    supplied: Option<i32>,
    takes: Option<i32>,
}

#[derive(SimpleObject)]
pub(crate) struct ConfigProblem {
    message: String,
    formatted: String,
    path: Option<String>,
    line: i32,
    column: Option<i32>,
    connection: Option<Connection>,
}

#[derive(SimpleObject)]
pub(crate) struct GraphParamTarget {
    node: String,
    key: String,
}

#[derive(SimpleObject)]
pub(crate) struct GraphParam {
    name: String,
    targets: Vec<GraphParamTarget>,
    place: SourcePlace,
    locked: Option<String>,
    required: bool,
}

#[derive(SimpleObject)]
pub(crate) struct GraphType {
    name: String,
    place: SourcePlace,
    locked: Option<String>,
    params: Vec<GraphParam>,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
    nodes: Vec<ConfigNode>,
    edges: Vec<ConfigEdge>,
    used_by: Vec<String>,
    error: Option<String>,
}

#[derive(SimpleObject)]
pub(crate) struct Frame {
    id: String,
    label: String,
    path: String,
    parent: Option<String>,
}

#[derive(SimpleObject)]
pub(crate) struct ConfigGraph {
    path: String,
    version: String,
    editable: bool,
    nodes: Vec<ConfigNode>,
    edges: Vec<ConfigEdge>,
    error: Option<ConfigProblem>,
    graph_types: Vec<GraphType>,
    frames: Vec<Frame>,
}

#[derive(SimpleObject)]
pub(crate) struct NodeType {
    name: String,
    aliases: Vec<String>,
    summary: String,
    schema: Option<Json>,
}

#[derive(SimpleObject)]
pub(crate) struct FileChange {
    path: String,
    before: String,
    after: String,
    diff: String,
}

#[derive(SimpleObject)]
pub(crate) struct Refusal {
    index: i32,
    message: String,
}

#[derive(SimpleObject)]
pub(crate) struct EditOutcome {
    ok: bool,
    version: String,
    changes: Vec<FileChange>,
    saved: Vec<String>,
    error: Option<ConfigProblem>,
    refused: Option<Refusal>,
    conflict: Option<String>,
    nodes_of_type: Vec<String>,
}

#[derive(SimpleObject)]
pub(crate) struct ConfigChange {
    version: String,
    last_reload_ok: Option<bool>,
    last_reload_error: Option<String>,
}

// -- inputs ----------------------------------------------------------------------------

#[derive(InputObject)]
pub(crate) struct SettingInput {
    key: String,
    values: String,
}

#[derive(InputObject)]
pub(crate) struct AddNodeInput {
    #[graphql(name = "type")]
    type_name: String,
    id: String,
    #[graphql(default)]
    values: String,
    #[graphql(default)]
    settings: Vec<SettingInput>,
    #[graphql(default)]
    frame: Option<String>,
}

#[derive(InputObject)]
pub(crate) struct NodeRefInput {
    id: String,
}

#[derive(InputObject)]
pub(crate) struct RenameNodeInput {
    id: String,
    new_id: String,
}

#[derive(InputObject)]
pub(crate) struct ConnectInput {
    source: String,
    target: String,
    #[graphql(default)]
    port: Option<String>,
    #[graphql(default)]
    repeat: Option<i32>,
    #[graphql(default)]
    repeat_until: Option<i32>,
}

#[derive(InputObject)]
pub(crate) struct DisconnectInput {
    source: String,
    target: String,
    #[graphql(default)]
    port: Option<String>,
}

#[derive(InputObject)]
pub(crate) struct SetSettingInput {
    node: String,
    key: String,
    values: String,
    #[graphql(default)]
    index: i32,
    #[graphql(default = "line")]
    scope: String,
}

#[derive(InputObject)]
pub(crate) struct RemoveSettingInput {
    node: String,
    key: String,
    #[graphql(default)]
    index: i32,
}

#[derive(InputObject)]
pub(crate) struct SetNodeValuesInput {
    node: String,
    values: String,
}

#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PortKind {
    Input,
    Output,
}

#[derive(InputObject)]
pub(crate) struct AddPortInput {
    kind: PortKind,
    name: String,
    #[graphql(default)]
    source: Option<String>,
}

#[derive(InputObject)]
pub(crate) struct PortNameInput {
    name: String,
}

#[derive(InputObject)]
pub(crate) struct RenamePortInput {
    name: String,
    new_name: String,
}

#[derive(InputObject)]
pub(crate) struct SetParamInput {
    name: String,
    node: String,
    key: String,
}

#[derive(InputObject)]
pub(crate) struct ParamNameInput {
    name: String,
}

#[derive(InputObject)]
pub(crate) struct RenameGraphTypeInput {
    new_name: String,
}

#[derive(OneofObject)]
pub(crate) enum EditInput {
    AddNode(AddNodeInput),
    RemoveNode(NodeRefInput),
    RenameNode(RenameNodeInput),
    Connect(ConnectInput),
    Disconnect(DisconnectInput),
    SetSetting(SetSettingInput),
    RemoveSetting(RemoveSettingInput),
    SetNodeValues(SetNodeValuesInput),
    Detach(NodeRefInput),
    AddPort(AddPortInput),
    RemovePort(PortNameInput),
    RenamePort(RenamePortInput),
    SetParam(SetParamInput),
    RemoveParam(ParamNameInput),
    RenameGraphType(RenameGraphTypeInput),
    RemoveGraphType(bool),
}

// -- answers ---------------------------------------------------------------------------

// Every node type a `node` line may name, sorted by name (case-insensitively), as Python's
// `rasl.config.view.node_types`: one entry per type, named by the first of its names that
// does not end in `Node`, with the rest as aliases.
pub(crate) fn node_types() -> Vec<NodeType> {
    let mut by_type: BTreeMap<*const Registered, &'static Registered> = BTreeMap::new();
    for ty in node_registry().values() {
        by_type.insert(std::ptr::from_ref(*ty), ty);
    }
    let mut types: Vec<NodeType> = by_type
        .into_values()
        .map(|ty| {
            let names: Vec<&str> = std::iter::once(ty.name)
                .chain(ty.aliases.iter().copied())
                .collect();
            let primary = names
                .iter()
                .copied()
                .find(|name| !name.ends_with("Node"))
                .unwrap_or(ty.name);
            NodeType {
                name: primary.to_owned(),
                aliases: names
                    .iter()
                    .filter(|name| **name != primary)
                    .map(|name| (*name).to_owned())
                    .collect(),
                summary: String::new(),
                schema: Some(Json((ty.schema)())),
            }
        })
        .collect();
    types.sort_by_key(|t| t.name.to_lowercase());
    types
}

// Every registered payload type name, sorted, with the names a port of it takes as they are
// and by retyping them (Python's `rasl.config.view.payload_types`).
pub(crate) fn payload_types() -> Vec<PayloadType> {
    let registry: Vec<(&str, &'static Payload)> = payload_registry()
        .iter()
        .map(|(name, ty)| (*name, *ty))
        .collect();
    registry
        .iter()
        .map(|(name, ty)| PayloadType {
            name: (*name).to_owned(),
            components: ty.components.and_then(|c| i32::try_from(c).ok()),
            takes: registry
                .iter()
                .filter(|(_, other)| ty.is_compatible_with(other))
                .map(|(other, _)| (*other).to_owned())
                .collect(),
            coerces_from: registry
                .iter()
                .filter(|(_, other)| ty.coerces_from(other))
                .map(|(other, _)| (*other).to_owned())
                .collect(),
        })
        .collect()
}

fn not_done(base_version: String) -> EditOutcome {
    EditOutcome {
        ok: false,
        version: base_version,
        changes: Vec::new(),
        saved: Vec::new(),
        error: None,
        refused: Some(Refusal {
            index: 0,
            message: NOT_YET.to_owned(),
        }),
        conflict: None,
        nodes_of_type: Vec::new(),
    }
}

// -- roots -----------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct EditorQuery;

#[Object]
impl EditorQuery {
    // The graph as the config files write it: null without a watched config, as Python's;
    // with one, an error saying what to do instead (not ported yet).
    async fn config_graph(&self, ctx: &Context<'_>) -> async_graphql::Result<Option<ConfigGraph>> {
        match &super::schema::state(ctx).changes().status().watching {
            None => Ok(None),
            Some(watched) => Err(async_graphql::Error::new(not_shown(watched))),
        }
    }

    async fn node_types(&self) -> Vec<NodeType> {
        node_types()
    }

    async fn payload_types(&self) -> Vec<PayloadType> {
        payload_types()
    }

    // A node not in the config yet, built on its own: not available yet, so its `error`
    // says so (the shape Python answers for a node that does not build).
    async fn preview_node(
        &self,
        #[graphql(name = "type")] type_name: String,
        #[graphql(default)] values: String,
        #[graphql(default)] settings: Option<Vec<SettingInput>>,
    ) -> ConfigNode {
        let _ = settings;
        ConfigNode {
            id: "preview".to_owned(),
            type_name,
            place: SourcePlace {
                path: String::new(),
                line: 0,
            },
            locked: None,
            values,
            uses: None,
            settings: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            error: Some(NOT_YET.to_owned()),
            plan_nodes: vec!["preview".to_owned()],
            frame: None,
            within: None,
            inner: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct EditorMutation;

#[Object(name = "Mutation")]
impl EditorMutation {
    async fn preview_edits(
        &self,
        base_version: String,
        edits: Vec<EditInput>,
        #[graphql(default)] graph_type: Option<String>,
    ) -> EditOutcome {
        let _ = (edits, graph_type);
        not_done(base_version)
    }

    async fn apply_edits(
        &self,
        base_version: String,
        edits: Vec<EditInput>,
        #[graphql(default)] graph_type: Option<String>,
    ) -> EditOutcome {
        let _ = (edits, graph_type);
        not_done(base_version)
    }
}

#[derive(Default)]
pub(crate) struct EditorSubscription;

#[Subscription]
impl EditorSubscription {
    // Nothing when the config is not watched, as Python's (the stream of a fixed STATUS
    // yields nothing). Otherwise STATUS now, then each reload as it ends and each STATUS
    // sent (the root file became unreadable), with `version` the files version on disk (""
    // when the root file could not be read), never the running one. Python checks every
    // `intervalMs`; this waits for the reload itself, so the argument changes nothing.
    async fn config_changed(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 1000)] interval_ms: i32,
    ) -> impl Stream<Item = ConfigChange> {
        let _ = interval_ms;
        let stream = super::schema::state(ctx).changes().subscribe();
        let start = (stream, Reported::default());
        futures_util::stream::unfold(start, |(mut stream, mut reported)| async move {
            loop {
                if let Some(change) = reported.change(stream.next().await?) {
                    return Some((change, (stream, reported)));
                }
            }
        })
    }
}

/// What one `configChanged` subscription has seen: the files version, as the stream's
/// files events give it (STATUS and SAVED), so every change carries the files on disk, as
/// Python's does, whichever version the reload that ended ran.
#[derive(Default)]
struct Reported {
    files: Option<FilesVersion>,
}

impl Reported {
    // The change a client sees for `event`: STATUS and each reload's end, with `version`
    // the files version ("" when the root file could not be read); nothing for the other
    // events (the schema has no field for them until the editor's change events).
    fn change(&mut self, event: ChangeEvent) -> Option<ConfigChange> {
        let version = |files: &Option<FilesVersion>| {
            files.as_ref().map(ToString::to_string).unwrap_or_default()
        };
        match event {
            ChangeEvent::Status(status) => {
                self.files.clone_from(&status.files);
                Some(ConfigChange {
                    version: version(&self.files),
                    last_reload_ok: status.last_reload.as_ref().map(|r| r.problem.is_none()),
                    last_reload_error: status
                        .last_reload
                        .as_ref()
                        .and_then(|r| r.problem.as_ref())
                        .map(ToString::to_string),
                })
            }
            ChangeEvent::Saved { files } => {
                self.files = Some(files);
                None
            }
            ChangeEvent::Reloaded { .. } => Some(ConfigChange {
                version: version(&self.files),
                last_reload_ok: Some(true),
                last_reload_error: None,
            }),
            ChangeEvent::ReloadFailed { problem, .. } => Some(ConfigChange {
                version: version(&self.files),
                last_reload_ok: Some(false),
                last_reload_error: Some(problem.to_string()),
            }),
            ChangeEvent::Superseded { .. }
            | ChangeEvent::NeedsRestart { .. }
            | ChangeEvent::Settled { .. } => None,
        }
    }
}
