//! The runtime's registry of shared resources. A port of `runtime/resources.py`.
//!
//! Each resource is counted by holder. It opens on the first `acquire` and closes when the
//! last holder releases it. A plan update is make-before-break: the new nodes start while
//! the old ones still run and hold their resources, and the swap then retires the old ones,
//! so a resource both use is taken up by the new holder before the old one lets go and is
//! never closed and reopened in between (no socket rebound). For the short window between
//! the new node's start and the swap both hold it (count 2): fine for UDP senders and the
//! shared sACN receiver; untested on hardware for a Govee `razer` stream, whose start sends
//! an enable. [`ResourceRegistry::begin_deferring`] (a resource nobody holds stays open until
//! the deferral ends) is kept for a stop-before-start order, which the runtime no longer uses
//! (owner, 2026-11-20, rasl-2lg.1).
//!
//! A resource's `open` may itself acquire other resources (an sACN output acquires its
//! sender). Those finish opening first, so [`ResourceRegistry::close_all`] closes in the
//! reverse order that opens completed: a resource closes before what it depends on.
//!
//! The end-of-tick hooks of the open resources reach the show as a list the control side
//! republishes through a triple buffer whenever it changes ([`EndTicks`]), so calling them
//! takes no lock and allocates nothing. A hook runs on the list the show took at the start
//! of its call, so one whose resource is closing may still be called once more meanwhile;
//! before, it could too, for the length of one call.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rasl_graph::node::context::{CloseFn, OpenFn, SharedResource};
use rasl_graph::{EndOfTick, ResourceError, ResourceKey, Resources, TickContext};
use tokio::sync::watch;
use triple_buffer::{triple_buffer, Input, Output};

use crate::panic::panic_message;

/// Where an entry is in its life, as its waiters see it.
#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Opening,
    Open,
    /// The open failed; every waiter gets this error.
    Failed(String),
    /// The opener was cancelled: waiters open it themselves.
    Retry,
    Closing,
    Closed,
}

struct Entry {
    id: u64,
    phase: watch::Sender<Phase>,
    value: Option<SharedResource>,
    close: Option<CloseFn>,
    holders: usize,
    open_seq: u64,
    /// The first end-of-tick hook registered; later ones are ignored.
    hook: Option<Arc<Hooked>>,
}

/// An open resource's end-of-tick hook, as the show calls it.
pub(crate) struct Hooked {
    key: ResourceKey,
    hook: Arc<dyn EndOfTick>,
    /// When it last failed and was logged (`f64` bits; NaN for never). Only the show writes.
    logged_at: AtomicU64,
}

type HookList = Arc<Vec<Arc<Hooked>>>;

/// The show's end of the end-of-tick hooks: it calls them, in the order their resources
/// opened, without a lock.
pub(crate) struct EndTicks {
    hooks: Output<HookList>,
    clock: Option<Arc<dyn crate::clock::Clock>>,
}

impl EndTicks {
    /// Call every hook. One that fails or panics is logged (at most once per
    /// [`ResourceRegistry::END_TICK_ERROR_LOG_SECONDS`] each) and the rest still run.
    pub(crate) fn run(&mut self, tick: &TickContext) {
        self.hooks.update();
        for hooked in self.hooks.output_buffer().iter() {
            let error =
                match std::panic::catch_unwind(AssertUnwindSafe(|| hooked.hook.end_tick(tick))) {
                    Ok(Ok(())) => continue,
                    Ok(Err(error)) => error.0,
                    Err(panic) => format!("panicked: {}", panic_message(&*panic)),
                };
            let now = self.clock.as_ref().map_or(tick.wall_time, |c| c.now());
            let last = f64::from_bits(hooked.logged_at.load(Ordering::Relaxed));
            if last.is_nan() || now - last >= ResourceRegistry::END_TICK_ERROR_LOG_SECONDS {
                hooked.logged_at.store(now.to_bits(), Ordering::Relaxed);
                tracing::error!(resource = %hooked.key, error = %error, "resource_end_tick_failed");
            }
        }
    }
}

impl EndTicks {
    /// With nothing ticking (after a run's resources closed), let go of the hook lists the
    /// triple buffer still holds, so a closed resource (its socket, its task's mailbox) is
    /// freed now, on the control side, and not at the next run's first tick: the show's end
    /// keeps the list it last took until it updates, and the buffer's other slots keep older
    /// ones. Both ends are replaced by a new pair holding only the current list; the old
    /// pair is dropped here, after the registry's lock is let go.
    pub(crate) fn release_stale(&mut self, registry: &ResourceRegistry) {
        let stale = {
            let mut inner = registry.lock();
            let (input, output) = triple_buffer(&inner.hook_list());
            let input = inner.hooks.replace(input);
            (input, std::mem::replace(&mut self.hooks, output))
        };
        drop(stale);
    }
}

