//! Helpers the device nodes share: pydantic-shaped config errors, and
//! the float-to-byte rules Python's numpy code applies.

use std::sync::atomic::{AtomicBool, Ordering};

use ndarray::Array2;
use rasl_graph::{
    CountSpec, Counter, InputPortSpec, NodeConfigError, NodeContext, NodeCount, Problems,
};
use rasl_signal::BOOL;

/// pydantic's message for a number below a `ge` bound, on `field`.
pub(crate) fn check_ge<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    min: T,
) -> Result<(), NodeConfigError> {
    if value < min {
        return Err(NodeConfigError::field(
            field,
            format!("Input should be greater than or equal to {min}"),
        ));
    }
    Ok(())
}

/// pydantic's message for a number above an `le` bound, on `field`.
pub(crate) fn check_le<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    max: T,
) -> Result<(), NodeConfigError> {
    if value > max {
        return Err(NodeConfigError::field(
            field,
            format!("Input should be less than or equal to {max}"),
        ));
    }
    Ok(())
}

/// `check_ge` and `check_le` together.
pub(crate) fn check_range<T: PartialOrd + std::fmt::Display + Copy>(
    field: &str,
    value: T,
    min: T,
    max: T,
) -> Result<(), NodeConfigError> {
    check_ge(field, value, min)?;
    check_le(field, value, max)
}

/// A `field_validator`'s `ValueError`, as pydantic words it.
pub(crate) fn value_error(field: &str, message: impl std::fmt::Display) -> NodeConfigError {
    NodeConfigError::field(field, format!("Value error, {message}"))
}

/// A bool input of 1 element (a matrix counts as true when any value is not 0).
pub(crate) fn flag_input(description: impl Into<std::borrow::Cow<'static, str>>) -> InputPortSpec {
    InputPortSpec::new(&BOOL)
        .count(CountSpec::Fixed(1))
        .describe(description)
}

/// Whether a bool input's data is true: any value not 0.
pub(crate) fn is_true(data: &Array2<f32>) -> bool {
    data.iter().any(|&v| v != 0.0)
}

/// numpy's `(np.clip(v, 0, 1) * 255.0).astype(np.uint8)` on float32: clip, scale in
/// float32, truncate toward zero. NaN gives 0 (numpy's cast of NaN is undefined; on the
/// platforms rasl runs it gives 0).
#[inline]
pub(crate) fn level_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0f32) as u8
}

/// numpy's `(np.clip(v, 0, 1) * 255.0 + 0.5).astype(np.uint8)` on float32: rounds half up.
#[inline]
pub(crate) fn rounded_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0f32 + 0.5f32) as u8
}

/// `host` resolved to one address on `port`, IPv4 first (Python's senders open
/// `AF_INET` sockets), looked up once.
///
/// # Errors
/// If it does not resolve; the message names the host.
pub(crate) async fn resolve(host: &str, port: u16) -> std::io::Result<std::net::SocketAddr> {
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("{host:?} cannot be resolved: {e}")))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{host:?} cannot be resolved: no address"),
            )
        })
}

/// [`resolve`] on the calling thread, through the system resolver (the offline network only).
fn resolve_blocking(host: &str, port: u16) -> std::io::Result<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<std::net::SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| std::io::Error::new(e.kind(), format!("{host:?} cannot be resolved: {e}")))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{host:?} cannot be resolved: no address"),
            )
        })
}

