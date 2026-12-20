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
use crate::lifecycle::{NodeMap, NodeRuntime};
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
    /// Mutable for each node's `ease_ends_by` and `ease_seconds`.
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
    /// Some node may still have an in-place ease to report (`ease_seconds > 0`): set where
    /// one is given ([`Settle::eased_in_place`]), cleared by the pass that finds none, so
    /// while it is false a tick walks no node.
    nodes_may_ease: bool,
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
            nodes_may_ease: false,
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

    /// At a swap, a node took an in-place update from `generation` with `transition`
    /// seconds: Settle asks it whether it eases, for at most the transition.
    pub(crate) fn eased_in_place(
        &mut self,
        runtime: &mut NodeRuntime,
        transition: f64,
        generation: Generation,
    ) {
        runtime.ease_seconds = if transition > 0.0 { transition } else { 0.0 };
        runtime.ease_ends_by = f64::NAN;
        runtime.eased_by = generation;
        self.nodes_may_ease |= runtime.ease_seconds > 0.0;
    }

    /// After the tick `tick`. While pending: one pass over the nodes while some node may
    /// have an in-place ease to report (`fading()` only for those pulled at this tick with
    /// one), one over the fades, one lookup per rate driver. One branch once settled.
    pub(crate) fn after_tick(&mut self, tick: &TickContext, eases: Eases<'_>) {
        self.last_wall = tick.wall_time;
        if !self.pending {
            return;
        }
        let (t, wall, judged) = (tick.t, tick.wall_time, self.generation);
        // Every kind is looked at each tick: a node's cap starts at the first tick it is seen
        let fading = self.nodes_may_ease
            && nodes_easing(eases.nodes, wall, judged, &mut self.nodes_may_ease);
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
/// `may_ease` becomes whether any node still has an ease to report after this pass.
fn nodes_easing(nodes: &mut NodeMap, wall: f64, judged: Generation, may_ease: &mut bool) -> bool {
    let (mut easing, mut left) = (false, false);
    for (id, runtime) in nodes.iter_mut() {
        if runtime.ease_seconds <= 0.0 {
            continue;
        }
        if runtime.last_invoke_time != wall {
            left = true;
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
        left = true;
        easing |= holds(runtime.eased_by, judged);
    }
    *may_ease = left;
    easing
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    use rasl_graph::{Edge, Node};

    use super::*;
    use crate::alloc_check::Step;
    use crate::ledger::Ledger;
    use crate::plan::{PlanUpdate, RunPlan};
    use crate::push::PushHub;
    use crate::runtime::{Runtime, RuntimeOptions};
    use crate::show::{ShowMode, ShowThreadOptions};

    /// The show's parts with nothing easing; `nodes` as given; no rate driver, so every
    /// running sink counts as filled.
    fn after(settle: &mut Settle, tick: &TickContext, nodes: &mut NodeMap) {
        let (fades, clocks) = (FadeSet::default(), ShowClocks::default());
        let (drivers, none) = (Rates::new(), BTreeSet::new());
        settle.after_tick(
            tick,
            Eases {
                fades: &fades,
                clocks: &clocks,
                nodes,
                drivers: &drivers,
                disabled: &none,
                unstarted: &none,
            },
        );
    }

    /// On the show thread the show ticks between the swap and the control side's clock
    /// commit, and until then the clock set it reads carries no ease for the update (its
    /// `committed` is older): a clock-rate-only update must not settle there, before its
    /// ease starts. The same ticks settle an update with no clock edit at once.
    #[test]
    fn a_clock_rate_edit_waits_for_its_clock_commit_before_it_settles() {
        let mut nodes = NodeMap::new();
        let mut settle = Settle::default();
        settle.swapped(Generation(1), 0.0, true, true);
        for n in 1u8..=4 {
            let t = f64::from(n) * 0.125;
            after(
                &mut settle,
                &TickContext::new(u64::from(n), t, 0.125, t),
                &mut nodes,
            );
            assert_eq!(
                settle.take_reply(),
                None,
                "settled at tick {n}, before the commit"
            );
        }
        settle.swapped(Generation(2), 0.5, false, true);
        after(
            &mut settle,
            &TickContext::new(5, 0.625, 0.125, 0.625),
            &mut nodes,
        );
        assert_eq!(settle.take_reply(), Some(Generation(2)));
    }

    /// A tick walks the nodes only while one may have an in-place ease to report: none
    /// after an update that eased no node in place, and none once the last such ease is
    /// done; a node not pulled at a tick keeps its ease to report.
    #[test]
    fn the_nodes_are_walked_only_while_one_may_ease_in_place() {
        let id: Arc<str> = Arc::from("a");
        let mut runtime = NodeRuntime::new(
            &id,
            Box::new(Step::new("a", None)),
            &PushHub::new(),
            &Ledger::new(),
        );
        let mut settle = Settle::default();
        settle.swapped(Generation(1), 0.0, false, true);
        settle.eased_in_place(&mut runtime, 0.0, Generation(1));
        assert!(!settle.nodes_may_ease, "no transition, no ease");
        settle.eased_in_place(&mut runtime, 2.0, Generation(1));
        assert!(settle.nodes_may_ease);
        let mut nodes = NodeMap::from([(id, runtime)]);
        // Not pulled at this tick (it last ran at 0): still to be asked
        after(
            &mut settle,
            &TickContext::new(1, 0.125, 0.125, 0.125),
            &mut nodes,
        );
        assert!(settle.nodes_may_ease);
        // Pulled, and not fading: done with its ease, so no node is walked from here on
        nodes.get_mut("a").unwrap().last_invoke_time = 0.25;
        settle.swapped(Generation(2), 0.25, false, true);
        after(
            &mut settle,
            &TickContext::new(2, 0.25, 0.125, 0.25),
            &mut nodes,
        );
        assert!(!settle.nodes_may_ease);
        assert_eq!(nodes["a"].ease_seconds, 0.0);
    }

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
