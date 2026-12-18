//! The MQTT session contract (`rasl_devices::mqtt::session`), one suite run against the fake
//! session and against the rumqttc adapter on an in-process broker (rumqttd). A TCP relay in
//! front of the broker stands in for a broker that goes away and comes back: cutting it drops
//! the connection without a goodbye (so the broker sets the last will) and refuses new ones
//! until it is restored.
//!
//! Every adapter test reconnects at most once, so the reconnect delay (1 s first) bounds a
//! test's time.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rasl_devices::mqtt::testing::FakeSession;
use rasl_devices::mqtt::{BrokerConfig, MqttMessage, MqttSession, RumqttcSession, Subscription};

mod common;
use common::broker::{broker, free_port, publish_on, retained_on, unique, Relay, PASSWORD, USER};

// ---- the two harnesses ---------------------------------------------------------------

/// One session under test, and the broker it talks to.
#[async_trait::async_trait]
trait Harness: Send + Sync {
    /// The session.
    fn session(&self) -> Arc<dyn MqttSession>;
    /// Its client id (the first level of its topics).
    fn client_id(&self) -> &str;
    /// Let the session connect, and wait until it has.
    async fn up(&self);
    /// Another client publishes.
    async fn peer_publish(&self, topic: &str, payload: &[u8], retain: bool);
    /// The broker's retained message on `topic`.
    async fn retained(&self, topic: &str) -> Option<Vec<u8>>;
    /// The connection drops without a goodbye, and stays down.
    async fn outage(&self);
    /// The broker takes connections again.
    async fn restore(&self);
    /// Close the session.
    async fn close(&self);
}

fn config(client_id: &str, port: u16) -> BrokerConfig {
    BrokerConfig {
        host: "127.0.0.1".into(),
        port,
        tls: false,
        tls_ca: None,
        username: None,
        password_env: None,
        client_id: client_id.into(),
    }
}

struct Fake {
    fake: Arc<FakeSession>,
    client_id: String,
}

impl Fake {
    fn new() -> Self {
        let client_id = unique("fake");
        Self {
            fake: FakeSession::new(&config(&client_id, 1883)),
            client_id,
        }
    }
}

#[async_trait::async_trait]
impl Harness for Fake {
    fn session(&self) -> Arc<dyn MqttSession> {
        Arc::clone(&self.fake) as _
    }
    fn client_id(&self) -> &str {
        &self.client_id
    }
    async fn up(&self) {
        self.fake.connect();
    }
    async fn peer_publish(&self, topic: &str, payload: &[u8], retain: bool) {
        self.fake.peer_publish(topic, payload, retain);
    }
    async fn retained(&self, topic: &str) -> Option<Vec<u8>> {
        self.fake.retained(topic)
    }
    async fn outage(&self) {
        self.fake.disconnect();
    }
    async fn restore(&self) {
        self.fake.connect();
    }
    async fn close(&self) {
        self.fake.close();
    }
}

struct Real {
    session: Arc<RumqttcSession>,
    relay: Relay,
    client_id: String,
}

impl Real {
    /// A session through a relay that refuses until [`Harness::up`].
    async fn new() -> Self {
        let relay = Relay::to(broker().plain).await;
        relay.refusing.store(true, Ordering::SeqCst);
        let client_id = unique("real");
        let session = RumqttcSession::open(&config(&client_id, relay.port))
            .await
            .expect("opens");
        Self {
            session,
            relay,
            client_id,
        }
    }
}

#[async_trait::async_trait]
impl Harness for Real {
    fn session(&self) -> Arc<dyn MqttSession> {
        Arc::clone(&self.session) as _
    }
    fn client_id(&self) -> &str {
        &self.client_id
    }
    async fn up(&self) {
        self.relay.restore();
        let session = Arc::clone(&self.session);
        eventually(move || session.connected()).await;
    }
    async fn peer_publish(&self, topic: &str, payload: &[u8], retain: bool) {
        publish_on(broker().plain, topic, payload, retain).await;
    }
    async fn retained(&self, topic: &str) -> Option<Vec<u8>> {
        retained_on(broker().plain, topic).await
    }
    async fn outage(&self) {
        self.relay.cut();
    }
    async fn restore(&self) {
        self.relay.restore();
    }
    async fn close(&self) {
        self.session.close().await;
    }
}

// ---- helpers -------------------------------------------------------------------------

/// Wait until `done` holds, at most 5 s.
async fn eventually(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not within 5 s");
}

/// Wait until `topic`'s retained message is `want`, at most 5 s.
async fn retained_is(h: &dyn Harness, topic: &str, want: Option<&[u8]>) {
    for _ in 0..50 {
        if h.retained(topic).await.as_deref() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{topic} retained {:?}, not {want:?}",
        h.retained(topic)
            .await
            .map(|p| String::from_utf8_lossy(&p).into_owned())
    );
}

/// What a handler received: (payload, retained).
type Received = Arc<Mutex<Vec<(Vec<u8>, bool)>>>;

