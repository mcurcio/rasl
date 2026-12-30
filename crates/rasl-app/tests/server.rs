//! The web server (Python's `tests/app/server/test_app.py` and `test_graphql_api.py`): its
//! schema serves all of Python's (`crates/rasl-app/schema.graphql`) and adds the live parts, and a
//! server on an ephemeral
//! port over a running graph answers `/health`, GraphQL queries and a `graphql-transport-ws`
//! subscription.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_graphql::parser::types::{
    InputValueDefinition, ServiceDocument, TypeKind, TypeSystemDefinition,
};
use common::{connect, receive, send};
use futures_util::StreamExt;
use rasl_app::engine::Engine;
use rasl_app::server::{self, AppState};
use rasl_config::reload::{publisher, Changes, FilesWriter, ReloadProblem, RunningWriter, Status};
use rasl_config::{ConfigError, Load};
use rasl_runtime::clock::Sleep;
use rasl_runtime::{Clock, RuntimeHandle, ShowMode};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;

// -- the schema ------------------------------------------------------------------------

/// An input value: `name: Type = default`.
fn input_value(v: &InputValueDefinition) -> String {
    let default = v
        .default_value
        .as_ref()
        .map(|d| format!(" = {}", d.node))
        .unwrap_or_default();
    format!("{}: {}{default}", v.name.node, v.ty.node)
}

/// A type or directive of a schema: its kind with its directives and description, and its
/// members (fields with their arguments and type, input fields with their defaults, enum
/// values; each with its description), in written order.
type Definition = (String, Vec<String>);

/// A schema as one [`Definition`] per type and directive, keyed by name. The printer's
/// choices are left out: the order types are printed in, whitespace, the `schema { ... }`
/// block when its roots are named `Query`, `Mutation` and `Subscription`, and the definitions
/// of the directives every GraphQL schema has (`@skip`, `@include`, `@deprecated`,
/// `@specifiedBy`); a directive definition's description is left out too.
fn canonical(sdl: &str) -> BTreeMap<String, Definition> {
    let doc: ServiceDocument = async_graphql::parser::parse_schema(sdl).expect("SDL parses");
    let mut out = BTreeMap::new();
    for def in doc.definitions {
        match def {
            TypeSystemDefinition::Schema(schema) => {
                let s = schema.node;
                let named = |t: Option<async_graphql::Positioned<async_graphql::Name>>, want| {
                    t.is_none_or(|n| n.node.as_str() == want)
                };
                assert!(
                    named(s.query, "Query")
                        && named(s.mutation, "Mutation")
                        && named(s.subscription, "Subscription"),
                    "the root types are named Query, Mutation and Subscription"
                );
            }
            TypeSystemDefinition::Directive(d) => {
                let d = d.node;
                if ["skip", "include", "deprecated", "specifiedBy"].contains(&d.name.node.as_str())
                {
                    continue;
                }
                let args: Vec<String> = d.arguments.iter().map(|a| input_value(&a.node)).collect();
                let locations: Vec<String> = d
                    .locations
                    .iter()
                    .map(|l| format!("{:?}", l.node))
                    .collect();
                out.insert(
                    format!("@{}", d.name.node),
                    (
                        format!("({}) on {}", args.join(", "), locations.join(" | ")),
                        Vec::new(),
                    ),
                );
            }
            TypeSystemDefinition::Type(t) => {
                let t = t.node;
                let description = t.description.map(|d| d.node).unwrap_or_default();
                let directives: Vec<String> = t
                    .directives
                    .iter()
                    .map(|d| {
                        let args: Vec<String> = d
                            .node
                            .arguments
                            .iter()
                            .map(|(n, v)| format!("{}: {}", n.node, v.node))
                            .collect();
                        format!("@{}({})", d.node.name.node, args.join(", "))
                    })
                    .collect();
                let (kind, members): (&str, Vec<String>) = match t.kind {
                    TypeKind::Scalar => ("scalar", Vec::new()),
                    TypeKind::Object(o) => (
                        "type",
                        o.fields
                            .iter()
                            .map(|f| {
                                let f = &f.node;
                                let args: Vec<String> =
                                    f.arguments.iter().map(|a| input_value(&a.node)).collect();
                                let desc = f.description.as_ref().map(|d| d.node.as_str());
                                format!(
                                    "{}({}): {} {desc:?}",
                                    f.name.node,
                                    args.join(", "),
                                    f.ty.node
                                )
                            })
                            .collect(),
                    ),
                    TypeKind::InputObject(i) => (
                        "input",
                        i.fields.iter().map(|f| input_value(&f.node)).collect(),
                    ),
                    TypeKind::Enum(e) => (
                        "enum",
                        e.values
                            .iter()
                            .map(|v| v.node.value.node.to_string())
                            .collect(),
                    ),
                    TypeKind::Interface(_) => ("interface", Vec::new()),
                    TypeKind::Union(u) => (
                        "union",
                        u.members.iter().map(|m| m.node.to_string()).collect(),
                    ),
                };
                out.insert(
                    t.name.node.to_string(),
                    (
                        format!("{kind} {} {description:?}", directives.join(" ")),
                        members,
                    ),
                );
            }
        }
    }
    out
}

