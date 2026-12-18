//! Settle: when the newest plan update has finished easing, judged on the show after each
//! tick and each swap, with scalars only (no allocation, lock or system call).
//!
//! A *counted* ease is one the lights show at a tick:
//!
//! - a reload crossfade not yet done whose sink filled with it at this tick
//!   ([`FadeSet::holds_settle`]);
//! - a node pulled at this tick whose [`rasl_graph::Node::fading`] is true, for at most the
//!   transition of its last in-place update from the first tick Settle saw it fading
//!   ([`NodeRuntime::ease_ends_by`]), so a node that never reads the setting cannot hold the
//!   reply for ever;
//! - a clock config rate edit an update started, or the release of a clock whose live input
//!   an update removed, whose end is after this tick ([`ShowClocks::update_eases`]). A live
//!   clock command is never counted, and cuts an update's edit on its clock.
//!
//! The newest generation is settled at the first tick at which nothing counted is shown, the
//! clock set its update committed is in (when it edits a clock rate), and every running sink
//! (a rate driver neither disabled nor unstarted) has filled since the last tick something
//! counted was shown, or since the swap. A plan with no rate driver shows nothing: it settles
//! at the swap. Which updates' eases hold the reply when updates overlap is [`HELD_EASES`].
//!
//! The reply goes back as [`crate::show::Ret::Settled`] on the show thread, or straight into
//! the runtime's `watch` inline; the [`crate::Updater`] reads it.

use std::collections::BTreeSet;

use rasl_graph::TickContext;

use crate::clocks::ShowClocks;
use crate::fade::FadeSet;
use crate::lifecycle::NodeMap;
use crate::panic::catch;
use crate::timing::Rates;
use crate::update::Generation;

/// Which eases hold SETTLED when one update's eases still run as a newer one is judged.
/// Open with the owner (Q1); [`HELD_EASES`] is the one place it is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeldEases {
    /// Every ease any update started that is still running: SETTLED means nothing an update
    /// started still moves (the lights are at rest but for live input and live clock
    /// commands).
    EveryUpdate,
    /// Only the eases the newest update started. The release of a clock whose live input an
    /// update removed carries no generation (it always starts at its update's swap), so
    /// under this choice it would also need one.
    #[allow(dead_code)] // the other answer to Q1, kept so switching is one line
    LatestUpdate,
}

/// The answer to Q1 the runtime ships: option B.
pub(crate) const HELD_EASES: HeldEases = HeldEases::EveryUpdate;

/// Whether an ease `started_by` an update holds the reply for the update `judged`.
pub(crate) fn holds(started_by: Generation, judged: Generation) -> bool {
    match HELD_EASES {
        HeldEases::EveryUpdate => true,
        HeldEases::LatestUpdate => started_by == judged,
    }
}

/// The clock eases plan updates started, as the clock set the show holds carries them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct UpdateEases {
    /// The newest update whose clock rate edits the control side has applied.
    pub(crate) committed: Generation,
    /// The latest end, in tick time (`TickContext::t`), of a config rate edit still in a
    /// rate curve, cut where a live command on its clock starts; `-inf` for none.
    pub(crate) ends_at: f64,
}

impl Default for UpdateEases {
    fn default() -> Self {
        Self {
            committed: Generation::START,
            ends_at: f64::NEG_INFINITY,
        }
    }
}

/// What Settle reads after a tick: the show's parts that hold eases, and its sinks.
pub(crate) struct Eases<'a> {
    pub(crate) fades: &'a FadeSet,
    pub(crate) clocks: &'a ShowClocks,
    /// Mutable for each node's [`NodeRuntime::ease_ends_by`] and `ease_seconds`.
    pub(crate) nodes: &'a mut NodeMap,
    pub(crate) drivers: &'a Rates,
    pub(crate) disabled: &'a BTreeSet<String>,
    pub(crate) unstarted: &'a BTreeSet<String>,
}

/// The show's settle state: scalars only, nothing per node.
#[derive(Debug)]
pub(crate) struct Settle {
    /// The newest generation swapped in; only it is judged.
    generation: Generation,
    /// Whether it is still to be reported.
    pending: bool,
    /// It edits a clock rate: wait for a clock set with `committed >= generation`.
    awaits_commit: bool,
    /// Wall time (`TickContext::wall_time`) of the last tick a counted ease was shown, or of
    /// the swap: every running sink must fill after it.
    shown_until: f64,
    /// Wall time of the last tick.
    last_wall: f64,
    /// A reply ready to send, or that the return queue had no room for (latest wins).
    unsent: Option<Generation>,
}

impl Default for Settle {
    fn default() -> Self {
        Self {
            generation: Generation::START,
            pending: false,
            awaits_commit: false,
            shown_until: f64::NEG_INFINITY,
            last_wall: f64::NEG_INFINITY,
            unsent: None,
        }
    }
}

impl Settle {
    /// At a swap to `generation`, at the runtime clock's `now` (later than every new node's
    /// start, so a sink started for this update counts as filled only once it fills): an
    /// older pending one is dropped unreported. `clock_edits`: the update edits a clock's
    /// config rate. `driven`: the new plan has a rate driver; without one nothing ticks or
    /// shows, so the reply is ready here.
    pub(crate) fn swapped(
        &mut self,
        generation: Generation,
        now: f64,
        clock_edits: bool,
        driven: bool,
    ) {
        self.generation = generation;
        self.pending = true;
        self.awaits_commit = clock_edits;
        self.shown_until = now.max(self.last_wall);
        self.unsent = None;
        if !driven {
            self.ready();
        }
    }

