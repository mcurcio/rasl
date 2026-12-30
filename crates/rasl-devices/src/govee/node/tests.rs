//! GoveeLight: one colour per pull, sent as a `colorwc` UDP datagram, never stalling
//! (`tests/devices/govee/test_node.py` on PR 32).
//!
//! Python ticks a runtime built from a config; these start the node and pull it with
//! `TestIo` against a loopback socket. `test_a_source_of_more_than_one_colour_is_refused_when_the_config_loads`
//! waits for the config loader (the port's count of 1 is declared here).

use std::time::{Duration, Instant};

use ndarray::Array2;
use rasl_graph::testing::TestIo;
use rasl_graph::{CountSpec, Node, TickContext};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

use super::{GoveeLightConfig, GoveeLightNode};
use crate::govee::encode_colorwc;
use crate::testutil::{closed_port, Device, TICK};

fn lamp(host: &str, port: u16) -> GoveeLightNode {
    GoveeLightNode::new(
        GoveeLightConfig::parse(
            &json!({"id": "lamp", "host": host, "port": port, "fps": 10, "check": "off"}),
        )
        .unwrap(),
    )
}

fn rows(values: &[[f32; 3]]) -> MatrixPayload {
    MatrixPayload::new(Array2::from_shape_vec((values.len(), 3), values.concat()).unwrap())
}