/// What the Rust server serves beyond Python's schema: the live clocks, clock commands and
/// node events, where the files write each clock's rate (with its edits), the reload's change
/// events and the editor's preview.
const ADDED: &[&str] = &[
    "ChangeEvent",
    "Clock",
    "ClockCommandInput",
    "ClockRefusal",
    "ClockReply",
    "ClockSource",
    "ConfigGraph.clockSources",
    "Counter",
    "EaseInput",
    "EditInput.removeClockInput",
    "EditInput.removeClockRate",
    "EditInput.setClockInput",
    "EditInput.setClockRate",
    "Mutation.clock",
    "Mutation.previewFrames",
    "NeedsRestartEvent",
    "NodeCounts",
    "NodeEvent",
    "NodeEventKind",
    "NodeState",
    "PreviewInput",
    "PreviewOutcome",
    "PreviewOutput",
    "PreviewStop",
    "RateHome",
    "RefusedProblem",
    "ReloadFailedEvent",
    "ReloadProblem",
    "ReloadedEvent",
    "RemoveClockInputInput",
    "RemoveClockRateInput",
    "RuntimeStoppedProblem",
    "SavedEvent",
    "Seekability",
    "SetClockInputInput",
    "SetClockRateInput",
    "SetRateInput",
    "SettledEvent",
    "StatusEvent",
    "Subscription.changeEvents",
    "Subscription.clocks",
    "Subscription.nodeEvents",
    "SupersededEvent",
    "UnreadableProblem",
    "UpdateSummary",
];

/// Everything Python's server serves, the Rust server serves the same, so the web UI's
/// queries stay valid against either; what it adds is [`ADDED`], and nothing else.
#[test]
fn test_the_schema_serves_all_of_pythons_and_adds_only_the_live_parts() {
    let recorded_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema.graphql");
    let recorded = std::fs::read_to_string(&recorded_path).expect("the recorded schema");
    let (want, got) = (canonical(&recorded), canonical(&server::sdl()));
    let mut differences = Vec::new();
    let mut added = Vec::new();
    for (name, (head, members)) in &got {
        let Some((want_head, want_members)) = want.get(name) else {
            added.push(name.clone());
            continue;
        };
        if head != want_head {
            differences.push(format!(
                "{name}\n  recorded: {want_head}\n  served:   {head}"
            ));
        }
        for member in members {
            if !want_members.contains(member) {
                let field = member.split(['(', ':']).next().unwrap_or(member);
                added.push(format!("{name}.{field}"));
            }
        }
    }
    for (name, (_, members)) in &want {
        match got.get(name) {
            None => differences.push(format!("{name} is not served")),
            Some((_, served)) => differences.extend(
                members
                    .iter()
                    .filter(|m| !served.contains(m))
                    .map(|m| format!("{name}: {m} is not served as recorded")),
            ),
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    added.sort();
    assert_eq!(added, ADDED);
}

// -- a server over a running graph -----------------------------------------------------

const CONFIG: &str = "graph {\n    node literal a matrix [[1.0]];\n    \
                      node ConsoleSink out { fps 20; connect a; }\n}\n";

/// Real time from 1 s, which a test can stop (a sleep that starts while it is halted never
/// ends: nothing ticks) and move on (as a show that hangs for that long would see it).
#[derive(Debug)]
struct Haltable {
    start: Instant,
    skipped: Mutex<f64>,
    halted: AtomicBool,
}

impl Haltable {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            skipped: Mutex::new(0.0),
            halted: AtomicBool::new(false),
        })
    }

    fn halt(&self) {
        self.halted.store(true, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.halted.store(false, Ordering::SeqCst);
    }

    fn skip(&self, seconds: f64) {
        *self.skipped.lock().unwrap() += seconds;
    }
}

impl Clock for Haltable {
    fn now(&self) -> f64 {
        1.0 + self.start.elapsed().as_secs_f64() + *self.skipped.lock().unwrap()
    }

    fn sleep_until(&self, deadline: f64) -> Sleep {
        if self.halted.load(Ordering::SeqCst) {
            return Box::pin(std::future::pending());
        }
        let wait = Duration::from_secs_f64((deadline - self.now()).max(0.0));
        Box::pin(tokio::time::sleep(wait))
    }
}

