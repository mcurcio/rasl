//! `tests/nodes/test_hue_stats_node.py`.

use rasl_graph::testing::TestIo;

use super::*;
use crate::color::hue_stats::HueStatsNode;
use crate::color::PlainConfig;

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];
const GREY: [f32; 3] = [0.5, 0.5, 0.5];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];
const SINGLES: [&str; 6] = [
    "brightness",
    "dark",
    "neutral",
    "coloured",
    "dark_depth",
    "saturation",
];

fn node() -> (HueStatsNode, TestIo) {
    let config: PlainConfig = crate::support::parse(&serde_json::json!({"id": "stats"})).unwrap();
    let n = HueStatsNode::new(&config);
    let io = TestIo::for_node(&n);
    (n, io)
}

fn pull(n: &mut HueStatsNode, io: &mut TestIo, table: &MatrixPayload, stamp: f64) {
    io.set("input", frame(stamp, table.clone()));
    rasl_graph::testing::pull(n, &tick_at(0, 50.0), io).unwrap();
}

fn value(io: &TestIo, port: &str) -> f32 {
    io.last(port).unwrap().payload().as_matrix().unwrap().data()[[0, 0]]
}

fn table_of(data: Array2<f32>) -> MatrixPayload {
    api::new_hue_table(data).unwrap()
}

#[test]
fn test_each_output_is_the_tables_reading_stamped_with_its_timestamp() {
    let (mut n, mut io) = node();
    rasl_graph::testing::pull(&mut n, &tick_at(0, 50.0), &mut io).unwrap();
    assert!(SINGLES
        .iter()
        .chain(["hues"].iter())
        .all(|p| io.written(p).is_empty()));
    let table = measure(
        &cells(&[(RED, 36), (BLUE, 36), (GREY, 36), ([0.05, 0.0, 0.0], 36)]),
        0.07,
    );
    let readings = api::readings(&table);
    for round in 1..=3 {
        pull(&mut n, &mut io, &table, 3.25);
        for (port, want, _) in readings {
            let f = io.last(port).unwrap();
            assert_eq!(f.timestamp(), 3.25);
            assert_eq!(f.payload().as_matrix().unwrap().data().dim(), (1, 1));
            assert!((f64::from(value(&io, port)) - want).abs() <= 1e-6, "{port}");
            assert_eq!(io.written(port).len(), round);
        }
        let hues = io.last("hues").unwrap();
        assert_eq!(hues.timestamp(), 3.25);
        let got = hues.payload().as_matrix().unwrap();
        assert_eq!(got.data().dim(), (360, 1));
        for (g, w) in got.flatten().iter().zip(api::hues(&table).iter()) {
            assert!((f64::from(*g) - w).abs() <= 1e-7);
        }
    }
}

#[test]
fn test_each_output_is_clipped_only_to_its_own_range() {
    let mut data = Array2::<f32>::zeros((362, 7));
    // Col: N 0, PEAK 1, L 2, A 3, B 4, CHROMA 5, SATW 6
    data[[10, 0]] = 0.75;
    data[[10, 2]] = 0.15;
    data[[10, 5]] = 0.3;
    data[[10, 6]] = 0.6;
    data[[361, 0]] = 0.25;
    data[[361, 1]] = 0.25 * 0.4;
    let table = table_of(data);
    let (mut n, mut io) = node();
    pull(&mut n, &mut io, &table, 0.0);
    assert!((value(&io, "saturation") - 2.0).abs() < 1e-6);
    assert!((f64::from(value(&io, "dark_depth")) - api::DARK_PEAK).abs() < 1e-7);
    let parts = value(&io, "coloured") + value(&io, "dark") + value(&io, "neutral");
    assert!((parts - 1.0).abs() <= 1e-4);
    assert!((value(&io, "coloured") - 0.75).abs() < 1e-6);
    let hues = io
        .last("hues")
        .unwrap()
        .payload()
        .as_matrix()
        .unwrap()
        .flatten();
    assert!((hues.iter().sum::<f32>() - value(&io, "coloured")).abs() <= 1e-6);
    assert!((hues.iter().copied().fold(f32::MIN, f32::max) - 0.75).abs() < 1e-6);
    assert_eq!(hues.iter().copied().fold(f32::MAX, f32::min), 0.0);
}

#[test]
fn test_on_random_pictures_the_parts_add_up_and_each_reading_is_in_its_range() {
    let (mut n, mut io) = node();
    let mut rng = rasl_signal::rng::Generator::new(8);
    for t in 0..40 {
        let scale = rng.random_f64();
        let picture = Array2::from_shape_fn((144, 3), |_| (rng.random_f64() * scale) as f32);
        pull(&mut n, &mut io, &measure(&picture, 0.07), f64::from(t));
        let parts = value(&io, "coloured") + value(&io, "dark") + value(&io, "neutral");
        assert!((parts - 1.0).abs() <= 1e-4);
        let depth = f64::from(value(&io, "dark_depth"));
        assert!((0.0..=api::DARK_PEAK + 1e-9).contains(&depth));
        assert!(value(&io, "saturation") >= 0.0);
    }
}

#[test]
fn test_the_brightness_of_the_lit_cells_undoes_the_lift() {
    let (mut n, mut io) = node();
    for (picture, level) in [
        (cells(&[(RED, 144)]), 1.0),
        (cells(&[(GREY, 144)]), 0.5),
        (cells(&[(GREY, 72), (BLACK, 72)]), 0.5),
        (cells(&[(GREY, 72), ([1.0; 3], 72)]), 0.75),
        (cells(&[([0.0, 0.0, 0.4], 72), ([0.0, 0.0, 0.8], 72)]), 0.6),
        (cells(&[(BLACK, 144)]), 0.0),
    ] {
        pull(&mut n, &mut io, &measure(&picture, 0.07), 0.0);
        assert!((value(&io, "brightness") - level).abs() <= 1e-6, "{level}");
    }
}
