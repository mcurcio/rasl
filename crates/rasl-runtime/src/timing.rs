//! When things are due: which nodes drive the rates, and each one's due times. A port of
//! `runtime/timing.py`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use std::sync::Arc;

use rasl_graph::Node;

use crate::plan::RunPlan;

/// A node declared a rate that is not a positive, finite number.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RateError(pub String);

/// Python's `str(float)`, for messages that must read as Python's do.
pub(crate) fn py_float(value: f64) -> String {
    if value.is_nan() {
        "nan".into()
    } else if value.is_infinite() {
        if value > 0.0 { "inf" } else { "-inf" }.into()
    } else if value == value.trunc() && value.abs() < 1e16 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

/// The rate in Hz a node drives at, given its wiring, or `None` if it drives nothing.
///
/// # Errors
/// If the declared rate is not a positive, finite number, or the node's rate function
/// panics.
pub fn pull_rate_of(
    node_id: &str,
    node: &dyn Node,
    wiring: &rasl_graph::Wiring,
) -> Result<Option<f64>, RateError> {
    // A rate function that panics is reported as itself, not as a rate of the wrong kind
    let rate = crate::panic::catch(|| node.pull_rate(wiring)).map_err(|message| {
        RateError(format!(
            "Node '{node_id}': its pull rate function panicked: {message}"
        ))
    })?;
    match rate {
        None => Ok(None),
        Some(hz) if hz.is_finite() && hz > 0.0 => Ok(Some(hz)),
        Some(hz) => Err(RateError(format!(
            "Node '{node_id}' declares a pull rate of {} Hz; it must be positive and finite",
            py_float(hz)
        ))),
    }
}

/// Looks up node objects by id: the runtime's nodes, or a plain map of them.
pub trait NodeSet {
    /// The node with this id, if any.
    fn node(&self, id: &str) -> Option<&dyn Node>;
}

impl NodeSet for HashMap<Arc<str>, Box<dyn Node>> {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.get(id).map(|n| n.as_ref())
    }
}

/// A plan's node objects as built, before a runtime takes them: looked up one by one,
/// linear in the nodes.
impl NodeSet for Vec<crate::NamedNode> {
    fn node(&self, id: &str) -> Option<&dyn Node> {
        self.iter()
            .find(|(n, _)| &**n == id)
            .map(|(_, node)| node.as_ref())
    }
}

/// Rate drivers and their rates in Hz, in the plan's node order (Python's dict order).
pub type Rates = Vec<(String, f64)>;

/// The nodes that drive the rates, and each one's rate in Hz, in the plan's node order.
///
/// # Errors
/// If a declared rate is not a positive, finite number, or a listener declares a rate or has
/// an output ([`rasl_graph::Node::listens`]).
pub fn find_rate_drivers(plan: &RunPlan, nodes: &dyn NodeSet) -> Result<Rates, RateError> {
    let mut drivers = Vec::new();
    for id in plan.node_order() {
        let Some(node) = nodes.node(id) else { continue };
        let rate = pull_rate_of(id, node, &plan.wiring(id))?;
        if plan.listeners.contains(id) && (rate.is_some() || !node.outputs().is_empty()) {
            return Err(RateError(format!(
                "Node '{id}' listens, so it can have no pull rate and no outputs"
            )));
        }
        if let Some(hz) = rate {
            drivers.push((id.to_string(), hz));
        }
    }
    Ok(drivers)
}

/// Whether `edge` starts at a pushed output: one whose spec says so, or any output of a
/// node with no pull of its own. Its frames are read as last written, without pulling.
pub fn is_pushed(nodes: &dyn NodeSet, edge: &rasl_graph::Edge) -> bool {
    nodes.node(&edge.source).is_some_and(|node| {
        !node.has_pull()
            || node
                .outputs()
                .get(&edge.source_port)
                .is_some_and(|spec| spec.pushed)
    })
}