    /// After the tick `tick`. While pending: one pass over the nodes (`fading()` only for
    /// those pulled at this tick with an ease to report), one over the fades, one lookup per
    /// rate driver. One branch once settled.
    pub(crate) fn after_tick(&mut self, tick: &TickContext, eases: Eases<'_>) {
        self.last_wall = tick.wall_time;
        if !self.pending {
            return;
        }
        let (t, wall, judged) = (tick.t, tick.wall_time, self.generation);
        // Every kind is looked at each tick: a node's cap starts at the first tick it is seen
        let fading = nodes_easing(eases.nodes, wall, judged);
        let faded = eases.fades.holds_settle(t, judged);
        let clocks = eases.clocks.update_eases();
        if clocks.committed >= judged {
            self.awaits_commit = false;
        }
        let clocked = clocks.ends_at > t || eases.clocks.release_ends_at() > t;
        if fading || faded || clocked {
            self.shown_until = wall;
            return;
        }
        if self.awaits_commit {
            return;
        }
        let filled = eases.drivers.iter().all(|(id, _)| {
            if eases.disabled.contains(id.as_str()) || eases.unstarted.contains(id.as_str()) {
                return true;
            }
            eases.nodes.get(id.as_str()).is_none_or(|runtime| {
                !runtime.node.has_pull() || runtime.last_invoke_time > self.shown_until
            })
        });
        if filled {
            self.ready();
        }
    }

    /// The reply ready to send, if any; once.
    pub(crate) fn take_reply(&mut self) -> Option<Generation> {
        self.unsent.take()
    }

    /// Keep a reply the return queue had no room for, to send later.
    pub(crate) fn keep_reply(&mut self, generation: Generation) {
        if self.unsent.is_none() {
            self.unsent = Some(generation);
        }
    }

    fn ready(&mut self) {
        self.pending = false;
        self.unsent = Some(self.generation);
    }
}

/// Whether any node pulled at the tick at `wall` shows an in-place ease that holds the reply
/// for `judged`. A node is asked only while it has an ease to report (`ease_seconds > 0`)
/// and within its cap; one that answers false, or panics, is done with this ease.
fn nodes_easing(nodes: &mut NodeMap, wall: f64, judged: Generation) -> bool {
    let mut easing = false;
    for (id, runtime) in nodes.iter_mut() {
        if runtime.ease_seconds <= 0.0 || runtime.last_invoke_time != wall {
            continue;
        }
        if wall >= runtime.ease_ends_by {
            runtime.ease_seconds = 0.0;
            continue;
        }
        let fading = match catch(|| runtime.node.fading()) {
            Ok(fading) => fading,
            Err(message) => {
                tracing::error!(node_id = %id, error = %message, "node_fading_failed");
                false
            }
        };
        if !fading {
            runtime.ease_seconds = 0.0;
            continue;
        }
        if runtime.ease_ends_by.is_nan() {
            runtime.ease_ends_by = wall + runtime.ease_seconds;
        }
        easing |= holds(runtime.eased_by, judged);
    }
    easing
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    use rasl_graph::{Edge, Node};

    use crate::alloc_check::Step;
    use crate::plan::{PlanUpdate, RunPlan};
    use crate::runtime::{Runtime, RuntimeOptions};
    use crate::show::{ShowMode, ShowThreadOptions};

    /// R2, "It's all event driven": on the show thread, each settled reply wakes the control
    /// side itself. None is taken after the control side's backstop wait ran out instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_settled_reply_wakes_the_control_side_never_the_backstop() {
        let chain = |source: &str| {
            RunPlan::new([source, "sink"]).connect(Edge::new(source, "out", "sink", "in"))
        };
        let nodes: Vec<(String, Box<dyn Node>)> = vec![
            ("a".into(), Box::new(Step::new("a", None))),
            ("sink".into(), Box::new(Step::new("sink", Some(100.0)))),
        ];
        let options = RuntimeOptions {
            show: ShowMode::Thread(ShowThreadOptions::default()),
            ..RuntimeOptions::default()
        };
        let (mut rt, mut updater) = Runtime::new(chain("a"), nodes, options).unwrap();
        let (handle, shared) = (rt.handle(), Arc::clone(&rt.shared));
        let driver = tokio::spawn(async move {
            let mut settled = Vec::new();
            // Crossfades of 0.15 s and 0.25 s settle in the middle of a 0.1 s wait
            for (n, (old, new)) in [("a", "b"), ("b", "c"), ("c", "d")].into_iter().enumerate() {
                let mut update = PlanUpdate::new(chain(new));
                update.nodes = vec![(new.into(), Box::new(Step::new(new, None)))];
                update.added = vec![new.into()];
                update.removed = vec![old.into()];
                update.rerouted = vec!["sink".into()];
                update.transition = if n == 1 { 0.25 } else { 0.15 };
                let g = updater.update(update).await.unwrap().generation;
                let reply = tokio::time::timeout(Duration::from_secs(5), updater.settled());
                settled.push((g, reply.await.expect("the reply comes")));
            }
            handle.stop();
            settled
        });
        rt.run().await.unwrap();
        let settled = driver.await.unwrap();
        assert!(settled.iter().all(|(g, s)| Some(*g) == *s), "{settled:?}");
        assert_eq!(shared.settled_by_backstop.load(Ordering::SeqCst), 0);
        crate::testing::assert_released(&rt).await;
    }
}
