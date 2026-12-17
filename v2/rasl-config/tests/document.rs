//! Ported from Python's `tests/config/test_document.py`: the config document layer
//! (directives and values, port references, connect directives). Test names are Python's.
//!
//! Not ported here: `TestDdpSinkConfig::test_ddp_sink_accepts_max_channels`, which builds
//! real node types (`literal`, `DdpSink`); it belongs with the shipped node crates.

mod common;

use common::{doc, files, tree};
use rasl_config::connect::parse_connect_directive;
use rasl_config::document::{arg_texts, children, line_of, scalar};
use rasl_config::structure::parse_port_ref;
use rasl_config::tree::Directive;
use rasl_config::{config_error, ConfigValue, LoadError, Rendered};
use rasl_graph::Slice;
use serde_json::json;

/// The one directive `text` holds, with its tree.
fn first(tree: &Rendered) -> Directive<'_> {
    tree.block().get(0).expect("one directive")
}

fn names(list: &[Directive<'_>]) -> Vec<String> {
    list.iter().map(|d| d.name().to_string()).collect()
}

// ── TestDocument ────────────────────────────────────────────────────

#[test]
fn test_parse_document() {
    let t = tree("\ngraph {\n    node Test foo {\n        value 42;\n    }\n}\n");
    assert_eq!(t.block().len(), 1);
    let graph = first(&t);
    assert_eq!(graph.name(), "graph");
    let node = graph.block().unwrap().get(0).unwrap();
    assert_eq!(node.name(), "node");
    assert_eq!(arg_texts(&node), ["Test", "foo"]);
    assert_eq!(line_of(&node), 3);
}

#[test]
fn test_children() {
    let t = tree("node { connect a; fps 30; connect b; }");
    let d = first(&t);
    assert_eq!(names(&children(&d, None)), ["connect", "fps", "connect"]);
    let connects: Vec<Vec<String>> = children(&d, Some("connect"))
        .iter()
        .map(arg_texts)
        .collect();
    assert_eq!(connects, [vec!["a"], vec!["b"]]);
    assert!(children(&d, Some("nonexistent")).is_empty());
    let leaf = tree("fps 30;");
    assert!(children(&first(&leaf), None).is_empty());
}

#[test]
fn test_arg_texts() {
    let t = tree(
        r#"x sine 0.5 "10.0.0.1" 'C:\new' up.rgb[0~3] up[4~] up[~8] up[5] [[1, 0], [0.5,0]];"#,
    );
    assert_eq!(
        arg_texts(&first(&t)),
        [
            "sine",
            "0.5",
            "10.0.0.1",
            "C:\\new",
            "up.rgb[0:3]",
            "up[4:]",
            "up[:8]",
            "up[5]",
            "[[1, 0], [0.5, 0]]",
        ]
    );
}

#[test]
#[allow(clippy::approx_constant)] // Python's test writes 3.14
fn test_scalar() {
    let t = tree(r#"x 42 3.14 on No sine "42" "on" [1, 0.5, off, "a"] up[0~3];"#);
    let values: Vec<ConfigValue> = first(&t).values().iter().map(scalar).collect();
    assert_eq!(
        values,
        [
            json!(42),
            json!(3.14),
            json!(true),
            json!(false),
            json!("sine"),
            json!("42"),
            json!("on"),
            json!([1, 0.5, false, "a"]),
            json!("up[0:3]"),
        ]
    );
}

#[test]
fn test_variables_and_snippets() {
    let t = tree(
        "\n@set $pixels 2284;\n@snippet sink $name {\n    node DdpSink $name { max_count $pixels; }\n}\n\
         graph {\n    @use sink leds;\n    @use sink porch;\n}\n",
    );
    let nodes: Vec<Directive<'_>> = first(&t).block().unwrap().iter().collect();
    let args: Vec<Vec<String>> = nodes.iter().map(arg_texts).collect();
    assert_eq!(args, [vec!["DdpSink", "leds"], vec!["DdpSink", "porch"]]);
    let counts: Vec<ConfigValue> = nodes
        .iter()
        .map(|n| scalar(&n.block().unwrap().get(0).unwrap().values()[0]))
        .collect();
    assert_eq!(counts, [json!(2284), json!(2284)]);
}

#[test]
fn test_load_document_with_include() {
    let dir = std::env::temp_dir().join(format!("rasl-config-include-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("main.conf"),
        "graph {\n    @include \"sink.conf\" { @set $name leds; }\n}\n",
    )
    .unwrap();
    std::fs::write(dir.join("sink.conf"), "node DdpSink $name;\n").unwrap();

    let t = rasl_config::load_document(dir.join("main.conf")).unwrap();
    let node = first(&t).block().unwrap().get(0).unwrap();
    assert_eq!(arg_texts(&node), ["DdpSink", "leds"]);
    assert_eq!(line_of(&node), 1); // where it is written, in sink.conf
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_load_document_with_include_in_memory() {
    // The same, through the in-memory source the other tests use.
    let t = files(
        &[
            (
                "main.conf",
                "graph {\n    @include \"sink.conf\" { @set $name leds; }\n}\n",
            ),
            ("sink.conf", "node DdpSink $name;\n"),
        ],
        "main.conf",
    )
    .unwrap();
    let node = first(&t).block().unwrap().get(0).unwrap();
    assert_eq!(arg_texts(&node), ["DdpSink", "leds"]);
}

#[test]
fn test_load_document_missing_file() {
    let missing = std::env::temp_dir().join("rasl-config-missing/missing.conf");
    assert!(matches!(
        rasl_config::load_document(missing),
        Err(LoadError::NotFound(_))
    ));
}

#[test]
fn test_syntax_error_raises_located_config_error() {
    let error = doc("graph {\n    fps 30\n}\n").unwrap_err();
    assert_eq!(error.line, 3);
    assert_eq!(error.column, Some(0));
    assert_eq!(common::codes(&error), ["E2001"]);
    assert_eq!(
        error.to_string(),
        "config:3:1: E2001: unexpected token: \"}\"\n}\n^"
    );
}

#[test]
fn test_old_slice_spelling_is_an_error() {
    let error = doc("connect up[0:3];").unwrap_err();
    assert!(error.to_string().contains("E2007"), "{error}");
}

#[test]
fn test_every_problem_is_reported() {
    let error = doc("a $x;\nb $y;\n").unwrap_err();
    let found: Vec<(String, usize)> = error
        .diagnostics
        .iter()
        .map(|d| (d.code.clone(), d.place.span().unwrap().start.line))
        .collect();
    assert_eq!(found, [("E5001".to_string(), 0), ("E5001".to_string(), 1)]);
}

#[test]
fn test_config_error_is_placed_on_a_directive() {
    let t = tree("graph {\n    node Mystery m;\n}\n");
    let node = first(&t).block().unwrap().get(0).unwrap();
    let error = config_error(
        &node,
        "Unknown node type 'Mystery'",
        "rasl/unknown-node",
        &t,
    );
    assert_eq!(error.message, "Unknown node type 'Mystery'");
    assert_eq!(error.line, 2);
    assert_eq!(
        error.to_string(),
        "config:2:5: rasl/unknown-node: Unknown node type 'Mystery'\n    node Mystery m;\n    ^^^^"
    );
}

// ── TestParsePortRef ────────────────────────────────────────────────

#[test]
fn test_node_only() {
    let r = parse_port_ref("upstream").unwrap();
    assert_eq!(r.node.as_deref(), Some("upstream"));
    assert_eq!(r.port, None);
    assert_eq!(r.slice, None);
}

#[test]
fn test_node_with_port() {
    let r = parse_port_ref("upstream.rgb").unwrap();
    assert_eq!(r.node.as_deref(), Some("upstream"));
    assert_eq!(r.port.as_deref(), Some("rgb"));
    assert_eq!(r.slice, None);
}

#[test]
fn test_node_with_slice() {
    let r = parse_port_ref("upstream[0:100]").unwrap();
    assert_eq!(r.node.as_deref(), Some("upstream"));
    assert_eq!(r.port, None);
    assert_eq!(
        r.slice,
        Some(Slice {
            start: 0,
            end: Some(100)
        })
    );
}

#[test]
fn test_node_with_open_slice() {
    let r = parse_port_ref("upstream[50:]").unwrap();
    assert_eq!(r.node.as_deref(), Some("upstream"));
    assert_eq!(
        r.slice,
        Some(Slice {
            start: 50,
            end: None
        })
    );
}

#[test]
fn test_full_syntax() {
    let r = parse_port_ref("upstream[0:151].rgb").unwrap();
    assert_eq!(r.node.as_deref(), Some("upstream"));
    assert_eq!(r.port.as_deref(), Some("rgb"));
    assert_eq!(
        r.slice,
        Some(Slice {
            start: 0,
            end: Some(151)
        })
    );
}

#[test]
fn test_empty_string() {
    let r = parse_port_ref("").unwrap();
    assert_eq!((r.node, r.port, r.slice), (None, None, None));
}

// ── TestParseConnectDirective ───────────────────────────────────────

#[test]
fn test_single_source() {
    let t = tree("connect upstream;");
    let desc = parse_connect_directive(&first(&t)).unwrap();
    assert_eq!(desc.source, "upstream");
    assert_eq!(desc.target, None);
    assert_eq!(desc.repeat, 1);
}

#[test]
fn test_source_and_target() {
    let t = tree("connect upstream pixels;");
    let desc = parse_connect_directive(&first(&t)).unwrap();
    assert_eq!(desc.source, "upstream");
    assert_eq!(desc.target.as_deref(), Some("pixels"));
    assert_eq!(desc.repeat, 1);
}

#[test]
fn test_with_repeat() {
    let t = tree("connect upstream pixels { repeat 20; }");
    let desc = parse_connect_directive(&first(&t)).unwrap();
    assert_eq!(desc.source, "upstream");
    assert_eq!(desc.target.as_deref(), Some("pixels"));
    assert_eq!(desc.repeat, 20);
}

#[test]
fn test_with_repeat_until() {
    let t = tree("connect upstream pixels { repeat_until 2284; }");
    let desc = parse_connect_directive(&first(&t)).unwrap();
    assert_eq!(desc.repeat, 1);
    assert_eq!(desc.repeat_until, Some(2284));
}

#[test]
fn test_repeat_and_repeat_until_mutually_exclusive() {
    let t = tree("connect upstream pixels { repeat 2; repeat_until 10; }");
    let error = parse_connect_directive(&first(&t)).unwrap_err();
    assert!(error.0.contains("both repeat and repeat_until"), "{error}");
}

#[test]
fn test_sliced_source() {
    let t = tree("connect upstream[0~100] pixels;");
    let desc = parse_connect_directive(&first(&t)).unwrap();
    assert_eq!(desc.source, "upstream[0:100]");
    assert_eq!(desc.target.as_deref(), Some("pixels"));
}

#[test]
fn test_empty_args_raises() {
    let t = tree("connect;");
    let error = parse_connect_directive(&first(&t)).unwrap_err();
    assert!(
        error.0.contains("requires at least one argument"),
        "{error}"
    );
}

/// Not in Python: an integer is never rounded through a float. One that fits `u64` stays
/// exact (a seed of 2^64 - 1); a bigger one stays a word, which a numeric setting refuses.
#[test]
fn scalar_keeps_large_integers_exact() {
    let t = tree("x 18446744073709551615 -9223372036854775808 18446744073709551616 1_000;");
    let values: Vec<ConfigValue> = first(&t).values().iter().map(scalar).collect();
    assert_eq!(
        values,
        [
            json!(18446744073709551615u64),
            json!(-9223372036854775808i64),
            json!("18446744073709551616"),
            json!(1000),
        ]
    );
}
