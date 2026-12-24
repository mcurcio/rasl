//! HassButton and HassScene through the session port, on a fake session in a real resource
//! registry: the output is the entity's press count, shared across a restart, and a retained
//! command never presses.

use std::sync::Arc;

use rasl_graph::{get_node_type, Node, NodeContext};
use rasl_runtime::ResourceRegistry;
use rasl_signal::{CountReader, RollingCounter};
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::mqtt::testing::FakeSession;
use crate::mqtt::SessionLease;
use crate::testutil::Pushes;

const COMMAND: &str = "rasl/go/set";

/// A started button with `settings`, on the shared fake session, writing to `pushes`.
async fn button_on(
    registry: &Arc<ResourceRegistry>,
    settings: serde_json::Value,
    pushes: &Arc<Pushes>,
) -> (HassButtonNode, NodeContext) {
    let mut node = HassButtonNode::new(HassButtonNode::parse(&settings).unwrap());
    let ctx = context(registry, "go", pushes);
    node.start(&ctx).await.unwrap();
    (node, ctx)
}

/// A started button and the fake session it shares.
async fn button(
    registry: &Arc<ResourceRegistry>,
    settings: serde_json::Value,
) -> (
    HassButtonNode,
    Arc<Pushes>,
    Arc<FakeSession>,
    SessionLease,
    NodeContext,
) {
    crate::mqtt::settings::tests::test_env();
    let parsed = HassButtonNode::parse(&settings).unwrap();
    let (fake, lease) = share_fake(registry, &parsed.1).await;
    let pushes = Pushes::new();
    let (node, ctx) = button_on(registry, settings, &pushes).await;
    (node, pushes, fake, lease, ctx)
}

/// Every count pushed to `port`, in order.
fn counts(pushes: &Pushes, port: &str) -> Vec<RollingCounter> {
    pushes
        .frames()
        .into_iter()
        .filter(|(p, _)| p == port)
        .map(|(_, f)| *f.payload().as_counter().expect("a counter"))
        .collect()
}

fn values(counts: &[RollingCounter]) -> Vec<u64> {
    counts.iter().map(|c| c.value()).collect()
}

#[test]
fn test_only_a_live_press_payload_presses() {
    let message = |payload: &[u8], retained| MqttMessage {
        topic: COMMAND.into(),
        payload: payload.to_vec(),
        retained,
    };
    assert!(is_press(&message(b"PRESS", false), PAYLOAD_PRESS));
    assert!(!is_press(&message(b"PRESS", true), PAYLOAD_PRESS));
    assert!(!is_press(&message(b"press", false), PAYLOAD_PRESS));
    assert!(is_press(&message(b"ON", false), PAYLOAD_ON));
}

