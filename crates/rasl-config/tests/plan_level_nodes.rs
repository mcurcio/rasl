//! Node tests at the plan level: a config's plan, its output types and its load-time refusals,
//! and a few runs. Ports of the plan-level tests of `tests/nodes/test_allocate_node.py`,
//! `test_crossfade_node.py`, `test_math_node.py`, `test_pad_rows_node.py`,
//! `test_reshape_node.py`, `test_same_as_hue_table.py`, `test_slot_picker_node.py`,
//! `test_slot_sum_node.py`, `test_threshold_node.py` and `tests/graph/test_graph_input.py`
//! (once deferred to rasl-app, bead rasl-x8m); the node-level tests of those files are in
//! rasl-nodes and rasl-graph.

use std::any::Any;
use std::collections::BTreeSet;

use ndarray::Array2;
use rasl_color::hue_table::{new_hue_table, Col, COLUMNS, ROWS};
use rasl_color::{HSL, OKLAB, RGB};
use rasl_config::{parse_config, ConfigError, ConfigValue};
use rasl_graph::testing::{pull, TestIo};
use rasl_graph::{
    get_node_type, parse_node_config, register_node, ConnectProblem, CountSpec, ExecutionPlan,
    GraphInputNode, InputPortSpec, Node, NodeBase, NodeConfigError, NodeError, NodeKind, NodeType,
    OutputPortSpec, PlanView, PortIo, PortSpecs, TickContext, TypeRef,
};
use rasl_runtime::Ticker;
use rasl_signal::{Frame, MatrixPayload, PayloadType, MATRIX};
use serde_json::json;

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;
use rasl_nodes as _;

mod pictures;
use pictures::*;

// --- Shared ----------------------------------------------------------------------------------

fn graph(lines: &[&str]) -> String {
    let lines: Vec<String> = lines.iter().map(|l| format!("    {l}")).collect();
    format!("graph {{\n{}\n}}\n", lines.join("\n"))
}

#[track_caller]
fn built(config: &str) -> ExecutionPlan {
    parse_config(config).unwrap_or_else(|e| panic!("{e}\n{config}"))
}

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

fn is(ty: &'static PayloadType, want: &'static PayloadType) -> bool {
    std::ptr::eq(ty, want)
}

fn setting<'p>(plan: &'p ExecutionPlan, node: &str, key: &str) -> &'p ConfigValue {
    plan.node_config(node)
        .and_then(|c| c.get(key))
        .unwrap_or_else(|| panic!("{node} has no setting {key}"))
}

