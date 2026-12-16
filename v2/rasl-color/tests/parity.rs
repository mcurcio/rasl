//! rasl-color against the Python runtime: every conversion, the sRGB transfer function and light,
//! on the fixtures `fixtures/gen.py` writes. Prints the largest difference per conversion (run with
//! `--nocapture` to see it).

mod common;

use common::{close32, close64, f64s, fixtures, rows, ulps32};
use ndarray::Array2;
use rasl_color::light::{
    peak_light_rows, scale_light_rows, srgb_decode, srgb_encode, Factor, LIGHT_MODELS,
};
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
        let peaks = peak_light_rows(model, input.view()).expect("peak");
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
            let got =
                scale_light_rows(model, input.view(), Factor::PerRow(&factors)).expect("scales");
            let (ulp, abs, bad) = compare(&got, &rows(&entry["scaled"], 3));
            println!("{name:>16} scale_light_rows: max {ulp} ulp, max abs {abs:.3e}");
            assert_eq!(bad, 0, "{name} scale_light_rows: {bad} values outside");
        }
    }
}

#[test]
fn hue_tables_match_python() {
    use rasl_color::hue_table::{self as ht, COLUMNS, ROWS};
    use rasl_signal::bins::SlotKind;
    use rasl_signal::MatrixPayload;

    let fixture = &fixtures()["hue_table"];
    let mut tables = Vec::new();
    for (p, picture) in fixture["pictures"]
        .as_array()
        .expect("pictures")
        .iter()
        .enumerate()
    {
        let model: Model = picture["model"].as_str().unwrap().parse().unwrap();
        let input = rows(&picture["rows"], model.components());
        let cells = ht::read_cells_rows(model, input.view()).expect("reads");
        for (name, got, want) in [
            (
                "lab",
                cells.lab.iter().copied().collect::<Vec<_>>(),
                f64s(&picture["lab"]),
            ),
            ("peak", cells.peak.to_vec(), f64s(&picture["peak"])),
        ] {
            assert_eq!(got.len(), want.len(), "picture {p} {name}");
            for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                assert!(
                    close64(*g, *w),
                    "picture {p} ({model}) {name}[{i}]: {g} vs Python {w}"
                );
            }
        }
        for entry in picture["tables"].as_array().unwrap() {
            let min_saturation = entry["min_saturation"].as_f64().unwrap();
            let table = ht::measure(&cells, min_saturation).expect("measures");
            let want = rows(&entry["data"], COLUMNS);
            assert_eq!(want.shape(), &[ROWS, COLUMNS]);
            let (ulp, abs, bad) = compare(&table.data().to_owned(), &want);
            println!(
                "picture {p:>2} ({model}) at {min_saturation}: table max {ulp} ulp, {abs:.1e} abs"
            );
            assert_eq!(bad, 0, "picture {p} table at {min_saturation}");
            let coloured: Vec<f64> = ht::is_coloured(&cells, min_saturation)
                .iter()
                .map(|&b| f64::from(u8::from(b)))
                .collect();
            assert_eq!(
                coloured,
                f64s(&entry["coloured_cells"]),
                "picture {p} is_coloured"
            );
            let python = ht::new_hue_table(want).expect("Python's table is valid");
            for (name, read) in [
                ("lit", ht::lit as fn(&MatrixPayload) -> f64),
                ("dark", ht::dark),
                ("neutral", ht::neutral),
                ("coloured", ht::coloured),
                ("brightness", ht::brightness),
                ("dark_depth", ht::dark_depth),
                ("saturation", ht::saturation),
            ] {
                let want = entry["readings"][name].as_f64().unwrap();
                assert!(
                    close64(read(&python), want),
                    "picture {p} {name}: {} vs Python {want}",
                    read(&python)
                );
            }
            for (g, w) in ht::hues(&python).iter().zip(f64s(&entry["hues"])) {
                assert!(close64(*g, w), "picture {p} hues: {g} vs {w}");
            }
            tables.push(python);
        }
    }
    let distances = f64s(&fixture["distances"]);
    let n = tables.len();
    for (i, x) in tables.iter().enumerate() {
        for (j, y) in tables.iter().enumerate() {
            let (got, want) = (ht::distance(x, y), distances[i * n + j]);
            assert!(
                close64(got, want),
                "distance({i}, {j}): {got} vs Python {want}"
            );
        }
    }
    let sums = f64s(&fixture["slot_sums"]);
    let sums = Array2::from_shape_vec((sums.len() / COLUMNS, COLUMNS), sums).unwrap();
    let kinds: Vec<SlotKind> = fixture["slot_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| match k.as_u64().unwrap() {
            0 => SlotKind::Empty,
            1 => SlotKind::Range,
            _ => SlotKind::Extra,
        })
        .collect();
    let colors = ht::slot_colors(sums.view(), &kinds).expect("slot colours");
    for (g, w) in colors.iter().zip(f64s(&fixture["slot_colors"])) {
        assert!(close64(*g, w), "slot_colors: {g} vs Python {w}");
    }
}
