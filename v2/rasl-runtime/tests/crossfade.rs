//! Crossfade on reload: a kept sink whose input a plan update changes fades from the last
//! frame it was given to the new graph's output, over the update's `transition` seconds of
//! tick time, on a quintic curve.

mod common;

use std::any::Any;

use common::*;
use rasl_graph::{
    CountSpec, InputPortSpec, Node, NodeError, OutputPortSpec, PortIo, PortSpecs, TickContext,
};
use rasl_runtime::{PlanUpdate, RunPlan, Runtime, Ticker};
use rasl_signal::MATRIX;

/// A source that writes `rows` rows of `value` every pull, or `payload` if set.
struct Level {
    value: f32,
    rows: usize,
    payload: Option<rasl_signal::MatrixPayload>,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

fn level(id: &str, value: f32, rows: usize) -> (String, Box<dyn Node>) {
    (
        id.to_string(),
        Box::new(Level {
            value,
            rows,
            payload: None,
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&MATRIX).count(CountSpec::Fixed(rows)),
            )]),
            base: test_base(id),
        }),
    )
}

#[async_trait::async_trait]
impl Node for Level {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        match &self.payload {
            Some(payload) => io.write("out", rasl_signal::Frame::new("c", 0.0, payload.clone())),
            None => io.write("out", matrix_frame(self.value, self.rows)),
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Passes `in` to `out`, and logs what it read.
struct Pass {
    log: SharedLog,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    base: rasl_graph::NodeBase,
}

#[async_trait::async_trait]
impl Node for Pass {
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn base(&self) -> &rasl_graph::NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut rasl_graph::NodeBase {
        &mut self.base
    }
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let frame = io.read("in")?.cloned();
        self.log.lock().unwrap().seen.push(first(frame.as_ref()));
        if let Some(frame) = frame {
            io.write("out", frame)?;
        }
        Ok(())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The quintic ease at `x` (share of the fade gone).
fn ease(x: f64) -> f64 {
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

/// What the sink read at each pull (its first value).
fn seen(log: &SharedLog) -> Vec<f32> {
    log.lock()
        .unwrap()
        .seen
        .iter()
        .map(|v| v.unwrap())
        .collect()
}

fn close(a: &[f32], b: &[f64]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| (f64::from(*a) - b).abs() < 1e-5)
}

type Nodes = Vec<(String, Box<dyn Node>)>;

/// `old -> sink`, with the sink at 50 Hz.
fn one_source(source: &str, value: f32, rows: usize) -> (RunPlan, Nodes, SharedLog) {
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    (
        plan(&[source, "sink"], &[(source, "sink")]),
        vec![level(source, value, rows), sink.boxed()],
        log,
    )
}

/// Replace `old` by `new` (writing `value` in `rows` rows) in front of the sink.
fn replace(old: &str, new: &str, value: f32, rows: usize, transition: f64) -> PlanUpdate {
    let mut update = PlanUpdate::new(plan(&[new, "sink"], &[(new, "sink")]));
    update.nodes = vec![{
        let (id, node) = level(new, value, rows);
        (id.into(), node)
    }];
    update.added = vec![new.into()];
    update.removed = vec![old.into()];
    update.rerouted = vec!["sink".into()];
    update.transition = transition;
    update
}

async fn ticks(ticker: &mut Ticker<'_>, at: &[f64]) {
    for t in at {
        ticker.tick(*t).await.unwrap();
    }
}

#[tokio::test]
async fn test_a_kept_sink_fades_to_the_new_source_over_the_transition() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0, 0.5]).await;
    ticker
        .runtime
        .apply_update(replace("a", "b", 10.0, 2, 1.0))
        .await
        .unwrap();
    // The fade starts at the first tick after the swap (1.0) and ends a second later
    ticks(&mut ticker, &[1.0, 1.25, 1.5, 1.75, 2.0, 2.5]).await;
    ticker.finish().await;
    let expected = [
        0.0,
        0.0,
        0.0,
        10.0 * ease(0.25),
        5.0,
        10.0 * ease(0.75),
        10.0,
        10.0,
    ];
    assert!(close(&seen(&log), &expected), "{:?}", seen(&log));
    // Every row is faded, not only the first
    let read = log.lock().unwrap().read.clone();
    assert_eq!(read[4], Some(vec![5.0, 5.0]));
}

