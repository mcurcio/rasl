//! The MQTT session over rumqttc. A port of `rasl/devices/mqtt/aiomqtt_session.py`
//! (mcurcio/rasl PR 26).
//!
//! The one module that names an MQTT library. [`RumqttcSession`] keeps one connection up
//! from its own tokio task, so neither a tick nor a node's `start` waits on the network:
//! each attempt makes a new rumqttc client and event loop, connects (DNS, TCP, TLS, MQTT),
//! sets the status topic to `online`, subscribes again to every filter its handlers want,
//! waits for the broker to acknowledge those (at most [`ANNOUNCE_TIMEOUT`], else the attempt
//! has failed), subscribes to any filter a handler added meanwhile, and only then tells its
//! listeners; it then hands out what arrives. A filter the broker refuses counts as
//! acknowledged, so one it does not allow keeps no entity offline; the session asks for it
//! again on the same connection, ever more slowly (`subscriptions`). When the connection fails or drops it tells its listeners, waits
//! [`reconnect_delay`]`(failures)` and tries again, for as long as it is open. `failures`
//! counts attempts in a row that did not stay up [`STABLE`], so a broker that accepts and
//! then drops at once is retried ever more slowly, like one that refuses.
//!
//! A fresh client per attempt is what drops the publishes of a lost connection: what was
//! queued for it goes with its event loop, so nothing stale is sent after a reconnect.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rumqttc::{
    AsyncClient, ClientError, ConnectionError, Event, EventLoop, Incoming, LastWill, MqttOptions,
    Outgoing, QoS, SubscribeReasonCode, TlsConfiguration, Transport,
};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::callbacks::{lock, Callbacks};
use super::retained::RetainedCache;
use super::session::{
    status_keeper, validate_filter, validate_topic, ConnectionListener, MessageHandler,
    MqttMessage, MqttSession, PublishOutcome, Subscription, TopicError, MAX_PAYLOAD_BYTES, OFFLINE,
    ONLINE,
};
use super::settings::{BrokerConfig, MqttConfigError};
use super::subscriptions::{Change, Subscriptions};

/// The wait before the first reconnect attempt; it doubles after each failed one.
pub const RECONNECT_FIRST: Duration = Duration::from_secs(1);

/// The longest wait between reconnect attempts.
pub const RECONNECT_MAX: Duration = Duration::from_secs(60);

/// The longest a new connection waits for the broker to acknowledge the status topic and
/// the subscriptions; past it the attempt counts as failed, and is made again after the
/// reconnect delay.
pub const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(10);

/// A connection that stays up this long resets the reconnect delay to its first step.
pub const STABLE: Duration = Duration::from_secs(10);

/// MQTT keep-alive: the broker sets the last will when it hears nothing for 1.5 times this.
pub const KEEPALIVE: Duration = Duration::from_secs(30);

/// The longest [`RumqttcSession::close`] waits to send `offline` and disconnect before it
/// drops the connection.
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Messages queued for sending at most; past it a publish is dropped (and logged).
pub const PUBLISH_QUEUE_SIZE: usize = 1024;

/// The largest packet the session reads. A message over [`MAX_PAYLOAD_BYTES`] up to this is
/// dropped and logged; one over this ends the connection (rumqttc refuses it), which is then
/// made again.
pub const MAX_PACKET_BYTES: usize = 1024 * 1024;

/// QoS of every message sent and subscription made.
const QOS: QoS = QoS::AtLeastOnce;

/// The wait after `failures` failed connection attempts in a row (1 or more): 1, 2, 4 ...
/// seconds, capped at [`RECONNECT_MAX`].
pub fn reconnect_delay(failures: u32) -> Duration {
    let exponent = failures.max(1).saturating_sub(1).min(32);
    RECONNECT_FIRST
        .saturating_mul(1u32 << exponent.min(31))
        .min(RECONNECT_MAX)
}

