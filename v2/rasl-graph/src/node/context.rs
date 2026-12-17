//! [`NodeContext`]: what the runtime gives a node at start and stop. A port of
//! `graph/node/context.py` and `graph/node/resources.py`.

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rasl_signal::Frame;

use super::tick::TickContext;
use super::wiring::Wiring;

/// A future a node runs in the background, until the node stops.
pub type BackgroundTask = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Writes frames to a pushed output from outside `pull` (a background task, as data
/// arrives). What it writes is published at the start of the next tick.
#[derive(Clone)]
pub struct Pusher(Arc<dyn Fn(Frame) + Send + Sync>);

impl Pusher {
    /// A pusher calling `f` with each frame.
    pub fn new(f: impl Fn(Frame) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// Push a frame.
    pub fn push(&self, frame: Frame) {
        (self.0)(frame);
    }
}

impl fmt::Debug for Pusher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pusher")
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
    /// update. An error is logged by the runtime, rate-limited, as Python logs it; the hook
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
/// The runtime's clock, seconds.
pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// A monotonic clock counting from its first read in the process; the clock a context has
/// until the runtime gives it its own.
fn process_clock() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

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
            clock: Arc::new(process_clock),
        }
    }

    /// This context with the runtime's clock, the one [`crate::TickContext::wall_time`] reads.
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
