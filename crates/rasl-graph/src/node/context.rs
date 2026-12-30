//! [`NodeContext`]: what the runtime gives a node at start and stop. A port of
//! `graph/node/context.py` and `graph/node/resources.py`.

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rasl_signal::Frame;

use super::count::{Counter, NodeCount};
use super::tick::TickContext;
use super::wiring::Wiring;
use crate::mailbox::Bell;

/// A future a node runs in the background, until the node stops.
pub type BackgroundTask = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Where pushed frames go: the runtime's slots, published by the show thread at the start
/// of each tick. Writers are I/O tasks, never the show thread. An implementation keeps
/// these rules, which the runtime's real-time guarantee rests on:
///
/// - **Latest wins, bounded.** A slot holds at most one frame waiting to be published; a
///   push replaces it. Memory is bounded by the slot count plus the sink's batch capacity,
///   whatever the packet rate, and the show thread's work per tick by the slot count.
/// - **Batches are atomic.** The frames of one [`PushSink::push_all`] become visible at the
///   same tick start, or not at all; a frame for a slot that no longer exists (its node was
///   removed by a reload) is dropped and the rest still publish together. When the sink has
///   no room for another batch it refuses it and hands it back (the caller counts the drop
///   and may retry with a newer one).
/// - **The show thread frees nothing.** Frames it replaces or releases, and the emptied
///   batch, go back to the control side to be dropped there (a frame's data, a `Vec`, can
///   be large enough that freeing it takes a lock in the allocator).
/// - **Superseded frames are counted**, for stats.
pub trait PushSink: Send + Sync {
    /// Put `frame` in `slot`, replacing any frame not yet published. Never refuses.
    fn push(&self, slot: usize, frame: Frame);

    /// Put every frame in its slot, so that all become visible at the same tick start.
    ///
    /// # Errors
    /// The batch back, if the sink has no room for another batch.
    fn push_all(&self, frames: Vec<(usize, Frame)>) -> Result<(), Vec<(usize, Frame)>>;

    /// [`PushSink::push_all`] for a batch one sender's packet released, stamped with that
    /// packet's sequence number and arrival time, for a slot with a jitter buffer
    /// ([`JitterSpec`]) to schedule. A sink without jitter buffers ignores the stamp (the
    /// default).
    ///
    /// # Errors
    /// The batch back, if the sink has no room for another batch.
    fn push_all_stamped(
        &self,
        frames: Vec<(usize, Frame)>,
        stamp: PushStamp,
    ) -> Result<(), Vec<(usize, Frame)>> {
        let _ = stamp;
        self.push_all(frames)
    }
}

/// When the packet that released a batch was sent and arrived: its sender's sequence
/// number (8 bits, wrapping, as sACN's), its arrival on the runtime's clock (seconds), and
/// which sender it was. A jitter buffer estimates the sender's timeline from these, and
/// starts a new timeline when the sender changes (an sACN priority takeover: sequence
/// numbers belong to each source).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PushStamp {
    /// The releasing packet's sequence number.
    pub seq: u8,
    /// When it arrived, on the runtime's clock (the clock a tick's `t` is on).
    pub arrival: f64,
    /// Which sender: any value that differs between senders (for sACN a hash of the
    /// source's CID).
    pub source: u64,
}

/// How a jitter buffer plays a stream out ([`JitterSpec::mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum JitterMode {
    /// Each frame is published as it falls due and held until the next (the default:
    /// DMX channels with discrete meanings must never be interpolated).
    #[default]
    Hold,
    /// Between two frames the output is their blend
    /// ([`rasl_signal::PayloadType::mix_into`]); a type with no mix holds.
    Linear,
}

/// A jitter buffer on a node's pushed outputs ([`crate::Node::push_jitter`]): stamped
/// batches ([`Pusher::push_all_stamped`]) are held and published at the sender's even
/// timeline plus `delay`, so uneven arrival becomes even playout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JitterSpec {
    /// Seconds behind the sender's timeline, above 0 and at most 1.
    pub delay: f64,
    /// Hold or blend between frames.
    pub mode: JitterMode,
}

/// Writes frames to a pushed output from outside `pull` (an I/O task, as data arrives).
/// What it writes is published at the start of the next tick; latest wins.
#[derive(Clone)]
pub struct Pusher {
    sink: Arc<dyn PushSink>,
    slot: usize,
    /// Counts every frame pushed.
    pushed: Counter,
}

