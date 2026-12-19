//! HassEvent: rising edges, and the node through the session port on a fake session in a
//! real resource registry.

use std::sync::Arc;

use rasl_graph::testing::{alloc::allocations, TestIo};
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
fn test_only_false_to_true_rises() {
    assert!(rose(Some(false), true));
    assert!(!rose(None, true), "a first frame never fires");
    assert!(!rose(Some(true), true));
    assert!(!rose(Some(true), false));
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
