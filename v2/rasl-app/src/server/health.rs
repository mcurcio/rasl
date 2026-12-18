//! Server health: whether the running graph is ticking, and what has gone wrong. A port of
//! `rasl/app/server/health.py`.
//!
//! [`assess`] turns a [`Snapshot`] of the runtime and the config reload's STATUS into a
//! [`HealthReport`]. It is a pure function of its argument, so the rules below are tested
//! without a running server. `GET /health` and the GraphQL `health` field both report it.
//!
//! The status, worst first:
//!
//! - `stalled`: the graph has rate-driving sinks, but no tick has finished for
//!   [`stall_threshold`] seconds, counted from the later of the last tick and the moment the
//!   scheduler last began running. The scheduler is wedged. `GET /health` answers 503, so a
//!   container health check marks the container unhealthy.
//! - `degraded`: the graph runs, but a node has been disabled for failing again and again, a
//!   node a config reload added or restarted has not started (it is retried), or the last
//!   config reload failed and the previous graph is still running. `GET /health` answers
//!   200: the server works, and the problem is in the config or a device.
//! - `ok`: neither.
//!
//! A graph with no rate driver (an empty graph, or one whose sinks declare no rate) has
//! nothing to tick, so it is never stalled. Nor is a runtime whose scheduler has not begun
//! running yet (its nodes are still starting, e.g. connecting to devices).

use std::time::{SystemTime, UNIX_EPOCH};

use rasl_config::reload::ReloadEnd;
use serde::Serialize;

/// The shortest time without a tick that counts as a stall, in seconds: long enough to ride
/// out a slow plan update.
pub const MIN_STALL_SECONDS: f64 = 5.0;

/// How many periods of the slowest rate driver may pass without a tick before the scheduler
/// counts as stalled.
pub const STALL_PERIODS: f64 = 10.0;

/// The server's overall health; see the module docs for each value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    /// Nothing is wrong.
    Ok,
    /// The graph runs, with a disabled or unstarted node, or after a failed reload.
    Degraded,
    /// The scheduler has not ticked for too long.
    Stalled,
}

impl HealthStatus {
    /// The status as the API spells it: `ok`, `degraded` or `stalled`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Stalled => "stalled",
        }
    }
}

/// What `GET /health` and the GraphQL `health` field report. Serialized in this field
/// order, as Python's dataclass is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthReport {
    /// The overall verdict.
    pub status: HealthStatus,
    /// Seconds since the server was created.
    pub uptime_seconds: f64,
    /// Ticks run since the runtime started.
    pub tick_count: u64,
    /// Seconds since the last tick; `None` if none has run.
    pub last_tick_age_seconds: Option<f64>,
    /// How long without a tick counts as a stall for the graph now running; `None` when it
    /// has no rate driver and cannot stall.
    pub stall_after_seconds: Option<f64>,
    /// Ids of the nodes disabled for failing again and again, sorted.
    pub disabled_nodes: Vec<String>,
    /// Ids of the nodes a config reload added or restarted whose start failed, sorted; the
    /// runtime retries them.
    pub unstarted_nodes: Vec<String>,
    /// Whether the last config reload succeeded; `None` if none has been attempted (or the
    /// config is not watched).
    pub last_reload_ok: Option<bool>,
    /// Why the last reload failed; `None` unless it failed.
    pub last_reload_error: Option<String>,
    /// When the last reload attempt ended, in Unix seconds; `None` if none has been
    /// attempted.
    pub last_reload_at: Option<f64>,
}

/// Seconds without a tick after which a graph with these rate drivers (rate in Hz by node)
/// is stalled: `max(MIN_STALL_SECONDS, STALL_PERIODS / slowest rate)`, or `None` when there
/// is no rate driver with a positive rate, since nothing then ticks.
pub fn stall_threshold<'a>(rates: impl IntoIterator<Item = &'a (String, f64)>) -> Option<f64> {
    let slowest = rates
        .into_iter()
        .map(|(_, hz)| *hz)
        .filter(|hz| *hz > 0.0)
        .reduce(f64::min)?;
    Some(MIN_STALL_SECONDS.max(STALL_PERIODS / slowest))
}

