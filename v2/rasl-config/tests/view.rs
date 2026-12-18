//! The editor's view of a config (`rasl_config::view`) and its edits of configs that read a
//! graph file shipped with rasl. Ported from Python's `tests/config/test_frames.py`, the
//! `TestTheView` tests of `test_required_settings.py`, and the `TestLocks` and `TestEdits`
//! tests of `test_shipped.py` that go through the view and the editor. Test names are
//! Python's (one renamed, its name shared with a build test: `v2/parity/test-map`).
//!
//! Python's shipped-file tests point rasl at a folder of their own (`glow`, `lamp`); Rust
//! compiles its shipped files in, so these read `rasl:palette`, whose graph types play
//! `Glow`'s part. No shipped file has nodes of its own, so the tests of a shipped frame
//! (`lamp`) are exempt.

mod common;

use std::path::{Path, PathBuf};

use common::Dir;
use rasl_color as _;
use rasl_config::edit::{ConfigEditor, Edit, EditError, EditResult};
use rasl_config::frames::{Frame, FRAME_ID_SEPARATOR};
use rasl_config::view::{describe_config, ConfigView};
use rasl_nodes as _;

fn view(root: &Path) -> ConfigView {
    describe_config(root).unwrap()
}

fn frames_by_node(root: &Path) -> Vec<(String, Option<String>)> {
    let view = view(root);
    assert!(view.error.is_none(), "{:?}", view.error);
    view.nodes
        .iter()
        .map(|n| (n.id.clone(), n.frame.clone()))
        .collect()
}

fn frame(id: &str, label: &str, path: &str, parent: Option<&str>) -> Frame {
    Frame {
        id: id.into(),
        label: label.into(),
        path: path.into(),
        parent: parent.map(Into::into),
    }
}

fn pairs(items: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    items
        .iter()
        .map(|(a, b)| ((*a).to_string(), b.map(str::to_string)))
        .collect()
}

// -- test_frames.py ----------------------------------------------------------------------

const LIB: &str = "\
@snippet tap $name {
    node ConsoleSink $name { connect wave; }
}
graph Glow {
    node Waveform pulse { output_channels 3; }
    node Smooth soft { connect pulse input; }
    output out soft;
}
";

#[test]
fn test_a_file_with_nodes_is_a_frame_and_one_with_only_types_and_snippets_is_not() {
    let dir = Dir::new("frames-types");
    let root = dir.write(
        "root.conf",
        "@include \"lib.conf\";\ngraph { node Waveform wave { output_channels 3; } }\n@include \"a.conf\";\n",
    );
    dir.write(
        "a.conf",
        "graph { node Glow glow {} node ConsoleSink sink { connect glow; } }\n",
    );
    dir.write("lib.conf", LIB);
    let view = view(&root);
    let a = dir.path("a.conf");
    assert_eq!(view.frames, [frame(&a, "a.conf", &a, None)]);
    let nodes: Vec<(String, Option<String>)> = view
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.frame.clone()))
        .collect();
    assert_eq!(
        nodes,
        pairs(&[("wave", None), ("glow", Some(&a)), ("sink", Some(&a))])
    );
    // A type's own inner nodes are never framed, wherever its graph is written
    let [glow] = view.graph_types.as_slice() else {
        panic!("{:?}", view.graph_types)
    };
    assert!(glow.nodes.iter().all(|n| n.frame.is_none()) && glow.nodes.len() == 2);
}

#[test]
fn test_nested_includes_give_parent_chains_and_moving_lines_keeps_the_ids() {
    // outer.conf holds no node itself, only the include of a file that does: it is still a frame
    let dir = Dir::new("frames-nested");
    let root = dir.write(
        "root.conf",
        "graph { node Waveform wave { output_channels 3; } }\n@include \"house/outer.conf\";\n",
    );
    std::fs::create_dir_all(dir.0.join("house/rooms")).unwrap();
    dir.write("house/outer.conf", "@include \"rooms/room.conf\";\n");
    dir.write(
        "house/rooms/room.conf",
        "graph {\n    node Waveform lamp { output_channels 3; }\n    node ConsoleSink desk { connect lamp; }\n}\n",
    );
    let outer = dir.path("house/outer.conf");
    let inner = dir.path("house/rooms/room.conf");
    let inner_id = format!("{outer}{FRAME_ID_SEPARATOR}{inner}");

    let first = view(&root);
    assert_eq!(
        first.frames,
        [
            frame(&outer, "outer.conf", &outer, None),
            frame(&inner_id, "room.conf", &inner, Some(&outer)),
        ]
    );
    assert_eq!(
        frames_by_node(&root),
        pairs(&[
            ("wave", None),
            ("lamp", Some(&inner_id)),
            ("desk", Some(&inner_id))
        ])
    );

    dir.write(
        "house/rooms/room.conf",
        "# moved around\n\ngraph {\n    node ConsoleSink desk { connect lamp; }\n\n\n    node Waveform lamp { output_channels 3; }\n}\n",
    );
    assert_eq!(view(&root).frames, first.frames);
    assert_eq!(
        frames_by_node(&root),
        pairs(&[
            ("wave", None),
            ("desk", Some(&inner_id)),
            ("lamp", Some(&inner_id))
        ])
    );
}

