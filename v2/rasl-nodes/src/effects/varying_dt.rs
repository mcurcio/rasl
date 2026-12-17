//! `tests/nodes/test_varying_dt.py`: stateful nodes give the same output over a span of time
//! however often they are pulled. A node shared by sinks of different rates is pulled at the
//! union of their times, so its dt varies from pull to pull; each node here is pulled across
//! half a second at 20 Hz, at 30 Hz and at the uneven mix of both, and must end in one place.

use std::collections::BTreeSet;

use ndarray::{array, Array2};
use rasl_color::{new_color, HSL, RGB};
use rasl_graph::testing::TestIo;
use rasl_graph::Node;
use rasl_signal::{MatrixPayload, BOOL};
use serde_json::json;

use crate::support::testing::*;

const SPAN_S: f64 = 0.5;

/// Every due time of the given rates in [0, SPAN_S], in order, each once.
fn times(rates_hz: &[u32]) -> Vec<f64> {
    let nanos: BTreeSet<i64> = rates_hz
        .iter()
        .flat_map(|&hz| {
            (0..=(SPAN_S * f64::from(hz)) as u32)
                .map(move |n| (f64::from(n) / f64::from(hz) * 1e9).round() as i64)
        })
        .collect();
    nanos.into_iter().map(|n| n as f64 / 1e9).collect()
}

fn schedules() -> [(&'static str, Vec<f64>); 3] {
    [
        ("20 Hz", times(&[20])),
        ("30 Hz", times(&[30])),
        ("20 and 30 Hz", times(&[20, 30])),
    ]
}

type Feed = fn(&mut TestIo, f64);

/// Makes a fresh [`Case`].
type Make = fn() -> Case;

/// A node, what it is fed before each pull at `t`, and the port read.
struct Case {
    node: Box<dyn Node>,
    feed: Feed,
    port: &'static str,
}

fn build(name: &str, settings: serde_json::Value) -> Box<dyn Node> {
    (rasl_graph::get_node_type(name).unwrap().build)(&settings).unwrap()
}

fn hsl(h: f32, s: f32, l: f32) -> MatrixPayload {
    new_color(&HSL, array![[h, s, l]], None).unwrap()
}

/// A 1 s fade whose selector turns true after the first pull: half way at 0.5 s.
fn crossfade() -> Case {
    Case {
        node: build("CrossfadeNode", json!({"id": "x", "seconds": 1.0})),
        feed: |io, t| {
            io.set("input0", frame(0.0, hsl(0.0, 0.2, 0.2)));
            io.set("input1", frame(0.0, hsl(0.4, 0.8, 0.6)));
            let on = if t > 0.0 { 1.0 } else { 0.0 };
            let selector = MatrixPayload::of_type(&BOOL, array![[on]], Default::default());
            io.set("selector", frame(0.0, selector.unwrap()));
        },
        port: "out",
    }
}

fn smooth(settings: serde_json::Value) -> Case {
    let mut config = json!({"id": "s"});
    config
        .as_object_mut()
        .unwrap()
        .extend(settings.as_object().unwrap().clone());
    Case {
        node: build("SmoothNode", config),
        feed: |io, t| {
            let values: &[f32] = if t == 0.0 { &[0.0, 0.0] } else { &[1.0, 0.5] };
            io.set("input", frame(0.0, col(values)));
        },
        port: "output",
    }
}

/// Dark from the first pull, a new frame each pull: true once `below_for` has passed.
fn threshold(below_for: &str) -> Case {
    Case {
        node: build(
            "ThresholdNode",
            json!({"id": "th", "level": 0.1, "below_for": below_for}),
        ),
        feed: |io, t| {
            io.set("input", frame(t, col(&[0.0, 0.0])));
        },
        port: "below",
    }
}

fn twinkle() -> Case {
    Case {
        node: build("TwinkleEffectNode", json!({"id": "t", "frequency_hz": 1.0})),
        feed: |io, _| {
            let ones = new_color(&RGB, Array2::ones((4, 3)), None).unwrap();
            io.set("input", frame(0.0, ones));
        },
        port: "out",
    }
}

fn waveform() -> Case {
    Case {
        node: build(
            "WaveformNode",
            json!({"id": "w", "shape": "sine", "frequency_hz": 0.7, "output_channels": 3}),
        ),
        feed: |_, _| {},
        port: "out",
    }
}

fn nodes() -> Vec<(&'static str, Make)> {
    vec![
        ("Crossfade", crossfade),
        ("Smooth (smooth_period)", || {
            smooth(json!({"smooth_period": "200ms"}))
        }),
        ("Smooth (slew_period)", || {
            smooth(json!({"smooth_period": "0ms", "slew_period": "2s"}))
        }),
        ("Threshold (below_for 0.45s)", || threshold("450ms")),
        ("Threshold (below_for 0.55s)", || threshold("550ms")),
        ("TwinkleEffect", twinkle),
        ("Waveform", waveform),
    ]
}

fn final_output(make: Make, times: &[f64]) -> Array2<f64> {
    let Case {
        mut node,
        feed,
        port,
    } = make();
    let mut io = TestIo::for_node(node.as_ref());
    let mut previous = 0.0;
    for (n, &t) in times.iter().enumerate() {
        feed(&mut io, t);
        rasl_graph::testing::pull(&mut *node, &tick(n as u64, t, t - previous), &mut io).unwrap();
        previous = t;
    }
    data(io.last(port).expect("written")).mapv(f64::from)
}

fn assert_close(got: &Array2<f64>, want: &Array2<f64>, atol: f64, what: &str) {
    assert_eq!(got.dim(), want.dim(), "{what}");
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() <= atol, "{what}: {got} vs {want}");
    }
}

