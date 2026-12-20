//! Node tests that need a config: built from config text, checked when the config loads, or run
//! by the runtime. Ports of the config-level tests of `tests/nodes/test_literal_node.py`,
//! `test_compose_node.py`, `test_correction_node.py`, `test_lift_node.py`,
//! `test_hue_color_node.py` and `test_builtin_nodes_run.py`; the node-level tests of those
//! files are in rasl-nodes.

use std::any::Any;
use std::collections::BTreeSet;

use ndarray::Array2;
use rasl_color::RGB;
use rasl_config::node_directive::node_settings;
use rasl_config::structure::read_graph_lines;
use rasl_config::{parse_config, parse_document, ConfigError, ConfigValue};
use rasl_graph::{
    get_node_type, parse_node_config, register_node, CountSpec, GraphBuilder, InputPortSpec, Node,
    NodeBase, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs,
    TickContext,
};
use rasl_nodes::color::lift::LiftNode;
use rasl_nodes::literal::LiteralNode;
use rasl_runtime::Ticker;
use rasl_signal::{LEVELS, MATRIX};
use serde_json::json;

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;

mod pictures;
use pictures::*;

#[track_caller]
fn refused(config: &str, pattern: &str) -> ConfigError {
    let error = parse_config(config).expect_err("refused");
    let re = regex::Regex::new(pattern).expect("a pattern");
    assert!(
        re.is_match(&error.message),
        "{pattern:?} not in {}",
        error.message
    );
    error
}

#[track_caller]
fn built(config: &str) -> rasl_graph::ExecutionPlan {
    parse_config(config).unwrap_or_else(|e| panic!("{e}\n{config}"))
}