/// The nodes nothing pulls: not a rate driver, not read as a clock's live rate, and not
/// upstream of either, in plan order. A
/// node a driver reads only through a pushed output delivers without being pulled, so it
/// counts as driven, but what feeds it is not reached through it.
///
/// A listener runs in every tick, so it is listed only when nothing ticks at all. It reaches
/// nothing but the pushed outputs it reads, which deliver on their own; what it waits for in
/// vain is [`find_unheard`]'s.
pub fn find_undriven(
    plan: &RunPlan,
    nodes: &dyn NodeSet,
    drivers: &[(String, f64)],
) -> Vec<String> {
    let mut upstream: HashMap<&str, Vec<(&str, bool)>> = HashMap::new();
    for edge in plan.edges() {
        upstream
            .entry(&edge.target)
            .or_default()
            .push((&edge.source, is_pushed(nodes, edge)));
    }
    let mut driven: BTreeSet<&str> = BTreeSet::new();
    let mut delivers: BTreeSet<&str> = BTreeSet::new();
    let mut pending: Vec<&str> = drivers.iter().map(|(d, _)| d.as_str()).collect();
    if !drivers.is_empty() {
        // A clock's live rate is read in every tick, which runs its source
        pending.extend(plan.clock_inputs.iter().map(|input| &*input.node));
        for listener in &plan.listeners {
            driven.insert(listener);
            let sources = upstream.get(&**listener).into_iter().flatten();
            delivers.extend(sources.filter(|(_, pushed)| *pushed).map(|(id, _)| *id));
        }
    }
    while let Some(id) = pending.pop() {
        if !driven.insert(id) {
            continue;
        }
        for (source, pushed) in upstream.get(id).into_iter().flatten() {
            if *pushed {
                delivers.insert(source);
            } else {
                pending.push(source);
            }
        }
    }
    plan.topological_order
        .iter()
        .filter(|id| !driven.contains(&***id) && !delivers.contains(&***id))
        .map(|id| id.to_string())
        .collect()
}

/// A connection into a listener that will never bring a frame: nothing runs its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unheard {
    /// The listener.
    pub listener: String,
    /// Its input port.
    pub port: String,
    /// The node that never runs.
    pub source: String,
}

/// The connections into listeners whose source is in `undriven` ([`find_undriven`]), in edge
/// order: a listener runs no source, so those inputs stay empty. An input fed by several
/// nodes is named once for each that never runs.
pub fn find_unheard(plan: &RunPlan, undriven: &[String]) -> Vec<Unheard> {
    let mut found: Vec<Unheard> = Vec::new();
    for edge in plan.edges() {
        if plan.listeners.contains(&edge.target) && undriven.iter().any(|id| **id == *edge.source) {
            let unheard = Unheard {
                listener: edge.target.to_string(),
                port: edge.target_port.to_string(),
                source: edge.source.to_string(),
            };
            if !found.contains(&unheard) {
                found.push(unheard);
            }
        }
    }
    found
}

/// When each rate driver is next due.
///
/// A driver of rate `hz` is due at `t0 + n / hz` for n = 0, 1, 2, ... Every driver counts
/// from the same `t0`, so drivers whose periods meet (30 Hz and 20 Hz, every 100 ms) share
/// those ticks. Any positive rate keeps its own period.
#[derive(Debug, Clone)]
pub struct DueTimes {
    rates: Vec<(String, f64)>,
    n: Vec<u64>,
    t0: f64,
    /// What the last move on dropped, by driver: `None` for a driver that did not jump.
    dropped: Vec<Option<u64>>,
}

impl DueTimes {
    /// Drivers due within this much of the earliest one share its tick.
    pub const MERGE_SECONDS: f64 = 1e-6;

    /// Start counting from `t0`. With `now`, each driver starts at its first due time not
    /// before `now`, so a driver that kept its rate across a plan update keeps its timing.
    pub fn new(rates: &[(String, f64)], t0: f64, now: Option<f64>) -> Self {
        let rates: Vec<(String, f64)> = rates.to_vec();
        let n = rates
            .iter()
            .map(|(_, hz)| now.map_or(0, |now| first_at_or_after(t0, *hz, now)))
            .collect();
        let dropped = vec![None; rates.len()];
        Self {
            rates,
            n,
            t0,
            dropped,
        }
    }

