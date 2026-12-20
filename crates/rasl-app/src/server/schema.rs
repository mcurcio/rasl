// The GraphQL schema (Python's `rasl/app/server/graphql_api.py`): the running graph, per-node
// metrics and server health, merged with the graph editor's part ([`super::editor`]).
//
// Resolvers read the [`AppState`] in the schema's data: copies the runtime has published and
// the config reload's STATUS, never the show thread's own state. The writes are the editor's
// mutations, the clock commands ([`super::live`]) and previews ([`super::preview`]), which
// write nothing.
//
// GraphQL descriptions come from doc comments, and Python's schema has none, so this file
// uses plain comments.

use std::time::Duration;

use async_graphql::{
    Context, MergedObject, MergedSubscription, Object, Schema, SimpleObject, Subscription,
};
use futures_util::Stream;
use rasl_runtime::{NodeMonitor, NodeStats};

use super::changes::ChangesSubscription;
use super::editor::{EditorMutation, EditorQuery, EditorSubscription};
use super::live::{LiveMutation, LiveSubscription};
use super::preview::PreviewMutation;
use super::state::AppState;
use rasl_graph::GraphEdge;

// The schema the server serves.
pub(crate) type RaslSchema = Schema<Query, Mutation, Subscription>;

// The schema, its resolvers reading `state`.
pub(crate) fn schema(state: AppState) -> RaslSchema {
    Schema::build(
        Query::default(),
        Mutation::default(),
        Subscription::default(),
    )
    .data(state)
    .finish()
}

// The schema's SDL, as `async-graphql` prints it (no data needed).
pub(crate) fn sdl() -> String {
    Schema::build(
        Query::default(),
        Mutation::default(),
        Subscription::default(),
    )
    .finish()
    .sdl_with_options(async_graphql::SDLExportOptions::new().include_specified_by())
}

#[derive(SimpleObject)]
pub(crate) struct Edge {
    source: String,
    source_port: String,
    target: String,
    target_port: String,
}

impl From<&GraphEdge> for Edge {
    fn from(e: &GraphEdge) -> Self {
        Self {
            source: e.source.clone(),
            source_port: e.source_port.clone(),
            target: e.target.clone(),
            target_port: e.target_port.clone(),
        }
    }
}

#[derive(SimpleObject)]
pub(crate) struct GraphNode {
    id: String,
    #[graphql(name = "type")]
    type_name: String,
    inputs: Vec<String>,
    outputs: Vec<String>,
}

#[derive(SimpleObject)]
pub(crate) struct Graph {
    nodes: Vec<GraphNode>,
    edges: Vec<Edge>,
    topological_order: Vec<String>,
}

// A node's pull counters and timings. Times are rounded to 3 decimal places, the success
// rate to 4, as Python's `NodeStats.to_dict`.
#[derive(SimpleObject)]
pub(crate) struct NodeMetrics {
    node_id: String,
    handle_count: i64,
    success_count: i64,
    failure_count: i64,
    consecutive_failures: i64,
    total_execution_time_ms: f64,
    avg_execution_time_ms: f64,
    success_rate: f64,
    last_error: Option<String>,
    last_error_time: Option<f64>,
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}

fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl From<&NodeStats> for NodeMetrics {
    fn from(s: &NodeStats) -> Self {
        Self {
            node_id: s.node_id.clone(),
            handle_count: count(s.handle_count),
            success_count: count(s.success_count),
            failure_count: count(s.failure_count),
            consecutive_failures: i64::from(s.consecutive_failures),
            total_execution_time_ms: round(s.total_execution_time_ms, 3),
            avg_execution_time_ms: round(s.avg_execution_time_ms(), 3),
            success_rate: round(s.success_rate(), 4),
            // Python prints a falsy error (an empty message) as null
            last_error: s.last_error.clone().filter(|e| !e.is_empty()),
            last_error_time: s.last_error_time,
        }
    }
}

#[derive(SimpleObject)]
pub(crate) struct MetricsSnapshot {
    timestamp: f64,
    nodes: Vec<NodeMetrics>,
}

impl MetricsSnapshot {
    // Every pulled node's metrics in `monitor`, stamped with the Unix time now.
    fn of(monitor: &NodeMonitor) -> Self {
        Self {
            timestamp: super::health::unix_seconds(std::time::SystemTime::now()),
            nodes: monitor
                .get_all_stats()
                .values()
                .map(|s| NodeMetrics::from(*s))
                .collect(),
        }
    }
}