fn node<'p, T: 'static>(plan: &'p rasl_graph::ExecutionPlan, id: &str) -> Option<&'p T> {
    plan.nodes()
        .get(id)
        .and_then(|n| n.as_any().downcast_ref::<T>())
}

// --- Literal ---------------------------------------------------------------------------------

#[test]
fn test_parse_color_literal() {
    let plan = built(
        "graph {\n    node literal static_hsl color:hsl [[1, 0, 0], [0.5, 0, 0], [0.3, 0, 0]];\n}\n",
    );
    let literal: &LiteralNode = node(&plan, "static_hsl").expect("a literal node");
    let ty = literal.payload().payload_type();
    assert!(ty.is_a(&rasl_color::COLOR), "{}", ty.class_name);
    assert_eq!(ty.model, Some("hsl"));
}

#[test]
fn test_parse_matrix_literal() {
    let plan = built("graph {\n    node literal gains matrix [[1.0, 0.9, 0.8, 0.7]];\n}\n");
    let literal: &LiteralNode = node(&plan, "gains").expect("a literal node");
    assert!(std::ptr::eq(literal.payload().payload_type(), &MATRIX));
}

#[test]
fn test_parse_color_without_subtype() {
    let plan = built("graph {\n    node literal rgb_color color [[1, 0, 0]];\n}\n");
    let literal: &LiteralNode = node(&plan, "rgb_color").expect("a literal node");
    assert_eq!(literal.payload().payload_type().model, Some("srgb"));
}

#[test]
fn test_parse_literal_missing_value() {
    refused(
        "graph {\n    node literal test color:hsl;\n}\n",
        "literal node requires",
    );
}

#[test]
fn test_literal_connected_to_sink() {
    let plan = built(
        "graph {\n    node literal static_hsl color:hsl [[1, 0, 0], [0.5, 0, 0]];\n    node ConsoleSink console {\n        fps 1;\n        connect static_hsl;\n    }\n}\n",
    );
    assert!(plan.nodes().contains("static_hsl") && plan.nodes().contains("console"));
    let edges: Vec<(String, String)> = plan
        .edges()
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    assert!(edges.contains(&("static_hsl".to_string(), "console".to_string())));
}

// --- Compose: settings a config gives, and the graph's checks --------------------------------

/// The settings a Compose node line gives (Python's `_extract_config_dict`, read through the
/// node directive).
fn compose_settings(block: &str) -> ConfigValue {
    let text = format!("graph {{\n    node Compose c {block}\n}}\n");
    let tree = parse_document(&text).unwrap_or_else(|e| panic!("{e}"));
    let lines = read_graph_lines(&tree).unwrap_or_else(|e| panic!("{e}"));
    let line = lines.node("c").expect("the node line");
    node_settings("Compose", "c", line.directive, &tree, &[])
        .unwrap_or_else(|e| panic!("{e}"))
        .config
}

#[test]
fn test_accumulates_repeated_directives() {
    let settings = compose_settings("{ ports { hue; }; fill saturation 1; fill lightness 0.5; }");
    assert_eq!(
        settings["fill"],
        json!([["saturation", 1], ["lightness", 0.5]])
    );
}

#[test]
fn test_single_directive_not_wrapped() {
    let settings = compose_settings("{ ports { hue; }; fill saturation 1; }");
    assert_eq!(settings["fill"], json!(["saturation", 1]));
}

#[test]
fn test_nested_ports_block() {
    // A block of bare names reads like any block; Compose's settings take the names
    let settings = compose_settings("{ ports { hue; saturation; lightness; } fill hue 0; }");
    let ports = settings["ports"].clone();
    let names: Vec<String> = match &ports {
        ConfigValue::Object(map) => map.keys().cloned().collect(),
        ConfigValue::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        other => panic!("ports read as {other}"),
    };
    assert_eq!(names, ["hue", "saturation", "lightness"]);
    let compose = get_node_type("Compose").expect("registered");
    let mut config = settings.clone();
    config["id"] = json!("c");
    let node = (compose.build)(&config).unwrap_or_else(|e| panic!("{e}"));
    let inputs: Vec<&str> = node.inputs().names().collect();
    assert_eq!(inputs, ["hue", "saturation", "lightness"]);
}

fn build_node(type_name: &str, config: ConfigValue) -> Box<dyn Node> {
    let ty = get_node_type(type_name).expect("registered");
    (ty.build)(&config).unwrap_or_else(|e| panic!("{e}"))
}

fn sine_and_compose(fill: ConfigValue) -> GraphBuilder {
    let mut builder = GraphBuilder::new();
    builder
        .add_node(build_node(
            "SineSource",
            json!({"id": "sine", "output_channels": 10}),
        ))
        .expect("added");
    builder
        .add_node(build_node(
            "Compose",
            json!({"id": "compose", "ports": ["hue", "saturation", "lightness"], "fill": fill}),
        ))
        .expect("added");
    builder
        .connect("sine", "dmx", "compose", "hue", None, None, 1, None)
        .expect("connects");
    builder
}

#[test]
fn test_graph_validates_compose_connections() {
    // Hue connected, the others filled
    let builder = sine_and_compose(json!({"saturation": 1.0, "lightness": 0.5}));
    let plan = builder.build(false).unwrap_or_else(|e| panic!("{e}"));
    assert!(plan.nodes().contains("compose"));
}

#[test]
fn test_graph_fails_on_missing_connection() {
    // Saturation neither connected nor filled
    let builder = sine_and_compose(json!({"lightness": 0.5}));
    let error = builder.build(false).expect_err("refused");
    assert!(error.to_string().contains("saturation"), "{error}");
}

// --- ColorCorrection: device levels ----------------------------------------------------------

#[test]
fn test_in_a_graph_it_declares_k_x_3_device_levels() {
    let plan = built(
        "\ngraph {\n    node literal pic color:oklab [[0.6, 0.05, -0.08], [0.3, 0.0, 0.0]];\n    node ColorCorrection cc { gamma 1.0; connect pic; }\n    node ConsoleSink out { fps 10; connect cc; }\n}\n",
    );
    let spec = plan
        .nodes()
        .get("cc")
        .expect("cc")
        .outputs()
        .get("out")
        .expect("out")
        .clone();
    let ty = spec.produces.resolve().expect("a known type");
    assert!(std::ptr::eq(ty, &LEVELS), "{}", ty.class_name);
    assert_eq!(spec.components, Some(3));
    assert_eq!(plan.output_counts.get(&key("cc", "out")), Some(&2));
}

#[test]
fn test_a_one_column_waveform_is_refused_at_load() {
    refused(
        "\ngraph {\n    node Waveform wave { output_channels 3; fps 10; }\n    node ColorCorrection cc { connect wave; }\n    node ConsoleSink out { fps 10; connect cc; }\n}\n",
        r"Component mismatch: wave\.out emits 1 columns, but cc\.input",
    );
}

/// A Color node labels a plain matrix with its model, and a colour port reads one as sRGB:
/// device levels are neither, so the chain is refused when the config loads, never sent with
/// wrong colours.
#[test]
fn test_its_device_levels_are_refused_at_load_by_every_node_that_would_read_them_as_a_colour() {
    for reader in [
        "node Color c oklab { connect cc; }",
        "node Color c hsl { connect cc; }",
        "node Lift c { connect cc; }",
        "node LifxSink c { target \"192.0.2.9\"; connect cc; }",
    ] {
        let config = format!(
            "graph {{\n    node literal pic color:srgb [[0.8, 0.2, 0.1], [0.1, 0.5, 0.9]];\n    node ColorCorrection cc {{ gamma 1; connect pic; }}\n    {reader}\n    node ConsoleSink out {{ fps 10; connect c; }}\n}}\n"
        );
        refused(
            &config,
            r"cc\.out emits LevelsPayload, but c\.\w+ does not accept it",
        );
    }
}

#[test]
fn test_its_device_levels_feed_a_node_that_takes_any_matrix_and_a_plain_matrix_still_feeds_color() {
    let plan = built(
        "graph {\n    node literal pic color:srgb [[0.8, 0.2, 0.1]];\n    node literal m matrix [[0.8, 0.2, 0.1]];\n    node ColorCorrection cc { gamma 1; connect pic; }\n    node Math x { operation multiply; constant_b 1; connect cc a; }\n    node Color c oklab { connect m; }\n    node ConsoleSink out { fps 10; connect x; }\n    node ConsoleSink out2 { fps 10; connect c; }\n}\n",
    );
    let ty = plan.output_types[&key("c", "color")];
    assert_eq!(ty.class_name, "OklabColorPayload");
}

// --- Lift ------------------------------------------------------------------------------------

/// `TestSilentLevel`: a 1 x 1 source that never writes: a level connected but without a frame.
struct SilentLevel {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for SilentLevel {
    fn base(&self) -> &NodeBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut NodeBase {
        &mut self.base
    }
    fn inputs(&self) -> &PortSpecs<InputPortSpec> {
        &self.inputs
    }
    fn outputs(&self) -> &PortSpecs<OutputPortSpec> {
        &self.outputs
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn pull(&mut self, _tick: &TickContext, _io: &mut dyn PortIo) -> Result<(), NodeError> {
        Ok(())
    }
}

fn silent_level(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(Box::new(SilentLevel {
        base: NodeBase::new(&base),
        inputs: PortSpecs::empty(),
        outputs: PortSpecs::new([(
            "out",
            OutputPortSpec::new(&MATRIX)
                .count(CountSpec::Fixed(1))
                .components(1),
        )]),
    }))
}

fn silent_schema() -> ConfigValue {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string"},
            "metadata": {"type": "object", "additionalProperties": {"type": "string"}},
            "max_consecutive_errors": {"type": ["integer", "null"]},
        },
        "required": ["id"],
    })
}

