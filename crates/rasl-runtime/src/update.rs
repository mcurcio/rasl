//! Plan updates from the outside: the [`Updater`], the one right to send them, and what the
//! runtime answers ([`UpdateReport`], [`UpdateError`]).
//!
//! The updater is made with its runtime ([`crate::Runtime::new`]) and is not `Clone`, so a
//! runtime has exactly one sender of updates. It takes `&mut self` for each update and
//! returns once the update is applied or refused: one update is in flight at a time by
//! construction, and there is no "already pending" error. It also hears when the show has
//! finished easing into an update ([`Updater::settled`]).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::{oneshot, watch};

use crate::plan::PlanUpdate;
use crate::runtime::{Answer, Runtime, Shared, UpdateRefused};

/// The number the runtime gives each plan update it accepts, in order: the plan a runtime
/// starts with is [`Generation::START`], each update it applies the next. An update it
/// refuses gets none. A reply about an update ([`Updater::settled`]) names it by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Generation(pub u64);

impl Generation {
    /// The plan the runtime started with. Settled from the start: no update eased it.
    pub const START: Generation = Generation(0);

    /// The generation after this one.
    pub(crate) fn next(self) -> Generation {
        Generation(self.0 + 1)
    }
}

impl std::fmt::Display for Generation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// What an update changed, by node id, as the runtime applied it (the system page's
/// `UpdateSummary`). The one home of these lists: rasl-config's change events re-export it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateSummary {
    /// Nodes started new.
    pub added: Vec<Arc<str>>,
    /// Nodes stopped.
    pub removed: Vec<Arc<str>>,
    /// Stopped and started new: those the update restarts, and those whose new settings
    /// their type cannot take in place (a type change, a setting outside the type's reload
    /// check), which the runtime rebuilt while preparing.
    pub restarted: Vec<Arc<str>>,
    /// Took new settings without a restart: a running node at the swap, eased over
    /// `fade_seconds` where the setting is continuous; a node not yet started at once.
    /// Never also in `restarted`.
    pub updated_in_place: Vec<Arc<str>>,
    /// Nodes whose incoming connections alone changed.
    pub rerouted: Vec<Arc<str>>,
    /// The update's transition, in seconds.
    pub fade_seconds: f64,
}

/// The runtime's answer to an update it applied.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateReport {
    /// The generation the show runs from the swap on.
    pub generation: Generation,
    /// What it changed, after preparing (a node rebuilt for its settings is `restarted`).
    pub summary: UpdateSummary,
}

/// Why an update was not applied. The old plan runs on untouched in every case.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum UpdateError {
    /// The runtime refused it.
    #[error(transparent)]
    Refused(#[from] UpdateRefused),
    /// The run ended, or the runtime was dropped, before the update was applied; also every
    /// update sent after the runtime was dropped.
    #[error("the runtime stopped before the update was applied")]
    Stopped,
}

/// The one right to send plan updates to a [`Runtime`]: made with it ([`Runtime::new`]),
/// exactly one per runtime, not `Clone`. `Send`, not `Sync`.
///
/// One update is in flight at a time, by construction: [`Updater::update`] takes
/// `&mut self` and returns once the update is applied or refused. There is no "already
/// pending" error: a call made after an earlier call's future was dropped first waits for
/// that update to end. Dropping the updater changes nothing in the running show; no update
/// can be sent again.
pub struct Updater {
    shared: Arc<Shared>,
    /// The answer to an update whose `update` future was dropped before it came: the next
    /// call waits for it first.
    previous: Option<oneshot::Receiver<Answer>>,
    /// The newest generation the show reported settled; closed when the runtime is dropped.
    settled: watch::Receiver<Generation>,
    /// `Send` but not `Sync`: one task sends updates.
    _not_sync: std::marker::PhantomData<std::cell::Cell<()>>,
}

impl std::fmt::Debug for Updater {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updater").finish_non_exhaustive()
    }
}

impl Updater {
    pub(crate) fn new(shared: Arc<Shared>, settled: watch::Receiver<Generation>) -> Self {
        Self {
            shared,
            previous: None,
            settled,
            _not_sync: std::marker::PhantomData,
        }
    }

