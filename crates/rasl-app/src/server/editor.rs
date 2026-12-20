// The graph editor's part of the GraphQL schema (Python's `rasl/app/server/editor_api.py`):
// the config as written, and edits to it.
//
// The types are the recorded schema's (`crates/rasl-app/schema.graphql`), so the web UI's queries
// stay valid against this server. The editor reads and writes the config files, never the
// running graph (`rasl_config::view`, `rasl_config::edit`): a saved batch reaches the show
// by the config's reload, as an edit in a text editor does, and `configChanged` reports it.
// After a save, Authoring has the watch look at once, so the reload starts without waiting
// for the watch's next look. Every file read and write runs on a blocking thread of the
// server's runtime, never on the show's thread.
//
// Editing needs a watched config: without one (`--no-watch`) `configGraph` is null, the
// mutations answer `refused` (index 0) and nothing is written, as Python's. A refused edit,
// a conflict and a config that does not build are answers, not GraphQL errors.
//
// `nodeTypes` and `payloadTypes` are answered from the registries the config layer builds
// from. A node type's `summary` is empty: Rust node types carry no docstring.
//
// GraphQL descriptions come from doc comments, and Python's schema has none, so this file
// uses plain comments.

use std::collections::BTreeMap;

use async_graphql::Context;
use async_graphql::{
    Enum, InputObject, InputValueError, InputValueResult, Object, OneofObject, Scalar, ScalarType,
    SimpleObject, Subscription, Value,
};
use futures_util::Stream;

use rasl_config::edit::{Authoring, Edit, EditError, EditResult};
use rasl_config::reload::ChangeEvent;
use rasl_config::view::{
    self, ConfigView, EdgeView, GraphTypeView, InnerView, NodeView, PortView, SettingView,
};
use rasl_config::{ConfigError, FilesVersion};
use rasl_graph::{node_registry, NodeType as Registered};
use rasl_signal::{payload_registry, PayloadType as Payload};

// Why the mutations refuse without a watched config (Python's words).
pub(super) const NOT_WATCHED: &str = "Editing needs a watched config: rasl runs with --no-watch";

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
    // Where each graph's clock rate is written, the show's first (not Python's)
    clock_sources: Vec<ClockSource>,
}

// Where a graph's clock rate is written in the files.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RateHome {
    Graph,
    Node,
    Type,
    Nowhere,
}

// One graph's clock rate as the files write it: `rate` (1 when written nowhere), and where.
// A `setClockRate` edit sent with `type` as its graphType (null: the running graph) and
// `node` writes it there.
#[derive(SimpleObject)]
pub(crate) struct ClockSource {
    graph: String,
    rate: f64,
    written_at: RateHome,
    #[graphql(name = "type")]
    type_name: Option<String>,
    node: Option<String>,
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
    pub(super) index: i32,
    pub(super) message: String,
}