/// How a test server runs.
#[derive(Default)]
struct Setup {
    /// The config is watched (STATUS names its file, and the test holds its writers).
    watched: bool,
    /// The show runs inline on this clock, not on the show thread.
    clock: Option<Arc<Haltable>>,
}

/// A server on an ephemeral port over `CONFIG` running on the show thread. Stop it with
/// [`Served::stop`].
struct Served {
    addr: SocketAddr,
    handle: RuntimeHandle,
    /// The publisher's writers, when the config is watched: the test plays the reload.
    writers: Option<(FilesWriter, RunningWriter)>,
    /// What the server reads.
    changes: Changes,
    run: std::thread::JoinHandle<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Served {
    async fn start(name: &str) -> Self {
        Self::start_with(name, Setup::default()).await
    }

    async fn start_with(name: &str, setup: Setup) -> Self {
        let dir = std::env::temp_dir().join(format!("rasl-server-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.conf");
        std::fs::write(&path, CONFIG).unwrap();
        let engine = Engine::load(&path).expect("the config loads");
        std::fs::remove_dir_all(&dir).unwrap();

        let status = Status {
            watching: setup.watched.then_some(path),
            files: Some(engine.version.clone()),
            running: engine.version.clone(),
            last_reload: None,
            restart_changes: Vec::new(),
            graph: Arc::new(engine.running().expect("rates")),
            settled: true,
        };
        let (changes, writers) = if setup.watched {
            let (files, running, changes) = publisher(status);
            (changes, Some((files, running)))
        } else {
            (Changes::fixed(status), None)
        };
        let (clock, show) = match setup.clock {
            Some(clock) => (Some(clock as Arc<dyn Clock>), ShowMode::Inline),
            None => (None, ShowMode::default()),
        };
        let (mut runtime, _updater) = engine.into_runtime(clock, show).expect("a runtime");
        let handle = runtime.handle();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = server::router(AppState::new(runtime.handle(), changes.clone()), None);
        let server = tokio::spawn(server::serve(listener, router, std::future::pending()));
        // The run's future is not Send: it gets a thread of its own, as `rasl` runs it on main
        let run = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(runtime.run())
                .expect("runs");
        });
        Self {
            addr,
            handle,
            writers,
            changes,
            run,
            server,
        }
    }

    async fn stop(self) {
        self.handle.stop();
        let run = self.run;
        tokio::task::spawn_blocking(move || run.join())
            .await
            .unwrap()
            .expect("the run ends");
        self.server.abort();
    }