fn recorder() -> (Received, rasl_devices::mqtt::MessageHandler) {
    let received: Received = Arc::default();
    let r = Arc::clone(&received);
    let handler =
        Arc::new(move |m: &MqttMessage| r.lock().unwrap().push((m.payload.clone(), m.retained)));
    (received, handler)
}

fn states() -> (
    Arc<Mutex<Vec<bool>>>,
    rasl_devices::mqtt::ConnectionListener,
) {
    let states: Arc<Mutex<Vec<bool>>> = Arc::default();
    let s = Arc::clone(&states);
    (states, Arc::new(move |c| s.lock().unwrap().push(c)))
}

fn has(received: &Received, payload: &[u8], retained: bool) -> bool {
    received
        .lock()
        .unwrap()
        .iter()
        .any(|(p, r)| p == payload && *r == retained)
}

// ---- the contract --------------------------------------------------------------------

async fn announces_itself_publishes_retained_and_closes_cleanly(h: &dyn Harness) {
    let session = h.session();
    let status = format!("{}/status", h.client_id());
    let (seen, listener) = states();
    let _watch: Subscription = session.watch(listener);
    assert_eq!(
        *seen.lock().unwrap(),
        [false],
        "told at once, from inside watch"
    );
    h.up().await;
    eventually(|| seen.lock().unwrap().last() == Some(&true)).await;
    retained_is(h, &status, Some(b"online")).await;

    let topic = format!("{}/x/state", h.client_id());
    session.publish(&topic, b"1", true).unwrap();
    retained_is(h, &topic, Some(b"1")).await;

    h.close().await;
    retained_is(h, &status, Some(b"offline")).await;
    assert_eq!(
        *seen.lock().unwrap(),
        [false, true],
        "listeners are not told of a close"
    );
    assert!(!session.connected());
}

async fn subscriptions_get_the_retained_message_then_live_ones_until_closed(h: &dyn Harness) {
    let session = h.session();
    let topic = format!("{}/sub/set", h.client_id());
    h.peer_publish(&topic, b"kept", true).await;
    let (received, handler) = recorder();
    let subscription = session.subscribe(&topic, handler).unwrap();
    h.up().await;
    eventually(|| has(&received, b"kept", true)).await;
    h.peer_publish(&topic, b"live", false).await;
    eventually(|| has(&received, b"live", false)).await;

    subscription.close();
    subscription.close();
    h.peer_publish(&topic, b"after", false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !has(&received, b"after", false),
        "a closed subscription stops the handler"
    );
    h.close().await;
}

async fn a_handler_joining_a_subscribed_topic_gets_its_retained_message(h: &dyn Harness) {
    let session = h.session();
    let topic = format!("{}/join/state", h.client_id());
    h.up().await;
    h.peer_publish(&topic, b"kept", true).await;
    let (first, handler) = recorder();
    let _a = session.subscribe(&topic, handler).unwrap();
    eventually(|| has(&first, b"kept", true)).await;
    let (second, handler) = recorder();
    let _b = session.subscribe(&topic, handler).unwrap();
    eventually(|| has(&second, b"kept", true)).await;
    h.close().await;
}

async fn after_an_outage_it_reconnects_and_subscribes_again(h: &dyn Harness) {
    let session = h.session();
    let status = format!("{}/status", h.client_id());
    let topic = format!("{}/again/set", h.client_id());
    let (received, handler) = recorder();
    let _subscription = session.subscribe(&topic, handler).unwrap();
    let (seen, listener) = states();
    let _watch = session.watch(listener);
    h.up().await;
    eventually(|| seen.lock().unwrap().last() == Some(&true)).await;

    h.outage().await;
    eventually(|| seen.lock().unwrap().last() == Some(&false)).await;
    // The broker sets the last will
    retained_is(h, &status, Some(b"offline")).await;
    // Dropped while disconnected, never sent later
    let stale = format!("{}/again/stale", h.client_id());
    session.publish(&stale, b"stale", true).unwrap();

    h.restore().await;
    eventually(|| seen.lock().unwrap().last() == Some(&true)).await;
    assert_eq!(
        *seen.lock().unwrap(),
        [false, true, false, true],
        "each state once, in order"
    );
    retained_is(h, &status, Some(b"online")).await;
    h.peer_publish(&topic, b"back", false).await;
    eventually(|| has(&received, b"back", false)).await;
    assert_eq!(h.retained(&stale).await, None);
    h.close().await;
}

async fn topics_mqtt_cannot_carry_are_refused_in_the_caller(h: &dyn Harness) {
    let session = h.session();
    h.up().await;
    for topic in ["", "a/+", "a/#", "a\0b"] {
        assert!(session.publish(topic, b"x", false).is_err(), "{topic:?}");
    }
    for filter in ["", "a/#/b", "a+", "a/b#"] {
        let (_, handler) = recorder();
        assert!(session.subscribe(filter, handler).is_err(), "{filter:?}");
    }
    // The connection is unharmed
    let topic = format!("{}/ok/state", h.client_id());
    session.publish(&topic, b"fine", true).unwrap();
    retained_is(h, &topic, Some(b"fine")).await;
    assert!(session.connected());
    h.close().await;
}

