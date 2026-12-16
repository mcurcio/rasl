//! The plan dump against Python's: the expected document is what `tools/parity/plans.py`'s
//! `dump` writes for the same graph built from Python's test nodes (`_Ported` in
//! `tests/graph/test_builder.py`). The shipped configs are compared once the config layer
//! builds plans (`v2/parity/plans/`).

mod common;

use common::{builder, fixed, slice, Mock};
use rasl_graph::{OutputPortSpec, PLAN_DUMP_FORMAT};
use rasl_signal::MATRIX;

const PYTHON_DUMP: &str = r#"{"back_edges": [], "config": "test.conf", "edges": [["a", "out", "b", "in", [0, 4], [0, 4], 1, null], ["c", "out", "b", "in", null, [4, null], 1, null], ["b", "out", "d", "in", null, null, 3, null]], "format": 1, "input_counts": {"b": {"in": 6}, "d": {"in": 18}}, "order": ["a", "c", "b", "d"], "output_counts": {"a": {"out": 4}, "b": {"out": 6}, "c": {"out": 2}}, "output_types": {"a": {"out": "MatrixPayload"}, "b": {"out": "MatrixPayload"}, "c": {"out": "MatrixPayload"}, "d": {"out": "MatrixPayload"}}, "routes": {"b": {"in": {"buffer_type": "MatrixPayload", "cols": null, "device_model": null, "ops": [{"dst": [0, 4], "is_back_edge": false, "op": "copy", "source": "a", "source_port": "out", "src": [0, 4]}, {"dst": [4, null], "is_back_edge": false, "op": "copy", "source": "c", "source_port": "out", "src": [0, null]}], "passthrough": null, "passthrough_is_back_edge": false, "rows": 6, "takes_plain": true}}, "d": {"in": {"buffer_type": "MatrixPayload", "cols": null, "device_model": null, "ops": [{"dst": [0, null], "is_back_edge": false, "op": "repeat", "repeat": 3, "repeat_until": null, "source": "b", "source_port": "out", "src": [0, null]}], "passthrough": null, "passthrough_is_back_edge": false, "rows": 18, "takes_plain": true}}}}"#;

#[test]
fn test_plan_dump_matches_python() {
    let mut b = builder(vec![
        Mock::ported(
            "a",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(4))),
            None,
        ),
        Mock::ported(
            "c",
            Some(OutputPortSpec::new(&MATRIX).count(fixed(2))),
            None,
        ),
        Mock::ported(
            "b",
            Some(OutputPortSpec::new(&MATRIX).same_as(&["in"])),
            None,
        ),
        Mock::ported("d", None, None),
    ]);
    b.connect(
        "a",
        "out",
        "b",
        "in",
        slice(0, Some(4)),
        slice(0, Some(4)),
        1,
        None,
    )
    .unwrap();
    b.connect("c", "out", "b", "in", None, slice(4, None), 1, None)
        .unwrap();
    b.connect("b", "out", "d", "in", None, None, 3, None)
        .unwrap();
    let plan = b.build(false).unwrap();
    let expected: serde_json::Value = serde_json::from_str(PYTHON_DUMP).unwrap();
    assert_eq!(plan.plan_dump("test.conf"), expected);
    assert_eq!(expected["format"], PLAN_DUMP_FORMAT);
}