    /// Wait (up to 10 s) until the published statistics count `ticks` ticks.
    async fn ticked(&self, ticks: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.handle.stats().timing.total_ticks < ticks {
            assert!(Instant::now() < deadline, "no {ticks} ticks within 10 s");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// One HTTP/1.1 request with a JSON body; the status code and body.
    async fn http(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, String) {
        let body = body.map(Value::to_string).unwrap_or_default();
        common::request(self.addr, method, path, "application/json", &body).await
    }

    /// A GraphQL query by POST; its `data`, after checking it has no errors.
    async fn query(&self, query: &str) -> Value {
        let (code, body) = self
            .http("POST", "/graphql", Some(&json!({ "query": query })))
            .await;
        assert_eq!(code, 200, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        assert!(response.get("errors").is_none(), "{response}");
        response["data"].clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_health_and_graphql_are_served() {
    let served = Served::start("served").await;
    served.ticked(3).await;

    let (code, body) = served.http("GET", "/health", None).await;
    assert_eq!(code, 200, "{body}");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["status"], "ok");
    assert!(health["tick_count"].as_u64().unwrap() >= 1, "{health}");
    // One driver at 20 Hz: ten periods is under the minimum
    assert_eq!(health["stall_after_seconds"], 5.0);
    assert_eq!(health["disabled_nodes"], json!([]));
    assert_eq!(health["last_reload_ok"], Value::Null);

    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_metrics_are_served_as_prometheus_text() {
    let served = Served::start("prometheus").await;
    served.ticked(2).await;
    let (code, body) = served.http("GET", "/metrics", None).await;
    assert_eq!(code, 200);
    assert!(
        body.contains(
            "rasl_node_pull_seconds_count{node=\"out\",type=\"ConsoleSinkNode\",graph=\"\",graph_type=\"\"} "
        ),
        "{body}"
    );
    assert!(body.contains("rasl_health{status=\"ok\"} 1\n"), "{body}");
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_health_reports_the_ticks_run() {
    let served = Served::start("ticks").await;
    served.ticked(3).await;
    let data = served
        .query("{ health { status tickCount uptimeSeconds lastTickAgeSeconds disabledNodes } }")
        .await;
    let health = &data["health"];
    assert_eq!(health["status"], "ok");
    assert!(health["tickCount"].as_i64().unwrap() > 0);
    assert!(health["uptimeSeconds"].as_f64().unwrap() >= 0.0);
    assert!(health["lastTickAgeSeconds"].as_f64().unwrap() < 5.0);
    assert_eq!(health["disabledNodes"], json!([]));
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_graph_lists_the_nodes_and_edges_of_the_plan() {
    let served = Served::start("graph").await;
    let data = served
        .query(
            "{ graph { nodes { id type inputs outputs } \
             edges { source sourcePort target targetPort } topologicalOrder } }",
        )
        .await;
    let graph = &data["graph"];
    assert_eq!(graph["topologicalOrder"], json!(["a", "out"]));
    let ids: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a", "out"]);
    assert_eq!(graph["nodes"][1]["type"], "ConsoleSinkNode");
    assert_eq!(graph["nodes"][1]["inputs"], json!(["dmx"]));
    assert_eq!(
        graph["edges"],
        json!([{ "source": "a", "sourcePort": "out", "target": "out", "targetPort": "dmx" }])
    );
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_node_gives_one_node_with_its_edges_and_metrics() {
    let served = Served::start("node").await;
    served.ticked(2).await;
    // The statistics are published every 0.1 s
    tokio::time::sleep(Duration::from_millis(250)).await;
    let data = served
        .query(
            "{ node(nodeId: \"a\") { id type outputs edges { target targetPort } \
             metrics { nodeId handleCount successRate lastError } } }",
        )
        .await;
    let node = &data["node"];
    assert_eq!(node["id"], "a");
    assert_eq!(
        node["edges"],
        json!([{ "target": "out", "targetPort": "dmx" }])
    );
    assert_eq!(node["metrics"]["nodeId"], "a");
    assert!(node["metrics"]["handleCount"].as_i64().unwrap() >= 1);
    assert_eq!(node["metrics"]["successRate"], 1.0);
    assert_eq!(node["metrics"]["lastError"], Value::Null);
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_node_is_null_for_an_id_the_plan_does_not_have() {
    let served = Served::start("no-node").await;
    let data = served.query("{ node(nodeId: \"nope\") { id } }").await;
    assert_eq!(data["node"], Value::Null);
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_metrics_cover_every_pulled_node_at_the_current_unix_time() {
    let served = Served::start("metrics").await;
    served.ticked(2).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let data = served
        .query("{ metrics { timestamp nodes { nodeId handleCount } } }")
        .await;
    let timestamp = data["metrics"]["timestamp"].as_f64().unwrap();
    assert!((timestamp - before).abs() < 5.0, "{timestamp} vs {before}");
    let mut ids: Vec<&str> = data["metrics"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["nodeId"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["a", "out"]);
    served.stop().await;
}

/// The editor's part answers as Python's does without a watched config, and the palette's
/// lists come from the registries.
#[tokio::test(flavor = "multi_thread")]
async fn test_without_a_watched_config_nothing_is_editable() {
    let served = Served::start("editor").await;
    let data = served
        .query(
            "{ configGraph { path } nodeTypes { name aliases } payloadTypes { name takes } \
             previewNode(type: \"ConsoleSink\") { id type error planNodes } }",
        )
        .await;
    assert_eq!(data["configGraph"], Value::Null);
    let console = data["nodeTypes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ConsoleSink")
        .expect("ConsoleSink is listed by the name configs write");
    assert_eq!(console["aliases"], json!(["ConsoleSinkNode"]));
    let matrix = data["payloadTypes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "matrix")
        .expect("matrix");
    assert!(matrix["takes"].as_array().unwrap().contains(&json!("bool")));
    // Built on its own, as Python's: no watched config is needed
    assert_eq!(data["previewNode"]["planNodes"], json!(["preview"]));
    assert_eq!(data["previewNode"]["error"], Value::Null);

    let (code, body) = served
        .http(
            "POST",
            "/graphql",
            Some(&json!({
                "query": "mutation { applyEdits(baseVersion: \"v1\", \
                          edits: [{ removeNode: { id: \"a\" } }]) \
                          { ok version saved refused { index message } } }"
            })),
        )
        .await;
    assert_eq!(code, 200);
    let outcome = &serde_json::from_str::<Value>(&body).unwrap()["data"]["applyEdits"];
    assert_eq!(outcome["ok"], false);
    assert_eq!(outcome["version"], "v1");
    assert_eq!(outcome["saved"], json!([]));
    assert_eq!(
        outcome["refused"],
        json!({ "index": 0, "message": "Editing needs a watched config: rasl runs with --no-watch" })
    );
    served.stop().await;
}

/// A show that stops ticking is a stall: `GET /health` answers 503 once the graph's stall
/// threshold has passed since the last tick.
#[tokio::test(flavor = "multi_thread")]
async fn test_health_answers_503_once_ticks_stop() {
    let clock = Haltable::new();
    let served = Served::start_with(
        "stall",
        Setup {
            clock: Some(Arc::clone(&clock)),
            ..Setup::default()
        },
    )
    .await;
    served.ticked(3).await;
    let (code, body) = served.http("GET", "/health", None).await;
    assert_eq!(code, 200, "{body}");

    clock.halt();
    // The tick whose sleep had begun runs, and its statistics are published (every 0.1 s)
    tokio::time::sleep(Duration::from_millis(300)).await;
    clock.skip(10.0);
    let (code, body) = served.http("GET", "/health", None).await;
    assert_eq!(code, 503, "{body}");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["status"], "stalled", "{health}");
    assert_eq!(health["stall_after_seconds"], 5.0);
    assert!(
        health["last_tick_age_seconds"].as_f64().unwrap() >= 10.0,
        "{health}"
    );
    let data = served.query("{ health { status } }").await;
    assert_eq!(data["health"]["status"], "stalled");

    clock.resume();
    served.stop().await;
}

/// With a watched config, `configChanged` reports the last reload at once and again as each
/// reload ends.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_watched_config_reports_each_reload() {
    let served = Served::start_with(
        "watched",
        Setup {
            watched: true,
            ..Setup::default()
        },
    )
    .await;
    let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
    send(&mut socket, json!({ "type": "connection_init" })).await;
    assert_eq!(receive(&mut socket).await["type"], "connection_ack");
    send(
        &mut socket,
        json!({ "id": "1", "type": "subscribe", "payload": {
            "query": "subscription { configChanged { version lastReloadOk lastReloadError } }"
        }}),
    )
    .await;
    let first = receive(&mut socket).await;
    let version = first["payload"]["data"]["configChanged"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    // The files version: knobly's sha-256 of what the load read, as 64 hex digits
    assert_eq!(version.len(), 64, "{first}");
    assert!(version.bytes().all(|b| b.is_ascii_hexdigit()), "{first}");
    assert_eq!(
        first["payload"]["data"]["configChanged"],
        json!({ "version": version, "lastReloadOk": null, "lastReloadError": null }),
        "{first}"
    );
    let (files, running) = served.writers.as_ref().unwrap();
    // The root file becomes unreadable: STATUS says so at once, then its reload fails
    files.unreadable();
    let unreadable = receive(&mut socket).await;
    assert_eq!(
        unreadable["payload"]["data"]["configChanged"],
        json!({ "version": "", "lastReloadOk": null, "lastReloadError": null }),
        "{unreadable}"
    );
    let problem = ReloadProblem::Config(ConfigError::new("line 2: no such node", 2, None));
    let message = problem.to_string();
    running.reload_failed(None, problem);
    let failed = receive(&mut socket).await;
    assert_eq!(
        failed["payload"]["data"]["configChanged"],
        json!({ "version": "", "lastReloadOk": false, "lastReloadError": message }),
        "{failed}"
    );
    // /health reads the same STATUS
    let (code, body) = served.http("GET", "/health", None).await;
    assert_eq!(code, 200, "{body}");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["status"], "degraded", "{health}");
    assert_eq!(health["last_reload_ok"], false, "{health}");
    assert_eq!(health["last_reload_error"], json!(message), "{health}");
    // Files saved while the show still runs the first version: a reload that ends now
    // (the one still running the first) reports the files on disk, as Python does
    let Load::Loaded { version: saved, .. } =
        Load::of_texts(&[("c.conf", "graph { }\n")], "c.conf")
    else {
        panic!("the files load");
    };
    assert_ne!(saved.to_string(), version);
    files.saved(saved.clone());
    running.reloaded(
        served.changes.status().running.clone(),
        rasl_config::reload::UpdateSummary::default(),
        rasl_runtime::Generation::START,
        Arc::default(),
    );
    let fixed = receive(&mut socket).await;
    assert_eq!(
        fixed["payload"]["data"]["configChanged"],
        json!({ "version": saved.to_string(), "lastReloadOk": true, "lastReloadError": null }),
        "{fixed}"
    );
    let (_, body) = served.http("GET", "/health", None).await;
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["last_reload_ok"], true, "{health}");
    socket.close(None).await.unwrap();
    served.stop().await;
}

const CHANGE_EVENTS: &str = "subscription { changeEvents { __typename
    ... on StatusEvent { files running settled restartChanges
        lastFailure { __typename ... on ConfigProblem { message line } } }
    ... on SavedEvent { files }
    ... on ReloadedEvent { running update { added removed restarted updatedInPlace rerouted fadeSeconds } }
    ... on ReloadFailedEvent { files running problem { __typename ... on ConfigProblem { message line } } }
    ... on SupersededEvent { files }
    ... on NeedsRestartEvent { files changes }
    ... on SettledEvent { running } } }";

/// `changeEvents` gives STATUS first, then each step of every change as the reload's
/// publisher sends it: SAVED, RELOADED, SETTLED, a failure placed in the file, a superseded
/// version and the restart set.
#[tokio::test(flavor = "multi_thread")]
async fn test_change_events_give_status_then_each_step() {
    let served = Served::start_with(
        "changes",
        Setup {
            watched: true,
            ..Setup::default()
        },
    )
    .await;
    let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
    send(&mut socket, json!({ "type": "connection_init" })).await;
    assert_eq!(receive(&mut socket).await["type"], "connection_ack");
    send(
        &mut socket,
        json!({ "id": "1", "type": "subscribe", "payload": { "query": CHANGE_EVENTS } }),
    )
    .await;
    let event = |message: Value| message["payload"]["data"]["changeEvents"].clone();
    let started = served.changes.status().running.to_string();
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "StatusEvent", "files": started, "running": started,
                "settled": true, "restartChanges": [], "lastFailure": null })
    );
    let version = |text: &str| {
        let Load::Loaded { version, .. } = Load::of_texts(&[("c.conf", text)], "c.conf") else {
            panic!("the files load");
        };
        version
    };
    let (files, running) = served.writers.as_ref().unwrap();
    let v2 = version("graph { }\n");
    files.saved(v2.clone());
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "SavedEvent", "files": v2.to_string() })
    );
    let update = rasl_config::reload::UpdateSummary {
        removed: vec![Arc::from("a"), Arc::from("out")],
        fade_seconds: 2.0,
        ..Default::default()
    };
    running.reloaded(
        v2.clone(),
        update,
        rasl_runtime::Generation::START,
        Arc::default(),
    );
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "ReloadedEvent", "running": v2.to_string(), "update": {
            "added": [], "removed": ["a", "out"], "restarted": [], "updatedInPlace": [],
            "rerouted": [], "fadeSeconds": 2.0 } })
    );
    running.settled(v2.clone());
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "SettledEvent", "running": v2.to_string() })
    );
    // A version that does not build: the problem placed in the file, the show on v2
    let v3 = version("graph { node nope x; }\n");
    files.saved(v3.clone());
    receive(&mut socket).await;
    running.reload_failed(
        Some(v3.clone()),
        ReloadProblem::Config(ConfigError::new("no such node type", 1, None)),
    );
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "ReloadFailedEvent", "files": v3.to_string(),
                "running": v2.to_string(), "problem": {
                    "__typename": "ConfigProblem", "message": "no such node type", "line": 1 } })
    );
    files.superseded(v3.clone());
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "SupersededEvent", "files": v3.to_string() })
    );
    running.needs_restart(v2.clone(), vec!["changed ui port".to_owned()]);
    assert_eq!(
        event(receive(&mut socket).await),
        json!({ "__typename": "NeedsRestartEvent", "files": v2.to_string(),
                "changes": ["changed ui port"] })
    );
    // A second subscriber starts from STATUS now: the failure and the restart set
    let mut late = connect(served.addr, Some("graphql-transport-ws")).await;
    send(&mut late, json!({ "type": "connection_init" })).await;
    receive(&mut late).await;
    send(
        &mut late,
        json!({ "id": "1", "type": "subscribe", "payload": { "query": CHANGE_EVENTS } }),
    )
    .await;
    assert_eq!(
        event(receive(&mut late).await),
        json!({ "__typename": "StatusEvent", "files": v3.to_string(), "running": v2.to_string(),
                "settled": true, "restartChanges": ["changed ui port"], "lastFailure": {
                    "__typename": "ConfigProblem", "message": "no such node type", "line": 1 } })
    );
    socket.close(None).await.unwrap();
    late.close(None).await.unwrap();
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_fastapis_generated_api_pages_are_off() {
    let served = Served::start("pages").await;
    for path in ["/docs", "/redoc", "/openapi.json", "/docs/oauth2-redirect"] {
        assert_eq!(served.http("GET", path, None).await.0, 404, "{path}");
    }
    served.stop().await;
}

