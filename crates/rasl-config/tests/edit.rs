//! Ported from Python's `tests/config/test_edit.py`: graph edits written to the config files.
//! Test names are Python's.

mod common;

use std::path::Path;
use std::sync::{Arc, Barrier};

use common::Dir;
use rasl_config::build::load_config;
use rasl_config::edit::{Authoring, ConfigEditor, Edit, EditError, EditResult};
use rasl_config::view::describe_config;
use rasl_nodes as _;

const BASE: &str = "\
graph {
    # the clock
    node cron minute * * * * *;

    node Waveform hue {
        output_channels 4;
    }

    node ConsoleSink sink {
        fps 1;
        connect minute;  # the tick
    }
}
";

fn config(name: &str) -> (Dir, std::path::PathBuf) {
    let dir = Dir::new(name);
    let path = dir.write("rasl.conf", BASE);
    (dir, path)
}

fn apply(path: &Path, edits: &[Edit]) -> Result<EditResult, EditError> {
    let editor = ConfigEditor::new(path);
    editor.apply(edits, &editor.version().unwrap(), None)
}

fn preview(path: &Path, edits: &[Edit]) -> EditResult {
    let editor = ConfigEditor::new(path);
    editor
        .preview(edits, &editor.version().unwrap(), None)
        .unwrap()
}

/// `apply`, for a batch that must save.
fn saved(path: &Path, edits: &[Edit]) -> EditResult {
    let result = apply(path, edits).unwrap();
    assert!(result.ok, "{:?}", result.error);
    result
}

/// The message of a refused batch, after checking that the refusal is at `index`.
fn refused_at(result: Result<EditResult, EditError>, index: usize) -> String {
    match result {
        Err(EditError::Refused { index: at, message }) => {
            assert_eq!(at, index, "{message}");
            message
        }
        other => panic!("not refused: {other:?}"),
    }
}

