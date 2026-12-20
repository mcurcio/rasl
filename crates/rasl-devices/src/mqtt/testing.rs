//! A fake [`MqttSession`]: one connection to an in-memory broker, driven by the test. It
//! keeps the session contract (`rasl-devices/tests/mqtt_session.rs` runs one suite against it
//! and the rumqttc adapter) and records what nodes publish and subscribe, with no network.
//!
//! Place it under the broker config with [`super::share_session`] before starting the
//! node. Messages reach handlers as the broker would send them: a subscription gets the
//! topic's retained message (`retained` true), a publish on a subscribed topic comes back to
//! its subscribers (`retained` false). They are handed out on the thread that caused them,
//! after the call that caused them returns when that call is itself inside a callback, so a
//! callback never runs inside another.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::callbacks::{lock, Callbacks};
use super::retained::RetainedCache;
use super::session::{
    status_keeper, topic_matches, validate_filter, validate_topic, ConnectionListener,
    MessageHandler, MqttMessage, MqttSession, PublishOutcome, Subscription, TopicError,
    MAX_PAYLOAD_BYTES, OFFLINE, ONLINE,
};
use super::settings::BrokerConfig;

/// One message the session published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// Its topic.
    pub topic: String,
    /// Its body.
    pub payload: Vec<u8>,
    /// Whether it asked the broker to retain it.
    pub retain: bool,
}

#[derive(Default)]
struct Broker {
    /// Retained messages by topic.
    retained: BTreeMap<String, Vec<u8>>,
    /// What the session published, in order (the status topic included).
    published: Vec<Published>,
    /// Filters subscribed on the connection now.
    subscribed: BTreeSet<String>,
    /// Every subscribe request made, in order.
    subscribes: Vec<String>,
    /// Publishes dropped while disconnected.
    dropped: u64,
}

/// The fake session. Starts disconnected; [`FakeSession::connect`] connects it.
pub struct FakeSession {
    status_topic: String,
    callbacks: Arc<Callbacks>,
    retained: RetainedCache,
    keeper: Mutex<Option<Subscription>>,
    broker: Arc<Mutex<Broker>>,
    inbox: Mutex<VecDeque<MqttMessage>>,
    delivering: AtomicBool,
    closed: AtomicBool,
}

impl std::fmt::Debug for FakeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeSession")
            .field("status_topic", &self.status_topic)
            .finish_non_exhaustive()
    }
}

impl FakeSession {
    /// A disconnected session for `config` (whose client id names the status topic).
    pub fn new(config: &BrokerConfig) -> Arc<Self> {
        let fake = Arc::new(Self {
            status_topic: config.status_topic(),
            callbacks: Callbacks::new(),
            retained: RetainedCache::default(),
            keeper: Mutex::new(None),
            broker: Arc::new(Mutex::new(Broker::default())),
            inbox: Mutex::new(VecDeque::new()),
            delivering: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });
        let port: Arc<dyn MqttSession> = Arc::clone(&fake) as _;
        let status = config.status_topic();
        let keeper = fake
            .subscribe(
                &status,
                status_keeper(Arc::downgrade(&port), status.clone()),
            )
            .expect("a status topic is a filter");
        *lock(&fake.keeper) = Some(keeper);
        fake
    }

    /// The broker accepts the connection: the status topic reads `online`, every filter a
    /// handler wants is subscribed (its retained messages handed out), then listeners are
    /// told. Does nothing when connected or closed.
    pub fn connect(&self) {
        if self.callbacks.connected() || self.closed.load(Ordering::SeqCst) {
            return;
        }
        {
            let mut broker = lock(&self.broker);
            let status = self.status_topic.clone();
            self.record(&mut broker, &status, ONLINE, true);
            let wanted = self.callbacks.filters();
            for filter in &wanted {
                broker.subscribes.push(filter.clone());
                self.queue_retained(&broker, filter);
            }
            broker.subscribed = wanted;
        }
        self.drain();
        self.callbacks.set_connected(true);
        self.drain();
    }

    /// The connection drops without a goodbye: the broker sets the last will (`offline`,
    /// retained) and listeners are told. Does nothing when not connected.
    pub fn disconnect(&self) {
        if !self.callbacks.connected() {
            return;
        }
        {
            let mut broker = lock(&self.broker);
            broker.subscribed.clear();
            broker
                .retained
                .insert(self.status_topic.clone(), OFFLINE.to_vec());
        }
        self.callbacks.set_connected(false);
        self.drain();
    }

    /// Another client publishes `payload` on `topic`: retained when asked, and handed to
    /// this session's matching subscriptions while connected.
    pub fn peer_publish(&self, topic: &str, payload: &[u8], retain: bool) {
        {
            let mut broker = lock(&self.broker);
            if retain {
                Self::retain(&mut broker, topic, payload);
            }
            if self.callbacks.connected() {
                self.forward(&broker, topic, payload, false);
            }
        }
        self.drain();
    }

    /// Hand a message to the handlers whose filter `topic` matches, as if the broker sent
    /// it (connected or not, subscribed or not: the test decides). One over
    /// [`MAX_PAYLOAD_BYTES`] is dropped, as the adapter drops it.
    pub fn deliver(&self, topic: &str, payload: &[u8], retained: bool) {
        if payload.len() <= MAX_PAYLOAD_BYTES {
            lock(&self.inbox).push_back(MqttMessage {
                topic: topic.into(),
                payload: payload.to_vec(),
                retained,
            });
        }
        self.drain();
    }

