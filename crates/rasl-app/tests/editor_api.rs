//! The graph editor's GraphQL, ported from Python's `tests/app/server/test_editor_api.py`
//! (test names are Python's): the config as written, node types, and edits, through a
//! server on an ephemeral port over a config the test writes. Also the refusal of a
//! mutation by `GET` and of a `POST` that is not JSON (CSRF).

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rasl_app::engine::Engine;
use rasl_app::server::{self, AppState};
use rasl_config::edit::Authoring;
use rasl_config::reload::{Changes, Status};
use rasl_preview::DraftSource;
use rasl_runtime::{Runtime, ShowMode};
use serde_json::{json, Value};

const CONFIG: &str = "\
graph {
    node cron minute * * * * *;
    node ConsoleSink sink {
        fps 1;
        connect minute;
    }
}
";

/// A folder of config files, removed when dropped.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rasl-editor-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(&dir).unwrap())
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A server whose config is `root` in `dir`, editable unless `watched` is false. The show
/// is never run: the editor reads and writes files only.
struct Client {
    addr: SocketAddr,
    root: PathBuf,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _runtime: Runtime,
}

impl Client {
    async fn new(root: &Path, watched: bool) -> Self {
        let drafts = watched.then(|| {
            Arc::new(rasl_preview::SavedFiles {
                root: root.to_path_buf(),
            }) as Arc<dyn DraftSource>
        });
        Self::serve(root, drafts, |router| router).await
    }

