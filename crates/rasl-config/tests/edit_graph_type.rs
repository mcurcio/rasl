//! Ported from Python's `tests/config/test_edit_graph_type.py`: edits of a graph type's graph,
//! a batch sent with `graph_type`. Test names are Python's; a parametrized test is one Rust
//! test looping over its cases.
//!
//! The type is written in an included file and its nodes in two files, so ripples into
//! other files show in the preview. The running graph has a node `wave` and so does the
//! type's graph: a batch on the type must never touch the running one.

mod common;

use std::path::{Path, PathBuf};

use common::Dir;
use rasl_config::build::load_config;
use rasl_config::edit::{ConfigEditor, Edit, EditError, EditResult};
use rasl_config::reload::{plan_update, NextPlan};
use rasl_config::view::describe_config;
use rasl_nodes as _;
use rasl_runtime::RunPlan;

const TYPES: &str = "\
graph Glow {
    param rate wave.fps;
    param period smooth.smooth_period;
    input level;
    node Waveform wave { output_channels 3; fps 10; }
    node Smooth smooth { smooth_period 1s; connect wave input; connect level reset; }
    node Smooth halo { smooth_period 3s; connect smooth input; }
    node Color tint srgb { connect wave; }
    output out smooth;
    output raw wave;
}
";

const ROOT: &str = "\
@include \"types.conf\";
graph {
    node Waveform wave { output_channels 1; }
    node Glow left { rate 30; period 2s; connect wave; }
    node ConsoleSink sink { connect left dmx[0~3]; connect left.raw dmx[3~6]; }
    @include \"room.conf\";
}
";

const ROOM: &str = "\
node Glow right { rate 20; connect wave level; }
node ConsoleSink sink2 { connect right.raw; }
";

const FAN_OUT: &str = "param period smooth.smooth_period halo.smooth_period;";

fn root(name: &str) -> (Dir, PathBuf) {
    let dir = Dir::new(name);
    dir.write("types.conf", TYPES);
    dir.write("room.conf", ROOM);
    let path = dir.write("rasl.conf", ROOT);
    (dir, path)
}

fn apply_to(
    path: &Path,
    edits: &[Edit],
    graph_type: Option<&str>,
) -> Result<EditResult, EditError> {
    let editor = ConfigEditor::new(path);
    editor.apply(edits, &editor.version().unwrap(), graph_type)
}

fn apply(path: &Path, edits: &[Edit]) -> Result<EditResult, EditError> {
    apply_to(path, edits, Some("Glow"))
}

fn saved_to(path: &Path, edits: &[Edit], graph_type: Option<&str>) -> EditResult {
    let result = apply_to(path, edits, graph_type).unwrap();
    assert!(result.ok, "{:?}", result.error);
    result
}

fn saved(path: &Path, edits: &[Edit]) -> EditResult {
    saved_to(path, edits, Some("Glow"))
}

fn preview(path: &Path, edits: &[Edit]) -> Result<EditResult, EditError> {
    let editor = ConfigEditor::new(path);
    editor.preview(edits, &editor.version().unwrap(), Some("Glow"))
}