// -- the subscription ------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn test_the_metrics_stream_emits_a_snapshot_at_once() {
    let served = Served::start("stream").await;
    let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
    send(&mut socket, json!({ "type": "connection_init" })).await;
    assert_eq!(receive(&mut socket).await["type"], "connection_ack");

    send(
        &mut socket,
        json!({ "id": "1", "type": "subscribe", "payload": {
            "query": "subscription { metricsStream(intervalMs: 10) { timestamp nodes { nodeId } } }"
        }}),
    )
    .await;
    for _ in 0..2 {
        let next = receive(&mut socket).await;
        assert_eq!(next["type"], "next", "{next}");
        assert_eq!(next["id"], "1");
        assert!(next["payload"]["data"]["metricsStream"]["timestamp"].is_f64());
    }
    send(&mut socket, json!({ "id": "1", "type": "complete" })).await;

    // configChanged yields nothing: the server completes it at once
    send(
        &mut socket,
        json!({ "id": "2", "type": "subscribe", "payload": {
            "query": "subscription { configChanged { version } }"
        }}),
    )
    .await;
    loop {
        let message = receive(&mut socket).await;
        if message["id"] == "2" {
            assert_eq!(message["type"], "complete", "{message}");
            break;
        }
        // A `next` of the first subscription sent before its complete arrived
        assert_eq!(message["id"], "1", "{message}");
    }
    socket.close(None).await.unwrap();
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_only_graphql_transport_ws_is_spoken() {
    let served = Served::start("subprotocol").await;
    // A client that offers no subprotocol is closed with 4406
    let mut socket = connect(served.addr, None).await;
    let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("an answer within 10 s");
    match message {
        Some(Ok(Message::Close(Some(frame)))) => assert_eq!(frame.code, CloseCode::from(4406)),
        other => panic!("{other:?}"),
    }
    // The older graphql-ws is not agreed: the server names no subprotocol, which the client
    // that asked for one refuses
    let mut request = format!("ws://{}/graphql", served.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "graphql-ws".parse().unwrap());
    let refused = tokio_tungstenite::connect_async(request).await;
    assert!(
        matches!(
            refused,
            Err(tokio_tungstenite::tungstenite::Error::Protocol(
                tokio_tungstenite::tungstenite::error::ProtocolError::SecWebSocketSubProtocolError(
                    _
                )
            ))
        ),
        "{refused:?}"
    );
    served.stop().await;
}