async fn a_panicking_callback_reaches_neither_the_connection_nor_the_others(h: &dyn Harness) {
    let session = h.session();
    let topic = format!("{}/panic/set", h.client_id());
    let _bad = session
        .subscribe(&topic, Arc::new(|_: &MqttMessage| panic!("a node's bug")))
        .unwrap();
    let (received, handler) = recorder();
    let _good = session.subscribe(&topic, handler).unwrap();
    let _bad_listener = session.watch(Arc::new(|c| assert!(!c, "a node's bug")));
    h.up().await;
    h.peer_publish(&topic, b"one", false).await;
    eventually(|| has(&received, b"one", false)).await;
    h.peer_publish(&topic, b"two", false).await;
    eventually(|| has(&received, b"two", false)).await;
    assert!(session.connected());
    h.close().await;
}

async fn a_message_over_the_size_limit_is_dropped_before_any_handler(h: &dyn Harness) {
    let session = h.session();
    let topic = format!("{}/big/set", h.client_id());
    let (received, handler) = recorder();
    let _subscription = session.subscribe(&topic, handler).unwrap();
    h.up().await;
    let big = vec![b'x'; rasl_devices::mqtt::session::MAX_PAYLOAD_BYTES + 1];
    h.peer_publish(&topic, &big, false).await;
    h.peer_publish(&topic, b"small", false).await;
    eventually(|| has(&received, b"small", false)).await;
    assert_eq!(received.lock().unwrap().len(), 1);
    assert!(session.connected());
    h.close().await;
}

async fn close_sends_what_was_published_before_offline(h: &dyn Harness) {
    let session = h.session();
    let status = format!("{}/status", h.client_id());
    h.up().await;
    for i in 0..50 {
        let topic = format!("{}/q{i}/state", h.client_id());
        session
            .publish(&topic, format!("{i}").as_bytes(), true)
            .unwrap();
    }
    h.close().await;
    retained_is(h, &status, Some(b"offline")).await;
    let last = format!("{}/q49/state", h.client_id());
    assert_eq!(h.retained(&last).await.as_deref(), Some(&b"49"[..]));
}

/// The suite, as one test per contract case per implementation.
macro_rules! contract {
    ($($case:ident),+ $(,)?) => {
        mod fake {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(&super::Fake::new()).await;
                }
            )+
        }
        mod adapter {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
                async fn $case() {
                    super::$case(&super::Real::new().await).await;
                }
            )+
        }
    };
}

contract!(
    announces_itself_publishes_retained_and_closes_cleanly,
    subscriptions_get_the_retained_message_then_live_ones_until_closed,
    after_an_outage_it_reconnects_and_subscribes_again,
    topics_mqtt_cannot_carry_are_refused_in_the_caller,
    a_panicking_callback_reaches_neither_the_connection_nor_the_others,
    a_message_over_the_size_limit_is_dropped_before_any_handler,
    close_sends_what_was_published_before_offline,
);

// A handler joining a subscribed filter makes the session subscribe again, and MQTT 3.1.1
// (section 3.8.4) has the broker resend the retained message then. rumqttd 0.20 does not (its
// router's "TODO: ... forwarding retained messages on every subscribe"), so the case runs on
// the fake only; a broker that keeps the standard (Mosquitto, EMQX) resends it.
#[tokio::test]
async fn fake_a_handler_joining_a_subscribed_topic_gets_its_retained_message() {
    a_handler_joining_a_subscribed_topic_gets_its_retained_message(&Fake::new()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "rumqttd 0.20 does not resend retained messages on a repeated SUBSCRIBE"]
async fn adapter_a_handler_joining_a_subscribed_topic_gets_its_retained_message() {
    a_handler_joining_a_subscribed_topic_gets_its_retained_message(&Real::new().await).await;
}

// ---- the adapter only ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_password_is_read_from_its_variable_and_signs_in() {
    let variable = "RASL_TEST_MQTT_SESSION_PASSWORD";
    let mut c = config(&unique("auth"), broker().auth);
    c.username = Some(USER.into());
    c.password_env = Some(variable.into());
    let e = RumqttcSession::open(&c).await.unwrap_err();
    assert!(
        e.0.contains(variable),
        "an unset variable refuses to open: {e}"
    );

    std::env::set_var(variable, PASSWORD);
    let session = RumqttcSession::open(&c).await.unwrap();
    std::env::remove_var(variable);
    let s = Arc::clone(&session);
    eventually(move || s.connected()).await;
    session.close().await;

    // A wrong password never connects, and never raises
    let wrong = "RASL_TEST_MQTT_SESSION_WRONG";
    std::env::set_var(wrong, "nope");
    c.password_env = Some(wrong.into());
    let session = RumqttcSession::open(&c).await.unwrap();
    std::env::remove_var(wrong);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!session.connected());
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_broker_it_keeps_trying_and_closes_at_once() {
    let session = RumqttcSession::open(&config(&unique("none"), free_port()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!session.connected());
    session.publish("none/x", b"dropped", false).unwrap();
    let started = std::time::Instant::now();
    session.close().await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}
