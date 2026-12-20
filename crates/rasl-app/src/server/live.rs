// The live part of the GraphQL schema, which Python's server does not have: the show's
// clocks (`clocks`, pushed as they change, and the `clock` command) and the nodes' events
// (`nodeEvents`). An adapter only: it maps what the runtime publishes ([`RuntimeHandle`])
// and passes commands on, keeps no state and decides nothing.

use std::collections::VecDeque;

use async_graphql::{
    Context, Enum, InputObject, InputValueError, InputValueResult, Object, OneofObject, Scalar,
    ScalarType, SimpleObject, Subscription, Value,
};
use futures_util::Stream;
use rasl_runtime::{ClockCommand, ClockError, ClockRead, ClockReads, NodeEvent as Event};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::watch;

use super::schema::state;

/// An unsigned count up to 64 bits, as a decimal string (GraphQL's Int is 32-bit).
pub(crate) struct Counter(u64);

#[Scalar(name = "Counter")]
impl ScalarType for Counter {
    fn parse(value: Value) -> InputValueResult<Self> {
        match &value {
            Value::String(text) => text.parse().map(Counter).map_err(InputValueError::custom),
            _ => Err(InputValueError::expected_type(value)),
        }
    }

    fn to_value(&self) -> Value {
        Value::String(self.0.to_string())
    }
}

// -- node events -------------------------------------------------------------------------

/// Where a node is.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
#[graphql(name = "NodeState")]
pub(crate) enum NodeState {
    /// Started, and its last pull (if any) succeeded.
    Running,
    /// Started, and its last pull failed.
    Failing,
    /// Not pulled after too many failures in a row, until a reload gives it new settings.
    Disabled,
    /// Its start failed; the runtime retries it.
    FailedToStart,
    /// Stopped.
    Stopped,
}

/// The transition that set a node's state.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
#[graphql(name = "NodeEventKind")]
pub(crate) enum NodeEventKind {
    /// It started.
    Started,
    /// Its start failed.
    StartFailed,
    /// A pull failed.
    Failed,
    /// A pull succeeded after failures.
    Recovered,
    /// It failed too many times in a row and is no longer pulled.
    Disabled,
    /// It took new settings in place.
    UpdateApplied,
    /// Taking new settings in place panicked; it runs on.
    UpdateFailed,
    /// It refused new settings, so the whole reload was refused.
    UpdateRefused,
    /// It was stopped.
    Stopped,
}

/// Every transition of one node object so far, counted by kind.
#[derive(SimpleObject)]
pub(crate) struct NodeCounts {
    failures: Counter,
    recoveries: Counter,
    disabled: Counter,
    updates: Counter,
    start_failures: Counter,
}

/// One node object's state, self-contained: a client that missed earlier events draws the
/// node from the latest one alone.
#[derive(SimpleObject)]
pub(crate) struct NodeEvent {
    /// The node's id.
    node: String,
    /// Which object of that id: a restart replaces the object under the same id with a
    /// higher instance.
    instance: Counter,
    state: NodeState,
    /// The latest transition, the one that set `state`.
    kind: NodeEventKind,
    /// Failures in a row (for RECOVERED, the run it ended); at most 2^24 - 1.
    consecutive_failures: i32,
    counts: NodeCounts,
    /// The object's transition count when `state` was set: orders the events of one
    /// (node, instance). 32-bit and wraps: compare two as serial numbers.
    seq: Counter,
    /// When the transition was recorded, in seconds on the runtime's clock.
    at: f64,
}

/// `event` as the schema gives it; `None` for a node made and never started (no event or
/// state the runtime sends is about one), and, logged, for a state or kind the schema does
/// not have yet.
fn node_event(event: Event) -> Option<NodeEvent> {
    use rasl_runtime::{NodeEventKind as K, NodeState as S};
    let unmapped = || {
        tracing::error!(node = %event.node, state = ?event.state, kind = ?event.kind, "node_event_unmapped");
    };
    let state = match event.state {
        S::Created => return None,
        S::Running => NodeState::Running,
        S::Failing => NodeState::Failing,
        S::Disabled => NodeState::Disabled,
        S::StartFailed => NodeState::FailedToStart,
        S::Stopped => NodeState::Stopped,
        _ => {
            unmapped();
            return None;
        }
    };
    let kind = match event.kind {
        K::Started => NodeEventKind::Started,
        K::StartFailed => NodeEventKind::StartFailed,
        K::Failed => NodeEventKind::Failed,
        K::Recovered => NodeEventKind::Recovered,
        K::Disabled => NodeEventKind::Disabled,
        K::UpdateApplied => NodeEventKind::UpdateApplied,
        K::UpdateFailed => NodeEventKind::UpdateFailed,
        K::UpdateRefused => NodeEventKind::UpdateRefused,
        K::Stopped => NodeEventKind::Stopped,
        _ => {
            unmapped();
            return None;
        }
    };
    let counts = &event.counts;
    Some(NodeEvent {
        node: event.node.to_string(),
        instance: Counter(event.instance),
        state,
        kind,
        consecutive_failures: i32::try_from(event.consecutive_failures).unwrap_or(i32::MAX),
        counts: NodeCounts {
            failures: Counter(counts.failures),
            recoveries: Counter(counts.recoveries),
            disabled: Counter(counts.disabled),
            updates: Counter(counts.updates),
            start_failures: Counter(counts.start_failures),
        },
        seq: Counter(u64::from(event.seq)),
        at: event.at,
    })
}