#[derive(SimpleObject)]
pub(crate) struct Health {
    status: String,
    uptime_seconds: f64,
    tick_count: i64,
    last_tick_age_seconds: Option<f64>,
    stall_after_seconds: Option<f64>,
    disabled_nodes: Vec<String>,
    unstarted_nodes: Vec<String>,
    last_reload_ok: Option<bool>,
    last_reload_error: Option<String>,
    last_reload_at: Option<f64>,
}

#[derive(SimpleObject)]
pub(crate) struct Node {
    id: String,
    #[graphql(name = "type")]
    type_name: String,
    inputs: Vec<String>,
    outputs: Vec<String>,
    edges: Vec<Edge>,
    metrics: Option<NodeMetrics>,
}

pub(crate) fn state<'a>(ctx: &Context<'a>) -> &'a AppState {
    ctx.data_unchecked::<AppState>()
}

#[derive(Default)]
pub(crate) struct RuntimeQuery;

#[Object]
impl RuntimeQuery {
    // Server health: ok, degraded or stalled, and the facts behind it.
    async fn health(&self, ctx: &Context<'_>) -> Health {
        let report = state(ctx).health();
        Health {
            status: report.status.as_str().to_owned(),
            uptime_seconds: report.uptime_seconds,
            tick_count: count(report.tick_count),
            last_tick_age_seconds: report.last_tick_age_seconds,
            stall_after_seconds: report.stall_after_seconds,
            disabled_nodes: report.disabled_nodes,
            unstarted_nodes: report.unstarted_nodes,
            last_reload_ok: report.last_reload_ok,
            last_reload_error: report.last_reload_error,
            last_reload_at: report.last_reload_at,
        }
    }

    // The nodes and edges of the graph now running (a config reload replaces it).
    async fn graph(&self, ctx: &Context<'_>) -> Graph {
        let running = state(ctx).running();
        let graph = &running.graph;
        Graph {
            nodes: graph
                .nodes
                .iter()
                .map(|n| GraphNode {
                    id: n.id.clone(),
                    type_name: n.type_name.clone(),
                    inputs: n.inputs.clone(),
                    outputs: n.outputs.clone(),
                })
                .collect(),
            edges: graph.edges.iter().map(Edge::from).collect(),
            topological_order: graph.topological_order.clone(),
        }
    }

    // Metrics for every node pulled at least once, stamped with the current Unix time.
    async fn metrics(&self, ctx: &Context<'_>) -> MetricsSnapshot {
        MetricsSnapshot::of(&state(ctx).stats().monitor)
    }

    // One node of the running graph, with its outgoing edges and metrics; null if it has
    // no node `nodeId`.
    async fn node(&self, ctx: &Context<'_>, node_id: String) -> Option<Node> {
        let state = state(ctx);
        let running = state.running();
        let node = running.graph.node(&node_id)?;
        let stats = state.stats();
        Some(Node {
            id: node.id.clone(),
            type_name: node.type_name.clone(),
            inputs: node.inputs.clone(),
            outputs: node.outputs.clone(),
            edges: running.graph.edges_from(&node_id).map(Edge::from).collect(),
            metrics: stats.monitor.get_stats(&node_id).map(NodeMetrics::from),
        })
    }
}

#[derive(MergedObject, Default)]
pub(crate) struct Query(EditorQuery, RuntimeQuery);

// The shortest interval `metricsStream` sends at.
const MIN_INTERVAL_MS: i32 = 50;

#[derive(Default)]
pub(crate) struct RuntimeSubscription;

#[Subscription]
impl RuntimeSubscription {
    // A metrics snapshot at once, then one every `intervalMs` milliseconds (at least 50),
    // until the client unsubscribes.
    async fn metrics_stream(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 1000)] interval_ms: i32,
    ) -> impl Stream<Item = MetricsSnapshot> {
        let state = state(ctx).clone();
        let interval =
            Duration::from_millis(interval_ms.max(MIN_INTERVAL_MS).unsigned_abs().into());
        futures_util::stream::unfold(true, move |first| {
            let state = state.clone();
            async move {
                if !first {
                    tokio::time::sleep(interval).await;
                }
                Some((MetricsSnapshot::of(&state.stats().monitor), false))
            }
        })
    }
}

#[derive(MergedSubscription, Default)]
pub(crate) struct Subscription(
    EditorSubscription,
    RuntimeSubscription,
    LiveSubscription,
    ChangesSubscription,
);

#[derive(MergedObject, Default)]
pub(crate) struct Mutation(EditorMutation, LiveMutation, PreviewMutation);
