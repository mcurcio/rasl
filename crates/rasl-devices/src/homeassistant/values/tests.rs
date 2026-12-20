//! MqttIn and MqttOut: the messages (pure), and both nodes through the session port on a fake
//! session in a real resource registry.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ndarray::{array, Array2};
use rasl_graph::testing::{alloc::allocations, TestIo};
use rasl_graph::{get_node_type, Node, Wiring};
use rasl_runtime::ResourceRegistry;
use rasl_signal::Frame;
use serde_json::json;

use super::*;
use crate::homeassistant::light::tests::{context, share_fake};
use crate::homeassistant::test_support::until;
use crate::testutil::{Pushes, TICK};

const STATE: &str = "rasl/mix/state";
const SET: &str = "rasl/mix/set";

fn in_settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "mix", "size": 3})
}

fn out_settings() -> serde_json::Value {
    crate::mqtt::settings::tests::test_env();
    json!({"id": "mix"})
}

/// The values last pushed on `values`.
fn pushed_values(pushes: &Pushes) -> Vec<f32> {
    let frame = pushes
        .frames()
        .into_iter()
        .rfind(|(port, _)| port == VALUES)
        .expect("values were pushed")
        .1;
    let data = frame.payload().as_matrix().unwrap().data().clone();
    assert_eq!(data.nrows(), 1);
    data.iter().copied().collect()
}

#[test]
fn test_values_encode_as_a_json_array_with_null_for_not_finite() {
    assert_eq!(encode_values(&[0.1, 3.0, -2.5]), b"[0.1,3,-2.5]");
    assert_eq!(
        encode_values(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0]),
        b"[null,null,null,1]"
    );
    assert_eq!(encode_values(&[]), b"[]");
    // What it writes reads back bit for bit
    let values = [0.1_f32, 1e-7, 123_456.79, -0.0];
    let back = decode_values(&encode_values(&values), 4).unwrap();
    for (a, b) in values.iter().zip(&back) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
}

#[test]
fn test_only_an_array_of_exactly_size_finite_numbers_is_read() {
    assert_eq!(decode_values(b"[1, 0.5, -2]", 3).unwrap(), [1.0, 0.5, -2.0]);
    for payload in [
        &b"[1, 2]"[..],
        b"[1, 2, 3, 4]",
        b"[1, null, 3]",
        b"[1, \"2\", 3]",
        b"[1, 2, 1e39]",
        b"[1, 2, 1e400]",
        b"[1, 2, NaN]",
        b"{\"a\": 1}",
        b"3",
        b"not json",
    ] {
        assert!(
            decode_values(payload, 3).is_err(),
            "{}",
            String::from_utf8_lossy(payload)
        );
    }
}

#[test]
fn test_a_nan_equals_itself_so_an_unchanged_vector_is_not_published_again() {
    assert_eq!(FloatVector(vec![f32::NAN]), FloatVector(vec![f32::NAN]));
    assert_ne!(FloatVector(vec![1.0]), FloatVector(vec![1.0, 1.0]));
}

#[test]
fn test_settings_are_checked_and_neither_has_discovery_settings() {
    for size in [0, 1025] {
        let mut s = in_settings();
        s["size"] = json!(size);
        let e = MqttInNode::parse(&s).unwrap_err();
        assert_eq!(e.field.as_deref(), Some("size"), "{size}: {e}");
    }
    let e = MqttInNode::parse(&json!({"id": "mix"})).unwrap_err();
    assert!(e.to_string().contains("size"), "{e}");
    for name in ["name", "icon", "discovery_prefix", "entity_category"] {
        let mut s = in_settings();
        s[name] = json!("x");
        assert_eq!(
            MqttInNode::parse(&s).unwrap_err().field.as_deref(),
            Some(name)
        );
        let mut s = out_settings();
        s[name] = json!("x");
        assert_eq!(
            MqttOutNode::parse(&s).unwrap_err().field.as_deref(),
            Some(name)
        );
    }
    let mut s = in_settings();
    s["object_id"] = json!("a/b");
    assert_eq!(
        MqttInNode::parse(&s).unwrap_err().field.as_deref(),
        Some("object_id")
    );
    let schema = (get_node_type("MqttIn").unwrap().schema)();
    let properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    assert!(properties.iter().any(|p| *p == "object_id"));
    assert!(!properties.iter().any(|p| *p == "name"));
    let schema = (get_node_type("MqttOut").unwrap().schema)();
    assert_eq!(schema["properties"]["fps"]["default"], "10hz");
    let node = MqttOutNode::new(MqttOutNode::parse(&out_settings()).unwrap());
    assert_eq!(node.pull_rate(&Wiring::default()), Some(10.0));
}

