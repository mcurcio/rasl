//! LifxSink. Python has no LIFX tests; these check the row scaling against Python's own
//! `_row_to_lifx_color` (`tests/fixtures/oracle.json`) and the row-to-target rules.

use std::time::Duration;

use ndarray::Array2;
use rasl_graph::testing::{test_context, TestIo};
use rasl_graph::{get_node_type, Node, Wiring};
use rasl_signal::{Frame, MatrixPayload};
use serde_json::json;

use super::{LifxSinkConfig, LifxSinkNode};
use crate::lifx::client::{encode_set_color_packet, SetColor};
use crate::testutil::{Device, TICK};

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
        LifxSinkConfig::parse(&json!({"id": "l", "target": target.join(",")})).unwrap(),
    )
    .unwrap()
}

fn hsbk(rows: &[[f32; 4]]) -> MatrixPayload {
    let data = Array2::from_shape_vec((rows.len(), 4), rows.concat()).unwrap();
    rasl_color::new_color(&rasl_color::HSBK, data, None).unwrap()
}

async fn pull(node: &mut LifxSinkNode, payload: MatrixPayload) {
    let mut io = TestIo::for_node(node);
    io.set("color", Frame::new("src", 0.0, payload));
    node.pull(&TICK, &mut io).unwrap();
}

#[tokio::test]
async fn one_row_goes_to_every_target_and_rows_match_targets_one_to_one() {
    let (a, b) = (Device::new(), Device::new());
    let mut node = sink(&[&a, &b]);
    let ctx = test_context("l", Wiring::default());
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
fn an_rgb_matrix_is_converted_to_the_lifx_units_python_sends() {
    let mut node = LifxSinkNode::new(
        LifxSinkConfig::parse(&json!({"id": "l", "target": "127.0.0.1"})).unwrap(),
    )
    .unwrap();
    let rgb = MatrixPayload::new(
        Array2::from_shape_vec((2, 3), vec![1.0, 0.0, 0.0, 0.2, 0.4, 0.9]).unwrap(),
    );
    let hsbk = node.hsbk_of(&rgb).unwrap();
    let got: Vec<[u16; 4]> = hsbk
        .data()
        .rows()
        .into_iter()
        .map(|r| LifxSinkNode::row_to_lifx_color(&r.to_vec()).unwrap())
        .collect();
    // Python: RgbColorPayload(rows).to_model(HsbkColorPayload), then _row_to_lifx_color
    assert_eq!(
        got,
        vec![[0, 65535, 65535, 6600], [40574, 47816, 58982, 9000]]
    );
}