fn no_settings() -> ConfigValue {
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

/// A test node with the given ports that does nothing when pulled.
struct Idle {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for Idle {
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

fn idle(
    config: &ConfigValue,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(Box::new(Idle {
        base: NodeBase::new(&base),
        inputs,
        outputs,
    }))
}

/// `TestMathRgbOrOklabSink`: its input takes sRGB or OKLab colours (rgb|oklab); it does
/// nothing.
fn rgb_or_oklab_sink(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let mut input = InputPortSpec::new(&RGB);
    input.accepts.push(TypeRef::from(&OKLAB));
    idle(
        config,
        PortSpecs::new([("input", input)]),
        PortSpecs::empty(),
    )
}

register_node!(NodeType::new(
    "TestMathRgbOrOklabSink",
    NodeKind::Sink,
    rgb_or_oklab_sink,
    no_settings
));

/// `TestReshapeRgbIn`: its input takes sRGB rows.
fn rgb_in(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    idle(
        config,
        PortSpecs::new([("input", InputPortSpec::new(&RGB))]),
        PortSpecs::empty(),
    )
}

register_node!(NodeType::new(
    "TestReshapeRgbIn",
    NodeKind::Sink,
    rgb_in,
    no_settings
));

/// `TestFixedRowsSource`: declares an output of `rows` (none: unknown) rows of `columns`;
/// never writes.
fn fixed_rows(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (_, own) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    let columns = own
        .get("columns")
        .and_then(ConfigValue::as_u64)
        .unwrap_or(1);
    let mut spec = OutputPortSpec::new(&MATRIX).components(usize::try_from(columns).expect("fits"));
    if let Some(rows) = own.get("rows").and_then(ConfigValue::as_u64) {
        spec = spec.count(CountSpec::Fixed(usize::try_from(rows).expect("fits")));
    }
    idle(config, PortSpecs::empty(), PortSpecs::new([("out", spec)]))
}

fn fixed_rows_schema() -> ConfigValue {
    let mut schema = no_settings();
    schema["properties"]["rows"] = json!({"type": ["integer", "null"], "minimum": 1});
    schema["properties"]["columns"] = json!({"type": "integer", "minimum": 1});
    schema
}

register_node!(NodeType::new(
    "TestFixedRowsSource",
    NodeKind::Source,
    fixed_rows,
    fixed_rows_schema
));

/// `config` ticked twice (at 0 and 0.1 s) on the inline runtime: the runtime.
async fn ticked(config: &str) -> rasl_runtime::Runtime {
    let mut runtime = inline_runtime(built(config));
    let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
    ticker.tick(0.0).await.expect("in order");
    ticker.tick(0.1).await.expect("in order");
    ticker.finish().await;
    runtime
}

fn latest(runtime: &rasl_runtime::Runtime, node: &str, port: &str) -> Frame {
    runtime
        .executor()
        .latest
        .get(&key(node, port))
        .unwrap_or_else(|| panic!("{node}.{port} wrote nothing"))
        .clone()
}

// --- Allocate --------------------------------------------------------------------------------

#[test]
fn test_the_docstring_example_config_builds() {
    let plan = built(
        "\ngraph {\n    node literal tints color:srgb [[1, 0.1, 0.1], [0.1, 0.1, 1], [0, 0, 0]];\n    node literal weights matrix [[3], [1], [1]];\n    node Allocate lights {\n        count 530;\n        seed 7;\n        connect tints colors;\n        connect weights shares;\n    }\n}\n",
    );
    assert_eq!(plan.node_type("lights"), Some("AllocateNode"));
    assert_eq!(setting(&plan, "lights", "count").as_i64(), Some(530));
    assert_eq!(setting(&plan, "lights", "seed").as_i64(), Some(7));
    assert!(plan
        .nodes()
        .get("lights")
        .is_some_and(|n| n
            .as_any()
            .is::<rasl_nodes::effects::allocate::AllocateNode>()));
}

// --- Crossfade -------------------------------------------------------------------------------

#[tokio::test]
async fn test_in_a_graph_the_built_output_type_is_the_type_it_writes() {
    for (model, expected) in [
        ("hsl", &HSL),
        ("oklab", &OKLAB),
        ("rgb", &RGB),
        ("plain", &RGB),
    ] {
        let a = if model == "plain" {
            "node literal a matrix [[1, 0.5, 0], [0.2, 0.2, 0.9]];".to_string()
        } else {
            format!("node Color a {model} {{ connect warm; }}")
        };
        let b = if model == "plain" { "oklab" } else { model };
        let config = format!(
            "\ngraph {{\n    node literal warm color:srgb [[1, 0.5, 0], [0.2, 0.2, 0.9]];\n    node literal cool color:srgb [[0, 0.5, 1], [0.9, 0.1, 0.1]];\n    {a}\n    node Color b {b} {{ connect cool; }}\n    node literal sel matrix [[1]];\n    node Crossfade fade {{ seconds 1; connect a input0; connect b input1; connect sel selector; }}\n    node ConsoleSink out {{ fps 10; connect fade; }}\n}}\n"
        );
        let plan_type = built(&config).output_types[&key("fade", "out")];
        assert!(
            is(plan_type, expected),
            "{model}: built {}",
            plan_type.class_name
        );
        let runtime = ticked(&config).await;
        let written = latest(&runtime, "fade", "out").payload().payload_type();
        assert!(
            is(written, expected),
            "{model}: wrote {}",
            written.class_name
        );
    }
}

/// Both twinkles are in brightness mode, so the crossfade is sRGB and goes to the sinks as it
/// is.
#[test]
fn test_family_room_feeds_the_srgb_crossfade_to_its_sinks_with_no_color_node() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/family_room.conf");
    let plan = rasl_config::load_config(&path).unwrap_or_else(|e| panic!("{e}"));
    assert!(is(plan.output_types[&key("minute_crossfade", "out")], &RGB));
    let targets: BTreeSet<String> = plan
        .edges()
        .filter(|e| &*e.source == "minute_crossfade")
        .map(|e| e.target.to_string())
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from(["console".to_string(), "leds".to_string()])
    );
}

// --- Math keeps colours ----------------------------------------------------------------------

const LAB: &str = "node literal lab color:oklab [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]];";
const ONE: &str = "node literal one matrix [[1]];";

fn math_node(operation: &str, a: &str, b: &str) -> String {
    format!("node Math m {{ operation {operation}; connect {a} a; connect {b} b; }}")
}

/// The graph of `lines` and a sink on Math `m`, ticked twice: the runtime, Math's last
/// frame, and its built type.
async fn run_graph(lines: &[&str]) -> (rasl_runtime::Runtime, Frame, &'static PayloadType) {
    let mut all = lines.to_vec();
    all.push("node ConsoleSink out { fps 10; connect m; }");
    let config = graph(&all);
    let built_type = built(&config).output_types[&key("m", "out")];
    let runtime = ticked(&config).await;
    let out = latest(&runtime, "m", "out");
    (runtime, out, built_type)
}

#[tokio::test]
async fn test_a_plain_literal_a_with_an_hsl_b_is_hsl() {
    let (_, out, built_type) = run_graph(&[
        "node literal hsl color:hsl [[0.2, 0.5, 0.4]];",
        "node literal half matrix [[0.5]];",
        &math_node("multiply", "half", "hsl"),
    ])
    .await;
    assert!(is(out.payload().payload_type(), &HSL));
    assert!(is(built_type, &HSL));
}

#[tokio::test]
async fn test_a_bool_a_with_an_hsl_b_is_hsl_and_the_colours_are_not_binarised() {
    let (runtime, out, built_type) = run_graph(&[
        "node literal hsl color:hsl [[0.3, 0.6, 0.4]];",
        "node literal v matrix [[0.2]];",
        "node Threshold th { level 0.5; connect v; }",
        &math_node("multiply", "th", "hsl"),
    ])
    .await;
    let flag = data(&latest(&runtime, "th", "below"));
    // 0.2 is below 0.5
    assert_eq!(flag.dim(), (1, 1));
    assert_eq!(flag[[0, 0]], 1.0);
    assert!(is(out.payload().payload_type(), &HSL));
    let got = data(&out);
    for (g, w) in got.iter().zip([0.3_f32, 0.6, 0.4]) {
        assert!((g - w * flag[[0, 0]]).abs() <= 1e-6, "{got}");
    }
    assert!(is(built_type, &HSL));
}

/// Math's output feeds Smooth, whose output feeds one of Math's operands: that operand's type
/// follows Math's own, so it is passed over as an operand with no source is, and the seed's
/// type is carried, whichever node is built first and whichever operand the cycle enters (add
/// is commutative).
#[tokio::test]
async fn test_an_operand_that_closes_a_cycle_is_passed_over_whichever_port_it_enters() {
    for (seed, carried) in [
        ("matrix [[0.5, 0.5, 0.5]]", &MATRIX),
        ("color:oklab [[0.5, 0.05, 0.02]]", &OKLAB),
    ] {
        for cycle_port in ["a", "b"] {
            for math_first in [false, true] {
                let seed_port = if cycle_port == "a" { "b" } else { "a" };
                let smooth = "node Smooth s { connect m input; }".to_string();
                let math = format!(
                    "node Math m {{ operation add; connect s {cycle_port}; connect seed {seed_port}; }}"
                );
                let seed_line = format!("node literal seed {seed};");
                let order = if math_first {
                    [seed_line.as_str(), math.as_str(), smooth.as_str()]
                } else {
                    [seed_line.as_str(), smooth.as_str(), math.as_str()]
                };
                let mut lines = order.to_vec();
                lines.push("node ConsoleSink out { fps 10; connect m; }");
                let config = graph(&lines);
                let plan = built(&config);
                let case = format!("{seed}, cycle into {cycle_port}, math first {math_first}");
                assert!(plan.cycle_warning.is_some(), "{case}: no cycle warning");
                let (_, out, built_type) = run_graph(&order).await;
                assert!(
                    is(out.payload().payload_type(), carried),
                    "{case}: wrote {}",
                    out.payload().payload_type().class_name
                );
                assert!(
                    is(built_type, carried),
                    "{case}: built {}",
                    built_type.class_name
                );
            }
        }
    }
}

// --- Math at colour ports --------------------------------------------------------------------

#[test]
fn test_oklab_with_a_one_by_one_loads_into_an_rgb_or_oklab_port() {
    let plan = built(&graph(&[
        LAB,
        ONE,
        &math_node("multiply", "lab", "one"),
        "node TestMathRgbOrOklabSink t { connect m; }",
    ]));
    assert!(is(plan.output_types[&key("m", "out")], &OKLAB));
}

#[test]
fn test_a_bool_a_with_an_hsl_b_is_refused_at_an_rgb_or_oklab_port() {
    refused(
        &graph(&[
            "node literal hsl color:hsl [[0.3, 0.6, 0.4]];",
            "node literal v matrix [[0.2]];",
            "node Threshold th { level 0.5; connect v; }",
            &math_node("multiply", "th", "hsl"),
            "node TestMathRgbOrOklabSink t { connect m; }",
        ]),
        "does not accept",
    );
}

#[test]
fn test_an_oklab_a_with_a_plain_four_wide_b_is_refused_naming_both_widths() {
    refused(
        &graph(&[
            LAB,
            "node literal four matrix [[1, 2, 3, 4]];",
            &math_node("multiply", "lab", "four"),
        ]),
        r"m\.out carries OklabColorPayload \(3 wide\).*4 wide",
    );
}

// --- PadRows ---------------------------------------------------------------------------------

#[test]
fn test_the_output_keeps_the_inputs_type_when_the_plan_is_built() {
    // The colour passes on (same_as), as the literal's own model: a hue-table port refuses it
    // by name
    refused(
        "graph { node literal c color:oklab [[0.5, 0.1, 0]]; node PadRows pad { rows 361; connect c; } node HueStats stats { connect pad; } }",
        r"pad\.out passes on OklabColorPayload",
    );
}

// --- Reshape at load -------------------------------------------------------------------------

#[test]
fn test_512_channels_into_reshape_3_is_a_located_multiple_error() {
    let config = graph(&[
        "node TestFixedRowsSource dmx { rows 512; }",
        "node Reshape rgb {",
        "    components 3;",
        "    connect dmx;",
        "}",
    ]);
    let error = refused(&config, r"Node 'rgb': .*512 values");
    assert_eq!(error.code(), Some("rasl/connect"), "{}", error.formatted());
    assert_eq!(error.line, 5);
    let connection = error.connection.as_ref().expect("a connection");
    assert_eq!(connection.problem, ConnectProblem::Multiple);
    assert_eq!(
        (connection.supplied, connection.takes),
        (Some(512), Some(3))
    );
}

#[test]
fn test_510_channels_load() {
    built(&graph(&[
        "node TestFixedRowsSource dmx { rows 510; }",
        "node Reshape rgb { components 3; connect dmx; }",
    ]));
}

#[test]
fn test_fan_in_of_432_and_24_loads() {
    built(&graph(&[
        "node TestFixedRowsSource a { rows 432; }",
        "node TestFixedRowsSource b { rows 24; }",
        "node Reshape rgb {",
        "    components 3;",
        "    connect a input[0~432];",
        "    connect b input[432~456];",
        "}",
    ]));
}

#[test]
fn test_a_source_with_no_count_is_a_located_error() {
    // Element counts are fixed when the plan is built (rasl-00l)
    let error = refused(
        &graph(&[
            "node TestFixedRowsSource dmx;",
            "node Reshape rgb { components 3; connect dmx; }",
        ]),
        r"Element count unknown: dmx\.out has no element count",
    );
    assert_eq!(error.line, 3);
}

#[test]
fn test_a_reshape_to_one_column_into_a_k_x_3_colour_port_is_refused_at_load() {
    refused(
        "graph {\n    node literal src color:oklab [[0.5, -0.1, 0.2], [0.7, 0.1, -0.05]];\n    node Reshape r { components 1; connect src; }\n    node TestReshapeRgbIn t { connect r; }\n}\n",
        "Component mismatch",
    );
}

// --- Comparator -------------------------------------------------------------------------------

/// The example in docs/nodes.md loads, read from the page itself.
#[test]
fn the_comparator_docs_example_loads() {
    let docs = include_str!("../../../docs/nodes.md");
    let section = docs.split("### Comparator\n").nth(1).expect("the section");
    let example = section
        .split("```nginx\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("its example");
    let plan = built(example);
    assert!(plan.nodes().ids().any(|id| &*id.to_string() == "pattern"));
}

#[test]
fn a_comparator_reference_of_another_shape_is_refused_at_load() {
    let config = |reference: &str| {
        graph(&[
            "node literal picture matrix [[0, 0, 0], [1, 1, 1]];",
            &format!("node literal known matrix {reference};"),
            "node Comparator c {",
            "    connect picture input;",
            "    connect known reference;",
            "}",
        ])
    };
    built(&config("[[0, 0, 0], [1, 1, 1]]"));
    let rows = refused(&config("[[0, 0, 0]]"), "got 1 rows for the input's 2");
    assert_eq!(rows.line, 6);
    refused(&config("[[0], [1]]"), "got 1 columns for the input's 3");
}

// --- A same-as hue table in a plan -----------------------------------------------------------

/// A valid hue table: every cell in `row`.
fn table(row: usize) -> MatrixPayload {
    let mut data = Array2::<f32>::zeros((ROWS, COLUMNS));
    data[[row, Col::N as usize]] = 1.0;
    data[[row, Col::Peak as usize]] = 0.5;
    data[[row, Col::L as usize]] = 0.5;
    new_hue_table(data).expect("a valid table")
}

/// One follow rate per value of a table: values in even rows follow at once, the rest barely.
fn rates() -> MatrixPayload {
    let mut rates = Array2::<f32>::zeros((ROWS, COLUMNS));
    for (i, mut row) in rates.rows_mut().into_iter().enumerate() {
        if i % 2 == 0 {
            row.fill(1000.0);
        }
    }
    MatrixPayload::new(
        rates
            .into_shape_with_order((ROWS * COLUMNS, 1))
            .expect("same size"),
    )
}

#[test]
fn test_in_a_plan_hue_distance_refuses_the_smooth_output_naming_both_ends() {
    let plan = built(
        "\ngraph {\n    node literal pic color:srgb [[1, 0, 0]];\n    node HueHistogram hist { connect pic; }\n    node Smooth calm { smooth_period 10s; connect hist input; }\n    node HueDistance distance { connect calm a; connect hist b; }\n}\n",
    );
    assert_eq!(plan.node_type("calm"), Some("SmoothNode"));
    // Calm, pulled on two tables with per-value rates, writes a table that is no valid hue
    // table
    let settings = plan.node_config("calm").expect("calm's settings").clone();
    let mut smooth = (get_node_type("Smooth").expect("registered").build)(&settings)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut io = TestIo::for_node(smooth.as_ref());
    for (n, t) in [table(1), table(2)].into_iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let at = n as f64;
        io.set("input", Frame::new("t", at, t));
        io.set("rate", Frame::new("x", at, rates()));
        let tick = TickContext::new(n as u64, at * 0.1, if n == 0 { 0.0 } else { 0.1 }, at * 0.1);
        pull(smooth.as_mut(), &tick, &mut io).unwrap_or_else(|e| panic!("{e}"));
    }
    let out = io.last("output").expect("an output").clone();
    let mut program = plan.input_programs[&key("distance", "a")].clone();
    let resolve = |node: &str, port: &str, _back: bool| {
        (node == "calm" && port == "output").then(|| out.clone())
    };
    let error = program.populate(&resolve).expect_err("refused");
    let message = error.to_string();
    assert!(
        regex::Regex::new(r"calm\.output into distance\.a")
            .expect("a pattern")
            .is_match(&message),
        "{message}"
    );
    assert_eq!(
        (error.target.node.as_str(), error.target.port.as_deref()),
        ("distance", Some("a"))
    );
    assert_eq!(
        (error.source.node.as_str(), error.source.port.as_deref()),
        ("calm", Some("output"))
    );
}

// --- SlotPicker and SlotSum at load ----------------------------------------------------------

#[test]
fn test_a_part_of_more_than_one_row_does_not_load() {
    let config = "graph {\n    node literal a matrix [[0.5], [0.2], [0.3]];\n    node literal p matrix [[0.5], [0.5]];\n    node SlotPicker pick { count 1; width 0.3; connect a cover; connect a score; connect p part; }\n    node ConsoleSink show { fps 1; connect pick; }\n}\n";
    refused(config, "part");
    let plan = built(&config.replace("[[0.5], [0.5]]", "[[0.5]]"));
    assert_eq!(plan.input_counts.get(&key("pick", "part")), Some(&1));
}

#[test]
fn test_a_config_whose_cover_and_score_differ_in_rows_does_not_load() {
    let config = "graph {\n    node literal a matrix [[0.5], [0.2], [0.3]];\n    node literal b matrix [[0.5], [0.2], [0.3], [0.1]];\n    node SlotPicker pick { count 1; width 0.3; connect a cover; connect b score; }\n    node ConsoleSink show { fps 1; connect pick; }\n}\n";
    refused(config, "score");
    let plan = built(&config.replace("connect b score", "connect a score"));
    assert_eq!(plan.input_counts.get(&key("show", "dmx")), Some(&1));
}

#[test]
fn test_the_docs_slot_picker_example_builds_on_a_linear_table() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/nodes.md");
    let docs = std::fs::read_to_string(path).expect("docs/nodes.md");
    let example = docs
        .split_once("### SlotPicker")
        .expect("the section")
        .1
        .split_once("```nginx")
        .expect("an example")
        .1
        .split_once("```")
        .expect("closed")
        .0;
    let plan = built(&format!(
        "graph {{\n{example}    node ConsoleSink show {{ fps 1; connect bright; }}\n}}\n"
    ));
    assert_eq!(plan.node_type("bright"), Some("SlotPickerNode"));
    let circular = plan
        .node_config("bright")
        .and_then(|c| c.get("circular"))
        .and_then(ConfigValue::as_bool)
        .unwrap_or(true);
    assert!(!circular);
}

