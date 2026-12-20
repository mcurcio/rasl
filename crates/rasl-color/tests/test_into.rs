//! The out-parameter forms the show thread uses give the same values, bit for bit, as the
//! allocating functions they stand beside (NaN compared as NaN), for every model pair.

use ndarray::Array2;
use rasl_color::payloads::{as_model, as_model_rows, new_generic_color, to_model, type_of_model};
use rasl_color::{convert, convert_finite, convert_finite_into, convert_into, Model};
use rasl_signal::{MatrixPayload, Payload};

/// Seeded values in `-0.25..1.25`, with NaN and inf in some rows.
fn rows(n: usize, width: usize, seed: u64) -> Array2<f32> {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut a = Array2::from_shape_fn((n, width), |_| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (-0.25 + 1.5 * ((state >> 11) as f64 / (1u64 << 53) as f64)) as f32
    });
    a[[1, 0]] = f32::NAN;
    a[[3, width - 1]] = f32::INFINITY;
    a
}

fn same(a: &Array2<f32>, b: &Array2<f32>) -> bool {
    a.dim() == b.dim()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()))
}

#[test]
fn convert_into_and_convert_finite_into_match_their_allocating_forms() {
    for (i, &from) in Model::ALL.iter().enumerate() {
        for &to in &Model::ALL {
            let data = rows(16, from.components(), i as u64);
            let mut out = Array2::from_elem((16, to.components()), 7.0);
            let whole = convert(data.view(), from, to);
            match convert_into(data.view(), from, to, out.view_mut()) {
                Ok(()) => assert!(same(&whole.unwrap(), &out), "convert {from} -> {to}"),
                Err(e) => assert_eq!(whole.unwrap_err().to_string(), e.to_string()),
            }
            let whole = convert_finite(data.view(), from, to).unwrap();
            convert_finite_into(data.view(), from, to, out.view_mut()).unwrap();
            assert!(same(&whole, &out), "convert_finite {from} -> {to}");
        }
    }
}

#[test]
fn as_model_rows_reads_what_as_model_gives() {
    for (i, &from) in Model::ALL.iter().enumerate() {
        let colour = Payload::Matrix(
            MatrixPayload::of_type(
                type_of_model(from),
                rows(12, from.components(), 40 + i as u64),
                rasl_color::payloads::tags(from, "srgb"),
            )
            .unwrap(),
        );
        let finite = Payload::Matrix(
            new_generic_color(
                from,
                rows(12, from.components(), 80 + i as u64).mapv(|v| {
                    if v.is_finite() {
                        v
                    } else {
                        0.5
                    }
                }),
                None,
            )
            .unwrap(),
        );
        for payload in [&colour, &finite] {
            for &to in &Model::ALL {
                let target = type_of_model(to);
                let mut scratch = Array2::zeros((0, 0));
                let read = as_model_rows(payload, target, &mut scratch)
                    .unwrap()
                    .to_owned();
                let whole = as_model(payload, target).unwrap();
                assert!(same(whole.data(), &read), "{from} -> {to}");
            }
        }
    }
}

#[test]
fn to_model_into_matches_to_model() {
    for (i, &from) in Model::ALL.iter().enumerate() {
        let colour = MatrixPayload::of_type(
            type_of_model(from),
            rows(10, from.components(), 120 + i as u64),
            rasl_color::payloads::tags(from, "srgb"),
        )
        .unwrap();
        for &to in &Model::ALL {
            let target = type_of_model(to);
            let into = target
                .to_model_into
                .expect("every model type converts into a buffer");
            let mut out = Array2::zeros((0, 0));
            let whole = to_model(&colour, target).unwrap();
            match into(target, &colour, &mut out).unwrap() {
                None => assert!(std::ptr::eq(whole.data(), colour.data()) || whole == colour),
                Some(tags) => {
                    assert!(same(whole.data(), &out), "{from} -> {to}");
                    assert_eq!(&tags, whole.tags());
                }
            }
        }
    }
}