register_node!(NodeType::new(
    "TestSilentLevel",
    NodeKind::Source,
    silent_level,
    silent_schema
));

#[tokio::test]
async fn test_in_a_graph_an_unfed_or_silent_level_is_1() {
    for (name, level, connect, want) in [
        ("unfed", "", "", 1.0_f32),
        (
            "silent",
            "node TestSilentLevel quiet { }",
            "connect quiet level;",
            1.0,
        ),
        (
            "fed",
            "node literal half matrix [[0.5]];",
            "connect half level;",
            0.5,
        ),
    ] {
        let config = format!(
            "graph {{\n    node literal dim color:srgb [[0.35, 0, 0], [0, 0, 0.4]]; {level}\n    node Lift lit {{ connect dim; {connect} }}\n    node ConsoleSink out {{ fps 10; connect lit; }}\n}}\n"
        );
        let mut runtime = inline_runtime(built(&config));
        let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
        ticker.tick(0.0).await.expect("in order");
        ticker.tick(0.1).await.expect("in order");
        let out = ticker.runtime.executor().latest[&key("lit", "out")].clone();
        ticker.finish().await;
        assert!(std::ptr::eq(out.payload().payload_type(), &RGB), "{name}");
        for row in data(&out).rows() {
            let peak = row.iter().copied().fold(f32::MIN, f32::max);
            assert!((peak - want).abs() <= 1e-5, "{name}: {peak}");
        }
    }
}