#[derive(SimpleObject)]
pub(crate) struct EditOutcome {
    pub(super) ok: bool,
    pub(super) version: String,
    pub(super) changes: Vec<FileChange>,
    pub(super) saved: Vec<String>,
    pub(super) error: Option<ConfigProblem>,
    pub(super) refused: Option<Refusal>,
    pub(super) conflict: Option<String>,
    pub(super) nodes_of_type: Vec<String>,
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

// `node`'s clock (null: the edited graph's own) at `rate`, as config text.
#[derive(InputObject)]
pub(crate) struct SetClockRateInput {
    #[graphql(default)]
    node: Option<String>,
    rate: String,
}

#[derive(InputObject)]
pub(crate) struct RemoveClockRateInput {
    #[graphql(default)]
    node: Option<String>,
}

// A nested graph's node's live rate input, `source` in config notation.
#[derive(InputObject)]
pub(crate) struct SetClockInputInput {
    node: String,
    source: String,
}

#[derive(InputObject)]
pub(crate) struct RemoveClockInputInput {
    node: String,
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
    SetClockRate(SetClockRateInput),
    RemoveClockRate(RemoveClockRateInput),
    SetClockInput(SetClockInputInput),
    RemoveClockInput(RemoveClockInputInput),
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

// -- conversions -----------------------------------------------------------------------

// A count or line in GraphQL's Int (saturating; no config holds 2^31 of anything).
pub(super) fn int(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn edit_of(input: EditInput) -> Edit {
    match input {
        EditInput::AddNode(a) => Edit::AddNode {
            type_name: a.type_name,
            id: a.id,
            values: a.values,
            settings: a.settings.into_iter().map(|s| (s.key, s.values)).collect(),
            frame: a.frame,
        },
        EditInput::RemoveNode(r) => Edit::RemoveNode { id: r.id },
        EditInput::RenameNode(r) => Edit::RenameNode {
            id: r.id,
            new_id: r.new_id,
        },
        EditInput::Connect(c) => Edit::Connect {
            source: c.source,
            target: c.target,
            port: c.port,
            repeat: c.repeat.map(i64::from),
            repeat_until: c.repeat_until.map(i64::from),
        },
        EditInput::Disconnect(d) => Edit::Disconnect {
            source: d.source,
            target: d.target,
            port: d.port,
        },
        EditInput::SetSetting(s) => Edit::SetSetting {
            node: s.node,
            key: s.key,
            values: s.values,
            index: i64::from(s.index),
            scope: s.scope,
        },
        EditInput::RemoveSetting(r) => Edit::RemoveSetting {
            node: r.node,
            key: r.key,
            index: i64::from(r.index),
        },
        EditInput::SetNodeValues(v) => Edit::SetNodeValues {
            node: v.node,
            values: v.values,
        },
        EditInput::Detach(d) => Edit::Detach { node: d.id },
        EditInput::AddPort(p) => Edit::AddPort {
            kind: match p.kind {
                PortKind::Input => "input",
                PortKind::Output => "output",
            }
            .to_owned(),
            name: p.name,
            source: p.source,
        },
        EditInput::RemovePort(p) => Edit::RemovePort { name: p.name },
        EditInput::RenamePort(p) => Edit::RenamePort {
            name: p.name,
            new_name: p.new_name,
        },
        EditInput::SetParam(p) => Edit::SetParam {
            name: p.name,
            node: p.node,
            key: p.key,
        },
        EditInput::RemoveParam(p) => Edit::RemoveParam { name: p.name },
        EditInput::RenameGraphType(r) => Edit::RenameGraphType {
            new_name: r.new_name,
        },
        EditInput::RemoveGraphType(_) => Edit::RemoveGraphType,
        EditInput::SetClockRate(c) => Edit::SetClockRate {
            node: c.node,
            rate: c.rate,
        },
        EditInput::RemoveClockRate(c) => Edit::RemoveClockRate { node: c.node },
        EditInput::SetClockInput(c) => Edit::SetClockInput {
            node: c.node,
            source: c.source,
        },
        EditInput::RemoveClockInput(c) => Edit::RemoveClockInput { node: c.node },
    }
}

// The batch, or the refusal of its first `removeGraphType: false` (Python's words).
pub(super) fn edits_of(inputs: Vec<EditInput>) -> Result<Vec<Edit>, Refusal> {
    inputs
        .into_iter()
        .enumerate()
        .map(|(index, input)| match input {
            EditInput::RemoveGraphType(false) => Err(Refusal {
                index: int(index),
                message: "removeGraphType takes true".to_owned(),
            }),
            input => Ok(edit_of(input)),
        })
        .collect()
}

fn endpoint(end: &rasl_graph::Endpoint) -> Endpoint {
    let slice = end.slice.as_ref();
    Endpoint {
        node: end.node.clone(),
        port: end.port.clone(),
        slice_start: slice.map(|s| int(s.start)),
        slice_end: slice.and_then(|s| s.end).map(int),
    }
}

fn connection_problem(problem: rasl_graph::ConnectProblem) -> ConnectionProblem {
    use rasl_graph::ConnectProblem as P;
    match problem {
        P::UnknownNode => ConnectionProblem::UnknownNode,
        P::UnknownPort => ConnectionProblem::UnknownPort,
        P::BadReference => ConnectionProblem::BadReference,
        P::UnregisteredType => ConnectionProblem::UnregisteredType,
        P::SliceRange => ConnectionProblem::SliceRange,
        P::Type => ConnectionProblem::Type,
        P::Count => ConnectionProblem::Count,
        P::Duplicate => ConnectionProblem::Duplicate,
        P::Overlap => ConnectionProblem::Overlap,
        P::Components => ConnectionProblem::Components,
        P::NotSliceable => ConnectionProblem::NotSliceable,
        P::Multiple => ConnectionProblem::Multiple,
    }
}

fn number(n: i64) -> i32 {
    i32::try_from(n).unwrap_or(if n < 0 { i32::MIN } else { i32::MAX })
}

pub(super) fn problem(error: &ConfigError) -> ConfigProblem {
    ConfigProblem {
        message: error.message.clone(),
        formatted: error.to_string(),
        path: error
            .diagnostics
            .first()
            .and_then(|d| d.place.path())
            .map(str::to_owned),
        line: int(error.line),
        column: error.column.map(int),
        connection: error.connection.as_ref().map(|caught| Connection {
            problem: connection_problem(caught.problem),
            source: endpoint(&caught.source),
            target: endpoint(&caught.target),
            other: caught.other.as_ref().map(endpoint),
            supplied: caught.supplied.map(number),
            takes: caught.takes.map(number),
        }),
    }
}

fn place(place: &view::Place) -> SourcePlace {
    SourcePlace {
        path: place.path.clone(),
        line: int(place.line),
    }
}

fn port(port: &PortView) -> Port {
    Port {
        name: port.name.clone(),
        types: port.types.clone(),
        min_count: Some(int(port.min_count)),
        max_count: port.max_count.map(int),
        components: port.components.map(int),
        default: port.default,
        refuses: port.refuses.clone(),
        required_components: port.required_components.map(int),
    }
}

fn setting(setting: &SettingView) -> Setting {
    Setting {
        key: setting.key.clone(),
        index: int(setting.index),
        values: setting.values.clone(),
        written: setting.written.clone(),
        locked: setting.locked.clone(),
        definition: setting.definition.as_ref().map(|d| Definition {
            kind: d.kind.clone(),
            name: d.name.clone(),
            values: d.values.clone(),
            uses: int(d.uses),
            locked: d.locked.clone(),
        }),
        has_block: setting.has_block,
    }
}

fn node(node: &NodeView) -> ConfigNode {
    ConfigNode {
        id: node.id.clone(),
        type_name: node.type_name.clone(),
        place: place(&node.place),
        locked: node.locked.clone(),
        values: node.values.clone(),
        uses: node.uses.clone(),
        settings: node.settings.iter().map(setting).collect(),
        inputs: node.inputs.iter().map(port).collect(),
        outputs: node.outputs.iter().map(port).collect(),
        error: node.error.clone(),
        plan_nodes: node.plan_nodes.clone(),
        frame: node.frame.clone(),
        within: node.within.clone(),
        inner: node
            .inner
            .as_deref()
            .map(|inner| Box::new(inner_graph(inner))),
    }
}

fn inner_graph(inner: &InnerView) -> InnerGraph {
    InnerGraph {
        nodes: inner.nodes.iter().map(node).collect(),
        edges: inner.edges.iter().map(edge).collect(),
        ports: inner
            .ports
            .iter()
            .map(|p| InnerPort {
                within: p.within.clone(),
                kind: match p.kind {
                    view::PortKind::Input => PortKind::Input,
                    view::PortKind::Output => PortKind::Output,
                },
                name: p.name.clone(),
                node: p.node.clone(),
                port: p.port.clone(),
            })
            .collect(),
    }
}

fn edge(e: &EdgeView) -> ConfigEdge {
    ConfigEdge {
        target: e.target.clone(),
        source: e.source.clone(),
        port: e.port.clone(),
        source_node: e.source_node.clone(),
        source_port: e.source_port.clone(),
        target_port: e.target_port.clone(),
        repeat: e.repeat.map(int),
        repeat_until: e.repeat_until.map(int),
        place: place(&e.place),
        locked: e.locked.clone(),
    }
}

fn graph_type(t: &GraphTypeView) -> GraphType {
    GraphType {
        name: t.name.clone(),
        place: place(&t.place),
        locked: t.locked.clone(),
        params: t
            .params
            .iter()
            .map(|p| GraphParam {
                name: p.name.clone(),
                targets: p
                    .targets
                    .iter()
                    .map(|target| GraphParamTarget {
                        node: target.node.clone(),
                        key: target.key.clone(),
                    })
                    .collect(),
                place: place(&p.place),
                locked: p.locked.clone(),
                required: p.required,
            })
            .collect(),
        inputs: t.inputs.iter().map(port).collect(),
        outputs: t.outputs.iter().map(port).collect(),
        nodes: t.nodes.iter().map(node).collect(),
        edges: t.edges.iter().map(edge).collect(),
        used_by: t.used_by.clone(),
        error: t.error.clone(),
    }
}

fn graph(view: &ConfigView) -> ConfigGraph {
    ConfigGraph {
        path: view.path.clone(),
        version: view.version.to_string(),
        editable: true,
        nodes: view.nodes.iter().map(node).collect(),
        edges: view.edges.iter().map(edge).collect(),
        error: view.error.as_ref().map(problem),
        graph_types: view.graph_types.iter().map(graph_type).collect(),
        frames: view
            .frames
            .iter()
            .map(|f| Frame {
                id: f.id.clone(),
                label: f.label.clone(),
                path: f.path.clone(),
                parent: f.parent.clone(),
            })
            .collect(),
        clock_sources: view::clock_sources(view)
            .into_iter()
            .map(|c| ClockSource {
                graph: c.graph,
                rate: c.rate,
                written_at: match c.written_at {
                    view::RateHome::Graph => RateHome::Graph,
                    view::RateHome::Node => RateHome::Node,
                    view::RateHome::Type => RateHome::Type,
                    view::RateHome::Nowhere => RateHome::Nowhere,
                },
                type_name: c.type_name,
                node: c.node,
            })
            .collect(),
    }
}

fn outcome(result: EditResult) -> EditOutcome {
    EditOutcome {
        ok: result.ok,
        changes: result
            .changes
            .iter()
            .map(|c| FileChange {
                path: c.path.clone(),
                before: c.before.clone(),
                after: c.after.clone(),
                diff: c.diff(),
            })
            .collect(),
        error: result.error.as_ref().map(problem),
        version: result.version,
        saved: result.saved,
        refused: None,
        conflict: None,
        nodes_of_type: result.nodes_of_type,
    }
}

pub(super) fn not_done(
    base_version: String,
    refused: Option<Refusal>,
    conflict: Option<String>,
) -> EditOutcome {
    EditOutcome {
        ok: false,
        version: base_version,
        changes: Vec::new(),
        saved: Vec::new(),
        error: None,
        refused,
        conflict,
        nodes_of_type: Vec::new(),
    }
}

// Run a batch on a blocking thread of the server's runtime: preview it, or apply it and
// save. Python's `_run_edits`.
async fn run_edits(
    ctx: &Context<'_>,
    base_version: String,
    edits: Vec<EditInput>,
    save: bool,
    graph_type: Option<String>,
) -> async_graphql::Result<EditOutcome> {
    let Some(authoring) = super::schema::state(ctx).authoring().cloned() else {
        let refusal = Refusal {
            index: 0,
            message: NOT_WATCHED.to_owned(),
        };
        return Ok(not_done(base_version, Some(refusal), None));
    };
    let batch = match edits_of(edits) {
        Ok(batch) => batch,
        Err(refusal) => return Ok(not_done(base_version, Some(refusal), None)),
    };
    let version = base_version.clone();
    let done = tokio::task::spawn_blocking(move || {
        run_batch(&authoring, &batch, &version, graph_type.as_deref(), save)
    })
    .await?;
    Ok(match done {
        Ok(result) => outcome(result),
        Err(EditError::Refused { index, message }) => not_done(
            base_version,
            Some(Refusal {
                index: int(index),
                message,
            }),
            None,
        ),
        Err(EditError::Conflict(conflict)) => not_done(base_version, None, Some(conflict)),
        // The root file cannot be read: Python's ConfigError answer, a problem with no place
        Err(EditError::Read(error)) => EditOutcome {
            error: Some(problem(&ConfigError::new(error.to_string(), 0, None))),
            ..not_done(base_version, None, None)
        },
        Err(EditError::Save(error)) => return Err(async_graphql::Error::new(error.to_string())),
    })
}

fn run_batch(
    authoring: &Authoring,
    batch: &[Edit],
    base_version: &str,
    graph_type: Option<&str>,
    save: bool,
) -> Result<EditResult, EditError> {
    if save {
        authoring.apply(batch, base_version, graph_type)
    } else {
        authoring.preview(batch, base_version, graph_type)
    }
}

// -- roots -----------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct EditorQuery;

#[Object]
impl EditorQuery {
    // The graph as the config files write it; null when the server has no config file to
    // read (it was started without a watched config).
    async fn config_graph(&self, ctx: &Context<'_>) -> async_graphql::Result<Option<ConfigGraph>> {
        let Some(authoring) = super::schema::state(ctx).authoring() else {
            return Ok(None);
        };
        let path = authoring.path().to_path_buf();
        let view = tokio::task::spawn_blocking(move || view::describe_config(&path)).await??;
        Ok(Some(graph(&view)))
    }

    async fn node_types(&self) -> Vec<NodeType> {
        node_types()
    }

    async fn payload_types(&self) -> Vec<PayloadType> {
        payload_types()
    }

    // A node not in the config yet, built on its own (never started) to show its ports,
    // which can depend on its settings. `error` says why it does not build.
    async fn preview_node(
        &self,
        #[graphql(name = "type")] type_name: String,
        #[graphql(default)] values: String,
        #[graphql(default)] settings: Option<Vec<SettingInput>>,
    ) -> async_graphql::Result<ConfigNode> {
        let pairs: Vec<(String, String)> = settings
            .unwrap_or_default()
            .into_iter()
            .map(|s| (s.key, s.values))
            .collect();
        let (name, written) = (type_name.clone(), values.clone());
        let built =
            tokio::task::spawn_blocking(move || view::preview_node(&name, &written, &pairs))
                .await?;
        Ok(match built {
            Ok(view) => node(&view),
            Err(error) => ConfigNode {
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
                error: Some(error.message.clone()),
                plan_nodes: vec!["preview".to_owned()],
                frame: None,
                within: None,
                inner: None,
            },
        })
    }
}

#[derive(Default)]
pub(crate) struct EditorMutation;

#[Object]
impl EditorMutation {
    // What `edits` would change, and whether the result builds; writes nothing.
    // `graphType` names the graph the batch edits: null for the running graph, else that
    // graph type's graph (node ids are its local ids; the type's own edits need it).
    async fn preview_edits(
        &self,
        ctx: &Context<'_>,
        base_version: String,
        edits: Vec<EditInput>,
        #[graphql(default)] graph_type: Option<String>,
    ) -> async_graphql::Result<EditOutcome> {
        run_edits(ctx, base_version, edits, false, graph_type).await
    }

    // Apply `edits` and save the files when the result builds; the watch then looks at
    // once and reloads them, and `configChanged` reports how that went.
    async fn apply_edits(
        &self,
        ctx: &Context<'_>,
        base_version: String,
        edits: Vec<EditInput>,
        #[graphql(default)] graph_type: Option<String>,
    ) -> async_graphql::Result<EditOutcome> {
        run_edits(ctx, base_version, edits, true, graph_type).await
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
