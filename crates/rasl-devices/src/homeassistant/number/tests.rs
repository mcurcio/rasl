//! HassNumber: its pure value functions and settings checks, and the node through the session
//! port on a fake session in a real resource registry.

use std::sync::Arc;

use rasl_graph::testing::TestIo;
use rasl_graph::Node;
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::homeassistant::test_support::{pushed, until, value_frame, values};
use crate::testutil::{Pushes, TICK};

const DISCOVERY: &str = "homeassistant/number/rasl/speed/config";
const STATE: &str = "rasl/speed/state";
const COMMAND: &str = "rasl/speed/set";

fn settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "speed", "min": 0, "max": 2, "step": 0.1, "mode": "slider", "unit_of_measurement": "x", "initial": 1})
}

#[test]
fn test_payloads_are_decimal_text() {
    assert_eq!(number_payload(b"12"), Ok(12.0));
    assert_eq!(number_payload(b" 0.25 "), Ok(0.25));
    for bad in [&b""[..], b"None", b"nan", b"inf", b"1,5"] {
        assert!(number_payload(bad).is_err(), "{bad:?}");
    }
    assert_eq!(encode_number(12.0), b"12");
    assert_eq!(encode_number(0.25), b"0.25");
    assert_eq!(widen(0.1), 0.1);
}

#[test]
fn test_settings_are_checked() {
    for (patch, field) in [
        (json!({"max": -1}), "max"),
        (json!({"step": 0.0001}), "step"),
        (json!({"initial": 3}), "initial"),
        (json!({"unit_of_measurement": ""}), "unit_of_measurement"),
        (json!({"device_class": "Temp"}), "device_class"),
        (json!({"mode": "dial"}), "mode"),
    ] {
        let mut s = settings();
        for (k, v) in patch.as_object().unwrap() {
            s[k] = v.clone();
        }
        let e = HassNumberNode::parse(&s).unwrap_err();
        assert_eq!(e.field.as_deref(), Some(field), "{patch}: {e}");
    }
    let mut s = settings();
    s.as_object_mut().unwrap().remove("min");
    assert!(HassNumberNode::parse(&s).is_err(), "min is required");
    // initial defaults to min
    let mut s = settings();
    s.as_object_mut().unwrap().remove("initial");
    let (_, _, number) = HassNumberNode::parse(&s).unwrap();
    assert_eq!(number.initial(), 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_commands_are_clamped_and_current_sets_the_value() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassNumberNode::new(HassNumberNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "speed", &pushes);
    node.start(&ctx).await.unwrap();
    assert_eq!(pushed(&pushes), values(&[("value", 1.0)]));
    fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(
        (
            &discovery["min"],
            &discovery["max"],
            &discovery["step"],
            &discovery["mode"]
        ),
        (&json!(0.0), &json!(2.0), &json!(0.1), &json!("slider"))
    );
    assert_eq!(discovery["unit_of_measurement"], "x");

    fake.peer_publish(COMMAND, b"1.5", false);
    assert_eq!(pushed(&pushes), values(&[("value", 1.5)]));
    assert_eq!(fake.on(STATE).last().map(Vec::as_slice), Some(&b"1.5"[..]));
    // Outside the range: clamped (and logged)
    fake.peer_publish(COMMAND, b"7", false);
    assert_eq!(pushed(&pushes), values(&[("value", 2.0)]));
    assert_eq!(fake.on(STATE).last().map(Vec::as_slice), Some(&b"2"[..]));
    // Not a number: refused
    let batches = pushes.batches().len();
    fake.peer_publish(COMMAND, b"fast", false);
    assert_eq!(pushes.batches().len(), batches);

    let mut io = TestIo::for_node(&node);
    io.set("current", value_frame(0.1));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last().map(Vec::as_slice) == Some(&b"0.1"[..])).await;
    assert_eq!(pushed(&pushes), values(&[("value", 0.1)]));
    io.set("current", value_frame(-4.0));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last().map(Vec::as_slice) == Some(&b"0"[..])).await;

    // A reload keeps the value; a retained value outside a new range is clamped
    node.stop(&ctx).await.unwrap();
    let mut s = settings();
    s["min"] = json!(0.5);
    let mut again = HassNumberNode::new(HassNumberNode::parse(&s).unwrap());
    let pushes_again = Pushes::new();
    let ctx_again = context(&registry, "speed", &pushes_again);
    again.start(&ctx_again).await.unwrap();
    assert_eq!(pushed(&pushes_again), values(&[("value", 0.5)]));
    again.stop(&ctx_again).await.unwrap();
    lease.release().await;
}
