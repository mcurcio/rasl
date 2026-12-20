//! `PayloadType::mix_into` for the plain types: linear for matrices and levels, a switch
//! halfway for masks.

use ndarray::{array, Array2};
use rasl_signal::{MatrixPayload, MixError, BOOL, LEVELS, MATRIX};

fn of(ty: &'static rasl_signal::PayloadType, data: Array2<f32>) -> MatrixPayload {
    MatrixPayload::of_type(ty, data, Default::default()).unwrap()
}

#[test]
fn test_matrix_mixes_linearly_in_crossfades_order() {
    let a = of(&MATRIX, array![[0.0, 1.0], [0.3, -2.0]]);
    let b = of(&MATRIX, array![[1.0, 0.0], [0.7, 2.0]]);
    let mut out = Array2::zeros((2, 2));
    MATRIX.mix_into(&a, &b, 0.25, out.view_mut()).unwrap();
    let want = a.data() + &((b.data() - a.data()) * 0.25f32);
    for (x, y) in out.iter().zip(&want) {
        assert_eq!(x.to_bits(), y.to_bits());
    }
}

#[test]
fn test_mix_at_zero_is_the_first_payload() {
    let a = of(&LEVELS, array![[0.1, 0.2, 0.3]]);
    let b = of(&LEVELS, array![[0.9, 0.8, 0.7]]);
    let mut out = Array2::zeros((1, 3));
    LEVELS.mix_into(&a, &b, 0.0, out.view_mut()).unwrap();
    assert_eq!(&out, a.data());
}

#[test]
fn test_bool_switches_halfway() {
    let a = of(&BOOL, array![[0.0, 1.0]]);
    let b = of(&BOOL, array![[1.0, 0.0]]);
    let mut out = Array2::zeros((1, 2));
    BOOL.mix_into(&a, &b, 0.49, out.view_mut()).unwrap();
    assert_eq!(&out, a.data());
    BOOL.mix_into(&a, &b, 0.5, out.view_mut()).unwrap();
    assert_eq!(&out, b.data());
}

#[test]
fn test_mix_refuses_a_payload_of_another_type() {
    let a = of(&MATRIX, array![[0.0]]);
    let b = of(&BOOL, array![[1.0]]);
    let mut out = Array2::zeros((1, 1));
    assert_eq!(
        MATRIX.mix_into(&a, &b, 0.5, out.view_mut()),
        Err(MixError::Types {
            a: "MatrixPayload",
            b: "BoolPayload",
            with: "MatrixPayload"
        })
    );
}

#[test]
fn test_mix_refuses_a_buffer_of_another_shape() {
    let a = of(&MATRIX, array![[0.0, 1.0]]);
    let mut out = Array2::zeros((2, 2));
    assert_eq!(
        MATRIX.mix_into(&a, &a, 0.5, out.view_mut()),
        Err(MixError::Shapes {
            a: [1, 2],
            b: [1, 2],
            out: [2, 2]
        })
    );
}