#[test]
fn test_a_use_is_framed_where_it_is_read_not_where_its_snippet_is_written() {
    let dir = Dir::new("frames-use");
    let root = dir.write(
        "root.conf",
        "@include \"lib.conf\";\ngraph { node Waveform wave { output_channels 3; } }\n@include \"a.conf\";\n",
    );
    dir.write("a.conf", "graph { @use tap probe; }\n");
    dir.write("lib.conf", LIB);
    let a = dir.path("a.conf");
    assert_eq!(
        frames_by_node(&root),
        pairs(&[("wave", None), ("probe", Some(&a))])
    );
    let ids: Vec<String> = view(&root).frames.into_iter().map(|f| f.id).collect();
    assert_eq!(ids, [a]);
}

#[test]
fn test_a_root_with_no_includes_has_no_frames() {
    let dir = Dir::new("frames-none");
    let root = dir.write(
        "root.conf",
        "graph { node Waveform wave { output_channels 3; } }\n",
    );
    let view = view(&root);
    assert!(view.frames.is_empty());
    assert_eq!(view.nodes.len(), 1);
    assert!(view.nodes[0].frame.is_none());
}

// -- test_required_settings.py: TestTheView ----------------------------------------------

const GATE: &str = "\
graph Gate {
    input a;
    param lvl th.level;
    param how th.measure;
    param after th.below_for;
    node Threshold th { below_for 2s; connect a; }
    output out th;
}
graph {
    node Waveform w;
    node Gate g { lvl 0.5; connect w; }
}
";

fn door() -> String {
    GATE.replace(
        "graph {\n",
        "graph Door {\n    input a;\n    param level inner.lvl;\n    node Gate inner { connect a; }\n    \
         output out inner;\n}\ngraph {\n",
    )
    .replace(
        "node Gate g { lvl 0.5; connect w; }",
        "node Door d { level 0.25; connect w; }",
    )
}

fn described(name: &str, text: &str) -> ConfigView {
    let dir = Dir::new(name);
    view(&dir.write("rasl.conf", text))
}

#[test]
fn test_the_types_view_and_its_inner_node_report_no_error_for_a_setting_a_param_gives() {
    let view = described("view-param-gives", GATE);
    assert!(view.error.is_none(), "{:?}", view.error);
    let [gate] = view.graph_types.as_slice() else {
        panic!()
    };
    assert_eq!(gate.error, None);
    let nodes: Vec<(&str, Option<&str>)> = gate
        .nodes
        .iter()
        .map(|n| (&*n.id, n.error.as_deref()))
        .collect();
    assert_eq!(nodes, [("th", None)]);
}

#[test]
fn test_each_param_says_whether_it_is_required() {
    let view = described("view-required", GATE);
    let params: Vec<(&str, bool)> = view.graph_types[0]
        .params
        .iter()
        .map(|p| (&*p.name, p.required))
        .collect();
    assert_eq!(params, [("lvl", true), ("how", false), ("after", false)]);
}

#[test]
fn test_the_view_through_a_type_inside_a_type() {
    let view = described("view-door", &door());
    assert!(view.error.is_none(), "{:?}", view.error);
    let [gate, door] = view.graph_types.as_slice() else {
        panic!()
    };
    assert_eq!((&gate.error, &door.error), (&None, &None));
    let nodes: Vec<(&str, Option<&str>)> = door
        .nodes
        .iter()
        .map(|n| (&*n.id, n.error.as_deref()))
        .collect();
    assert_eq!(nodes, [("inner", None)]);
    let params: Vec<(&str, bool)> = door.params.iter().map(|p| (&*p.name, p.required)).collect();
    assert_eq!(params, [("level", true)]);
}

#[test]
fn test_an_inner_field_no_param_gives_is_still_an_error() {
    let view = described(
        "view-inner-field",
        &GATE
            .replace("    param lvl th.level;\n", "")
            .replace("lvl 0.5; ", ""),
    );
    let error = view.graph_types[0].error.clone().unwrap();
    // Python: "level: Field required" (pydantic's words); Rust names the field in serde's
    // (E26: node settings errors are worded by serde, outside the editor)
    assert!(error.contains("missing field `level`"), "{error}");
}