/// Not in Python, whose strawberry runs any operation sent as `subscribe`: the socket runs
/// subscriptions only, so a page that opens one cannot change the config through it. A
/// mutation or query sent there gets an error and runs nothing; the UI's own subscriptions
/// (`web/src/api.ts`) still stream on the same socket.
#[tokio::test(flavor = "multi_thread")]
async fn test_the_socket_runs_subscriptions_only() {
    let served = Served::start("socket-subscriptions-only").await;
    let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
    send(&mut socket, json!({ "type": "connection_init" })).await;
    assert_eq!(receive(&mut socket).await["type"], "connection_ack");

    let refused = [
        ("m", "mutation { applyEdits(baseVersion: \"v1\", edits: [{ removeNode: { id: \"a\" } }]) { ok } }"),
        ("q", "{ __typename }"),
    ];
    for (id, query) in refused {
        send(
            &mut socket,
            json!({ "id": id, "type": "subscribe", "payload": { "query": query } }),
        )
        .await;
        let next = receive(&mut socket).await;
        assert_eq!(
            (&next["id"], &next["type"]),
            (&json!(id), &json!("next")),
            "{next}"
        );
        assert_eq!(next["payload"]["data"], Value::Null, "{next}");
        let message = &next["payload"]["errors"][0]["message"];
        assert!(
            message
                .as_str()
                .unwrap()
                .starts_with("only subscriptions are served"),
            "{next}"
        );
        assert_eq!(
            receive(&mut socket).await,
            json!({ "id": id, "type": "complete" })
        );
    }

    // The UI's two subscriptions
    send(
        &mut socket,
        json!({ "id": "1", "type": "subscribe", "payload": {
            "query": "subscription { metricsStream(intervalMs: 1000) { nodes { nodeId successRate avgExecutionTimeMs lastError handleCount } } }"
        }}),
    )
    .await;
    let next = receive(&mut socket).await;
    assert_eq!(
        (&next["id"], &next["type"]),
        (&json!("1"), &json!("next")),
        "{next}"
    );
    assert!(
        next["payload"]["data"]["metricsStream"]["nodes"].is_array(),
        "{next}"
    );
    send(
        &mut socket,
        json!({ "id": "2", "type": "subscribe", "payload": {
            "query": "subscription { configChanged { version lastReloadOk lastReloadError } }"
        }}),
    )
    .await;
    loop {
        let message = receive(&mut socket).await;
        if message["id"] == "2" {
            assert_eq!(message["type"], "complete", "{message}");
            break;
        }
        assert_eq!(message["id"], "1", "{message}");
    }
    socket.close(None).await.unwrap();
    served.stop().await;
}

