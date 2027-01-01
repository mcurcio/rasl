//! `Recorder` in whole graphs on a simulated clock: what it saves is what was published, and
//! the show is the same with and without it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use prost::Message as _;
use rasl_config::parse_config;
use rasl_config::reload::{plan_update, NextPlan};
use rasl_graph::{NodeCount, NodeError, TickContext};
use rasl_nodes::recorder::folder::RECORDINGS_DIR;
use rasl_nodes::recorder::message::{DetailValue, Recorded};
use rasl_runtime::{DueTimes, RunPlan, Runtime, RuntimeOptions, ShowMode, SimClock, TickObserver};
use rasl_signal::Frame;

use rasl_devices as _;
use rasl_nodes as _;

/// The folder this process records under, set once: the tests share its environment. Each uses
/// its own node id, so its own folder in it.
fn recordings() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("rasl-recorder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(RECORDINGS_DIR, &dir);
        dir
    })
}

/// One saved message: its input, and what it holds.
type Saved = (String, Recorded);

/// Every finished recording of `node`, oldest first.
fn files(node: &str) -> Vec<Vec<Saved>> {
    let dir = recordings().join(node);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let bytes = std::fs::read(path).unwrap();
            let summary = mcap::Summary::read(&bytes).unwrap();
            let summary = summary.unwrap_or_else(|| panic!("{} was finished", path.display()));
            let clock = mcap::read::metadata(&bytes, &summary.metadata_indexes[0]).unwrap();
            let clock = |name: &str| clock.metadata[name].parse::<f64>().unwrap();
            let unix = |t: f64| clock("unix_ns") / 1e9 + t - clock("rasl_seconds");
            let near = |ns: u64, t: f64| (ns as f64 / 1e9 - unix(t)).abs() < 1e-5;
            let mut last = 0;
            mcap::MessageStream::new(&bytes)
                .unwrap()
                .map(|message| {
                    let message = message.unwrap();
                    assert!(message.log_time >= last, "in tick order");
                    last = message.log_time;
                    let saved = Recorded::decode(&*message.data).unwrap();
                    assert!(near(message.log_time, saved.tick_time));
                    assert!(near(message.publish_time, saved.timestamp));
                    (message.channel.topic.clone(), saved)
                })
                .collect()
        })
        .collect()
}

/// What an observer saw: (tick time, node, port, frame).
type Seen = Arc<Mutex<Vec<(f64, String, String, Frame)>>>;

struct Watch {
    now: Arc<Mutex<f64>>,
    published: Seen,
    read: Seen,
}

impl TickObserver for Watch {
    fn published(&mut self, node: &str, port: &str, frame: &Frame) {
        let now = *self.now.lock().unwrap();
        let row = (now, node.into(), port.into(), frame.detach());
        self.published.lock().unwrap().push(row);
    }
    fn input(&mut self, node: &str, port: &str, frame: &Frame) {
        let now = *self.now.lock().unwrap();
        let row = (now, node.into(), port.into(), frame.detach());
        self.read.lock().unwrap().push(row);
    }
    fn failed(&mut self, node: &str, error: &NodeError) {
        panic!("{node} failed: {error}");
    }
}

struct Ran {
    published: Vec<(f64, String, String, Frame)>,
    read: Vec<(f64, String, String, Frame)>,
    counts: BTreeMap<String, BTreeMap<NodeCount, u64>>,
}

