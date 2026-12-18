//! HassBinarySensor through the session port, on a fake session placed in the runtime's
//! resource registry, and the load-time warnings of Home Assistant nodes. Ported from
//! Python's `tests/devices/homeassistant/test_nodes.py` (mcurcio/rasl PR 26).

use std::sync::Arc;
use std::time::Duration;

use ndarray::Array2;
use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::{Edge, PlanView};
use rasl_runtime::ResourceRegistry;
use rasl_signal::{Frame, MatrixPayload, Tags};
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, light_settings, share_fake};
use crate::testutil::{Pushes, TICK};

const STATE: &str = "rasl/tv/state";
const DISCOVERY: &str = "homeassistant/binary_sensor/rasl/tv/config";

fn sensor_settings() -> serde_json::Value {
    json!({"id": "tv", "broker": "mqtt.example.lan", "name": "TV"})
}

fn bool_frame(value: bool) -> Frame {
    let data = Array2::from_elem((1, 1), if value { 1.0 } else { 0.0 });
    Frame::new(
        "t",
        0.0,
        MatrixPayload::of_type(&BOOL, data, Tags::default()).unwrap(),
    )
}

/// Wait until `done` holds (the publishing task runs on the test's runtime), at most 2 s.
async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("not within 2 s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_binary_sensor_publishes_on_change_and_on_reconnect() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node =
        HassBinarySensorNode::new(HassBinarySensorNode::parse(&sensor_settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "tv", &Pushes::new());
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);

    // Before its first frame it publishes no state, even once connected
    fake.connect();
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    assert_eq!(fake.on(DISCOVERY).len(), 1);
    assert!(fake.on(STATE).is_empty());

    io.set("state", bool_frame(true));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE) == [b"ON".to_vec()]).await;
    // The same value again: nothing more
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.on(STATE).len(), 1);
    assert!(fake
        .published()
        .iter()
        .filter(|p| p.topic == STATE)
        .all(|p| p.retain));

    // A change while disconnected is dropped, then sent on the reconnect
    fake.disconnect();
    io.set("state", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fake.on(STATE).len(), 1);
    fake.clear_published();
    fake.connect();
    let topics: Vec<String> = fake.published().into_iter().map(|p| p.topic).collect();
    assert_eq!(topics, ["rasl/status", DISCOVERY, STATE]);
    assert_eq!(fake.on(STATE), [b"OFF".to_vec()]);

    // A matrix counts as true when any value is not 0
    let data = Array2::from_shape_vec((2, 1), vec![0.0, 0.3]).unwrap();
    io.set("state", Frame::new("t", 0.0, MatrixPayload::new(data)));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last() == Some(&b"ON".to_vec())).await;

    node.stop(&ctx).await.unwrap();
    lease.release().await;
    assert!(fake.is_closed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_steady_pull_allocates_nothing() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node =
        HassBinarySensorNode::new(HassBinarySensorNode::parse(&sensor_settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "tv", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let mut io = TestIo::for_node(&node);
    for value in [true, false, true] {
        io.set("state", bool_frame(value));
        rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
        let mut node_pull = || {
            io.set("state", bool_frame(!value));
        };
        node_pull();
        let pulled = allocations(|| {
            node.pull(&TICK, &mut io).unwrap();
        });
        assert_eq!(pulled, 0, "a pull that hands a change on");
        let pulled = allocations(|| {
            node.pull(&TICK, &mut io).unwrap();
        });
        assert_eq!(pulled, 0, "a pull that does not");
    }
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[test]
fn test_it_reads_at_fps_whatever_its_wiring() {
    let node = HassBinarySensorNode::new(HassBinarySensorNode::parse(&sensor_settings()).unwrap());
    assert_eq!(node.pull_rate(&Wiring::default()), Some(10.0));
    let mut settings = sensor_settings();
    settings["fps"] = json!("2hz");
    let node = HassBinarySensorNode::new(HassBinarySensorNode::parse(&settings).unwrap());
    assert_eq!(node.pull_rate(&Wiring::default()), Some(2.0));
    let schema = (rasl_graph::get_node_type("HassBinarySensor")
        .unwrap()
        .schema)();
    assert_eq!(schema["properties"]["fps"]["default"], "10hz");
}

/// A plan view over node settings alone, for the plan checks.
struct Plan(Vec<(&'static str, &'static str, serde_json::Value)>);

impl PlanView for Plan {
    fn node_ids(&self) -> Vec<&str> {
        self.0.iter().map(|(id, _, _)| *id).collect()
    }
    fn node_type(&self, node_id: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(id, _, _)| *id == node_id)
            .map(|(_, t, _)| *t)
    }
    fn node_config(&self, node_id: &str) -> Option<&ConfigValue> {
        self.0
            .iter()
            .find(|(id, _, _)| *id == node_id)
            .map(|(_, _, c)| c)
    }
    fn edges(&self) -> &[Edge] {
        &[]
    }
}

#[test]
fn test_the_same_object_id_twice_is_warned_on_the_later_node() {
    let plan = Plan(vec![
        ("tv", "HassBinarySensor", json!({"id": "tv", "broker": "b"})),
        (
            "light",
            "HassLight",
            json!({"id": "light", "broker": "b", "object_id": "tv"}),
        ),
        (
            "other",
            "HassLight",
            json!({"id": "other", "broker": "c", "object_id": "tv"}),
        ),
        ("sacn", "SacnUniverse", json!({"id": "sacn", "universe": 1})),
    ]);
    let warnings = entity_conflicts(&plan, &["tv", "light", "other"]);
    let found: Vec<(&str, &str)> = warnings
        .iter()
        .map(|w| (w.node_id.as_str(), w.code.as_str()))
        .collect();
    assert_eq!(found, [("light", "rasl/ha-object-id")]);
    assert!(
        warnings[0].message.contains("'light' and 'tv'"),
        "{}",
        warnings[0].message
    );
    // Each type's check warns only its own nodes
    assert!(entity_conflicts(&plan, &["tv"]).is_empty());
}

#[test]
fn test_client_id_and_cleartext_warnings_reach_every_entity_node() {
    let plan = Plan(vec![
        (
            "tv",
            "HassBinarySensorNode",
            json!({"id": "tv", "broker": "b", "username": "u", "password_env": "P"}),
        ),
        (
            "light",
            "HassLightNode",
            json!({"id": "light", "broker": "b"}),
        ),
    ]);
    let warnings = entity_conflicts(&plan, &["tv", "light"]);
    let mut found: Vec<(&str, &str)> = warnings
        .iter()
        .map(|w| (w.node_id.as_str(), w.code.as_str()))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("light", "rasl/mqtt-client-id"),
            ("tv", "rasl/mqtt-cleartext-password"),
            ("tv", "rasl/mqtt-client-id"),
        ]
    );
}

#[test]
fn test_both_node_types_are_registered_under_both_names() {
    for (name, alias, kind) in [
        ("HassLightNode", "HassLight", NodeKind::Source),
        ("HassBinarySensorNode", "HassBinarySensor", NodeKind::Sink),
    ] {
        let ty = rasl_graph::get_node_type(alias).unwrap();
        assert_eq!((ty.name, ty.kind), (name, kind));
        assert!(ty.plan_warnings.is_some());
    }
    assert!(light_settings().is_object());
}