/// How long a host name's address is used before it is looked up again (so a device whose
/// DHCP address changes is followed), and the longest wait between failed lookups.
pub(crate) const RESOLVE_REFRESH: std::time::Duration = std::time::Duration::from_secs(60);
/// The wait after the first failed lookup, or after a send error, before the host is looked up
/// again; each further failure doubles it, up to [`RESOLVE_REFRESH`].
pub(crate) const RESOLVE_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// A function that looks a host name up (the real one is [`resolve`]; tests pass their own).
type LookupFn = std::sync::Arc<
    dyn Fn(
            String,
            u16,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<std::net::SocketAddr>> + Send>,
        > + Send
        + Sync,
>;

/// A device's address, looked up in the background, never at start and never in the way of a
/// send: a host that does not resolve (DNS not up yet, a typo) leaves that device dark and
/// the show running, as Python's per-packet `sendto` did.
///
/// - An IP literal is parsed once and never looked up.
/// - A host name is looked up on a spawned task, the first one as soon as the resolver is made
///   (the node's start). Until it succeeds there is no address and frames are dropped (at least
///   the first frame, usually); after that, sends go to the last good address while the
///   next lookup runs, so a DNS outage never stalls a device that is still up.
/// - A good address is looked up again every [`RESOLVE_REFRESH`], and [`RESOLVE_RETRY`] after a
///   send error. A failed lookup is retried after [`RESOLVE_RETRY`], doubling per failure up to
///   [`RESOLVE_REFRESH`]; so is the lookup after a send error while lookups keep finding the
///   same address (a device that is off). A device that comes back at the same address
///   recovers on its next frame; one that comes back at a new address waits for that
///   backed-off lookup, at most [`RESOLVE_REFRESH`]. A send error while a lookup is already in
///   flight is not counted (that lookup answers it).
/// - Dropping the resolver aborts its lookup task. The `getaddrinfo` under it runs on a blocking
///   thread that cannot be cancelled, so the binary bounds its exit wait (`shutdown_timeout`).
/// - On the offline network (`net::set_offline`, the parity tracer) a host name is looked up
///   inline and blocking, so a trace does not depend on how fast the lookup returns.
pub(crate) struct Resolver {
    host: String,
    port: u16,
    literal: bool,
    addr: Option<std::net::SocketAddr>,
    resolved_at: Option<tokio::time::Instant>,
    retry_at: Option<tokio::time::Instant>,
    failures: u32,
    /// Send errors in a row that a lookup found the same address for (the device is off, not
    /// moved): each one doubles the wait before the next lookup, as failed lookups do.
    send_failures: u32,
    /// The lookup in flight was asked for by a send error.
    for_send_failure: bool,
    pending: Option<tokio::task::JoinHandle<std::io::Result<std::net::SocketAddr>>>,
    lookup_fn: LookupFn,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolver")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("addr", &self.addr)
            .field("failures", &self.failures)
            .field("pending", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

/// What [`Resolver::lookup`] found.
#[derive(Debug)]
pub(crate) struct Lookup {
    /// The address to send to, if there is one yet.
    pub addr: Option<std::net::SocketAddr>,
    /// Whether it differs from the address the last lookup gave (the socket must reopen).
    pub changed: bool,
    /// The lookup that failed, once per outage: set on the first failure after a success (or
    /// at start), not on the retries after it, so the caller logs an outage once.
    pub error: Option<std::io::Error>,
    /// Whether a lookup failed, on every failure of an outage (the caller counts it).
    pub failed: bool,
    /// A lookup succeeded after this many failed ones (the caller logs the recovery).
    pub recovered_after: Option<u32>,
}

impl Resolver {
    /// The device at `host` (an IP address or a host name) and `port`.
    pub(crate) fn new(host: &str, port: u16) -> Self {
        let mut resolver = Self::with_lookup(
            host,
            port,
            std::sync::Arc::new(|host, port| Box::pin(async move { resolve(&host, port).await })),
        );
        resolver.prefetch();
        resolver
    }

    /// Start the first lookup now, if this is a host name, a runtime is running and the
    /// network is not the offline one (which looks up inline at the first send).
    fn prefetch(&mut self) {
        if self.literal || crate::net::offline().is_some() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let lookup = (self.lookup_fn)(self.host.clone(), self.port);
            self.pending = Some(runtime.spawn(lookup));
        }
    }

    fn with_lookup(host: &str, port: u16, lookup_fn: LookupFn) -> Self {
        let literal = host.parse::<std::net::IpAddr>().ok();
        Self {
            host: host.to_string(),
            port,
            literal: literal.is_some(),
            addr: literal.map(|ip| std::net::SocketAddr::new(ip, port)),
            resolved_at: None,
            retry_at: None,
            failures: 0,
            send_failures: 0,
            for_send_failure: false,
            pending: None,
            lookup_fn,
        }
    }

    /// The address to send to now. Collects a finished background lookup, and starts the next
    /// one when it is due; never waits for one (except on the offline network).
    pub(crate) async fn lookup(&mut self) -> Lookup {
        let mut out = Lookup {
            addr: self.addr,
            changed: false,
            error: None,
            failed: false,
            recovered_after: None,
        };
        if self.literal {
            return out;
        }
        if crate::net::offline().is_some() && self.pending.is_none() && self.due() {
            // `send_now` polls an offline send once, so this must not wait on another task
            let result = resolve_blocking(&self.host, self.port);
            self.finish(result, &mut out);
            return out;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
        {
            let handle = self.pending.take().expect("a finished lookup");
            let result = handle.await.unwrap_or_else(|e| {
                Err(std::io::Error::other(format!(
                    "{:?} lookup task failed: {e}",
                    self.host
                )))
            });
            self.finish(result, &mut out);
        }
        if self.pending.is_none() && self.due() {
            let lookup = (self.lookup_fn)(self.host.clone(), self.port);
            self.pending = Some(tokio::spawn(lookup));
        }
        out
    }

    fn due(&self) -> bool {
        let now = tokio::time::Instant::now();
        let stale = self
            .resolved_at
            .is_none_or(|at| now.duration_since(at) >= RESOLVE_REFRESH);
        stale && self.retry_at.is_none_or(|at| now >= at)
    }

    fn finish(&mut self, result: std::io::Result<std::net::SocketAddr>, out: &mut Lookup) {
        let now = tokio::time::Instant::now();
        match result {
            Ok(addr) => {
                out.changed = self.addr != Some(addr);
                if out.changed || !self.for_send_failure {
                    self.send_failures = 0;
                }
                if self.failures > 0 {
                    out.recovered_after = Some(self.failures);
                }
                self.addr = Some(addr);
                self.resolved_at = Some(now);
                self.retry_at = None;
                self.failures = 0;
            }
            Err(error) => {
                out.failed = true;
                if self.failures == 0 {
                    out.error = Some(error);
                }
                self.failures = self.failures.saturating_add(1);
                let backoff = RESOLVE_RETRY
                    .saturating_mul(1 << (self.failures - 1).min(8))
                    .min(RESOLVE_REFRESH);
                self.retry_at = Some(now + backoff);
            }
        }
        self.for_send_failure = false;
        out.addr = self.addr;
    }

    /// A send failed: look the host name up again (the address may have moved), after
    /// [`RESOLVE_RETRY`], doubling while lookups keep finding the same address. Does nothing
    /// for an IP literal, or while a lookup is already due or in flight.
    pub(crate) fn send_failed(&mut self) {
        if self.literal || self.resolved_at.is_none() || self.pending.is_some() {
            return;
        }
        self.resolved_at = None;
        self.for_send_failure = true;
        if self.retry_at.is_none() {
            let wait = RESOLVE_RETRY
                .saturating_mul(1 << self.send_failures.min(8))
                .min(RESOLVE_REFRESH);
            self.retry_at = Some(tokio::time::Instant::now() + wait);
        }
        self.send_failures = self.send_failures.saturating_add(1);
    }

    /// Wait for the background lookup in flight, if any (tests).
    #[cfg(test)]
    async fn settle(&mut self) {
        while self.pending.as_ref().is_some_and(|h| !h.is_finished()) {
            tokio::task::yield_now().await;
        }
    }
}

impl Drop for Resolver {
    fn drop(&mut self) {
        if let Some(handle) = self.pending.take() {
            handle.abort();
        }
    }
}

/// The names of the log events a node wrote, kept only in tests (the Python tests read
/// structlog's captured events; the logs here go to `tracing`).
#[derive(Debug, Default)]
pub(crate) struct Events {
    #[cfg(test)]
    seen: std::sync::Mutex<Vec<String>>,
}

impl Events {
    /// Note that `event` was logged, with `detail` (tests only; nothing otherwise).
    pub fn note(&self, event: &str, detail: impl std::fmt::Display) {
        #[cfg(test)]
        self.seen
            .lock()
            .unwrap()
            .push(format!("{event} {detail}").trim_end().to_string());
        #[cfg(not(test))]
        let _ = (event, &detail);
    }

    /// How many times `event` was noted.
    #[cfg(test)]
    pub fn count(&self, event: &str) -> usize {
        self.seen()
            .iter()
            .filter(|e| e.split(' ').next() == Some(event))
            .count()
    }

    /// Every event noted, with its detail.
    #[cfg(test)]
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// A sink's I/O: what its task does with each value the node's pull hands over. Runs on a
/// tokio task, never on the show thread, so it may block on the network, allocate and log
/// (owner, 2026-12-17: "all the I/O that sources and sinks do should happen in other
/// threads").
#[async_trait::async_trait]
pub(crate) trait Outlet: Send + 'static {
    /// What the pull hands over: sized at start, so filling it never allocates.
    type Item: Clone + Send + Sync + 'static;
    /// Send one value. The newest value waits while this runs; older ones are skipped.
    async fn send(&mut self, item: &Self::Item);
}

/// A device sink's counters, shared by its pull and its sending task, readable while the
/// node runs and reported as the node's metrics ([`rasl_graph::NodeCount`]). Each count is
/// one atomic operation.
#[derive(Debug, Default)]
pub struct SinkStats {
    offered: Counter,
    sent: Counter,
    skipped: Counter,
    rejected: Counter,
    problems: Problems,
    task_ended: AtomicBool,
}

impl SinkStats {
    /// Counters for a sink that meets the problems `codes`.
    pub(crate) fn new(codes: &[&'static str]) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            problems: Problems::new(codes),
            ..Self::default()
        })
    }

    /// Report the counters as `ctx`'s node's; for its `start`.
    pub(crate) fn report(&self, ctx: &NodeContext) {
        ctx.report(NodeCount::FramesOffered, &self.offered);
        ctx.report(NodeCount::FramesSent, &self.sent);
        ctx.report(NodeCount::FramesSkipped, &self.skipped);
        self.problems.report(ctx);
    }

    /// Frames the pull handed to the sending task.
    pub fn handed_over(&self) -> u64 {
        self.offered.get().saturating_sub(self.rejected.get())
    }

    /// Frames the sending task sent whole.
    pub fn sent(&self) -> u64 {
        self.sent.get()
    }

    /// Frames handed over that the sending task never saw: it was still busy with an earlier
    /// one when a newer one replaced them.
    pub fn skipped(&self) -> u64 {
        self.skipped.get()
    }

    /// Frames the pull refused (not a matrix, or no target to send to), never handed over.
    pub fn rejected(&self) -> u64 {
        self.rejected.get()
    }

    /// Frames not sent whole: refused by the pull, or handed over and then refused by the
    /// sending task's checks, skipped ([`SinkStats::skipped`]), cut short, failed, or still
    /// waiting.
    pub fn dropped(&self) -> u64 {
        self.offered.get().saturating_sub(self.sent.get())
    }

    /// How many times the sink met the problem `code`.
    pub fn problem(&self, code: &str) -> u64 {
        self.problems.get(code)
    }

    /// Whether the sending task has ended.
    pub fn task_ended(&self) -> bool {
        self.task_ended.load(Ordering::Acquire)
    }

    /// Hand a frame over with `put`, which returns whether it replaced one the sending task
    /// never saw. Counted as offered first, so the task never counts one sent before it.
    pub(crate) fn hand_over(&self, put: impl FnOnce() -> bool) {
        self.offered.inc();
        if put() {
            self.skipped.inc();
        }
    }

    pub(crate) fn sent_one(&self) {
        self.sent.inc();
    }

    /// The pull refused a frame, for the problem `code`.
    pub(crate) fn reject(&self, code: &'static str) {
        self.offered.inc();
        self.rejected.inc();
        self.problems.count(code);
    }

    /// The sink met the problem `code`: at every occurrence, whether or not it is logged.
    pub(crate) fn met(&self, code: &'static str) {
        self.problems.count(code);
    }

    /// For the pull: fail if the sending task ended while the node runs.
    pub(crate) fn check_task(&self) -> Result<(), rasl_graph::NodeError> {
        if self.task_ended() {
            return Err(rasl_graph::NodeError::new(
                "the sending task ended; nothing is sent (see the log for its panic)",
            ));
        }
        Ok(())
    }
}

/// Marks the sending task ended when it is dropped: cancelled at stop, or unwound by a
/// panic.
struct TaskEnded(std::sync::Arc<SinkStats>);

impl Drop for TaskEnded {
    fn drop(&mut self) {
        self.0.task_ended.store(true, Ordering::Release);
    }
}

/// Start `outlet` on the node's background task (the runtime cancels it when the node
/// stops, dropping the outlet and its sockets) and return the latest-wins mailbox the
/// pull fills. `initial` is every slot's starting value, never sent.
///
/// The mailbox rings `ctx`'s bell: on the show thread, `put` only marks it, and the
/// runtime's relay wakes the task once per tick, after the pulls, so the task sends at most
/// one frame per tick (the newest) and the show thread never wakes a task itself.
///
/// If the task ends while the node runs (a panic in the outlet), `stats` says so, and the
/// node's next pull fails ([`SinkStats::check_task`]).
pub(crate) fn spawn_outlet<O: Outlet>(
    ctx: &rasl_graph::NodeContext,
    initial: O::Item,
    stats: &std::sync::Arc<SinkStats>,
    mut outlet: O,
) -> Outbox<O> {
    if crate::net::offline().is_some() {
        stats.task_ended.store(false, Ordering::Release);
        return Outbox::Inline {
            item: initial,
            outlet,
        };
    }
    let (mailbox, mut reader) = rasl_graph::mailbox::mailbox(initial, ctx.bell());
    stats.task_ended.store(false, Ordering::Release);
    let guard = TaskEnded(std::sync::Arc::clone(stats));
    ctx.start_background(async move {
        let _guard = guard;
        loop {
            let item = reader.next().await;
            outlet.send(item).await;
        }
    });
    Outbox::Task(mailbox)
}

/// Where a device sink's pull puts its frame: the sending task's mailbox, or, while the
/// network is offline ([`crate::net`], the parity tracer), the outlet itself, which sends at
/// once so packets keep their pull order.
pub(crate) enum Outbox<O: Outlet> {
    /// The sending task's latest-wins mailbox.
    Task(rasl_graph::mailbox::Mailbox<O::Item>),
    /// Offline: the outlet, run in the pull.
    Inline {
        /// The value, filled in place.
        item: O::Item,
        /// The outlet that sends it.
        outlet: O,
    },
}

impl<O: Outlet> Outbox<O> {
    /// Fill the next value in place and hand it over. Returns whether it replaced one the
    /// sending task never saw.
    pub fn put(&mut self, fill: impl FnOnce(&mut O::Item)) -> bool {
        match self {
            Self::Task(mailbox) => mailbox.put(fill),
            Self::Inline { item, outlet } => {
                fill(item);
                // The sending task's work, done here only offline: not the show's to count
                rasl_graph::testing::alloc::uncounted(|| send_now(outlet, item));
                false
            }
        }
    }
}

/// Run one send to completion in place. Offline sockets never block, so a send never
/// waits; one that would is abandoned and logged.
fn send_now<O: Outlet>(outlet: &mut O, item: &O::Item) {
    let mut send = outlet.send(item);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    if send.as_mut().poll(&mut cx).is_pending() {
        tracing::warn!(
            event = "device_inline_send_waited",
            note = "abandoned: offline sends never wait"
        );
    }
}

/// A matrix input copied as it came, for a sending task to convert and check off the show
/// thread: its type, colour tags, shape and values, or only its first rows when the sink
/// uses no others (with the row count it had). Filling one allocates only when the values
/// outgrow its capacity, and frees only when they do or the colour tags change; clones keep
/// the capacity, so size the mailbox's initial value for the largest frame the sink uses
/// and every slot is already full size.
#[derive(Debug, Default)]
pub(crate) struct RawMatrix {
    ty: Option<&'static rasl_signal::PayloadType>,
    tags: rasl_signal::Tags,
    rows: usize,
    rows_seen: usize,
    cols: usize,
    values: Vec<f32>,
}

impl Clone for RawMatrix {
    fn clone(&self) -> Self {
        let mut values = Vec::with_capacity(self.values.capacity());
        values.extend_from_slice(&self.values);
        Self {
            ty: self.ty,
            tags: self.tags.clone(),
            rows: self.rows,
            rows_seen: self.rows_seen,
            cols: self.cols,
            values,
        }
    }
}

impl RawMatrix {
    /// An empty matrix with room for `values` values.
    pub fn with_capacity(values: usize) -> Self {
        Self {
            values: Vec::with_capacity(values),
            ..Self::default()
        }
    }

    /// Copy `matrix` in, every row.
    #[cfg(test)]
    pub fn fill(&mut self, matrix: &rasl_signal::MatrixPayload) {
        self.fill_rows(matrix, usize::MAX);
    }

    /// Copy `matrix` in, only its first `keep` rows (all of them if it has fewer), and
    /// remember how many it had ([`RawMatrix::rows_seen`]).
    pub fn fill_rows(&mut self, matrix: &rasl_signal::MatrixPayload, keep: usize) {
        self.ty = Some(matrix.payload_type());
        // Equal tags are kept, not cloned: colour payloads carry fresh tag `Arc`s each
        // frame, and replacing ours would free, on the show thread, the last reference to
        // a frame's tags from two puts ago. Only a change of model or encoding frees one.
        let tags = matrix.tags();
        if self.tags.model.as_deref() != tags.model.as_deref() {
            self.tags.model.clone_from(&tags.model);
        }
        if self.tags.encoding.as_deref() != tags.encoding.as_deref() {
            self.tags.encoding.clone_from(&tags.encoding);
        }
        let data = matrix.data();
        (self.rows_seen, self.cols) = data.dim();
        self.rows = self.rows_seen.min(keep);
        self.values.clear();
        for row in data.rows().into_iter().take(self.rows) {
            self.values.extend(row.iter().copied());
        }
    }

    /// The rows the input had, copied or not.
    pub fn rows_seen(&self) -> usize {
        self.rows_seen
    }

    /// The matrix again, its copied rows (allocates: call it off the show thread), or
    /// `None` if it was never filled.
    pub fn payload(&self) -> Option<rasl_signal::MatrixPayload> {
        let data =
            ndarray::Array2::from_shape_vec((self.rows, self.cols), self.values.clone()).ok()?;
        rasl_signal::MatrixPayload::of_type(self.ty?, data, self.tags.clone()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn an_ip_literal_is_its_own_address_and_never_looked_up() {
        let mut r = Resolver::new("192.0.2.20", 4048);
        let first = r.lookup().await;
        assert_eq!(first.addr, Some("192.0.2.20:4048".parse().unwrap()));
        assert!(!first.changed && first.error.is_none());
        r.send_failed();
        assert!(r.lookup().await.error.is_none());
        assert!(r.pending.is_none());
    }

    /// A scripted DNS: each lookup takes the next answer (`None` = the name does not resolve),
    /// and repeats the last one when the script runs out.
    fn scripted(answers: &[Option<&str>]) -> (Resolver, Arc<std::sync::atomic::AtomicUsize>) {
        let answers: Vec<Option<std::net::SocketAddr>> = answers
            .iter()
            .map(|a| a.map(|a| a.parse().expect("an address")))
            .collect();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let lookup: LookupFn = Arc::new(move |host, _port| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let answer = answers[n.min(answers.len() - 1)];
            Box::pin(async move {
                answer.ok_or_else(|| std::io::Error::other(format!("{host:?} cannot be resolved")))
            })
        });
        (Resolver::with_lookup("device.example", 4048, lookup), calls)
    }

    async fn lookup_settled(r: &mut Resolver) -> Lookup {
        let first = r.lookup().await;
        r.settle().await;
        let second = r.lookup().await;
        Lookup {
            addr: second.addr,
            changed: first.changed || second.changed,
            error: first.error.or(second.error),
            failed: first.failed || second.failed,
            recovered_after: first.recovered_after.or(second.recovered_after),
        }
    }

    /// The first lookup runs in the background: no address (frames dropped) until it lands.
    #[tokio::test(start_paused = true)]
    async fn a_host_name_is_looked_up_in_the_background() {
        let (mut r, calls) = scripted(&[Some("192.0.2.7:4048")]);
        assert!(r.lookup().await.addr.is_none());
        r.settle().await;
        let found = r.lookup().await;
        assert_eq!(found.addr, Some("192.0.2.7:4048".parse().unwrap()));
        assert!(found.changed);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// DNS goes down after a good lookup: sends keep the last good address without waiting,
    /// the outage is reported once, retries back off, and the recovery is reported.
    #[tokio::test(start_paused = true)]
    async fn a_dns_outage_keeps_the_last_address_and_is_reported_once() {
        let (mut r, calls) = scripted(&[
            Some("192.0.2.7:4048"),
            None,
            None,
            None,
            Some("192.0.2.7:4048"),
        ]);
        let addr = lookup_settled(&mut r).await.addr.expect("resolved");
        tokio::time::advance(RESOLVE_REFRESH).await;
        let down = lookup_settled(&mut r).await;
        assert_eq!(down.addr, Some(addr), "the last good address is kept");
        assert!(down.error.is_some(), "the first failure is reported");
        // retries after 5 s, then 10 s: neither reported again, and none sooner
        tokio::time::advance(RESOLVE_RETRY / 2).await;
        lookup_settled(&mut r).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        tokio::time::advance(RESOLVE_RETRY / 2).await;
        let retry = lookup_settled(&mut r).await;
        assert!(retry.error.is_none() && retry.addr == Some(addr));
        tokio::time::advance(RESOLVE_RETRY).await;
        lookup_settled(&mut r).await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "the second retry waits 10 s"
        );
        tokio::time::advance(RESOLVE_RETRY).await;
        lookup_settled(&mut r).await;
        tokio::time::advance(RESOLVE_RETRY * 4).await;
        let back = lookup_settled(&mut r).await;
        assert_eq!(back.recovered_after, Some(3));
        assert!(!back.changed && back.error.is_none());
    }

    /// After a recovery the outage latch resets: a second outage is reported again, and a
    /// healthy refresh after it reports no recovery.
    #[tokio::test(start_paused = true)]
    async fn a_second_outage_is_reported_again() {
        let ok = Some("192.0.2.7:4048");
        let (mut r, _) = scripted(&[ok, None, ok, None, ok, ok]);
        lookup_settled(&mut r).await;
        tokio::time::advance(RESOLVE_REFRESH).await;
        assert!(lookup_settled(&mut r).await.error.is_some(), "first outage");
        tokio::time::advance(RESOLVE_RETRY).await;
        assert_eq!(lookup_settled(&mut r).await.recovered_after, Some(1));
        tokio::time::advance(RESOLVE_REFRESH).await;
        assert!(
            lookup_settled(&mut r).await.error.is_some(),
            "second outage"
        );
        tokio::time::advance(RESOLVE_RETRY).await;
        assert_eq!(lookup_settled(&mut r).await.recovered_after, Some(1));
        tokio::time::advance(RESOLVE_REFRESH).await;
        let healthy = lookup_settled(&mut r).await;
        assert!(healthy.recovered_after.is_none() && healthy.error.is_none());
    }

    /// A device that is off: each send error asks for a lookup, which finds the same address,
    /// so the waits double (5, 10, 20 s) instead of a lookup every 5 s.
    #[tokio::test(start_paused = true)]
    async fn send_errors_to_an_unmoved_device_back_off() {
        let (mut r, calls) = scripted(&[Some("192.0.2.7:4048")]);
        lookup_settled(&mut r).await;
        let calls_now = || calls.load(std::sync::atomic::Ordering::SeqCst);
        for (wait, n) in [
            (RESOLVE_RETRY, 2),
            (RESOLVE_RETRY * 2, 3),
            (RESOLVE_RETRY * 4, 4),
        ] {
            r.send_failed();
            r.send_failed(); // a second error before the lookup changes nothing
            tokio::time::advance(wait - std::time::Duration::from_millis(1)).await;
            lookup_settled(&mut r).await;
            assert_eq!(calls_now(), n - 1, "no lookup before {wait:?}");
            tokio::time::advance(std::time::Duration::from_millis(1)).await;
            lookup_settled(&mut r).await;
            assert_eq!(calls_now(), n, "a lookup at {wait:?}");
        }
        // sends work again: the next ordinary refresh resets the backoff
        tokio::time::advance(RESOLVE_REFRESH).await;
        lookup_settled(&mut r).await;
        r.send_failed();
        tokio::time::advance(RESOLVE_RETRY).await;
        lookup_settled(&mut r).await;
        assert_eq!(calls_now(), 6);
    }

    /// Dropping the resolver (the node stops) aborts a lookup still in flight.
    #[tokio::test]
    async fn dropping_the_resolver_aborts_its_lookup() {
        struct Flag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = dropped.clone();
        let lookup: LookupFn = Arc::new(move |_, _| {
            let guard = Flag(flag.clone());
            Box::pin(async move {
                let _guard = guard;
                std::future::pending::<std::io::Result<std::net::SocketAddr>>().await
            })
        });
        let mut r = Resolver::with_lookup("device.example", 4048, lookup);
        assert!(r.lookup().await.addr.is_none());
        tokio::task::yield_now().await;
        assert!(
            !dropped.load(std::sync::atomic::Ordering::SeqCst),
            "the lookup is running"
        );
        drop(r);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "the lookup was aborted"
        );
    }

    /// The real resolver starts its first lookup when it is made (at the node's start).
    #[tokio::test]
    async fn the_first_lookup_starts_when_the_resolver_is_made() {
        let r = Resolver::new("localhost", 4048);
        assert!(r.pending.is_some());
        assert!(Resolver::new("192.0.2.1", 4048).pending.is_none());
    }

    /// A DHCP move is followed at the next refresh, and reported as a change.
    #[tokio::test(start_paused = true)]
    async fn a_moved_device_is_followed_at_the_refresh() {
        let (mut r, _) = scripted(&[Some("192.0.2.7:4048"), Some("192.0.2.8:4048")]);
        lookup_settled(&mut r).await;
        assert!(!lookup_settled(&mut r).await.changed);
        tokio::time::advance(RESOLVE_REFRESH).await;
        let moved = lookup_settled(&mut r).await;
        assert!(moved.changed);
        assert_eq!(moved.addr, Some("192.0.2.8:4048".parse().unwrap()));
    }

    /// `.invalid` never resolves (RFC 6761), through the real lookup.
    #[tokio::test]
    async fn a_host_that_does_not_resolve_has_no_address() {
        let mut r = Resolver::new("rasl-test.invalid", 4048);
        let first = lookup_settled(&mut r).await;
        assert!(first.addr.is_none());
        assert!(first.error.is_some());
    }

    #[test]
    fn level_bytes_truncate_like_numpy() {
        assert_eq!(level_byte(0.5), 127);
        assert_eq!(level_byte(1.0), 255);
        assert_eq!(level_byte(1.5), 255);
        assert_eq!(level_byte(-0.2), 0);
        assert_eq!(level_byte(f32::NAN), 0);
        assert_eq!(rounded_byte(0.5), 128);
    }

    /// Records what it is asked to send; panics on 99.
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<u32>>>);

    #[async_trait::async_trait]
    impl Outlet for Recorder {
        type Item = u32;
        async fn send(&mut self, item: &u32) {
            assert_ne!(*item, 99, "outlet failed");
            self.0.lock().unwrap().push(*item);
        }
    }

    async fn until(condition: impl Fn() -> bool) {
        for _ in 0..400 {
            if condition() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("timed out");
    }

    #[tokio::test]
    async fn an_outlet_sends_only_the_newest_of_values_put_before_it_runs() {
        let seen = std::sync::Arc::default();
        let stats = std::sync::Arc::new(SinkStats::default());
        let ctx = crate::testutil::io_context("o");
        let mut mailbox = spawn_outlet(&ctx, 0, &stats, Recorder(std::sync::Arc::clone(&seen)));
        // No await between the puts: the task cannot run in between
        for v in 1..=3 {
            mailbox.put(|slot| *slot = v);
        }
        until(|| !seen.lock().unwrap().is_empty()).await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(*seen.lock().unwrap(), vec![3]);
        assert!(!stats.task_ended());
    }

    #[tokio::test]
    async fn a_sending_task_that_ends_fails_the_next_pull() {
        let stats = std::sync::Arc::new(SinkStats::default());
        let ctx = crate::testutil::io_context("o");
        let mut mailbox = spawn_outlet(&ctx, 0, &stats, Recorder(std::sync::Arc::default()));
        assert!(stats.check_task().is_ok());
        mailbox.put(|slot| *slot = 99);
        until(|| stats.task_ended()).await;
        assert!(stats
            .check_task()
            .unwrap_err()
            .to_string()
            .contains("sending task ended"));
    }

    #[test]
    fn a_raw_matrix_keeps_its_capacity_in_every_clone() {
        let raw = RawMatrix::with_capacity(64);
        assert!(raw.clone().values.capacity() >= 64);
        let mut filled = raw.clone();
        filled.fill(&rasl_signal::MatrixPayload::new(
            ndarray::Array2::from_shape_vec((1, 3), vec![0.1, 0.2, 0.3]).unwrap(),
        ));
        assert_eq!(filled.payload().unwrap().flatten(), vec![0.1, 0.2, 0.3]);
        assert!(RawMatrix::default().payload().is_none());
    }
}