#[tokio::test]
async fn test_a_zero_transition_switches_at_once() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    ticker
        .runtime
        .apply_update(replace("a", "b", 10.0, 2, 0.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[0.02, 0.04]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![0.0, 10.0, 10.0]);
}

#[tokio::test]
async fn test_a_reload_mid_fade_fades_on_from_what_is_shown() {
    let (p, nodes, log) = one_source("a", 0.0, 1);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    ticker
        .runtime
        .apply_update(replace("a", "b", 10.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await; // shows 5
    ticker
        .runtime
        .apply_update(replace("b", "c", 20.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[2.0, 2.5, 3.0]).await;
    ticker.finish().await;
    let expected = [0.0, 0.0, 5.0, 5.0, 12.5, 20.0];
    assert!(close(&seen(&log), &expected), "{:?}", seen(&log));
}

#[tokio::test]
async fn test_a_zero_transition_reload_cuts_a_fade_in_progress() {
    let (p, nodes, log) = one_source("a", 0.0, 1);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    ticker
        .runtime
        .apply_update(replace("a", "b", 10.0, 1, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker
        .runtime
        .apply_update(replace("b", "c", 20.0, 1, 0.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[1.6]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&log), &[0.0, 0.0, 5.0, 20.0]),
        "{:?}",
        seen(&log)
    );
}

#[tokio::test]
async fn test_a_shape_change_cuts() {
    let (p, nodes, log) = one_source("a", 0.0, 2);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    ticker
        .runtime
        .apply_update(replace("a", "b", 10.0, 3, 1.0))
        .await
        .unwrap();
    ticks(&mut ticker, &[0.5, 1.0]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![0.0, 10.0, 10.0]);
}

#[tokio::test]
async fn test_a_restarted_sink_does_not_fade() {
    let (p, nodes, _) = one_source("a", 0.0, 1);
    let mut rt = runtime(p, nodes);
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = replace("a", "b", 10.0, 1, 1.0);
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let (id, node) = sink.boxed();
    update.nodes.push((id.into(), node));
    update.rerouted.clear();
    update.restarted = vec!["sink".into()];
    ticker.runtime.apply_update(update).await.unwrap();
    ticks(&mut ticker, &[0.5]).await;
    ticker.finish().await;
    assert_eq!(seen(&log), vec![10.0]);
}

#[tokio::test]
async fn test_a_sink_whose_upstream_is_unchanged_does_not_fade() {
    // a -> one, b -> two; only a is replaced
    let (one, two) = (
        Probe::sink("one", 50.0).writes(Writes::Nothing),
        Probe::sink("two", 50.0).writes(Writes::Nothing),
    );
    let (one_log, two_log) = (one.log.clone(), two.log.clone());
    let mut rt: Runtime = runtime(
        plan(&["a", "b", "one", "two"], &[("a", "one"), ("b", "two")]),
        vec![
            level("a", 0.0, 1),
            level("b", 4.0, 1),
            one.boxed(),
            two.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(
        &["c", "b", "one", "two"],
        &[("c", "one"), ("b", "two")],
    ));
    let (id, node) = level("c", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["c".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["one".into()];
    update.transition = 1.0;
    ticker.runtime.apply_update(update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    assert!(
        close(&seen(&one_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&one_log)
    );
    assert_eq!(seen(&two_log), vec![4.0, 4.0, 4.0]);
}

#[tokio::test]
async fn test_a_change_further_upstream_fades_only_at_the_sink() {
    // a -> mid -> sink; a is replaced. mid passes its input on
    let mid_log = SharedLog::default();
    let mid = Pass {
        log: mid_log.clone(),
        inputs: PortSpecs::new([("in", InputPortSpec::new(&MATRIX))]),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&MATRIX))]),
        base: test_base("mid"),
    };
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let sink_log = sink.log.clone();
    let mut rt = runtime(
        plan(&["a", "mid", "sink"], &[("a", "mid"), ("mid", "sink")]),
        vec![
            level("a", 0.0, 1),
            ("mid".to_string(), Box::new(mid) as Box<dyn Node>),
            sink.boxed(),
        ],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(
        &["b", "mid", "sink"],
        &[("b", "mid"), ("mid", "sink")],
    ));
    let (id, node) = level("b", 10.0, 1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["mid".into()];
    update.transition = 1.0;
    ticker.runtime.apply_update(update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5]).await;
    ticker.finish().await;
    // mid is not a sink: it sees the new source at once; the sink fades, once
    assert_eq!(seen(&mid_log), vec![0.0, 10.0, 10.0]);
    assert!(
        close(&seen(&sink_log), &[0.0, 0.0, 5.0]),
        "{:?}",
        seen(&sink_log)
    );
}

#[tokio::test]
async fn test_a_negative_or_infinite_transition_is_refused() {
    for transition in [-1.0, f64::INFINITY, f64::NAN] {
        let (p, nodes, _) = one_source("a", 0.0, 1);
        let mut rt = runtime(p, nodes);
        let ticker = Ticker::start(&mut rt).await.unwrap();
        let error = ticker
            .runtime
            .apply_update(replace("a", "b", 10.0, 1, transition))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("transition"), "{error}");
        ticker.finish().await;
    }
}

/// On the show thread, through the handle: the swap carries the fade's buffers, and the
/// sink fades on real time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_fade_through_the_handle_on_the_show_thread() {
    let sink = Probe::sink("sink", 100.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let mut rt = Runtime::new(
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![level("a", 0.0, 4), sink.boxed()],
        rasl_runtime::RuntimeOptions::default(),
    )
    .unwrap();
    let handle = rt.handle();
    let driver = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let applied = handle
            .request_update(replace("a", "b", 10.0, 4, 0.2))
            .unwrap();
        applied.await.unwrap().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        handle.stop();
    });
    rt.run().await.unwrap();
    driver.await.unwrap();
    let values = seen(&log);
    assert_eq!(values[0], 0.0);
    assert_eq!(*values.last().unwrap(), 10.0);
    assert!(values.windows(2).all(|w| w[0] <= w[1]), "{values:?}");
    let between = values.iter().filter(|v| **v > 0.0 && **v < 10.0).count();
    // 0.2 s at 100 Hz: about 19 blended frames (fewer if the machine drops ticks)
    assert!(
        (5..=21).contains(&between),
        "{between} blended frames: {values:?}"
    );
}

/// A colour source: one HSL colour, `hue` in turns.
fn hsl(id: &str, hue: f32) -> (String, Box<dyn Node>) {
    let payload =
        rasl_color::new_color(&rasl_color::HSL, ndarray::array![[hue, 1.0, 0.5]], None).unwrap();
    (
        id.to_string(),
        Box::new(Level {
            value: 0.0,
            rows: 1,
            payload: Some(payload),
            inputs: PortSpecs::empty(),
            outputs: PortSpecs::new([("out", OutputPortSpec::new(&rasl_color::HSL))]),
            base: test_base(id),
        }),
    )
}

/// A colour fade is the payload type's own mix: in its model, hue the short way round.
#[tokio::test]
async fn test_a_colour_fades_in_its_model_with_hue_the_short_way() {
    let sink = Probe::sink("sink", 50.0).writes(Writes::Nothing);
    let log = sink.log.clone();
    let mut rt = runtime(
        plan(&["a", "sink"], &[("a", "sink")]),
        vec![hsl("a", 0.9), sink.boxed()],
    );
    let mut ticker = Ticker::start(&mut rt).await.unwrap();
    ticks(&mut ticker, &[0.0]).await;
    let mut update = PlanUpdate::new(plan(&["b", "sink"], &[("b", "sink")]));
    let (id, node) = hsl("b", 0.1);
    update.nodes = vec![(id.into(), node)];
    update.added = vec!["b".into()];
    update.removed = vec!["a".into()];
    update.rerouted = vec!["sink".into()];
    update.transition = 1.0;
    ticker.runtime.apply_update(update).await.unwrap();
    ticks(&mut ticker, &[1.0, 1.5, 2.0]).await;
    ticker.finish().await;
    let read = log.lock().unwrap().read.clone();
    let hue = |i: usize| f64::from(read[i].as_ref().unwrap()[0]);
    assert!((hue(1) - 0.9).abs() < 1e-6);
    // Halfway from 0.9 to 0.1 through 0, not through 0.5
    let mid = hue(2);
    assert!(!(1e-5..=1.0 - 1e-5).contains(&mid), "{mid}");
    assert_eq!(read[2].as_ref().unwrap()[1..], [1.0, 0.5]);
    assert!((hue(3) - 0.1).abs() < 1e-6);
}