#[test]
fn test_the_output_after_half_a_second_does_not_depend_on_the_pull_rate() {
    for (name, make) in nodes() {
        let results: Vec<(&str, Array2<f64>)> = schedules()
            .into_iter()
            .map(|(label, times)| (label, final_output(make, &times)))
            .collect();
        let reference = &results[0].1;
        for (label, result) in &results {
            assert_close(result, reference, 1e-4, &format!("{name} at {label}"));
        }
    }
}

/// Guards the test above: a node that ignored dt, or jumped, would also agree with itself.
#[test]
fn test_the_fade_and_the_filters_have_moved_but_not_arrived() {
    let [(_, hz20), (_, hz30), (_, both)] = schedules();
    let fade = final_output(crossfade, &hz20);
    assert_close(&fade, &array![[0.2, 0.5, 0.4]], 1e-4, "fade"); // half way
    let nodes = nodes();
    let smoothed = final_output(nodes[1].1, &hz30);
    assert!((smoothed[[0, 0]] - (1.0 - (-SPAN_S / 0.2).exp())).abs() <= 1e-4);
    let slew = final_output(nodes[2].1, &both);
    // 0.5 s of a 2 s full-scale slew
    assert_close(&slew, &array![[0.25], [0.25]], 1e-4, "slew");
    assert_eq!(final_output(nodes[3].1, &hz30), array![[1.0]]);
    assert_eq!(final_output(nodes[4].1, &both), array![[0.0]]);
}

/// Smooth with `steps frame`, fed pictures stamped every 25 ms (0.2, then 0.9 from 25 ms
/// on) and pulled at `hz` for half a second; its final output.
fn frame_steps_at(hz: u32, rate: f32) -> Array2<f64> {
    let mut node = build(
        "SmoothNode",
        json!({"id": "s", "smooth_period": "200ms", "steps": "frame"}),
    );
    let mut io = TestIo::for_node(node.as_ref());
    for n in 0..=(SPAN_S * f64::from(hz)) as u32 {
        let t = f64::from(n) / f64::from(hz);
        let picture = (t * 1000.0).round_ties_even() as i64 / 25; // the newest picture at t
        let value = if picture == 0 { 0.2 } else { 0.9 };
        io.set("input", frame(picture as f64 * 0.025, col(&[value; 3])));
        io.set("rate", frame(0.0, col(&[rate])));
        let dt = if n == 0 { 0.0 } else { 1.0 / f64::from(hz) };
        rasl_graph::testing::pull(&mut *node, &tick(u64::from(n), t, dt), &mut io).unwrap();
    }
    data(io.last("output").expect("written")).mapv(f64::from)
}

#[test]
fn test_frame_steps_end_in_one_state_whatever_the_pull_rate() {
    for rate in [0.0_f32, 4.0] {
        let results: Vec<(u32, Array2<f64>)> = [40, 60, 100]
            .into_iter()
            .map(|hz| (hz, frame_steps_at(hz, rate)))
            .collect();
        let expected = 0.9 - 0.7 * (-SPAN_S * (1.0 / 0.2 + f64::from(rate))).exp();
        for (hz, result) in &results {
            assert_close(
                result,
                &results[0].1,
                1e-6,
                &format!("{hz} Hz, rate {rate}"),
            );
        }
        for v in results[0].1.column(0) {
            assert!(
                (v - expected).abs() <= 1e-6,
                "rate {rate}: {v} vs {expected}"
            );
        }
    }
}
