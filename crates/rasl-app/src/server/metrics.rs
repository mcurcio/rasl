//! `GET /metrics`: the running graph's metrics in the Prometheus text format.
//!
//! [`Scrape::of`] reads everything when it is asked: each node's numbers from where the
//! runtime measures them ([`rasl_runtime::NodeMeasures`]), the show's from the statistics it
//! publishes every 0.1 s, the config's from STATUS. Nothing is collected between scrapes and
//! the show thread never waits for one. `docs/metrics.md` lists every metric and says how to
//! read them; `crates/rasl-app/tests/metrics.rs` checks the list against this module.
//!
//! Every per-node series carries four labels: `node` (its id), `type` (the node type), `graph`
//! (the path of the graph it is in, empty for the show) and `graph_type` (the graph type that
//! graph is made from, empty for the show). They come from STATUS's running graph, so a node
//! that a config reload is just adding or removing is left out until both agree on it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use prometheus_client::collector::Collector;
use prometheus_client::encoding::{
    prometheus_text, DescriptorEncoder, EncodeCounterValue, EncodeGaugeValue, MetricEncoder,
    NoLabelSet,
};
use prometheus_client::metrics::MetricType;
use prometheus_client::registry::Registry;
use rasl_config::reload::{RunningGraph, Status};
use rasl_graph::{GraphNode, NodeCount};
use rasl_runtime::{Durations, NodeMeasures, NodeState, Stats};

use super::health::{unix_seconds, HealthReport, HealthStatus};
use super::AppState;

/// The response's `Content-Type`.
pub const CONTENT_TYPE: &str = prometheus_text::CONTENT_TYPE;

/// The upper bounds of the tick-time and lateness buckets, seconds: 100 µs to 250 ms, in
/// steps of 1, 2.5 and 5. A tick is many nodes' work, and one at 20 Hz has 50 ms.
const TICK_BOUNDS: [f64; 11] = [
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25,
];

/// Everything one scrape reports, read at one moment.
#[derive(Debug, Clone)]
pub struct Scrape {
    nodes: BTreeMap<Arc<str>, NodeMeasures>,
    stats: Stats,
    health: HealthReport,
    status: Status,
    /// The runtime's clock and the wall clock (Unix seconds) at the scrape.
    now: f64,
    unix_now: f64,
}

type Labels<'a> = [(&'static str, &'a str); 4];

fn labels<'a>(node: &'a GraphNode) -> Labels<'a> {
    [
        ("node", &node.id),
        ("type", &node.type_name),
        ("graph", &node.graph),
        ("graph_type", node.graph_type.as_deref().unwrap_or_default()),
    ]
}

/// A label set of the node's labels and one more.
fn with<'a>(node: Labels<'a>, name: &'static str, value: &'a str) -> [(&'static str, &'a str); 5] {
    let [a, b, c, d] = node;
    [a, b, c, d, (name, value)]
}

impl Scrape {
    /// What `state` reports now.
    pub fn of(state: &AppState) -> Self {
        Self {
            nodes: state.runtime().node_measures(),
            stats: state.stats(),
            health: state.health(),
            status: Status::clone(&state.changes().status()),
            now: state.runtime().now(),
            unix_now: unix_seconds(SystemTime::now()),
        }
    }

    /// The scrape in the Prometheus text format.
    pub fn text(self) -> String {
        let mut registry = Registry::default();
        registry.register_collector(Box::new(self));
        let mut text = String::new();
        // Writing to a String does not fail, and every value here encodes
        if let Err(error) = prometheus_text::encode(&mut text, &registry) {
            tracing::error!(%error, "metrics_encode_failed");
        }
        text
    }

    fn running(&self) -> &RunningGraph {
        &self.status.graph
    }

    /// Each node of the running graph the runtime has numbers for.
    fn nodes(&self) -> impl Iterator<Item = (Labels<'_>, &NodeMeasures)> {
        self.running()
            .graph
            .nodes
            .iter()
            .filter_map(|node| Some((labels(node), self.nodes.get(node.id.as_str())?)))
    }

