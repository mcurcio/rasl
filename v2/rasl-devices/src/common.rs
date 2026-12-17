//! Helpers the device nodes share: pydantic-shaped config errors, and
//! the float-to-byte rules Python's numpy code applies.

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

/// Start `outlet` on the node's background task (the runtime cancels it when the node
/// stops, dropping the outlet and its sockets) and return the latest-wins mailbox the
/// pull fills. `initial` is every slot's starting value, never sent.
pub(crate) fn spawn_outlet<O: Outlet>(
    ctx: &rasl_graph::NodeContext,
    initial: O::Item,
    mut outlet: O,
) -> rasl_graph::mailbox::Mailbox<O::Item> {
    let (mailbox, mut reader) = rasl_graph::mailbox::mailbox(initial);
    ctx.start_background(async move {
        loop {
            let item = reader.next().await;
            outlet.send(item).await;
        }
    });
    mailbox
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
}
