//! Mixing colours into a buffer (`PayloadType::mix_into` on the colour types, and
//! `rasl_color::mix_into`): the Crossfade node's numbers, bit for bit, without allocating.

use ndarray::{array, Array2};
use rasl_color::{
    difference, mix_into, new_color, new_generic_color, payloads::model_of_type, wrap_hues, Model,
    COLOR, HSBK, HSL, HSV, LINEAR, OKHSL, OKHSV, OKLAB, OKLCH, REC709_RGB_PRIME, RGB, RGBW, RGBWW,
    XYY,
};
use rasl_signal::{MatrixPayload, MixError, PayloadType};

const MODEL_TYPES: [&PayloadType; 13] = [
    &HSV,
    &XYY,
    &RGB,
    &LINEAR,
    &REC709_RGB_PRIME,
    &RGBW,
    &RGBWW,
    &HSL,
    &OKHSL,
    &OKHSV,
    &HSBK,
    &OKLAB,
    &OKLCH,
];

/// Values from 0 to 1, from a fixed linear congruential sequence.
fn values(rows: usize, cols: usize, seed: u64) -> Array2<f32> {
    let mut state = seed;
    Array2::from_shape_fn((rows, cols), |_| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 40) as f32 / (1u64 << 24) as f32
    })
}

/// What the Crossfade node computes: `wrap_hues(from + difference(to, from) * w)`.
fn crossfade(from: &Array2<f32>, to: &Array2<f32>, w: f32, model: Option<Model>) -> Array2<f32> {
    let delta = difference(to.view(), from.view(), model).unwrap();
    wrap_hues((from + &(delta * w)).view(), model).unwrap()
}

fn same_bits(a: &Array2<f32>, b: &Array2<f32>) {
    assert_eq!(a.dim(), b.dim());
    for (x, y) in a.iter().zip(b) {
        assert!(
            x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()),
            "{x} != {y}"
        );
    }
}

#[test]
fn test_mix_into_matches_crossfade_bit_for_bit_in_every_model() {
    for (i, ty) in MODEL_TYPES.iter().enumerate() {
        let model = model_of_type(ty);
        let cols = model.unwrap().components();
        let a = values(64, cols, 1 + i as u64);
        let b = values(64, cols, 101 + i as u64);
        let (pa, pb) = (
            new_color(ty, a.clone(), None).unwrap(),
            new_color(ty, b.clone(), None).unwrap(),
        );
        for w in [0.0f32, 0.1, 0.25, 0.5, 0.7, 0.999, 1.0] {
            let mut out = Array2::zeros((64, cols));
            ty.mix_into(&pa, &pb, w, out.view_mut()).unwrap();
            same_bits(&out, &crossfade(pa.data(), pb.data(), w, model));
        }
    }
}