/// Not in Python, which checks no `Origin`: an upgrade from a page of another site is
/// refused with 403 (a browser lets any page open a socket to any server); one whose
/// `Origin` is this server, or that sends none, is served.
#[tokio::test(flavor = "multi_thread")]
async fn test_an_upgrade_from_another_origin_is_refused() {
    let served = Served::start("socket-origin").await;
    let upgrade = |origin: String| {
        let mut request = format!("ws://{}/graphql", served.addr)
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert(
            "Sec-WebSocket-Protocol",
            "graphql-transport-ws".parse().unwrap(),
        );
        headers.insert("Origin", origin.parse().unwrap());
        tokio_tungstenite::connect_async(request)
    };
    for origin in [
        "http://evil.example".to_string(),
        format!("http://{}.evil.example", served.addr.ip()),
        format!("http://127.0.0.2:{}", served.addr.port()),
        "null".to_string(),
    ] {
        match upgrade(origin.clone()).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), 403, "{origin}");
            }
            other => panic!("{origin}: {other:?}"),
        }
    }
    let (mut socket, _) = upgrade(format!("http://{}", served.addr))
        .await
        .expect("the server's own origin is served");
    send(&mut socket, json!({ "type": "connection_init" })).await;
    assert_eq!(receive(&mut socket).await["type"], "connection_ack");
    socket.close(None).await.unwrap();
    served.stop().await;
}

