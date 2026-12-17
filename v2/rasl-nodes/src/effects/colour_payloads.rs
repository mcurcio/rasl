//! The effect nodes' tests that need colour payloads or hue tables (rasl-color), ported by name
//! from their Python test files and pulled at the node (the plan-level halves are config tests).

use ndarray::{array, Array2};
use rasl_color::hue_table::{measure, read_cells};
use rasl_color::payloads::model_of;
use rasl_color::{convert, new_color, Model, OKLAB, OKLCH, RGB};
use rasl_graph::node::registry::get_node_type;
use rasl_graph::testing::TestIo;
use rasl_graph::{Node, TickContext};
use rasl_signal::{Frame, MatrixPayload, Payload, PayloadType, MATRIX};
use serde_json::json;

use crate::support::testing::with_id;

fn node(name: &str, settings: serde_json::Value) -> Box<dyn Node> {
    (get_node_type(name).unwrap().build)(&with_id("n", settings)).unwrap()
}

/// One pull of `node` with `inputs` (port, timestamp, payload); the frame written on `port`.
fn pulled(
    node: &mut dyn Node,
    inputs: &[(&str, f64, MatrixPayload)],
    port: &str,
    wall_time: f64,
) -> Frame {
    let mut io = TestIo::for_node(node);
    for (name, at, payload) in inputs {
        io.set(name, Frame::new("t", *at, payload.clone()));
    }
    rasl_graph::testing::pull(
        node,
        &TickContext {
            tick: 0,
            t: 0.0,
            dt: 0.0,
            wall_time,
        },
        &mut io,
    )
    .unwrap();
    io.last(port).unwrap().clone()
}

fn matrix_of(frame: &Frame) -> &MatrixPayload {
    frame.payload().as_matrix().unwrap()
}

fn is_type(frame: &Frame, ty: &'static PayloadType) -> bool {
    std::ptr::eq(matrix_of(frame).payload_type(), ty)
}

/// The hue table of a plain N x 3 sRGB picture: each colour repeated its number of cells.
fn table(parts: &[([f32; 3], usize)]) -> MatrixPayload {
    let rows: Vec<f32> = parts
        .iter()
        .flat_map(|&(c, n)| std::iter::repeat_n(c, n))
        .flatten()
        .collect();
    let picture = MatrixPayload::new(Array2::from_shape_vec((rows.len() / 3, 3), rows).unwrap());
    measure(&read_cells(&Payload::Matrix(picture)).unwrap(), 0.07).unwrap()
}

const RED: [f32; 3] = [1.0, 0.0, 0.0];

#[test]
fn test_colours_of_any_model_come_out_in_that_model() {
    // tests/nodes/test_allocate_node.py
    let oklch = convert(
        array![[0.0f32, 1.0, 0.0], [0.0, 0.0, 1.0]].view(),
        Model::Srgb,
        Model::Oklch,
    )
    .unwrap();
    let mut allocate = node("Allocate", json!({"count": 10, "seed": 1}));
    let shares = MatrixPayload::new(array![[1.0], [0.0]]);
    let out = pulled(
        allocate.as_mut(),
        &[
            (
                "colors",
                1.0,
                new_color(&OKLCH, oklch.clone(), None).unwrap(),
            ),
            ("shares", 1.0, shares),
        ],
        "out",
        1000.0,
    );
    assert!(is_type(&out, &OKLCH));
    let data = matrix_of(&out).data();
    assert_eq!(data.dim(), (10, 3));
    assert!(data.rows().into_iter().all(|r| r == oklch.row(0)));
}

#[test]
fn test_oklab_in_gives_oklab_out_with_a_black_last_row() {
    // tests/nodes/test_pad_rows_node.py
    let colours = array![[0.6f32, 0.1, 0.05], [0.4, -0.1, 0.0]];
    let input = new_color(&OKLAB, colours.clone(), None).unwrap();
    let out = pulled(
        node("PadRows", json!({})).as_mut(),
        &[("input", 6.0, input.clone())],
        "out",
        0.0,
    );
    assert!(is_type(&out, &OKLAB) && out.timestamp() == 6.0);
    let data = matrix_of(&out).data();
    assert_eq!(data.dim(), (3, 3));
    assert_eq!(data.slice(ndarray::s![..2, ..]), colours);
    assert!(data.row(2).iter().all(|&v| v == 0.0));
    assert!(!std::sync::Arc::ptr_eq(
        matrix_of(&out).shared_data(),
        input.shared_data()
    ));
}

