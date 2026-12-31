//! `GET /metrics`'s text, from a runtime ticked by hand: which node each series is of, the
//! histograms, a failure's time, and that `docs/metrics.md` lists every metric served.

use std::collections::BTreeSet;
use std::sync::Arc;

use rasl_app::engine::Engine;
use rasl_app::server::metrics::Scrape;
use rasl_app::server::AppState;
use rasl_config::reload::{Changes, Status};
use rasl_graph::TickContext;
use rasl_runtime::{Runtime, ShowMode, SimClock};

/// Two nodes in a nested graph inside another, and a sink of the show's.
const CONFIG: &str = "graph Inner {
    node Waveform wave { shape sawtooth; frequency_hz 1; output_channels 1; }
    output out wave;
}
graph Outer {
    node Inner inner;
    output out inner.out;
}
graph {
    node Outer left;
    node ConsoleSink sink { fps 10; connect left.out; }
}
";

struct Show {
    runtime: Runtime,
    clock: SimClock,
    state: AppState,
}

impl Show {
    async fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rasl-metrics-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.conf");
        std::fs::write(&path, CONFIG).unwrap();
        let engine = Engine::load(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        let engine = engine.expect("the config loads");
        let status = Status {
            watching: Some(path),
            files: None,
            running: engine.version.clone(),
            last_reload: None,
            restart_changes: Vec::new(),
            graph: Arc::new(engine.running().expect("rates")),
            settled: true,
        };
        let clock = SimClock::new();
        let (mut runtime, _updater) = engine
            .into_runtime(Some(Arc::new(clock.clone())), ShowMode::Inline)
            .unwrap();
        let state = AppState::new(runtime.handle(), Changes::fixed(status));
        runtime.start_nodes().await.unwrap();
        Self {
            runtime,
            clock,
            state,
        }
    }

    /// Run `ticks` ticks at 10 Hz, then scrape.
    async fn scrape_after(&mut self, ticks: u32) -> String {
        for n in 0..ticks {
            let t = f64::from(n) * 0.1;
            self.clock.set(t);
            let tick = TickContext::new(u64::from(n), t, 0.1, t);
            self.runtime.tick(&tick, &["sink"]).await;
        }
        Scrape::of(&self.state).text()
    }
}

/// The value of `series`, written as the text format writes it.
fn value(text: &str, series: &str) -> f64 {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("no {series} in:\n{text}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn each_series_names_its_node_its_type_and_the_graph_it_is_in() {
    let mut show = Show::start("labels").await;
    let text = show.scrape_after(3).await;
    show.runtime.stop_nodes().await;
    let wave =
        "node=\"left/inner/wave\",type=\"WaveformNode\",graph=\"left/inner\",graph_type=\"Inner\"";
    let sink = "node=\"sink\",type=\"ConsoleSinkNode\",graph=\"\",graph_type=\"\"";
    for node in [wave, sink] {
        let of = |metric: &str| value(&text, &format!("{metric}{{{node}}}"));
        assert_eq!(of("rasl_node_pull_seconds_count"), 3.0);
        assert!(of("rasl_node_pull_seconds_sum") > 0.0);
        assert_eq!(of("rasl_node_pulls_abandoned_total"), 0.0);
        let state = |s: &str| value(&text, &format!("rasl_node_state{{{node},state=\"{s}\"}}"));
        assert_eq!((state("running"), state("disabled")), (1.0, 0.0));
        for cause in ["input", "pull", "panic"] {
            let series = format!("rasl_node_failures_total{{{node},cause=\"{cause}\"}}");
            assert_eq!(value(&text, &series), 0.0);
        }
    }
    let of_sink = |metric: &str| value(&text, &format!("{metric}{{{sink}}}"));
    assert_eq!(of_sink("rasl_node_frames_offered_total"), 3.0);
    assert_eq!(of_sink("rasl_node_rate_hertz"), 10.0);
    // A gauge of something that has not happened is absent, not 0
    assert!(!text.contains("rasl_node_last_failure_timestamp_seconds{"));
    assert!(!text.contains("\nrasl_config_last_reload_success "));
    // The watched files cannot be read
    assert_eq!(value(&text, "rasl_config_files_readable"), 0.0);
}

#[tokio::test]
async fn a_histograms_buckets_rise_to_its_count() {
    let mut show = Show::start("buckets").await;
    let text = show.scrape_after(4).await;
    show.runtime.stop_nodes().await;
    let buckets: Vec<(&str, u64)> = text
        .lines()
        .filter(|l| l.starts_with("rasl_node_pull_seconds_bucket{node=\"sink\""))
        .map(|l| {
            let (le, n) = l.split_once("le=\"").unwrap().1.split_once("\"} ").unwrap();
            (le, n.parse().unwrap())
        })
        .collect();
    assert_eq!(buckets.len(), 14, "{buckets:?}");
    assert!(buckets.windows(2).all(|w| w[0].1 <= w[1].1), "{buckets:?}");
    assert_eq!(buckets[13], ("+Inf", 4));
}

#[tokio::test]
async fn the_docs_list_every_metric_with_its_type() {
    let mut show = Show::start("docs").await;
    let text = show.scrape_after(1).await;
    show.runtime.stop_nodes().await;
    let served: BTreeSet<(String, String)> = text
        .lines()
        .filter_map(|l| l.strip_prefix("# TYPE ")?.split_once(' '))
        .map(|(name, kind)| (name.to_owned(), kind.to_owned()))
        .collect();
    let page = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/metrics.md");
    let documented: BTreeSet<(String, String)> = std::fs::read_to_string(page)
        .unwrap()
        .lines()
        .filter_map(|l| {
            let (name, rest) = l.strip_prefix("| `rasl_")?.split_once("` | ")?;
            let kind = rest.split_once(" |")?.0;
            Some((format!("rasl_{name}"), kind.to_owned()))
        })
        .collect();
    let undocumented: Vec<_> = served.difference(&documented).collect();
    let gone: Vec<_> = documented.difference(&served).collect();
    assert!(
        undocumented.is_empty() && gone.is_empty(),
        "served but not in docs/metrics.md: {undocumented:?}; there but not served: {gone:?}"
    );
}
