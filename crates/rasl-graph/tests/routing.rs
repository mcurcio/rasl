//! `tests/graph/test_routing.py`, by name.

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use common::*;
use ndarray::Array2;
use rasl_graph::{
    CopySliceOp, EdgeOp, GraphBuilder, InputPortProgram, InputPortSpec, OutputPortSpec,
    RepeatSliceOp, Slice,
};
use rasl_signal::{Frame, MatrixPayload, MetaValue, Metadata, MATRIX};

fn copy(
    src_start: usize,
    src_end: Option<usize>,
    dst_start: usize,
    dst_end: Option<usize>,
) -> CopySliceOp {
    CopySliceOp {
        source: Arc::from("a"),
        source_port: Arc::from("out"),
        is_back_edge: false,
        src_start,
        src_end,
        dst_start,
        dst_end,
    }
}

fn repeat(
    src_start: usize,
    src_end: Option<usize>,
    dst_start: usize,
    dst_end: Option<usize>,
    times: usize,
    until: Option<usize>,
) -> RepeatSliceOp {
    RepeatSliceOp {
        source: Arc::from("a"),
        source_port: Arc::from("out"),
        is_back_edge: false,
        src_start,
        src_end,
        dst_start,
        dst_end,
        repeat: times,
        repeat_until: until,
    }
}

fn filled(n: usize) -> Array2<f32> {
    Array2::from_elem((n, 1), -1.0)
}

fn flat(a: &Array2<f32>) -> Vec<f32> {
    a.iter().copied().collect()
}

// TestCopySliceOp

#[test]
fn test_a_slice_lands_at_its_destination_and_nothing_else_is_written() {
    let mut dst = filled(6);
    copy(2, Some(5), 1, None).populate(&mut dst, rows(8, 1, 0.0).view());
    assert_eq!(flat(&dst), [-1.0, 2.0, 3.0, 4.0, -1.0, -1.0]);
}

#[test]
fn test_an_open_slice_runs_to_the_source_end_and_stops_at_the_destination_end() {
    let mut dst = filled(4);
    copy(5, None, 2, None).populate(&mut dst, rows(10, 1, 0.0).view());
    assert_eq!(flat(&dst), [-1.0, -1.0, 5.0, 6.0]);
}

#[test]
fn test_rows_are_elements_so_every_component_moves_together() {
    let mut dst = Array2::zeros((2, 3));
    copy(1, Some(3), 0, None).populate(&mut dst, rows(4, 3, 0.0).view());
    assert_eq!(flat(&dst), [1.0, 1.0, 1.0, 2.0, 2.0, 2.0]);
}

#[test]
fn test_required_rows_follows_the_destination_end_or_the_source_slice() {
    assert_eq!(copy(0, None, 0, Some(7)).required_rows(100), 7);
    assert_eq!(copy(2, Some(5), 10, None).required_rows(100), 13);
    assert_eq!(copy(4, None, 1, None).required_rows(10), 7);
}

// TestRepeatSliceOp

#[test]
fn test_a_sliced_fixed_source_repeats_the_slice_not_the_whole_output() {
    let mut dst = filled(14);
    let op = repeat(4, None, 0, None, 2, None);
    assert_eq!(op.required_rows(10), 12);
    op.populate(&mut dst, rows(10, 1, 0.0).view());
    assert_eq!(
        flat(&dst),
        [4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, -1.0, -1.0]
    );
}

#[test]
fn test_a_sliced_variable_source_repeats_what_arrived() {
    let mut dst = filled(12);
    repeat(4, None, 0, None, 3, None).populate(&mut dst, rows(7, 1, 0.0).view());
    assert_eq!(
        flat(&dst),
        [4.0, 5.0, 6.0, 4.0, 5.0, 6.0, 4.0, 5.0, 6.0, -1.0, -1.0, -1.0]
    );
}

#[test]
fn test_repeat_until_fills_that_many_rows_and_cuts_the_last_copy_short() {
    let mut dst = filled(8);
    let op = repeat(0, Some(3), 1, None, 1, Some(5));
    assert_eq!(op.required_rows(10), 6);
    op.populate(&mut dst, rows(10, 1, 0.0).view());
    assert_eq!(flat(&dst), [-1.0, 0.0, 1.0, 2.0, 0.0, 1.0, -1.0, -1.0]);
}