impl Entry {
    fn phase(&self) -> Phase {
        self.phase.borrow().clone()
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<ResourceKey, Entry>,
    deferring: usize,
    seq: u64,
    next_id: u64,
    /// The control side's end of the hook list.
    hooks: Option<Input<HookList>>,
    /// Resources [`ResourceRegistry::close_all`] closed while still held, with their holders.
    leaked: Vec<(ResourceKey, usize)>,
}

impl Inner {
    /// The hooks of the open resources, in the order they opened.
    fn hook_list(&self) -> HookList {
        let mut open: Vec<&Entry> = self
            .entries
            .values()
            .filter(|e| e.hook.is_some() && e.phase() == Phase::Open)
            .collect();
        open.sort_by_key(|e| e.open_seq);
        Arc::new(open.into_iter().filter_map(|e| e.hook.clone()).collect())
    }

    /// Republish the hooks of the open resources, in the order they opened.
    fn publish_hooks(&mut self) {
        let list = self.hook_list();
        if let Some(input) = self.hooks.as_mut() {
            // The list this replaces is freed here, on the control side
            input.write(list);
        }
    }
}

/// Opens, shares and closes the resources a runtime's nodes ask for.
pub struct ResourceRegistry {
    inner: Mutex<Inner>,
    /// The show's end of the hook list, until a show takes it.
    end_ticks: Mutex<Option<EndTicks>>,
}

impl Default for ResourceRegistry {
    fn default() -> Self {
        Self::build(None)
    }
}

impl std::fmt::Debug for ResourceRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        f.debug_struct("ResourceRegistry")
            .field("entries", &inner.entries.keys().collect::<Vec<_>>())
            .field("deferring", &inner.deferring)
            .finish()
    }
}

/// Clears an opening entry whose opener was dropped before the open finished.
struct OpenGuard<'a> {
    registry: &'a ResourceRegistry,
    key: ResourceKey,
    id: u64,
    armed: bool,
}

impl Drop for OpenGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = self.registry.lock();
        if inner
            .entries
            .get(&self.key)
            .is_some_and(|e| e.id == self.id)
        {
            let entry = inner.entries.remove(&self.key).expect("checked");
            entry.phase.send_replace(Phase::Retry);
        }
    }
}

