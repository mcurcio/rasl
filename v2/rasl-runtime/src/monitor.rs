//! Per-node pull outcomes: counts, timings and the last error. A port of `runtime/monitor.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

/// Statistics for one node's pulls.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeStats {
    /// The node's id.
    pub node_id: String,
    /// Pulls attempted.
    pub handle_count: u64,
    /// Pulls that succeeded.
    pub success_count: u64,
    /// Pulls that failed.
    pub failure_count: u64,
    /// The current run of failures in a row.
    pub consecutive_failures: u32,
    /// Total pull time, milliseconds.
    pub total_execution_time_ms: f64,
    /// The last failure's message.
    pub last_error: Option<String>,
    /// When the last failure happened, Unix seconds.
    pub last_error_time: Option<f64>,
}

impl NodeStats {
    fn new(node_id: &str) -> Self {
        Self {
            node_id: node_id.to_string(),
            ..Self::default()
        }
    }

    /// Mean pull time in milliseconds; 0 before the first pull.
    pub fn avg_execution_time_ms(&self) -> f64 {
        if self.handle_count == 0 {
            0.0
        } else {
            self.total_execution_time_ms / self.handle_count as f64
        }
    }

    /// Fraction of pulls that succeeded, 0 to 1; 1 before the first pull.
    pub fn success_rate(&self) -> f64 {
        if self.handle_count == 0 {
            1.0
        } else {
            self.success_count as f64 / self.handle_count as f64
        }
    }
}

/// Tracks every node's pull outcomes.
#[derive(Debug, Clone, Default)]
pub struct NodeMonitor {
    stats: BTreeMap<String, NodeStats>,
}

impl NodeMonitor {
    /// An empty monitor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Give every node of `node_ids` an entry now (zero counts), so its first record on the
    /// show thread allocates nothing, and a statistics snapshot copied from this one has its
    /// shape from the start.
    pub fn seed<S: AsRef<str>>(&mut self, node_ids: impl IntoIterator<Item = S>) {
        for id in node_ids {
            let id = id.as_ref();
            if !self.stats.contains_key(id) {
                self.stats.insert(id.to_string(), NodeStats::new(id));
            }
        }
    }

    fn entry(&mut self, node_id: &str) -> &mut NodeStats {
        // Looked up first: only a node's first record allocates its key
        if !self.stats.contains_key(node_id) {
            self.stats
                .insert(node_id.to_string(), NodeStats::new(node_id));
        }
        self.stats.get_mut(node_id).expect("inserted above")
    }

    /// Make this a copy of `other`, reusing this one's entries (a statistics snapshot taken
    /// on the show thread allocates nothing once its nodes are settled, unless an error
    /// message grows).
    pub fn copy_from(&mut self, other: &Self) {
        self.stats.retain(|k, _| other.stats.contains_key(k));
        for (k, v) in &other.stats {
            match self.stats.get_mut(k) {
                Some(d) => {
                    d.handle_count = v.handle_count;
                    d.success_count = v.success_count;
                    d.failure_count = v.failure_count;
                    d.consecutive_failures = v.consecutive_failures;
                    d.total_execution_time_ms = v.total_execution_time_ms;
                    match (&mut d.last_error, &v.last_error) {
                        (Some(d), Some(s)) => d.clone_from(s),
                        (d, s) => d.clone_from(s),
                    }
                    d.last_error_time = v.last_error_time;
                }
                None => {
                    self.stats.insert(k.clone(), v.clone());
                }
            }
        }
    }

    /// Record a pull that succeeded, taking `execution_time_ms`. Returns the run of failures
    /// it ended (0 if the last pull succeeded too).
    pub fn record_success(&mut self, node_id: &str, execution_time_ms: f64) -> u32 {
        let stats = self.entry(node_id);
        stats.handle_count += 1;
        stats.success_count += 1;
        stats.total_execution_time_ms += execution_time_ms;
        std::mem::take(&mut stats.consecutive_failures)
    }

    /// Record a pull that failed with `error`; returns the node's failures in a row.
    pub fn record_failure(
        &mut self,
        node_id: &str,
        error: &dyn std::fmt::Display,
        execution_time_ms: f64,
    ) -> u32 {
        let stats = self.entry(node_id);
        stats.handle_count += 1;
        stats.failure_count += 1;
        stats.consecutive_failures += 1;
        stats.total_execution_time_ms += execution_time_ms;
        // Written into the last message's string: a node failing tick after tick with
        // messages no longer than its first allocates nothing here
        let last = stats.last_error.get_or_insert_with(String::new);
        last.clear();
        let _ = std::fmt::Write::write_fmt(last, format_args!("{error}"));
        stats.last_error_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs_f64());
        let consecutive = stats.consecutive_failures;
        tracing::warn!(
            node_id,
            error = %error,
            consecutive_failures = consecutive,
            "node_handle_failed"
        );
        consecutive
    }

    /// One node's statistics, if it has been pulled.
    pub fn get_stats(&self, node_id: &str) -> Option<&NodeStats> {
        self.stats.get(node_id).filter(|s| s.handle_count > 0)
    }

    /// Every pulled node's statistics, by id. (A node seeded but not pulled yet is not
    /// listed.)
    pub fn get_all_stats(&self) -> BTreeMap<&str, &NodeStats> {
        self.stats
            .iter()
            .filter(|(_, s)| s.handle_count > 0)
            .map(|(k, s)| (k.as_str(), s))
            .collect()
    }

    /// Drop these nodes' statistics: a removed node is no longer listed, a restarted one
    /// counts from zero.
    pub fn forget<S: AsRef<str>>(&mut self, node_ids: impl IntoIterator<Item = S>) {
        for id in node_ids {
            self.stats.remove(id.as_ref());
        }
    }

    /// Clear these nodes' runs of failures, keeping every other count: a node given new
    /// settings gets a fresh chance before it is disabled again.
    pub fn end_streak<S: AsRef<str>>(&mut self, node_ids: impl IntoIterator<Item = S>) {
        for id in node_ids {
            if let Some(stats) = self.stats.get_mut(id.as_ref()) {
                stats.consecutive_failures = 0;
            }
        }
    }

    /// Reset one node's statistics, or every node's with `None`.
    pub fn reset(&mut self, node_id: Option<&str>) {
        match node_id {
            Some(id) => {
                if self.stats.contains_key(id) {
                    self.stats.insert(id.to_string(), NodeStats::new(id));
                }
            }
            None => self.stats.clear(),
        }
    }

    /// The ids of every pulled node.
    pub fn node_ids(&self) -> BTreeSet<&str> {
        self.get_all_stats().into_keys().collect()
    }
}