#[test]
fn test_copies_stop_at_the_destination_end() {
    let mut dst = filled(5);
    repeat(0, Some(2), 0, Some(3), 4, None).populate(&mut dst, rows(2, 1, 7.0).view());
    assert_eq!(flat(&dst), [7.0, 8.0, 7.0, -1.0, -1.0]);
}

/// Between two bounded slices a repeat is the copies it stands for, each at its own rows,
/// whatever length the source arrives at.
#[test]
fn test_a_bounded_repeat_writes_what_its_copies_would() {
    for arrived in [0, 1, 3, 4, 6, 9] {
        let src = rows(arrived, 1, 0.0);
        let mut once = filled(12);
        repeat(1, Some(5), 2, Some(10), 2, None).populate(&mut once, src.view());
        let mut each = filled(12);
        copy(1, Some(5), 2, Some(6)).populate(&mut each, src.view());
        copy(1, Some(5), 6, Some(10)).populate(&mut each, src.view());
        assert_eq!(once, each, "{arrived} rows arrived");
    }
}

#[test]
fn test_a_short_source_leaves_the_rest_of_each_copy_unwritten() {
    let mut dst = filled(8);
    repeat(0, Some(4), 0, Some(8), 2, None).populate(&mut dst, rows(1, 1, 7.0).view());
    assert_eq!(flat(&dst), [7.0, -1.0, -1.0, -1.0, 7.0, -1.0, -1.0, -1.0]);
}

// TestInputPortProgram

fn node(id: &str, count: Option<usize>) -> Mock {
    let mut out = OutputPortSpec::new(&MATRIX);
    if let Some(n) = count {
        out = out.count(fixed(n));
    }
    Mock::ported(id, Some(out), None)
}