    fn index(&self, driver: &str) -> usize {
        self.rates
            .iter()
            .position(|(d, _)| d == driver)
            .unwrap_or_else(|| panic!("no rate driver {driver:?}"))
    }

    /// The next due time of one driver.
    ///
    /// # Panics
    /// If `driver` is not a rate driver.
    pub fn due(&self, driver: &str) -> f64 {
        let i = self.index(driver);
        self.due_at(i)
    }

    fn due_at(&self, i: usize) -> f64 {
        self.t0 + self.n[i] as f64 / self.rates[i].1
    }

    /// The next tick: its time, and the drivers due at it (in rate order). `None` with no driver.
    pub fn next(&self) -> Option<(f64, Vec<String>)> {
        let mut due = DueSinks::default();
        let at = self.next_into(&mut due)?;
        Some((at, due.as_slice().to_vec()))
    }

    /// [`DueTimes::next`] into `due`, reusing its names: allocates nothing once `due` has
    /// held as many drivers, with names as long.
    pub fn next_into(&self, due: &mut DueSinks) -> Option<f64> {
        let earliest = (0..self.rates.len())
            .map(|i| self.due_at(i))
            .fold(f64::INFINITY, f64::min);
        if !earliest.is_finite() {
            return None;
        }
        due.len = 0;
        for (i, (name, _)) in self.rates.iter().enumerate() {
            if self.due_at(i) - earliest < Self::MERGE_SECONDS {
                due.push(name);
            }
        }
        Some(earliest)
    }

    /// Move on after a tick: each driver in `ran` moves to its next due time; then any
    /// driver more than one period late jumps to its first due time not before `now`, and
    /// the times it passes are dropped, not replayed. Returns how many each dropped.
    pub fn advance<S: AsRef<str>>(
        &mut self,
        ran: impl IntoIterator<Item = S>,
        now: f64,
    ) -> BTreeMap<String, u64> {
        self.move_on(ran, now);
        self.dropped()
            .map(|(driver, count)| (driver.to_string(), count))
            .collect()
    }

    /// [`DueTimes::advance`] without building its map: allocates nothing. Returns whether
    /// any driver jumped; [`DueTimes::dropped`] says which, until the next call.
    pub fn move_on<S: AsRef<str>>(&mut self, ran: impl IntoIterator<Item = S>, now: f64) -> bool {
        for driver in ran {
            let i = self.index(driver.as_ref());
            self.n[i] += 1;
        }
        let mut jumped = false;
        for i in 0..self.rates.len() {
            let hz = self.rates[i].1;
            self.dropped[i] = None;
            if now - self.due_at(i) > 1.0 / hz {
                let n = first_at_or_after(self.t0, hz, now);
                self.dropped[i] = Some(n.saturating_sub(self.n[i]));
                self.n[i] = n;
                jumped = true;
            }
        }
        jumped
    }

    /// The drivers the last [`DueTimes::move_on`] made jump, and how many due times each
    /// dropped, in rate order.
    pub fn dropped(&self) -> impl Iterator<Item = (&str, u64)> + '_ {
        self.rates
            .iter()
            .zip(&self.dropped)
            .filter_map(|((driver, _), count)| count.map(|c| (driver.as_str(), c)))
    }
}

/// The drivers due at a tick, kept between ticks so that filling it again allocates nothing.
#[derive(Debug, Clone, Default)]
pub struct DueSinks {
    names: Vec<String>,
    len: usize,
}

impl DueSinks {
    fn push(&mut self, name: &str) {
        if let Some(slot) = self.names.get_mut(self.len) {
            slot.clear();
            slot.push_str(name);
        } else {
            self.names.push(name.to_string());
        }
        self.len += 1;
    }

