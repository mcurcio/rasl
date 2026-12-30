//! HassState through the session port, on a fake session in a real resource registry: what
//! Home Assistant's Statestream publishes comes out as a bool, survives a reload, and nothing
//! is ever published back.

use std::sync::Arc;

use rasl_runtime::ResourceRegistry;
use rasl_signal::BOOL;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::context;
use crate::mqtt::testing::FakeSession;
use crate::mqtt::{share_session, SessionLease};
use crate::testutil::Pushes;

const TOPIC: &str = "homeassistant/input_boolean/movie_mode/state";

fn node(settings: serde_json::Value) -> Result<HassStateNode, NodeConfigError> {
    crate::mqtt::settings::tests::test_env();
    HassStateNode::parse(&settings)
}

fn movie() -> HassStateNode {
    node(json!({"id": "movie", "entity_id": "input_boolean.movie_mode"})).unwrap()
}

async fn fake_session(registry: &Arc<ResourceRegistry>) -> (Arc<FakeSession>, SessionLease) {
    let broker = movie().broker().clone();
    let fake = FakeSession::new(&broker);
    let ctx = context(registry, "test", &Pushes::new());
    let lease = share_session(&ctx, &broker, Arc::clone(&fake) as _, || {})
        .await
        .unwrap();
    (fake, lease)
}

/// Start `node` on `registry`; its context and what it pushes.
async fn start(
    node: &mut HassStateNode,
    registry: &Arc<ResourceRegistry>,
) -> (NodeContext, Arc<Pushes>) {
    let pushes = Pushes::new();
    let ctx = context(registry, "movie", &pushes);
    node.start(&ctx).await.unwrap();
    (ctx, pushes)
}

/// Every value pushed, in order.
fn pushed(pushes: &Pushes) -> Vec<bool> {
    pushes
        .frames()
        .into_iter()
        .map(|(port, frame)| {
            assert_eq!(port, ON);
            assert_eq!(frame.topic(), "homeassistant.state.movie");
            let matrix = frame.payload().as_matrix().expect("a matrix").clone();
            assert!(std::ptr::eq(matrix.payload_type(), &BOOL));
            matrix.data()[[0, 0]] != 0.0
        })
        .collect()
}

#[test]
fn test_an_entity_id_names_its_statestream_topic() {
    for (base, entity, topic) in [
        ("homeassistant", "input_boolean.movie_mode", Some(TOPIC)),
        ("ha/states", "switch.a2", Some("ha/states/switch/a2/state")),
        ("ha", "movie_mode", None),
        ("ha", "switch.", None),
        ("ha", ".a", None),
        ("ha", "switch.a.b", None),
        ("ha", "switch.+", None),
        ("ha", "switch.a/b", None),
        ("ha", "Switch.a", None),
    ] {
        assert_eq!(state_topic(base, entity).as_deref(), topic, "{entity}");
    }
}

#[test]
fn test_a_state_is_on_off_or_nothing_to_go_by() {
    assert_eq!(read_on_off(b"on"), Ok(Some(true)));
    assert_eq!(read_on_off(b"off"), Ok(Some(false)));
    for absent in [&b"unavailable"[..], b"unknown", b""] {
        assert_eq!(read_on_off(absent), Ok(None));
    }
    for other in [&b"ON"[..], b"1", b"playing", b"\"on\"", b"\xff"] {
        assert!(read_on_off(other).is_err(), "{other:?}");
    }
}

#[test]
fn test_settings_that_make_no_topic_are_refused_by_name() {
    for (settings, field) in [
        (json!({"id": "n", "entity_id": "movie_mode"}), "entity_id"),
        (
            json!({"id": "n", "entity_id": "a.b", "base_topic": "ha/#"}),
            "base_topic",
        ),
        (
            json!({"id": "n", "entity_id": "a.b", "base_topic": "ha/"}),
            "base_topic",
        ),
    ] {
        let e = node(settings).err().expect("refused");
        assert_eq!(e.field.as_deref(), Some(field), "{e}");
    }
}