/// Why [`Pusher::push_all`] refused a batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PushRefusal {
    /// The pushers belong to different runtimes, which cannot publish at one tick.
    #[error("the pushers of one batch must come from the same runtime")]
    MixedRuntimes,
    /// The runtime has no room for another batch (its show thread is behind).
    #[error("the runtime has no room for another batch")]
    Full,
}

/// [`Pusher::push_all`] refused its batch, which it hands back unchanged.
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct PushBatchError {
    /// Why.
    pub reason: PushRefusal,
    /// The batch, as it was given.
    pub frames: Vec<(Pusher, Frame)>,
}

impl Pusher {
    /// A pusher writing to `slot` of `sink`. The runtime builds these.
    pub fn new(sink: Arc<dyn PushSink>, slot: usize) -> Self {
        Self {
            sink,
            slot,
            pushed: Counter::default(),
        }
    }

    /// This pusher counting each frame it pushes on `counter`; clones share it.
    #[must_use]
    pub fn counted(mut self, counter: Counter) -> Self {
        self.pushed = counter;
        self
    }

    /// Push a frame.
    pub fn push(&self, frame: Frame) {
        self.pushed.inc();
        self.sink.push(self.slot, frame);
    }

    /// Push several frames, one per pusher, so all become visible at the same tick start
    /// (frames that only mean something together, such as sACN universes released by one
    /// sync). Latest wins per pusher and per batch; if a pusher is also pushed on its own
    /// between the same two ticks, which frame wins is unspecified.
    ///
    /// # Errors
    /// [`PushBatchError`], with the batch, if the pushers come from different runtimes
    /// (nothing is pushed then) or the runtime has no room for the batch.
    pub fn push_all(frames: Vec<(Pusher, Frame)>) -> Result<(), PushBatchError> {
        let Some((first, _)) = frames.first() else {
            return Ok(());
        };
        let sink = Arc::clone(&first.sink);
        if frames.iter().any(|(p, _)| !Arc::ptr_eq(&p.sink, &sink)) {
            return Err(PushBatchError {
                reason: PushRefusal::MixedRuntimes,
                frames,
            });
        }
        let pushers: Vec<Pusher> = frames.iter().map(|(p, _)| p.clone()).collect();
        sink.push_all(frames.into_iter().map(|(p, f)| (p.slot, f)).collect())
            .map(|()| pushers.iter().for_each(|p| p.pushed.inc()))
            .map_err(|refused| PushBatchError {
                reason: PushRefusal::Full,
                frames: pushers
                    .into_iter()
                    .zip(refused.into_iter().map(|(_, f)| f))
                    .collect(),
            })
    }
}

impl Pusher {
    /// [`Pusher::push_all`] for the frames one received packet released, with that
    /// packet's [`PushStamp`]: a jitter buffer on the pushers' outputs schedules the batch
    /// by it; without one it is the same as [`Pusher::push_all`].
    ///
    /// # Errors
    /// As [`Pusher::push_all`].
    pub fn push_all_stamped(
        frames: Vec<(Pusher, Frame)>,
        stamp: PushStamp,
    ) -> Result<(), PushBatchError> {
        let Some((first, _)) = frames.first() else {
            return Ok(());
        };
        let sink = Arc::clone(&first.sink);
        if frames.iter().any(|(p, _)| !Arc::ptr_eq(&p.sink, &sink)) {
            return Err(PushBatchError {
                reason: PushRefusal::MixedRuntimes,
                frames,
            });
        }
        let pushers: Vec<Pusher> = frames.iter().map(|(p, _)| p.clone()).collect();
        sink.push_all_stamped(
            frames.into_iter().map(|(p, f)| (p.slot, f)).collect(),
            stamp,
        )
        .map(|()| pushers.iter().for_each(|p| p.pushed.inc()))
        .map_err(|refused| PushBatchError {
            reason: PushRefusal::Full,
            frames: pushers
                .into_iter()
                .zip(refused.into_iter().map(|(_, f)| f))
                .collect(),
        })
    }
}

impl fmt::Debug for Pusher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pusher").field("slot", &self.slot).finish()
    }
}

/// Which shared resource: its kind, namespaced by package (`sacn.receiver`), and what
/// tells two of a kind apart (an address and a port). Equal keys share one resource.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceKey {
    /// The kind.
    pub kind: Arc<str>,
    /// The parameters, as text.
    pub params: Vec<String>,
}