    /// A server whose config is `root`, editable and previewed through `drafts` when given
    /// (else served as under `--no-watch`), its router wrapped by `wrap`.
    async fn serve(
        root: &Path,
        drafts: Option<Arc<dyn DraftSource>>,
        wrap: impl FnOnce(axum::Router) -> axum::Router,
    ) -> Self {
        let watched = drafts.is_some();
        let engine = Engine::load(root).expect("the config loads");
        let status = Status {
            watching: watched.then(|| root.to_path_buf()),
            files: Some(engine.version.clone()),
            running: engine.version.clone(),
            last_reload: None,
            restart_changes: Vec::new(),
            graph: Arc::new(engine.running().expect("rates")),
            settled: true,
        };
        let (runtime, _updater) = engine
            .into_runtime(None, ShowMode::Inline)
            .expect("a runtime");
        let mut state = AppState::new(runtime.handle(), Changes::fixed(status));
        if let Some(drafts) = drafts {
            let preview = rasl_preview::PreviewService::start(drafts).unwrap();
            state = state
                .with_authoring(Authoring::new(root, Arc::new(|| {})))
                .with_preview(Arc::new(preview));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = wrap(server::router(state, None));
        let server = tokio::spawn(server::serve(listener, router, std::future::pending()));
        Self {
            addr,
            root: root.to_path_buf(),
            server,
            _runtime: runtime,
        }
    }

    /// The query's `data`, after checking it has no errors.
    async fn gql(&self, query: &str, variables: Value) -> Value {
        gql_at(self.addr, query, variables).await
    }

    async fn version(&self) -> String {
        self.gql("{ configGraph { version } }", json!({})).await["configGraph"]["version"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn apply(&self, version: &str, edits: Value) -> Value {
        self.gql(APPLY, json!({ "v": version, "edits": edits }))
            .await["applyEdits"]
            .clone()
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.root).unwrap()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// The query's `data` from the server at `addr`, after checking it has no errors.
async fn gql_at(addr: SocketAddr, query: &str, variables: Value) -> Value {
    let body = json!({ "query": query, "variables": variables }).to_string();
    let (code, body) = common::request(addr, "POST", "/graphql", "application/json", &body).await;
    assert_eq!(code, 200, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    assert!(response.get("errors").is_none(), "{response}");
    response["data"].clone()
}

/// `CONFIG` in a folder of its own, served editable.
async fn client(name: &str) -> (Dir, Client) {
    let dir = Dir::new(name);
    let root = dir.write("rasl.conf", CONFIG);
    let client = Client::new(&root, true).await;
    (dir, client)
}

/// `text` as the root file in a folder of its own, served editable.
async fn client_of(name: &str, text: &str) -> (Dir, Client) {
    let dir = Dir::new(name);
    let root = dir.write("rasl.conf", text);
    let client = Client::new(&root, true).await;
    (dir, client)
}

const GRAPH: &str = "
{ configGraph { version editable
    nodes { id type place { line } locked outputs { name types default components } inputs { name } }
    edges { target source sourceNode sourcePort targetPort place { line } }
    error { message } } }
";

const APPLY: &str = "
mutation($v: String!, $edits: [EditInput!]!) {
  applyEdits(baseVersion: $v, edits: $edits) {
    ok version saved conflict
    refused { index message }
    changes { diff }
    error { message line connection { problem source { node port } target { node port } } }
  }
}
";

#[tokio::test(flavor = "multi_thread")]
async fn test_the_graph_as_written() {
    let (_dir, client) = client("as-written").await;
    let graph = client.gql(GRAPH, json!({})).await["configGraph"].clone();
    assert!(
        graph["editable"] == true && graph["error"].is_null(),
        "{graph}"
    );
    let nodes: Vec<(String, String, i64)> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_owned(),
                n["type"].as_str().unwrap().to_owned(),
                n["place"]["line"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        nodes,
        [
            ("minute".into(), "cron".into(), 2),
            ("sink".into(), "ConsoleSink".into(), 3)
        ]
    );
    // Python's `components` is null: its cron's port declares no width, Rust's declares 1
    // (rasl-nodes' cron.rs; erratum E26), and the view shows what the port declares
    assert_eq!(
        graph["nodes"][0]["outputs"],
        json!([{ "name": "out", "types": ["bool"], "default": true, "components": 1 }])
    );
    assert_eq!(
        graph["edges"],
        json!([{ "target": "sink", "source": "minute", "sourceNode": "minute",
                 "sourcePort": "out", "targetPort": "dmx", "place": { "line": 5 } }])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_node_types_and_a_preview() {
    let (_dir, client) = client("node-types").await;
    let types = client.gql("{ nodeTypes { name } }", json!({})).await;
    let names: Vec<&str> = types["nodeTypes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Waveform") && !names.contains(&"WaveformNode"));
    let preview = client
        .gql(
            "{ previewNode(type: \"SacnUniverse\", settings: [{key: \"universe\", values: \"1\"}]) \
             { outputs { name } error } }",
            json!({}),
        )
        .await;
    assert_eq!(
        preview["previewNode"],
        json!({ "outputs": [{ "name": "dmx" }, { "name": "count" }, { "name": "terminated" }],
                "error": null })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_an_applied_batch_is_saved() {
    let (_dir, client) = client("applied").await;
    let version = client.version().await;
    let outcome = client
        .apply(
            &version,
            json!([
                { "addNode": { "type": "ConsoleSink", "id": "debug",
                               "settings": [{ "key": "fps", "values": "2" }] } },
                { "connect": { "source": "minute", "target": "debug" } },
            ]),
        )
        .await;
    assert!(outcome["ok"] == true, "{outcome}");
    assert_eq!(outcome["saved"], json!([client.root.to_string_lossy()]));
    assert!(outcome["changes"][0]["diff"]
        .as_str()
        .unwrap()
        .contains("+    node ConsoleSink debug {"));
    assert!(client
        .text()
        .split("debug")
        .nth(1)
        .unwrap()
        .contains("connect minute;"));
    assert_eq!(outcome["version"], json!(client.version().await));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_new_node_goes_in_the_frame_it_is_added_in() {
    let dir = Dir::new("frame");
    dir.write("room.conf", "graph {\n    node cron tick * * * * *;\n}\n");
    let root = dir.write("rasl.conf", &format!("@include \"room.conf\";\n{CONFIG}"));
    let client = Client::new(&root, true).await;
    let graph = client
        .gql("{ configGraph { version frames { id } } }", json!({}))
        .await["configGraph"]
        .clone();
    let frames = graph["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 1, "{graph}");
    let outcome = client
        .apply(
            graph["version"].as_str().unwrap(),
            json!([{ "addNode": { "type": "cron", "id": "hour", "values": "0 * * * *",
                                  "frame": frames[0]["id"] } }]),
        )
        .await;
    assert!(outcome["ok"] == true, "{outcome}");
    assert_eq!(outcome["saved"], json!([dir.path("room.conf")]));
    assert!(dir
        .read("room.conf")
        .ends_with("    node cron hour 0 * * * *;\n}\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_batch_that_does_not_build_names_the_connection() {
    let (_dir, client) = client("duplicate").await;
    let version = client.version().await;
    let outcome = client
        .apply(
            &version,
            json!([{ "connect": { "source": "minute", "target": "sink" } }]),
        )
        .await;
    assert!(
        outcome["ok"] == false && outcome["saved"] == json!([]),
        "{outcome}"
    );
    assert_eq!(outcome["error"]["line"], 6);
    assert_eq!(
        outcome["error"]["connection"],
        json!({ "problem": "DUPLICATE",
                "source": { "node": "minute", "port": "out" },
                "target": { "node": "sink", "port": "dmx" } })
    );
    assert_eq!(client.text(), CONFIG);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_refused_edit_and_a_conflict_are_answers() {
    let (_dir, client) = client("refused").await;
    let version = client.version().await;
    let refused = client
        .apply(&version, json!([{ "removeNode": { "id": "nope" } }]))
        .await;
    assert_eq!(
        refused["refused"],
        json!({ "index": 0, "message": "No node 'nope' in the graph" })
    );
    let stale = client
        .apply("old", json!([{ "removeNode": { "id": "sink" } }]))
        .await;
    assert!(
        stale["conflict"].is_string() && stale["ok"] == false,
        "{stale}"
    );
    assert_eq!(client.text(), CONFIG);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_without_a_watched_config_nothing_is_editable() {
    let dir = Dir::new("unwatched");
    let root = dir.write("rasl.conf", CONFIG);
    let client = Client::new(&root, false).await;
    assert_eq!(
        client.gql("{ configGraph { version } }", json!({})).await["configGraph"],
        Value::Null
    );
    let outcome = client
        .apply("x", json!([{ "removeNode": { "id": "sink" } }]))
        .await;
    assert!(outcome["refused"]["message"]
        .as_str()
        .unwrap()
        .contains("--no-watch"));
    assert_eq!(client.text(), CONFIG);
}

#[tokio::test(flavor = "multi_thread")]
async fn test_settings_carry_where_their_value_comes_from() {
    let (_dir, client) = client_of(
        "definition",
        "@set $rate 2;\ngraph {\n    node ConsoleSink sink { fps $rate; }\n}\n",
    )
    .await;
    let graph = client
        .gql(
            "{ configGraph { version nodes { settings { key index values written \
             definition { kind name uses } } } } }",
            json!({}),
        )
        .await["configGraph"]
        .clone();
    assert_eq!(
        graph["nodes"][0]["settings"],
        json!([{ "key": "fps", "index": 0, "values": "2", "written": "$rate",
                 "definition": { "kind": "variable", "name": "rate", "uses": 1 } }])
    );
    let outcome = client
        .apply(
            graph["version"].as_str().unwrap(),
            json!([{ "setSetting": { "node": "sink", "key": "fps", "values": "4",
                                     "scope": "definition" } }]),
        )
        .await;
    assert!(outcome["ok"] == true, "{outcome}");
    assert!(client.text().starts_with("@set $rate 4;"));
}

async fn payload_types(client: &Client) -> std::collections::BTreeMap<String, Value> {
    client
        .gql(
            "{ payloadTypes { name components takes coercesFrom } }",
            json!({}),
        )
        .await["payloadTypes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap().to_owned(), t.clone()))
        .collect()
}

fn names(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_payload_types_say_what_a_port_takes() {
    let (_dir, client) = client("payload-types").await;
    let types = payload_types(&client).await;
    let takes = |name: &str| names(&types[name]["takes"]);
    assert!(names(&types["bool"]["coercesFrom"]).contains(&"matrix"));
    assert!(!takes("bool").contains(&"matrix"));
    assert_eq!(types["color:hsbk"]["components"], 4);
    let hsbk: Vec<&str> = takes("color:hsbk")
        .into_iter()
        .chain(names(&types["color:hsbk"]["coercesFrom"]))
        .collect();
    assert!(!hsbk.contains(&"color:hsl"));
    // What the editor's hints (model.ts accepts()) judge by: a colour port takes its model as
    // is and a plain matrix only retyped; levels are a matrix, never a colour
    assert!(takes("color:oklab").contains(&"color:oklab"));
    assert!(names(&types["color:oklab"]["coercesFrom"]).contains(&"matrix"));
    assert!(takes("matrix").contains(&"levels"));
    for (name, t) in &types {
        if name.starts_with("color") {
            assert!(!names(&t["takes"]).contains(&"levels"), "{name}");
            assert!(!names(&t["coercesFrom"]).contains(&"levels"), "{name}");
        }
    }
    assert!(takes("color").contains(&"color:hsbk"));
}

/// The GraphQL enum has a value for each of the graph's connection problems: the server's
/// mapping is an exhaustive match, so a new problem fails to compile until it is mapped;
/// this checks the names the schema serves.
#[test]
fn test_the_connection_problems_mirror_the_graphs() {
    let sdl = server::sdl();
    let start = sdl.find("enum ConnectionProblem {").expect("the enum");
    let body = &sdl[start..start + sdl[start..].find('}').unwrap()];
    let values: Vec<&str> = body
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let problems = [
        rasl_graph::ConnectProblem::UnknownNode,
        rasl_graph::ConnectProblem::UnknownPort,
        rasl_graph::ConnectProblem::BadReference,
        rasl_graph::ConnectProblem::UnregisteredType,
        rasl_graph::ConnectProblem::SliceRange,
        rasl_graph::ConnectProblem::Type,
        rasl_graph::ConnectProblem::Count,
        rasl_graph::ConnectProblem::Duplicate,
        rasl_graph::ConnectProblem::Overlap,
        rasl_graph::ConnectProblem::Components,
        rasl_graph::ConnectProblem::NotSliceable,
        rasl_graph::ConnectProblem::Multiple,
    ];
    let wanted: Vec<String> = problems
        .iter()
        .map(|p| p.as_str().replace('-', "_").to_uppercase())
        .collect();
    assert_eq!(values, wanted);
    assert!(values.contains(&"MULTIPLE") && values.contains(&"NOT_SLICEABLE"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_counter_port_takes_only_counters() {
    let (_dir, client) = client("counter").await;
    let types = payload_types(&client).await;
    assert_eq!(names(&types["counter"]["takes"]), ["counter"]);
    assert!(!names(&types["matrix"]["takes"]).contains(&"counter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_ports_carry_what_the_connection_hints_judge_by() {
    let (_dir, client) = client("hints").await;
    let ports = |node_type: &'static str, settings: &'static str| {
        let client = &client;
        async move {
            let found = client
                .gql(
                    &format!(
                        "{{ previewNode(type: \"{node_type}\", settings: [{settings}]) \
                         {{ inputs {{ name types refuses components requiredComponents }} \
                         outputs {{ name types }} error }} }}"
                    ),
                    json!({}),
                )
                .await["previewNode"]
                .clone();
            assert!(found["error"].is_null(), "{found}");
            found
        }
    };
    let lift = ports("Lift", "").await["inputs"][0].clone();
    let mut types: Vec<&str> = lift["types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    types.sort_unstable();
    assert_eq!(
        types,
        [
            "color:linear",
            "color:oklab",
            "color:oklch",
            "color:rec709_rgb_prime",
            "color:srgb"
        ]
    );
    let color = ports("Color", "{key: \"model\", values: \"oklab\"}").await["inputs"][0].clone();
    assert!(color["types"] == json!(["matrix"]) && color["refuses"] == json!(["levels"]));
    assert_eq!(
        ports("ColorCorrection", "").await["outputs"][0]["types"],
        json!(["levels"])
    );
    let lifx =
        ports("LifxSink", "{key: \"target\", values: \"10.0.0.1\"}").await["inputs"][0].clone();
    assert_eq!(lifx["types"], json!(["color"]));
    assert!(lifx["components"] == 3 && lifx["requiredComponents"].is_null());
    let parts = ports("Shares", "").await["inputs"][0].clone();
    assert!(parts["name"] == "parts" && parts["requiredComponents"] == 1);
    assert_eq!(parts["refuses"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_reshape_preview_shows_its_ports() {
    let (_dir, client) = client("reshape").await;
    let preview = client
        .gql(
            "{ previewNode(type: \"Reshape\", settings: [{key: \"components\", values: \"3\"}]) \
             { inputs { name } outputs { name components } error } }",
            json!({}),
        )
        .await;
    assert_eq!(
        preview["previewNode"],
        json!({ "inputs": [{ "name": "input" }],
                "outputs": [{ "name": "output", "components": 3 }], "error": null })
    );
}

const TYPED: &str = "\
graph VideoView {
    param universe receive.universe;
    param smoothing smooth.smooth_period;
    node SacnUniverse receive { universe 1; channels 3; }
    node Smooth smooth { smooth_period 1s; connect receive input; }
    output out smooth;
    output raw receive;
}
graph {
    node VideoView left { universe 7; smoothing 250ms; }
    node ConsoleSink sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
}
";

const TYPED_GRAPH: &str = "
{ configGraph {
    nodes { id type planNodes settings { key values } inputs { name } outputs { name default } error }
    edges { target source sourceNode sourcePort }
    error { message } } }
";

#[tokio::test(flavor = "multi_thread")]
async fn test_a_node_of_a_graph_type_is_one_ordinary_node() {
    let (_dir, client) = client_of("typed", TYPED).await;
    let graph = client.gql(TYPED_GRAPH, json!({})).await["configGraph"].clone();
    assert!(graph["error"].is_null(), "{graph}");
    assert_eq!(
        graph["nodes"][0],
        json!({ "id": "left", "type": "VideoView", "planNodes": ["left/receive", "left/smooth"],
                "settings": [{ "key": "universe", "values": "7" },
                             { "key": "smoothing", "values": "250ms" }],
                "inputs": [],
                "outputs": [{ "name": "out", "default": true }, { "name": "raw", "default": false }],
                "error": null })
    );
    assert_eq!(graph["nodes"][1]["planNodes"], json!(["sink"]));
    // from `left` as written
    assert_eq!(
        graph["edges"],
        json!([
            { "target": "sink", "source": "left", "sourceNode": "left", "sourcePort": "out" },
            { "target": "sink", "source": "left.raw", "sourceNode": "left", "sourcePort": "raw" },
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_an_inner_nodes_error_rolls_up_to_its_node() {
    let (dir, client) = client_of("inner-error", TYPED).await;
    dir.write("rasl.conf", &TYPED.replace("universe 7;", "universe lots;"));
    let graph = client.gql(TYPED_GRAPH, json!({})).await["configGraph"].clone();
    let error = graph["nodes"][0]["error"].as_str().unwrap();
    assert!(
        error.starts_with("left/receive: Invalid config for node 'left/receive'"),
        "{error}"
    );
    assert!(!graph["error"].is_null());
}

const GRAPH_TYPES: &str = "
{ configGraph { version graphTypes {
    name place { line } locked usedBy error
    params { name targets { node key } place { line } locked required }
    inputs { name default } outputs { name default types }
    nodes { id type planNodes }
    edges { target source sourceNode }
} } }
";

#[tokio::test(flavor = "multi_thread")]
async fn test_a_param_feeding_a_required_inner_setting_is_required() {
    let (_dir, client) = client_of(
        "required-param",
        &TYPED.replace(
            "node SacnUniverse receive { universe 1; channels 3; }",
            "node SacnUniverse receive { channels 3; }",
        ),
    )
    .await;
    let video = client.gql(GRAPH_TYPES, json!({})).await["configGraph"]["graphTypes"][0].clone();
    let params: Vec<(&str, bool)> = video["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap(),
                p["required"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(params, [("universe", true), ("smoothing", false)]);
    assert!(video["error"].is_null(), "{video}");
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_fan_out_params_targets_are_listed_in_order() {
    // Mutation probe: mapping only the first target drops b
    let (_dir, client) = client_of(
        "fan-out",
        "graph Pick {\n    param ms a.min_saturation b.min_saturation;\n    \
         node HueHistogram a;\n    node Accent b;\n    output table a;\n}\n\
         graph { node Pick p { ms 0.2; } }\n",
    )
    .await;
    let pick = client.gql(GRAPH_TYPES, json!({})).await["configGraph"]["graphTypes"][0].clone();
    assert_eq!(
        pick["params"][0]["targets"],
        json!([{ "node": "a", "key": "min_saturation" }, { "node": "b", "key": "min_saturation" }])
    );
    assert_eq!(pick["params"].as_array().unwrap().len(), 1);
}

const TYPE_EDITS: &str = "
mutation($v: String!, $edits: [EditInput!]!, $t: String) {
  previewEdits(baseVersion: $v, edits: $edits, graphType: $t) {
    ok nodesOfType refused { index message } changes { path diff }
  }
}
";

#[tokio::test(flavor = "multi_thread")]
async fn test_graph_types_are_listed_and_edited_through_their_graph() {
    let dir = Dir::new("graph-types");
    let root = dir.write(
        "rasl.conf",
        &TYPED.replace("graph {\n", "graph {\n    @include \"room.conf\";\n"),
    );
    dir.write(
        "room.conf",
        "node VideoView right { universe 8; }\nnode ConsoleSink sink2 { connect right.raw; }\n",
    );
    let client = Client::new(&root, true).await;

    let graph = client.gql(GRAPH_TYPES, json!({})).await["configGraph"].clone();
    let video = &graph["graphTypes"][0];
    assert_eq!(graph["graphTypes"].as_array().unwrap().len(), 1);
    assert_eq!(
        (
            &video["name"],
            &video["place"],
            &video["locked"],
            &video["usedBy"],
            &video["error"]
        ),
        (
            &json!("VideoView"),
            &json!({ "line": 1 }),
            &Value::Null,
            &json!(["right", "left"]),
            &Value::Null
        )
    );
    assert_eq!(
        video["params"],
        json!([
            { "name": "universe", "targets": [{ "node": "receive", "key": "universe" }],
              "place": { "line": 2 }, "locked": null, "required": false },
            { "name": "smoothing", "targets": [{ "node": "smooth", "key": "smooth_period" }],
              "place": { "line": 3 }, "locked": null, "required": false },
        ])
    );
    assert_eq!(video["inputs"], json!([]));
    assert_eq!(
        video["outputs"],
        json!([
            { "name": "out", "default": true, "types": ["matrix"] },
            { "name": "raw", "default": false, "types": ["matrix"] },
        ])
    );
    assert_eq!(
        video["nodes"],
        json!([
            { "id": "receive", "type": "SacnUniverse", "planNodes": [] },
            { "id": "smooth", "type": "Smooth", "planNodes": [] },
        ])
    );
    assert_eq!(
        video["edges"],
        json!([{ "target": "smooth", "source": "receive", "sourceNode": "receive" }])
    );

    let outcome = client
        .gql(
            TYPE_EDITS,
            json!({ "v": graph["version"], "t": "VideoView",
                    "edits": [{ "renamePort": { "name": "raw", "newName": "direct" } }] }),
        )
        .await["previewEdits"]
        .clone();
    assert!(
        outcome["ok"] == true && outcome["refused"].is_null(),
        "{outcome}"
    );
    assert_eq!(outcome["nodesOfType"], json!(["right", "left"]));
    let names: Vec<String> = outcome["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            Path::new(c["path"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["rasl.conf", "room.conf"]);
    assert!(outcome["changes"][0]["diff"]
        .as_str()
        .unwrap()
        .contains("+    output direct receive;"));
    assert!(outcome["changes"][1]["diff"]
        .as_str()
        .unwrap()
        .contains("+node ConsoleSink sink2 { connect right.direct; }"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_type_edit_needs_graph_type_and_removing_a_used_type_is_refused() {
    let (_dir, client) = client_of("type-edits", TYPED).await;
    let version = client.version().await;
    let preview = |t: Value, edits: Value| {
        let client = &client;
        let version = version.clone();
        async move {
            client
                .gql(TYPE_EDITS, json!({ "v": version, "t": t, "edits": edits }))
                .await["previewEdits"]
                .clone()
        }
    };
    let unscoped = preview(
        Value::Null,
        json!([{ "removeParam": { "name": "smoothing" } }]),
    )
    .await;
    assert_eq!(
        unscoped["refused"],
        json!({ "index": 0, "message": "RemoveParam works on a graph type: send it with graphType" })
    );
    let used = preview(json!("VideoView"), json!([{ "removeGraphType": true }])).await;
    assert!(used["refused"]["message"]
        .as_str()
        .unwrap()
        .contains("graph VideoView is the type of 'left'"));
    let added = preview(
        json!("VideoView"),
        json!([
            { "addPort": { "kind": "OUTPUT", "name": "calm", "source": "smooth" } },
            { "setParam": { "name": "channels", "node": "receive", "key": "channels" } },
            { "renameGraphType": { "newName": "CameraView" } },
        ]),
    )
    .await;
    assert!(
        added["ok"] == true && added["nodesOfType"] == json!(["left"]),
        "{added}"
    );
    let diff = added["changes"][0]["diff"].as_str().unwrap();
    assert!(diff.contains("+    output calm smooth;"), "{diff}");
    assert!(
        diff.contains("+    param channels receive.channels;"),
        "{diff}"
    );
    assert!(
        diff.contains("+    node CameraView left { universe 7; smoothing 250ms; }"),
        "{diff}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_frames_are_the_included_files_that_hold_nodes() {
    let dir = Dir::new("frames");
    let root = dir.write(
        "rasl.conf",
        &format!("@include \"lib.conf\";\n{CONFIG}@include \"floor/hall.conf\";\n"),
    );
    dir.write(
        "lib.conf",
        "@snippet tap $name { node ConsoleSink $name { fps 1; connect minute; } }\n",
    );
    dir.write(
        "floor/hall.conf",
        "@include \"lamp.conf\";\ngraph { @use tap hall; }\n",
    );
    dir.write(
        "floor/lamp.conf",
        "graph { node ConsoleSink lamp { fps 1; connect minute; } }\n",
    );
    let (hall, lamp) = (dir.path("floor/hall.conf"), dir.path("floor/lamp.conf"));
    let client = Client::new(&root, true).await;
    let graph = client
        .gql(
            "{ configGraph { nodes { id frame } frames { id label path parent } } }",
            json!({}),
        )
        .await["configGraph"]
        .clone();
    let inner = format!("{hall}|{lamp}");
    assert_eq!(
        graph["frames"],
        json!([
            { "id": hall, "label": "hall.conf", "path": hall, "parent": null },
            { "id": inner, "label": "lamp.conf", "path": lamp, "parent": hall },
        ])
    );
    assert_eq!(
        graph["nodes"],
        json!([
            { "id": "minute", "frame": null },
            { "id": "sink", "frame": null },
            { "id": "lamp", "frame": inner },
            { "id": "hall", "frame": hall },
        ])
    );
}

const NESTED: &str = "\
graph Fade {
    param period smooth.smooth_period;
    input level;
    node Smooth smooth { smooth_period 1s; connect level input; }
    output out smooth;
}
graph Pair {
    input level;
    node Fade first { connect level; }
    output out first;
}
graph {
    node Waveform wave { output_channels 3; fps 2; }
    node Fade near { period 250ms; connect wave; }
    node Fade far { connect wave; }
    node Pair pair { connect wave; }
    node ConsoleSink sink { connect near; }
}
";

const INNER: &str = "
{ configGraph { nodes { id within inner {
    nodes { id type within locked planNodes settings { key values locked } inputs { name } outputs { name } }
    edges { target sourceNode sourcePort targetPort locked }
    ports { within kind name node port }
} } } }
";

#[tokio::test(flavor = "multi_thread")]
async fn test_each_node_of_a_graph_type_has_its_own_inner_graph() {
    let (_dir, client) = client_of("inner", NESTED).await;
    let graph = client.gql(INNER, json!({})).await["configGraph"].clone();
    let node = |id: &str| {
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .unwrap()
            .clone()
    };
    assert!(node("wave")["inner"].is_null() && node("sink")["inner"].is_null());
    assert!(node("near")["within"].is_null());
    let near = node("near")["inner"].clone();
    let lock = "is inside near (graph type Fade): edit the type's graph";
    assert_eq!(
        near["nodes"],
        json!([
            { "id": "near/level", "type": "input", "within": "near", "locked": lock,
              "planNodes": ["near/level"], "settings": [],
              "inputs": [{ "name": "in" }], "outputs": [{ "name": "out" }] },
            { "id": "near/smooth", "type": "Smooth", "within": "near", "locked": lock,
              "planNodes": ["near/smooth"],
              // this node's own setting, applied through the type's param line
              "settings": [{ "key": "smooth_period", "values": "250ms", "locked": lock }],
              "inputs": [{ "name": "input" }, { "name": "reset" }, { "name": "rate" }],
              "outputs": [{ "name": "output" }] },
        ])
    );
    assert_eq!(
        near["edges"],
        json!([{ "target": "near/smooth", "sourceNode": "near/level", "sourcePort": "out",
                 "targetPort": "input", "locked": lock }])
    );
    assert_eq!(
        near["ports"],
        json!([
            { "within": "near", "kind": "INPUT", "name": "level", "node": "near/level", "port": "in" },
            { "within": "near", "kind": "OUTPUT", "name": "out", "node": "near/smooth", "port": "output" },
        ])
    );
    // Another node of the same type: its own ids and its own values
    let far = node("far")["inner"].clone();
    let ids: Vec<&str> = far["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["far/level", "far/smooth"]);
    assert_eq!(
        far["nodes"][1]["settings"],
        json!([{ "key": "smooth_period", "values": "1s",
                 "locked": "is inside far (graph type Fade): edit the type's graph" }])
    );

    let pair = node("pair")["inner"].clone();
    let within: Vec<(&str, &str)> = pair["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n["within"].as_str().unwrap()))
        .collect();
    assert_eq!(
        within,
        [
            ("pair/level", "pair"),
            ("pair/first", "pair"),
            ("pair/first/level", "pair/first"),
            ("pair/first/smooth", "pair/first"),
        ]
    );
    assert_eq!(
        pair["nodes"][1]["planNodes"],
        json!(["pair/first/level", "pair/first/smooth"])
    );
    let edges: Vec<(&str, &str, &str)> = pair["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["sourceNode"].as_str().unwrap(),
                e["target"].as_str().unwrap(),
                e["targetPort"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        edges,
        [
            ("pair/first/level", "pair/first/smooth", "input"),
            ("pair/level", "pair/first", "level"),
        ]
    );
    // An output reads an inner node of a graph type: its port leads one level further in
    assert!(pair["ports"].as_array().unwrap().contains(&json!(
        { "within": "pair", "kind": "OUTPUT", "name": "out", "node": "pair/first", "port": "out" }
    )));
}

// -- CSRF ------------------------------------------------------------------------------

/// A mutation in a `GET` URL is refused with 400 and writes nothing, as Python's
/// (strawberry's words); a query by `GET` is still answered.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_mutation_by_get_is_refused() {
    let (_dir, client) = client("csrf-get").await;
    let version = client.version().await;
    let mutation = format!(
        "mutation {{ applyEdits(baseVersion: \"{version}\", edits: [{{ removeNode: {{ id: \"sink\" }} }}]) {{ ok }} }}"
    );
    let path = format!("/graphql?query={}", percent(&mutation));
    let (code, body) = common::request(client.addr, "GET", &path, "text/plain", "").await;
    assert_eq!(
        (code, body.as_str()),
        (400, "mutations are not allowed when using GET")
    );
    // Named among others: the operation the request selects is what counts (async-graphql
    // reads the name from `operation_name` in a URL, where Python reads `operationName`)
    let named = format!("query look {{ nodeTypes {{ name }} }} {mutation}").replacen(
        "mutation {",
        "mutation edit {",
        1,
    );
    let path = format!("/graphql?query={}&operation_name=edit", percent(&named));
    let (code, body) = common::request(client.addr, "GET", &path, "text/plain", "").await;
    assert_eq!(code, 400, "{body}");
    assert_eq!(client.text(), CONFIG);

    let path = format!("/graphql?query={}&operation_name=look", percent(&named));
    let (code, body) = common::request(client.addr, "GET", &path, "text/plain", "").await;
    assert_eq!(code, 200, "{body}");
    let path = format!("/graphql?query={}", percent("{ configGraph { version } }"));
    let (code, body) = common::request(client.addr, "GET", &path, "text/plain", "").await;
    assert_eq!(code, 200, "{body}");
    assert!(body.contains(&version), "{body}");
}

/// A `POST` that is not JSON (multipart, a form, plain text: what another site's page can
/// send without asking) is refused with 400 and writes nothing, as Python's.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_post_that_is_not_json_is_refused() {
    let (_dir, client) = client("csrf-post").await;
    let version = client.version().await;
    let operations = json!({
        "query": format!(
            "mutation {{ applyEdits(baseVersion: \"{version}\", edits: [{{ removeNode: {{ id: \"sink\" }} }}]) {{ ok }} }}"
        )
    })
    .to_string();
    let multipart = format!(
        "--b\r\nContent-Disposition: form-data; name=\"operations\"\r\n\r\n{operations}\r\n\
         --b\r\nContent-Disposition: form-data; name=\"map\"\r\n\r\n{{}}\r\n--b--\r\n"
    );
    for (content_type, body) in [
        ("multipart/form-data; boundary=b", multipart.as_str()),
        ("text/plain", operations.as_str()),
        (
            "application/x-www-form-urlencoded",
            "query=mutation%20%7B%20x%20%7D",
        ),
    ] {
        let (code, answer) =
            common::request(client.addr, "POST", "/graphql", content_type, body).await;
        assert_eq!(
            (code, answer.as_str()),
            (400, "Unsupported content type"),
            "{content_type}"
        );
    }
    assert_eq!(client.text(), CONFIG);
    // The same mutation as JSON is a mutation
    let (code, body) = common::request(
        client.addr,
        "POST",
        "/graphql",
        "application/json",
        &operations,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_ne!(client.text(), CONFIG);
}

/// `text` for a URL's query string: every byte but an unreserved one percent-encoded.
fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_clock_rate_edit_writes_the_show_clock_and_its_source() {
    let (_dir, client) = client("clock-rate").await;
    let sources = "{ configGraph { clockSources { graph rate writtenAt type node } } }";
    assert_eq!(
        client.gql(sources, json!({})).await["configGraph"]["clockSources"],
        json!([{ "graph": "", "rate": 1.0, "writtenAt": "NOWHERE", "type": null, "node": null }])
    );

    let v = client.version().await;
    let reply = client
        .apply(&v, json!([{ "setClockRate": { "rate": "0.5" } }]))
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(
        client
            .text()
            .contains("    clock {\n        rate 0.5;\n    }\n"),
        "{}",
        client.text()
    );
    assert_eq!(
        client.gql(sources, json!({})).await["configGraph"]["clockSources"],
        json!([{ "graph": "", "rate": 0.5, "writtenAt": "GRAPH", "type": null, "node": null }])
    );

    let v = client.version().await;
    let reply = client.apply(&v, json!([{ "removeClockRate": {} }])).await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(!client.text().contains("rate 0.5"), "{}", client.text());

    // A clock block on a node that is not a nested graph is refused, as in a file by hand
    let v = client.version().await;
    let reply = client
        .apply(
            &v,
            json!([{ "setClockInput": { "node": "sink", "source": "minute" } }]),
        )
        .await;
    assert_eq!(reply["ok"], false, "{reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("is a node type, not a graph type"),
        "{message}"
    );
}

const PREVIEW: &str = "mutation($input: PreviewInput!) { previewFrames(input: $input) {
    outcome { ok version conflict refused { index message } error { message } }
    stopped reason times outputs { output seekability payloadType frames } } }";

const WAVES: &str = "\
graph {
    node Waveform wave { output_channels 1; fps 10; frequency_hz 0.25; }
    node Smooth soft { smooth_period 1s; connect wave input; }
    node ConsoleSink sink { fps 1; connect soft; }
}
";

/// `previewFrames` gives a seekable output's frames for the saved files, other frames with
/// an unsaved edit (nothing written), and for a forward-only or unknown output why not.
#[tokio::test(flavor = "multi_thread")]
async fn test_preview_frames_of_the_saved_files_and_an_unsaved_edit() {
    let (_dir, client) = client_of("preview", WAVES).await;
    let version = client.version().await;
    let input = |edits: Value| {
        json!({ "input": {
            "baseVersion": version, "edits": edits,
            "outputs": ["wave.out", "soft.output", "nope.out"],
            "from": 0.0, "to": 2.0, "samples": 5,
        } })
    };
    let saved = client.gql(PREVIEW, input(json!([]))).await["previewFrames"].clone();
    assert_eq!(saved["outcome"]["ok"], true, "{saved}");
    assert_eq!(saved["outcome"]["version"], json!(version));
    assert_eq!(saved["stopped"], Value::Null);
    assert_eq!(saved["times"], json!([0.0, 0.5, 1.0, 1.5, 2.0]));
    let wave = &saved["outputs"][0];
    assert_eq!(wave["output"], "wave.out");
    assert_eq!(wave["seekability"], "SEEKABLE");
    assert_eq!(wave["payloadType"], "matrix", "{wave}");
    assert_eq!(wave["frames"].as_array().unwrap().len(), 5, "{wave}");
    assert_eq!(saved["outputs"][1]["seekability"], "FORWARD_ONLY");
    assert_eq!(saved["outputs"][1]["frames"], Value::Null);
    assert_eq!(saved["outputs"][2]["seekability"], "UNKNOWN_OUTPUT");

    let faster =
        json!([{ "setSetting": { "node": "wave", "key": "frequency_hz", "values": "1" } }]);
    let edited = client.gql(PREVIEW, input(faster)).await["previewFrames"].clone();
    assert_eq!(edited["outcome"]["ok"], true, "{edited}");
    assert_ne!(edited["outputs"][0]["frames"], wave["frames"], "{edited}");
    assert_eq!(client.text(), WAVES, "a preview writes nothing");

    let refused = json!([{ "removeNode": { "id": "ghost" } }]);
    let answer = client.gql(PREVIEW, input(refused)).await["previewFrames"].clone();
    assert_eq!(answer["outcome"]["ok"], false);
    assert_eq!(answer["outcome"]["refused"]["index"], 0, "{answer}");

    let stale = json!({ "input": {
        "baseVersion": "0", "outputs": ["wave.out"], "from": 0.0, "to": 1.0, "samples": 2,
    } });
    let answer = client.gql(PREVIEW, stale).await["previewFrames"].clone();
    assert_eq!(answer["outcome"]["ok"], false);
    assert!(answer["outcome"]["conflict"].is_string(), "{answer}");
}

/// Without a watched config there is nothing to preview: refused, as edits are.
#[tokio::test(flavor = "multi_thread")]
async fn test_without_a_watched_config_nothing_is_previewed() {
    let dir = Dir::new("preview-unwatched");
    let root = dir.write("rasl.conf", WAVES);
    let client = Client::new(&root, false).await;
    let answer = client
        .gql(
            PREVIEW,
            json!({ "input": {
                "baseVersion": "v", "outputs": ["wave.out"], "from": 0.0, "to": 1.0, "samples": 2,
            } }),
        )
        .await["previewFrames"]
        .clone();
    assert_eq!(
        answer["outcome"]["refused"]["message"],
        "Editing needs a watched config: rasl runs with --no-watch"
    );
}

/// One frame of 3,600 floats: 600 samples of it pass the preview's 8 MiB.
fn too_large_config() -> String {
    let wide = (0..3600)
        .map(|i| format!("{i}.0"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "graph {{\n    node literal big matrix [[{wide}]];\n    \
         node ConsoleSink out {{ fps 10; connect big; }}\n}}\n"
    )
}

/// A preview whose frames pass the size limit answers `TOO_LARGE` with its reason.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_preview_too_large_is_stopped_too_large() {
    let (_dir, client) = client_of("preview-too-large", &too_large_config()).await;
    let version = client.version().await;
    let answer = client
        .gql(
            PREVIEW,
            json!({ "input": {
                "baseVersion": version, "outputs": ["big.out"], "from": 0.0, "to": 10.0,
                "samples": 600,
            } }),
        )
        .await["previewFrames"]
        .clone();
    assert_eq!(answer["stopped"], "TOO_LARGE", "{answer}");
    assert!(answer["reason"].is_string(), "{answer}");
    assert_eq!(answer["outputs"], json!([]), "{answer}");
}

/// Saved files behind a gate: each draft says it has begun, then waits for one release.
struct Gated {
    files: rasl_preview::SavedFiles,
    entered: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Gated {
    fn wait(&self) {
        let _ = self.entered.lock().unwrap().send(());
        let _ = self.release.lock().unwrap().recv();
    }
}

impl DraftSource for Gated {
    fn saved(&self, base: &str) -> Result<rasl_preview::Draft, rasl_preview::DraftError> {
        self.wait();
        self.files.saved(base)
    }
    fn edited(
        &self,
        base: &str,
        edits: &[rasl_config::edit::Edit],
    ) -> Result<rasl_preview::Draft, rasl_preview::DraftError> {
        self.wait();
        self.files.edited(base, edits)
    }
}

/// `WAVES` served with its preview behind a gate: the server, a receiver told as each draft
/// begins, and the sender that lets one through.
async fn gated_client(
    name: &str,
    wrap: impl FnOnce(axum::Router) -> axum::Router,
) -> (
    Dir,
    Client,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let dir = Dir::new(name);
    let root = dir.write("rasl.conf", WAVES);
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let gated = Gated {
        files: rasl_preview::SavedFiles { root: root.clone() },
        entered: std::sync::Mutex::new(entered_tx),
        release: std::sync::Mutex::new(release_rx),
    };
    let client = Client::serve(&root, Some(Arc::new(gated)), wrap).await;
    (dir, client, entered, release)
}

/// Wait (off the async threads) until the gate says a draft has begun.
async fn entered(entered: std::sync::mpsc::Receiver<()>) -> std::sync::mpsc::Receiver<()> {
    tokio::task::spawn_blocking(move || {
        entered
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a draft begins within 10 s");
        entered
    })
    .await
    .unwrap()
}

fn wave_preview(version: &str) -> Value {
    json!({ "input": {
        "baseVersion": version, "outputs": ["wave.out"], "from": 0.0, "to": 1.0, "samples": 2,
    } })
}

/// `previewFrames` of `input` asked on a task of its own: its answer.
fn spawn_preview(addr: SocketAddr, input: Value) -> tokio::task::JoinHandle<Value> {
    tokio::spawn(async move { gql_at(addr, PREVIEW, input).await["previewFrames"].clone() })
}

/// A preview waiting behind a running one, which a newer request takes the place of, is
/// answered `CANCELLED`; the running one and the newer are previewed.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_waiting_preview_superseded_is_cancelled() {
    let (_dir, client, gate, release) = gated_client("preview-superseded", |r| r).await;
    let version = client.version().await;
    let ask = || spawn_preview(client.addr, wave_preview(&version));
    let running = ask();
    let _gate = entered(gate).await;
    // The worker holds the first: of the next two, the one submitted first waits and the
    // other takes its place, which answers the waiting one at once
    let (mut first, mut second) = (ask(), ask());
    let (cancelled, other) = tokio::select! {
        a = &mut first => (a.unwrap(), second),
        b = &mut second => (b.unwrap(), first),
    };
    assert_eq!(cancelled["stopped"], "CANCELLED", "{cancelled}");
    assert!(cancelled["reason"].is_string(), "{cancelled}");
    assert_eq!(cancelled["outcome"]["ok"], false, "{cancelled}");
    release.send(()).unwrap();
    release.send(()).unwrap();
    assert_eq!(running.await.unwrap()["outcome"]["ok"], true);
    assert_eq!(other.await.unwrap()["outcome"]["ok"], true);
}

/// How many preview jobs the worker dropped because their caller left: counted from its
/// `preview_cancelled` log line, on every thread (this test binary's one subscriber).
fn cancelled_jobs() -> usize {
    static CANCELLED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    struct Counter;
    impl tracing::Subscriber for Counter {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Named(bool);
            impl tracing::field::Visit for Named {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" && format!("{value:?}") == "preview_cancelled" {
                        self.0 = true;
                    }
                }
            }
            let mut named = Named(false);
            event.record(&mut named);
            if named.0 {
                CANCELLED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(Counter)
            .expect("the one subscriber of this test binary");
    });
    CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Rings `gone` when a request's handler is dropped before it answers.
async fn watch_drops(
    axum::extract::State(gone): axum::extract::State<Arc<tokio::sync::Notify>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    struct Unanswered(Arc<tokio::sync::Notify>, bool);
    impl Drop for Unanswered {
        fn drop(&mut self) {
            if !self.1 {
                self.0.notify_one();
            }
        }
    }
    let mut guard = Unanswered(gone, false);
    let response = next.run(request).await;
    guard.1 = true;
    response
}

/// A client that leaves while its preview runs: the server drops the request's handler,
/// and with it the preview job, which the worker then stops (`preview_cancelled`) instead
/// of finishing; the next preview runs as usual.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_client_that_leaves_stops_its_preview() {
    use tokio::io::AsyncWriteExt;
    let before = cancelled_jobs();
    let gone = Arc::new(tokio::sync::Notify::new());
    let watch = Arc::clone(&gone);
    let (_dir, client, gate, release) = gated_client("preview-left", move |router| {
        router.layer(axum::middleware::from_fn_with_state(watch, watch_drops))
    })
    .await;
    let version = client.version().await;
    let body = json!({ "query": PREVIEW, "variables": wave_preview(&version) }).to_string();
    let mut stream = tokio::net::TcpStream::connect(client.addr).await.unwrap();
    let request = format!(
        "POST /graphql HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        client.addr,
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let gate = entered(gate).await;
    drop(stream);
    tokio::time::timeout(std::time::Duration::from_secs(10), gone.notified())
        .await
        .expect("the server drops the handler of a request whose client left");
    release.send(()).unwrap();
    // The worker takes the next job only after it has dropped the first
    let next = spawn_preview(client.addr, wave_preview(&version));
    let _gate = entered(gate).await;
    release.send(()).unwrap();
    assert_eq!(next.await.unwrap()["outcome"]["ok"], true);
    assert_eq!(cancelled_jobs(), before + 1);
}