#[test]
fn test_pad_rows_a_hue_table_in_gives_a_plain_matrix_out() {
    // tests/nodes/test_pad_rows_node.py: n no longer sums to 1
    let out = pulled(
        node("PadRows", json!({"value": 1.0})).as_mut(),
        &[("input", 6.0, table(&[(RED, 4)]))],
        "out",
        0.0,
    );
    assert!(is_type(&out, &MATRIX));
    assert_eq!(matrix_of(&out).data().dim(), (363, 7));
}

#[test]
fn test_select_columns_a_hue_table_in_gives_a_plain_matrix_out() {
    // tests/nodes/test_select_columns_node.py::test_a_hue_table_in_gives_a_plain_matrix_out
    let hue_table = table(&[(RED, 3), ([0.0, 0.0, 0.0], 1)]);
    let out = pulled(
        node("SelectColumns", json!({"columns": [0]})).as_mut(),
        &[("input", 3.0, hue_table)],
        "out",
        0.0,
    );
    assert!(is_type(&out, &MATRIX));
    let data = matrix_of(&out).data();
    assert_eq!(data.dim(), (362, 1));
    assert!((data[[361, 0]] - 0.25).abs() <= 1e-6);
    let colour = new_color(&OKLAB, array![[0.5, 0.1, 0.0]], None).unwrap();
    let out = pulled(
        node("SelectColumns", json!({"columns": [0]})).as_mut(),
        &[("input", 3.0, colour)],
        "out",
        0.0,
    );
    assert!(is_type(&out, &MATRIX)); // a colour's column is no colour
}

#[test]
fn test_the_payload_type_is_kept() {
    // tests/nodes/test_propagate_node.py
    for ty in [&RGB, &OKLAB, &MATRIX] {
        let input = if std::ptr::eq(ty, &MATRIX) {
            MatrixPayload::new(Array2::zeros((4, 3)))
        } else {
            new_color(ty, Array2::zeros((4, 3)), None).unwrap()
        };
        let out = pulled(
            node("Propagate", json!({"spread": "1s"})).as_mut(),
            &[("input", 0.0, input)],
            "out",
            0.0,
        );
        assert!(is_type(&out, ty));
        assert_eq!(matrix_of(&out).data().dim(), (4, 3));
    }
}

#[test]
fn test_random_map_preserves_color_payload_type() {
    let input = new_color(&RGB, array![[0.1, 0.4, 0.7]], None).unwrap();
    let out = pulled(
        node("RandomMap", json!({"seed": 99})).as_mut(),
        &[("input", 0.0, input)],
        "out",
        0.0,
    );
    assert_eq!(model_of(matrix_of(&out)), Some(Model::Srgb));
}

#[test]
fn test_matrix_multiply_preserves_color_payload_type() {
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let input = new_color(&OKLAB, array![[0.1, 0.3, 0.5]], None).unwrap();
    let out = pulled(
        node("MatrixMultiply", json!({"matrix": identity})).as_mut(),
        &[("input", 0.0, input.clone())],
        "out",
        0.0,
    );
    assert_eq!(model_of(matrix_of(&out)), Some(Model::Oklab));
    assert_eq!(matrix_of(&out).data(), input.data());
}

#[test]
fn test_range_map_preserves_color_payload_type() {
    let input = new_color(&RGB, array![[0.2, 0.4, 0.6]], None).unwrap();
    let ranges = [[0.0, 1.0], [0.0, 1.0], [0.0, 1.0]];
    let out = pulled(
        node("RangeMap", json!({"ranges": ranges})).as_mut(),
        &[("input", 0.0, input.clone())],
        "out",
        0.0,
    );
    assert_eq!(model_of(matrix_of(&out)), Some(Model::Srgb));
    let data = matrix_of(&out).data();
    assert!(data
        .iter()
        .zip(input.data())
        .all(|(a, b)| (a - b).abs() <= 1e-7 * b.abs()));
}

fn lab_rows() -> MatrixPayload {
    new_color(&OKLAB, array![[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]], None).unwrap()
}

#[test]
fn test_an_oklab_matrix_reshaped_to_its_own_width_stays_oklab() {
    // At the node; the plan's half (output_types) is a config test
    let out = pulled(
        node("Reshape", json!({"components": 3})).as_mut(),
        &[("input", 0.0, lab_rows())],
        "output",
        0.0,
    );
    assert!(is_type(&out, &OKLAB));
    assert_eq!(matrix_of(&out).data(), lab_rows().data());
}

#[test]
fn test_a_reshape_to_another_width_is_a_plain_matrix() {
    let out = pulled(
        node("Reshape", json!({"components": 1})).as_mut(),
        &[("input", 0.0, lab_rows())],
        "output",
        0.0,
    );
    assert!(is_type(&out, &MATRIX));
}
