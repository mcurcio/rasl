//! `tests/nodes/test_hue_color_node.py`. The two load-error tests (counts and widths refused
//! when a config is built) belong with S4/S8; `output_counts` itself is tested here.

use std::collections::BTreeMap;

use rasl_graph::testing::TestIo;
use rasl_graph::{InputSize, Node};

use super::*;
use crate::color::hue_color::HueColorNode;
use crate::color::PlainConfig;

const NAN: f32 = f32::NAN;
const GREY: [f32; 3] = [0.5, 0.5, 0.5];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn node() -> HueColorNode {
    let config: PlainConfig = crate::support::parse(&serde_json::json!({"id": "color"})).unwrap();
    HueColorNode::new(&config)
}

fn colors(sums: Array2<f32>, slots: Array2<f32>) -> Result<Frame, rasl_graph::NodeError> {
    let mut n = node();
    let mut io = TestIo::for_node(&n);
    io.set("sums", Frame::new("s", 2.0, MatrixPayload::new(sums)));
    io.set("slots", Frame::new("k", 3.0, MatrixPayload::new(slots)));
    rasl_graph::testing::pull(&mut n, &tick_at(0, 0.0), &mut io)?;
    Ok(io.last("out").unwrap().clone())
}

fn slots(rows: &[[f32; 3]]) -> Array2<f32> {
    super::rows(rows)
}

#[test]
fn test_each_slots_colour_by_its_kind_in_oklab() {
    let pastel = [0.6, 0.45, 0.4];
    let blue = lch(0.6, 0.15, &[250.0]);
    let blue = [blue[[0, 0]], blue[[0, 1]], blue[[0, 2]]];
    let picture = cells(&[(pastel, 60), (blue, 30), (GREY, 30), (BLACK, 24)]);
    let table = measure(&picture, 0.07).data().mapv(f64::from);
    let hue = (0..360)
        .max_by(|&a, &b| {
            table[[a, 0]]
                .partial_cmp(&table[[b, 0]])
                .unwrap()
                .then(b.cmp(&a))
        })
        .unwrap();
    let mut sums = Array2::<f64>::zeros((4, 7));
    for d in -11i64..11 {
        let row = (hue as i64 + d).rem_euclid(360) as usize;
        let mut s = sums.row_mut(0);
        s += &table.row(row);
    }
    sums.row_mut(1).assign(&table.row(360));
    sums.row_mut(3).assign(&table.row(360));
    let k = slots(&[
        [1.0, (hue as f32 + 0.5) / 360.0, 22.0 / 360.0],
        [2.0, 0.0, NAN],
        [0.0, NAN, NAN],
        [0.0, NAN, NAN],
    ]);
    let f = colors(sums.mapv(|v| v as f32), k).unwrap();
    assert!(std::ptr::eq(
        f.payload().as_matrix().unwrap().payload_type(),
        &api::OKLAB
    ));
    assert_eq!(f.timestamp(), 3.0);
    let lab = f.payload().as_matrix().unwrap().data().mapv(f64::from);
    let inside = sums.mapv(|v| f64::from(v as f32));
    let inside = inside.row(0);
    let (lm, s, h) = (
        inside[2] / inside[0],
        inside[6] / inside[5],
        inside[4].atan2(inside[3]),
    );
    let want = [lm, lm * s * h.cos(), lm * s * h.sin()];
    assert!(
        lab.row(0)
            .iter()
            .zip(want)
            .all(|(a, b)| (a - b).abs() <= 1e-6),
        "{lab}"
    );
    for c in 0..3 {
        assert!((lab[[1, c]] - table[[360, 2 + c]] / table[[360, 0]]).abs() <= 1e-6);
    }
    assert!(lab.slice(ndarray::s![2.., ..]).iter().all(|&v| v == 0.0));
}

#[test]
fn test_only_the_kind_is_read_so_a_meter_literal_works() {
    let table = measure(&cells(&[(GREY, 10)]), 0.07).data().clone();
    let neutral = table.slice(ndarray::s![360..361, ..]).to_owned();
    let f = colors(neutral, slots(&[[2.2, 5.0, 9.0]])).unwrap();
    let lab = f.payload().as_matrix().unwrap().data().clone();
    for c in 0..3 {
        assert!((lab[[0, c]] - table[[360, 2 + c]] / table[[360, 0]]).abs() <= 1e-6);
    }
}

#[test]
fn test_the_count_follows_sums_and_a_mismatch_with_slots_is_a_load_error_on_slots() {
    let n = node();
    let size = |count, components| InputSize {
        count: Some(count),
        components: Some(components),
    };
    let out = n
        .output_counts(&BTreeMap::from([
            ("sums".into(), size(4, 7)),
            ("slots".into(), size(4, 3)),
        ]))
        .unwrap();
    assert_eq!(out["out"], size(4, 3));
    let error = n
        .output_counts(&BTreeMap::from([
            ("sums".into(), size(4, 7)),
            ("slots".into(), size(3, 3)),
        ]))
        .unwrap_err();
    assert_eq!(error.port, "slots");
    assert!(error.message.contains("sums has 4 rows and slots 3"));
}

#[test]
fn test_hue_color_shapes_the_plan_could_not_check_raise_at_run_time() {
    let error = colors(Array2::ones((2, 7)), slots(&[[2.0, 0.0, 0.0]])).unwrap_err();
    assert!(
        error.message.starts_with("HueColor color: slots are k x 3"),
        "{}",
        error.message
    );
    let error = colors(Array2::ones((1, 6)), slots(&[[2.0, 0.0, 0.0]])).unwrap_err();
    assert!(
        error
            .message
            .starts_with("HueColor color: slot sums are k x 7"),
        "{}",
        error.message
    );
}