#[tokio::test]
async fn test_pressed_is_the_press_count_from_the_start_and_each_press_counts() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut node, pushes, fake, lease, ctx) =
        button(&registry, json!({"id": "go", "device_class": "restart"})).await;
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/button/rasl/go/config")[0]).unwrap();
    assert_eq!(discovery["command_topic"], COMMAND);
    assert_eq!(discovery["payload_press"], "PRESS");
    assert_eq!(discovery["device_class"], "restart");
    assert!(discovery.get("state_topic").is_none());

    // Written at the start, 0 before any press, so a reader has a reading from then on
    assert_eq!(values(&counts(&pushes, "pressed")), [0]);
    fake.peer_publish(COMMAND, b"PRESS", false);
    // Three presses before a reader's next pull are three
    for _ in 0..3 {
        fake.peer_publish(COMMAND, b"PRESS", false);
    }
    // Another payload does not press; nothing is ever published as state
    fake.peer_publish(COMMAND, b"ON", false);
    assert!(fake.on("rasl/go/state").is_empty());
    let pushed = counts(&pushes, "pressed");
    assert_eq!(values(&pushed), [0, 1, 2, 3, 4]);
    assert!(
        pushed.iter().all(|c| c.source() == pushed[0].source()),
        "each frame names one source"
    );
    let frames = pushes.frames();
    assert_eq!(frames[0].1.topic(), "homeassistant.button.go");
    // Two readers at different rates both see every press
    let (mut every, mut once) = (CountReader::default(), CountReader::default());
    let fast: u64 = pushed.iter().map(|c| every.read(Some(*c))).sum();
    let slow = once.read(Some(pushed[0])) + once.read(pushed.last().copied());
    assert_eq!((fast, slow), (4, 4));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_retained_command_never_presses() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut node, pushes, fake, lease, ctx) = button(&registry, json!({"id": "go"})).await;
    fake.connect();
    fake.deliver(COMMAND, b"PRESS", true);
    assert_eq!(values(&counts(&pushes, "pressed")), [0]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_restart_shares_the_count_and_no_press_is_lost_or_doubled() {
    let registry = Arc::new(ResourceRegistry::new());
    let settings = json!({"id": "go"});
    let (mut old, old_pushes, fake, lease, old_ctx) = button(&registry, settings.clone()).await;
    fake.connect();
    fake.peer_publish(COMMAND, b"PRESS", false);
    // Make-before-break: the new node starts while the old one runs
    let new_pushes = Pushes::new();
    let (mut new, new_ctx) = button_on(&registry, settings, &new_pushes).await;
    assert_eq!(
        fake.subscribes()
            .iter()
            .filter(|t| t.as_str() == COMMAND)
            .count(),
        1,
        "one subscription, whoever holds the count"
    );
    // A press in the overlap reaches both nodes, as the same step of the same count
    fake.peer_publish(COMMAND, b"PRESS", false);
    old.stop(&old_ctx).await.unwrap();
    fake.peer_publish(COMMAND, b"PRESS", false);
    let (before, after) = (
        counts(&old_pushes, "pressed"),
        counts(&new_pushes, "pressed"),
    );
    assert_eq!(values(&before), [0, 1, 2], "the old node stops at its stop");
    assert_eq!(
        values(&after),
        [1, 2, 3],
        "the new one starts at the shared count"
    );
    assert!(after.iter().all(|c| c.source() == before[0].source()));
    // A reader that read the old node then the new one sees each press once
    let mut reader = CountReader::default();
    let seen: u64 = [before[0], before[1], before[2], after[1], after[2]]
        .into_iter()
        .map(|c| reader.read(Some(c)))
        .sum();
    assert_eq!(seen, 3);
    new.stop(&new_ctx).await.unwrap();
    // Nobody holds the count: it closed with its subscription
    assert!(!fake.filters().contains(COMMAND));
    // Opened again, it starts at 0, of a new source
    let pushes = Pushes::new();
    let (mut again, ctx) = button_on(&registry, json!({"id": "go"}), &pushes).await;
    let reopened = counts(&pushes, "pressed");
    assert_eq!(values(&reopened), [0]);
    assert_ne!(reopened[0].source(), before[0].source());
    again.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_another_entity_is_another_count() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut a, a_pushes, fake, lease, a_ctx) = button(&registry, json!({"id": "go"})).await;
    let b_pushes = Pushes::new();
    let (mut b, b_ctx) = button_on(
        &registry,
        json!({"id": "go", "object_id": "next"}),
        &b_pushes,
    )
    .await;
    fake.connect();
    fake.peer_publish(COMMAND, b"PRESS", false);
    fake.peer_publish("rasl/next/set", b"PRESS", false);
    fake.peer_publish("rasl/next/set", b"PRESS", false);
    let (ca, cb) = (counts(&a_pushes, "pressed"), counts(&b_pushes, "pressed"));
    assert_eq!((values(&ca), values(&cb)), (vec![0, 1], vec![0, 1, 2]));
    assert_ne!(ca[0].source(), cb[0].source());
    a.stop(&a_ctx).await.unwrap();
    b.stop(&b_ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_scene_is_activated_by_on() {
    crate::mqtt::settings::tests::test_env();
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassSceneNode::new(HassSceneNode::parse(&json!({"id": "movie"})).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "movie", &pushes);
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/scene/rasl/movie/config")[0]).unwrap();
    assert_eq!(discovery["payload_on"], "ON");
    assert!(discovery.get("state_topic").is_none() && discovery.get("device_class").is_none());
    fake.peer_publish("rasl/movie/set", b"ON", false);
    fake.peer_publish("rasl/movie/set", b"PRESS", false);
    assert_eq!(values(&counts(&pushes, "activated")), [0, 1]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_button_and_a_scene_on_one_topic_count_their_own_payloads() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut go, go_pushes, fake, lease, ctx) = button(&registry, json!({"id": "go"})).await;
    let mut scene =
        HassSceneNode::new(HassSceneNode::parse(&json!({"id": "s", "object_id": "go"})).unwrap());
    let scene_pushes = Pushes::new();
    let scene_ctx = context(&registry, "s", &scene_pushes);
    scene.start(&scene_ctx).await.unwrap();
    fake.connect();
    fake.peer_publish(COMMAND, b"PRESS", false);
    assert_eq!(values(&counts(&go_pushes, "pressed")), [0, 1]);
    assert_eq!(values(&counts(&scene_pushes, "activated")), [0]);
    fake.peer_publish(COMMAND, b"ON", false);
    assert_eq!(values(&counts(&go_pushes, "pressed")), [0, 1]);
    assert_eq!(values(&counts(&scene_pushes, "activated")), [0, 1]);
    go.stop(&ctx).await.unwrap();
    scene.stop(&scene_ctx).await.unwrap();
    lease.release().await;
}

#[test]
fn test_their_output_is_a_pushed_count_and_a_scene_takes_no_device_class() {
    crate::mqtt::settings::tests::test_env();
    for (alias, port) in [("HassButton", "pressed"), ("HassScene", "activated")] {
        let ty = get_node_type(alias).unwrap();
        let node = (ty.build)(&json!({"id": "p"})).unwrap();
        assert!(!node.has_pull());
        let output = node.outputs().get(port).unwrap();
        assert!(output.pushed);
        assert!(std::ptr::eq(output.produces.resolve().unwrap(), &COUNTER));
        assert_eq!(ty.kind, NodeKind::Source);
    }
    let e = HassSceneNode::parse(&json!({"id": "s", "device_class": "restart"})).unwrap_err();
    assert_eq!(e.field.as_deref(), Some("device_class"));
}
