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
    let ty = crate::color::model_type("hsbk");
    let data = Array2::from_shape_vec((rows.len(), 4), rows.concat()).unwrap();
    match ty {
        Some(ty) => MatrixPayload::of_type(ty, data, Default::default()).unwrap(),
        // Without rasl-color there is no hsbk type: a plain matrix stands in
        None => MatrixPayload::new(data),
    }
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
    // Built-in tests have no rasl-color: send hsbk rows only when the type is known
    if crate::color::model_type("hsbk").is_none() {
        // A plain matrix is read as rgb, which needs a conversion: dropped and logged
        pull(&mut node, hsbk(&[[0.5, 0.5, 0.5, 0.5]])).await;
        assert_eq!(node.stats(), (0, 1));
        assert_eq!(node.events.count("lifx_hsbk_convert_failed"), 1);
        return;
    }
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
