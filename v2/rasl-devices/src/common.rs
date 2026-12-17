//! Helpers the device nodes share: pydantic-shaped config errors, and
//! the float-to-byte rules Python's numpy code applies.

use std::sync::atomic::{AtomicU64, Ordering};

use rasl_graph::NodeConfigError;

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
    type Item: Clone + Send + 'static;
    /// Send one value. The newest value waits while this runs; older ones are skipped.
    async fn send(&mut self, item: &Self::Item);
}

/// A device sink's counters, shared by its pull and its sending task and readable while
/// the node runs (an observability seam: each is one atomic).
#[derive(Debug, Default)]
pub struct SinkStats {
    handed_over: AtomicU64,
    sent: AtomicU64,
    rejected: AtomicU64,
    task_ended: std::sync::atomic::AtomicBool,
}

impl SinkStats {
    /// Frames the pull handed to the sending task.
    pub fn handed_over(&self) -> u64 {
        self.handed_over.load(Ordering::Relaxed)
    }

    /// Frames the sending task sent whole.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Frames the pull refused (not a matrix), never handed over.
    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Frames not sent whole: refused by the pull, or handed over and then refused by the
    /// sending task's checks, superseded in the mailbox before the task got to them, cut
    /// short, failed, or still waiting.
    pub fn dropped(&self) -> u64 {
        self.handed_over().saturating_sub(self.sent()) + self.rejected()
    }

    /// Whether the sending task has ended.
    pub fn task_ended(&self) -> bool {
        self.task_ended.load(Ordering::Acquire)
    }

    pub(crate) fn handed(&self) {
        self.handed_over.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn sent_one(&self) {
        self.sent.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn reject(&self) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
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

/// How often an outlet looks for a new value: a quarter of the node's frame period, at
/// least 1 ms. A frame leaves at most this long after its pull.
pub(crate) fn poll_period(fps: f64) -> std::time::Duration {
    std::time::Duration::from_secs_f64((0.25 / fps.max(1e-3)).max(0.001))
}

/// Start `outlet` on the node's background task (the runtime cancels it when the node
/// stops, dropping the outlet and its sockets) and return the latest-wins mailbox the
/// pull fills. `initial` is every slot's starting value, never sent.
///
/// The task looks for a new value every `period` on its own clock and never waits on the
/// mailbox's wake: with no reader parked, the show thread's `put` stays an atomic update
/// (tokio's `notify_one` takes a lock and wakes a worker only when a task is waiting).
///
/// If the task ends while the node runs (a panic in the outlet), `stats` says so, and the
/// node's next pull fails ([`SinkStats::check_task`]).
pub(crate) fn spawn_outlet<O: Outlet>(
    ctx: &rasl_graph::NodeContext,
    initial: O::Item,
    period: std::time::Duration,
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
    let (mailbox, mut reader) = rasl_graph::mailbox::mailbox(initial);
    stats.task_ended.store(false, Ordering::Release);
    let guard = TaskEnded(std::sync::Arc::clone(stats));
    ctx.start_background(async move {
        let _guard = guard;
        let mut clock = tokio::time::interval(period);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            clock.tick().await;
            let (item, new) = reader.latest();
            if new {
                outlet.send(item).await;
            }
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
    /// Fill the next value in place and hand it over.
    pub fn put(&mut self, fill: impl FnOnce(&mut O::Item)) {
        match self {
            Self::Task(mailbox) => mailbox.put(fill),
            Self::Inline { item, outlet } => {
                fill(item);
                send_now(outlet, item);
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
/// thread: its type, colour tags, shape and values. Filling one allocates only when the
/// values outgrow its capacity; clones keep the capacity, so every mailbox slot does.
#[derive(Debug, Default)]
pub(crate) struct RawMatrix {
    ty: Option<&'static rasl_signal::PayloadType>,
    tags: rasl_signal::Tags,
    rows: usize,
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

    /// Copy `matrix` in.
    pub fn fill(&mut self, matrix: &rasl_signal::MatrixPayload) {
        self.ty = Some(matrix.payload_type());
        self.tags.clone_from(matrix.tags());
        (self.rows, self.cols) = matrix.data().dim();
        self.values.clear();
        self.values.extend(matrix.data().iter().copied());
    }

    /// The matrix again (allocates: call it off the show thread), or `None` if it was
    /// never filled.
    pub fn payload(&self) -> Option<rasl_signal::MatrixPayload> {
        let data =
            ndarray::Array2::from_shape_vec((self.rows, self.cols), self.values.clone()).ok()?;
        rasl_signal::MatrixPayload::of_type(self.ty?, data, self.tags.clone()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn an_outlet_sends_only_the_newest_of_values_put_between_its_polls() {
        let seen = std::sync::Arc::default();
        let stats = std::sync::Arc::new(SinkStats::default());
        let ctx = crate::testutil::io_context("o");
        let mut mailbox = spawn_outlet(
            &ctx,
            0,
            std::time::Duration::from_millis(5),
            &stats,
            Recorder(std::sync::Arc::clone(&seen)),
        );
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
        let mut mailbox = spawn_outlet(
            &ctx,
            0,
            std::time::Duration::from_millis(1),
            &stats,
            Recorder(std::sync::Arc::default()),
        );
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
