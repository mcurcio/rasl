//! Timing diagnostics: how late ticks run, how long pulls take, what was dropped. A port of
//! `runtime/diagnostics.py`, less its garbage-collector counts (Rust has no collector).

use std::collections::{BTreeMap, VecDeque};

/// Samples kept per rolling window.
pub const WINDOW: usize = 100;

fn round_to(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}

/// The timing of one sink's pull in one tick, node by node.
#[derive(Debug, Clone, PartialEq)]
pub struct TickTrace {
    /// The tick.
    pub tick: u64,
    /// The sink pulled.
    pub sink_id: String,
    /// When the pull started, seconds on the runtime's clock.
    pub start_time: f64,
    /// Each node pulled: its id, its duration and the running total, milliseconds.
    pub node_timings: Vec<(String, f64, f64)>,
    /// Total duration once finalized, milliseconds.
    pub total_ms: f64,
    /// The running total of node durations, so adding a node costs O(1).
    pub nodes_ms: f64,
}

impl TickTrace {
    /// A trace starting at `start_time`.
    pub fn new(tick: u64, sink_id: impl Into<String>, start_time: f64) -> Self {
        Self {
            tick,
            sink_id: sink_id.into(),
            start_time,
            node_timings: Vec::new(),
            total_ms: 0.0,
            nodes_ms: 0.0,
        }
    }

    /// Record one node's pull duration, with the running total for the tick.
    pub fn add_node(&mut self, node_id: &str, duration_ms: f64) {
        let duration = round_to(duration_ms, 3);
        self.nodes_ms += duration;
        self.node_timings
            .push((node_id.to_string(), duration, round_to(self.nodes_ms, 3)));
    }

    /// Set `total_ms` from `end_time`, seconds on the clock of `start_time`.
    pub fn finalize(&mut self, end_time: f64) {
        self.total_ms = (end_time - self.start_time) * 1000.0;
    }
}

/// Tick latency, pull durations and dropped ticks, for logs and the API.
#[derive(Debug, Clone)]
pub struct TimingStats {
    /// When each sink was last pulled, runtime clock seconds.
    pub sink_last_pull: BTreeMap<String, f64>,
    /// Each rate driver's period, seconds.
    pub sink_target_interval: BTreeMap<String, f64>,
    /// The due time of each sink's last pull.
    pub sink_last_target_time: BTreeMap<String, f64>,
    /// How late recent ticks ran, milliseconds.
    pub latency_samples: VecDeque<f64>,
    /// Recent pull durations of each rate driver, milliseconds.
    pub pull_duration_samples: BTreeMap<String, VecDeque<f64>>,
    /// Recent pull durations of each node, milliseconds.
    pub node_duration_samples: BTreeMap<String, VecDeque<f64>>,
    /// A tick this late is counted and logged, milliseconds.
    pub jitter_threshold_ms: f64,
    /// A sink pull this long logs its trace, milliseconds.
    pub slow_tick_threshold_ms: f64,
    /// When the last report was logged.
    pub last_report_time: f64,
    /// Seconds between reports.
    pub report_interval: f64,
    /// Ticks run.
    pub total_ticks: u64,
    /// Ticks later than `jitter_threshold_ms`.
    pub late_ticks: u64,
    /// The latest a tick has run, milliseconds.
    pub max_latency_ms: f64,
    /// Due times each rate driver skipped because it had fallen behind.
    pub dropped_ticks: BTreeMap<String, u64>,
    /// Dropped since the last log line.
    pub dropped_since_report: BTreeMap<String, u64>,
    /// When dropped ticks were last logged.
    pub last_drop_log_time: f64,
    /// Report every node's timing, not only slow ones.
    pub profile_populate: bool,
}

impl Default for TimingStats {
    fn default() -> Self {
        Self {
            sink_last_pull: BTreeMap::new(),
            sink_target_interval: BTreeMap::new(),
            sink_last_target_time: BTreeMap::new(),
            latency_samples: VecDeque::with_capacity(WINDOW),
            pull_duration_samples: BTreeMap::new(),
            node_duration_samples: BTreeMap::new(),
            jitter_threshold_ms: 10.0,
            slow_tick_threshold_ms: 20.0,
            last_report_time: 0.0,
            report_interval: 5.0,
            total_ticks: 0,
            late_ticks: 0,
            max_latency_ms: 0.0,
            dropped_ticks: BTreeMap::new(),
            dropped_since_report: BTreeMap::new(),
            last_drop_log_time: 0.0,
            profile_populate: false,
        }
    }
}

