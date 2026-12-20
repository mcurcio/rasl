//! `tests/nodes/test_hue_histogram_node.py`.

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::color::accent::MinSaturationConfig;
use crate::color::hue_histogram::HueHistogramNode;
use crate::support::testing::{reload, Reloaded};

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn node() -> (HueHistogramNode, TestIo) {
    let n = HueHistogramNode::new(&MinSaturationConfig::parse(&json!({"id": "hist"})).unwrap());
    let io = TestIo::for_node(&n);
    (n, io)
}

fn pull(
    n: &mut HueHistogramNode,
    io: &mut TestIo,
    payload: Option<MatrixPayload>,
    stamp: f64,
    tick: u64,
) -> Option<Frame> {
    if let Some(p) = payload {
        io.set("input", frame(stamp, p));
    }
    let before = io.written("out").len();
    rasl_graph::testing::pull(n, &tick_at(tick, 100.0 + tick as f64), io).unwrap();
    (io.written("out").len() > before).then(|| io.last("out").unwrap().clone())
}

fn table(f: &Frame) -> &MatrixPayload {
    f.payload().as_matrix().unwrap()
}

#[test]
fn test_nothing_before_a_picture_then_the_newest_tables_stamped_with_their_pictures() {
    let (mut n, mut io) = node();
    assert!(pull(&mut n, &mut io, None, 0.0, 0).is_none());
    let picture = cells(&[(RED, 100), (BLUE, 30), (BLACK, 14)]);
    let f = pull(
        &mut n,
        &mut io,
        Some(color("srgb", picture.clone())),
        2.5,
        1,
    )
    .unwrap();
    assert!(std::ptr::eq(table(&f).payload_type(), &api::HUE_TABLE));
    assert_eq!(f.timestamp(), 2.5);
    assert_eq!(table(&f).data(), measure(&picture, 0.07).data());
    let later = cells(&[(GREEN, 144)]);
    let f = pull(&mut n, &mut io, Some(color("srgb", later.clone())), 2.75, 2).unwrap();
    assert_eq!(f.timestamp(), 2.75);
    assert_eq!(table(&f).data(), measure(&later, 0.07).data());
}

#[test]
fn test_a_re_read_recomputes_nothing_and_writes_the_same_table_over_its_own_array() {
    // Frames share data copy-on-write, so the same table is written by sharing it, never
    // over an array a reader holds.
    let (mut n, mut io) = node();
    let first = pull(
        &mut n,
        &mut io,
        Some(color("srgb", cells(&[(RED, 100), (BLUE, 44)]))),
        1.0,
        0,
    )
    .unwrap();
    for t in 0..5 {
        let again = pull(&mut n, &mut io, None, 0.0, t + 1).unwrap();
        assert_eq!(again.timestamp(), 1.0);
        assert_eq!(table(&again).data(), table(&first).data());
    }
}

#[test]
fn test_a_plain_matrix_is_clipped_with_nan_read_as_0_and_another_shape_is_refused() {
    let clean = cells(&[(GREEN, 100), (BLUE, 40), (BLACK, 4)]);
    let mut dirty = clean.clone();
    dirty.slice_mut(ndarray::s![..100, 1]).fill(1.7);
    dirty.slice_mut(ndarray::s![100..140, 0]).fill(-0.3);
    dirty.slice_mut(ndarray::s![140.., ..]).fill(f32::NAN);
    let (mut a, mut io_a) = node();
    let want = pull(&mut a, &mut io_a, Some(MatrixPayload::new(clean)), 0.0, 0).unwrap();
    let (mut b, mut io_b) = node();
    let got = pull(&mut b, &mut io_b, Some(MatrixPayload::new(dirty)), 0.0, 0).unwrap();
    assert!(close(table(&got).view(), table(&want).view(), 1e-7));
    let (mut c, mut io_c) = node();
    io_c.set(
        "input",
        frame(0.0, MatrixPayload::new(Array2::zeros((10, 4)))),
    );
    assert!(rasl_graph::testing::pull(&mut c, &tick_at(0, 0.0), &mut io_c).is_err());
}

#[test]
fn test_a_colour_of_any_model_is_read_as_its_srgb() {
    let picture = cells(&[(RED, 100), (BLUE, 44)]);
    let (mut n, mut io) = node();
    let oklch = color("oklch", conv(picture.view(), Model::Srgb, Model::Oklch));
    let f = pull(&mut n, &mut io, Some(oklch), 0.0, 0).unwrap();
    assert!(close(
        table(&f).view(),
        measure(&picture, 0.07).view(),
        1e-5
    ));
}

#[test]
fn test_an_empty_picture_changes_nothing() {
    let (mut n, mut io) = node();
    let first = pull(
        &mut n,
        &mut io,
        Some(color("srgb", cells(&[(RED, 144)]))),
        1.0,
        0,
    )
    .unwrap();
    let empty = pull(
        &mut n,
        &mut io,
        Some(MatrixPayload::new(Array2::zeros((0, 3)))),
        2.0,
        1,
    )
    .unwrap();
    assert_eq!(empty.timestamp(), 1.0);
    assert_eq!(table(&empty).data(), table(&first).data());
    let (mut fresh, mut io) = node();
    assert!(pull(
        &mut fresh,
        &mut io,
        Some(MatrixPayload::new(Array2::zeros((0, 3)))),
        2.0,
        0
    )
    .is_none());
}

#[test]
fn test_a_reload_takes_a_new_min_saturation_from_the_next_picture_on() {
    let bluish = [0.45, 0.5, 0.55];
    let (mut n, mut io) = node();
    let first = pull(
        &mut n,
        &mut io,
        Some(color("srgb", cells(&[(bluish, 10)]))),
        1.0,
        0,
    )
    .unwrap();
    assert!(matches!(
        reload(
            "HueHistogramNode",
            &mut n,
            &json!({"id": "hist"}),
            &json!({"id": "hist", "min_saturation": 0.02})
        ),
        Reloaded::Applied
    ));
    let again = pull(&mut n, &mut io, None, 0.0, 1).unwrap();
    assert_eq!(table(&again).data(), table(&first).data());
    assert!((table(&again).data()[[360, 0]] - 1.0).abs() < 1e-6);
    let later = pull(
        &mut n,
        &mut io,
        Some(color("srgb", cells(&[(bluish, 10)]))),
        2.0,
        2,
    )
    .unwrap();
    assert_eq!(table(&later).data()[[360, 0]], 0.0);
}