type Conn = (&'static str, Option<Slice>, Option<Slice>, usize);

fn program(nodes: Vec<Mock>, connections: Vec<Conn>) -> InputPortProgram {
    let mut b: GraphBuilder = builder(nodes);
    for (source, ss, ts, times) in connections {
        b.connect(source, "out", "b", "in", ss, ts, times, None)
            .unwrap();
    }
    let mut plan = b.build(true).unwrap();
    plan.input_programs
        .remove(&(Arc::from("b"), Arc::from("in")))
        .unwrap()
}

fn tagged(data: Array2<f32>, topic: &str) -> Frame {
    let mut metadata = Metadata::new();
    metadata.insert(Arc::from("from"), MetaValue::Str(Arc::from(topic)));
    Frame::with_all(topic, 1.5, MatrixPayload::new(data), Arc::new(metadata))
}

struct Run {
    program: InputPortProgram,
    reads: RefCell<Vec<(String, String, bool)>>,
}

impl Run {
    fn new(program: InputPortProgram) -> Self {
        Self {
            program,
            reads: RefCell::new(Vec::new()),
        }
    }

    fn pull(&mut self, frames: &BTreeMap<&str, Frame>) -> Option<Frame> {
        let reads = &self.reads;
        let resolve = |node: &str, port: &str, back: bool| {
            reads.borrow_mut().push((node.into(), port.into(), back));
            frames.get(node).cloned()
        };
        self.program.populate(&resolve).unwrap()
    }
}

fn values(frame: &Frame) -> Vec<f32> {
    frame.payload().as_matrix().unwrap().flatten()
}

#[test]
fn test_one_whole_connection_hands_over_the_upstream_frame_itself() {
    let mut run = Run::new(program(
        vec![node("a", Some(3)), node("b", None)],
        vec![("a", None, None, 1)],
    ));
    assert_eq!(
        run.program.passthrough,
        Some((Arc::from("a"), Arc::from("out")))
    );
    assert!(run.program.ops.is_empty());
    let sent = tagged(rows(3, 1, 0.0), "t");
    let got = run.pull(&BTreeMap::from([("a", sent.clone())])).unwrap();
    assert!(Arc::ptr_eq(
        got.payload().as_matrix().unwrap().shared_data(),
        sent.payload().as_matrix().unwrap().shared_data()
    ));
    assert_eq!(
        *run.reads.borrow(),
        [("a".to_string(), "out".to_string(), false)]
    );
}

#[test]
fn test_no_upstream_frame_builds_no_frame() {
    let mut run = Run::new(program(
        vec![node("a", Some(2)), node("b", None)],
        vec![("a", slice(0, Some(2)), None, 1)],
    ));
    assert!(run.pull(&BTreeMap::new()).is_none());
}

#[test]
fn test_sliced_connections_are_assembled_in_one_frame() {
    let mut run = Run::new(program(
        vec![node("a", Some(5)), node("c", Some(2)), node("b", None)],
        vec![
            ("a", slice(1, Some(3)), slice(0, Some(2)), 1),
            ("c", None, slice(4, None), 1),
        ],
    ));
    let built = run
        .pull(&BTreeMap::from([
            ("a", tagged(rows(5, 1, 0.0), "a")),
            ("c", tagged(rows(2, 1, 10.0), "c")),
        ]))
        .unwrap();
    assert_eq!(values(&built), [1.0, 2.0, 0.0, 0.0, 10.0, 11.0]);
    assert_eq!((built.topic(), built.timestamp()), ("a", 1.5));
    assert_eq!(
        built.metadata().get("from"),
        Some(&MetaValue::Str(Arc::from("a")))
    );
}

#[test]
fn test_rows_no_connection_wrote_this_pull_are_zero_not_last_pulls() {
    let mut b = builder(vec![
        node("a", Some(2)),
        node("c", Some(2)),
        Mock::ported("b", None, Some(InputPortSpec::new(&MATRIX).count(fixed(4)))),
    ]);
    b.connect("a", "out", "b", "in", None, slice(0, Some(2)), 1, None)
        .unwrap();
    b.connect("c", "out", "b", "in", None, slice(2, Some(4)), 1, None)
        .unwrap();
    let mut plan = b.build(true).unwrap();
    let mut run = Run::new(
        plan.input_programs
            .remove(&(Arc::from("b"), Arc::from("in")))
            .unwrap(),
    );
    run.pull(&BTreeMap::from([
        ("a", frame(rows(2, 1, 1.0))),
        ("c", frame(rows(2, 1, 5.0))),
    ]));
    let built = run
        .pull(&BTreeMap::from([("a", frame(rows(2, 1, 1.0)))]))
        .unwrap();
    assert_eq!(values(&built), [1.0, 2.0, 0.0, 0.0]);
}

#[test]
fn test_a_ports_length_is_fixed_and_a_silent_source_leaves_zeros() {
    let mut run = Run::new(program(
        vec![node("a", Some(2)), node("c", Some(2)), node("b", None)],
        vec![
            ("a", None, slice(0, Some(2)), 1),
            ("c", None, slice(2, Some(4)), 1),
        ],
    ));
    assert_eq!(run.program.fixed_rows, Some(4));
    let built = run
        .pull(&BTreeMap::from([("a", frame(rows(2, 1, 1.0)))]))
        .unwrap();
    assert_eq!(values(&built), [1.0, 2.0, 0.0, 0.0]);
}

#[test]
fn test_a_sliced_repeat_through_the_builder_keeps_the_slice() {
    let mut run = Run::new(program(
        vec![node("a", Some(10)), node("b", None)],
        vec![("a", slice(4, None), None, 2)],
    ));
    let built = run
        .pull(&BTreeMap::from([("a", frame(rows(10, 1, 0.0)))]))
        .unwrap();
    assert_eq!(
        values(&built),
        [4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]
    );
}

#[test]
fn test_a_built_frame_has_the_type_the_port_takes() {
    let mut run = Run::new(program(
        vec![
            Mock::ported("a", Some(OutputPortSpec::new(&RGB).count(fixed(3))), None),
            Mock::ported("b", None, Some(InputPortSpec::new(&RGB))),
        ],
        vec![("a", slice(0, Some(2)), None, 2)],
    ));
    let built = run
        .pull(&BTreeMap::from([(
            "a",
            typed_frame(&RGB, Some("srgb"), rows(3, 3, 0.0)),
        )]))
        .unwrap();
    let m = built.payload().as_matrix().unwrap();
    assert_eq!(m.payload_type(), &RGB);
    assert_eq!((m.count(), m.channels()), (4, 3));
}

#[test]
fn test_a_back_edge_is_read_as_one() {
    let mut b = builder(vec![node("a", Some(2)), node("b", Some(2))]);
    b.connect("a", "out", "b", "in", None, slice(0, Some(2)), 1, None)
        .unwrap();
    b.connect("b", "out", "a", "in", None, slice(0, Some(2)), 1, None)
        .unwrap();
    let plan = b.build(true).unwrap();
    assert!(plan.cycle_warning.is_some());
    let mut flags: Vec<Vec<bool>> = plan
        .input_programs
        .values()
        .map(|p| {
            p.ops
                .iter()
                .map(|op| match op {
                    EdgeOp::Copy(c) => c.is_back_edge,
                    EdgeOp::Repeat(r) => r.is_back_edge,
                })
                .collect()
        })
        .collect();
    flags.sort();
    assert_eq!(flags, [vec![false], vec![true]]);
}

// Python's test_a_built_frame_is_unchanged_by_the_next_pull_and_reused_at_the_one_after
// holds the first frame while the third pull refills its array. Rust double-buffers the
// same way but never rewrites a frame a reader still holds: then it allocates and counts a
// fallback.
fn data_ptr(frame: &Frame) -> *const Array2<f32> {
    Arc::as_ptr(frame.payload().as_matrix().unwrap().shared_data())
}

fn two_row_run() -> Run {
    Run::new(program(
        vec![node("a", Some(2)), node("b", None)],
        vec![("a", slice(0, Some(2)), None, 1)],
    ))
}

#[test]
fn test_a_built_frame_is_unchanged_by_the_next_pull_and_its_array_reused_at_the_one_after_once_let_go(
) {
    let mut run = two_row_run();
    let pull = |run: &mut Run, start: f32| {
        run.pull(&BTreeMap::from([("a", frame(rows(2, 1, start)))]))
            .unwrap()
    };
    let first = pull(&mut run, 1.0);
    let first_data = data_ptr(&first);
    let second = pull(&mut run, 7.0);
    assert_eq!(values(&first), [1.0, 2.0], "unchanged by the next pull");
    assert_ne!(data_ptr(&second), first_data);
    drop(first);
    let third = pull(&mut run, 3.0);
    assert_eq!(
        data_ptr(&third),
        first_data,
        "reused at the pull after next"
    );
    assert_eq!(values(&second), [7.0, 8.0]);
    assert_eq!(run.program.fallbacks(), 0);
}

#[test]
fn test_a_frame_still_held_two_pulls_later_is_never_rewritten_and_counts_a_fallback() {
    let mut run = two_row_run();
    let pull = |run: &mut Run, start: f32| {
        run.pull(&BTreeMap::from([("a", frame(rows(2, 1, start)))]))
            .unwrap()
    };
    let first = pull(&mut run, 1.0);
    let second = pull(&mut run, 7.0);
    let third = pull(&mut run, 3.0);
    assert_eq!(values(&first), [1.0, 2.0]);
    assert_eq!(values(&second), [7.0, 8.0]);
    assert_eq!(values(&third), [3.0, 4.0]);
    assert_eq!(run.program.fallbacks(), 1);
}

// Python's test_a_source_that_fails_its_type_check_publishes_nothing also checks that the
// port keeps its last good frame; ports are the runtime's, so that half is rasl-runtime's.
#[test]
fn test_a_source_that_fails_its_type_check_builds_no_frame() {
    let mut run = Run::new(program(
        vec![
            Mock::ported("a", Some(OutputPortSpec::new(&RGB).count(fixed(2))), None),
            Mock::ported("b", None, Some(InputPortSpec::new(&RGB))),
        ],
        vec![("a", slice(0, Some(2)), None, 1)],
    ));
    run.pull(&BTreeMap::from([(
        "a",
        typed_frame(&RGB, Some("srgb"), rows(2, 3, 0.0)),
    )]))
    .unwrap();
    let bad = frame(rows(2, 2, 0.0));
    let error = run
        .program
        .populate(&|_, _, _| Some(bad.clone()))
        .unwrap_err();
    assert!(
        error.to_string().starts_with("a.out into b.in: "),
        "{error}"
    );
}

#[test]
fn a_device_port_converts_each_colour_source_to_its_model() {
    let mut device = InputPortSpec::new(&MATRIX);
    device.device_model = Some(&RGB);
    let mut run = Run::new(program(
        vec![
            Mock::ported("a", Some(OutputPortSpec::new(&HSL).count(fixed(1))), None),
            Mock::ported(
                "c",
                Some(OutputPortSpec::new(&MATRIX).count(fixed(1))),
                None,
            ),
            Mock::ported("b", None, Some(device)),
        ],
        vec![
            ("a", None, slice(0, Some(1)), 1),
            ("c", None, slice(1, Some(2)), 1),
        ],
    ));
    let frames = BTreeMap::from([
        ("a", typed_frame(&HSL, Some("hsl"), rows(1, 3, 0.0))),
        ("c", frame(rows(1, 3, 5.0))),
    ]);
    let resolve = |node: &str, _: &str, _: bool| frames.get(node).cloned();
    let built = run.program.populate(&resolve).unwrap().unwrap();
    // The colour is converted; plain rows stay raw; the mix is handed on as a plain matrix
    assert_eq!(values(&built), [100.0, 100.0, 100.0, 5.0, 5.0, 5.0]);
    assert_eq!(built.payload().payload_type(), &MATRIX);
}

#[test]
fn a_device_model_without_a_conversion_is_refused_when_the_plan_is_built() {
    let mut device = InputPortSpec::new(&MATRIX);
    device.device_model = Some(&COLOR);
    let mut b = builder(vec![
        Mock::ported("a", Some(OutputPortSpec::new(&HSL).count(fixed(1))), None),
        Mock::ported("b", None, Some(device)),
    ]);
    b.connect("a", "out", "b", "in", None, None, 1, None)
        .unwrap();
    let error = b.build(false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "b.in's device model ColorPayload has no to_model: the crate that declares it must set \
         PayloadType::to_model"
    );
}

/// A colour port built from sliced sources hands on the same type, tags and values at every
/// pull: the first runs the model's `from_data`, later ones reuse its type and tags.
#[test]
fn a_sliced_colour_port_keeps_its_model_type_and_tags_at_every_pull() {
    let graphs = common::fixtures::graphs();
    let graph = &graphs
        .iter()
        .find(|(name, _)| name.as_str() == "sliced_colour_fan_in")
        .expect("fixture")
        .1;
    let mut plan = common::fixtures::build(graph);
    let colour = |rows: usize, value: f32| {
        let data = Array2::from_shape_fn((rows, 3), |(r, c)| value + (r * 3 + c) as f32 / 100.0);
        let tags = rasl_signal::Tags {
            model: Some(Arc::from("srgb")),
            encoding: None,
        };
        Frame::new("t", 0.0, MatrixPayload::of_type(&RGB, data, tags).unwrap())
    };
    let (a, b) = (colour(4, 0.1), colour(2, 0.5));
    let resolve = |node: &str, _port: &str, _back: bool| match node {
        "rgb" => Some(a.clone()),
        _ => Some(b.clone()),
    };
    let program = plan
        .input_programs
        .iter_mut()
        .find(|(key, _)| &*key.0 == "strip")
        .expect("strip.in")
        .1;
    let pulls: Vec<_> = (0..3)
        .map(|_| program.populate(&resolve).unwrap().expect("a frame"))
        .collect();
    for frame in &pulls {
        let rasl_signal::Payload::Matrix(m) = frame.payload() else {
            panic!("a matrix");
        };
        assert_eq!(m.payload_type().class_name, "RgbColorPayload");
        assert_eq!(m.tags().model.as_deref(), Some("srgb"));
        assert_eq!(m.tags().encoding, None);
        assert_eq!(m.data().dim(), (5, 3));
        assert_eq!(m.data().row(0)[0], 0.1);
        assert_eq!(m.data().row(3)[0], 0.5);
    }
}