    /// The next generation the show reports settled, newer than the last this returned:
    /// the eases that hold SETTLED have ended (every ease an update started that is still
    /// running; never a live clock command) and every running sink has shown it, by the
    /// show's ticks (never a timer). Only the newest generation the show runs is ever
    /// reported; one a newer update overtook never is, so replies skip numbers. Latest wins:
    /// two replies between calls give the newer. Woken by the reply itself, never by a
    /// poll. Cancel-safe.
    ///
    /// `None` once the runtime is dropped, at once on every later call: a loop must stop
    /// asking then (a guarded `select!` arm), or it spins.
    pub async fn settled(&mut self) -> Option<Generation> {
        self.settled.changed().await.ok()?;
        Some(*self.settled.borrow_and_update())
    }

    /// The newest generation reported settled so far ([`Generation::START`] before any).
    pub fn last_settled(&self) -> Generation {
        *self.settled.borrow()
    }

    /// Replace the running plan with `update`'s at the next tick boundary, made before it
    /// is broken: nodes it removes or replaces are stopped, nodes it adds are started, nodes
    /// that take new settings in place get them, and every other node keeps running
    /// untouched while the routing and the rates are rebuilt around it. Returns the report
    /// once the show has taken it. Waits only for the runtime's control side, which the
    /// show's reply wakes at once. While the runtime exists but is not running, the update
    /// waits for the next [`Runtime::run`]. Dropping the future does not withdraw an update
    /// already handed over; its report is lost, and the next call waits for it to end
    /// first.
    ///
    /// # Errors
    /// [`UpdateError::Refused`] when the runtime refuses it; [`UpdateError::Stopped`] when
    /// the run ends before applying it, when the runtime is dropped meanwhile, and at once
    /// once the runtime is dropped.
    pub async fn update(&mut self, update: PlanUpdate) -> Result<UpdateReport, UpdateError> {
        if let Some(previous) = self.previous.take() {
            let _ = previous.await;
        }
        let answer = self.hand_over(update)?;
        self.shared.wake.notify_one();
        self.wait(answer).await
    }

    /// Apply `update` to `runtime` now, between two ticks, as the run loop would: for
    /// tests and tools that tick by hand ([`crate::Ticker`]); `&mut Runtime` holds that it
    /// is not running. An update still waiting from a dropped [`Updater::update`] is
    /// applied first.
    ///
    /// # Panics
    /// When `runtime` is not the runtime this updater was made with.
    ///
    /// # Errors
    /// [`UpdateError::Refused`] when the runtime refuses it.
    pub async fn update_now(
        &mut self,
        runtime: &mut Runtime,
        update: PlanUpdate,
    ) -> Result<UpdateReport, UpdateError> {
        assert!(
            runtime.is_updated_by(&self.shared),
            "Updater::update_now: this runtime is not the one the updater was made with"
        );
        if let Some(previous) = self.previous.take() {
            runtime.apply_pending_update().await;
            let _ = previous.await;
        }
        let answer = self.hand_over(update)?;
        runtime.apply_pending_update().await;
        self.wait(answer).await
    }

    /// Put `update` where the control side takes it, unless the runtime is gone.
    fn hand_over(&mut self, update: PlanUpdate) -> Result<oneshot::Receiver<Answer>, UpdateError> {
        let mut pending = self.shared.pending.lock().expect("pending lock");
        // Checked under the lock the runtime's drop takes: an update put after it would wait
        // for nobody
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(UpdateError::Stopped);
        }
        let (tx, rx) = oneshot::channel();
        debug_assert!(pending.is_none(), "one update in flight per updater");
        *pending = Some((update, tx));
        Ok(rx)
    }

    /// Wait for `answer`; if this future is dropped first, the next call waits for it.
    async fn wait(
        &mut self,
        answer: oneshot::Receiver<Answer>,
    ) -> Result<UpdateReport, UpdateError> {
        let previous = self.previous.insert(answer);
        let answer = previous.await;
        self.previous = None;
        match answer {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(refused)) => Err(UpdateError::Refused(refused)),
            Err(_) => Err(UpdateError::Stopped),
        }
    }
}