/// A snapshot of the runtime and the config, for [`assess`].
#[derive(Debug, Clone, Default)]
pub struct Snapshot<'a> {
    /// The running graph's rate drivers: rate in Hz by node id.
    pub rates: &'a [(String, f64)],
    /// Ticks run since the runtime started.
    pub tick_count: u64,
    /// When the last tick ran, on the runtime's monotonic clock; `None` if none has.
    pub last_tick_at: Option<f64>,
    /// When the scheduler last began running ticks, on the same clock; a tick has been due
    /// since then. 0.0 if it has not begun.
    pub run_started_at: f64,
    /// Nodes disabled for failing again and again.
    pub disabled_nodes: Vec<String>,
    /// Nodes a config reload added or restarted whose start failed.
    pub unstarted_nodes: Vec<String>,
    /// How the last config reload ended (STATUS's), or `None`.
    pub last_reload: Option<ReloadEnd>,
    /// Seconds since the server was created.
    pub uptime_seconds: f64,
    /// The current time on the same clock as `last_tick_at`.
    pub now: f64,
}

/// The `GET /health` response for `report`: its status code and JSON body. 503 when the
/// report is `stalled`, so a container health check marks the container unhealthy; 200 for
/// `ok` and `degraded`.
pub fn health_response(report: &HealthReport) -> (axum::http::StatusCode, Vec<u8>) {
    let code = match report.status {
        HealthStatus::Stalled => axum::http::StatusCode::SERVICE_UNAVAILABLE,
        HealthStatus::Ok | HealthStatus::Degraded => axum::http::StatusCode::OK,
    };
    // A report of numbers, strings and lists always serializes
    let body = serde_json::to_vec(report).unwrap_or_default();
    (code, body)
}

/// Judge the server's health from a snapshot of the runtime and the config, with `status`
/// decided as the module docs say.
pub fn assess(snapshot: Snapshot<'_>) -> HealthReport {
    let Snapshot {
        rates,
        tick_count,
        last_tick_at,
        run_started_at,
        mut disabled_nodes,
        mut unstarted_nodes,
        last_reload,
        uptime_seconds,
        now,
    } = snapshot;
    let threshold = stall_threshold(rates);

    let mut status = HealthStatus::Ok;
    if !disabled_nodes.is_empty()
        || !unstarted_nodes.is_empty()
        || last_reload.as_ref().is_some_and(|r| r.problem.is_some())
    {
        status = HealthStatus::Degraded;
    }
    if let Some(threshold) = threshold {
        if run_started_at > 0.0 {
            let since = last_tick_at.unwrap_or(0.0).max(run_started_at);
            if now - since > threshold {
                status = HealthStatus::Stalled;
            }
        }
    }

    disabled_nodes.sort();
    unstarted_nodes.sort();
    HealthReport {
        status,
        uptime_seconds,
        tick_count,
        last_tick_age_seconds: last_tick_at.map(|at| now - at),
        stall_after_seconds: threshold,
        disabled_nodes,
        unstarted_nodes,
        last_reload_ok: last_reload.as_ref().map(|r| r.problem.is_none()),
        last_reload_error: last_reload
            .as_ref()
            .and_then(|r| r.problem.as_ref())
            .map(ToString::to_string),
        last_reload_at: last_reload.as_ref().map(|r| unix_seconds(r.at)),
    }
}

