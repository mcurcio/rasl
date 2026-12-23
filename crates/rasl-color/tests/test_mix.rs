//! Mixing colours into a buffer (`PayloadType::mix_into` on the colour types, and
//! `rasl_color::mix_into`): the Crossfade node's numbers, bit for bit, without allocating.

use ndarray::{array, Array2};
use rasl_color::{
    convert, difference, mix_into, new_color, new_generic_color, payloads::model_of_type,
    wrap_hues, Model, COLOR, HSBK, HSL, HSV, LINEAR, OKHSL, OKHSV, OKLAB, OKLCH, REC709_RGB_PRIME,
    RGB, RGBW, RGBWW, XYY,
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

/// What the Crossfade node computes between two colours, neither of them a gray:
/// `wrap_hues(from + difference(to, from) * w)`.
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
        // Away from the grays, whose hue takes another rule
        let [a, b] = [1, 101].map(|seed| values(64, cols, seed + i as u64).mapv(|v| 0.1 + 0.8 * v));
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

/// A row of a type's values, from its hue, chroma and other column.
type RowOf = fn(f32, f32, f32) -> Vec<f32>;

/// The types with a hue, each with the row (hue, chroma, other) put in its own column order.
fn hue_types() -> [(&'static PayloadType, RowOf); 6] {
    [
        (&HSL, |h, c, l| vec![h, c, l]),
        (&HSV, |h, c, l| vec![h, c, l]),
        (&OKHSL, |h, c, l| vec![h, c, l]),
        (&OKHSV, |h, c, l| vec![h, c, l]),
        (&HSBK, |h, c, l| vec![h, c, l, 0.25]),
        (&OKLCH, |h, c, l| vec![l, c, h]),
    ]
}

fn row(ty: &'static PayloadType, values: Vec<f32>) -> MatrixPayload {
    new_color(
        ty,
        Array2::from_shape_vec((1, values.len()), values).unwrap(),
        None,
    )
    .unwrap()
}

fn mixed(ty: &'static PayloadType, a: &MatrixPayload, b: &MatrixPayload, w: f32) -> Vec<f32> {
    let mut out = Array2::zeros(a.data().raw_dim());
    ty.mix_into(a, b, w, out.view_mut()).unwrap();
    out.into_raw_vec_and_offset().0
}

#[test]
fn test_a_colour_keeps_its_hue_on_the_way_to_and_from_a_gray() {
    for (ty, at) in hue_types() {
        let blue = row(ty, at(0.625, 0.25, 0.5));
        // The second is what a conversion's rounding leaves of a gray
        for gray in [row(ty, at(0.0, 0.0, 1.0)), row(ty, at(0.0, 1e-7, 1.0))] {
            for w in [0.01f32, 0.5, 0.99] {
                let name = ty.class_name;
                let hue = model_of_type(ty).unwrap().hue_columns()[0];
                assert_eq!(
                    mixed(ty, &blue, &gray, w)[hue],
                    0.625,
                    "{name} to gray at {w}"
                );
                assert_eq!(
                    mixed(ty, &gray, &blue, w)[hue],
                    0.625,
                    "{name} from gray at {w}"
                );
            }
        }
    }
}

/// White, black and grays between, from every model, keep the noise their conversion gives.
#[test]
fn test_a_colour_keeps_its_hue_on_the_way_to_a_gray_converted_from_any_model() {
    let grays: Vec<f32> = (0..=255u8)
        .flat_map(|v| [f32::from(v) / 255.0; 3])
        .collect();
    let grays = Array2::from_shape_vec((256, 3), grays).unwrap();
    for (ty, at) in hue_types() {
        let model = model_of_type(ty).unwrap();
        let hue = model.hue_columns()[0];
        for from in Model::ALL {
            let source = convert(grays.view(), Model::Srgb, from).unwrap();
            let there = convert(source.view(), from, model).unwrap();
            for gray in there.rows() {
                let gray = row(ty, gray.to_vec());
                let blue = row(ty, at(0.625, 0.25, 0.5));
                for (a, b) in [(&blue, &gray), (&gray, &blue)] {
                    let got = mixed(ty, a, b, 0.5)[hue];
                    assert_eq!(got, 0.625, "{from} gray {:?} in {model}", gray.data());
                }
            }
        }
    }
}

/// The least colourful 8-bit colours are colours: they blend their own hue.
#[test]
fn test_a_colour_one_step_from_a_gray_is_no_gray() {
    for (ty, at) in hue_types() {
        let model = model_of_type(ty).unwrap();
        let hue = model.hue_columns()[0];
        for v in 0..255u8 {
            let [v, up] = [v, v + 1].map(|v| f32::from(v) / 255.0);
            for faint in [[up, v, v], [v, up, v], [v, v, up], [up, up, v], [v, up, up]] {
                let rgb = Array2::from_shape_vec((1, 3), faint.to_vec()).unwrap();
                let faint = convert(rgb.view(), Model::Srgb, model).unwrap();
                let own = faint[[0, hue]];
                let other = row(ty, at((own + 0.25) % 1.0, 0.25, 0.5));
                let got = mixed(ty, &row(ty, faint.into_raw_vec_and_offset().0), &other, 0.5)[hue];
                let off = (got - own - 0.125 + 0.5).rem_euclid(1.0) - 0.5;
                assert!(off.abs() < 1e-3, "{model}: {rgb} went to {got} from {own}");
            }
        }
    }
}

#[test]
fn test_a_mix_with_a_gray_still_blends_every_other_column_and_ends_at_its_inputs() {
    let blue = row(&HSBK, vec![0.625, 1.0, 0.5, 0.75]);
    let white = row(&HSBK, vec![0.0, 0.0, 1.0, 0.25]);
    assert_eq!(mixed(&HSBK, &blue, &white, 0.5), [0.625, 0.5, 0.75, 0.5]);
    assert_eq!(mixed(&HSBK, &blue, &white, 0.0), [0.625, 1.0, 0.5, 0.75]);
    assert_eq!(mixed(&HSBK, &blue, &white, 1.0), [0.0, 0.0, 1.0, 0.25]);
}

#[test]
fn test_two_grays_and_two_faint_colours_take_the_short_way_round() {
    let mid = |c: f32| {
        let (a, b) = (row(&HSV, vec![0.25, c, 0.2]), row(&HSV, vec![0.5, c, 0.8]));
        mixed(&HSV, &a, &b, 0.5)[0]
    };
    assert_eq!(mid(0.0), 0.375);
    assert_eq!(mid(0.01), 0.375);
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
        // Every pair of edge values, in every column, but only in the hue of a model with
        // one: with a gray it takes another rule (test_a_colour_keeps_its_hue_on_the_way_to_and_from_a_gray)
        let n = edge.len() * edge.len();
        let hues = model.unwrap().hue_columns();
        let plain = |j| hues.is_empty() || hues.contains(&j);
        let column = |j, value| if plain(j) { value } else { 0.5 };
        let a = Array2::from_shape_fn((n, cols), |(i, j)| column(j, edge[i / edge.len()]));
        let b = Array2::from_shape_fn((n, cols), |(i, j)| column(j, edge[i % edge.len()]));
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
