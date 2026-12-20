//! The seek planner ([`cut_for_seek`]): a plan cut to what some seekable outputs need, with
//! a capture node on each, for the editor's preview.

mod common;

use std::sync::Arc;

use common::*;
use rasl_graph::{
    cut_for_seek, ClockId, ClockInput, ClockSpec, ExecutionPlan, InputPortSpec, Node, PortKey,
    SeekCut, SeekRefusal, TimeModel,
};
use rasl_signal::PayloadType;

use TimeModel::{External, Pure, Stateful};

fn key(node: &str, port: &str) -> PortKey {
    (Arc::from(node), Arc::from(port))
}

/// `a -> b -> c` all Pure, `a -> d` Stateful, `b -> sink` (no output), and `ext` External:
/// what each case cuts.
fn plan() -> ExecutionPlan {
    let mut b = builder(vec![
        Mock::counted("a", 2).time(Pure),
        Mock::counted("b", 2).time(Pure),
        Mock::counted("c", 2).time(Pure),
        Mock::counted("d", 2).time(Stateful),
        Mock::new(
            "sink",
            vec![("in", InputPortSpec::new(&rasl_signal::MATRIX))],
            vec![],
        ),
        Mock::counted("ext", 2).time(External),
    ]);
    connect(&mut b, "a", "out", "b", "in").unwrap();
    connect(&mut b, "b", "out", "c", "in").unwrap();
    connect(&mut b, "a", "out", "d", "in").unwrap();
    connect(&mut b, "b", "out", "sink", "in").unwrap();
    b.build(false).unwrap()
}

/// A capture node: one input of the output's type, nothing else.
fn capture(id: Arc<str>, _key: &PortKey, payload: &'static PayloadType) -> Box<dyn Node> {
    Mock::new(&id, vec![("in", InputPortSpec::new(payload))], vec![]).boxed()
}

fn cut(plan: ExecutionPlan, wanted: &[PortKey]) -> SeekCut {
    cut_for_seek(plan, wanted, &mut capture).unwrap()
}

fn ids(plan: &ExecutionPlan) -> Vec<String> {
    plan.nodes().ids().map(ToString::to_string).collect()
}

#[test]
fn test_the_cut_keeps_what_is_upstream_of_the_output_and_its_capture_only() {
    let SeekCut { plan, outputs } = cut(plan(), &[key("b", "out")]);
    assert_eq!(ids(&plan), ["a", "b", "#capture0"]);
    assert_eq!(outputs, [(key("b", "out"), Ok(Arc::from("#capture0")))]);
    // The kept edges and the capture's, nothing into or out of a node cut
    let edges: Vec<(String, String)> = plan
        .edges()
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    assert_eq!(
        edges,
        [
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "#capture0".to_owned())
        ]
    );
}

#[test]
fn test_an_output_that_is_not_seekable_is_refused_and_ids_follow_the_request() {
    let wanted = [
        key("d", "out"),
        key("ext", "out"),
        key("nobody", "out"),
        key("a", "nope"),
        key("c", "out"),
    ];
    let SeekCut { plan, outputs } = cut(plan(), &wanted);
    let answers: Vec<_> = outputs.into_iter().map(|(_, answer)| answer).collect();
    assert_eq!(
        answers,
        [
            Err(SeekRefusal::ForwardOnly),
            Err(SeekRefusal::Live),
            Err(SeekRefusal::NoSuchOutput),
            Err(SeekRefusal::NoSuchOutput),
            Ok(Arc::from("#capture4")),
        ]
    );
    assert_eq!(ids(&plan), ["a", "b", "c", "#capture4"]);
}

#[test]
fn test_clocks_are_kept_whole_and_only_the_clock_inputs_of_kept_nodes_stay() {
    let mut whole = plan();
    whole.clocks = vec![
        ClockSpec::show(2.0),
        ClockSpec {
            name: Arc::from("inner"),
            parent: ClockId::SHOW,
            rate: 0.5,
        },
    ];
    whole.node_clocks.insert(Arc::from("b"), ClockId(2));
    whole.node_clocks.insert(Arc::from("d"), ClockId(2));
    whole.clock_inputs = vec![
        ClockInput {
            clock: ClockId(2),
            node: Arc::from("d"),
            port: Arc::from("out"),
        },
        ClockInput {
            clock: ClockId(1),
            node: Arc::from("a"),
            port: Arc::from("out"),
        },
    ];
    let clocks = whole.clocks.clone();
    let SeekCut { plan, .. } = cut(whole, &[key("b", "out")]);
    assert_eq!(plan.clocks, clocks);
    assert_eq!(
        plan.node_clocks.iter().collect::<Vec<_>>(),
        [(&Arc::from("b"), &ClockId(2))]
    );
    assert_eq!(
        plan.clock_inputs
            .iter()
            .map(|i| &*i.node)
            .collect::<Vec<_>>(),
        ["a"]
    );
}

#[test]
fn test_a_plan_that_already_has_a_capture_id_is_refused() {
    let b = builder(vec![Mock::counted("#capture0", 2).time(Pure)]);
    let plan = b.build(false).unwrap();
    let refused = cut_for_seek(plan, &[key("#capture0", "out")], &mut capture);
    assert!(refused.is_err());
}
