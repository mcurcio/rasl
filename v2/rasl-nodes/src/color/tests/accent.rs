//! `tests/nodes/test_accent_node.py`. The random test draws its pictures from rasl's own
//! numpy-compatible generator rather than numpy's, so its pictures differ; what it checks holds
//! for any picture.

use rasl_graph::testing::TestIo;
use serde_json::json;

use super::*;
use crate::color::accent::{accent, AccentNode, MinSaturationConfig};
use crate::support::testing::{reload, Reloaded};

const GREY: [f32; 3] = [0.5, 0.5, 0.5];
const MAGENTA: [f32; 3] = [1.0, 0.0, 1.0];

fn node(settings: serde_json::Value) -> AccentNode {
    let mut config = json!({"id": "accent"});
    config
        .as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    AccentNode::new(&MinSaturationConfig::parse(&config).unwrap())
}

fn pull(
    node: &mut AccentNode,
    io: &mut TestIo,
    payload: Option<MatrixPayload>,
    stamp: f64,
    tick: u64,
) -> Option<Frame> {
    if let Some(p) = payload {
        io.set("input", frame(stamp, p));
    }
    let before = io.written("out").len();
    rasl_graph::testing::pull(node, &tick_at(tick, 40.0 + tick as f64), io).unwrap();
    (io.written("out").len() > before).then(|| io.last("out").unwrap().clone())
}

fn accent_of(picture: Array2<f32>, settings: serde_json::Value) -> Vec<f32> {
    let mut n = node(settings);
    let mut io = TestIo::for_node(&n);
    let frame = pull(&mut n, &mut io, Some(color("srgb", picture)), 0.0, 0).unwrap();
    let out = frame.payload().as_matrix().unwrap();
    assert!(std::ptr::eq(out.payload_type(), &api::OKLAB));
    assert_eq!(out.data().dim(), (1, 3));
    out.flatten()
}

fn lab(srgb: [f32; 3]) -> Vec<f32> {
    conv(rows(&[srgb]).view(), Model::Srgb, Model::Oklab)
        .iter()
        .copied()
        .collect()
}

fn near(a: &[f32], b: &[f32]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-6)
}

#[test]
fn test_accent_is_the_most_saturated_cell_that_is_not_dark() {
    let dark_blue = [0.0, 0.0, 0.09];
    let soft_red = [0.8, 0.3, 0.3];
    let with = cells(&[(GREY, 100), (dark_blue, 30), (soft_red, 13), (MAGENTA, 1)]);
    assert!(near(&accent_of(with, json!({})), &lab(MAGENTA)));
    let without = cells(&[(GREY, 100), (dark_blue, 30), (soft_red, 13)]);
    assert!(near(&accent_of(without, json!({})), &lab(soft_red)));
    assert_eq!(
        accent_of(cells(&[([0.02; 3], 10), (dark_blue, 1)]), json!({})),
        vec![0.0; 3]
    );
}

#[test]
fn test_a_picture_with_no_coloured_cell_writes_black_never_a_made_up_grey() {
    assert_eq!(
        accent_of(cells(&[(GREY, 100), ([0.6; 3], 44)]), json!({})),
        vec![0.0; 3]
    );
    let snow = [0.85, 0.9, 1.0];
    assert_eq!(
        accent_of(cells(&[(snow, 10), ([0.0, 0.0, 0.09], 3)]), json!({})),
        vec![0.0; 3]
    );
    let read = api::read_cells(&Payload::Matrix(MatrixPayload::new(cells(&[(GREY, 3)])))).unwrap();
    assert_eq!(accent(&read, 0.07), Array2::<f32>::zeros((1, 3)));
}

#[test]
fn test_min_saturation_sets_which_faint_tint_may_be_the_accent() {
    let tint = [0.65, 0.5, 0.5];
    let picture = cells(&[(GREY, 100), (tint, 20)]);
    assert!(near(&accent_of(picture.clone(), json!({})), &lab(tint)));
    assert_eq!(
        accent_of(picture.clone(), json!({"min_saturation": 0.3})),
        vec![0.0; 3]
    );

    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    pull(
        &mut n,
        &mut io,
        Some(color("srgb", picture.clone())),
        1.0,
        0,
    )
    .unwrap();
    assert!(matches!(
        reload(
            "AccentNode",
            &mut n,
            &json!({"id": "accent"}),
            &json!({"id": "accent", "min_saturation": 0.3})
        ),
        Reloaded::Applied
    ));
    let held = pull(&mut n, &mut io, None, 0.0, 1).unwrap();
    let later = pull(&mut n, &mut io, Some(color("srgb", picture)), 2.0, 2).unwrap();
    assert!(near(
        &held.payload().as_matrix().unwrap().flatten(),
        &lab(tint)
    ));
    assert_eq!(later.payload().as_matrix().unwrap().flatten(), vec![0.0; 3]);
    for bad in [0.019, 0.51] {
        assert!(MinSaturationConfig::parse(&json!({"id": "a", "min_saturation": bad})).is_err());
    }
}

