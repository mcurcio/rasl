//! HassEvent through the session port on a fake session in a real resource registry. Its
//! rising-edge rule, `rasl_signal::rose`, is tested where it lives.

use std::sync::Arc;

use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::Node;
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::homeassistant::test_support::{bool_frame, until};
use crate::testutil::{Pushes, TICK};

const STATE: &str = "rasl/show/state";

fn settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "show", "event_types": {"cue_changed": true, "night": true}, "device_class": "button"})
}

#[test]
fn test_event_types_are_required_port_names() {
    for types in [json!([]), json!(["a", "a"]), json!(["9"])] {
        let mut s = settings();
        s["event_types"] = types.clone();
        let e = HassEventNode::parse(&s).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("event_types"), "{types}: {e}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_each_rising_edge_publishes_its_event_unretained() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassEventNode::new(HassEventNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "show", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/event/rasl/show/config")[0]).unwrap();
    assert_eq!(discovery["event_types"], json!(["cue_changed", "night"]));
    assert_eq!(discovery["state_topic"], STATE);
    assert_eq!(discovery["device_class"], "button");

    let mut io = TestIo::for_node(&node);
    // First frames: true never fires
    io.set("cue_changed", bool_frame(true));
    io.set("night", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("cue_changed", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    // Both rise in one pull: two events
    io.set("cue_changed", bool_frame(true));
    io.set("night", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).len() == 2).await;
    // Held true: nothing more
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("cue_changed", bool_frame(false));
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that fires nothing");
    io.set("cue_changed", bool_frame(true));
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that fires");
    until(|| fake.on(STATE).len() == 3).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let events: Vec<serde_json::Value> = fake
        .on(STATE)
        .iter()
        .map(|p| serde_json::from_slice(p).unwrap())
        .collect();
    assert_eq!(
        events,
        [
            json!({"event_type": "cue_changed"}),
            json!({"event_type": "night"}),
            json!({"event_type": "cue_changed"})
        ]
    );
    assert!(fake
        .published()
        .iter()
        .filter(|p| p.topic == STATE)
        .all(|p| !p.retain));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

/// The `event_type` of every event published on the state topic, in order.
fn event_types(fake: &crate::mqtt::testing::FakeSession) -> Vec<String> {
    fake.on(STATE)
        .iter()
        .map(|p| {
            serde_json::from_slice::<serde_json::Value>(p).unwrap()["event_type"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

// One thread: the publishing task runs only when the test awaits, so the pulls below all
// happen before it publishes anything
#[tokio::test]
async fn test_events_from_separate_pulls_are_published_in_the_order_they_rose() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassEventNode::new(HassEventNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "show", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let mut io = TestIo::for_node(&node);
    io.set("cue_changed", bool_frame(false));
    io.set("night", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    // night rises first, then cue_changed (the later port), then night again
    io.set("night", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("cue_changed", bool_frame(true));
    io.set("night", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("night", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).len() == 3).await;
    assert_eq!(event_types(&fake), ["night", "cue_changed", "night"]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_no_edge_is_lost_when_the_publishing_task_falls_far_behind() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassEventNode::new(HassEventNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "show", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let mut io = TestIo::for_node(&node);
    io.set("night", bool_frame(false));
    io.set("cue_changed", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    let edges = QUEUED_EDGES + 40;
    for _ in 0..edges {
        io.set("night", bool_frame(true));
        rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
        io.set("night", bool_frame(false));
        rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    }
    io.set("cue_changed", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).len() == QUEUED_EDGES).await;
    // The next pull hands on what was held back
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).len() == edges + 1).await;
    // The queued ones in order; those held back type by type, in input order
    let types = event_types(&fake);
    assert!(types[..QUEUED_EDGES].iter().all(|t| t == "night"));
    assert_eq!(types[QUEUED_EDGES], "cue_changed");
    assert!(types[QUEUED_EDGES + 1..].iter().all(|t| t == "night"));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_event_types_may_carry_the_label_home_assistant_sees() {
    crate::mqtt::settings::tests::test_env();
    let s = json!({"id": "show", "event_types": {"cue_changed": "Cue changed", "night": true}});
    let parsed = HassEventNode::parse(&s).unwrap();
    let mut node = HassEventNode::new(parsed);
    let inputs: Vec<&str> = node.inputs().names().collect();
    assert_eq!(inputs, ["cue_changed", "night"]);
    let registry = Arc::new(ResourceRegistry::new());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "show", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/event/rasl/show/config")[0]).unwrap();
    assert_eq!(discovery["event_types"], json!(["Cue changed", "night"]));
    let mut io = TestIo::for_node(&node);
    io.set("cue_changed", bool_frame(false));
    io.set("night", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("cue_changed", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).len() == 1).await;
    assert_eq!(event_types(&fake), ["Cue changed"]);
    let dup = json!({"id": "show", "event_types": {"a": "night", "night": true}});
    let e = HassEventNode::parse(&dup).unwrap_err();
    assert_eq!(e.field.as_deref(), Some("event_types"));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn an_event_the_broker_never_got_is_counted() {
    use rasl_graph::NodeCount;
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassEventNode::new(HassEventNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let (ctx, counts) = crate::testutil::counting(context(&registry, "show", &Pushes::new()));
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    let dropped = NodeCount::Problem("hass_event_dropped");
    for connected in [false, true] {
        if connected {
            fake.connect();
        }
        for value in [false, true] {
            io.set("night", bool_frame(value));
            rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
        }
        let done = counts.get(NodeCount::FramesOffered);
        until(|| counts.get(NodeCount::FramesSent) + counts.get(dropped) == done).await;
    }
    assert_eq!(counts.get(NodeCount::FramesOffered), 2);
    assert_eq!(
        (counts.get(NodeCount::FramesSent), counts.get(dropped)),
        (1, 1)
    );
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}