/// `at` in seconds since the Unix epoch (0 for a time before it).
pub(crate) fn unix_seconds(at: SystemTime) -> f64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    //! Python's `tests/app/server/test_health.py`, test for test.
    use super::*;
    use rasl_config::reload::ReloadProblem;

    const NOW: f64 = 1000.0;

    fn rates(list: &[(&str, f64)]) -> Vec<(String, f64)> {
        list.iter()
            .map(|(id, hz)| ((*id).to_owned(), *hz))
            .collect()
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A graph ticking at 30 Hz that last ticked 10 ms ago.
    fn ticking(rates: &[(String, f64)]) -> Snapshot<'_> {
        Snapshot {
            rates,
            tick_count: 42,
            last_tick_at: Some(NOW - 0.01),
            run_started_at: NOW - 60.0,
            uptime_seconds: 60.0,
            now: NOW,
            ..Snapshot::default()
        }
    }

    fn at_30_hz() -> Vec<(String, f64)> {
        rates(&[("out", 30.0)])
    }

    #[test]
    fn test_no_rate_driver_cannot_stall() {
        assert_eq!(stall_threshold(&rates(&[])), None);
    }

    #[test]
    fn test_a_fast_graph_gets_the_minimum() {
        assert_eq!(
            stall_threshold(&rates(&[("a", 30.0), ("b", 60.0)])),
            Some(MIN_STALL_SECONDS)
        );
    }

    #[test]
    fn test_a_slow_driver_gets_ten_of_its_periods() {
        // The slowest driver sets it: 0.5 Hz is a 2 s period, so 20 s
        let threshold = stall_threshold(&rates(&[("fast", 30.0), ("slow", 0.5)])).unwrap();
        assert!((threshold - 20.0).abs() < 1e-9);
    }

    #[test]
    fn test_a_ticking_graph_is_ok() {
        let r = at_30_hz();
        let report = assess(ticking(&r));
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.tick_count, 42);
        assert!((report.last_tick_age_seconds.unwrap() - 0.01).abs() < 1e-9);
        assert_eq!(report.stall_after_seconds, Some(MIN_STALL_SECONDS));
    }

    #[test]
    fn test_no_tick_for_longer_than_the_threshold_is_stalled() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_tick_at: Some(NOW - 6.0),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Stalled);
    }

    #[test]
    fn test_no_tick_yet_counts_from_when_the_scheduler_began() {
        let r = at_30_hz();
        let since = |run_started_at| {
            assess(Snapshot {
                last_tick_at: None,
                run_started_at,
                ..ticking(&r)
            })
            .status
        };
        assert_eq!(since(NOW - 1.0), HealthStatus::Ok);
        assert_eq!(since(NOW - 6.0), HealthStatus::Stalled);
    }

    #[test]
    fn test_a_scheduler_that_just_resumed_is_not_stalled_by_an_old_tick() {
        // Idle for a minute with no rate driver, then a plan update added one
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_tick_at: Some(NOW - 60.0),
            run_started_at: NOW - 0.5,
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Ok);
    }

    #[test]
    fn test_a_scheduler_not_yet_running_is_not_stalled() {
        // Nodes still starting (e.g. connecting to devices)
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_tick_at: None,
            run_started_at: 0.0,
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Ok);
    }

    #[test]
    fn test_a_graph_with_no_rate_driver_is_never_stalled() {
        let report = assess(Snapshot {
            tick_count: 0,
            last_tick_at: None,
            ..ticking(&[])
        });
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.stall_after_seconds, None);
        assert_eq!(report.last_tick_age_seconds, None);
    }

    #[test]
    fn test_a_disabled_node_is_degraded() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            disabled_nodes: ids(&["wled", "dmx"]),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Degraded);
        assert_eq!(report.disabled_nodes, ["dmx", "wled"]);
    }

    #[test]
    fn test_a_node_that_has_not_started_is_degraded() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            unstarted_nodes: ids(&["sacn", "dmx"]),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Degraded);
        assert_eq!(report.unstarted_nodes, ["dmx", "sacn"]);
    }

    #[test]
    fn test_a_failed_reload_is_degraded_and_says_why() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_reload: Some(ReloadEnd {
                at: UNIX_EPOCH + std::time::Duration::from_millis(1500),
                problem: Some(std::sync::Arc::new(ReloadProblem::Busy)),
            }),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Degraded);
        assert_eq!(
            (
                report.last_reload_ok,
                report.last_reload_error.as_deref(),
                report.last_reload_at
            ),
            (
                Some(false),
                Some("an earlier update is still being applied"),
                Some(1.5)
            )
        );
    }

    #[test]
    fn test_a_successful_reload_is_ok() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_reload: Some(ReloadEnd {
                at: UNIX_EPOCH + std::time::Duration::from_secs(2),
                problem: None,
            }),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.last_reload_ok, Some(true));
    }

    #[test]
    fn test_stalled_wins_over_degraded() {
        let r = at_30_hz();
        let report = assess(Snapshot {
            last_tick_at: Some(NOW - 30.0),
            disabled_nodes: ids(&["dmx"]),
            ..ticking(&r)
        });
        assert_eq!(report.status, HealthStatus::Stalled);
    }

    #[test]
    fn test_only_a_stall_answers_503() {
        let r = at_30_hz();
        let cases = [
            (ticking(&r), 200, "ok"),
            (
                Snapshot {
                    disabled_nodes: ids(&["dmx"]),
                    ..ticking(&r)
                },
                200,
                "degraded",
            ),
            (
                Snapshot {
                    last_tick_at: Some(NOW - 30.0),
                    ..ticking(&r)
                },
                503,
                "stalled",
            ),
        ];
        for (snapshot, code, status) in cases {
            let (got, body) = health_response(&assess(snapshot));
            assert_eq!(got.as_u16(), code, "{status}");
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["status"], status);
            let keys: Vec<&str> = body
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            // Python's keys, in its dataclass's order
            assert_eq!(
                keys,
                [
                    "status",
                    "uptime_seconds",
                    "tick_count",
                    "last_tick_age_seconds",
                    "stall_after_seconds",
                    "disabled_nodes",
                    "unstarted_nodes",
                    "last_reload_ok",
                    "last_reload_error",
                    "last_reload_at",
                ]
            );
        }
    }
}