    /// Close cleanly, as the adapter's close: the status topic reads `offline`, listeners
    /// are not told, no callback runs again.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.callbacks.clear();
        if self.callbacks.connected() {
            let mut broker = lock(&self.broker);
            let status = self.status_topic.clone();
            self.record(&mut broker, &status, OFFLINE, true);
            broker.subscribed.clear();
        }
        self.callbacks.set_connected(false);
    }

    /// Whether [`FakeSession::close`] has been called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Everything the session published, in order.
    pub fn published(&self) -> Vec<Published> {
        lock(&self.broker).published.clone()
    }

    /// The payloads published on `topic`, in order.
    pub fn on(&self, topic: &str) -> Vec<Vec<u8>> {
        lock(&self.broker)
            .published
            .iter()
            .filter(|p| p.topic == topic)
            .map(|p| p.payload.clone())
            .collect()
    }

    /// Forget what was published so far.
    pub fn clear_published(&self) {
        lock(&self.broker).published.clear();
    }

    /// The broker's retained message on `topic`.
    pub fn retained(&self, topic: &str) -> Option<Vec<u8>> {
        lock(&self.broker).retained.get(topic).cloned()
    }

    /// Filters with a handler now, the session's own status topic among them.
    pub fn filters(&self) -> BTreeSet<String> {
        self.callbacks.filters()
    }

    /// Every subscribe request the session made, in order.
    pub fn subscribes(&self) -> Vec<String> {
        lock(&self.broker).subscribes.clone()
    }

    /// Publishes dropped while disconnected.
    pub fn dropped(&self) -> u64 {
        lock(&self.broker).dropped
    }

    fn retain(broker: &mut Broker, topic: &str, payload: &[u8]) {
        // An empty retained message clears the topic's (MQTT 3.1.1 section 3.3.1.3)
        if payload.is_empty() {
            broker.retained.remove(topic);
        } else {
            broker.retained.insert(topic.into(), payload.to_vec());
        }
    }

    fn record(&self, broker: &mut Broker, topic: &str, payload: &[u8], retain: bool) {
        broker.published.push(Published {
            topic: topic.into(),
            payload: payload.to_vec(),
            retain,
        });
        if retain {
            Self::retain(broker, topic, payload);
            self.retained.published(topic, payload);
        }
    }

    /// Queue `topic`'s message for this session if a subscribed filter matches it.
    fn forward(&self, broker: &Broker, topic: &str, payload: &[u8], retained: bool) {
        if broker.subscribed.iter().any(|f| topic_matches(topic, f))
            && payload.len() <= MAX_PAYLOAD_BYTES
        {
            lock(&self.inbox).push_back(MqttMessage {
                topic: topic.into(),
                payload: payload.to_vec(),
                retained,
            });
        }
    }

    /// Queue the retained messages `filter` matches, as a subscription to it receives them.
    fn queue_retained(&self, broker: &Broker, filter: &str) {
        let mut inbox = lock(&self.inbox);
        for (topic, payload) in &broker.retained {
            if topic_matches(topic, filter) && payload.len() <= MAX_PAYLOAD_BYTES {
                inbox.push_back(MqttMessage {
                    topic: topic.clone(),
                    payload: payload.clone(),
                    retained: true,
                });
            }
        }
    }

    /// Hand out what is queued, unless a caller up the stack (or another thread) already is.
    fn drain(&self) {
        loop {
            if self
                .delivering
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            loop {
                let next = lock(&self.inbox).pop_front();
                match next {
                    Some(message) => {
                        self.retained.received(&message);
                        self.callbacks.dispatch(&message);
                    }
                    None => break,
                }
            }
            self.delivering.store(false, Ordering::SeqCst);
            if lock(&self.inbox).is_empty() {
                return;
            }
        }
    }
}

impl MqttSession for FakeSession {
    fn connected(&self) -> bool {
        self.callbacks.connected()
    }

    fn publish(
        &self,
        topic: &str,
        payload: &[u8],
        retain: bool,
    ) -> Result<PublishOutcome, TopicError> {
        validate_topic(topic)?;
        {
            let mut broker = lock(&self.broker);
            if !self.callbacks.connected() || self.closed.load(Ordering::SeqCst) {
                broker.dropped += 1;
                return Ok(PublishOutcome::Dropped);
            }
            self.record(&mut broker, topic, payload, retain);
            self.forward(&broker, topic, payload, false);
        }
        self.drain();
        Ok(PublishOutcome::Queued)
    }

    fn subscribe(&self, topic: &str, handler: MessageHandler) -> Result<Subscription, TopicError> {
        validate_filter(topic)?;
        let broker = Arc::clone(&self.broker);
        let subscription = self.callbacks.subscribe(topic, handler, move |filter| {
            lock(&broker).subscribed.remove(&filter);
        });
        {
            let mut broker = lock(&self.broker);
            if self.callbacks.connected() && !broker.subscribed.contains(topic) {
                broker.subscribes.push(topic.into());
                self.queue_retained(&broker, topic);
                broker.subscribed.insert(topic.into());
            }
        }
        self.drain();
        Ok(subscription)
    }

    fn last_retained(&self, topic: &str) -> Option<Vec<u8>> {
        self.retained.get(topic)
    }

    fn watch(&self, listener: ConnectionListener) -> Subscription {
        self.callbacks.watch(listener)
    }
}