fn refused(result: Result<EditResult, EditError>, wanted: &str) -> usize {
    match result {
        Err(EditError::Refused { index, message }) => {
            assert!(message.contains(wanted), "{message:?} lacks {wanted:?}");
            index
        }
        other => panic!("not refused: {other:?}"),
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn plan_ids(path: &Path) -> Vec<String> {
    load_config(path)
        .unwrap()
        .nodes()
        .ids()
        .map(|id| id.to_string())
        .collect()
}

fn add_node(type_name: &str, id: &str, settings: &[(&str, &str)]) -> Edit {
    Edit::AddNode {
        type_name: type_name.into(),
        id: id.into(),
        values: String::new(),
        settings: settings
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        frame: None,
    }
}

fn remove_node(id: &str) -> Edit {
    Edit::RemoveNode { id: id.into() }
}

fn rename_node(id: &str, new_id: &str) -> Edit {
    Edit::RenameNode {
        id: id.into(),
        new_id: new_id.into(),
    }
}

fn set_setting(node: &str, key: &str, values: &str) -> Edit {
    Edit::SetSetting {
        node: node.into(),
        key: key.into(),
        values: values.into(),
        index: 0,
        scope: "line".into(),
    }
}

fn add_port(kind: &str, name: &str, source: Option<&str>) -> Edit {
    Edit::AddPort {
        kind: kind.into(),
        name: name.into(),
        source: source.map(Into::into),
    }
}

fn rename_port(name: &str, new_name: &str) -> Edit {
    Edit::RenamePort {
        name: name.into(),
        new_name: new_name.into(),
    }
}

fn set_param(name: &str, node: &str, key: &str) -> Edit {
    Edit::SetParam {
        name: name.into(),
        node: node.into(),
        key: key.into(),
    }
}

fn rename_type(new_name: &str) -> Edit {
    Edit::RenameGraphType {
        new_name: new_name.into(),
    }
}

// -- TestNodeEditsInsideAType ------------------------------------------------------------

#[test]
fn test_add_and_connect_place_the_node_in_the_types_graph() {
    let (dir, root) = root("type-add");
    let result = saved(
        &root,
        &[
            add_node("Smooth", "calm", &[("smooth_period", "4s")]),
            Edit::Connect {
                source: "halo".into(),
                target: "calm".into(),
                port: Some("input".into()),
                repeat: None,
                repeat_until: None,
            },
        ],
    );
    assert!(dir.read("types.conf").contains(
        "    node Smooth halo { smooth_period 3s; connect smooth input; }\n    node Smooth calm {\n"
    ));
    assert!(read(&root) == ROOT && dir.read("room.conf") == ROOM);
    let ids = plan_ids(&root);
    assert!(ids.contains(&"left/calm".into()) && ids.contains(&"right/calm".into()));
    assert_eq!(result.nodes_of_type, ["left", "right"]);
}

#[test]
fn test_a_node_with_no_neighbour_goes_at_the_end_of_the_types_block() {
    let (dir, root) = root("type-spare");
    saved(&root, &[add_node("Waveform", "spare", &[])]);
    assert!(dir
        .read("types.conf")
        .ends_with("    output raw wave;\n    node Waveform spare;\n}\n"));
}

#[test]
fn test_remove_takes_the_nodes_readers_in_the_types_graph() {
    let (dir, root) = root("type-remove");
    saved(&root, &[remove_node("halo")]);
    assert!(!dir.read("types.conf").contains("halo"));
}

#[test]
fn test_a_node_a_setting_or_port_names_is_not_removed() {
    let (_dir, root) = root("type-named");
    refused(
        apply(&root, &[remove_node("smooth")]),
        "setting 'period', output 'out' of graph Glow: remove the setting or port first",
    );
}

#[test]
fn test_rename_rewrites_the_connect_param_and_output_lines() {
    let (dir, root) = root("type-rename");
    saved(&root, &[rename_node("smooth", "soft")]);
    let text = dir.read("types.conf");
    assert!(text.contains("param period soft.smooth_period;"));
    assert!(text.contains("node Smooth soft {") && text.contains("connect soft input;"));
    assert!(text.contains("output out soft;"));
    assert!(plan_ids(&root).contains(&"left/soft".into()));
}

#[test]
fn test_a_node_only_a_params_second_target_names_is_not_removed() {
    // Mutation probe: looking at targets[0] only would remove halo
    let (dir, root) = root("type-second-target");
    dir.write(
        "types.conf",
        &TYPES.replace("param period smooth.smooth_period;", FAN_OUT),
    );
    refused(
        apply(&root, &[remove_node("halo")]),
        "Node 'halo' is named by the setting 'period' of graph Glow",
    );
}

#[test]
fn test_rename_rewrites_a_params_second_target_and_leaves_the_first() {
    let (dir, root) = root("type-rename-second");
    dir.write(
        "types.conf",
        &TYPES.replace("param period smooth.smooth_period;", FAN_OUT),
    );
    saved(&root, &[rename_node("halo", "glow")]);
    assert!(dir
        .read("types.conf")
        .contains("param period smooth.smooth_period glow.smooth_period;"));
    assert!(plan_ids(&root).contains(&"left/glow".into()));
}

#[test]
fn test_setting_a_fan_out_param_writes_the_one_target_given() {
    let (dir, root) = root("type-fan-out");
    dir.write(
        "types.conf",
        &TYPES.replace("param period smooth.smooth_period;", FAN_OUT),
    );
    saved(&root, &[set_param("period", "halo", "smooth_period")]);
    assert!(dir
        .read("types.conf")
        .contains("param period halo.smooth_period;"));
}

#[test]
fn test_a_batch_on_a_type_never_touches_the_running_graphs_node_of_that_id() {
    // Mutation probe (c): the running graph also has a node 'wave', read by 'left' and 'right'
    let (dir, root) = root("type-own-wave");
    saved(&root, &[rename_node("wave", "osc")]);
    assert!(read(&root) == ROOT && dir.read("room.conf") == ROOM);
    let text = dir.read("types.conf");
    assert!(text.contains("node Waveform osc {") && text.contains("param rate osc.fps;"));
    assert!(text.contains("output raw osc;"));
    assert!(
        text.contains("connect osc input;")
            && text.contains("node Color tint srgb { connect osc; }")
    );
}

#[test]
fn test_connect_disconnect_settings_and_values() {
    let (dir, root) = root("type-several");
    saved(
        &root,
        &[
            Edit::Disconnect {
                source: "smooth".into(),
                target: "halo".into(),
                port: Some("input".into()),
            },
            Edit::Connect {
                source: "wave".into(),
                target: "halo".into(),
                port: Some("input".into()),
                repeat: None,
                repeat_until: None,
            },
            set_setting("halo", "smooth_period", "5s"),
            Edit::RemoveSetting {
                node: "wave".into(),
                key: "fps".into(),
                index: 0,
            },
            Edit::SetNodeValues {
                node: "tint".into(),
                values: "hsl".into(),
            },
        ],
    );
    // a line added to a one-line block starts a new line
    let text = dir
        .read("types.conf")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("node Smooth halo { smooth_period 5s; connect wave input; }"),
        "{text}"
    );
    assert!(
        text.contains("node Waveform wave { output_channels 3; }"),
        "{text}"
    );
    assert!(
        text.contains("node Color tint hsl { connect wave; }"),
        "{text}"
    );
    assert_eq!(read(&root), ROOT);
}

#[test]
fn test_an_unknown_node_is_named_in_the_types_graph() {
    let (_dir, root) = root("type-unknown");
    refused(
        apply(&root, &[remove_node("sink")]),
        "No node 'sink' in graph Glow",
    );
}

// -- TestPorts ---------------------------------------------------------------------------

#[test]
fn test_renaming_an_output_rewrites_its_readers_in_every_file() {
    // Mutation probe (a): a reader in an included file left behind.
    let (_dir, root) = root("ports-rename-output");
    let result = preview(&root, &[rename_port("raw", "direct")]).unwrap();
    assert!(result.ok, "{:?}", result.error);
    let names: Vec<String> = result
        .changes
        .iter()
        .map(|c| {
            Path::new(&c.path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["rasl.conf", "types.conf", "room.conf"]);
    let diff = result.diff();
    assert!(diff.contains(
        "+    node ConsoleSink sink { connect left dmx[0~3]; connect left.direct dmx[3~6]; }"
    ));
    assert!(diff.contains("+node ConsoleSink sink2 { connect right.direct; }"));
    assert!(diff.contains("+    output direct wave;"));
    assert_eq!(result.nodes_of_type, ["left", "right"]);
    assert_eq!(read(&root), ROOT); // a preview writes nothing
}

#[test]
fn test_renaming_an_input_rewrites_the_lines_into_it_and_the_inner_readers() {
    let (dir, root) = root("ports-rename-input");
    saved(&root, &[rename_port("level", "gate")]);
    let types = dir.read("types.conf");
    assert!(types.contains("    input gate;\n") && types.contains("connect gate reset;"));
    assert!(dir
        .read("room.conf")
        .contains("node Glow right { rate 20; connect wave gate; }"));
    assert_eq!(read(&root), ROOT); // `connect wave;` names no port
}

#[test]
fn test_removing_the_default_output_removes_its_plain_readers() {
    let (dir, root) = root("ports-remove-output");
    saved(&root, &[Edit::RemovePort { name: "out".into() }]);
    assert!(!dir.read("types.conf").contains("output out"));
    assert!(read(&root).contains("node ConsoleSink sink { connect left.raw dmx[3~6]; }"));
    assert_eq!(dir.read("room.conf"), ROOM);
}

#[test]
fn test_removing_an_input_removes_the_lines_into_it_inside_and_out() {
    let (dir, root) = root("ports-remove-input");
    saved(
        &root,
        &[Edit::RemovePort {
            name: "level".into(),
        }],
    );
    assert!(!dir.read("types.conf").contains("level"));
    // the default input's plain line
    assert!(read(&root).contains("node Glow left { rate 30; period 2s; }"));
    assert!(dir
        .read("room.conf")
        .contains("node Glow right { rate 20; }"));
}

#[test]
fn test_new_ports_are_written_by_their_kind() {
    let (dir, root) = root("ports-new");
    saved(
        &root,
        &[
            add_port("input", "boost", None),
            add_port("output", "soft", Some("halo")),
        ],
    );
    let text = dir.read("types.conf");
    assert!(text.contains("    input level;\n    input boost;\n"));
    assert!(text.contains("    output raw wave;\n    output soft halo;\n}"));
}

#[test]
fn test_a_bad_or_taken_port_name_is_refused() {
    let cases = [
        (
            add_port("output", "raw", Some("wave")),
            "graph Glow already has an output 'raw'",
        ),
        (
            add_port("input", "halo", None),
            "graph Glow has a node 'halo'",
        ),
        (add_port("input", "a/b", None), "'a/b' is not a port name"),
        (
            add_port("output", "x", Some("nope")),
            "No node 'nope' in graph Glow",
        ),
        (
            rename_port("raw", "out"),
            "graph Glow already has an output 'out'",
        ),
        (
            Edit::RemovePort {
                name: "nope".into(),
            },
            "graph Glow has no port 'nope'",
        ),
    ];
    for (edit, message) in cases {
        let (_dir, root) = root("ports-bad");
        refused(apply(&root, &[edit]), message);
    }
}

// -- TestParams --------------------------------------------------------------------------

#[test]
fn test_removing_a_setting_removes_it_from_every_node_of_the_type() {
    let (dir, root) = root("params-remove");
    let result = saved(
        &root,
        &[Edit::RemoveParam {
            name: "rate".into(),
        }],
    );
    assert!(!dir.read("types.conf").contains("param rate"));
    assert!(read(&root).contains("node Glow left { period 2s; connect wave; }"));
    assert!(dir
        .read("room.conf")
        .contains("node Glow right { connect wave level; }"));
    assert_eq!(result.nodes_of_type, ["left", "right"]);
}

#[test]
fn test_a_new_setting_goes_after_the_others_and_an_existing_one_is_retargeted() {
    let (dir, root) = root("params-new");
    saved(
        &root,
        &[
            set_param("glow", "halo", "smooth_period"),
            set_param("period", "halo", "smooth_period"),
        ],
    );
    assert!(dir.read("types.conf").starts_with(
        "graph Glow {\n    param rate wave.fps;\n    param period halo.smooth_period;\n    param glow halo.smooth_period;\n    input level;\n"
    ));
}

#[test]
fn test_an_unknown_setting_is_refused() {
    let (_dir, root) = root("params-unknown");
    refused(
        apply(
            &root,
            &[Edit::RemoveParam {
                name: "nope".into(),
            }],
        ),
        "graph Glow has no setting 'nope'",
    );
}

// -- TestRenameAndRemoveTheType ----------------------------------------------------------

#[test]
fn test_renaming_rewrites_every_node_line_and_restarts_nothing() {
    let (dir, root) = root("type-rename-all");
    let (running, _) = RunPlan::from_execution_plan(load_config(&root).unwrap());
    saved(
        &root,
        &[
            rename_type("Pulse"),
            set_setting("halo", "smooth_period", "3s"),
        ],
    );
    assert!(dir.read("types.conf").starts_with("graph Pulse {\n"));
    assert!(
        read(&root).contains("node Pulse left {")
            && dir.read("room.conf").contains("node Pulse right {")
    );

    let update = plan_update(&running, next_plan(&root));
    // Reloading the same files restarts each graph type's input node today (E26: a reload
    // bug outside the editor), so the rename must restart nothing beyond that
    let unchanged = {
        let (dir_b, root_b) = self::root("type-rename-baseline");
        let (before, _) = RunPlan::from_execution_plan(load_config(&root_b).unwrap());
        let update = plan_update(&before, next_plan(&root_b));
        drop(dir_b);
        update
    };
    assert_eq!(summary(update), summary(unchanged));
}

fn next_plan(root: &Path) -> NextPlan {
    let (plan, nodes) = RunPlan::from_execution_plan(load_config(root).unwrap());
    NextPlan {
        plan,
        nodes,
        transition: 0.0,
    }
}

type Summary = Option<(Vec<String>, Vec<String>, Vec<String>, usize, Vec<String>)>;

fn summary(update: Option<rasl_runtime::PlanUpdate>) -> Summary {
    let ids = |ids: &[std::sync::Arc<str>]| ids.iter().map(|id| id.to_string()).collect();
    update.map(|u| {
        (
            ids(&u.added),
            ids(&u.removed),
            ids(&u.restarted),
            u.updated.len(),
            ids(&u.rerouted),
        )
    })
}

#[test]
fn test_a_node_written_with_a_type_line_is_renamed_too() {
    let dir = Dir::new("type-line");
    let path = dir.write(
        "rasl.conf",
        "graph G { node Waveform w; output out w; }\ngraph {\n    node solo { type G; }\n}\n",
    );
    saved_to(&path, &[rename_type("H")], Some("G"));
    assert_eq!(
        read(&path),
        "graph H { node Waveform w; output out w; }\ngraph {\n    node solo { type H; }\n}\n"
    );
}

#[test]
fn test_a_built_in_or_malformed_name_is_refused() {
    let cases = [
        ("Waveform", "'Waveform' is the name of a built-in node type"),
        // an alias counts
        (
            "SineSourceNode",
            "'SineSourceNode' is the name of a built-in node type",
        ),
        ("2x", "'2x' is not a type name"),
        // $ would match before the newline
        ("Shine\n", "'Shine\n' is not a type name"),
        ("Glow", "A graph type 'Glow' already exists"),
    ];
    for (name, message) in cases {
        let (_dir, root) = root("type-bad-name");
        refused(apply(&root, &[rename_type(name)]), message);
    }
}

#[test]
fn test_removing_is_refused_while_a_node_is_of_the_type_then_done() {
    // Mutation probe (b): removing it anyway leaves a config that does not build.
    let (dir, root) = root("type-remove-type");
    refused(
        apply(&root, &[Edit::RemoveGraphType]),
        "graph Glow is the type of 'left', 'right'",
    );
    assert_eq!(dir.read("types.conf"), TYPES);

    for node in ["left", "right"] {
        saved_to(&root, &[remove_node(node)], None);
    }
    let result = saved(&root, &[Edit::RemoveGraphType]);
    assert_eq!(dir.read("types.conf"), "");
    assert!(result.nodes_of_type.is_empty());
    load_config(&root).unwrap();
}

#[test]
fn test_removing_is_refused_while_another_types_graph_holds_a_node_of_it() {
    let dir = Dir::new("type-remove-held");
    let path = dir.write(
        "rasl.conf",
        "graph G { node Waveform w; output out w; }\ngraph Room { node G inner; output out inner; }\ngraph {\n    node Waveform w;\n}\n",
    );
    refused(
        apply_to(&path, &[Edit::RemoveGraphType], Some("G")),
        "graph G is the type of 'inner' in graph Room",
    );
}

#[test]
fn test_removing_is_the_only_edit_of_its_batch() {
    let (_dir, root) = root("type-remove-alone");
    let index = refused(
        apply(&root, &[remove_node("halo"), Edit::RemoveGraphType]),
        "RemoveGraphType is the only edit of its batch",
    );
    assert_eq!(index, 1);
}

// -- TestScopeAndLocks -------------------------------------------------------------------

#[test]
fn test_an_unknown_type_is_refused() {
    let (_dir, root) = root("scope-unknown");
    refused(
        apply_to(&root, &[remove_node("halo")], Some("Nope")),
        "No graph type 'Nope' in the config",
    );
}

#[test]
fn test_a_line_of_the_types_graph_written_in_a_snippet_is_locked() {
    let dir = Dir::new("scope-snippet");
    let path = dir.write(
        "rasl.conf",
        "@snippet calm $name { node Smooth $name { smooth_period 1s; connect wave input; } }\ngraph G {\n    node Waveform wave { output_channels 3; }\n    @use calm soft;\n    output out soft;\n}\ngraph {\n    node G g;\n}\n",
    );
    refused(
        apply_to(
            &path,
            &[set_setting("soft", "smooth_period", "2s")],
            Some("G"),
        ),
        "written in @snippet calm; it is locked",
    );
}

#[test]
fn test_detach_in_a_types_graph_writes_the_nodes_of_the_use_in_its_place() {
    let dir = Dir::new("scope-detach");
    let path = dir.write(
        "rasl.conf",
        "@snippet pair $id $sink { node Waveform $id; node ConsoleSink $sink { connect $id; } }\ngraph Glow {\n    @use pair inner inner_sink;\n    node Waveform w2;\n    output out w2;\n}\ngraph {\n    node Glow left;\n    node ConsoleSink sink { connect left; }\n}\n",
    );
    saved(
        &path,
        &[Edit::Detach {
            node: "inner".into(),
        }],
    );
    let text = read(&path);
    assert!(!text.contains("@use pair inner"), "{text}");
    assert!(text.contains("    node Waveform inner;\n"), "{text}");
    assert!(
        text.contains("    node ConsoleSink inner_sink {\n        connect inner;\n    }\n"),
        "{text}"
    );
    let ids = plan_ids(&path);
    for id in ["left/inner", "left/inner_sink", "left/w2"] {
        assert!(ids.contains(&id.to_string()), "{ids:?}");
    }
}

#[test]
fn test_a_ripple_onto_a_locked_line_is_refused() {
    let (dir, root) = root("scope-ripple");
    dir.write(
        "room.conf",
        "@snippet reader $name { node ConsoleSink $name { connect right.raw; } }\nnode Glow right { rate 20; connect wave level; }\n@use reader sink2;\n",
    );
    refused(
        preview(&root, &[rename_port("raw", "direct")]),
        "written in @snippet reader; it is locked",
    );
}

#[test]
fn test_the_view_lists_the_type_with_its_ports_settings_and_nodes() {
    let (_dir, root) = root("scope-view");
    let view = describe_config(&root).unwrap();
    assert!(view.error.is_none(), "{:?}", view.error);
    let [glow] = view.graph_types.as_slice() else {
        panic!("{:?}", view.graph_types)
    };
    assert_eq!(
        (
            &*glow.name,
            glow.place.line,
            &glow.locked,
            &glow.used_by,
            &glow.error
        ),
        (
            "Glow",
            1,
            &None,
            &vec!["left".to_string(), "right".to_string()],
            &None
        )
    );
    let params: Vec<(&str, Vec<(&str, &str)>)> = glow
        .params
        .iter()
        .map(|p| {
            (
                &*p.name,
                p.targets.iter().map(|t| (&*t.node, &*t.key)).collect(),
            )
        })
        .collect();
    assert_eq!(
        params,
        [
            ("rate", vec![("wave", "fps")]),
            ("period", vec![("smooth", "smooth_period")])
        ]
    );
    let inputs: Vec<(&str, &[String], bool)> = glow
        .inputs
        .iter()
        .map(|p| (&*p.name, p.types.as_slice(), p.default))
        .collect();
    assert_eq!(inputs, [("level", &["matrix".to_string()][..], true)]);
    let outputs: Vec<(&str, bool)> = glow.outputs.iter().map(|p| (&*p.name, p.default)).collect();
    assert_eq!(outputs, [("out", true), ("raw", false)]);
    let nodes: Vec<(&str, usize)> = glow
        .nodes
        .iter()
        .map(|n| (&*n.id, n.plan_nodes.len()))
        .collect();
    assert_eq!(
        nodes,
        [("wave", 0), ("smooth", 0), ("halo", 0), ("tint", 0)]
    );
    assert!(glow
        .edges
        .iter()
        .any(|e| e.source_node.as_deref() == Some("level")
            && e.target == "smooth"
            && e.target_port.as_deref() == Some("reset")));
}

#[test]
fn test_the_view_of_a_type_follows_the_rules_its_nodes_run_by() {
    let dir = Dir::new("type-view-rules");
    let path = dir.write(
        "rasl.conf",
        "graph Blend {\n    input a;\n    param amount mix.mix;\n    node Math mix { operation lerp; connect a a; }\n    output out mix;\n}\ngraph Room {\n    node Waveform w { output_channels 3; }\n    node Blend left { amount 0.5; nope 1; connect w; }\n    output out left;\n}\ngraph {\n    node Waveform w;\n}\n",
    );
    let view = describe_config(&path).unwrap();
    let [blend, room] = view.graph_types.as_slice() else {
        panic!("{:?}", view.graph_types)
    };
    assert_eq!(
        room.error.as_deref(),
        Some("Invalid config for node 'left': Blend has no setting 'nope' (its settings: amount)")
    );
    let outputs: Vec<(&str, &[String])> = room
        .outputs
        .iter()
        .map(|p| (&*p.name, p.types.as_slice()))
        .collect();
    assert_eq!(outputs, [("out", blend.outputs[0].types.as_slice())]);
    assert!(!room.outputs[0].types.is_empty());
    let left = room.nodes.iter().find(|n| n.id == "left").unwrap();
    let names: Vec<&str> = left.outputs.iter().map(|p| &*p.name).collect();
    assert!(names == ["out"] && left.plan_nodes.is_empty());
}
