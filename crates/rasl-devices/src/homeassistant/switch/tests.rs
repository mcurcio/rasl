//! HassSwitch through the session port, on a fake session in a real resource registry:
//! commands, the `current` input, and restoring across a reload and a restart. The lifecycle
//! is [`ControlledNode`]'s, which the light's tests cover too; these cover what a `current`
//! input adds.

use std::sync::Arc;

use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::{get_node_type, Node, NodeContext, Wiring};
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake, wired_context};
use crate::homeassistant::test_support::{bool_frame, pushed, until, values};
use crate::mqtt::testing::FakeSession;
use crate::mqtt::SessionLease;
use crate::testutil::{Pushes, TICK};

const DISCOVERY: &str = "homeassistant/switch/rasl/fan/config";
const STATE: &str = "rasl/fan/state";
const COMMAND: &str = "rasl/fan/set";

fn settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "fan", "name": "Fan", "device_class": "outlet", "icon": "mdi:fan"})
}

struct Started {
    node: HassSwitchNode,
    fake: Arc<FakeSession>,
    lease: SessionLease,
    pushes: Arc<Pushes>,
    ctx: NodeContext,
    counts: crate::testutil::Counts,
}

async fn started(registry: &Arc<ResourceRegistry>) -> Started {
    started_wired(registry, &[]).await
}

/// A switch whose inputs `inputs` are connected (`current`, or none).
async fn started_wired(registry: &Arc<ResourceRegistry>, inputs: &[&str]) -> Started {
    let mut node = HassSwitchNode::new(HassSwitchNode::parse(&settings()).unwrap());
    let (fake, lease) = share_fake(registry, node.entity()).await;
    let pushes = Pushes::new();
    let (ctx, counts) = crate::testutil::counting(wired_context(registry, "fan", &pushes, inputs));
    node.start(&ctx).await.unwrap();
    Started {
        node,
        fake,
        lease,
        pushes,
        ctx,
        counts,
    }
}

impl Started {
    async fn stop(mut self) {
        self.node.stop(&self.ctx).await.unwrap();
        self.lease.release().await;
    }
}