fn lift_graph(source: &str) -> String {
    format!(
        "graph {{\n    {source}\n    node Lift lit {{ connect src; }}\n    node ConsoleSink out {{ fps 1; connect lit; }}\n}}\n"
    )
}

#[test]
fn test_lift_refuses_another_model_or_a_plain_matrix_at_load() {
    for source in [
        "node literal src color:hsl [[0.5, 1, 0.5]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src okhsv { connect pic; }",
        "node literal src color:hsbk [[0.5, 1, 1, 0.5]];",
        "node literal src color:rgbw [[1, 0, 0, 0]];",
        "node literal src matrix [[1, 0, 0]];",
    ] {
        refused(&lift_graph(source), "does not accept");
    }
}

#[test]
fn test_lift_takes_oklab_linear_and_rec709_at_load() {
    for source in [
        "node literal src color:oklab [[0.5, 0.1, 0.0]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src linear { connect pic; }",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src rec709 { connect pic; }",
    ] {
        let plan = built(&lift_graph(source));
        assert!(node::<LiftNode>(&plan, "lit").is_some(), "{source}");
    }
}

// --- HueColor --------------------------------------------------------------------------------

#[test]
fn test_sums_of_another_width_are_a_components_load_error() {
    refused(
        "graph { node literal s matrix [[1, 1, 1, 1, 1, 1]]; node literal k matrix [[2, 0, 0]]; node HueColor c { connect s sums; connect k slots; } }",
        r"c\.sums takes rows of 7",
    );
}

// --- The built-in nodes, two of each class, loaded from config text and run ------------------

/// Unit tests of one node cannot see a class that shares state between its instances
/// (rasl-e7j) or a node that fails only when the runtime pulls it; this can (rasl-pd0.35).
const BUILTINS: &str = r#"
graph {
    node Waveform wave_a { shape sawtooth; frequency_hz 1; output_channels 4; }
    node Waveform wave_b { shape sine; frequency_hz 2; output_channels 6; }

    node SeededRandom random_a { seed 1; output_channels 4; }
    node SeededRandom random_b { seed 2; output_channels 6; output_type binary; density 0.5; }

    node literal red color:srgb [[1, 0, 0]];
    node literal gains matrix [[1.0, 0.9, 0.8]];

    node cron always;
    node cron never 0 0 31 2;

    node SineSource sine_a { output_channels 2; fps 100; }
    node SineSource sine_b { output_channels 3; fps 100; }

    node Compose hsl_a {
        ports { hue; saturation; lightness; }
        output_type color:okhsl;
        connect wave_a hue;
        fill saturation 1;
        fill lightness 0.5;
    }
    node Compose hsl_b {
        ports { hue; saturation; lightness; }
        output_type color:okhsl;
        connect wave_b hue;
        connect random_b saturation;
        fill lightness 0.5;
    }

    node Color rgb_a rgb { connect hsl_a; }
    node Color rgb_b rgb { connect hsl_b; }

    node TwinkleEffect twinkle_a { mode brightness; connect rgb_a; }
    node TwinkleEffect twinkle_b { mode whiteness; connect rgb_b; }

    node ColorCorrection corrected_a { gamma 1.0; connect twinkle_a; }
    node ColorCorrection corrected_b { brightness 0.5; connect rgb_b; }

    node ConsoleSink sink_a { fps 50; connect corrected_a; }
    node ConsoleSink sink_b { fps 50; connect corrected_b; }
    node ConsoleSink sink_twinkle { fps 50; connect twinkle_b; }
    node ConsoleSink sink_random { fps 50; connect random_a; }
    node ConsoleSink sink_red { fps 50; connect red; }
    node ConsoleSink sink_gains { fps 50; connect gains; }
    node ConsoleSink sink_always { fps 50; connect always; }
    node ConsoleSink sink_never { fps 50; connect never; }
    node ConsoleSink sink_sine_a { fps 50; connect sine_a; }
    node ConsoleSink sink_sine_b { fps 50; connect sine_b; }
}
"#;

/// What a quarter of a second of [`BUILTINS`] did, run in real time (inline, so an observer
/// sees each input): each node's stats, the node ids, and what each node last delivered where
/// its first consumer reads it.
struct Ran {
    failed: Vec<(String, String)>,
    pulled: BTreeSet<String>,
    nodes: BTreeSet<String>,
    last: std::collections::BTreeMap<String, Array2<f32>>,
}