/// Push onto a window of at most [`WINDOW`] samples.
pub(crate) fn push_sample(window: &mut VecDeque<f64>, value: f64) {
    if window.len() == WINDOW {
        window.pop_front();
    }
    window.push_back(value);
}

impl TimingStats {
    /// Log the periodic timing report.
    pub fn report(&self) {
        let avg_latency = if self.latency_samples.is_empty() {
            0.0
        } else {
            self.latency_samples.iter().sum::<f64>() / self.latency_samples.len() as f64
        };
        let mut sink_warnings = Vec::new();
        for (sink, samples) in &self.pull_duration_samples {
            if samples.is_empty() {
                continue;
            }
            let avg = samples.iter().sum::<f64>() / samples.len() as f64;
            let max = samples.iter().copied().fold(f64::MIN, f64::max);
            let budget = self.sink_target_interval.get(sink).copied().unwrap_or(0.0) * 1000.0;
            if max > budget * 0.8 {
                let warning = if max > budget {
                    "exceeds_budget"
                } else {
                    "near_budget"
                };
                sink_warnings.push(format!(
                    "{sink}: avg {:.2} ms, max {:.2} ms, budget {:.2} ms ({warning})",
                    avg, max, budget
                ));
            }
        }
        let mut node_stats = Vec::new();
        for (node, samples) in &self.node_duration_samples {
            if samples.is_empty() {
                continue;
            }
            let avg = samples.iter().sum::<f64>() / samples.len() as f64;
            let max = samples.iter().copied().fold(f64::MIN, f64::max);
            if self.profile_populate || avg > 0.5 || max > 2.0 {
                node_stats.push(format!("{node}: avg {avg:.3} ms, max {max:.3} ms"));
            }
        }
        let late_pct = 100.0 * self.late_ticks as f64 / self.total_ticks.max(1) as f64;
        tracing::info!(
            total_ticks = self.total_ticks,
            late_ticks = self.late_ticks,
            late_pct = round_to(late_pct, 1),
            avg_latency_ms = round_to(avg_latency, 2),
            max_latency_ms = round_to(self.max_latency_ms, 2),
            dropped_ticks = ?self.dropped_ticks,
            sink_warnings = ?sink_warnings,
            node_stats = ?node_stats,
            "timing_report"
        );
    }

    /// Count due times that were skipped, and say so at most once a second.
    pub fn record_dropped(&mut self, dropped: &BTreeMap<String, u64>, now: f64) {
        for (sink, count) in dropped {
            *self.dropped_ticks.entry(sink.clone()).or_default() += count;
            *self.dropped_since_report.entry(sink.clone()).or_default() += count;
        }
        if now - self.last_drop_log_time >= 1.0 {
            tracing::warn!(dropped = ?self.dropped_since_report, "ticks_dropped");
            self.dropped_since_report.clear();
            self.last_drop_log_time = now;
        }
    }

    /// Note each rate driver's target interval.
    pub fn set_rates(&mut self, rates: &[(String, f64)]) {
        for (sink, hz) in rates {
            self.sink_target_interval.insert(sink.clone(), 1.0 / hz);
            self.pull_duration_samples
                .entry(sink.clone())
                .or_insert_with(|| VecDeque::with_capacity(WINDOW));
        }
    }

    /// Drop what was measured for stopped nodes: it says nothing about what replaces them.
    pub fn forget<S: AsRef<str>>(&mut self, node_ids: impl IntoIterator<Item = S>) {
        for id in node_ids {
            let id = id.as_ref();
            self.sink_target_interval.remove(id);
            self.pull_duration_samples.remove(id);
            self.sink_last_pull.remove(id);
            self.sink_last_target_time.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_tick_trace_adds_each_node_in_constant_time_with_the_running_total() {
        let mut trace = TickTrace::new(1, "out", 0.0);
        for n in 0..400 {
            trace.add_node(&format!("n{n}"), 0.25);
        }
        assert_eq!(trace.node_timings.len(), 400);
        assert_eq!(trace.node_timings[3], ("n3".to_string(), 0.25, 1.0));
        assert_eq!(trace.node_timings[399].2, 100.0);
    }
}