#[test]
fn test_mqtt_in_s_output_is_1_by_size_and_pushed() {
    let node = (get_node_type("MqttIn").unwrap().build)(&in_settings()).unwrap();
    let spec = node.outputs().get(VALUES).unwrap();
    assert!(spec.pushed);
    assert_eq!(spec.count, rasl_graph::CountSpec::Fixed(1));
    assert_eq!(spec.components, Some(3));
    assert!(node.inputs().is_empty());
}

/// A subscriber that counts warnings.
struct Warnings(Arc<AtomicUsize>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn test_mqtt_in_takes_a_vector_echoes_it_and_refuses_a_wrong_one_logging_a_run_once() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = MqttInNode::new(MqttInNode::parse(&in_settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "mix", &pushes);
    node.start(&ctx).await.unwrap();
    assert_eq!(pushed_values(&pushes), [0.0, 0.0, 0.0]);
    fake.connect();
    // No discovery: only rasl's status on connect, and no state of its own yet
    let topics: Vec<String> = fake.published().into_iter().map(|p| p.topic).collect();
    assert_eq!(topics, ["rasl/status"]);
    let filters: Vec<String> = fake.filters().into_iter().collect();
    assert_eq!(filters, ["rasl/mix/set", STATE, "rasl/status"]);

    fake.peer_publish(SET, b"[0.25, 1, -3]", false);
    assert_eq!(pushed_values(&pushes), [0.25, 1.0, -3.0]);
    let echoed = fake.published().into_iter().last().unwrap();
    assert_eq!(
        (
            echoed.topic.as_str(),
            echoed.retain,
            echoed.payload.as_slice()
        ),
        (STATE, true, &b"[0.25,1,-3]"[..])
    );

    // Wrong length, not finite, not an array: refused, nothing written or published, and
    // the run of refusals is logged once; a good message ends the run
    let warnings = Arc::new(AtomicUsize::new(0));
    let (published, batches) = (fake.published().len(), pushes.batches().len());
    tracing::subscriber::with_default(Warnings(Arc::clone(&warnings)), || {
        fake.peer_publish(SET, b"[1, 2]", false);
        fake.peer_publish(SET, b"[1, 2, 3, 4]", false);
        fake.peer_publish(SET, b"[1, null, 3]", false);
        fake.peer_publish(SET, b"1", false);
    });
    assert_eq!(fake.published().len(), published);
    assert_eq!(pushes.batches().len(), batches);
    assert_eq!(warnings.load(Ordering::SeqCst), 1);
    tracing::subscriber::with_default(Warnings(Arc::clone(&warnings)), || {
        fake.peer_publish(SET, b"[1, 2, 3]", false);
        fake.peer_publish(SET, b"[1]", false);
    });
    assert_eq!(warnings.load(Ordering::SeqCst), 2);
    assert_eq!(pushed_values(&pushes), [1.0, 2.0, 3.0]);

    // A restart takes the retained state back, and publishes what it took
    node.stop(&ctx).await.unwrap();
    let mut node = MqttInNode::new(MqttInNode::parse(&in_settings()).unwrap());
    let pushes = Pushes::new();
    let ctx = context(&registry, "mix", &pushes);
    node.start(&ctx).await.unwrap();
    assert_eq!(pushed_values(&pushes), [1.0, 2.0, 3.0]);
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test]
async fn test_mqtt_in_restores_from_the_broker_s_retained_state() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = MqttInNode::new(MqttInNode::parse(&in_settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let pushes = Pushes::new();
    let ctx = context(&registry, "mix", &pushes);
    node.start(&ctx).await.unwrap();
    fake.connect();
    // A retained state of the wrong length (size changed) is not taken
    fake.deliver(STATE, b"[9, 9]", true);
    assert_eq!(pushed_values(&pushes), [0.0, 0.0, 0.0]);
    fake.deliver(STATE, b"[4, 5, 6]", true);
    assert_eq!(pushed_values(&pushes), [4.0, 5.0, 6.0]);
    assert_eq!(fake.on(STATE).last().unwrap(), b"[4,5,6]");
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

fn matrix_frame(data: Array2<f32>) -> Frame {
    Frame::new("t", 0.0, rasl_signal::MatrixPayload::new(data))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_mqtt_out_publishes_the_matrix_row_by_row_on_change_and_every_connect() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut node = MqttOutNode::new(MqttOutNode::parse(&out_settings()).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "mix", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let topics: Vec<String> = fake.published().into_iter().map(|p| p.topic).collect();
    assert_eq!(
        topics,
        ["rasl/status"],
        "no discovery, no state before a frame"
    );
    assert!(fake.filters().iter().all(|f| f == "rasl/status"));

    let mut io = TestIo::for_node(&node);
    io.set(VALUES, matrix_frame(array![[1.0, 2.0], [3.0, f32::NAN]]));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE) == [b"[1,2,3,null]".to_vec()]).await;
    // Unchanged (a NaN included): not published again
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    io.set(VALUES, matrix_frame(array![[0.5]]));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| fake.on(STATE).last() == Some(&b"[0.5]".to_vec())).await;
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
    assert_eq!(topics, ["rasl/status", STATE]);

    // Once every mailbox slot holds a buffer this wide, a pull allocates nothing
    for v in [1.0, 2.0, 3.0, 4.0] {
        io.set(VALUES, matrix_frame(array![[v, v]]));
        rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
        until(|| fake.on(STATE).last() == Some(&encode_values(&[v, v]))).await;
    }
    io.set(VALUES, matrix_frame(array![[7.0, 8.0]]));
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that hands a change on");
    let pulled = allocations(|| node.pull(&TICK, &mut io).unwrap());
    assert_eq!(pulled, 0, "a pull that does not");
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_mqtt_out_with_retain_false_publishes_not_retained() {
    let registry = Arc::new(ResourceRegistry::new());
    let mut settings = out_settings();
    settings["retain"] = json!(false);
    let mut node = MqttOutNode::new(MqttOutNode::parse(&settings).unwrap());
    let (fake, lease) = share_fake(&registry, node.entity()).await;
    let ctx = context(&registry, "mix", &Pushes::new());
    node.start(&ctx).await.unwrap();
    fake.connect();
    let mut io = TestIo::for_node(&node);
    io.set(VALUES, matrix_frame(array![[1.0]]));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    until(|| !fake.on(STATE).is_empty()).await;
    assert!(fake
        .published()
        .iter()
        .filter(|p| p.topic == STATE)
        .all(|p| !p.retain));
    node.stop(&ctx).await.unwrap();
    lease.release().await;
}

#[test]
fn test_two_nodes_on_one_object_id_are_warned_across_kinds() {
    use rasl_graph::GraphBuilder;
    let mut builder = GraphBuilder::new();
    for (ty, config) in [
        (
            "MqttIn",
            json!({"id": "a", "size": 1, "object_id": "shared"}),
        ),
        ("MqttOut", json!({"id": "b", "object_id": "shared"})),
    ] {
        crate::mqtt::settings::tests::test_env();
        let node = (get_node_type(ty).unwrap().build)(&config).unwrap();
        builder.add_node(node).unwrap();
    }
    builder
        .connect("a", VALUES, "b", VALUES, None, None, 1, None)
        .unwrap();
    let mut plan = builder.build(false).unwrap();
    plan.set_node_info(
        "a",
        "MqttIn",
        json!({"id": "a", "size": 1, "object_id": "shared"}),
    );
    plan.set_node_info("b", "MqttOut", json!({"id": "b", "object_id": "shared"}));
    let warnings = entity_conflicts(&plan, &["a", "b"]);
    assert!(
        warnings
            .iter()
            .any(|w| w.code == "rasl/ha-object-id" && w.node_id == "b"),
        "{warnings:?}"
    );
}