// -- clocks ------------------------------------------------------------------------------

/// One graph's clock as the show runs it now.
#[derive(SimpleObject)]
pub(crate) struct Clock {
    /// "" for the show's, else the nested graph's path (`left/inner`).
    graph: String,
    /// The clock it sits inside; null for the show's.
    parent: Option<String>,
    /// Its own rate now, against its parent (as the config writes a rate).
    rate: f64,
    /// Its show seconds per wall second: its rate times its parents'.
    wall_rate: f64,
    /// Its show time at `at`; between pushes it advances at `wallRate`.
    show_time: f64,
    /// The wall time of the tick it was read at, on the runtime's clock (node events' `at`).
    at: f64,
    /// The running plan's rate, against its parent.
    plan_rate: f64,
    /// A command set a rate the plan does not say. Ends with a start or rate back to the
    /// plan's, a reload that edits this clock's rate, or the clock's removal.
    commanded: bool,
    /// It follows a live rate input: a command waits until the input goes absent.
    live: bool,
}

fn clocks(reads: ClockReads) -> Vec<Clock> {
    let at = reads.at;
    reads
        .clocks
        .into_iter()
        .map(|read: ClockRead| Clock {
            graph: read.name.to_string(),
            parent: read.parent.map(|p| p.to_string()),
            rate: read.rate,
            wall_rate: read.wall_rate,
            show_time: read.show_time,
            at,
            plan_rate: read.plan_rate,
            commanded: read.commanded,
            live: read.live,
        })
        .collect()
}

/// Ease a clock's rate to `rate` over `seconds` of wall time (0 steps it).
#[derive(InputObject)]
pub(crate) struct SetRateInput {
    rate: f64,
    seconds: f64,
}

/// Ease over `seconds` of wall time (0 steps).
#[derive(InputObject)]
pub(crate) struct EaseInput {
    seconds: f64,
}

/// A command for one clock.
#[derive(OneofObject)]
pub(crate) enum ClockCommandInput {
    /// Ease the rate to `rate`.
    SetRate(SetRateInput),
    /// Ease the rate back to the last non-zero rate set, else the plan's, else 1.
    Start(EaseInput),
    /// Ease the rate to 0.
    Stop(EaseInput),
}

/// Why a clock command was refused.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClockRefusal {
    /// The running graph has no clock at that path.
    NoSuchClock,
    /// A rate or seconds is not a finite number.
    NotFinite,
}

/// A clock command's answer, given at once.
#[derive(SimpleObject)]
pub(crate) struct ClockReply {
    accepted: bool,
    refusal: Option<ClockRefusal>,
}

// -- roots -------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct LiveMutation;

#[Object]
impl LiveMutation {
    /// Move the clock of the graph at path `graph` ("" the show's): accepted, or refused at
    /// once. Every subscriber of `clocks` sees it.
    async fn clock(
        &self,
        ctx: &Context<'_>,
        graph: String,
        command: ClockCommandInput,
    ) -> ClockReply {
        let command = match command {
            ClockCommandInput::SetRate(SetRateInput { rate, seconds }) => {
                ClockCommand::SetRate { rate, seconds }
            }
            ClockCommandInput::Start(EaseInput { seconds }) => ClockCommand::Start { seconds },
            ClockCommandInput::Stop(EaseInput { seconds }) => ClockCommand::Stop { seconds },
        };
        let refusal = match state(ctx).runtime().clock(&graph, command) {
            Ok(()) => None,
            Err(ClockError::NoSuchClock(_)) => Some(ClockRefusal::NoSuchClock),
            Err(ClockError::Command(_)) => Some(ClockRefusal::NotFinite),
            // A plan's errors: `RuntimeHandle::clock` checks a command only for the two above
            // (listed one by one, so a new error fails to build here until it is mapped)
            Err(
                e @ (ClockError::Show(_)
                | ClockError::Duplicate(_)
                | ClockError::Parent(_)
                | ClockError::Rate { .. }
                | ClockError::Unknown { .. }
                | ClockError::InputClock(_)
                | ClockError::InputNode { .. }),
            ) => unreachable!("a clock command refused with a plan's error: {e}"),
        };
        ClockReply {
            accepted: refusal.is_none(),
            refusal,
        }
    }
}