/// The connection now, as the session's task and its callers share it. Its lock is taken
/// before the callbacks' registry lock, never while that one is held.
#[derive(Default)]
struct Link {
    /// The client of the connection, while one is up and announced to listeners.
    client: Option<AsyncClient>,
    /// What was asked of the broker on the connection, from its connect on.
    subscriptions: Subscriptions,
    /// Publishes dropped since the last connect: while disconnected, and for a full queue.
    dropped: u64,
    overflowed: u64,
}

struct Inner {
    config: BrokerConfig,
    options: MqttOptions,
    callbacks: Arc<Callbacks>,
    retained: RetainedCache,
    link: Mutex<Link>,
    closing: AtomicBool,
    stop: Notify,
}

/// [`MqttSession`] over rumqttc: one connection, kept up until [`RumqttcSession::close`].
pub struct RumqttcSession {
    inner: Arc<Inner>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The session's own handler on its status topic ([`status_keeper`]).
    keeper: Mutex<Option<Subscription>>,
}

/// Ask the broker for `filter` on `client`, and record it; one the client cannot queue is
/// logged and due again later. Returns whether it was queued. The caller holds the link's
/// lock, so requests are recorded in the order they are queued.
fn subscribe_on(
    client: &AsyncClient,
    subscriptions: &mut Subscriptions,
    filter: &str,
    config: &BrokerConfig,
) -> bool {
    match client.try_subscribe(filter, QOS) {
        Ok(()) => {
            subscriptions.asked(filter);
            true
        }
        Err(e) => {
            log_change(
                &subscriptions.not_queued(filter, Instant::now()),
                &e.to_string(),
                config,
            );
            false
        }
    }
}

/// Log what became of a subscription: the first refusal in a row (`why`), and the grant that
/// ends one. The count starts again with each connection.
fn log_change(change: &Change, why: &str, config: &BrokerConfig) {
    match change {
        Change::Refused {
            filter,
            refusals: 1,
        } => tracing::warn!(event = "mqtt_subscribe_failed", filter, error = why,
            retry_in_s = reconnect_delay(1).as_secs_f64(), broker = %config.describe()),
        Change::Granted {
            filter,
            refusals: refusals @ 1..,
        } => tracing::info!(event = "mqtt_subscribe_recovered", filter, refusals,
            broker = %config.describe()),
        Change::Refused { .. } | Change::Granted { .. } => {}
    }
}

/// Tell the broker `client` no longer wants `filter`; a request it cannot queue is logged.
fn unsubscribe_on(client: &AsyncClient, filter: &str, config: &BrokerConfig) {
    if let Err(e) = client.try_unsubscribe(filter) {
        tracing::warn!(event = "mqtt_unsubscribe_failed", filter, error = %e,
            broker = %config.describe());
    }
}

/// Read on, after the DISCONNECT, until the broker closes the connection
/// ([`RumqttcSession::close`] bounds the wait). Dropping it with the broker's
/// acknowledgements unread resets it, and a reset discards what the kernel has not sent yet:
/// the last publishes, `offline`, the DISCONNECT.
async fn until_broker_closes(eventloop: &mut EventLoop) {
    while eventloop.poll().await.is_ok() {}
}

impl std::fmt::Debug for RumqttcSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RumqttcSession")
            .field("broker", &self.inner.config.describe().to_string())
            .finish_non_exhaustive()
    }
}