async fn pull_once(node: &mut GoveeLightNode, payload: MatrixPayload) {
    let mut io = TestIo::for_node(node);
    io.set("light", Frame::new("src", 0.0, payload));
    rasl_graph::testing::pull(node, &TICK, &mut io).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_srgb_colour_is_sent_as_its_bytes() {
    let device = Device::new();
    let mut node = lamp("127.0.0.1", device.addr().port());
    let ctx = crate::testutil::io_context("lamp");
    node.start(&ctx).await.unwrap();
    // A plain matrix is read as sRGB; an srgb colour needs rasl-color's type to build
    pull_once(&mut node, rows(&[[0.0, 0.5, 1.0]])).await;
    assert_eq!(
        device.arrived(Duration::from_millis(30)),
        vec![encode_colorwc(0, 128, 255).unwrap()]
    );
    node.stop(&ctx).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_oklab_colour_is_converted_to_rgb() {
    let device = Device::new();
    let mut node = lamp("127.0.0.1", device.addr().port());
    let ctx = crate::testutil::io_context("lamp");
    node.start(&ctx).await.unwrap();
    let lab = Array2::from_shape_vec((1, 3), vec![0.628, 0.2249, 0.1258]).unwrap();
    let oklab = rasl_color::new_color(&rasl_color::OKLAB, lab, None).unwrap();
    pull_once(&mut node, oklab).await;
    // Python's bytes for this colour (OklabColorPayload.to_model(RgbColorPayload), +0.5 rounding)
    assert_eq!(
        device.arrived(Duration::from_millis(30)),
        vec![encode_colorwc(255, 0, 0).unwrap()]
    );
    node.stop(&ctx).await.unwrap();
}

#[test]
fn its_input_takes_exactly_one_colour() {
    let node = lamp("127.0.0.1", 4003);
    let (name, spec) = (
        node.inputs().names().next().unwrap(),
        node.inputs().get("light").unwrap(),
    );
    assert_eq!(name, "light");
    assert_eq!(spec.count, CountSpec::Fixed(1));
    assert_eq!(spec.accepts[0].domain_name(), "color");
}

#[test]
fn test_a_frame_of_more_than_one_row_is_dropped_and_logged_once_per_count() {
    let mut node = super::RgbRow::new(
        tracing::Span::none(),
        super::SinkStats::new(&super::PROBLEMS),
        std::sync::Arc::default(),
    );
    let two = rows(&[[0.0; 3]; 2]);
    let three = rows(&[[0.0; 3]; 3]);
    let one = rows(&[[1.0; 3]]);
    let results: Vec<Option<[u8; 3]>> = [&two, &two, &three, &one, &two]
        .iter()
        .map(|p| node.rgb_row(p, p.data().nrows()))
        .collect();
    assert_eq!(results, vec![None, None, None, Some([255, 255, 255]), None]);
    let logged: Vec<String> = node
        .events
        .seen()
        .into_iter()
        .filter(|e| e.starts_with("govee_row_count"))
        .collect();
    assert_eq!(
        logged,
        vec![
            "govee_row_count 2",
            "govee_row_count 3",
            "govee_row_count 2"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_unreachable_device_logs_once_never_raises_and_recovers() {
    let port = closed_port();
    let mut node = lamp("127.0.0.1", port);
    let (ctx, counts) = crate::testutil::counting(crate::testutil::io_context("lamp"));
    node.start(&ctx).await.unwrap();
    for _ in 0..10 {
        pull_once(&mut node, rows(&[[1.0, 0.0, 0.0]])).await;
        tokio::time::sleep(Duration::from_millis(10)).await; // let the ICMP answer arrive
    }
    let device = std::net::UdpSocket::bind(("127.0.0.1", port)).unwrap();
    device.set_nonblocking(true).unwrap();
    for _ in 0..5 {
        pull_once(&mut node, rows(&[[1.0, 0.0, 0.0]])).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut datagrams = Vec::new();
    let mut buf = [0u8; 512];
    while let Ok(n) = device.recv(&mut buf) {
        datagrams.push(buf[..n].to_vec());
    }
    node.stop(&ctx).await.unwrap();
    // Logged once, counted every time
    let failed = counts.get(rasl_graph::NodeCount::Problem("govee_send_failed"));
    assert!(failed > 1, "{failed}");
    assert_eq!(
        node.events.count("govee_send_failed"),
        1,
        "{:?}",
        node.events.seen()
    );
    assert_eq!(
        node.events.count("govee_send_recovered"),
        1,
        "{:?}",
        node.events.seen()
    );
    assert_eq!(
        datagrams.last().unwrap(),
        &encode_colorwc(255, 0, 0).unwrap()
    );
    let (sent, dropped) = node.stats();
    assert!(dropped >= 1 && sent >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_start_and_pulls_do_not_block_the_loop() {
    let device = Device::new();
    // 192.0.2.1 is TEST-NET-1: nothing answers there, not even with a refusal
    for host in ["127.0.0.1", "192.0.2.1"] {
        let began = Instant::now();
        let mut node = lamp(host, device.addr().port());
        let ctx = crate::testutil::io_context("lamp");
        // A container with no route may refuse the connect at once; either way, no wait
        if node.start(&ctx).await.is_ok() {
            for n in 0..20u64 {
                let tick = TickContext::new(n, n as f64 * 0.1, 0.1, 0.0);
                let mut io = TestIo::for_node(&node);
                io.set("light", Frame::new("src", 0.0, rows(&[[0.0, 1.0, 0.0]])));
                rasl_graph::testing::pull(&mut node, &tick, &mut io).unwrap();
            }
        }
        assert!(began.elapsed() < Duration::from_millis(500), "{host}");
    }
}

#[test]
fn a_port_outside_1_to_65535_is_refused() {
    let e = GoveeLightConfig::parse(&json!({"id": "lamp", "host": "x", "port": 0})).unwrap_err();
    assert_eq!(e.message, "Input should be greater than or equal to 1");
}

fn strip(port: u16, extra: serde_json::Value) -> GoveeLightNode {
    let mut config = json!({"id": "lamp", "host": "127.0.0.1", "port": port, "check": "off"});
    config
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    GoveeLightNode::new(GoveeLightConfig::parse(&config).unwrap())
}

#[test]
fn with_segments_the_input_takes_up_to_that_many_rows_and_gradient_needs_them() {
    let node = strip(4003, json!({"segments": 10}));
    let spec = node.inputs().get("light").unwrap();
    assert_eq!(
        spec.count,
        CountSpec::Range {
            min: 1,
            max: Some(10)
        }
    );
    let refuse = |extra: serde_json::Value| {
        let mut c = json!({"id": "lamp", "host": "x"});
        c.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        GoveeLightConfig::parse(&c).is_err()
    };
    assert!(refuse(json!({"segments": 0})));
    assert!(refuse(json!({"segments": 256})));
    assert!(refuse(json!({"gradient": true})));
}

#[test]
fn with_segments_an_input_known_to_have_more_rows_is_refused_at_load() {
    use rasl_graph::{InputSize, Node};
    let node = strip(4003, json!({"segments": 10}));
    let sized = |n| {
        std::collections::BTreeMap::from([(
            "light".to_string(),
            InputSize {
                count: Some(n),
                components: Some(3),
            },
        )])
    };
    assert!(node.output_counts(&sized(10)).is_ok());
    let e = node.output_counts(&sized(11)).unwrap_err();
    assert!(e.message.contains("segments=10"), "{}", e.message);
    // Without segments nothing changes at load
    assert!(strip(4003, json!({})).output_counts(&sized(5)).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_segments_it_enables_streaming_then_sends_one_razer_frame_per_pull() {
    use crate::govee::razer;
    let device = Device::new();
    let mut node = strip(
        device.addr().port(),
        json!({"segments": 3, "gradient": true}),
    );
    let ctx = crate::testutil::io_context("lamp");
    node.start(&ctx).await.unwrap();
    let mut io = TestIo::for_node(&node);
    io.set(
        "light",
        Frame::new(
            "src",
            0.0,
            rows(&[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]),
        ),
    );
    rasl_graph::testing::pull(&mut node, &TICK, &mut io).unwrap();
    let got = device.arrived(Duration::from_millis(30));
    assert_eq!(
        got,
        vec![
            razer::encode_enable(true),
            razer::encode_frame(&[[255, 0, 0], [0, 255, 0], [0, 0, 255]], true),
        ]
    );
    node.stop(&ctx).await.unwrap();
    // Stopping hands the light back
    assert_eq!(device.recv(), razer::encode_enable(false));
}
