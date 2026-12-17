//! `PayloadType::mix_into`, the blend the reload crossfade and the cue stack run on the
//! show thread: it allocates and frees nothing, refusals included, and its colour blend gives
//! the Crossfade node's numbers.

use ndarray::{array, Array2};
use rasl_color::{new_color, new_generic_color, Model, COLOR, HSL, OKLAB, RGB};
use rasl_graph::testing::alloc::{allocations, CountingAllocator};
use rasl_graph::testing::{pull, TestIo};
use rasl_graph::{get_node_type, TickContext};
use rasl_signal::{Frame, MatrixPayload, PayloadType, BOOL, LEVELS, MATRIX};
use serde_json::json;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Link the node registry in.
use rasl_nodes as _;

fn of(ty: &'static PayloadType, data: Array2<f32>) -> MatrixPayload {
    MatrixPayload::of_type(ty, data, Default::default()).unwrap()
}

fn ramp(rows: usize, cols: usize, offset: f32) -> Array2<f32> {
    Array2::from_shape_fn((rows, cols), |(i, j)| {
        ((i * cols + j) as f32 * 0.013 + offset).fract()
    })
}

/// Allocator calls made by 100 mixes at changing weights into one buffer.
fn mix_calls(ty: &'static PayloadType, a: &MatrixPayload, b: &MatrixPayload) -> u64 {
    let mut out = Array2::<f32>::zeros(a.data().raw_dim());
    allocations(|| {
        for k in 0..100 {
            ty.mix_into(a, b, k as f32 / 99.0, out.view_mut()).unwrap();
        }
    })
}

#[test]
fn test_mix_allocates_nothing() {
    let cases: [(&'static PayloadType, MatrixPayload, MatrixPayload); 6] = [
        (
            &MATRIX,
            of(&MATRIX, ramp(512, 1, 0.0)),
            of(&MATRIX, ramp(512, 1, 0.5)),
        ),
        (
            &LEVELS,
            of(&LEVELS, ramp(170, 3, 0.0)),
            of(&LEVELS, ramp(170, 3, 0.5)),
        ),
        (
            &BOOL,
            of(&BOOL, ramp(64, 1, 0.0)),
            of(&BOOL, ramp(64, 1, 0.5)),
        ),
        (
            &RGB,
            new_color(&RGB, ramp(300, 3, 0.0), None).unwrap(),
            new_color(&RGB, ramp(300, 3, 0.5), None).unwrap(),
        ),
        (
            &HSL,
            new_color(&HSL, ramp(300, 3, 0.0), None).unwrap(),
            new_color(&HSL, ramp(300, 3, 0.5), None).unwrap(),
        ),
        (
            &COLOR,
            new_generic_color(Model::Oklch, ramp(300, 3, 0.0), None).unwrap(),
            new_generic_color(Model::Oklch, ramp(300, 3, 0.5), None).unwrap(),
        ),
    ];
    for (ty, a, b) in &cases {
        assert_eq!(mix_calls(ty, a, b), 0, "{}", ty.class_name);
    }
}

#[test]
fn test_a_refused_mix_allocates_nothing() {
    let a = new_generic_color(Model::Hsl, ramp(8, 3, 0.0), None).unwrap();
    let b = new_generic_color(Model::Oklab, ramp(8, 3, 0.5), None).unwrap();
    let wide = of(&MATRIX, ramp(8, 4, 0.0));
    let narrow = of(&MATRIX, ramp(8, 3, 0.0));
    let mut out = Array2::<f32>::zeros((8, 3));
    let calls = allocations(|| {
        assert!(COLOR.mix_into(&a, &b, 0.5, out.view_mut()).is_err());
        assert!(MATRIX
            .mix_into(&wide, &narrow, 0.5, out.view_mut())
            .is_err());
        assert!(RGB.mix_into(&narrow, &narrow, 0.5, out.view_mut()).is_err());
    });
    assert_eq!(calls, 0);
}

/// The Crossfade node halfway through a 1 s fade (one pull at 0, one 0.5 s later) gives what
/// `mix_into` gives at 0.5, bit for bit, in a model with a hue column and one without.
#[test]
fn test_mix_matches_the_crossfade_node() {
    for (ty, c0, c1) in [
        (&HSL, ramp(40, 3, 0.1), ramp(40, 3, 0.8)),
        (&OKLAB, ramp(40, 3, 0.2), ramp(40, 3, 0.6)),
    ] {
        let (a, b) = (
            new_color(ty, c0, None).unwrap(),
            new_color(ty, c1, None).unwrap(),
        );
        let node_type = get_node_type("Crossfade").unwrap();
        let mut node = (node_type.build)(&json!({"id": "x", "seconds": 1.0})).unwrap();
        let mut io = TestIo::for_node(node.as_ref());
        io.set("input0", Frame::new("t", 0.0, a.clone()));
        io.set("input1", Frame::new("t", 0.0, b.clone()));
        let select = |io: &mut TestIo, v: f32| {
            io.set("selector", Frame::new("t", 0.0, of(&BOOL, array![[v]])));
        };
        let at = |t: f64, dt: f64| TickContext {
            tick: 0,
            t,
            dt,
            wall_time: t,
        };
        select(&mut io, 0.0);
        pull(node.as_mut(), &at(0.0, 0.0), &mut io).unwrap();
        select(&mut io, 1.0);
        pull(node.as_mut(), &at(0.5, 0.5), &mut io).unwrap();
        let got = io
            .last("out")
            .unwrap()
            .payload()
            .as_matrix()
            .unwrap()
            .data()
            .clone();
        let mut want = Array2::zeros(got.raw_dim());
        ty.mix_into(&a, &b, 0.5, want.view_mut()).unwrap();
        for (x, y) in got.iter().zip(&want) {
            assert_eq!(x.to_bits(), y.to_bits(), "{}", ty.class_name);
        }
    }
}

/// Every registered matrix type says how it mixes, unless it is known not to blend: the
/// `mix` hook is not inherited, so a continuous type that forgot it would switch halfway
/// through a fade instead of blending.
#[test]
fn test_every_matrix_type_declares_a_mix_or_is_known_not_to_blend() {
    const SWITCHES: [&str; 2] = ["BoolPayload", "HueTablePayload"];
    for (name, ty) in rasl_signal::payload_registry() {
        if ty.kind != rasl_signal::PayloadKind::Matrix {
            continue;
        }
        assert!(
            ty.mix.is_some() || SWITCHES.contains(&ty.class_name),
            "payload type {name} ({}) declares no mix: add one, or list it here if it must switch",
            ty.class_name
        );
    }
}