#[test]
fn test_the_accent_is_coloured_exactly_when_the_pictures_table_has_a_coloured_part() {
    let mut rng = rasl_signal::rng::Generator::new(21);
    for n in 0..200usize {
        let size = 1 + (rng.random_f64() * 59.0) as usize;
        let scale = rng.random_f64().powi(2);
        let mut picture = Array2::from_shape_fn((size, 3), |_| (rng.random_f64() * scale) as f32);
        if n % 3 == 0 {
            for mut row in picture.rows_mut() {
                let g = row[0];
                row.fill(g);
            }
        } else if n % 3 == 1 {
            let spread = 0.005 + rng.random_f64() * 0.025;
            for mut row in picture.rows_mut() {
                let g = 0.2 + rng.random_f64() * 0.7;
                for v in row.iter_mut() {
                    *v = (g + (rng.random_f64() - 0.5) * 2.0 * spread).clamp(0.0, 1.0) as f32;
                }
            }
        }
        let out = accent_of(picture.clone(), json!({}));
        let coloured = api::readings(&measure(&picture, 0.07))[3].1;
        let lit_accent = out.iter().any(|&v| v != 0.0);
        assert_eq!(coloured > 0.0, lit_accent, "{n}");
        if lit_accent {
            let as_read = conv(picture.view(), Model::Srgb, Model::Oklab);
            assert!(
                as_read
                    .rows()
                    .into_iter()
                    .any(|r| r.iter().copied().eq(out.iter().copied())),
                "{n}"
            );
        }
    }
}

#[test]
fn test_a_dark_cell_loses_the_accent_to_a_duller_bright_one() {
    let dark_blue = [0.0, 0.0, 0.1];
    let pinkish_grey = [0.65, 0.5, 0.5];
    let picture = cells(&[(GREY, 100), (pinkish_grey, 40), (dark_blue, 4)]);
    assert!(near(&accent_of(picture, json!({})), &lab(pinkish_grey)));
}

#[test]
fn test_the_accent_is_as_read_clipped_with_nan_as_0_and_any_model_works() {
    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    let dirty = rows(&[[1.7, -0.2, 0.4], [f32::NAN, 0.5, 0.5], [0.5, 0.5, 0.5]]);
    let out = pull(&mut n, &mut io, Some(MatrixPayload::new(dirty)), 0.0, 0).unwrap();
    assert!(near(
        &out.payload().as_matrix().unwrap().flatten(),
        &lab([1.0, 0.0, 0.4])
    ));

    let picture = cells(&[(GREY, 10), (MAGENTA, 1)]);
    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    let oklch = color("oklch", conv(picture.view(), Model::Srgb, Model::Oklch));
    let out = pull(&mut n, &mut io, Some(oklch), 0.0, 0).unwrap();
    let got = out.payload().as_matrix().unwrap().flatten();
    assert!(got
        .iter()
        .zip(lab(MAGENTA))
        .all(|(a, b)| (a - b).abs() <= 1e-4));

    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    io.set(
        "input",
        frame(0.0, MatrixPayload::new(Array2::zeros((4, 2)))),
    );
    assert!(rasl_graph::testing::pull(&mut n, &tick_at(0, 0.0), &mut io).is_err());
}

#[test]
fn test_an_oklab_picture_gives_one_of_its_own_rows_even_out_of_gamut() {
    let inside = conv(
        rows(&[[0.7, 0.4, 0.4], [0.4, 0.6, 0.4]]).view(),
        Model::Srgb,
        Model::Oklab,
    );
    let outside = rows(&[[0.6, -0.3, 0.05]]);
    let grey = conv(cells(&[(GREY, 10)]).view(), Model::Srgb, Model::Oklab);
    let all = ndarray::concatenate(
        ndarray::Axis(0),
        &[grey.view(), inside.view(), outside.view()],
    )
    .unwrap();
    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    let out = pull(&mut n, &mut io, Some(color("oklab", all)), 0.0, 0).unwrap();
    assert_eq!(out.payload().as_matrix().unwrap().data(), &outside);
    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    let black = pull(&mut n, &mut io, Some(color("oklab", grey)), 0.0, 0).unwrap();
    assert_eq!(black.payload().as_matrix().unwrap().flatten(), vec![0.0; 3]);
}

#[test]
fn test_stamped_with_the_picture_written_every_pull_and_a_re_read_recomputes_nothing() {
    let mut n = node(json!({}));
    let mut io = TestIo::for_node(&n);
    assert!(pull(&mut n, &mut io, None, 0.0, 0).is_none());
    let first = pull(
        &mut n,
        &mut io,
        Some(color("srgb", cells(&[(GREY, 10), (MAGENTA, 1)]))),
        6.0,
        1,
    )
    .unwrap();
    assert_eq!(first.timestamp(), 6.0);
    for t in 0..4 {
        let again = pull(&mut n, &mut io, None, 0.0, t + 2).unwrap();
        assert_eq!(again.timestamp(), 6.0);
        assert_eq!(again.payload(), first.payload());
    }
    // An empty picture: nothing new
    let empty = pull(
        &mut n,
        &mut io,
        Some(MatrixPayload::new(Array2::zeros((0, 3)))),
        7.0,
        9,
    )
    .unwrap();
    assert_eq!(empty.timestamp(), 6.0);
}