    /// The drivers' names.
    pub fn as_slice(&self) -> &[String] {
        &self.names[..self.len]
    }
}

fn first_at_or_after(t0: f64, hz: f64, now: f64) -> u64 {
    ((now - t0) * hz - 1e-9).ceil().max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rates(pairs: &[(&str, f64)]) -> Rates {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn test_every_driver_is_first_due_at_t0() {
        let due = DueTimes::new(&rates(&[("a", 30.0), ("b", 20.0)]), 100.0, None);
        assert_eq!(due.next(), Some((100.0, vec!["a".into(), "b".into()])));
    }

    #[test]
    fn test_drivers_share_the_ticks_where_their_periods_meet() {
        let mut due = DueTimes::new(&rates(&[("a", 30.0), ("b", 20.0)]), 0.0, None);
        let mut ticks = Vec::new();
        for _ in 0..9 {
            let (at, drivers) = due.next().unwrap();
            ticks.push(((at * 1000.0).round() as i64, drivers.join(",")));
            due.advance(&drivers, at);
        }
        let expected: Vec<(i64, String)> = [
            (0, "a,b"),
            (33, "a"),
            (50, "b"),
            (67, "a"),
            (100, "a,b"),
            (133, "a"),
            (150, "b"),
            (167, "a"),
            (200, "a,b"),
        ]
        .iter()
        .map(|(t, d)| (*t, d.to_string()))
        .collect();
        assert_eq!(ticks, expected);
    }

    #[test]
    fn test_any_positive_rate_keeps_its_own_period() {
        for hz in [0.5, 2.5, 7.0, 29.97] {
            let mut due = DueTimes::new(&rates(&[("a", hz)]), 5.0, None);
            let mut times = Vec::new();
            for _ in 0..40 {
                let (at, drivers) = due.next().unwrap();
                times.push(at);
                due.advance(&drivers, at);
            }
            for w in times.windows(2) {
                assert!(approx(w[1] - w[0], 1.0 / hz), "{hz}");
            }
        }
    }

    #[test]
    fn test_less_than_a_period_late_runs_late() {
        let mut due = DueTimes::new(&rates(&[("a", 10.0)]), 0.0, None);
        assert!(due.advance(["a"], 0.19).is_empty());
        assert!(approx(due.next().unwrap().0, 0.1));
    }

    #[test]
    fn test_more_than_a_period_late_jumps_to_the_next_due_time() {
        let mut due = DueTimes::new(&rates(&[("a", 10.0)]), 0.0, None);
        assert_eq!(due.advance(["a"], 0.55), rates_u(&[("a", 5)]));
        assert!(approx(due.next().unwrap().0, 0.6));
    }

    fn rates_u(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn test_a_slow_driver_does_not_make_a_fast_one_replay() {
        let mut due = DueTimes::new(&rates(&[("fast", 100.0), ("slow", 1.0)]), 0.0, None);
        let dropped = due.advance(["fast", "slow"], 0.255);
        assert_eq!(dropped, rates_u(&[("fast", 25)]));
        let (at, drivers) = due.next().unwrap();
        assert!(approx(at, 0.26));
        assert_eq!(drivers, vec!["fast".to_string()]);
    }

    #[test]
    fn test_resuming_keeps_each_driver_on_its_own_times() {
        let due = DueTimes::new(&rates(&[("a", 10.0), ("b", 4.0)]), 0.0, Some(0.42));
        assert!(approx(due.due("a"), 0.5));
        assert!(approx(due.due("b"), 0.5));
        let (at, drivers) = due.next().unwrap();
        assert!(approx(at, 0.5));
        assert_eq!(drivers, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn python_float_text() {
        assert_eq!(py_float(0.0), "0.0");
        assert_eq!(py_float(-1.0), "-1.0");
        assert_eq!(py_float(f64::INFINITY), "inf");
        assert_eq!(py_float(f64::NAN), "nan");
        assert_eq!(py_float(2.5), "2.5");
    }
}