/// The states `states` reads now, then each event `events` receives; after `events` fell
/// behind, the states again (the events lost meanwhile are not sent).
fn node_event_stream(
    events: broadcast::Receiver<Event>,
    states: impl Fn() -> Vec<Event> + Send + 'static,
) -> impl Stream<Item = NodeEvent> {
    let queue: VecDeque<Event> = states().into();
    futures_util::stream::unfold(
        (states, events, queue),
        |(states, mut events, mut queue)| async move {
            loop {
                if let Some(event) = queue.pop_front() {
                    match node_event(event) {
                        Some(event) => return Some((event, (states, events, queue))),
                        None => continue,
                    }
                }
                match events.recv().await {
                    Ok(event) => queue.push_back(event),
                    Err(RecvError::Lagged(_)) => queue.extend(states()),
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    )
}

/// The clocks `reads` reads now, then again each time `changes` bumps; ends when its sender
/// (the runtime's control side) is dropped.
fn clock_stream(
    mut changes: watch::Receiver<u64>,
    reads: impl Fn() -> ClockReads + Send + 'static,
) -> impl Stream<Item = Vec<Clock>> {
    changes.mark_unchanged();
    futures_util::stream::unfold(
        (reads, changes, true),
        |(reads, mut changes, first)| async move {
            if !first {
                // Marks the value seen; an error is the runtime gone
                changes.changed().await.ok()?;
            }
            Some((clocks(reads()), (reads, changes, false)))
        },
    )
}

#[derive(Default)]
pub(crate) struct LiveSubscription;

#[Subscription]
impl LiveSubscription {
    /// Every node's state first, then each change as it happens; every node's state again
    /// after falling behind (events lost meanwhile are not sent).
    async fn node_events(&self, ctx: &Context<'_>) -> impl Stream<Item = NodeEvent> {
        let handle = state(ctx).runtime().clone();
        // Subscribe first, then read the states: nothing is missed between them
        let events = handle.events();
        node_event_stream(events, move || handle.node_states())
    }

    /// Every clock first; again on a command, a reload's clocks, the end of a command, and
    /// at the statistics interval (0.1 s) while any clock eases or follows a live input.
    /// Ends when the runtime does.
    async fn clocks(&self, ctx: &Context<'_>) -> impl Stream<Item = Vec<Clock>> {
        let handle = state(ctx).runtime().clone();
        let changes = handle.clock_changes();
        clock_stream(changes, move || handle.clocks())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures_util::StreamExt;
    use rasl_runtime::{NodeCounts, NodeEventKind, NodeState};

    use super::*;

    fn failed(seq: u32) -> Event {
        Event {
            node: "a".into(),
            instance: 1,
            state: NodeState::Failing,
            kind: NodeEventKind::Failed,
            consecutive_failures: seq,
            counts: NodeCounts::default(),
            coalesced: 1,
            seq,
            at: 0.0,
        }
    }

    #[tokio::test]
    async fn test_node_events_sends_every_node_again_after_falling_behind() {
        let (sender, events) = broadcast::channel(2);
        let now = Arc::new(Mutex::new(vec![failed(1)]));
        let states = {
            let now = Arc::clone(&now);
            move || now.lock().unwrap().clone()
        };
        let stream = node_event_stream(events, states);
        futures_util::pin_mut!(stream);
        let seq = |event: Option<NodeEvent>| event.expect("an event").seq.0;
        assert_eq!(seq(stream.next().await), 1, "the states first");

        // Three events into room for two: the first is lost
        *now.lock().unwrap() = vec![failed(9)];
        for n in 2..=4 {
            sender.send(failed(n)).unwrap();
        }
        assert_eq!(
            seq(stream.next().await),
            9,
            "the states again, read after the loss"
        );
        assert_eq!(seq(stream.next().await), 3);
        assert_eq!(seq(stream.next().await), 4);
        drop(sender);
        assert!(stream.next().await.is_none(), "ends with the runtime");
    }

    #[tokio::test]
    async fn test_clocks_sends_the_clocks_then_each_change_and_ends_with_the_runtime() {
        let (sender, changes) = watch::channel(0u64);
        let reads = Arc::new(Mutex::new(0.0));
        let read = {
            let reads = Arc::clone(&reads);
            move || ClockReads {
                at: *reads.lock().unwrap(),
                clocks: Vec::new(),
            }
        };
        // A bump before the subscription is not news to it
        sender.send_modify(|n| *n += 1);
        let stream = clock_stream(changes, read);
        futures_util::pin_mut!(stream);
        assert!(stream.next().await.is_some(), "the clocks first");
        let pending = futures_util::poll!(stream.next());
        assert!(pending.is_pending(), "nothing more until a bump");
        *reads.lock().unwrap() = 1.0;
        sender.send_modify(|n| *n += 1);
        assert!(stream.next().await.is_some(), "again on a bump");
        drop(sender);
        assert!(stream.next().await.is_none(), "ends with the runtime");
    }
}