fn refused(result: Result<EditResult, EditError>) -> String {
    match result {
        Err(EditError::Refused { message, .. }) => message,
        other => panic!("not refused: {other:?}"),
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn add_node(type_name: &str, id: &str) -> Edit {
    Edit::AddNode {
        type_name: type_name.into(),
        id: id.into(),
        values: String::new(),
        settings: Vec::new(),
        frame: None,
    }
}

fn add_node_with(type_name: &str, id: &str, settings: &[(&str, &str)]) -> Edit {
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

fn add_node_in(type_name: &str, id: &str, frame: Option<String>) -> Edit {
    Edit::AddNode {
        type_name: type_name.into(),
        id: id.into(),
        values: String::new(),
        settings: Vec::new(),
        frame,
    }
}

fn connect(source: &str, target: &str) -> Edit {
    Edit::Connect {
        source: source.into(),
        target: target.into(),
        port: None,
        repeat: None,
        repeat_until: None,
    }
}

fn disconnect(source: &str, target: &str) -> Edit {
    Edit::Disconnect {
        source: source.into(),
        target: target.into(),
        port: None,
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

fn set_setting(node: &str, key: &str, values: &str, index: i64, scope: &str) -> Edit {
    Edit::SetSetting {
        node: node.into(),
        key: key.into(),
        values: values.into(),
        index,
        scope: scope.into(),
    }
}

// -- TestAddNode -------------------------------------------------------------------------

#[test]
fn test_a_node_without_connections_goes_at_the_end_of_the_graph_block() {
    let (_dir, path) = config("add-end");
    saved(
        &path,
        &[add_node_with("ConsoleSink", "debug", &[("fps", "2")])],
    );
    assert_eq!(
        read(&path),
        BASE.replace(
            "        connect minute;  # the tick\n    }\n}\n",
            "        connect minute;  # the tick\n    }\n    node ConsoleSink debug {\n        fps 2;\n    }\n}\n",
        )
    );
    load_config(&path).unwrap();
}

#[test]
fn test_a_node_fed_by_another_goes_right_after_it() {
    let (_dir, path) = config("add-after");
    saved(
        &path,
        &[
            add_node_with("ConsoleSink", "debug", &[("fps", "2")]),
            connect("minute", "debug"),
        ],
    );
    let text = read(&path);
    assert!(
        text.contains(
            "    node cron minute * * * * *;\n\n    node ConsoleSink debug {\n        fps 2;\n"
        ),
        "{text}"
    );
    assert!(text.contains("        connect minute;\n    }\n"), "{text}");
    let plan = load_config(&path).unwrap();
    assert!(plan.edges().any(|e| &*e.source == "minute"
        && &*e.source_port == "out"
        && &*e.target == "debug"
        && &*e.target_port == "dmx"));
}

#[test]
fn test_a_node_feeding_another_goes_right_before_it() {
    let (_dir, path) = config("add-before");
    saved(
        &path,
        &[
            disconnect("minute", "sink"),
            Edit::AddNode {
                type_name: "cron".into(),
                id: "hour".into(),
                values: "0 * * * *".into(),
                settings: Vec::new(),
                frame: None,
            },
            connect("hour", "sink"),
        ],
    );
    let text = read(&path);
    assert!(
        text.find("node cron hour 0 * * * *;").unwrap()
            < text.find("node ConsoleSink sink").unwrap()
    );
    assert!(text.find("node cron hour").unwrap() > text.find("node Waveform hue").unwrap());
}

#[test]
fn test_a_taken_id_is_refused() {
    let (_dir, path) = config("add-taken");
    let message = refused(apply(&path, &[add_node("Waveform", "hue")]));
    assert!(message.contains("A node 'hue' already exists"), "{message}");
    assert_eq!(read(&path), BASE);
}

#[test]
fn test_a_malformed_id_is_refused() {
    let (_dir, path) = config("add-malformed");
    let message = refused(apply(&path, &[add_node("Waveform", "2x")]));
    assert!(message.contains("'2x' is not a node id"), "{message}");
}

// -- TestConnect -------------------------------------------------------------------------

#[test]
fn test_a_connection_goes_in_the_receiving_nodes_block() {
    let (_dir, path) = config("connect-block");
    saved(
        &path,
        &[
            add_node_with("ConsoleSink", "debug", &[("fps", "1")]),
            connect("hue[0~2]", "debug"),
        ],
    );
    assert!(read(&path).contains("        fps 1;\n        connect hue[0~2];\n    }"));
}

#[test]
fn test_a_node_written_without_a_block_gets_one() {
    // cron takes no input, so the dry build refuses; the text is still shown
    let (_dir, path) = config("connect-noblock");
    let result = preview(&path, &[connect("hue", "minute")]);
    let after = &result.changes[0].after;
    assert!(
        after.contains(
            "    # the clock\n    node cron minute * * * * * {\n        connect hue;\n    }\n"
        ),
        "{after}"
    );
    assert!(!result.ok && result.error.is_some());
    assert_eq!(read(&path), BASE);
}

#[test]
fn test_repeat_is_written_in_the_connections_block() {
    let (_dir, path) = config("connect-repeat");
    let result = preview(
        &path,
        &[
            add_node_with("ConsoleSink", "debug", &[("fps", "1")]),
            Edit::Connect {
                source: "minute".into(),
                target: "debug".into(),
                port: None,
                repeat: Some(3),
                repeat_until: None,
            },
        ],
    );
    assert!(result.changes[0]
        .after
        .contains("        connect minute {\n            repeat 3;\n        }\n"));
}

#[test]
fn test_a_second_identical_connection_is_not_saved() {
    let (_dir, path) = config("connect-twice");
    let result = apply(&path, &[connect("minute", "sink")]).unwrap();
    assert!(!result.ok);
    assert!(result
        .error
        .unwrap()
        .to_string()
        .contains("Duplicate connection"));
    assert_eq!(read(&path), BASE);
}

// -- TestDisconnect ----------------------------------------------------------------------

#[test]
fn test_the_line_and_its_comment_go() {
    let (_dir, path) = config("disconnect");
    saved(&path, &[disconnect("minute", "sink")]);
    assert!(!read(&path).contains("connect"));
    assert!(!read(&path).contains("# the tick"));
}

#[test]
fn test_an_unknown_line_is_refused() {
    let (_dir, path) = config("disconnect-unknown");
    let message = refused(apply(&path, &[disconnect("hue", "sink")]));
    assert!(
        message.contains("Node 'sink' has no line 'connect hue'"),
        "{message}"
    );
}

// -- TestRemoveNode ----------------------------------------------------------------------

#[test]
fn test_the_connections_that_read_it_go_with_it() {
    let (_dir, path) = config("remove");
    saved(&path, &[remove_node("minute")]);
    let text = read(&path);
    assert!(!text.contains("minute"));
    assert!(!text.contains("# the clock"));
    assert!(
        text.contains("node ConsoleSink sink {\n        fps 1;\n    }"),
        "{text}"
    );
}

#[test]
fn test_an_unknown_node_is_refused() {
    let (_dir, path) = config("remove-unknown");
    let message = refused(apply(&path, &[remove_node("nope")]));
    assert!(message.contains("No node 'nope' in the graph"), "{message}");
}

// -- TestRenameNode ----------------------------------------------------------------------

#[test]
fn test_the_id_and_every_reader_change() {
    let (_dir, path) = config("rename");
    saved(&path, &[rename_node("minute", "tick")]);
    let text = read(&path);
    assert!(text.contains("node cron tick * * * * *;"));
    assert!(text.contains("connect tick;  # the tick"));
    assert!(!text.contains("minute"));
}

// -- TestLocked --------------------------------------------------------------------------

#[test]
fn test_a_node_from_a_snippet_is_locked() {
    let dir = Dir::new("locked");
    let path = dir.write(
        "rasl.conf",
        "@snippet clock $name {\n    node cron $name * * * * *;\n}\ngraph {\n    @use clock minute;\n}\n",
    );
    let message = refused(apply(&path, &[remove_node("minute")]));
    assert!(
        message.contains("written in @snippet clock; it is locked"),
        "{message}"
    );
}

// -- TestGraphTypeEdits ------------------------------------------------------------------

#[test]
fn test_a_type_edit_in_a_running_graph_batch_is_refused() {
    let (_dir, path) = config("type-edit");
    let message = refused_at(
        apply(
            &path,
            &[
                remove_node("hue"),
                Edit::RenamePort {
                    name: "out".into(),
                    new_name: "main".into(),
                },
            ],
        ),
        1,
    );
    assert!(message.contains("RenamePort works on a graph type: send it with graphType"));
    assert_eq!(read(&path), BASE);
}

#[test]
fn test_a_running_graph_batch_lists_no_nodes_of_a_type() {
    let (_dir, path) = config("type-none");
    assert!(saved(&path, &[remove_node("hue")]).nodes_of_type.is_empty());
}

// -- TestVersions ------------------------------------------------------------------------

#[test]
fn test_an_edit_against_an_old_version_is_a_conflict() {
    let (_dir, path) = config("conflict");
    let editor = ConfigEditor::new(&path);
    let version = editor.version().unwrap();
    std::fs::write(&path, BASE.replace("fps 1", "fps 2")).unwrap();
    assert!(matches!(
        editor.apply(&[remove_node("hue")], &version, None),
        Err(EditError::Conflict(_))
    ));
}

#[test]
fn test_a_preview_writes_nothing_and_shows_the_diff() {
    let (_dir, path) = config("preview");
    let result = preview(&path, &[remove_node("hue")]);
    assert!(result.ok);
    assert!(result.diff().contains("-    node Waveform hue {"));
    assert_eq!(read(&path), BASE);
}

#[test]
fn test_a_saved_batch_returns_the_new_version() {
    let (_dir, path) = config("saved-version");
    let editor = ConfigEditor::new(&path);
    let result = editor
        .apply(&[remove_node("hue")], &editor.version().unwrap(), None)
        .unwrap();
    assert_eq!(result.saved, [path.to_string_lossy().into_owned()]);
    assert_eq!(result.version, editor.version().unwrap());
}

#[test]
fn test_a_trailing_comment_moves_after_the_new_block() {
    let dir = Dir::new("trailing");
    let path = dir.write(
        "rasl.conf",
        "graph {\n    node Waveform hue { output_channels 4; }\n    node ConsoleSink sink fps; # note; not code\n}\n",
    );
    let result = preview(&path, &[connect("hue", "sink")]);
    assert!(
        result.changes[0].after.contains(
            "    node ConsoleSink sink fps {\n        connect hue;\n    } # note; not code\n"
        ),
        "{}",
        result.changes[0].after
    );
}

// -- TestSettings ------------------------------------------------------------------------

#[test]
fn test_a_setting_is_set_on_its_line() {
    let (_dir, path) = config("setting");
    saved(&path, &[set_setting("sink", "fps", "5", 0, "line")]);
    assert!(read(&path).contains("        fps 5;\n        connect minute;  # the tick"));
}

#[test]
fn test_a_new_setting_goes_before_the_connections() {
    let (_dir, path) = config("setting-new");
    saved(
        &path,
        &[set_setting("sink", "max_channels", "6", 0, "line")],
    );
    assert!(
        read(&path).contains("        fps 1;\n        max_channels 6;\n        connect minute;")
    );
}

#[test]
fn test_a_setting_on_a_node_without_a_block_gets_one() {
    let (_dir, path) = config("setting-noblock");
    let result = preview(&path, &[set_setting("minute", "fps", "2", 0, "line")]);
    assert!(result.changes[0]
        .after
        .contains("    node cron minute * * * * * {\n        fps 2;\n    }\n"));
}

#[test]
fn test_a_setting_is_removed() {
    let (_dir, path) = config("setting-remove");
    let result = preview(
        &path,
        &[Edit::RemoveSetting {
            node: "hue".into(),
            key: "output_channels".into(),
            index: 0,
        }],
    );
    assert!(!result.changes[0].after.contains("output_channels"));
}

#[test]
fn test_bad_text_is_refused() {
    let (_dir, path) = config("setting-bad");
    refused(apply(
        &path,
        &[set_setting("sink", "fps", "1; x", 0, "line")],
    ));
}

#[test]
fn test_a_node_values_are_set() {
    let dir = Dir::new("node-values");
    let path = dir.write(
        "rasl.conf",
        "graph {\n    node Waveform w { output_channels 3; }\n    node Color c srgb { connect w; }\n}\n",
    );
    let result = preview(
        &path,
        &[Edit::SetNodeValues {
            node: "c".into(),
            values: "hsl".into(),
        }],
    );
    assert!(result.changes[0]
        .after
        .contains("node Color c hsl { connect w; }"));
}

// -- TestVariablesAndUse -----------------------------------------------------------------

const VARS: &str = "\
@set $rate 30;
@snippet sink $name $fps {
    node ConsoleSink $name {
        fps $fps;
        connect wave;
    }
}
graph {
    node Waveform wave {
        output_channels 3;
        fps $rate;
    }
    node Waveform other {
        output_channels 3;
        fps $rate;
    }
    @use sink out 2;
}
";

fn vars(name: &str) -> (Dir, std::path::PathBuf) {
    let dir = Dir::new(name);
    let path = dir.write("rasl.conf", VARS);
    (dir, path)
}

#[test]
fn test_the_definition_changes_every_use() {
    let (_dir, path) = vars("vars-definition");
    saved(&path, &[set_setting("wave", "fps", "60", 0, "definition")]);
    let text = read(&path);
    assert!(text.starts_with("@set $rate 60;"), "{text}");
    assert_eq!(text.matches("fps $rate;").count(), 2);
}

#[test]
fn test_only_here_writes_the_value_on_the_line() {
    let (_dir, path) = vars("vars-here");
    saved(&path, &[set_setting("wave", "fps", "60", 0, "line")]);
    let text = read(&path);
    assert!(text.starts_with("@set $rate 30;"));
    assert!(text.contains("        fps 60;\n") && text.matches("fps $rate;").count() == 1);
}

#[test]
fn test_a_snippet_parameter_is_set_on_the_use_line() {
    let (_dir, path) = vars("vars-param");
    saved(&path, &[set_setting("out", "fps", "5", 0, "definition")]);
    assert!(read(&path).contains("    @use sink out 5;\n"));
}

#[test]
fn test_a_snippet_line_itself_stays_locked() {
    let (_dir, path) = vars("vars-locked");
    let message = refused(apply(&path, &[set_setting("out", "fps", "5", 0, "line")]));
    assert!(
        message.contains("written in @snippet sink; it is locked"),
        "{message}"
    );
}

#[test]
fn test_detach_writes_the_nodes_in_place_of_the_use() {
    let (_dir, path) = vars("vars-detach");
    saved(
        &path,
        &[
            Edit::Detach { node: "out".into() },
            set_setting("out", "fps", "9", 0, "line"),
        ],
    );
    let text = read(&path);
    assert!(!text.contains("@use sink"));
    assert!(
        text.contains("    node ConsoleSink out {\n        fps 9;\n        connect wave;\n    }\n"),
        "{text}"
    );
    assert!(text.contains("@snippet sink"));
}

#[test]
fn test_detach_of_a_use_in_an_included_file_writes_the_nodes_in_that_file() {
    let dir = Dir::new("detach-included");
    let root = dir.write(
        "rasl.conf",
        "@snippet pair $name $echo {\n    node ConsoleSink $name { connect wave; }\n    node ConsoleSink $echo { connect wave; }\n}\ngraph {\n    node Waveform wave { output_channels 3; }\n    @include \"room.conf\";\n}\n",
    );
    dir.write(
        "room.conf",
        "# the room\n@use pair left echo;\nnode ConsoleSink other { connect wave; }\n",
    );
    saved(
        &root,
        &[Edit::Detach {
            node: "left".into(),
        }],
    );
    let text = dir.read("room.conf");
    assert!(!text.contains("@use pair"), "{text}");
    assert!(
        text.contains("node ConsoleSink left {\n    connect wave;\n}\n"),
        "{text}"
    );
    assert!(
        text.contains("node ConsoleSink echo {\n    connect wave;\n}\n"),
        "{text}"
    );
    assert!(text.ends_with("node ConsoleSink other { connect wave; }\n"));
    let plan = load_config(&root).unwrap();
    let mut ids: Vec<String> = plan.nodes().ids().map(|s| s.to_string()).collect();
    ids.sort();
    assert_eq!(ids, ["echo", "left", "other", "wave"]);
}

// -- TestSeveralGraphBlocks --------------------------------------------------------------

const BLOCKS: &str =
    "graph {\n    node Waveform a;\n}\ngraph {\n    node ConsoleSink s { connect a; }\n}\n";

#[test]
fn test_a_node_in_the_second_block_is_edited() {
    let dir = Dir::new("blocks-rename");
    let path = dir.write("rasl.conf", BLOCKS);
    saved(&path, &[rename_node("a", "wave")]);
    assert_eq!(
        read(&path),
        BLOCKS
            .replace("Waveform a;", "Waveform wave;")
            .replace("connect a;", "connect wave;")
    );
}

#[test]
fn test_a_new_node_with_no_neighbour_goes_at_the_end_of_the_last_block() {
    let dir = Dir::new("blocks-add");
    let path = dir.write("rasl.conf", BLOCKS);
    saved(&path, &[add_node("Waveform", "b")]);
    assert_eq!(
        read(&path),
        BLOCKS.replace(
            "connect a; }\n}\n",
            "connect a; }\n    node Waveform b;\n}\n"
        )
    );
}

// -- TestWhereANewNodeGoes ---------------------------------------------------------------

const ROOM: &str = "graph {\n    node Waveform r;\n}\n";

fn rooms(name: &str) -> (Dir, std::path::PathBuf) {
    let dir = Dir::new(name);
    dir.write("room.conf", ROOM);
    let path = dir.write(
        "rasl.conf",
        "@include \"room.conf\";\ngraph {\n    node Waveform a;\n}\ngraph {\n    node Waveform c;\n}\n",
    );
    (dir, path)
}

#[test]
fn test_with_no_frame_it_goes_in_the_root_files_last_block_not_an_included_first_one() {
    let (dir, root) = rooms("where-noframe");
    saved(&root, &[add_node("Waveform", "b")]);
    assert!(read(&root).ends_with("graph {\n    node Waveform c;\n    node Waveform b;\n}\n"));
    assert_eq!(dir.read("room.conf"), ROOM);
}

#[test]
fn test_with_a_frame_it_goes_in_that_frames_file() {
    let (dir, root) = rooms("where-frame");
    let before = read(&root);
    saved(
        &root,
        &[add_node_in("Waveform", "b", Some(dir.path("room.conf")))],
    );
    assert_eq!(
        dir.read("room.conf"),
        "graph {\n    node Waveform r;\n    node Waveform b;\n}\n"
    );
    assert_eq!(read(&root), before);
}

#[test]
fn test_a_frame_whose_file_is_read_twice_is_refused_as_locked() {
    let dir = Dir::new("where-twice");
    dir.write("room.conf", "graph {\n}\n");
    let root = dir.write(
        "rasl.conf",
        "@include \"room.conf\";\n@include \"room.conf\";\ngraph {\n    node Waveform a;\n}\n",
    );
    let message = refused(apply(
        &root,
        &[add_node_in("Waveform", "b", Some(dir.path("room.conf")))],
    ));
    assert!(
        message.contains("The graph block is in a file read 2 times; it is locked"),
        "{message}"
    );
}

#[test]
fn test_a_file_with_no_graph_block_falls_back_to_the_first_block() {
    let dir = Dir::new("where-fallback");
    dir.write("room.conf", ROOM);
    let root = dir.write("rasl.conf", "@include \"room.conf\";\n");
    saved(&root, &[add_node("Waveform", "b")]);
    assert_eq!(
        dir.read("room.conf"),
        "graph {\n    node Waveform r;\n    node Waveform b;\n}\n"
    );
}

#[test]
fn test_a_connected_node_follows_its_neighbour_whatever_the_frame() {
    let (dir, root) = rooms("where-neighbour");
    saved(
        &root,
        &[
            add_node_with("ConsoleSink", "debug", &[("fps", "1")]),
            connect("a", "debug"),
        ],
    );
    assert!(read(&root).contains("    node Waveform a;\n    node ConsoleSink debug {\n"));
    saved(
        &root,
        &[
            add_node_in("ConsoleSink", "echo", None),
            connect("r", "echo"),
        ],
    );
    assert!(dir
        .read("room.conf")
        .contains("    node Waveform r;\n    node ConsoleSink echo {\n"));
    let before = dir.read("room.conf");
    saved(
        &root,
        &[
            add_node_in("ConsoleSink", "more", Some(dir.path("room.conf"))),
            connect("c", "more"),
        ],
    );
    assert!(read(&root).contains("    node Waveform c;\n    node ConsoleSink more {\n"));
    assert_eq!(dir.read("room.conf"), before);
}

#[test]
fn test_with_no_block_in_the_root_file_it_goes_in_the_first_block_read() {
    let dir = Dir::new("where-first");
    dir.write("a.conf", ROOM);
    let other = "graph {\n    node Waveform s;\n}\n";
    dir.write("b.conf", other);
    let root = dir.write("rasl.conf", "@include \"a.conf\";\n@include \"b.conf\";\n");
    saved(&root, &[add_node("Waveform", "n")]);
    assert_eq!(
        dir.read("a.conf"),
        "graph {\n    node Waveform r;\n    node Waveform n;\n}\n"
    );
    assert_eq!(dir.read("b.conf"), other);
}

#[test]
fn test_a_frame_that_names_no_file_with_a_block_goes_in_the_root_files_block() {
    let (dir, root) = rooms("where-nofile");
    saved(
        &root,
        &[add_node_in("Waveform", "b", Some(dir.path("nope.conf")))],
    );
    assert!(read(&root).ends_with("graph {\n    node Waveform c;\n    node Waveform b;\n}\n"));
    assert_eq!(dir.read("room.conf"), ROOM);
}

#[test]
fn test_a_frame_whose_file_only_includes_goes_in_the_root_files_block() {
    let dir = Dir::new("where-outer");
    dir.write("inner.conf", ROOM);
    dir.write("outer.conf", "@include \"inner.conf\";\n");
    let root = dir.write(
        "rasl.conf",
        "@include \"outer.conf\";\ngraph {\n    node Waveform a;\n}\n",
    );
    saved(
        &root,
        &[add_node_in("Waveform", "b", Some(dir.path("outer.conf")))],
    );
    assert!(read(&root).ends_with("graph {\n    node Waveform a;\n    node Waveform b;\n}\n"));
    assert_eq!(dir.read("inner.conf"), ROOM);
}

#[test]
fn test_a_node_that_feeds_another_goes_before_it_whatever_the_frame() {
    let dir = Dir::new("where-feeds");
    dir.write("room.conf", ROOM);
    let root = dir.write(
        "rasl.conf",
        "@include \"room.conf\";\ngraph {\n    node Waveform a;\n    node ConsoleSink s { fps 1; }\n}\n",
    );
    saved(
        &root,
        &[
            add_node_in("Waveform", "n", Some(dir.path("room.conf"))),
            connect("n", "s"),
        ],
    );
    assert!(read(&root)
        .contains("    node Waveform a;\n    node Waveform n;\n    node ConsoleSink s {"));
    assert_eq!(dir.read("room.conf"), ROOM);
}

// -- TestDescribeConfig ------------------------------------------------------------------

#[test]
fn test_wrong_graph_lines_are_described_with_the_error_and_no_nodes() {
    let dir = Dir::new("describe-wrong");
    let path = dir.write(
        "rasl.conf",
        "graph {\n    node Waveform a;\n    subgrph g { node Waveform w; }\n}\n",
    );
    let view = describe_config(&path).unwrap();
    assert!(view.nodes.is_empty() && view.edges.is_empty());
    let codes: Vec<String> = view
        .error
        .unwrap()
        .diagnostics
        .iter()
        .map(|d| d.code.clone())
        .collect();
    assert_eq!(codes, ["rasl/unknown-directive"]);
}

#[test]
fn test_nodes_of_every_block_are_described_with_their_use_and_edges() {
    let dir = Dir::new("describe-blocks");
    let path = dir.write(
        "rasl.conf",
        "@snippet sink $name { node ConsoleSink $name { connect a; } }\ngraph {\n    node Waveform a;\n}\ngraph {\n    @use sink s;\n}\n",
    );
    let view = describe_config(&path).unwrap();
    assert!(view.error.is_none(), "{:?}", view.error);
    let nodes: Vec<(String, Option<String>)> = view
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.uses.clone()))
        .collect();
    assert_eq!(
        nodes,
        [
            ("a".to_string(), None),
            ("s".to_string(), Some("sink".to_string()))
        ]
    );
    let edges: Vec<(Option<String>, String)> = view
        .edges
        .iter()
        .map(|e| (e.source_node.clone(), e.target.clone()))
        .collect();
    assert_eq!(edges, [(Some("a".to_string()), "s".to_string())]);
}

/// Not in Python, whose server applies one batch at a time on its event loop: two batches
/// applied at once against one version through Authoring (two clones, as two requests hold)
/// give one save and one conflict, and the saved file has exactly the saved batch's node.
#[test]
fn concurrent_batches_on_one_version_save_one_and_refuse_the_other() {
    let (_dir, path) = config("edit-concurrent");
    let authoring = Authoring::new(&path, Arc::new(|| {}));
    let editor = ConfigEditor::new(&path);
    for round in 0..40 {
        std::fs::write(&path, BASE).unwrap();
        let version = editor.version().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = ["na", "nb"]
            .into_iter()
            .map(|id| {
                let (authoring, barrier, version) =
                    (authoring.clone(), Arc::clone(&barrier), version.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    let result = authoring.apply(&[add_node("Waveform", id)], &version, None);
                    (id, result)
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let saved: Vec<&str> = results
            .iter()
            .filter_map(|(id, r)| match r {
                Ok(result) if result.ok && !result.saved.is_empty() => Some(*id),
                Ok(result) => panic!("round {round}: {id} not saved: {:?}", result.error),
                Err(EditError::Conflict(_)) => None,
                Err(other) => panic!("round {round}: {id}: {other:?}"),
            })
            .collect();
        assert_eq!(saved.len(), 1, "round {round}: saved {saved:?}");
        let text = read(&path);
        for (id, _) in &results {
            let written = text.contains(&format!("node Waveform {id}"));
            assert_eq!(written, saved.contains(id), "round {round}, {id}:\n{text}");
        }
    }
}
