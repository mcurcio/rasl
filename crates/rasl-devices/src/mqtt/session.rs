//! The MQTT session port: what a node may do with a broker connection. A port of
//! `rasl/devices/mqtt/session.py` (mcurcio/rasl PR 26).
//!
//! A session is one client connection to one broker, shared by every node that uses the
//! same [`BrokerConfig`](super::BrokerConfig) ([`super::acquire_session`]). Nodes see only
//! the [`MqttSession`] trait; the MQTT library sits behind it in
//! [`super::RumqttcSession`], so node logic is tested with a fake session
//! ([`super::testing::FakeSession`]) and no network.
//!
//! The contract every implementation keeps (`rasl-devices/tests/mqtt_session.rs` runs one
//! suite of it against the fake and the adapter):
//!
//! - Nothing here blocks or waits on the network. [`MqttSession::publish`] queues and
//!   returns; the session's own task does the I/O. Never call it from `pull` (it takes a
//!   lock and allocates): a node's I/O task or a session callback calls it.
//! - Callbacks (message handlers, connection listeners) run on the session's task, one at
//!   a time, except a listener's first call, which [`MqttSession::watch`] makes on the
//!   caller's thread. A listener never sees an older connection state after a newer one.
//!   One that panics is logged and does not end the session or reach the other callbacks.
//! - A broker outage never reaches a node as an error: the session reconnects on its own,
//!   with a growing delay, and tells listeners when the connection comes and goes.
//! - While disconnected, `publish` drops the message (counted, and logged at most once per
//!   outage). Nodes republish what matters when told the connection is back; there is no
//!   offline queue that could send stale messages.
//! - Every message is sent and every subscription made at QoS 1 (at least once).
//! - A subscription the broker refuses, or that the full send queue does not take, is
//!   logged and asked for again with a growing delay, on the same connection, for as long
//!   as it has a handler; it disturbs no other. (Only the adapter can be refused: the fake
//!   grants everything.)
//! - A received message larger than [`MAX_PAYLOAD_BYTES`] is dropped and logged, never
//!   handed to a handler.
//! - A topic or filter MQTT cannot carry is refused by `publish` or `subscribe` with
//!   [`TopicError`], in the caller, so it never reaches (and drops) the shared connection.
//! - The session's status topic ([`BrokerConfig::status_topic`](super::BrokerConfig::status_topic))
//!   reads `online` (retained) while it is connected. The broker sets `offline` (retained,
//!   the last will) when the connection drops, and the session sets it itself when it
//!   closes. The session watches the topic, and sets `online` again when an `offline`
//!   arrives while it is connected (a last will published late, after a takeover).
//! - The session remembers each topic's last retained message
//!   ([`MqttSession::last_retained`]) for as long as it is open.

use std::fmt;
use std::sync::{Arc, Mutex, Weak};

/// Received messages larger than this are dropped before any handler sees them (counted and
/// logged once per connection): what rasl reads is a few hundred bytes of JSON.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// The status topic's payload while the session is connected.
pub const ONLINE: &[u8] = b"online";

/// The status topic's payload once it is not (the last will, or set on close).
pub const OFFLINE: &[u8] = b"offline";

/// One message received on a subscribed topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttMessage {
    /// The topic it was published to (no wildcards).
    pub topic: String,
    /// Its body, as sent.
    pub payload: Vec<u8>,
    /// True when the broker sent it because a subscription was made (the topic's retained
    /// message), false for a message published while subscribed. A node restores its own
    /// earlier state from a retained message.
    pub retained: bool,
}

/// Called on the session's task with each message on a subscribed topic.
pub type MessageHandler = Arc<dyn Fn(&MqttMessage) + Send + Sync>;

/// Called with `true` when the session connects, `false` when it loses the connection.
pub type ConnectionListener = Arc<dyn Fn(bool) + Send + Sync>;

/// What became of a publish MQTT can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    /// Queued on the connection, to be sent.
    Queued,
    /// Dropped: the session is not connected, or its send queue is full.
    Dropped,
}