async fn ran() -> Ran {
    let plan = built(BUILTINS);
    let consumers: Vec<(String, (String, String))> = plan
        .nodes()
        .ids()
        .filter_map(|id| {
            plan.edges().find(|e| *e.source == **id).map(|e| {
                (
                    id.to_string(),
                    (e.target.to_string(), e.target_port.to_string()),
                )
            })
        })
        .collect();
    let nodes: BTreeSet<String> = plan.nodes().ids().map(ToString::to_string).collect();
    let mut runtime = inline_runtime(plan);
    let seen = record(&mut runtime);
    runtime.stop_after(0.25);
    runtime.run().await.unwrap_or_else(|e| panic!("{e}"));
    runtime.executor_mut().observer = None;
    let stats = runtime.monitor().get_all_stats();
    let failed = stats
        .iter()
        .filter(|(_, s)| s.failure_count > 0)
        .map(|(id, s)| (id.to_string(), s.last_error.clone().unwrap_or_default()))
        .collect();
    let pulled = stats
        .iter()
        .filter(|(_, s)| s.success_count > 0)
        .map(|(id, _)| id.to_string())
        .collect();
    let seen = seen.lock().expect("seen");
    let last = consumers
        .into_iter()
        .filter_map(|(id, port)| seen.inputs.get(&port).map(|f| (id, data(f))))
        .collect();
    Ran {
        failed,
        pulled,
        nodes,
        last,
    }
}

impl Ran {
    fn last(&self, id: &str) -> &Array2<f32> {
        self.last
            .get(id)
            .unwrap_or_else(|| panic!("{id} delivered nothing to its consumer"))
    }
}

#[tokio::test]
async fn test_every_node_was_pulled_and_none_failed() {
    let ran = ran().await;
    assert_eq!(ran.failed, Vec::<(String, String)>::new());
    // SineSource writes on its own timer
    let mut want = ran.nodes.clone();
    want.remove("sine_a");
    want.remove("sine_b");
    let missing: Vec<&String> = want.difference(&ran.pulled).collect();
    assert!(missing.is_empty(), "never pulled: {missing:?}");
}

#[tokio::test]
async fn test_each_instance_writes_its_own_shape() {
    // Two instances of one class have different sizes here: shared state would show
    let ran = ran().await;
    for (id, shape) in [
        ("wave_a", (4, 1)),
        ("wave_b", (6, 1)),
        ("random_a", (4, 1)),
        ("random_b", (6, 1)),
        ("red", (1, 3)),
        ("gains", (1, 3)),
        ("always", (1, 1)),
        ("never", (1, 1)),
        ("sine_a", (2, 1)),
        ("sine_b", (3, 1)),
        ("hsl_a", (4, 3)),
        ("hsl_b", (6, 3)),
        ("rgb_a", (4, 3)),
        ("rgb_b", (6, 3)),
        ("twinkle_a", (4, 3)),
        ("twinkle_b", (6, 3)),
        ("corrected_a", (4, 3)),
        ("corrected_b", (6, 3)),
    ] {
        let data = ran.last(id);
        assert_eq!(data.dim(), shape, "{id}");
        assert!(data.iter().all(|v| v.is_finite()), "{id}");
    }
}

#[tokio::test]
async fn test_the_values_are_the_configured_ones() {
    let ran = ran().await;
    assert_eq!(ran.last("red").as_slice(), Some(&[1.0, 0.0, 0.0][..]));
    for (got, want) in ran.last("gains").iter().zip([1.0, 0.9, 0.8]) {
        assert!((got - want).abs() <= 1e-6);
    }
    assert_ne!(ran.last("always")[[0, 0]], 0.0);
    assert_eq!(ran.last("never")[[0, 0]], 0.0); // 31 February
    assert!(ran.last("random_b").iter().all(|&v| v == 0.0 || v == 1.0));
    assert_ne!(
        ran.last("random_a").as_slice().map(|s| s[..4].to_vec()),
        ran.last("random_b").as_slice().map(|s| s[..4].to_vec())
    );
    for id in ["rgb_a", "rgb_b", "corrected_a", "corrected_b", "twinkle_a"] {
        assert!(
            ran.last(id).iter().all(|&v| (0.0..=1.0).contains(&v)),
            "{id}"
        );
    }
}