/// The rustls settings for `tls_ca`: that CA's certificates only, or, with none, the public
/// web roots (`webpki-roots`), with the ring provider. Reads the file.
fn tls_config(tls_ca: Option<&str>) -> Result<Arc<rustls::ClientConfig>, MqttConfigError> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::CertificateDer;

    let mut roots = rustls::RootCertStore::empty();
    match tls_ca {
        Some(path) => {
            let unreadable =
                |why: String| MqttConfigError(format!("tls_ca {path} cannot be read: {why}"));
            let pem = std::fs::read(path).map_err(|e| unreadable(e.to_string()))?;
            for cert in CertificateDer::pem_slice_iter(&pem) {
                let cert = cert.map_err(|e| unreadable(e.to_string()))?;
                roots.add(cert).map_err(|e| unreadable(e.to_string()))?;
            }
            if roots.is_empty() {
                return Err(unreadable("it holds no PEM certificate".into()));
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    // ring, not rustls's default aws-lc-rs, whose build needs more than the image's C
    // compiler. Deprecated in rustls 0.23.48 for lacking post-quantum key exchange, which a
    // LAN broker does not need (follow-up: rasl bead on the TLS provider).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| MqttConfigError(format!("TLS cannot be set up: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

impl RumqttcSession {
    /// Start a session on the running tokio runtime and return it without waiting for the
    /// broker: the first connection is made by its task, like every reconnect.
    ///
    /// # Errors
    /// [`MqttConfigError`] if the TLS CA file cannot be read (read on a blocking thread, off
    /// the runtime's workers), or the client id makes no status topic.
    pub async fn open(config: &BrokerConfig) -> Result<Arc<Self>, MqttConfigError> {
        let status = config.status_topic();
        validate_filter(&status).map_err(|e| MqttConfigError(e.0))?;
        let mut options = MqttOptions::new(&config.client_id, &config.host, config.port);
        options
            .set_keep_alive(KEEPALIVE)
            .set_clean_session(true)
            .set_max_packet_size(MAX_PACKET_BYTES, MAX_PACKET_BYTES)
            .set_last_will(LastWill::new(config.status_topic(), OFFLINE, QOS, true));
        if let Some(login) = &config.login {
            options.set_credentials(&login.username, login.password.expose());
        }
        if let Some(tls) = &config.tls {
            let ca = tls.ca.clone();
            let tls = tokio::task::spawn_blocking(move || tls_config(ca.as_deref()))
                .await
                .map_err(|e| MqttConfigError(format!("TLS cannot be set up: {e}")))??;
            options.set_transport(Transport::tls_with_config(TlsConfiguration::Rustls(tls)));
        }
        let inner = Arc::new(Inner {
            config: config.clone(),
            options,
            callbacks: Callbacks::new(),
            retained: RetainedCache::default(),
            link: Mutex::new(Link::default()),
            closing: AtomicBool::new(false),
            stop: Notify::new(),
        });
        let task = tokio::spawn(Arc::clone(&inner).run());
        tracing::info!(event = "mqtt_session_opened", broker = %config.describe());
        let session = Arc::new(Self {
            inner,
            task: Mutex::new(Some(task)),
            keeper: Mutex::new(None),
        });
        let port: Arc<dyn MqttSession> = Arc::clone(&session) as _;
        let keeper = session
            .subscribe(
                &status,
                status_keeper(Arc::downgrade(&port), status.clone()),
            )
            .expect("the status topic was checked above");
        *lock(&session.keeper) = Some(keeper);
        Ok(session)
    }

    /// End the session: set the status topic to `offline`, disconnect cleanly (so the broker
    /// does not send the last will), and stop the task. Waits at most [`CLOSE_TIMEOUT`] for
    /// the broker. What was published before is sent before `offline`. Listeners are not
    /// called, and no callback is called after this returns. Closing twice does nothing the
    /// second time.
    pub async fn close(&self) {
        let inner = &self.inner;
        if inner.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        inner.callbacks.clear();
        {
            let mut link = lock(&inner.link);
            // Nothing more is asked for: no retry follows the DISCONNECT
            link.subscriptions = Subscriptions::default();
            if let Some(client) = &link.client {
                // Queued behind everything published before, so sent after it
                let _ = client.try_publish(inner.config.status_topic(), QOS, true, OFFLINE);
                let _ = client.try_disconnect();
            }
        }
        inner.stop.notify_one();
        let task = lock(&self.task).take();
        if let Some(mut task) = task {
            if tokio::time::timeout(CLOSE_TIMEOUT, &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
        inner.callbacks.set_connected(false);
        tracing::info!(event = "mqtt_session_closed", broker = %inner.config.describe());
    }
}

impl MqttSession for RumqttcSession {
    fn connected(&self) -> bool {
        self.inner.callbacks.connected()
    }

    fn publish(
        &self,
        topic: &str,
        payload: &[u8],
        retain: bool,
    ) -> Result<PublishOutcome, TopicError> {
        validate_topic(topic)?;
        let inner = &self.inner;
        let mut link = lock(&inner.link);
        let client = match &link.client {
            Some(client)
                if inner.callbacks.connected() && !inner.closing.load(Ordering::SeqCst) =>
            {
                client.clone()
            }
            _ => {
                if link.dropped == 0 {
                    tracing::warn!(event = "mqtt_publish_dropped", topic, reason = "disconnected",
                        broker = %inner.config.describe());
                }
                link.dropped += 1;
                return Ok(PublishOutcome::Dropped);
            }
        };
        if let Err(ClientError::TryRequest(_) | ClientError::Request(_)) =
            client.try_publish(topic, QOS, retain, payload)
        {
            if link.overflowed == 0 {
                tracing::warn!(event = "mqtt_publish_dropped", topic, reason = "queue_full",
                    broker = %inner.config.describe());
            }
            link.overflowed += 1;
            return Ok(PublishOutcome::Dropped);
        }
        if retain {
            inner.retained.published(topic, payload);
        }
        Ok(PublishOutcome::Queued)
    }

    fn subscribe(&self, topic: &str, handler: MessageHandler) -> Result<Subscription, TopicError> {
        validate_filter(topic)?;
        let weak = Arc::downgrade(&self.inner);
        let subscription = self
            .inner
            .callbacks
            .subscribe(topic, handler, move |filter| {
                // The last handler of a filter closed: unsubscribe from it
                if let Some(inner) = weak.upgrade() {
                    let mut link = lock(&inner.link);
                    let Link {
                        client: Some(client),
                        subscriptions,
                        ..
                    } = &mut *link
                    else {
                        // No connection, or one not announced yet: `serve` sorts it out then
                        return;
                    };
                    // A handler another thread added since keeps the subscription
                    if !inner.callbacks.wants(&filter) && subscriptions.closed(&filter) {
                        unsubscribe_on(client, &filter, &inner.config);
                    }
                }
            });
        // Before the connection is announced, `serve` subscribes to every filter wanted then
        let mut link = lock(&self.inner.link);
        if let Link {
            client: Some(client),
            subscriptions,
            ..
        } = &mut *link
        {
            if subscriptions.needs_asking(topic) {
                subscribe_on(client, subscriptions, topic, &self.inner.config);
            }
        }
        Ok(subscription)
    }

    fn last_retained(&self, topic: &str) -> Option<Vec<u8>> {
        self.inner.retained.get(topic)
    }

    fn watch(&self, listener: ConnectionListener) -> Subscription {
        self.inner.callbacks.watch(listener)
    }
}

/// How one connection ended.
enum Ended {
    /// The session is closing.
    Closed,
    /// It failed or dropped; `stable` when it had stayed up [`STABLE`].
    Lost { error: String, stable: bool },
}

impl Inner {
    /// Connect, serve the connection, and reconnect after a growing delay, until close.
    async fn run(self: Arc<Self>) {
        let mut failures: u32 = 0;
        while !self.closing.load(Ordering::SeqCst) {
            let (client, eventloop) = AsyncClient::new(self.options.clone(), PUBLISH_QUEUE_SIZE);
            let ended = self.serve(client, eventloop).await;
            let was_connected = self.lose_connection();
            match ended {
                Ended::Closed => return,
                Ended::Lost { error, stable } => {
                    if stable {
                        failures = 0;
                    }
                    failures = failures.saturating_add(1);
                    let retry = reconnect_delay(failures);
                    tracing::warn!(
                        event = if was_connected { "mqtt_connection_lost" } else { "mqtt_connect_failed" },
                        error = %error,
                        retry_in_s = retry.as_secs_f64(),
                        broker = %self.config.describe(),
                    );
                    if self.closing.load(Ordering::SeqCst) {
                        return;
                    }
                    tokio::select! {
                        () = tokio::time::sleep(retry) => {}
                        () = self.stop.notified() => return,
                    }
                }
            }
        }
    }

    /// Forget the connection; listeners are told. Returns whether it had been announced.
    fn lose_connection(&self) -> bool {
        let was = {
            let mut link = lock(&self.link);
            link.subscriptions = Subscriptions::default();
            link.client.take().is_some()
        };
        self.callbacks.set_connected(false);
        was
    }

    /// One connection: connect, announce it, then receive until it drops or the session
    /// closes.
    async fn serve(&self, client: AsyncClient, mut eventloop: EventLoop) -> Ended {
        let lost = |error: String, since: Option<Instant>| Ended::Lost {
            error,
            stable: since.is_some_and(|t| t.elapsed() >= STABLE),
        };
        // Connect: the first event is the broker's acknowledgement, or an error
        let connect = async {
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Incoming::ConnAck(_))) => return Ok(()),
                    Ok(_) => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        };
        tokio::select! {
            result = connect => if let Err(error) = result { return lost(error, None) },
            () = self.stop.notified() => return Ended::Closed,
        }
        let since = Instant::now();

        // Announce: online, and every wanted filter subscribed, before any listener hears
        let awaiting = {
            let mut link = lock(&self.link);
            if self.closing.load(Ordering::SeqCst) {
                drop(link);
                return self.sign_off(&client, eventloop).await;
            }
            let online = client
                .try_publish(self.config.status_topic(), QOS, true, ONLINE)
                .is_ok();
            if online {
                self.retained.published(&self.config.status_topic(), ONLINE);
            }
            let asked = self
                .callbacks
                .filters()
                .iter()
                .filter(|f| subscribe_on(&client, &mut link.subscriptions, f, &self.config))
                .count();
            usize::from(online) + asked
        };
        let mut oversized: u64 = 0;
        let acknowledged = tokio::time::timeout(ANNOUNCE_TIMEOUT, async {
            let mut acks = 0;
            while acks < awaiting {
                let event = eventloop.poll().await.map_err(|e| e.to_string())?;
                self.track(&event);
                match event {
                    Event::Incoming(Incoming::PubAck(_) | Incoming::SubAck(_)) => acks += 1,
                    Event::Incoming(Incoming::Publish(p)) => self.receive(p, &mut oversized),
                    _ => {}
                }
            }
            Ok::<(), String>(())
        })
        .await;
        match acknowledged {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return lost(error, Some(since)),
            Err(_) => {
                let error = format!(
                    "the broker did not acknowledge the status topic and subscriptions within {} s",
                    ANNOUNCE_TIMEOUT.as_secs()
                );
                return lost(error, None);
            }
        }
        {
            let mut link = lock(&self.link);
            if self.closing.load(Ordering::SeqCst) {
                drop(link);
                return self.sign_off(&client, eventloop).await;
            }
            // Handlers added or closed while the broker acknowledged: until the client is
            // published below, `subscribe` and the last close sent nothing for them
            let wanted = self.callbacks.filters();
            let announced = link.subscriptions.filters();
            for filter in wanted.difference(&announced) {
                subscribe_on(&client, &mut link.subscriptions, filter, &self.config);
            }
            for filter in announced.difference(&wanted) {
                if link.subscriptions.closed(filter) {
                    unsubscribe_on(&client, filter, &self.config);
                }
            }
            if link.dropped > 0 || link.overflowed > 0 {
                tracing::info!(event = "mqtt_reconnected", dropped = link.dropped,
                    overflowed = link.overflowed, broker = %self.config.describe());
            }
            link.dropped = 0;
            link.overflowed = 0;
            link.client = Some(client);
        }
        tracing::info!(event = "mqtt_connected", broker = %self.config.describe());
        self.callbacks.set_connected(true);

        loop {
            let event = self.next_event(&mut eventloop).await;
            if let Ok(event) = &event {
                self.track(event);
            }
            match event {
                Ok(Event::Incoming(Incoming::Publish(p))) => self.receive(p, &mut oversized),
                Ok(Event::Outgoing(Outgoing::Disconnect)) => {
                    until_broker_closes(&mut eventloop).await;
                    return Ended::Closed;
                }
                Ok(_) => {}
                Err(e) => {
                    if self.closing.load(Ordering::SeqCst) {
                        return Ended::Closed;
                    }
                    return lost(e.to_string(), Some(since));
                }
            }
        }
    }

    /// The event loop's next event, asking meanwhile for the refused filters that come due.
    ///
    /// The poll is never dropped half way: it may have taken a packet off the queue that it
    /// has not written yet. What is due is read again after every event, which is enough: a
    /// refusal is an event, and a request that could not be queued leaves a full queue, whose
    /// sending makes events.
    async fn next_event(&self, eventloop: &mut EventLoop) -> Result<Event, ConnectionError> {
        let poll = eventloop.poll();
        tokio::pin!(poll);
        loop {
            let due = lock(&self.link).subscriptions.next_due();
            let Some(due) = due else {
                return poll.await;
            };
            tokio::select! {
                event = &mut poll => return event,
                () = tokio::time::sleep_until(due) => self.ask_again(),
            }
        }
    }

    /// Ask for the filters due now.
    fn ask_again(&self) {
        let mut link = lock(&self.link);
        let Link {
            client: Some(client),
            subscriptions,
            ..
        } = &mut *link
        else {
            return;
        };
        for filter in subscriptions.due(Instant::now()) {
            subscribe_on(client, subscriptions, &filter, &self.config);
        }
    }

    /// Record a SUBSCRIBE sent, or the broker's answer to one.
    fn track(&self, event: &Event) {
        match event {
            Event::Outgoing(Outgoing::Subscribe(pkid)) => {
                lock(&self.link).subscriptions.sent(*pkid);
            }
            Event::Incoming(Incoming::SubAck(ack)) => {
                // One filter for each request, so one return code
                let granted = !ack.return_codes.contains(&SubscribeReasonCode::Failure);
                let change =
                    lock(&self.link)
                        .subscriptions
                        .answered(ack.pkid, granted, Instant::now());
                if let Some(change) = change {
                    log_change(&change, "refused by the broker", &self.config);
                }
            }
            _ => {}
        }
    }

    /// The session closed while this connection was being announced: set `offline` and
    /// disconnect cleanly on it (close bounds the wait).
    async fn sign_off(&self, client: &AsyncClient, mut eventloop: EventLoop) -> Ended {
        let _ = client.try_publish(self.config.status_topic(), QOS, true, OFFLINE);
        let _ = client.try_disconnect();
        until_broker_closes(&mut eventloop).await;
        Ended::Closed
    }

    /// Hand a received message to the handlers whose filter it matches; one over
    /// [`MAX_PAYLOAD_BYTES`] is dropped, logged once per connection.
    fn receive(&self, publish: rumqttc::Publish, oversized: &mut u64) {
        if publish.payload.len() > MAX_PAYLOAD_BYTES {
            if *oversized == 0 {
                tracing::warn!(event = "mqtt_message_dropped", topic = %publish.topic,
                    size = publish.payload.len(), reason = "too_large",
                    broker = %self.config.describe());
            }
            *oversized += 1;
            return;
        }
        let message = MqttMessage {
            topic: publish.topic,
            payload: publish.payload.to_vec(),
            retained: publish.retain,
        };
        self.retained.received(&message);
        self.callbacks.dispatch(&message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_the_reconnect_delay_doubles_up_to_a_cap() {
        let delays: Vec<u64> = [0, 1, 2, 3, 4, 6, 7, 8, 100, u32::MAX]
            .into_iter()
            .map(|n| reconnect_delay(n).as_secs())
            .collect();
        assert_eq!(delays, [1, 1, 2, 4, 8, 32, 60, 60, 60, 60]);
    }

    #[test]
    fn test_an_unreadable_ca_file_refuses_to_set_up_tls() {
        let e = tls_config(Some("/nonexistent/ca.pem")).unwrap_err();
        assert!(e.0.contains("/nonexistent/ca.pem"), "{e}");
        let dir = std::env::temp_dir().join(format!("rasl-mqtt-ca-{}", std::process::id()));
        std::fs::write(&dir, b"not a certificate").unwrap();
        let e = tls_config(dir.to_str()).unwrap_err();
        assert!(e.0.contains("no PEM certificate"), "{e}");
        std::fs::remove_file(&dir).unwrap();
        assert!(tls_config(None).is_ok());
    }
}