/// A topic or filter MQTT cannot carry, refused in the caller.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TopicError(pub String);

/// A handler or listener registered with a session. [`Subscription::close`] (or dropping
/// it) stops the calls; closing the last handler of a topic unsubscribes the session from it.
pub struct Subscription {
    remove: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Subscription {
    /// A subscription that runs `remove` once, when closed or dropped. Sessions build these.
    pub fn new(remove: impl FnOnce() + Send + 'static) -> Self {
        Self {
            remove: Mutex::new(Some(Box::new(remove))),
        }
    }

    /// Stop the calls. Closing twice does nothing the second time.
    pub fn close(&self) {
        let remove = self
            .remove
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(remove) = remove {
            remove();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.close();
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}

/// One broker connection, shared by the nodes that use it.
pub trait MqttSession: Send + Sync {
    /// Whether the session is connected to the broker now.
    fn connected(&self) -> bool;

    /// Queue `payload` for `topic` and return at once, saying whether it was queued. Sent in
    /// the order queued, at QoS 1; `retain` asks the broker to keep it as the topic's
    /// retained message. Dropped while disconnected, or when the send queue is full (see the
    /// module).
    ///
    /// # Errors
    /// [`TopicError`] if `topic` is not a topic name ([`validate_topic`]).
    fn publish(
        &self,
        topic: &str,
        payload: &[u8],
        retain: bool,
    ) -> Result<PublishOutcome, TopicError>;

    /// Call `handler` with every message on `topic` (a name or a filter, `+` and `#`
    /// allowed), from now until the subscription is closed.
    ///
    /// The session subscribes when it first has a handler on the filter (at once when
    /// connected) and again after every reconnect, so the broker sends the filter's retained
    /// messages ([`MqttMessage::retained`]) each time. While the broker refuses the filter,
    /// its handlers hear nothing; once granted, they get the retained messages then.
    ///
    /// Several handlers may share one filter; each gets every message. A handler added to a
    /// filter already subscribed gets what arrives from then on, and no retained message:
    /// the session does not subscribe again (a node that needs a topic's last retained message reads
    /// [`MqttSession::last_retained`]).
    ///
    /// # Errors
    /// [`TopicError`] if `topic` is not a filter ([`validate_filter`]).
    fn subscribe(&self, topic: &str, handler: MessageHandler) -> Result<Subscription, TopicError>;

    /// The retained message this session last knew on `topic`: the last one it queued there
    /// with `retain`, or received there as retained, whichever came later; `None` if neither,
    /// or if that was empty (which clears a retained message). Kept from the session's open
    /// to its close, across reconnects; reads no network. A node that a live reload restarts
    /// restores its state from here, since the session outlives the reload.
    fn last_retained(&self, topic: &str) -> Option<Vec<u8>>;

    /// Call `listener` with the connection state: once at once, from inside this call, then
    /// at every change. On a connect, listeners are called after the status topic reads
    /// `online` and the subscriptions are asked for again, so what a listener publishes
    /// follows them, except one that failed and is still to be made (see the module).
    fn watch(&self, listener: ConnectionListener) -> Subscription;
}

/// The handler that keeps `session`'s status topic `online`: when an `offline` arrives on
/// it while the session is connected (a last will the broker published late, after the
/// connection it was for was taken over), it publishes `online` again, retained. Every
/// session subscribes it to its own status topic.
pub(crate) fn status_keeper(
    session: Weak<dyn MqttSession>,
    status_topic: String,
) -> MessageHandler {
    Arc::new(move |message: &MqttMessage| {
        if message.payload != OFFLINE {
            return;
        }
        let Some(session) = session.upgrade() else {
            return;
        };
        if session.connected() {
            tracing::warn!(event = "mqtt_status_restored", topic = %status_topic);
            // The topic is the session's own, checked when it opened
            let _ = session.publish(&status_topic, ONLINE, true);
        }
    })
}

/// Most bytes a topic may take in UTF-8 (MQTT's string length is 16 bits).
const MAX_TOPIC_BYTES: usize = 65_535;

/// `topic` if it is a topic name a message can be published to: not empty, at most
/// 65535 bytes, no `+`, `#` or NUL.
///
/// # Errors
/// [`TopicError`], naming the topic.
pub fn validate_topic(topic: &str) -> Result<(), TopicError> {
    if topic.is_empty() || topic.len() > MAX_TOPIC_BYTES {
        return Err(TopicError(format!(
            "invalid topic {topic:?}: must be 1 to {MAX_TOPIC_BYTES} bytes"
        )));
    }
    if topic.contains(['+', '#', '\0']) {
        return Err(TopicError(format!(
            "invalid topic {topic:?}: a topic name holds no +, # or NUL"
        )));
    }
    Ok(())
}

/// `filter` if it is a topic filter a subscription can be made to: not empty, at most
/// 65535 bytes, no NUL, `+` only as a whole level, `#` only as the whole last level.
///
/// # Errors
/// [`TopicError`], naming the filter.
pub fn validate_filter(filter: &str) -> Result<(), TopicError> {
    if filter.is_empty() || filter.len() > MAX_TOPIC_BYTES || filter.contains('\0') {
        return Err(TopicError(format!(
            "invalid topic filter {filter:?}: must be 1 to {MAX_TOPIC_BYTES} bytes, no NUL"
        )));
    }
    let levels: Vec<&str> = filter.split('/').collect();
    for (i, level) in levels.iter().enumerate() {
        let last = i + 1 == levels.len();
        let bad_hash = level.contains('#') && (*level != "#" || !last);
        let bad_plus = level.contains('+') && *level != "+";
        if bad_hash || bad_plus {
            return Err(TopicError(format!(
                "invalid topic filter {filter:?}: + must be a whole level and # the whole last level"
            )));
        }
    }
    Ok(())
}

/// Whether a message on `topic` matches the subscription `filter` (MQTT 3.1.1 section 4.7):
/// `+` matches one level, `#` the rest (the parent level included), and a filter starting
/// with a wildcard never matches a topic starting with `$`.
pub fn topic_matches(topic: &str, filter: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut topic_levels = topic.split('/');
    let mut filter_levels = filter.split('/');
    loop {
        match (filter_levels.next(), topic_levels.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(f), Some(t)) if f == t => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_topic_name_holds_no_wildcard() {
        assert!(validate_topic("rasl/tv/state").is_ok());
        for bad in ["", "a/+/b", "a/#", "a\0b"] {
            assert!(validate_topic(bad).is_err(), "{bad:?}");
        }
        assert!(validate_topic(&"a".repeat(MAX_TOPIC_BYTES + 1)).is_err());
    }

    #[test]
    fn a_filter_has_whole_level_wildcards_and_hash_last() {
        for good in ["a/b", "a/+/c", "+", "#", "a/#", "+/+/#"] {
            assert!(validate_filter(good).is_ok(), "{good:?}");
        }
        for bad in ["", "a/#/b", "a#", "a/b+", "a/+b/c", "#/a"] {
            assert!(validate_filter(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn filters_match_as_mqtt_says() {
        assert!(topic_matches("a/b/c", "a/b/c"));
        assert!(topic_matches("a/b/c", "a/+/c"));
        assert!(topic_matches("a/b/c", "a/#"));
        assert!(topic_matches("a", "a/#"));
        assert!(topic_matches("a/b", "#"));
        assert!(!topic_matches("a/b", "a"));
        assert!(!topic_matches("a", "a/b"));
        assert!(!topic_matches("a/b/c", "a/+"));
        assert!(!topic_matches("$SYS/x", "#"));
        assert!(!topic_matches("$SYS/x", "+/x"));
        assert!(topic_matches("$SYS/x", "$SYS/#"));
    }

    #[test]
    fn a_subscription_closes_once_and_on_drop() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let sub = Subscription::new(move || {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        sub.close();
        sub.close();
        drop(sub);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
