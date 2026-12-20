//! HassSelect: its pure option functions, and the node through the session port on a fake
//! session in a real resource registry.

use std::sync::Arc;

use rasl_graph::testing::TestIo;
use rasl_graph::{get_node_type, Node};
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::homeassistant::test_support::{pushed, until, value_frame, values};
use crate::testutil::{Pushes, TICK};

const DISCOVERY: &str = "homeassistant/select/rasl/mode/config";
const STATE: &str = "rasl/mode/state";
const COMMAND: &str = "rasl/mode/set";

fn settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "mode", "options": {"movie": true, "ambient": true, "party": true}})
}

fn options() -> Vec<String> {
    ["movie", "ambient", "party"].map(String::from).to_vec()
}

#[test]
fn test_a_payload_is_an_option_as_written() {
    assert_eq!(select_payload(b"ambient", &options()), Ok(1));
    for bad in [&b"Ambient"[..], b"", b"1", b"None"] {
        assert!(select_payload(bad, &options()).is_err(), "{bad:?}");
    }
}

#[test]
fn test_current_is_rounded_and_out_of_range_is_refused() {
    assert_eq!(select_index(0.4, 3), Ok(0));
    assert_eq!(select_index(1.5, 3), Ok(2));
    assert_eq!(select_index(-0.4, 3), Ok(0));
    for bad in [-0.6, 2.5, 3.0, f32::NAN, f32::INFINITY] {
        assert!(select_index(bad, 3).is_err(), "{bad}");
    }
}

#[test]
fn test_options_are_required_port_names_and_not_index() {
    for options in [
        json!([]),
        json!({"index": true}),
        json!(["a", "a"]),
        json!(["a-b"]),
    ] {
        let mut s = settings();
        s["options"] = options.clone();
        let e = HassSelectNode::parse(&s).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("options"), "{options}: {e}");
    }
    let mut s = settings();
    s.as_object_mut().unwrap().remove("options");
    assert!(HassSelectNode::parse(&s).is_err());
    let node = (get_node_type("HassSelect").unwrap().build)(&settings()).unwrap();
    let names: Vec<&str> = node.outputs().names().collect();
    assert_eq!(names, ["index", "movie", "ambient", "party"]);
    let inputs: Vec<&str> = node.inputs().names().collect();
    assert_eq!(inputs, ["current"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_commands_current_and_restore_drive_the_choice() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassSelectNode::new(HassSelectNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "mode", &pushes);
    node.start(&ctx).await.unwrap();
    // Initial: the first option
    let first = values(&[
        ("index", 0.0),
        ("movie", 1.0),
        ("ambient", 0.0),
        ("party", 0.0),
    ]);
    assert_eq!(pushed(&pushes), first);

    fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(discovery["options"], json!(["movie", "ambient", "party"]));
    assert_eq!(discovery["command_topic"], COMMAND);

    // A retained state restores it (an option since removed would be the first)
    fake.deliver(STATE, b"party", true);
    assert_eq!(pushed(&pushes)["index"], 2.0);
    assert_eq!(
        fake.on(STATE).last().map(Vec::as_slice),
        Some(&b"party"[..])
    );

    fake.peer_publish(COMMAND, b"ambient", false);
    let ambient = values(&[
        ("index", 1.0),
        ("movie", 0.0),
        ("ambient", 1.0),
        ("party", 0.0),
    ]);
    assert_eq!(pushed(&pushes), ambient);
    assert_eq!(
        fake.on(STATE).last().map(Vec::as_slice),
        Some(&b"ambient"[..])
    );
    fake.peer_publish(COMMAND, b"disco", false);
    assert_eq!(pushed(&pushes), ambient);

    // The graph selects by index; out of range is ignored
    let mut io = TestIo::for_node(&node);
    io.set("current", value_frame(5.0));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(pushed(&pushes), ambient);
    io.set("current", value_frame(-0.2));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last().map(Vec::as_slice) == Some(&b"movie"[..])).await;
    assert_eq!(pushed(&pushes), first);

    // A reload keeps the choice
    let mut again = HassSelectNode::new(HassSelectNode::parse(&settings()).unwrap());
    let pushes_again = Pushes::new();
    let ctx_again = context(&registry, "mode", &pushes_again);
    again.start(&ctx_again).await.unwrap();
    assert_eq!(pushed(&pushes_again), first);
    again.stop(&ctx_again).await.unwrap();
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_options_may_carry_labels_which_home_assistant_lists_sends_and_is_sent() {
    crate::mqtt::settings::tests::test_env();
    let s = json!({"id": "mode", "options": {"movie": "Movie night", "ambient": true}});
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassSelectNode::new(HassSelectNode::parse(&s).unwrap());
    let names: Vec<&str> = node.outputs().names().collect();
    assert_eq!(names, ["index", "movie", "ambient"]);
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "mode", &pushes);
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(discovery["options"], json!(["Movie night", "ambient"]));
    // The initial state is the first option's label
    assert_eq!(fake.on(STATE), [b"Movie night".to_vec()]);
    fake.peer_publish(COMMAND, b"ambient", false);
    assert_eq!(pushed(&pushes)["ambient"], 1.0);
    fake.peer_publish(COMMAND, b"Movie night", false);
    assert_eq!(pushed(&pushes)["movie"], 1.0);
    assert_eq!(fake.on(STATE).last().unwrap(), b"Movie night");
    // The port name is not what Home Assistant sends: refused
    fake.peer_publish(COMMAND, b"ambient", false);
    fake.peer_publish(COMMAND, b"movie", false);
    assert_eq!(pushed(&pushes)["ambient"], 1.0);
    node.stop(&ctx).await.unwrap();
    // A restart: the retained label restores it
    let mut again = HassSelectNode::new(HassSelectNode::parse(&s).unwrap());
    let restarted = Arc::new(ResourceRegistry::new());
    let (fake2, lease2) = share_fake(&restarted, again.entity()).await;
    let pushes2 = Pushes::new();
    let ctx2 = context(&restarted, "mode", &pushes2);
    again.start(&ctx2).await.unwrap();
    fake2.peer_publish(STATE, b"ambient", true);
    fake2.connect();
    assert_eq!(pushed(&pushes2)["index"], 1.0);
    assert_eq!(fake2.retained(STATE).as_deref(), Some(&b"ambient"[..]));
    again.stop(&ctx2).await.unwrap();
    lease2.release().await;
    lease.release().await;
    for bad in [
        json!({"movie": "Same", "ambient": "Same"}),
        json!({"movie": "ambient", "ambient": true}),
        json!({"movie": ""}),
        json!({"movie": 3}),
    ] {
        let mut s = s.clone();
        s["options"] = bad.clone();
        let e = HassSelectNode::parse(&s).unwrap_err();
        assert!(
            e.field.as_deref() == Some("options") || e.to_string().contains("label"),
            "{bad}: {e}"
        );
    }
}