impl ResourceRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty registry timing its end-of-tick error log on `clock`.
    pub fn with_clock(clock: Arc<dyn crate::clock::Clock>) -> Self {
        Self::build(Some(clock))
    }

    fn build(clock: Option<Arc<dyn crate::clock::Clock>>) -> Self {
        let (input, output) = triple_buffer(&HookList::default());
        Self {
            inner: Mutex::new(Inner {
                hooks: Some(input),
                ..Inner::default()
            }),
            end_ticks: Mutex::new(Some(EndTicks {
                hooks: output,
                clock,
            })),
        }
    }

    /// The show's end of the end-of-tick hooks. A registry has one; after it is taken,
    /// [`ResourceRegistry::end_tick`] does nothing.
    pub(crate) fn take_end_ticks(&self) -> Option<EndTicks> {
        self.end_ticks.lock().expect("end ticks lock").take()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("resource registry lock")
    }

    /// A resource nobody holds stays open until [`ResourceRegistry::end_deferring`]. Nests.
    pub fn begin_deferring(&self) {
        self.lock().deferring += 1;
    }

    /// End one [`ResourceRegistry::begin_deferring`]; at the outermost, close every open
    /// resource nobody holds, dependents first.
    pub async fn end_deferring(&self) {
        let idle = {
            let mut inner = self.lock();
            inner.deferring = inner.deferring.saturating_sub(1);
            if inner.deferring > 0 {
                return;
            }
            let mut idle: Vec<(u64, ResourceKey)> = inner
                .entries
                .iter()
                .filter(|(_, e)| e.phase() == Phase::Open && e.holders == 0)
                .map(|(k, e)| (e.open_seq, k.clone()))
                .collect();
            idle.sort_by_key(|e| std::cmp::Reverse(e.0));
            idle
        };
        for (_, key) in idle {
            self.close_if(&key, |e| e.holders == 0).await;
        }
    }

    /// Close an open resource if `when` holds for it. The entry stays registered, as
    /// closing, until its close returns.
    async fn close_if(&self, key: &ResourceKey, when: impl FnOnce(&Entry) -> bool) {
        let (id, close, value) = {
            let mut inner = self.lock();
            let Some(entry) = inner.entries.get_mut(key) else {
                return;
            };
            if entry.phase() != Phase::Open || !when(entry) {
                return;
            }
            entry.phase.send_replace(Phase::Closing);
            entry.hook = None;
            let taken = (entry.id, entry.close.take(), entry.value.take());
            inner.publish_hooks();
            taken
        };
        if let (Some(close), Some(value)) = (close, value) {
            // A panicking close is logged, and the resource forgotten all the same
            let outcome = futures_catch(close(value)).await;
            match outcome {
                Ok(()) => tracing::debug!(resource = %key, "resource_closed"),
                Err(message) => {
                    tracing::error!(resource = %key, error = %message, "resource_close_failed")
                }
            }
        }
        let mut inner = self.lock();
        if inner.entries.get(key).is_some_and(|e| e.id == id) {
            let entry = inner.entries.remove(key).expect("checked");
            entry.phase.send_replace(Phase::Closed);
        }
    }

    /// Close every resource, dependents first, after any open in progress ends. One still
    /// held is closed too, and logged as leaked. A release that comes later does nothing.
    pub async fn close_all(&self) {
        let opening: Vec<watch::Receiver<Phase>> = {
            let inner = self.lock();
            inner
                .entries
                .values()
                .filter(|e| e.phase() == Phase::Opening)
                .map(|e| e.phase.subscribe())
                .collect()
        };
        for mut rx in opening {
            let _ = rx.wait_for(|p| *p != Phase::Opening).await;
        }
        let order = {
            let inner = self.lock();
            let mut open: Vec<(u64, ResourceKey)> = inner
                .entries
                .iter()
                .filter(|(_, e)| e.phase() == Phase::Open)
                .map(|(k, e)| (e.open_seq, k.clone()))
                .collect();
            open.sort_by_key(|e| std::cmp::Reverse(e.0));
            open
        };
        for (_, key) in order {
            let mut held = 0;
            self.close_if(&key, |e| {
                held = e.holders;
                true
            })
            .await;
            if held > 0 {
                tracing::warn!(resource = %key, holders = held, "resource_leaked");
                self.lock().leaked.push((key, held));
            }
        }
    }

    /// Call every end-of-tick hook of the open resources, in the order they opened. One that
    /// fails or panics is logged (at most once per [`Self::END_TICK_ERROR_LOG_SECONDS`] each)
    /// and the rest still run. Does nothing once a runtime's show calls the hooks itself.
    pub fn end_tick(&self, tick: &TickContext) {
        if let Some(end_ticks) = self.end_ticks.lock().expect("end ticks lock").as_mut() {
            end_ticks.run(tick);
        }
    }

    /// Resources [`ResourceRegistry::close_all`] had to close while something still held
    /// them (each with its holders then), since the registry was made, then every resource
    /// still registered (opening, open or closing; holders now). Empty when every holder
    /// released what it acquired and nothing is open.
    pub fn leases(&self) -> Vec<(ResourceKey, usize)> {
        let inner = self.lock();
        let mut leases = inner.leaked.clone();
        leases.extend(inner.entries.iter().map(|(k, e)| (k.clone(), e.holders)));
        leases
    }

    /// A resource whose end-of-tick hook keeps failing is logged at most once per this many seconds.
    pub const END_TICK_ERROR_LOG_SECONDS: f64 = 10.0;

    /// How many hold `key` now, or `None` if it is not open.
    pub fn holders(&self, key: &ResourceKey) -> Option<usize> {
        let inner = self.lock();
        inner
            .entries
            .get(key)
            .filter(|e| e.phase() == Phase::Open)
            .map(|e| e.holders)
    }
}

/// Run a future, turning a panic into its message.
async fn futures_catch<F: std::future::Future<Output = ()> + Send + 'static>(
    fut: F,
) -> Result<(), String> {
    match tokio::spawn(fut).await {
        Ok(()) => Ok(()),
        Err(e) if e.is_panic() => Err(panic_message(&*e.into_panic())),
        Err(e) => Err(e.to_string()),
    }
}

