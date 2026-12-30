//! LifxSink. Python has no LIFX tests; these check the row scaling against Python's own
//! `_row_to_lifx_color` (`tests/fixtures/oracle.json`) and the row-to-target rules.

use std::time::Duration;

use ndarray::Array2;
use rasl_graph::testing::TestIo;
use rasl_graph::{get_node_type, Node};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

use super::{LifxSinkConfig, LifxSinkNode};
use crate::lifx::client::{encode_set_color_packet, SetColor};
use crate::testutil::{closed_port, Device, TICK};

#[test]
fn rows_scale_to_lifx_units_as_python_does() {
    let oracle: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/oracle.json")).unwrap();
    for case in oracle["lifx_rows"].as_array().unwrap() {
        let row: Vec<f32> = case["row"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap() as f32)
            .collect();
        let expected: Vec<u16> = case["hsbk"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u16)
            .collect();
        assert_eq!(
            LifxSinkNode::row_to_lifx_color(&row).unwrap().to_vec(),
            expected,
            "{row:?}"
        );
    }
    assert_eq!(LifxSinkNode::row_to_lifx_color(&[0.0; 3]), None);
}

fn sink(targets: &[&Device]) -> LifxSinkNode {
    let target: Vec<String> = targets
        .iter()
        .map(|d| format!("127.0.0.1:{}", d.addr().port()))
        .collect();
    LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": target.join(","), "check": "off"}))
            .unwrap(),
    )
    .unwrap()
}

fn hsbk(rows: &[[f32; 4]]) -> MatrixPayload {
    let data = Array2::from_shape_vec((rows.len(), 4), rows.concat()).unwrap();
    rasl_color::new_color(&rasl_color::HSBK, data, None).unwrap()
}