#[tokio::test]
async fn test_it_takes_the_retained_state_then_follows_and_publishes_nothing() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    fake.peer_publish(TOPIC, b"on", true);
    let mut node = movie();
    let (ctx, pushes) = start(&mut node, &registry).await;
    // Off until the broker has been heard
    assert_eq!(pushed(&pushes), [false]);
    fake.connect();
    assert_eq!(pushed(&pushes), [false, true]);
    // Nothing to go by, or unreadable: as it was
    for payload in [&b"unavailable"[..], b"unknown", b"", b"playing", b"on"] {
        fake.peer_publish(TOPIC, payload, true);
    }
    assert_eq!(pushed(&pushes), [false, true]);
    fake.peer_publish(TOPIC, b"off", true);
    assert_eq!(pushed(&pushes), [false, true, false]);
    let ours: Vec<_> = fake
        .published()
        .into_iter()
        .filter(|p| p.topic != "rasl/status")
        .collect();
    assert_eq!(ours, []);
    node.stop(&ctx).await.unwrap();
    assert!(!fake.filters().contains(TOPIC));
    lease.release().await;
}

#[tokio::test]
async fn test_an_outage_keeps_the_state_and_a_missed_change_arrives_after_it() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    let mut node = movie();
    let (ctx, pushes) = start(&mut node, &registry).await;
    fake.connect();
    fake.peer_publish(TOPIC, b"on", true);
    fake.disconnect();
    fake.peer_publish(TOPIC, b"off", true);
    assert_eq!(pushed(&pushes), [false, true]);
    fake.connect();
    assert_eq!(pushed(&pushes), [false, true, false]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_reload_keeps_a_state_that_changed_since_the_subscription() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    fake.peer_publish(TOPIC, b"off", true);
    let mut old = movie();
    let (old_ctx, _) = start(&mut old, &registry).await;
    fake.connect();
    fake.peer_publish(TOPIC, b"on", true);
    // Make-before-break: the new node starts on the state now, not the one the broker sent
    // with the subscription, and never passes through off
    let mut new = movie();
    let (new_ctx, pushes) = start(&mut new, &registry).await;
    old.stop(&old_ctx).await.unwrap();
    assert_eq!(pushed(&pushes), [true]);
    let subscribed = fake.subscribes().iter().filter(|f| *f == TOPIC).count();
    assert_eq!(subscribed, 1);
    fake.peer_publish(TOPIC, b"off", true);
    assert_eq!(pushed(&pushes), [true, false]);
    new.stop(&new_ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_reload_that_changes_the_entity_reads_the_new_ones_retained_state() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    let other = "homeassistant/switch/projector/state";
    fake.peer_publish(TOPIC, b"on", true);
    fake.peer_publish(other, b"on", true);
    let mut old = movie();
    let (old_ctx, _) = start(&mut old, &registry).await;
    fake.connect();
    let mut new = node(json!({"id": "movie", "entity_id": "switch.projector"})).unwrap();
    let (new_ctx, pushes) = start(&mut new, &registry).await;
    old.stop(&old_ctx).await.unwrap();
    assert!(!fake.filters().contains(TOPIC));
    assert_eq!(pushed(&pushes).last(), Some(&true));
    fake.peer_publish(TOPIC, b"off", true);
    assert_eq!(pushed(&pushes).last(), Some(&true));
    fake.peer_publish(other, b"off", true);
    assert_eq!(pushed(&pushes).last(), Some(&false));
    new.stop(&new_ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_two_nodes_on_one_entity_stop_apart() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    fake.connect();
    let (mut one, mut two) = (movie(), movie());
    let (one_ctx, one_pushes) = start(&mut one, &registry).await;
    let (two_ctx, two_pushes) = start(&mut two, &registry).await;
    fake.peer_publish(TOPIC, b"on", true);
    one.stop(&one_ctx).await.unwrap();
    fake.peer_publish(TOPIC, b"off", true);
    assert_eq!(pushed(&one_pushes), [false, true]);
    assert_eq!(pushed(&two_pushes), [false, true, false]);
    two.stop(&two_ctx).await.unwrap();
    assert!(!fake.filters().contains(TOPIC));
    lease.release().await;
}

#[tokio::test]
async fn a_state_it_cannot_read_is_counted_and_one_with_nothing_to_go_by_is_not() {
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = fake_session(&registry).await;
    let mut node = movie();
    let (ctx, counts) = crate::testutil::counting(context(&registry, "movie", &Pushes::new()));
    node.start(&ctx).await.unwrap();
    fake.connect();
    for payload in [&b"on"[..], b"unavailable", b"playing", b"1"] {
        fake.peer_publish(TOPIC, payload, true);
    }
    let refused = rasl_graph::NodeCount::Problem("hass_state_refused");
    assert_eq!(counts.get(refused), 2);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}