    /// `at` on the runtime's clock as Unix seconds, to 0.1 s: the two clocks are read one
    /// after the other, and the same moment must not move from scrape to scrape.
    fn unix(&self, at: f64) -> f64 {
        ((self.unix_now - (self.now - at)) * 10.0).round() / 10.0
    }

    fn encode_nodes(&self, out: &mut Out<'_>) -> fmt::Result {
        let mut pulls = out.metric(
            "rasl_node_pull_seconds",
            "Wall time of each pull of the node on the show thread, failed ones included: filling its inputs and running it, not the nodes that feed it",
            MetricType::Histogram,
        )?;
        for (labels, node) in self.nodes() {
            histogram(&mut pulls.encode_family(&labels)?, &node.pulls)?;
        }
        out.per_node(
            self,
            "rasl_node_input_seconds",
            "The part of rasl_node_pull_seconds spent filling the node's inputs: routing, slicing, merging and converting its sources' frames",
            |n| Some(n.input_seconds),
        )?;
        out.per_node(
            self,
            "rasl_node_background_seconds",
            "Wall time the node's background tasks have run off the show thread, waits left out",
            |n| Some(n.background_seconds),
        )?;

        let mut failures = out.counter(
            "rasl_node_failures",
            "Failed pulls, by cause: input (an input could not take its source's frame), pull (the node returned an error) or panic",
        )?;
        for (labels, node) in self.nodes() {
            for (cause, n) in &node.failures {
                counter(
                    &mut failures.encode_family(&with(labels, "cause", cause.as_str()))?,
                    n,
                )?;
            }
        }
        let mut failed_at = out.gauge(
            "rasl_node_last_failure_timestamp_seconds",
            "When a pull of the node last failed, Unix time; absent if none has",
        )?;
        for (labels, node) in self.nodes() {
            if let Some(at) = node.last_failure_at {
                gauge(&mut failed_at.encode_family(&labels)?, &self.unix(at))?;
            }
        }
        out.per_node(
            self,
            "rasl_node_pulls_abandoned",
            "Pulls that did not happen because a node upstream had just failed",
            |n| Some(n.abandoned),
        )?;
        out.per_node(
            self,
            "rasl_node_disabled",
            "Times the node was disabled for failing too often in a row",
            |n| Some(n.disabled),
        )?;
        out.per_node(
            self,
            "rasl_node_start_failures",
            "Failed starts of the node; the runtime retries them",
            |n| Some(n.start_failures),
        )?;
        out.per_node(
            self,
            "rasl_node_task_panics",
            "Background tasks of the node that panicked",
            |n| Some(n.task_panics),
        )?;
        let mut state = out.gauge(
            "rasl_node_state",
            "1 for the state the node is in, 0 for the others",
        )?;
        for (labels, node) in self.nodes() {
            for s in NodeState::ALL {
                gauge(
                    &mut state.encode_family(&with(labels, "state", s.as_str()))?,
                    &u64::from(s == node.state),
                )?;
            }
        }
        self.encode_reported(out)
    }

