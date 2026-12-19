//! HassButton and HassScene through the session port, on a fake session in a real resource
//! registry: a press is true for one pull, a retained command never presses.

use std::sync::Arc;

use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::{get_node_type, Node, NodeContext, TickContext};
use rasl_runtime::ResourceRegistry;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::mqtt::testing::FakeSession;
use crate::mqtt::SessionLease;
use crate::testutil::{Pushes, TICK};

const COMMAND: &str = "rasl/go/set";

async fn button(
    registry: &Arc<ResourceRegistry>,
    settings: serde_json::Value,
) -> (HassButtonNode, Arc<FakeSession>, SessionLease, NodeContext) {
    crate::mqtt::settings::tests::test_env();
    let mut node = HassButtonNode::new(HassButtonNode::parse(&settings).unwrap());
    let (fake, lease) = share_fake(registry, node.entity()).await;
    let ctx = context(registry, "go", &Pushes::new());
    node.start(&ctx).await.unwrap();
    (node, fake, lease, ctx)
}

/// Pull once and give the value `port` holds.
fn pull(node: &mut dyn Node, io: &mut TestIo, port: &str) -> f32 {
    rasl_graph::testing::pull(node, &TICK, io).unwrap();
    io.last(port).unwrap().payload().as_matrix().unwrap().data()[[0, 0]]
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
async fn test_a_press_is_true_for_one_pull_and_presses_between_pulls_count_once() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut node, fake, lease, ctx) =
        button(&registry, json!({"id": "go", "device_class": "restart"})).await;
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/button/rasl/go/config")[0]).unwrap();
    assert_eq!(discovery["command_topic"], COMMAND);
    assert_eq!(discovery["payload_press"], "PRESS");
    assert_eq!(discovery["device_class"], "restart");
    assert!(discovery.get("state_topic").is_none());

    let mut io = TestIo::for_node(&node);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 0.0);
    fake.peer_publish(COMMAND, b"PRESS", false);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 1.0);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 0.0);
    fake.peer_publish(COMMAND, b"PRESS", false);
    fake.peer_publish(COMMAND, b"PRESS", false);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 1.0);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 0.0);
    // Another payload does not press; nothing is ever published as state
    fake.peer_publish(COMMAND, b"ON", false);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 0.0);
    assert!(fake.on("rasl/go/state").is_empty());

    // A steady pull allocates nothing, pressed or not (publishing the test's copy does)
    for _ in 0..2 {
        // Warm both buffers up, as the runtime's are after its first pulls
        node.pull(&TICK, &mut io).unwrap();
        io.buffers_mut("pressed").unwrap().publish();
    }
    for press in [true, false, true] {
        if press {
            fake.peer_publish(COMMAND, b"PRESS", false);
        }
        let pulled = allocations(|| {
            node.pull(&TICK, &mut io).unwrap();
            // Published as the runtime does, keeping no history
            io.buffers_mut("pressed").unwrap().publish();
        });
        assert_eq!(pulled, 0, "{press}");
    }
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_retained_command_never_presses() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut node, fake, lease, ctx) = button(&registry, json!({"id": "go"})).await;
    fake.connect();
    fake.deliver(COMMAND, b"PRESS", true);
    let mut io = TestIo::for_node(&node);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 0.0);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_a_scene_is_activated_by_on() {
    crate::mqtt::settings::tests::test_env();
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = HassSceneNode::new(HassSceneNode::parse(&json!({"id": "movie"})).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "movie", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let discovery: serde_json::Value =
        serde_json::from_slice(&fake.on("homeassistant/scene/rasl/movie/config")[0]).unwrap();
    assert_eq!(discovery["payload_on"], "ON");
    assert!(discovery.get("state_topic").is_none() && discovery.get("device_class").is_none());
    let mut io = TestIo::for_node(&node);
    fake.peer_publish("rasl/movie/set", b"ON", false);
    assert_eq!(pull(&mut node, &mut io, "activated"), 1.0);
    assert_eq!(pull(&mut node, &mut io, "activated"), 0.0);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[test]
fn test_their_output_is_pulled_and_a_scene_takes_no_device_class() {
    crate::mqtt::settings::tests::test_env();
    for (alias, port) in [("HassButton", "pressed"), ("HassScene", "activated")] {
        let ty = get_node_type(alias).unwrap();
        let node = (ty.build)(&json!({"id": "p"})).unwrap();
        assert!(node.has_pull());
        assert!(!node.outputs().get(port).unwrap().pushed);
        assert_eq!(ty.kind, NodeKind::Source);
    }
    let e = HassSceneNode::parse(&json!({"id": "s", "device_class": "restart"})).unwrap_err();
    assert_eq!(e.field.as_deref(), Some("device_class"));
}

/// A button whose `pressed` feeds a CueStack's `go`, pulled in turn as the runtime pulls
/// them: each step pulls the button, hands its frame to the stack and pulls the stack.
struct ButtonIntoStack {
    button: HassButtonNode,
    button_io: TestIo,
    stack: Box<dyn Node>,
    stack_io: TestIo,
    n: u64,
}

impl ButtonIntoStack {
    fn new(button: HassButtonNode) -> Self {
        use rasl_nodes as _;
        let stack = (get_node_type("CueStack").unwrap().build)(
            &json!({"id": "stack", "cues": [{}, {}, {}]}),
        )
        .unwrap();
        let mut stack_io = TestIo::for_node(&*stack);
        for i in 0..3 {
            stack_io.set(
                &format!("cue{i}"),
                rasl_signal::Frame::new(
                    "look",
                    0.0,
                    rasl_signal::MatrixPayload::new(ndarray::Array2::from_elem((1, 1), i as f32)),
                ),
            );
        }
        Self {
            button_io: TestIo::for_node(&button),
            button,
            stack,
            stack_io,
            n: 0,
        }
    }

    /// One step, 0.1 s after the last; the stack's cue after it.
    fn step(&mut self) -> f32 {
        self.n += 1;
        let tick = TickContext::new(self.n, 0.1 * self.n as f64, 0.1, 0.1 * self.n as f64);
        rasl_graph::testing::pull(&mut self.button, &tick, &mut self.button_io).unwrap();
        let pressed = self.button_io.last("pressed").unwrap().clone();
        self.stack_io.set("go", pressed);
        rasl_graph::testing::pull(&mut *self.stack, &tick, &mut self.stack_io).unwrap();
        self.stack_io
            .last("cue")
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .data()[[0, 0]]
    }
}

#[tokio::test]
async fn test_a_press_right_after_a_press_still_reaches_an_edge_triggered_go() {
    let registry = Arc::new(ResourceRegistry::new());
    let (node, fake, lease, ctx) = button(&registry, json!({"id": "go"})).await;
    fake.connect();
    let mut rig = ButtonIntoStack::new(node);
    assert_eq!(rig.step(), 0.0);
    fake.peer_publish(COMMAND, b"PRESS", false);
    assert_eq!(rig.step(), 1.0, "the first press goes");
    // Pressed again before the next pull, while the output is still true: that pull
    // writes false, the next true, so the stack sees a second rising edge
    fake.peer_publish(COMMAND, b"PRESS", false);
    let cues: Vec<f32> = (0..3).map(|_| rig.step()).collect();
    assert_eq!(cues, [1.0, 2.0, 2.0], "two presses, two goes");
    let mut node = rig.button;
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_back_to_back_presses_are_true_false_true() {
    let registry = Arc::new(ResourceRegistry::new());
    let (mut node, fake, lease, ctx) = button(&registry, json!({"id": "go"})).await;
    fake.connect();
    let mut io = TestIo::for_node(&node);
    fake.peer_publish(COMMAND, b"PRESS", false);
    assert_eq!(pull(&mut node, &mut io, "pressed"), 1.0);
    fake.peer_publish(COMMAND, b"PRESS", false);
    let values: Vec<f32> = (0..3)
        .map(|_| pull(&mut node, &mut io, "pressed"))
        .collect();
    assert_eq!(values, [0.0, 1.0, 0.0]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}