#[test]
fn test_a_node_missing_a_required_setting_keeps_the_rest_of_the_graph_in_view() {
    let view = described(
        "view-missing",
        &GATE.replace(
            "node Gate g { lvl 0.5; connect w; }",
            "node Gate g { connect w; }",
        ),
    );
    let missing = "Node 'g' of type Gate is missing required setting 'lvl'";
    let nodes: Vec<(&str, Option<&str>)> = view
        .nodes
        .iter()
        .map(|n| (&*n.id, n.error.as_deref()))
        .collect();
    assert_eq!(nodes, [("w", None), ("g", Some(missing))]);
    let names: Vec<&str> = view.graph_types.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["Gate"]);
    let messages: Vec<String> = view
        .error
        .unwrap()
        .diagnostics
        .iter()
        .map(|d| d.message.clone())
        .collect();
    assert_eq!(messages, [missing]);
}

#[test]
fn test_an_inner_nodes_other_error_is_named_without_the_setting_a_param_gives() {
    let view = described(
        "view-other-error",
        &GATE.replace("node Threshold th {", "node Threshold th { measure bogus;"),
    );
    let error = view.graph_types[0].error.clone().unwrap();
    // Python: "measure: Input should be ..." (pydantic's words); Rust: serde's (E26)
    assert!(
        error.contains("measure: unknown variant `bogus`"),
        "{error}"
    );
    assert!(!error.contains("level"), "{error}");
}

// -- test_shipped.py: TestLocks, TestEdits -----------------------------------------------

const LOCKED: &str = "a graph file shipped with rasl";

const ROOT: &str = "\
@include \"rasl:palette\";
graph {
    node literal pic color:srgb [[1, 0, 0], [0, 0, 1]];
    node HueHistogram hist { connect pic; }
    node HueSlots left { count 2; connect hist; }
    node ConsoleSink sink { fps 1; connect left; }
}
";

fn root(name: &str) -> (Dir, PathBuf) {
    let dir = Dir::new(name);
    let path = dir.write("rasl.conf", ROOT);
    (dir, path)
}

fn edit(
    path: &Path,
    edits: &[Edit],
    graph_type: Option<&str>,
    preview: bool,
) -> Result<EditResult, EditError> {
    let editor = ConfigEditor::new(path);
    let version = editor.version().unwrap();
    if preview {
        editor.preview(edits, &version, graph_type)
    } else {
        editor.apply(edits, &version, graph_type)
    }
}

/// Python's `test_the_editors_view_shows_the_reason_on_shipped_lines`, through a shipped
/// graph type's lines (no shipped file has nodes of its own).
#[test]
fn test_the_editors_view_shows_the_reason_on_shipped_lines() {
    let (_dir, root) = root("shipped-view");
    let view = view(&root);
    assert!(view.error.is_none(), "{:?}", view.error);
    let slots = view
        .graph_types
        .iter()
        .find(|t| t.name == "HueSlots")
        .unwrap();
    assert_eq!(
        slots.locked.as_deref(),
        Some(format!("is in rasl:palette, {LOCKED}").as_str())
    );
    assert!(slots.params.iter().all(|p| p.locked == slots.locked));
    let left = view.nodes.iter().find(|n| n.id == "left").unwrap();
    assert_eq!(left.locked, None);
}

/// Python's parametrized `test_a_graph_type_edit_is_refused`, on `rasl:palette`'s
/// `HueSlots`, each edit previewed and applied.
#[test]
fn test_a_graph_type_edit_is_refused() {
    let cases = [
        Edit::SetParam {
            name: "speed".into(),
            node: "boost".into(),
            key: "constant_a".into(),
        },
        Edit::RenameNode {
            id: "boost".into(),
            new_id: "lift".into(),
        },
        Edit::SetSetting {
            node: "boost".into(),
            key: "constant_b".into(),
            values: "2".into(),
            index: 0,
            scope: "line".into(),
        },
    ];
    for case in cases {
        for preview in [false, true] {
            let (_dir, root) = root("shipped-type-edit");
            match edit(
                &root,
                std::slice::from_ref(&case),
                Some("HueSlots"),
                preview,
            ) {
                Err(EditError::Refused { index, message }) => {
                    assert_eq!(index, 0);
                    assert!(message.contains("rasl:palette"), "{message}");
                }
                other => panic!("{case:?} not refused: {other:?}"),
            }
            assert_eq!(std::fs::read_to_string(&root).unwrap(), ROOT);
        }
    }
}

#[test]
fn test_edits_to_the_users_own_file_still_apply_and_save() {
    let (_dir, root) = root("shipped-own");
    let result = edit(
        &root,
        &[
            Edit::SetSetting {
                node: "left".into(),
                key: "count".into(),
                values: "3".into(),
                index: 0,
                scope: "line".into(),
            },
            Edit::AddNode {
                type_name: "Waveform".into(),
                id: "extra".into(),
                values: String::new(),
                settings: Vec::new(),
                frame: None,
            },
        ],
        None,
        false,
    )
    .unwrap();
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.saved, [root.to_string_lossy().into_owned()]);
    let text = std::fs::read_to_string(&root).unwrap();
    assert!(
        text.contains("count 3;") && text.contains("node Waveform extra;"),
        "{text}"
    );
}