#[test]
fn test_switch_payloads_are_on_and_off_only() {
    assert_eq!(switch_payload(b"ON"), Ok(true));
    assert_eq!(switch_payload(b"OFF"), Ok(false));
    for bad in [&b"on"[..], b"", b"1", b"None"] {
        assert!(switch_payload(bad).is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn test_discovery_names_its_topics_device_class_and_options() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    let discovery: serde_json::Value = serde_json::from_slice(&s.fake.on(DISCOVERY)[0]).unwrap();
    assert_eq!(discovery["command_topic"], COMMAND);
    assert_eq!(discovery["state_topic"], STATE);
    assert_eq!(discovery["device_class"], "outlet");
    assert_eq!(discovery["icon"], "mdi:fan");
    assert_eq!(
        (&discovery["payload_on"], &discovery["payload_off"]),
        (&json!("ON"), &json!("OFF"))
    );
    assert!(discovery.get("entity_category").is_none());
    assert!(discovery.get("enabled_by_default").is_none());
    // Initial: off, published at once so Home Assistant never shows unknown
    assert_eq!(pushed(&s.pushes), values(&[("on", 0.0)]));
    assert_eq!(s.fake.on(STATE), [b"OFF".to_vec()]);
    s.stop().await;
}

#[tokio::test]
async fn test_a_command_sets_the_output_and_is_echoed_retained() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake.peer_publish(COMMAND, b"ON", false);
    assert_eq!(pushed(&s.pushes), values(&[("on", 1.0)]));
    let echo = s.fake.published().into_iter().last().unwrap();
    assert_eq!(
        (echo.topic.as_str(), echo.payload.as_slice(), echo.retain),
        (STATE, &b"ON"[..], true)
    );
    // Unreadable: refused, nothing changes
    let batches = s.pushes.batches().len();
    s.fake.peer_publish(COMMAND, b"maybe", false);
    assert_eq!(s.pushes.batches().len(), batches);
    let refused = rasl_graph::NodeCount::Problem("hass_command_refused");
    assert_eq!(s.counts.get(refused), 1);
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_current_input_drives_the_state_so_home_assistant_shows_the_graph() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut s = started_wired(&registry, &["current"]).await;
    s.fake.connect();
    let mut io = TestIo::for_node(&s.node);

    io.set("current", bool_frame(true));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    // The initial state at connect, then the graph's
    until(|| s.fake.on(STATE) == [b"OFF".to_vec(), b"ON".to_vec()]).await;
    use rasl_graph::NodeCount::{FramesOffered, FramesSent};
    assert_eq!(
        (s.counts.get(FramesOffered), s.counts.get(FramesSent)),
        (1, 1)
    );
    assert_eq!(pushed(&s.pushes), values(&[("on", 1.0)]));

    // The same value again publishes nothing more
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(s.fake.on(STATE).len(), 2);

    // Home Assistant turns it off; the graph keeps saying on, so nothing changes until the
    // graph changes
    s.fake.peer_publish(COMMAND, b"OFF", false);
    assert_eq!(pushed(&s.pushes)["on"], 0.0);
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(pushed(&s.pushes)["on"], 0.0);

    io.set("current", bool_frame(false));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    io.set("current", bool_frame(true));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    until(|| s.fake.on(STATE).last() == Some(&b"ON".to_vec())).await;
    assert_eq!(pushed(&s.pushes)["on"], 1.0);
    s.stop().await;
}

/// With `current` connected the graph's first value is the state, whichever of it and the
/// broker's retained state comes first: `retained_first` puts the retained state before the
/// first pull.
async fn graph_wins(retained_first: bool) {
    let registry = Arc::new(ResourceRegistry::new());
    let mut s = started_wired(&registry, &["current"]).await;
    // Home Assistant's last setting, retained on the broker from before the restart
    s.fake.peer_publish(STATE, b"ON", true);
    let mut io = TestIo::for_node(&s.node);
    io.set("current", bool_frame(false));
    if retained_first {
        s.fake.connect();
        assert_eq!(
            pushed(&s.pushes)["on"],
            0.0,
            "the retained state is not restored"
        );
        rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    } else {
        rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        s.fake.connect();
    }
    // The graph's value taken: written (the start wrote the initial state first)
    until(|| s.pushes.batches().len() == 2).await;
    until(|| s.fake.retained(STATE).as_deref() == Some(&b"OFF"[..])).await;
    assert_eq!(pushed(&s.pushes)["on"], 0.0);
    assert!(
        s.fake.on(STATE).iter().all(|p| p == b"OFF"),
        "{:?}",
        s.fake.on(STATE)
    );

    // Home Assistant's command applies until the graph's next change
    s.fake.peer_publish(COMMAND, b"ON", false);
    assert_eq!(pushed(&s.pushes)["on"], 1.0);
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        pushed(&s.pushes)["on"],
        1.0,
        "the same graph value changes nothing"
    );
    io.set("current", bool_frame(true));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    io.set("current", bool_frame(false));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    until(|| pushed(&s.pushes)["on"] == 0.0).await;
    until(|| s.fake.retained(STATE).as_deref() == Some(&b"OFF"[..])).await;
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_with_current_connected_the_graph_wins_over_a_retained_state_that_came_first() {
    graph_wins(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_with_current_connected_the_graph_wins_over_a_retained_state_that_came_later() {
    graph_wins(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_with_current_connected_a_reload_takes_the_graph_s_value_not_the_session_s() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut s = started_wired(&registry, &["current"]).await;
    s.fake.connect();
    let mut io = TestIo::for_node(&s.node);
    io.set("current", bool_frame(false));
    rasl_graph::testing::pull(&mut s.node, &TICK, &mut io).unwrap();
    // The connect publishes the initial OFF; the second is the graph's value, taken. A
    // command sent before that would be overwritten by it
    until(|| s.fake.on(STATE) == [b"OFF", b"OFF"]).await;
    s.fake.peer_publish(COMMAND, b"ON", false);
    until(|| s.fake.retained(STATE).as_deref() == Some(&b"ON"[..])).await;

    // The new node does not take the session's ON: its outputs start at the initial state,
    // and the graph's first value (still off) becomes the state
    let mut node = HassSwitchNode::new(HassSwitchNode::parse(&settings()).unwrap());
    let pushes = Pushes::new();
    let ctx = wired_context(&registry, "fan", &pushes, &["current"]);
    node.start(&ctx).await.unwrap();
    assert_eq!(pushed(&pushes), values(&[("on", 0.0)]));
    let mut io = TestIo::for_node(&node);
    io.set("current", bool_frame(false));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| s.fake.retained(STATE).as_deref() == Some(&b"OFF"[..])).await;
    node.stop(&ctx).await.unwrap();
    s.stop().await;
}

#[tokio::test]
async fn test_a_retained_state_restores_it_and_a_reload_keeps_it() {
    let registry = Arc::new(ResourceRegistry::new());
    let s = started(&registry).await;
    s.fake.connect();
    s.fake.deliver(STATE, b"ON", true);
    assert_eq!(pushed(&s.pushes), values(&[("on", 1.0)]));

    // A reload: the new node starts on the same session and takes its memory at once
    let mut node = HassSwitchNode::new(HassSwitchNode::parse(&settings()).unwrap());
    let pushes = Pushes::new();
    let ctx = context(&registry, "fan", &pushes);
    node.start(&ctx).await.unwrap();
    assert_eq!(pushed(&pushes), values(&[("on", 1.0)]));
    assert_eq!(pushes.batches().len(), 1);
    node.stop(&ctx).await.unwrap();
    s.stop().await;
}

#[test]
fn test_it_reads_current_at_fps_only_while_connected() {
    let node = HassSwitchNode::new(HassSwitchNode::parse(&settings()).unwrap());
    assert!(node.has_pull());
    assert_eq!(node.pull_rate(&Wiring::default()), None);
    let mut wiring = Wiring::default();
    wiring.inputs.insert("current".into());
    assert_eq!(node.pull_rate(&wiring), Some(10.0));
    let ty = get_node_type("HassSwitch").unwrap();
    assert_eq!(ty.name, "HassSwitchNode");
    assert_eq!((ty.schema)()["properties"]["fps"]["default"], "10hz");
    assert_eq!(node.type_name(), "HassSwitchNode");
    assert!(node.outputs().get("on").unwrap().pushed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_steady_pull_allocates_nothing() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut s = started(&registry).await;
    let mut io = TestIo::for_node(&s.node);
    for value in [true, false] {
        io.set("current", bool_frame(value));
        let pulled = allocations(|| s.node.pull(&TICK, &mut io).unwrap());
        assert_eq!(pulled, 0, "a pull that hands a change on");
        let pulled = allocations(|| s.node.pull(&TICK, &mut io).unwrap());
        assert_eq!(pulled, 0, "a pull that does not");
    }
    s.stop().await;
}