impl fmt::Display for ResourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.params.is_empty() {
            write!(f, "{}", self.kind)
        } else {
            write!(f, "{}({})", self.kind, self.params.join(", "))
        }
    }
}

/// A resource that could not be opened.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ResourceError(pub String);

/// A shared resource, type-erased.
pub type SharedResource = Arc<dyn Any + Send + Sync>;
/// Opens a resource.
pub type OpenFn = Box<
    dyn FnOnce() -> Pin<Box<dyn Future<Output = Result<SharedResource, ResourceError>> + Send>>
        + Send,
>;
/// Closes a resource once nobody holds it.
pub type CloseFn =
    Box<dyn FnOnce(SharedResource) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// A resource that does work once at the end of every tick (Python's `EndOfTick`): an sACN
/// sender sends its sync packet, a receiver drops idle universes.
pub trait EndOfTick: Send + Sync {
    /// Called once per tick after every pull, also when a pull failed, never during a plan
    /// update. Runs on the show thread under the same rules as [`crate::Node::pull`]: no
    /// blocking, system calls or allocation in the steady state (hand I/O to a task through
    /// [`crate::mailbox`]). An error is logged by the runtime, rate-limited, as Python logs it; the hook
    /// stays registered.
    ///
    /// # Errors
    /// What went wrong, for the log.
    fn end_tick(&self, tick: &TickContext) -> Result<(), ResourceError>;
}

/// Shared resources (a socket several nodes use), opened by the first node to ask and
/// closed when the last holder releases it. The runtime implements it; nodes use
/// [`NodeContext::acquire`] and the [`Lease`] it returns, never these methods.
#[async_trait::async_trait]
pub trait Resources: Send + Sync {
    /// The resource for `key`, opened with `open` if nobody holds it yet, and one more hold
    /// on it.
    async fn acquire(
        &self,
        key: ResourceKey,
        open: OpenFn,
        close: CloseFn,
    ) -> Result<SharedResource, ResourceError>;

    /// Give back one hold on `key`; the last release closes it. Only [`Lease::release`]
    /// calls it, once per acquire.
    async fn release(&self, key: &ResourceKey);

    /// Have `hook` called at the end of every tick while `key` is open. One hook per key:
    /// the first registered is kept and later ones for the same key are ignored, so every
    /// holder may register. Hooks run once per tick, after every pull, in the order their
    /// keys were opened, and are dropped when the key closes.
    fn on_end_tick(&self, key: &ResourceKey, hook: Arc<dyn EndOfTick>);
}

/// One hold on a shared resource (Python's `Lease`). Release it with [`Lease::release`],
/// at the latest in `stop`; releasing consumes the lease, so a hold cannot be given back
/// twice. A lease dropped unreleased logs a warning and keeps its hold until shutdown.
pub struct Lease {
    key: ResourceKey,
    resource: SharedResource,
    resources: Option<Arc<dyn Resources>>,
}

impl Lease {
    /// The resource.
    pub fn resource(&self) -> &SharedResource {
        &self.resource
    }

    /// The resource as `T`, or `None` if it is another type.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.resource).downcast::<T>().ok()
    }

    /// The key it was acquired by.
    pub fn key(&self) -> &ResourceKey {
        &self.key
    }

    /// Have `hook` called at the end of every tick while the resource is open (see
    /// [`Resources::on_end_tick`]: one hook per key, the first kept).
    pub fn on_end_tick(&self, hook: Arc<dyn EndOfTick>) {
        if let Some(resources) = &self.resources {
            resources.on_end_tick(&self.key, hook);
        }
    }

    /// Give the hold back; the last holder's release closes the resource.
    pub async fn release(mut self) {
        if let Some(resources) = self.resources.take() {
            resources.release(&self.key).await;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.resources.is_some() {
            tracing::warn!(key = %self.key, "a resource lease was dropped without release");
        }
    }
}

impl fmt::Debug for Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lease").field("key", &self.key).finish()
    }
}

