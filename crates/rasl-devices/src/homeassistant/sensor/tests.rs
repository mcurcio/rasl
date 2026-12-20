//! HassSensor: its pure value functions, and the node through the session port on a fake
//! session in a real resource registry.

use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::{get_node_type, Node, Wiring};
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::homeassistant::test_support::{until, value_frame};
use crate::testutil::{Pushes, TICK};

const DISCOVERY: &str = "homeassistant/sensor/rasl/lux/config";
const STATE: &str = "rasl/lux/state";

fn settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({
        "id": "lux", "unit_of_measurement": "%", "state_class": "measurement",
        "suggested_display_precision": 1, "entity_category": "diagnostic"
    })
}

#[test]
fn test_values_are_shortest_decimal_text_and_not_finite_is_unknown() {
    let one = |v: f32| sensor_value(&Array2::from_elem((1, 1), v));
    assert_eq!(sensor_payload(one(0.1)), b"0.1");
    assert_eq!(sensor_payload(one(3.0)), b"3");
    assert_eq!(sensor_payload(one(f32::NAN)), b"None");
    assert_eq!(sensor_payload(one(f32::INFINITY)), b"None");
    assert_eq!(
        one(f32::NAN),
        one(f32::NEG_INFINITY),
        "both unknown: no change"
    );
}

#[test]
fn test_settings_are_checked_and_the_schema_defaults_to_2hz() {
    for (patch, field) in [
        (json!({"entity_category": "config"}), "entity_category"),
        (json!({"state_class": "sum"}), "state_class"),
        (json!({"device_class": "a b"}), "device_class"),
        (json!({"icon": "television"}), "icon"),
    ] {
        let mut s = settings();
        for (k, v) in patch.as_object().unwrap() {
            s[k] = v.clone();
        }
        let e = HassSensorNode::parse(&s).unwrap_err();
        assert_eq!(e.field.as_deref(), Some(field), "{patch}: {e}");
    }
    let node = HassSensorNode::new(HassSensorNode::parse(&settings()).unwrap());
    assert_eq!(node.pull_rate(&Wiring::default()), Some(2.0));
    let schema = (get_node_type("HassSensor").unwrap().schema)();
    assert_eq!(schema["properties"]["fps"]["default"], "2hz");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_it_publishes_on_change_retained_and_on_every_connect() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassSensorNode::new(HassSensorNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "lux", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(discovery["unit_of_measurement"], "%");
    assert_eq!(discovery["state_class"], "measurement");
    assert_eq!(discovery["suggested_display_precision"], 1);
    assert_eq!(discovery["entity_category"], "diagnostic");
    assert!(discovery.get("command_topic").is_none());
    assert!(fake.on(STATE).is_empty());

    let mut io = TestIo::for_node(&node);
    io.set("value", value_frame(0.5));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE) == [b"0.5".to_vec()]).await;
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set("value", value_frame(f32::NAN));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last() == Some(&b"None".to_vec())).await;
    assert_eq!(fake.on(STATE).len(), 2);
    assert!(fake
        .published()
        .iter()
        .filter(|p| p.topic == STATE)
        .all(|p| p.retain));

    fake.disconnect();
    fake.clear_published();
    fake.connect();
    let topics: Vec<String> = fake.published().into_iter().map(|p| p.topic).collect();
    assert_eq!(topics, ["rasl/status", DISCOVERY, STATE]);

    io.set("value", value_frame(0.25));
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that hands a change on");
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that does not");
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[test]
fn test_device_classes_are_home_assistant_s_and_never_a_date_or_time() {
    let with = |patch: serde_json::Value| {
        let mut s = settings();
        s.as_object_mut().unwrap().remove("unit_of_measurement");
        s.as_object_mut().unwrap().remove("state_class");
        for (k, v) in patch.as_object().unwrap() {
            s[k] = v.clone();
        }
        HassSensorNode::parse(&s)
    };
    for class in ["illuminance", "temperature", "duration", "power_factor"] {
        assert!(with(json!({"device_class": class})).is_ok(), "{class}");
    }
    for class in ["timestamp", "date", "uptime"] {
        let e = with(json!({"device_class": class})).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("device_class"));
        assert!(e.message.contains("is a date or time"), "{class}: {e}");
    }
    let e = with(json!({"device_class": "lux"})).unwrap_err();
    assert!(e.message.contains("not one of Home Assistant's"), "{e}");
    for (patch, field, part) in [
        (
            json!({"device_class": "enum"}),
            "options",
            "needs its states",
        ),
        (
            json!({"options": {"a": true}}),
            "options",
            "set device_class enum",
        ),
        (
            json!({"device_class": "enum", "options": {"a": true}, "unit_of_measurement": "%"}),
            "unit_of_measurement",
            "has no unit_of_measurement",
        ),
        (
            json!({"device_class": "enum", "options": {"a": true}, "state_class": "measurement"}),
            "state_class",
            "has no state_class",
        ),
        (
            json!({"device_class": "enum", "options": {"a": "X", "b": "X"}}),
            "options",
            "both show as 'X'",
        ),
        (
            json!({"expire_after": "1.5s"}),
            "expire_after",
            "whole number of seconds",
        ),
        (json!({"expire_after": "0s"}), "expire_after", "1s or more"),
    ] {
        let e = with(patch.clone()).unwrap_err();
        assert_eq!(e.field.as_deref(), Some(field), "{patch}: {e}");
        assert!(e.message.contains(part), "{patch}: {e}");
    }
}

#[test]
fn test_an_enum_sensor_shows_the_label_of_the_rounded_index() {
    assert_eq!(enum_index(Some(1.4), 3), Some(1.0));
    assert_eq!(enum_index(Some(-0.4), 3), Some(0.0));
    for unknown in [Some(2.5), Some(-0.6), None] {
        assert_eq!(enum_index(unknown, 3), None, "{unknown:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_enum_sensor_publishes_labels_and_its_options_reach_discovery() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = json!({
        "id": "lux", "device_class": "enum", "expire_after": "60s", "force_update": true,
        "options": {"idle": true, "playing": "Playing", "paused": true}
    });
    let mut node = HassSensorNode::new(HassSensorNode::parse(&s).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "lux", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(discovery["device_class"], "enum");
    assert_eq!(discovery["options"], json!(["idle", "Playing", "paused"]));
    assert_eq!(discovery["expire_after"], 60);
    assert_eq!(discovery["force_update"], true);
    assert!(discovery.get("unit_of_measurement").is_none());

    let mut io = TestIo::for_node(&node);
    for (value, published) in [
        (1.2, &b"Playing"[..]),
        (0.9, b"Playing"),
        (2.0, b"paused"),
        (7.0, b"None"),
        (0.0, b"idle"),
    ] {
        io.set("value", value_frame(value));
        rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
        until(|| fake.on(STATE).last().map(Vec::as_slice) == Some(published)).await;
    }
    // 0.9 rounds to the option already shown: published once
    assert_eq!(fake.on(STATE).len(), 4, "{:?}", fake.on(STATE));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}
