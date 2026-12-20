//! Building a plan from a config: the smallest graphs, and a connection error placed on its line.

mod common;

use common::*;
use rasl_config::build::build_plan;

#[test]
fn a_small_graph_builds() {
    let t = tree(
        r#"graph { node TestWave w { fps 30; } node TestSmooth s { connect w; } node TestSink k { connect s; } }"#,
    );
    let plan = build_plan(&t).unwrap();
    assert_eq!(plan.nodes().len(), 3);
    assert_eq!(plan.edges().count(), 2);
}

#[test]
fn a_graph_type_builds() {
    let t = tree(
        r#"graph V { input a; node TestSmooth s { connect a; } output out s; }
graph { node TestWave w; node V left { connect w; } node TestSink sink { connect left; } }"#,
    );
    let plan = build_plan(&t).unwrap();
    let ids: Vec<String> = plan.nodes().ids().map(|s| s.to_string()).collect();
    assert_eq!(ids.len(), 4, "{ids:?}");
}

#[test]
fn a_bad_connection_is_placed_on_its_line() {
    let err = build_plan(&tree(
        r#"graph {
    node TestWave w;
    node TestSink k { connect nope; }
}"#,
    ))
    .unwrap_err();
    assert_eq!(err.code(), Some("rasl/connect"));
    assert_eq!(err.line, 3);
    assert!(
        err.message.contains("Unknown source node 'nope'"),
        "{}",
        err.message
    );
    println!("{err}");
}
