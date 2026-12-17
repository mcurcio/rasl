//! DdpSink: any matrix sent as bytes, clip(0..1) x 255 (`tests/devices/ddp/test_sink.py`).
//!
//! The Python tests build a config and tick a runtime; the config loader, runtime and colour
//! conversion are other streams, so these drive the node directly with `TestIo` and send
//! to a loopback socket. The colour cases (`test_an_oklab_colour_arrives_as_its_srgb_bytes`,
//! `test_a_color_correction_at_gamma_1_drives_it_as_it_is`,
//! `test_colours_of_two_models_merged_into_the_port_each_arrive_as_srgb`) test the graph's
//! `device_model` conversion and wait for the integration pass.

use std::time::Duration;

use ndarray::Array2;
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{get_node_type, Node, TickContext, Wiring};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

use super::{DdpSinkConfig, DdpSinkNode};
use crate::testutil::Device;

const TICK: TickContext = TickContext {
    tick: 0,
    t: 0.0,
    dt: 0.0,
    wall_time: 0.0,
};

fn bytes(levels: &[f32]) -> Vec<u8> {
    levels
        .iter()
        .map(|&v| crate::common::level_byte(v))
        .collect()
}

fn frame(rows: usize, cols: usize, values: &[f32]) -> Frame {
    Frame::new(
        "src",
        0.0,
        MatrixPayload::new(Array2::from_shape_vec((rows, cols), values.to_vec()).unwrap()),
    )
}

/// The data bytes of every datagram one pull of `input` sends, through a loopback socket.
async fn sent(mut settings: serde_json::Value, input: Frame) -> (DdpSinkNode, Vec<Vec<u8>>) {
    let device = Device::new();
    settings["id"] = json!("leds");
    settings["target"] = json!("127.0.0.1");
    let mut node =
        DdpSinkNode::new(DdpSinkConfig::parse(&settings).unwrap()).with_port(device.addr().port());
    let ctx = test_context("leds", Wiring::default());
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    let port = node.inputs().names().next().unwrap().to_string();
    io.set(&port, input);
    node.pull(&TICK, &mut io).unwrap();
    let datagrams = device.drain(Duration::from_millis(30));
    node.stop(&ctx).await.unwrap();
    (
        node,
        datagrams.into_iter().map(|d| d[10..].to_vec()).collect(),
    )
}

#[tokio::test]
async fn test_a_plain_matrix_is_sent_raw() {
    // 4-wide
    let levels = [1.2, 0.5, -0.1, 0.3, 0.25, 0.75, 1.0, 0.0];
    let (_, datagrams) = sent(json!({}), frame(2, 4, &levels)).await;
    assert_eq!(datagrams, vec![bytes(&levels)]);
    // flat
    let levels = [0.1, 0.2, 0.3, 0.4, 0.5];
    let (_, datagrams) = sent(json!({}), frame(5, 1, &levels)).await;
    assert_eq!(datagrams, vec![bytes(&levels)]);
}

#[tokio::test]
async fn test_rgb_and_plain_rows_pass_through_unchanged() {
    // plain; the color-rgb and literal-rgb cases need rasl-color and the literal node
    let levels = [1.2, 0.5, -0.1, 0.25, 0.75, 1.0];
    let (node, datagrams) = sent(json!({}), frame(2, 3, &levels)).await;
    assert_eq!(datagrams, vec![bytes(&levels)]);
    assert_eq!(node.stats(), (1, 0));
}

#[tokio::test]
async fn max_count_cuts_the_frame_to_that_many_elements() {
    let levels = [0.5; 12];
    let (_, datagrams) = sent(json!({"max_count": 2}), frame(4, 3, &levels)).await;
    assert_eq!(datagrams, vec![vec![127u8; 6]]);
}

#[tokio::test]
async fn a_max_count_too_large_to_multiply_sends_the_whole_frame() {
    let levels = [0.5; 12];
    let (_, datagrams) = sent(json!({"max_count": u64::MAX}), frame(4, 3, &levels)).await;
    assert_eq!(datagrams, vec![vec![127u8; 12]]);
}

#[tokio::test]
async fn a_named_input_port_is_the_one_read() {
    let (node, datagrams) = sent(
        json!({"input_port": "pixels"}),
        frame(1, 3, &[1.0, 0.0, 1.0]),
    )
    .await;
    assert_eq!(node.inputs().names().collect::<Vec<_>>(), vec!["pixels"]);
    assert_eq!(datagrams, vec![vec![255, 0, 255]]);
}

#[tokio::test]
async fn no_frame_sends_nothing() {
    let device = Device::new();
    let config = DdpSinkConfig::parse(&json!({"id": "leds", "target": "127.0.0.1"})).unwrap();
    let mut node = DdpSinkNode::new(config).with_port(device.addr().port());
    let ctx = test_context("leds", Wiring::default());
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    node.pull(&TICK, &mut io).unwrap();
    assert!(device.drain(Duration::from_millis(20)).is_empty());
}

#[test]
fn it_registers_by_both_python_names_and_drives_at_fps() {
    for name in ["DdpSink", "DdpSinkNode"] {
        let ty = get_node_type(name).unwrap();
        assert_eq!(ty.name, "DdpSinkNode");
        let node = (ty.build)(&json!({"id": "leds", "target": "10.0.0.1", "fps": "30hz"})).unwrap();
        assert_eq!(node.pull_rate(&Wiring::default()), Some(30.0));
        assert!(node.outputs().is_empty());
    }
}

#[test]
fn bad_settings_are_refused_with_pythons_words() {
    let ty = get_node_type("DdpSink").unwrap();
    let error = (ty.build)(&json!({"id": "leds"})).err().unwrap();
    assert!(error.message.contains("target"), "{}", error.message);
    let error = (ty.build)(&json!({"id": "leds", "target": "x", "fps": "1001hz"}))
        .err()
        .unwrap();
    assert_eq!(error.message, "Value error, fps too high (max 1000hz)");
    let error = (ty.build)(&json!({"id": "leds", "target": "x", "max_count": 0}))
        .err()
        .unwrap();
    assert_eq!(error.message, "Input should be greater than or equal to 1");
}

#[test]
fn the_schema_lists_every_setting() {
    let schema = (get_node_type("DdpSink").unwrap().schema)();
    let props: Vec<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        props,
        vec![
            "id",
            "metadata",
            "max_consecutive_errors",
            "kind",
            "input_port",
            "target",
            "fps",
            "max_count",
            "push_every_packet"
        ]
    );
    assert_eq!(schema["required"], json!(["id", "target"]));
    assert_eq!(schema["properties"]["fps"]["default"], json!("20hz"));
    assert_eq!(
        schema["properties"]["fps"]["anyOf"][1]["format"],
        json!("rasl-frequency")
    );
}