    /// What the nodes count themselves.
    fn encode_reported(&self, out: &mut Out<'_>) -> fmt::Result {
        let mut problems = out.counter(
            "rasl_node_problems",
            "Trouble the node carried on through, by the name of the log event that reports it",
        )?;
        for (labels, node) in self.nodes() {
            for (kind, n) in &node.counters {
                if let NodeCount::Problem(code) = kind {
                    counter(
                        &mut problems.encode_family(&with(labels, "problem", code))?,
                        n,
                    )?;
                }
            }
        }
        for (name, help, kind) in [
            (
                "rasl_node_frames_offered",
                "Frames a sink's pull had to send, whatever became of them",
                NodeCount::FramesOffered,
            ),
            (
                "rasl_node_frames_sent",
                "Frames a sink handed whole to the network or the device's client",
                NodeCount::FramesSent,
            ),
            (
                "rasl_node_frames_skipped",
                "Frames a sink never tried to send because it was still busy with an earlier one when a newer one replaced them",
                NodeCount::FramesSkipped,
            ),
            (
                "rasl_node_frames_pushed",
                "Frames a source pushed to its outputs",
                NodeCount::FramesPushed,
            ),
        ] {
            out.per_node(self, name, help, |n| {
                n.counters.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n)
            })?;
        }
        Ok(())
    }

    /// The nodes that drive the graph at a rate.
    fn encode_drivers(&self, out: &mut Out<'_>) -> fmt::Result {
        let graph = &self.running().graph;
        let drivers: Vec<(&GraphNode, f64)> = self
            .running()
            .rates
            .iter()
            .filter_map(|(id, hz)| Some((graph.node(id)?, *hz)))
            .collect();
        let mut rate = out.gauge(
            "rasl_node_rate_hertz",
            "The rate the node is pulled at, for the nodes that drive the graph",
        )?;
        for (node, hz) in &drivers {
            gauge(&mut rate.encode_family(&labels(node))?, hz)?;
        }
        let mut dropped = out.counter(
            "rasl_node_ticks_dropped",
            "Times the node was due and not pulled because the show had fallen more than one of its periods behind",
        )?;
        for (node, _) in &drivers {
            let n = self.stats.timing.dropped_ticks.get(&node.id).copied();
            counter(
                &mut dropped.encode_family(&labels(node))?,
                &n.unwrap_or_default(),
            )?;
        }
        Ok(())
    }

    fn encode_show(&self, out: &mut Out<'_>) -> fmt::Result {
        let timing = &self.stats.timing;
        for (name, help, durations) in [
            (
                "rasl_tick_seconds",
                "Wall time of each tick's work: every pull, and what the runtime does around them",
                timing.tick_duration.durations(&TICK_BOUNDS),
            ),
            (
                "rasl_tick_lateness_seconds",
                "How long after it was due each tick began",
                timing.lateness.durations(&TICK_BOUNDS),
            ),
        ] {
            histogram(
                &mut out.metric(name, help, MetricType::Histogram)?,
                &durations,
            )?;
        }
        out.one(
            "rasl_ticks_late",
            "Ticks that began more than 10 ms after they were due",
            timing.late_ticks,
        )?;
        let mut last_tick = out.gauge(
            "rasl_last_tick_timestamp_seconds",
            "When the last tick was, Unix time; absent before the first",
        )?;
        if let Some(age) = self.health.last_tick_age_seconds {
            gauge(&mut last_tick, &(self.unix_now - age))?;
        }

        let counts = &self.stats.counters;
        let jitter = &counts.jitter;
        for (name, help, n) in [
            (
                "rasl_pushes_superseded",
                "Pushed frames a newer one replaced before the show took them",
                counts.pushes_superseded,
            ),
            (
                "rasl_pushes_deferred",
                "Tick starts that left pushed frames for the next tick because a batch was being written",
                counts.pushes_deferred,
            ),
            (
                "rasl_buffer_fallbacks",
                "Frame buffers allocated on the show thread because a reader still held every spare one",
                counts.buffer_fallbacks,
            ),
            (
                "rasl_frames_freed_on_show",
                "Frames the show thread freed itself because the queue that takes them away was full",
                counts.frames_freed_on_show,
            ),
            (
                "rasl_fades_cut",
                "Crossfades of config reloads cut short for want of room",
                counts.fades_cut_for_room,
            ),
            (
                "rasl_jitter_underruns",
                "Times a jitter buffer's next frame was due and none had arrived",
                jitter.underruns,
            ),
            (
                "rasl_jitter_frames_late",
                "Frames a jitter buffer dropped because a newer one had already played",
                jitter.late,
            ),
            (
                "rasl_jitter_frames_dropped",
                "Frames dropped because a jitter buffer or its queue was full",
                jitter.dropped,
            ),
            (
                "rasl_jitter_resets",
                "Times a jitter buffer started its timing over",
                jitter.resets,
            ),
            (
                "rasl_jitter_frames_on_arrival",
                "Frames already due when they reached a jitter buffer, played with no smoothing",
                jitter.on_arrival,
            ),
        ] {
            out.one(name, help, n)?;
        }
        gauge(
            &mut out.gauge(
                "rasl_jitter_frames_buffered",
                "Frames in the jitter buffers now",
            )?,
            &jitter.depth,
        )
    }

    fn encode_server(&self, out: &mut Out<'_>) -> fmt::Result {
        let mut health = out.gauge(
            "rasl_health",
            "1 for the status GET /health reports, 0 for the others",
        )?;
        for status in [
            HealthStatus::Ok,
            HealthStatus::Degraded,
            HealthStatus::Stalled,
        ] {
            gauge(
                &mut health.encode_family(&[("status", status.as_str())])?,
                &u64::from(status == self.health.status),
            )?;
        }
        let mut readable = out.gauge(
            "rasl_config_files_readable",
            "Whether the config's root file could be read when it was last looked at; absent when rasl does not watch its config",
        )?;
        if self.status.watching.is_some() {
            gauge(&mut readable, &u64::from(self.status.files.is_some()))?;
        }
        let mut reload_ok = out.gauge(
            "rasl_config_last_reload_success",
            "Whether the last config reload succeeded; absent before the first",
        )?;
        if let Some(ok) = self.health.last_reload_ok {
            gauge(&mut reload_ok, &u64::from(ok))?;
        }
        let mut reload_at = out.gauge(
            "rasl_config_last_reload_timestamp_seconds",
            "When the last config reload ended, Unix time; absent before the first",
        )?;
        if let Some(at) = self.health.last_reload_at {
            gauge(&mut reload_at, &at)?;
        }
        Ok(())
    }
}