/// Run `config` for `seconds` of simulated time from clock time 1000.
async fn run(config: &str, seconds: f64) -> Ran {
    recordings();
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}"));
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let clock = SimClock::new();
    clock.set(1000.0);
    let options = RuntimeOptions {
        clock: Some(Arc::new(clock.clone())),
        show: ShowMode::Inline,
        ..RuntimeOptions::default()
    };
    let (mut runtime, _updater) = Runtime::new(plan, nodes, options).unwrap();
    let (now, published, read) = (Arc::default(), Seen::default(), Seen::default());
    runtime.executor_mut().observer = Some(Box::new(Watch {
        now: Arc::clone(&now),
        published: Arc::clone(&published),
        read: Arc::clone(&read),
    }));
    runtime.start_nodes().await.unwrap();
    let mut due = DueTimes::new(runtime.rate_drivers(), 1000.0, None);
    let mut n = 0;
    while let Some((at, sinks)) = due.next().filter(|(at, _)| *at < 1000.0 + seconds) {
        clock.set(at);
        *now.lock().unwrap() = at;
        let tick = TickContext::new(n, at - 1000.0, 0.0, at);
        runtime.tick(&tick, &sinks).await;
        runtime.wake_marked();
        due.advance(&sinks, at);
        n += 1;
        // Let the writing task keep up, as it does in real time
        tokio::task::yield_now().await;
    }
    runtime.stop_nodes().await;
    let counts = runtime
        .handle()
        .node_measures()
        .into_iter()
        .map(|(id, m)| (id.to_string(), m.counters.into_iter().collect()))
        .collect();
    let take = |seen: &Seen| std::mem::take(&mut *seen.lock().unwrap());
    Ran {
        published: take(&published),
        read: take(&read),
        counts,
    }
}

