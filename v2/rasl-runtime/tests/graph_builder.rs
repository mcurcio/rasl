//! The runtime on plans from rasl-graph's builder: its routing programs, back edges and
//! feedback ports, end to end.

mod common;

use common::*;
use rasl_graph::{CountSpec, GraphBuilder, InputPortSpec, OutputPortSpec, PortSpecs, Slice};
use rasl_runtime::{RunPlan, Ticker};
use rasl_signal::MATRIX;

fn built(builder: GraphBuilder, allow_cycles: bool) -> rasl_runtime::Runtime {
    let plan = builder.build(allow_cycles).expect("builds");
    let (plan, nodes) = RunPlan::from_execution_plan(plan, None).expect("no device-model ports");
    rasl_runtime::Runtime::new(plan, nodes, rasl_runtime::RuntimeOptions::default()).unwrap()
}

#[tokio::test]
async fn sliced_edges_from_three_nodes_assemble_in_order() {
    let mut builder = GraphBuilder::new();
    for i in 0..3 {
        let fill = Probe::new(&format!("f{i}"))
            .writes(Writes::TickNumber)
            .with_outputs(PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(2)),
            )]));
        builder.add_node(fill.boxed().1).unwrap();
    }
    let mut strip = Probe::sink("strip", 50.0).writes(Writes::Nothing);
    strip.set_inputs(PortSpecs::new([(
        "in",
        InputPortSpec::new(&MATRIX).count(CountSpec::Fixed(6)),
    )]));
    let log = strip.log.clone();
    builder.add_node(strip.boxed().1).unwrap();
    for i in 0..3 {
        builder
            .connect(
                &format!("f{i}"),
                "out",
                "strip",
                "in",
                None,
                Some(Slice {
                    start: 2 * i,
                    end: Some(2 * i + 2),
                }),
                1,
                None,
            )
            .unwrap();
    }
    let mut rt = built(builder, false);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    for n in 0..3 {
        ticker.tick(f64::from(n) * 0.02).await.unwrap();
    }
    ticker.finish().await;
    let read = log.lock().unwrap().read.clone();
    assert_eq!(read.last().unwrap().as_ref().unwrap(), &vec![2.0; 6]);
}

#[tokio::test]
async fn a_sliced_back_edge_reads_the_previous_ticks_frame() {
    let mut builder = GraphBuilder::new();
    let a = Probe::new("a");
    let al = a.log.clone();
    for node in [a, Probe::new("b"), Probe::sink("out", 50.0)] {
        builder.add_node(node.boxed().1).unwrap();
    }
    builder
        .connect("a", "out", "b", "in", None, None, 1, None)
        .unwrap();
    builder
        .connect("b", "out", "out", "in", None, None, 1, None)
        .unwrap();
    let one = Some(Slice {
        start: 0,
        end: Some(1),
    });
    builder
        .connect("b", "out", "a", "in", one, one, 1, None)
        .unwrap();
    let mut rt = built(builder, true);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    for n in 0..5 {
        ticker.tick(f64::from(n) * 0.02).await.unwrap();
    }
    ticker.finish().await;
    let seen = al.lock().unwrap().seen.clone();
    assert_eq!(seen, vec![None, Some(1.0), Some(2.0), Some(3.0), Some(4.0)]);
}

#[tokio::test]
async fn a_loop_through_a_feedback_port_runs_every_node_every_tick() {
    let mut builder = GraphBuilder::new();
    let a = Probe::new("a").writes(Writes::TickNumber).with_feedback();
    let c = Probe::new("c").writes(Writes::TickNumber);
    let (al, cl) = (a.log.clone(), c.log.clone());
    for node in [
        a,
        Probe::new("b").writes(Writes::TickNumber),
        c,
        Probe::sink("out", 50.0),
    ] {
        builder.add_node(node.boxed().1).unwrap();
    }
    builder
        .connect("a", "out", "b", "in", None, None, 1, None)
        .unwrap();
    builder
        .connect("b", "out", "c", "in", None, None, 1, None)
        .unwrap();
    builder
        .connect("c", "out", "a", "rate", None, None, 1, None)
        .unwrap();
    builder
        .connect("b", "out", "out", "in", None, None, 1, None)
        .unwrap();
    let mut rt = built(builder, false);
    assert!(rt.undriven().is_empty());
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    for n in 0..5 {
        ticker.tick(f64::from(n) * 0.02).await.unwrap();
    }
    ticker.finish().await;
    let f = |v: &[f32]| v.iter().map(|x| Some(*x)).collect::<Vec<_>>();
    assert_eq!(cl.lock().unwrap().seen, f(&[0.0, 1.0, 2.0, 3.0, 4.0]));
    let mut want = vec![None];
    want.extend(f(&[0.0, 1.0, 2.0, 3.0]));
    assert_eq!(al.lock().unwrap().seen_rate, want);
}

/// A plan whose sink converts colours to its device's model cannot run without a colour
/// converter: it is refused when converted, not at its first tick.
#[test]
fn a_device_model_port_without_a_converter_is_refused() {
    let mut builder = GraphBuilder::new();
    builder.add_node(Probe::new("a").boxed().1).unwrap();
    let mut sink = Probe::sink("leds", 50.0);
    let mut port = InputPortSpec::new(&MATRIX);
    port.device_model = Some(&MATRIX);
    sink.set_inputs(PortSpecs::new([("in", port)]));
    builder.add_node(sink.boxed().1).unwrap();
    builder
        .connect("a", "out", "leds", "in", None, None, 1, None)
        .unwrap();
    let plan = builder.build(false).expect("builds");
    let error = RunPlan::from_execution_plan(plan, None)
        .err()
        .expect("refused");
    assert_eq!(error.ports, vec!["leds.in".to_string()]);
}