#[test]
fn test_slots_of_another_width_are_refused_when_the_config_loads() {
    // The port takes rows of 3: a flat 3 x 1 matrix is not regrouped into one slot (that is
    // Reshape's job)
    let table = "node literal t matrix [[1], [2], [3]];";
    for literal in ["[[1], [0.08], [0.11]]", "[[1, 0.08, 0.11, 5]]"] {
        refused(
            &format!("graph {{ {table} node literal s matrix {literal}; node SlotSum sums {{ connect t table; connect s slots; }} }}"),
            r"sums\.slots takes rows of 3",
        );
    }
    built(&format!(
        "graph {{ {table} node literal s matrix [[1, 0.08, 0.11]]; node SlotSum sums {{ connect t table; connect s slots; }} }}"
    ));
}

// --- Threshold -------------------------------------------------------------------------------

#[test]
fn test_a_threshold_drives_a_crossfade_selector() {
    let plan = built(
        "\ngraph {\n    node SacnUniverse capture { universe 1; channels 30; }\n    node Reshape pixels { components 3; connect capture; }\n    node Color picture rgb { connect pixels; }\n    node literal white color:srgb [[1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1], [1, 1, 1]];\n    node TwinkleEffect twinkle { mode whiteness; connect white; }\n    node Threshold tv_off { level 0.05; below_for 30s; above_for 2s; connect pixels; }\n    node Crossfade look {\n        seconds 2;\n        connect picture input0;\n        connect twinkle input1;\n        connect tv_off selector;\n    }\n    node ConsoleSink sink { fps 1; connect look; }\n}\n",
    );
    assert_eq!(plan.node_type("tv_off"), Some("ThresholdNode"));
    let seconds = |key: &str| {
        let value = setting(&plan, "tv_off", key);
        value.as_f64().or_else(|| {
            value
                .as_str()
                .and_then(|s| s.strip_suffix('s'))
                .and_then(|s| s.parse().ok())
        })
    };
    assert_eq!(seconds("level"), Some(0.05));
    assert_eq!(seconds("below_for"), Some(30.0));
    assert_eq!(seconds("above_for"), Some(2.0));
    let from: Vec<(String, String)> = plan
        .edges()
        .filter(|e| &*e.source == "tv_off")
        .map(|e| (e.target.to_string(), e.target_port.to_string()))
        .collect();
    assert_eq!(from, [("look".to_string(), "selector".to_string())]);
}