/// Nodes whose output depends on when they run (`Smooth`, `Crossfade`, `CueStack`), three rates,
/// a color, a bool and a count, and `taps` beside them.
fn show(taps: &str) -> String {
    format!(
        "graph {{
    node Waveform wave {{ output_channels 1; frequency_hz 0.7; metadata {{ room 3; }} }}
    node literal red color:srgb [[1, 0, 0], [0, 0, 1]];
    node literal white color:srgb [[1, 1, 1], [1, 1, 1]];
    node Smooth slow {{ smooth_period 300ms; connect wave input; }}
    node Threshold high {{ level 0.5; connect wave; }}
    node Rises ups {{ connect high; }}
    node Crossfade look {{ seconds 0.4; connect red input0; connect white input1; connect high selector; }}
    node ConsoleSink fast {{ fps 30; connect look; }}
    node ConsoleSink lazy {{ fps 7; connect slow; }}
    node CueStack cues {{ cues {{ name red; }} cues {{ name white; fade 0.5; }}
        connect red cue0; connect white cue1; connect ups go; }}
    node ConsoleSink counted {{ fps 10; connect cues; }}
    {taps}
}}
"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_saves_each_publication_of_every_type_as_it_was_published() {
    let taps = "node Recorder every_type { max_size 1GB;
        ports { wave; look; high; slow; }
        connect wave wave; connect look look; connect high high; connect slow slow; }";
    let ran = run(&show(taps), 3.0).await;
    let files = files("every_type");
    assert_eq!(files.len(), 1);
    let inputs = ["wave", "look", "high", "slow"];
    let published: Vec<_> = ran
        .published
        .iter()
        .filter(|(_, node, _, _)| inputs.contains(&node.as_str()))
        .collect();
    assert!(published.len() > 200);
    assert_eq!(files[0].len(), published.len());
    for input in inputs {
        let saved = files[0].iter().filter(|(name, _)| name == input);
        let expected = published.iter().filter(|(_, node, _, _)| node == input);
        for ((_, saved), (at, _, _, frame)) in saved.zip(expected) {
            let matrix = frame.payload().as_matrix().unwrap();
            assert_eq!(saved.tick_time, *at);
            assert_eq!(saved.timestamp, frame.timestamp());
            assert_eq!(saved.topic, frame.topic());
            assert_eq!(saved.payload_type, matrix.payload_type().class_name);
            assert_eq!(
                saved.color_model,
                matrix.tags().model.as_deref().unwrap_or("")
            );
            assert_eq!(
                (saved.rows as usize, saved.columns as usize),
                matrix.data().dim()
            );
            assert_eq!(saved.values, matrix.flatten());
            assert!(!saved.carried_over);
        }
    }
    let wave = &files[0].iter().find(|(name, _)| name == "wave").unwrap().1;
    assert_eq!(wave.metadata[0].key, "room");
    assert_eq!(wave.metadata[0].value, Some(DetailValue::Text("3".into())));
    let counts = &ran.counts["every_type"];
    assert_eq!(counts[&NodeCount::FramesOffered], published.len() as u64);
    assert_eq!(counts[&NodeCount::FramesSent], published.len() as u64);
    assert_eq!(counts[&NodeCount::FramesSkipped], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_count_is_saved_as_a_count() {
    let taps = "node Recorder counts { max_size 1GB; ports { ups; } connect ups ups; }";
    run(&show(taps), 3.0).await;
    let saved: Vec<u64> = files("counts")[0]
        .iter()
        .map(|(_, m)| m.count.expect("a count").value)
        .collect();
    assert!(saved.is_sorted());
    assert_eq!((saved.first(), saved.last()), (Some(&0), Some(&2)));
}

/// The same rows, or a failure naming the first that differs. Compared as printed (every
/// digit of these small frames): a count also holds which start it began with, which no two
/// runs share.
fn assert_same(alone: &[(f64, String, String, Frame)], tapped: &[(f64, String, String, Frame)]) {
    for (a, b) in alone.iter().zip(tapped) {
        assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }
    assert_eq!(alone.len(), tapped.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_show_is_the_same_with_and_without_it() {
    let alone = run(&show(""), 3.0).await;
    // Everything tapped, and a node nothing else reads
    let taps = "node SeededRandom unread { output_channels 4; }
        node Recorder all { max_size 1GB;
        ports { a; b; c; d; e; f; g; h; }
        connect wave a; connect red b; connect white c; connect slow d; connect high e;
        connect ups f; connect look g; connect unread h; }";
    let tapped = run(&show(taps), 3.0).await;
    let of_show = |rows: Vec<(f64, String, String, Frame)>| {
        rows.into_iter()
            .filter(|(_, node, _, _)| node != "all")
            .collect::<Vec<_>>()
    };
    assert!(alone.published.len() > 300);
    assert_same(&alone.published, &of_show(tapped.published));
    assert_same(&alone.read, &of_show(tapped.read));
    assert!(files("all")[0].iter().all(|(name, _)| name != "h"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_minute_is_a_file() {
    let config = "graph {
    node Waveform wave { output_channels 1; frequency_hz 0.01; }
    node ConsoleSink a { fps 1; connect wave; }
    node Recorder minutes { max_size 1GB; ports { wave; } connect wave wave; }
}";
    run(config, 130.0).await;
    let files = files("minutes");
    let spans: Vec<_> = files
        .iter()
        .map(|f| (f[0].1.tick_time, f.last().unwrap().1.tick_time))
        .collect();
    assert_eq!(
        spans,
        [(1000.0, 1059.0), (1060.0, 1119.0), (1120.0, 1129.0)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_ends_and_starts_files_and_a_new_one_opens_with_values_from_before() {
    let config = "graph {
    node Waveform square { output_channels 1; shape square; frequency_hz 0.23; }
    node Threshold high { level 0.5; connect square; }
    node Waveform still { output_channels 1; frequency_hz 0.01; }
    node ConsoleSink a { fps 10; connect high; }
    node ConsoleSink b { fps 1; connect still; }
    node Recorder switched { max_size 1GB; ports { still; } connect still still; connect high on; }
}";
    let ran = run(config, 8.0).await;
    let on: Vec<f64> = ran
        .published
        .iter()
        .filter(|(_, node, _, frame)| {
            node == "high" && frame.payload().as_matrix().unwrap().data()[[0, 0]] != 0.0
        })
        .map(|(at, ..)| *at)
        .collect();
    let files = files("switched");
    assert_eq!(files.len(), 2, "one for each stretch it was on");
    for file in &files {
        for (_, m) in file {
            assert!(
                on.contains(&m.tick_time),
                "{} while off: {on:?}",
                m.tick_time
            );
        }
    }
    // `still` publishes once a second, and the switch went on again between two
    let (_, first) = &files[1][0];
    assert!(first.carried_over);
    assert_eq!(first.timestamp, first.tick_time.floor());
    assert!(files[1][1..].iter().all(|(_, m)| !m.carried_over));
    let counts = &ran.counts["switched"];
    assert_eq!(
        counts[&NodeCount::FramesOffered],
        counts[&NodeCount::FramesSent]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_nothing_runs_records_nothing_and_says_so() {
    let taps = "node Threshold stray { level 0.5; connect wave; }
        node Recorder unset { max_size 1GB; ports { wave; } connect wave wave; connect stray on; }";
    let ran = run(&show(taps), 1.0).await;
    assert!(files("unset").is_empty());
    let unset = NodeCount::Problem("recorder_switch_unset");
    assert!(ran.counts["unset"][&unset] > 10);
}

/// The ids of the nodes that reloading `before` as `after` restarts.
fn restarts(before: &str, after: &str) -> Vec<String> {
    recordings();
    let plan = |text: &str| {
        RunPlan::from_execution_plan(parse_config(text).unwrap_or_else(|e| panic!("{e}")))
    };
    let (running, _) = plan(before);
    let (plan, nodes) = plan(after);
    let next = NextPlan {
        plan,
        nodes,
        transition: 0.0,
    };
    plan_update(&running, next)
        .map(|u| u.restarted.iter().map(ToString::to_string).collect())
        .unwrap_or_default()
}

#[test]
fn recording_a_receiver_in_use_restarts_nothing_and_an_unused_one_starts_receiving() {
    let graph = |lines: &str| {
        format!(
            "graph {{
    node SacnUniverse net {{ universe 1; channels 3; }}
    node SineSource s {{ output_channels 3; }}
    {lines}
}}"
        )
    };
    let sink = "node ConsoleSink out { fps 1; connect net.dmx; }";
    let idle = "node ConsoleSink out { fps 1; connect s; }";
    let rec = "node Recorder r { max_size 1GB; ports { a; } connect net.count a; }";
    let (in_use, tapped) = (graph(sink), graph(&format!("{sink}\n{rec}")));
    assert!(restarts(&in_use, &tapped).is_empty());
    assert!(restarts(&tapped, &in_use).is_empty());
    let (unused, heard) = (graph(idle), graph(&format!("{idle}\n{rec}")));
    assert_eq!(restarts(&unused, &heard), ["net"]);
    assert_eq!(restarts(&heard, &unused), ["net"]);
    // One that sends and was not receiving is no different: it has to start to
    let sends = graph("node SacnUniverse out { universe 2; channels 3; connect s; }");
    let both = sends.replace(
        "connect s; }",
        &format!("connect s; }}\n{}", rec.replace("net", "out")),
    );
    assert_eq!(restarts(&sends, &both), ["out"]);
}

#[test]
fn the_docs_example_loads() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    let docs = std::fs::read_to_string(path).unwrap();
    let section = docs.split("\n### Recorder\n").nth(1).unwrap();
    let example = section.split("```nginx\n").nth(1).unwrap();
    let example = example.split("```").next().unwrap();
    parse_config(example).unwrap_or_else(|e| panic!("{e}"));
}

/// A node that runs only because a clock reads its rate is heard.
#[test]
fn a_clocks_live_rate_can_be_recorded() {
    let config = "graph Live {
    node Waveform w { output_channels 1; }
    node ConsoleSink k { fps 10; connect w; }
}
graph {
    node Waveform speed { output_channels 1; }
    node Live live { clock { connect speed; } }
    node Recorder r { max_size 1GB; ports { a; } connect speed a; }
}";
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}"));
    let (plan, nodes) = RunPlan::from_execution_plan(plan);
    let drivers = rasl_runtime::find_rate_drivers(&plan, &nodes).unwrap();
    let undriven = rasl_runtime::find_undriven(&plan, &nodes, &drivers);
    assert_eq!(rasl_runtime::find_unheard(&plan, &undriven), []);
    assert!(undriven.is_empty(), "{undriven:?}");
}