#[test]
fn test_mix_takes_hues_the_short_way_round() {
    let a = new_color(&HSL, array![[0.9, 1.0, 0.5]], None).unwrap();
    let b = new_color(&HSL, array![[0.1, 1.0, 0.5]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    HSL.mix_into(&a, &b, 0.5, out.view_mut()).unwrap();
    assert!(out[[0, 0]].abs() < 1e-6 || (out[[0, 0]] - 1.0).abs() < 1e-6);
    let mut quarter = Array2::zeros((1, 3));
    HSL.mix_into(&a, &b, 0.25, quarter.view_mut()).unwrap();
    assert!((quarter[[0, 0]] - 0.95).abs() < 1e-6, "{quarter}");
}

#[test]
fn test_mix_of_generic_colours_follows_their_model_tag() {
    let a = new_generic_color(Model::Okhsv, array![[0.95, 0.5, 0.5]], None).unwrap();
    let b = new_generic_color(Model::Okhsv, array![[0.05, 0.5, 0.5]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    COLOR.mix_into(&a, &b, 0.5, out.view_mut()).unwrap();
    // The hue column wraps, so halfway between 0.95 and 0.05 is 0 (or 1), not 0.5
    assert!(out[[0, 0]] < 1e-6 || out[[0, 0]] > 1.0 - 1e-6, "{out}");
}

#[test]
fn test_mix_refuses_two_models() {
    let a = new_generic_color(Model::Hsl, array![[0.1, 0.2, 0.3]], None).unwrap();
    let b = new_generic_color(Model::Oklab, array![[0.1, 0.2, 0.3]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    assert_eq!(
        COLOR.mix_into(&a, &b, 0.5, out.view_mut()),
        Err(MixError::Models {
            a: "hsl",
            b: "oklab"
        })
    );
}

#[test]
fn test_mix_refuses_two_types_and_two_shapes() {
    let rgb = new_color(&RGB, array![[0.1, 0.2, 0.3]], None).unwrap();
    let hsl = new_color(&HSL, array![[0.1, 0.2, 0.3]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    assert!(matches!(
        RGB.mix_into(&rgb, &hsl, 0.5, out.view_mut()),
        Err(MixError::Types { .. })
    ));
    let two = new_color(&RGB, array![[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]], None).unwrap();
    assert_eq!(
        RGB.mix_into(&rgb, &two, 0.5, out.view_mut()),
        Err(MixError::Shapes {
            a: [1, 3],
            b: [2, 3],
            out: [1, 3]
        })
    );
}

#[test]
fn test_rasl_color_mix_into_refuses_a_buffer_of_another_shape() {
    let a = values(2, 3, 7);
    let mut out = Array2::zeros((3, 3));
    assert!(mix_into(a.view(), a.view(), 0.5, Some(Model::Hsl), out.view_mut()).is_err());
}

#[test]
fn test_mix_keeps_nan() {
    let a = MatrixPayload::of_type(&RGB, array![[f32::NAN, 0.2, 0.3]], Default::default()).unwrap();
    let b = new_color(&RGB, array![[0.5, 0.2, 0.3]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    RGB.mix_into(&a, &b, 0.5, out.view_mut()).unwrap();
    assert!(out[[0, 0]].is_nan());
}

/// An untagged `COLOR` payload is sRGB, so it mixes with one tagged `srgb` (a reload that
/// adds or drops the tag must fade, not cut).
#[test]
fn test_untagged_colour_mixes_with_srgb_tagged_colour() {
    let untagged =
        MatrixPayload::of_type(&COLOR, array![[0.0, 0.2, 0.4]], Default::default()).unwrap();
    assert!(untagged.tags().model.is_none());
    let tagged = new_generic_color(Model::Srgb, array![[1.0, 0.6, 0.8]], None).unwrap();
    let mut out = Array2::zeros((1, 3));
    COLOR
        .mix_into(&untagged, &tagged, 0.5, out.view_mut())
        .unwrap();
    same_bits(&out, &crossfade(untagged.data(), tagged.data(), 0.5, None));
    COLOR
        .mix_into(&tagged, &untagged, 0.5, out.view_mut())
        .unwrap();
    same_bits(&out, &crossfade(tagged.data(), untagged.data(), 0.5, None));
}

/// A colour whose width is not its model's is refused as such.
#[test]
fn test_mix_refuses_a_colour_of_the_wrong_width() {
    let tags = rasl_signal::Tags {
        model: Some("hsbk".into()),
        encoding: None,
    };
    let three = MatrixPayload::of_type(&COLOR, array![[0.1, 0.2, 0.3]], tags).unwrap();
    let mut out = Array2::zeros((1, 3));
    assert_eq!(
        COLOR.mix_into(&three, &three, 0.5, out.view_mut()),
        Err(MixError::Width {
            model: "hsbk",
            width: 4,
            columns: 3
        })
    );
}

/// The bit-exact claim outside the everyday range: negative and over-1 values, hues half a
/// turn apart, the wrap at 0 and 1, signed zeros, infinities and NaN, and weights outside
/// 0..1 (including NaN). The mix must stay the Crossfade formula's same f32 operations in
/// the same order; an "optimised" rewrite that changes one breaks this.
#[test]
fn test_mix_into_matches_crossfade_on_edge_values() {
    let edge: [f32; 21] = [
        -2.5,
        -1.0,
        -0.5,
        -0.25,
        -1e-7,
        -0.0,
        0.0,
        1e-7,
        0.25,
        0.4999999,
        0.5,
        0.5000001,
        0.75,
        0.9999999,
        1.0,
        1.25,
        1.5,
        3.75,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    let weights = [
        -1.0f32,
        -0.5,
        0.0,
        1e-7,
        1.0 / 3.0,
        0.5,
        0.9999999,
        1.0,
        1.5,
        2.0,
        f32::NAN,
    ];
    for ty in MODEL_TYPES {
        let model = model_of_type(ty);
        let cols = model.unwrap().components();
        // Every pair of edge values, in every column
        let n = edge.len() * edge.len();
        let a = Array2::from_shape_fn((n, cols), |(i, _)| edge[i / edge.len()]);
        let b = Array2::from_shape_fn((n, cols), |(i, _)| edge[i % edge.len()]);
        let (pa, pb) = (
            MatrixPayload::of_type(ty, a, Default::default()).unwrap(),
            MatrixPayload::of_type(ty, b, Default::default()).unwrap(),
        );
        for w in weights {
            let mut out = Array2::zeros((n, cols));
            ty.mix_into(&pa, &pb, w, out.view_mut()).unwrap();
            same_bits(&out, &crossfade(pa.data(), pb.data(), w, model));
        }
    }
}