/// Spawns a node's background task.
type SpawnFn = Arc<dyn Fn(BackgroundTask) + Send + Sync>;
/// Finds the pusher of a pushed output.
type PushersFn = Arc<dyn Fn(&str) -> Option<Pusher> + Send + Sync>;
/// Takes a counter the node reports.
type ReportFn = Arc<dyn Fn(NodeCount, Counter) + Send + Sync>;
/// The runtime's clock, seconds.
pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// What the runtime gives a node at start and stop.
#[derive(Clone)]
pub struct NodeContext {
    /// The node's id.
    pub node_id: Arc<str>,
    /// A span carrying the node's id; log inside it.
    pub span: tracing::Span,
    resources: Arc<dyn Resources>,
    /// Which of the node's ports the plan connects.
    pub wiring: Wiring,
    spawn: SpawnFn,
    pushers: PushersFn,
    clock: ClockFn,
    bell: Bell,
    report: ReportFn,
}

impl NodeContext {
    /// A context. The runtime builds these; tests may too.
    pub fn new(
        node_id: impl Into<Arc<str>>,
        resources: Arc<dyn Resources>,
        wiring: Wiring,
        spawn: impl Fn(BackgroundTask) + Send + Sync + 'static,
        pushers: impl Fn(&str) -> Option<Pusher> + Send + Sync + 'static,
    ) -> Self {
        let node_id = node_id.into();
        let span = tracing::info_span!("node", node_id = %node_id);
        Self {
            node_id,
            span,
            resources,
            wiring,
            spawn: Arc::new(spawn),
            pushers: Arc::new(pushers),
            clock: Arc::new(rasl_signal::monotonic),
            bell: Bell::immediate(),
            report: Arc::new(|_, _| {}),
        }
    }

    /// This context with `report` taking the counters the node reports (by default they are
    /// dropped, which tests use).
    #[must_use]
    pub fn with_report(
        mut self,
        report: impl Fn(NodeCount, Counter) + Send + Sync + 'static,
    ) -> Self {
        self.report = Arc::new(report);
        self
    }

    /// Let the runtime's metrics read `counter` as this node's `count`, from now until the
    /// node is gone. Call it in `start`, with a counter the node keeps and adds to; reporting
    /// a kind again (a start that is retried) replaces the counter.
    pub fn report(&self, count: NodeCount, counter: &Counter) {
        (self.report)(count, counter.clone());
    }

    /// This context with the runtime's bell, the one the show thread rings once per tick
    /// (by default [`Bell::immediate`], which tests use).
    #[must_use]
    pub fn with_bell(mut self, bell: Bell) -> Self {
        self.bell = bell;
        self
    }

    /// The bell for mailboxes and queues the node's `pull` writes to
    /// ([`crate::mailbox::mailbox`], [`crate::mailbox::queue`]); make them in `start`.
    pub fn bell(&self) -> &Bell {
        &self.bell
    }

    /// This context with the runtime's clock, the one [`crate::TickContext::wall_time`] reads
    /// (by default [`rasl_signal::monotonic`], which a live runtime uses; a test or a
    /// simulated clock replaces it).
    #[must_use]
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    /// The runtime's clock now, seconds: the same clock as [`crate::TickContext::wall_time`].
    /// Every frame's timestamp is on this clock (Python stamps from `time.monotonic()`, which
    /// is also the scheduler's), so a push source stamps what it pushes with it and nodes
    /// may compare stamps from any two sources.
    pub fn now(&self) -> f64 {
        (self.clock)()
    }

    /// One hold on the shared resource for `key`, opened with `open` if nobody holds it yet
    /// and closed with `close` when the last hold is released.
    ///
    /// # Errors
    /// [`ResourceError`] if `open` failed.
    pub async fn acquire(
        &self,
        key: ResourceKey,
        open: OpenFn,
        close: CloseFn,
    ) -> Result<Lease, ResourceError> {
        let resource = self.resources.acquire(key.clone(), open, close).await?;
        Ok(Lease {
            key,
            resource,
            resources: Some(Arc::clone(&self.resources)),
        })
    }

    /// Run a task in the background until the node stops; the runtime cancels it then.
    pub fn start_background(&self, task: impl Future<Output = ()> + Send + 'static) {
        (self.spawn)(Box::pin(task));
    }

    /// A handle that writes frames to a pushed output, or `None` if the node has no pushed
    /// output of that name.
    pub fn pusher(&self, port: &str) -> Option<Pusher> {
        (self.pushers)(port)
    }
}

impl fmt::Debug for NodeContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeContext")
            .field("node_id", &self.node_id)
            .field("wiring", &self.wiring)
            .finish()
    }
}