impl Collector for Scrape {
    fn encode(&self, encoder: DescriptorEncoder<'_>) -> fmt::Result {
        let mut out = Out(encoder);
        self.encode_nodes(&mut out)?;
        self.encode_drivers(&mut out)?;
        self.encode_show(&mut out)?;
        self.encode_server(&mut out)
    }
}

/// Where the metrics are written. A counter is named without its `_total`, which the encoder
/// adds.
struct Out<'a>(DescriptorEncoder<'a>);

impl Out<'_> {
    fn metric<'s>(
        &'s mut self,
        name: &'s str,
        help: &str,
        kind: MetricType,
    ) -> Result<MetricEncoder<'s>, fmt::Error> {
        self.0.encode_descriptor(name, help, None, kind)
    }

    fn counter<'s>(
        &'s mut self,
        name: &'s str,
        help: &str,
    ) -> Result<MetricEncoder<'s>, fmt::Error> {
        self.metric(name, help, MetricType::Counter)
    }

    fn gauge<'s>(&'s mut self, name: &'s str, help: &str) -> Result<MetricEncoder<'s>, fmt::Error> {
        self.metric(name, help, MetricType::Gauge)
    }

    /// A counter with one series.
    fn one(&mut self, name: &str, help: &str, n: u64) -> fmt::Result {
        counter(&mut self.counter(name, help)?, &n)
    }

    /// A counter with one series per node `value` gives a number for.
    fn per_node<V: EncodeCounterValue>(
        &mut self,
        scrape: &Scrape,
        name: &str,
        help: &str,
        value: impl Fn(&NodeMeasures) -> Option<V>,
    ) -> fmt::Result {
        let mut metric = self.counter(name, help)?;
        for (labels, node) in scrape.nodes() {
            if let Some(n) = value(node) {
                counter(&mut metric.encode_family(&labels)?, &n)?;
            }
        }
        Ok(())
    }
}

fn counter(metric: &mut MetricEncoder<'_>, n: &impl EncodeCounterValue) -> fmt::Result {
    metric.encode_counter::<NoLabelSet, _, u64>(n, None)
}

fn gauge(metric: &mut MetricEncoder<'_>, value: &impl EncodeGaugeValue) -> fmt::Result {
    metric.encode_gauge(value)
}

/// The encoder takes each bucket's own count, adds them up, and writes `+Inf`'s from the
/// total.
fn histogram(metric: &mut MetricEncoder<'_>, durations: &Durations) -> fmt::Result {
    let mut below = 0;
    let mut buckets = Vec::with_capacity(durations.buckets.len());
    for (bound, cumulative) in &durations.buckets {
        buckets.push((*bound, cumulative - below));
        below = *cumulative;
    }
    metric.encode_histogram::<NoLabelSet>(durations.sum_seconds, durations.count, &buckets, None)
}