#[async_trait::async_trait]
impl Resources for ResourceRegistry {
    async fn acquire(
        &self,
        key: ResourceKey,
        open: OpenFn,
        close: CloseFn,
    ) -> Result<SharedResource, ResourceError> {
        let mut open = Some(open);
        let mut close = Some(close);
        loop {
            // Either take a hold, wait on someone else's entry, or make our own
            enum Next {
                Held(SharedResource),
                Wait(watch::Receiver<Phase>),
                Open(u64),
            }
            let next = {
                let mut inner = self.lock();
                match inner.entries.get_mut(&key) {
                    Some(entry) => match entry.phase() {
                        Phase::Open => {
                            entry.holders += 1;
                            Next::Held(Arc::clone(entry.value.as_ref().expect("open")))
                        }
                        _ => Next::Wait(entry.phase.subscribe()),
                    },
                    None => {
                        inner.next_id += 1;
                        let id = inner.next_id;
                        let (phase, _) = watch::channel(Phase::Opening);
                        inner.entries.insert(
                            key.clone(),
                            Entry {
                                id,
                                phase,
                                value: None,
                                close: None,
                                holders: 0,
                                open_seq: 0,
                                hook: None,
                            },
                        );
                        Next::Open(id)
                    }
                }
            };
            let waiting = match next {
                Next::Held(value) => return Ok(value),
                Next::Open(id) => {
                    let open = open.take().expect("opened once");
                    let close = close.take().expect("opened once");
                    return self.open(key, id, open, close).await;
                }
                Next::Wait(rx) => Some(rx),
            };
            if let Some(mut rx) = waiting {
                let phase = rx
                    .wait_for(|p| !matches!(p, Phase::Opening | Phase::Closing))
                    .await
                    .map(|p| p.clone());
                if let Ok(Phase::Failed(message)) = phase {
                    return Err(ResourceError(message));
                }
                // Open: take a hold; Retry, Closed or a dropped entry: look again
            }
        }
    }

    async fn release(&self, key: &ResourceKey) {
        let close = {
            let mut inner = self.lock();
            let deferring = inner.deferring > 0;
            match inner.entries.get_mut(key) {
                Some(entry) if entry.phase() == Phase::Open && entry.holders > 0 => {
                    entry.holders -= 1;
                    entry.holders == 0 && !deferring
                }
                _ => {
                    tracing::debug!(resource = %key, "resource_release_after_close");
                    false
                }
            }
        };
        if close {
            self.close_if(key, |e| e.holders == 0).await;
        }
    }

    fn on_end_tick(&self, key: &ResourceKey, hook: Arc<dyn EndOfTick>) {
        let mut inner = self.lock();
        if let Some(entry) = inner.entries.get_mut(key) {
            // One resource acts once per tick, however many of its holders register it
            if matches!(entry.phase(), Phase::Opening | Phase::Open) && entry.hook.is_none() {
                entry.hook = Some(Arc::new(Hooked {
                    key: key.clone(),
                    hook,
                    logged_at: AtomicU64::new(f64::NAN.to_bits()),
                }));
                inner.publish_hooks();
            }
        }
    }
}

impl ResourceRegistry {
    async fn open(
        &self,
        key: ResourceKey,
        id: u64,
        open: OpenFn,
        close: CloseFn,
    ) -> Result<SharedResource, ResourceError> {
        let mut guard = OpenGuard {
            registry: self,
            key: key.clone(),
            id,
            armed: true,
        };
        let result = open().await;
        guard.armed = false;
        let mut inner = self.lock();
        let ours = inner.entries.get(&key).is_some_and(|e| e.id == id);
        match result {
            Ok(value) => {
                inner.seq += 1;
                let seq = inner.seq;
                if !ours {
                    // Cleared under us (close_all cannot: it waits for opens); keep a fresh entry
                    let (phase, _) = watch::channel(Phase::Open);
                    inner.entries.insert(
                        key.clone(),
                        Entry {
                            id,
                            phase,
                            value: None,
                            close: None,
                            holders: 0,
                            open_seq: 0,
                            hook: None,
                        },
                    );
                }
                let entry = inner.entries.get_mut(&key).expect("ours");
                entry.value = Some(Arc::clone(&value));
                entry.close = Some(close);
                entry.holders = 1;
                entry.open_seq = seq;
                entry.phase.send_replace(Phase::Open);
                inner.publish_hooks();
                Ok(value)
            }
            Err(error) => {
                if ours {
                    let entry = inner.entries.remove(&key).expect("ours");
                    entry.phase.send_replace(Phase::Failed(error.0.clone()));
                }
                Err(error)
            }
        }
    }
}