/// A subscriber that sends no `connection_init` within the wait is closed with 4408, as
/// Python's (strawberry's default). Time is paused: the wait passes as soon as nothing else
/// is left to do.
#[tokio::test(start_paused = true)]
async fn test_a_subscriber_that_never_initialises_is_closed() {
    let served = Served::start("init-timeout").await;
    let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
    match socket.next().await {
        Some(Ok(Message::Close(Some(frame)))) => {
            assert_eq!(frame.code, CloseCode::from(4408));
            assert_eq!(frame.reason, "Connection initialisation timeout");
        }
        other => panic!("{other:?}"),
    }
    served.stop().await;
}

/// The next `clocks` list sent on `socket` for subscription `id`.
async fn next_clocks(socket: &mut common::Socket, id: &str) -> Value {
    let next = receive(socket).await;
    assert_eq!(
        (&next["type"], &next["id"]),
        (&json!("next"), &json!(id)),
        "{next}"
    );
    next["payload"]["data"]["clocks"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_clock_command_reaches_every_clocks_subscriber() {
    let served = Served::start("clocks").await;
    served.ticked(2).await;
    let mut sockets = Vec::new();
    for _ in 0..2 {
        let mut socket = connect(served.addr, Some("graphql-transport-ws")).await;
        send(&mut socket, json!({ "type": "connection_init" })).await;
        assert_eq!(receive(&mut socket).await["type"], "connection_ack");
        send(
            &mut socket,
            json!({ "id": "1", "type": "subscribe", "payload": {
                "query": "subscription { clocks { graph parent rate planRate commanded live } }"
            }}),
        )
        .await;
        let first = next_clocks(&mut socket, "1").await;
        assert_eq!(
            first,
            json!([{ "graph": "", "parent": null, "rate": 1.0, "planRate": 1.0,
                     "commanded": false, "live": false }]),
            "the full list at once"
        );
        sockets.push(socket);
    }

    let reply = served
        .query(r#"mutation { clock(graph: "", command: { setRate: { rate: 0.5, seconds: 0 } }) { accepted refusal } }"#)
        .await;
    assert_eq!(reply["clock"], json!({ "accepted": true, "refusal": null }));
    for socket in &mut sockets {
        // The list is sent again on the command, then until the show has moved to it
        let clocks = next_clocks(socket, "1").await;
        assert_eq!(clocks[0]["commanded"], true, "{clocks}");
        loop {
            let clocks = next_clocks(socket, "1").await;
            assert_eq!(clocks[0]["commanded"], true, "{clocks}");
            if clocks[0]["rate"] == 0.5 {
                assert_eq!(clocks[0]["planRate"], 1.0, "{clocks}");
                break;
            }
        }
    }
    for mut socket in sockets {
        socket.close(None).await.unwrap();
    }
    served.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn test_a_command_for_a_clock_the_show_does_not_have_is_refused() {
    let served = Served::start("no-clock").await;
    let reply = served
        .query(r#"mutation { clock(graph: "nope", command: { stop: { seconds: 0 } }) { accepted refusal } }"#)
        .await;
    assert_eq!(
        reply["clock"],
        json!({ "accepted": false, "refusal": "NO_SUCH_CLOCK" })
    );
    assert!(
        served.handle.clocks().clocks.iter().all(|c| !c.commanded),
        "nothing was commanded"
    );
    served.stop().await;
}