// --- A graph type's input node ---------------------------------------------------------------

const GRAPH_INPUT: &str = r"
graph Pass {
    input level;
    node Math scale { operation multiply; constant_b 0.5; connect level a; }
    output out scale;
}
graph {
    node literal source matrix [[0.2], [0.4], [0.6], [0.8]];
    node Pass half { connect source[1~3] level; }
    node ConsoleSink sink { fps 50; connect half; }
}
";

#[tokio::test]
async fn test_it_passes_on_the_rows_its_outside_connect_fills() {
    let plan = built(GRAPH_INPUT);
    assert!(plan
        .nodes()
        .get("half/level")
        .is_some_and(|n| n.as_any().is::<GraphInputNode>()));
    let mut runtime = inline_runtime(plan);
    let seen = record(&mut runtime);
    runtime.stop_after(0.2);
    runtime.run().await.unwrap_or_else(|e| panic!("{e}"));
    runtime.executor_mut().observer = None;
    let failed: Vec<(String, Option<String>)> = runtime
        .monitor()
        .get_all_stats()
        .iter()
        .filter(|(_, s)| s.failure_count > 0)
        .map(|(id, s)| (id.to_string(), s.last_error.clone()))
        .collect();
    assert!(failed.is_empty(), "{failed:?}");
    let seen = seen.lock().expect("seen");
    let input = |node: &str, port: &str| {
        data(
            seen.inputs
                .get(&(node.to_string(), port.to_string()))
                .unwrap_or_else(|| panic!("{node}.{port} was never filled")),
        )
    };
    let level = input("half/scale", "a");
    assert_eq!(level.dim(), (2, 1));
    assert!((level[[0, 0]] - 0.4).abs() <= 1e-6 && (level[[1, 0]] - 0.6).abs() <= 1e-6);
    let scaled = input("sink", "dmx");
    assert_eq!(scaled.dim(), (2, 1));
    assert!((scaled[[0, 0]] - 0.2).abs() <= 1e-6 && (scaled[[1, 0]] - 0.3).abs() <= 1e-6);
}

// --- Reshape: the multiple hint ----------------------------------------------------------------

/// Python's `tests/devices/sacn/test_universe.py` test: 5 rows x 2 columns into Reshape 3:
/// 3 rows (6 values) fit, not 4 (8 values).
#[test]
fn test_the_multiple_hint_suggests_rows_that_really_fit() {
    let error = parse_config(
        "graph {\n    node TestFixedRowsSource src { rows 5; columns 2; }\n    node Reshape r { components 3; connect src.out; }\n}\n",
    )
    .expect_err("refused");
    assert!(
        error.to_string().contains("connect src.out[0~3]"),
        "{error}"
    );
}