async fn pull(node: &mut LifxSinkNode, payload: MatrixPayload) {
    let mut io = TestIo::for_node(node);
    io.disconnect("enabled");
    io.set("color", Frame::new("src", 0.0, payload));
    rasl_graph::testing::pull(node, &TICK, &mut io).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_row_goes_to_every_target_and_rows_match_targets_one_to_one() {
    let (a, b) = (Device::new(), Device::new());
    let mut node = sink(&[&a, &b]);
    let ctx = crate::testutil::io_context("l");
    node.start(&ctx).await.unwrap();
    pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
    let expect = |sequence: u8, raw: &[u8]| {
        let color = SetColor {
            hue: 32768,
            saturation: 32768,
            brightness: 32768,
            kelvin: 5250,
            duration_ms: 0,
        };
        assert_eq!(
            &raw[24..],
            &encode_set_color_packet(0, sequence, None, color)[24..]
        );
    };
    expect(0, &a.recv());
    expect(0, &b.recv());
    pull(&mut node, hsbk(&[[0.0; 4], [1.0; 4], [0.5; 4]])).await;
    assert!(
        a.drain(Duration::from_millis(20)).is_empty(),
        "3 rows for 2 targets is dropped"
    );
    node.stop(&ctx).await.unwrap();
}

#[test]
fn a_target_list_with_no_address_is_refused() {
    let ty = get_node_type("LifxSink").unwrap();
    let e = (ty.build)(&json!({"id": "l", "target": " , "}))
        .err()
        .unwrap();
    assert_eq!(e.message, "target must include at least one IP address");
    let e = (ty.build)(&json!({"id": "l", "target": "10.0.0.1", "duration_ms": 60001}))
        .err()
        .unwrap();
    assert_eq!(e.message, "Input should be less than or equal to 60000");
}

#[test]
fn an_rgb_matrix_is_converted_to_lifx_units_with_its_own_hue_and_saturation() {
    let rgb = MatrixPayload::new(
        Array2::from_shape_vec((2, 3), vec![1.0, 0.0, 0.0, 0.2, 0.4, 0.9]).unwrap(),
    );
    let hsbk = super::to_hsbk(&rgb).unwrap();
    let got: Vec<[u16; 4]> = hsbk
        .data()
        .rows()
        .into_iter()
        .map(|r| LifxSinkNode::row_to_lifx_color(&r.to_vec()).unwrap())
        .collect();
    assert_eq!(
        got,
        vec![[0, 65535, 65535, 6600], [40569, 50972, 58982, 6600]]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nan_component_fails_the_pull_as_python_does() {
    let device = Device::new();
    let mut node = sink(&[&device]);
    let ctx = crate::testutil::io_context("l");
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.disconnect("enabled");
    io.set(
        "color",
        Frame::new("src", 0.0, hsbk(&[[f32::NAN, 0.5, 0.5, 0.5]])),
    );
    let e = rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap_err();
    assert!(
        e.to_string()
            .contains("cannot convert float NaN to integer"),
        "{e}"
    );
    assert!(device.drain(Duration::from_millis(20)).is_empty());
    node.stop(&ctx).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_port_out_of_range_fails_only_that_target_at_start() {
    let device = Device::new();
    let target = format!("127.0.0.1:70000,127.0.0.1:{}", device.addr().port());
    let mut node = LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": target, "check": "off"})).unwrap(),
    )
    .unwrap();
    let ctx = crate::testutil::io_context("l");
    node.start(&ctx).await.unwrap();
    assert_eq!(node.targets, 1);
    pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
    assert_eq!(device.arrived(Duration::from_millis(20)).len(), 1);
    node.stop(&ctx).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_errors_are_logged_at_most_once_per_interval_and_the_frame_does_not_count_as_sent() {
    let mut node = LifxSinkNode::new(
        LifxSinkConfig::parse(
            &json!({"id": "l", "target": format!("127.0.0.1:{}", closed_port()), "check": "off"}),
        )
        .unwrap(),
    )
    .unwrap();
    let (ctx, counts) = crate::testutil::counting(crate::testutil::io_context("l"));
    node.start(&ctx).await.unwrap();
    // Pulls further apart than the task's poll, so none is merged into the next
    for _ in 0..5 {
        pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // Linux reports the port unreachable on a later send of the connected socket
    assert_eq!(node.events.count("lifx_send_failed"), 1);
    let failed = counts.get(rasl_graph::NodeCount::Problem("lifx_send_failed"));
    assert!(failed > 0);
    assert_eq!(node.stats(), (5 - failed, failed));
    node.stop(&ctx).await.unwrap();
}

/// One target of two takes the frame and the other's socket reports an error: not sent whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_one_of_its_targets_did_not_take_does_not_count_as_sent() {
    use rasl_graph::NodeCount;
    let bulb = Device::new();
    let target = format!(
        "127.0.0.1:{},127.0.0.1:{}",
        bulb.addr().port(),
        closed_port()
    );
    let mut node = LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": target, "check": "off"})).unwrap(),
    )
    .unwrap();
    let (ctx, counts) = crate::testutil::counting(crate::testutil::io_context("l"));
    node.start(&ctx).await.unwrap();
    for _ in 0..4 {
        pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(bulb.arrived(Duration::from_millis(30)).len(), 4);
    let failed = counts.get(NodeCount::Problem("lifx_send_failed"));
    assert!(failed > 0);
    assert_eq!(counts.get(NodeCount::FramesOffered), 4);
    assert_eq!(counts.get(NodeCount::FramesSent), 4 - failed);
    node.stop(&ctx).await.unwrap();
}

/// Answer the first GetVersion `device` receives with StateVersion for product `pid`.
fn answer_version(device: &Device, pid: u32) {
    let (asked, from) = device.recv_from();
    assert_eq!(asked.len(), 36, "a GetVersion first");
    let source = u32::from_le_bytes(asked[4..8].try_into().unwrap());
    let mut reply = crate::lifx::version::encode_get_version(source, 0, None);
    reply[0..2].copy_from_slice(&48u16.to_le_bytes());
    reply[32..34].copy_from_slice(&33u16.to_le_bytes());
    for v in [1u32, pid, 0] {
        reply.extend_from_slice(&v.to_le_bytes());
    }
    device.send_to(&reply, from);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn under_refuse_a_multizone_target_is_dropped_and_the_others_go_on() {
    let (strip, bulb) = (Device::new(), Device::new());
    let target = format!(
        "127.0.0.1:{},127.0.0.1:{}",
        strip.addr().port(),
        bulb.addr().port()
    );
    let mut node = LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": target, "check": "refuse"})).unwrap(),
    )
    .unwrap();
    let (ctx, counts) = crate::testutil::counting(crate::testutil::io_context("l"));
    node.start(&ctx).await.unwrap();
    // 31 is LIFX Z (multizone), 1 the Original (one colour)
    answer_version(&strip, 31);
    answer_version(&bulb, 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
    assert!(strip.drain(Duration::from_millis(30)).is_empty(), "refused");
    assert_eq!(bulb.arrived(Duration::from_millis(30)).len(), 1);
    // Every target that is not refused took it
    assert_eq!(counts.get(rasl_graph::NodeCount::FramesSent), 1);
    node.stop(&ctx).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn under_warn_a_failing_target_still_gets_its_colour() {
    let strip = Device::new();
    let target = format!("127.0.0.1:{}", strip.addr().port());
    let mut node =
        LifxSinkNode::new(LifxSinkConfig::parse(&json!({"id": "l", "target": target})).unwrap())
            .unwrap();
    let ctx = crate::testutil::io_context("l");
    node.start(&ctx).await.unwrap();
    answer_version(&strip, 31);
    tokio::time::sleep(Duration::from_millis(50)).await;
    pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
    assert_eq!(strip.arrived(Duration::from_millis(30)).len(), 1);
    node.stop(&ctx).await.unwrap();
}

/// `enabled` as a bool frame.
fn flag(on: bool) -> Frame {
    let data = Array2::from_elem((1, 1), if on { 1.0 } else { 0.0 });
    let payload =
        MatrixPayload::of_type(&rasl_signal::BOOL, data, rasl_signal::Tags::default()).unwrap();
    Frame::new("switch", 0.0, payload)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_enabled_is_off_or_unknown_nothing_is_sent_or_counted_and_on_sends_again() {
    let device = Device::new();
    let mut node = sink(&[&device]);
    let ctx = crate::testutil::io_context("l");
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    let colour = |level: f32| Frame::new("src", 0.0, hsbk(&[[0.0, 0.0, level, 0.0]]));
    let quiet = Duration::from_millis(20);

    // Connected, no frame yet
    io.set("color", colour(0.25));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    assert!(device.drain(quiet).is_empty(), "no frame on enabled");

    // On: the colour of this pull
    io.set("enabled", flag(true)).set("color", colour(0.5));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    assert_eq!(brightness(&device.recv()), 32768);

    // Off: nothing, not even a power or a last colour, and a bad frame is not read
    io.set("enabled", flag(false))
        .set("color", colour(f32::NAN));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    assert!(device.drain(quiet).is_empty(), "enabled is off");
    assert_eq!(node.stats(), (1, 0), "skipped frames are not dropped ones");

    // On again: the colour now, not one from before
    io.set("enabled", flag(true)).set("color", colour(1.0));
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    assert_eq!(brightness(&device.recv()), 65535);
    node.stop(&ctx).await.unwrap();
}

/// The brightness a `LightSetColor` packet carries.
fn brightness(packet: &[u8]) -> u16 {
    u16::from_le_bytes([packet[41], packet[42]])
}

#[test]
fn color_stays_the_input_a_bare_connect_names() {
    let node = LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": "10.0.0.1"})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        node.inputs().get_default().map(|(name, _)| name),
        Some("color")
    );
}
