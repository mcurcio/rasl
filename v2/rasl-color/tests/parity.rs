//! rasl-color against the Python runtime: every conversion, the sRGB transfer function and light,
//! on the fixtures `fixtures/gen.py` writes. Prints the largest difference per conversion (run with
//! `--nocapture` to see it).

mod common;

use common::{close32, close64, f64s, fixtures, rows, ulps32};
use ndarray::Array2;
use rasl_color::light::{peak_light, scale_light, srgb_decode, srgb_encode, Factor, LIGHT_MODELS};
use rasl_color::{convert, normalize_model, Model};

/// The largest float32 difference between two arrays, and whether every value is within contract 3.
fn compare(rust: &Array2<f32>, python: &Array2<f32>) -> (u64, f32, usize) {
    assert_eq!(rust.shape(), python.shape());
    let (mut worst_ulp, mut worst_abs, mut bad) = (0, 0.0_f32, 0);
    for (&a, &b) in rust.iter().zip(python.iter()) {
        let u = ulps32(a, b);
        if !close32(a, b) {
            bad += 1;
        }
        if u != u64::MAX {
            worst_ulp = worst_ulp.max(u);
            worst_abs = worst_abs.max((a - b).abs());
        } else {
            worst_ulp = u64::MAX;
        }
    }
    (worst_ulp, worst_abs, bad)
}

#[test]
fn every_conversion_matches_python_within_float32_tolerance() {
    let data = fixtures();
    let mut failures = Vec::new();
    let mut overall = 0;
    for (pair, out) in data["convert"].as_object().expect("convert pairs") {
        let (src, dst) = pair.split_once('>').expect("from>to");
        let (from, to) = (normalize_model(src).unwrap(), normalize_model(dst).unwrap());
        let input = rows(&data["inputs"][src]["data"], from.components());
        let want = rows(out, to.components());
        let got = convert(input.view(), from, to).expect("converts");
        let (ulp, abs, bad) = compare(&got, &want);
        overall = overall.max(ulp);
        println!("{pair:>26}: max {ulp:>3} ulp, max abs {abs:.3e}, {bad} outside");
        if bad > 0 {
            failures.push(format!(
                "{pair}: {bad} values outside (max {ulp} ulp, {abs:e} abs)"
            ));
        }
    }
    println!("largest difference over all conversions: {overall} float32 ulp");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn srgb_transfer_function_matches_python() {
    let s = &fixtures()["srgb"];
    let values = f64s(&s["values"]);
    for (name, want, f) in [
        ("decode", f64s(&s["decode"]), srgb_decode as fn(f64) -> f64),
        ("encode", f64s(&s["encode"]), srgb_encode as fn(f64) -> f64),
    ] {
        for (&v, &w) in values.iter().zip(&want) {
            assert!(
                close64(f(v), w),
                "srgb {name}({v}) = {} vs Python {w}",
                f(v)
            );
        }
    }
}

#[test]
fn peak_and_scaled_light_match_python() {
    let light = fixtures()["light"].as_object().expect("light");
    for (name, entry) in light {
        let model: Model = name.parse().unwrap();
        let input = rows(&entry["rows"], model.components());
        let peaks = peak_light(model, input.view()).expect("peak");
        let want = f64s(&entry["peak"]);
        for (i, (&p, &w)) in peaks.iter().zip(&want).enumerate() {
            // float64 out, but read from float32 rows converted in float32 for non-light models
            let tol = if LIGHT_MODELS.contains(&model) {
                1e-12
            } else {
                1e-6
            };
            assert!(
                (p - w).abs() <= tol * w.abs().max(1.0),
                "{name} peak {i}: {p} vs {w}"
            );
        }
        if let Some(factors) = entry.get("factors") {
            let factors = f64s(factors);
            let got = scale_light(model, input.view(), Factor::PerRow(&factors)).expect("scales");
            let (ulp, abs, bad) = compare(&got, &rows(&entry["scaled"], 3));
            println!("{name:>16} scale_light: max {ulp} ulp, max abs {abs:.3e}");
            assert_eq!(bad, 0, "{name} scale_light: {bad} values outside");
        }
    }
}
