//! Pass-through nodes fed a hue table write a plain matrix when their rows break its rule
//! (the `n` column sums to 1). A port of `tests/nodes/test_same_as_hue_table.py`: a
//! pass-through output keeps its input's type while the rows it writes are still of that type
//! (`clone_payload_like`), and falls back to the nearest base, a plain matrix, when they are not.

use ndarray::Array2;
use rasl_color::hue_table::{new_hue_table, Col, COLUMNS, HUE_TABLE, ROWS};
use rasl_graph::node::registry::get_node_type;
use rasl_graph::testing::TestIo;
use rasl_graph::{Node, TickContext};
use rasl_signal::{Frame, MatrixPayload, Payload, MATRIX};
use serde_json::json;

use crate::support::testing::with_id;

/// A valid hue table: every cell in `row`.
fn table(row: usize) -> MatrixPayload {
    let mut data = Array2::<f32>::zeros((ROWS, COLUMNS));
    data[[row, Col::N as usize]] = 1.0;
    data[[row, Col::Peak as usize]] = 0.5;
    data[[row, Col::L as usize]] = 0.5;
    new_hue_table(data).unwrap()
}

/// One follow rate per value of a table: values in even rows follow at once, the rest barely.
fn rates() -> MatrixPayload {
    let mut rates = Array2::<f32>::zeros((ROWS, COLUMNS));
    for (i, mut row) in rates.rows_mut().into_iter().enumerate() {
        if i % 2 == 0 {
            row.fill(1000.0);
        }
    }
    MatrixPayload::new(rates.into_shape_with_order((ROWS * COLUMNS, 1)).unwrap())
}

fn node(name: &str, settings: serde_json::Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(&with_id("n", settings)).unwrap()
}

/// Pull `node` once per table (0.1 s apart), with `extra` frames written to its other inputs;
/// the last frame on `port`.
fn feed(
    mut node: Box<dyn Node>,
    port: &str,
    tables: &[MatrixPayload],
    extra: &[(&str, MatrixPayload)],
) -> Frame {
    let mut io = TestIo::for_node(node.as_ref());
    for (n, table) in tables.iter().enumerate() {
        let at = n as f64;
        io.set("input", Frame::new("t", at, table.clone()));
        for (name, payload) in extra {
            io.set(name, Frame::new("x", at, payload.clone()));
        }
        let tick = TickContext {
            tick: n as u64,
            t: at * 0.1,
            dt: if n > 0 { 0.1 } else { 0.0 },
            wall_time: at * 0.1,
        };
        rasl_graph::testing::pull(&mut *node, &tick, &mut io).unwrap();
    }
    io.last(port).unwrap().clone()
}

fn type_of(frame: &Frame) -> &'static rasl_signal::PayloadType {
    match frame.payload() {
        Payload::Matrix(m) => m.payload_type(),
        Payload::Counter(_) => panic!("a matrix"),
    }
}

fn smooth() -> Box<dyn Node> {
    node("Smooth", json!({"smooth_period": "10s"}))
}

#[test]
fn test_smooth_with_a_rate_per_value_emits_a_plain_matrix() {
    let out = feed(
        smooth(),
        "output",
        &[table(1), table(2)],
        &[("rate", rates())],
    );
    assert!(std::ptr::eq(type_of(&out), &MATRIX));
    let n: f64 = out
        .payload()
        .as_matrix()
        .unwrap()
        .data()
        .column(Col::N as usize)
        .iter()
        .map(|&v| f64::from(v))
        .sum();
    assert!((n - 1.0).abs() > 0.1); // the n column no longer sums to 1
}

#[test]
fn test_smooth_with_one_rate_keeps_the_hue_table() {
    let rate = MatrixPayload::new(Array2::from_elem((1, 1), 3.0));
    let out = feed(smooth(), "output", &[table(1), table(2)], &[("rate", rate)]);
    assert!(std::ptr::eq(type_of(&out), &HUE_TABLE));
}

#[test]
fn test_range_map_that_halves_n_emits_a_plain_matrix() {
    let mut ranges = vec![vec![0.0, 2.0]];
    ranges.extend(std::iter::repeat_n(vec![0.0, 1.0], COLUMNS - 1));
    let out = feed(
        node("RangeMap", json!({"ranges": ranges})),
        "out",
        &[table(3)],
        &[],
    );
    assert!(std::ptr::eq(type_of(&out), &MATRIX));
}

#[test]
fn test_matrix_multiply_that_scales_n_emits_a_plain_matrix() {
    let matrix: Vec<Vec<f64>> = (0..COLUMNS)
        .map(|i| {
            (0..COLUMNS)
                .map(|j| {
                    if i != j {
                        0.0
                    } else if i == Col::N as usize {
                        3.0
                    } else {
                        1.0
                    }
                })
                .collect()
        })
        .collect();
    let out = feed(
        node("MatrixMultiply", json!({"matrix": matrix})),
        "out",
        &[table(3)],
        &[],
    );
    assert!(std::ptr::eq(type_of(&out), &MATRIX));
}

#[test]
fn test_random_map_to_fewer_rows_emits_a_plain_matrix() {
    let out = feed(
        node("RandomMap", json!({"channel_count": 100, "seed": 7})),
        "out",
        &[table(3)],
        &[],
    );
    assert!(std::ptr::eq(type_of(&out), &MATRIX));
    assert_eq!(
        out.payload().as_matrix().unwrap().data().dim(),
        (100, COLUMNS)
    );
}

#[test]
fn test_propagate_mixing_two_moments_emits_a_plain_matrix() {
    // Row 0 has no delay and shows the second table; row 300 the first: two cells counted
    let out = feed(
        node("Propagate", json!({"spread": "1s"})),
        "out",
        &[table(300), table(0)],
        &[],
    );
    assert!(std::ptr::eq(type_of(&out), &MATRIX));
}
