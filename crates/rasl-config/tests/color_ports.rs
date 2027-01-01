//! Color ports take a plain k x 3 matrix as sRGB, and frames merged from colors keep their
//! model. A port of `tests/nodes/test_color_ports.py`.
//!
//! Owner, 2026-12-05: "Parent types may be implicitly coerced into a more specific type that
//! inherits from it": a plain matrix feeds every "any color" port, 3 columns wide (errata
//! E6). A frame a port builds from several sources keeps the sources' model, at any port, and
//! colors of different models cannot share a color port (errata E7). A port may take a few
//! models (owner, 2026-12-08: "an input type can enumerate multiple types"): a color of one of
//! them feeds it, any other is refused when the graph is built. Each test builds a config with
//! [`parse_config`] and ticks it on the inline runtime; what a node's input was filled with is
//! read through an executor observer.

use std::any::Any;

use ndarray::Array2;
use rasl_color::{convert, Model, COLOR, HSBK, HSL, OKLAB, RGB};
use rasl_config::{parse_config, ConfigError, ConfigValue};
use rasl_graph::{
    parse_node_config, register_node, InputPortSpec, Node, NodeBase, NodeConfigError, NodeError,
    NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, TypeRef,
};
use rasl_runtime::{Runtime, Ticker};
use rasl_signal::{Frame, PayloadType, MATRIX};
use serde_json::json;

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;
use rasl_nodes as _;

mod pictures;
use pictures::*;

// --- Test node types -------------------------------------------------------------------------

/// A node that passes its `input` frame on to `out` as it came.
struct PassOn {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
}

impl Node for PassOn {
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
    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if let Some(frame) = io.read("input")?.cloned() {
            io.write("out", frame)?;
        }
        Ok(())
    }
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

/// `TestRgbOrOklab`: its input takes sRGB or OKLab colours (rgb|oklab) and passes them on as
/// they came.
fn rgb_or_oklab(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    let mut input = InputPortSpec::new(&RGB);
    input.accepts.push(TypeRef::from(&OKLAB));
    Ok(Box::new(PassOn {
        base: NodeBase::new(&base),
        inputs: PortSpecs::new([("input", input)]),
        outputs: PortSpecs::new([("out", OutputPortSpec::new(&COLOR).same_as(&["input"]))]),
    }))
}

register_node!(NodeType::new(
    "TestRgbOrOklab",
    NodeKind::Transform,
    rgb_or_oklab,
    no_settings
));

/// `TestAnyColor`: its output is the generic colour type; it passes on a colour of any model,
/// as it came.
fn any_color(config: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
    let (base, _) = parse_node_config::<serde_json::Map<String, ConfigValue>>(config)?;
    Ok(Box::new(PassOn {
        base: NodeBase::new(&base),
        inputs: PortSpecs::new([("input", InputPortSpec::new(&COLOR))]),
        outputs: PortSpecs::new([(
            "out",
            OutputPortSpec::new(&COLOR).count(rasl_graph::CountSpec::Fixed(1)),
        )]),
    }))
}

register_node!(NodeType::new(
    "TestAnyColor",
    NodeKind::Transform,
    any_color,
    no_settings
));

// --- Configs ---------------------------------------------------------------------------------

const MATRIX_LITERAL: &str = "node literal m matrix [[1, 0, 0], [0, 0, 1]];";
const SELECT: &str = "node literal sel matrix [[0]];";

fn sink(source: &str) -> String {
    format!("node ConsoleSink out {{ fps 10; connect {source}; }}")
}

fn graph(nodes: &[&str]) -> String {
    let lines: Vec<String> = nodes.iter().map(|n| format!("    {n}")).collect();
    format!("graph {{\n{}\n}}\n", lines.join("\n"))
}

fn hsl(id: &str, h: f64, s: f64, l: f64) -> String {
    format!(
        "node Compose {id} {{ ports {{ h; s; l; }} output_type color:hsl; output_channels 1; fill h {h}; fill s {s}; fill l {l}; }}"
    )
}

/// The runtime of `config` after two ticks, and what its inputs were filled with.
async fn ticked(config: &str) -> (Runtime, Seen) {
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}\n{config}"));
    let mut runtime = inline_runtime(plan);
    let seen = record(&mut runtime);
    let mut ticker = Ticker::start(&mut runtime).await.expect("starts");
    ticker.tick(0.0).await.expect("in order");
    ticker.tick(0.1).await.expect("in order");
    ticker.finish().await;
    runtime.executor_mut().observer = None;
    let seen = std::mem::take(&mut *seen.lock().expect("seen"));
    (runtime, seen)
}

fn input<'s>(seen: &'s Seen, node: &str, port: &str) -> &'s Frame {
    seen.inputs
        .get(&(node.to_string(), port.to_string()))
        .unwrap_or_else(|| panic!("{node}.{port} was never filled"))
}

fn is(frame: &Frame, ty: &'static PayloadType) -> bool {
    std::ptr::eq(frame.payload().payload_type(), ty)
}

#[track_caller]
fn assert_close(got: &Array2<f32>, want: &[&[f32]], tolerance: f32) {
    let want = Array2::from_shape_fn((want.len(), want[0].len()), |(r, c)| want[r][c]);
    assert!(
        got.shape() == want.shape()
            && got
                .iter()
                .zip(want.iter())
                .all(|(a, b)| (a - b).abs() <= tolerance),
        "got\n{got}\nwanted\n{want}"
    );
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

// --- Tests -----------------------------------------------------------------------------------

#[tokio::test]
async fn test_a_plain_k_x_3_matrix_feeds_crossfade_as_srgb() {
    let (runtime, seen) = ticked(&graph(&[
        MATRIX_LITERAL,
        SELECT,
        "node Crossfade fade { seconds 0; connect m input0; connect m input1; connect sel selector; }",
        &sink("fade"),
    ]))
    .await;
    for port in ["input0", "input1"] {
        let frame = input(&seen, "fade", port);
        assert!(
            is(frame, &RGB),
            "{port}: {}",
            frame.payload().payload_type().class_name
        );
        assert_close(&data(frame), &[&[1.0, 0.0, 0.0], &[0.0, 0.0, 1.0]], 0.0);
    }
    let out = &runtime.executor().latest[&key("fade", "out")];
    let model = out
        .payload()
        .payload_type()
        .model
        .expect("a colour model")
        .parse::<Model>()
        .expect("a model");
    let rgb = convert(data(out).view(), model, Model::Srgb).expect("converts");
    assert_close(&rgb, &[&[1.0, 0.0, 0.0], &[0.0, 0.0, 1.0]], 1e-5);
}

/// A color four columns wide passes through a node declared for a color of any model.
#[tokio::test]
async fn test_lifx_colors_fade_to_one_white_repeated_and_feed_a_port_of_their_model() {
    let hsbk = |select: &str| {
        graph(&[
            "node literal colors color:hsbk [[0.625, 1, 0.5, 0.75], [0.25, 1, 0.5, 0.75]];",
            "node literal white color:hsbk [[0, 0, 1, 0.25]];",
            select,
            "node Crossfade fade { seconds 0; connect colors input0; connect white input1 { repeat 2; } connect sel selector; }",
            "node Smooth ease { smooth_period 0ms; connect fade input; }",
            &sink("ease"),
        ])
    };
    let white: &[f32] = &[0.0, 0.0, 1.0, 0.25];
    let cases: [(&str, [&[f32]; 2]); 2] = [
        (
            "node literal sel matrix [[0]];",
            [&[0.625, 1.0, 0.5, 0.75], &[0.25, 1.0, 0.5, 0.75]],
        ),
        ("node literal sel matrix [[1]];", [white, white]),
    ];
    for (select, want) in cases {
        let (runtime, _) = ticked(&hsbk(select)).await;
        let out = &runtime.executor().latest[&key("ease", "output")];
        assert!(
            is(out, &HSBK),
            "{}",
            out.payload().payload_type().class_name
        );
        assert_close(&data(out), &want, 0.0);
    }
}

/// A color with nothing but a color, faded to one with more, comes out as the latter: the
/// type a sink is checked against at load is the type that arrives.
#[tokio::test]
async fn test_oklab_colors_and_a_lifx_white_fade_as_lifx_colors_in_either_order() {
    for (first, second) in [("colors", "white"), ("white", "colors")] {
        let config = graph(&[
            "node literal colors color:oklab [[0.4, 0.1, -0.05], [0.7, 0, 0.1]];",
            "node literal white color:hsbk [[0, 0, 1, 0.25], [0, 0, 1, 0.25]];",
            SELECT,
            &format!(
                "node Crossfade fade {{ seconds 0; connect {first} input0; connect {second} input1; connect sel selector; }}"
            ),
            "node Smooth ease { smooth_period 0ms; connect fade input; }",
            &sink("ease"),
        ]);
        let (runtime, _) = ticked(&config).await;
        let latest = &runtime.executor().latest;
        for port in [key("fade", "out"), key("ease", "output")] {
            assert!(is(&latest[&port], &HSBK), "{first} first");
        }
    }
}

/// What the plan says a Crossfade makes is what it makes, for every pair of models, and with
/// an input whose model is known only as it runs.
#[tokio::test]
async fn test_a_fade_comes_out_in_the_type_the_plan_gave_for_every_pair_of_models() {
    let literal = |id: &str, model: Model| {
        let row = vec!["0.5"; model.components()].join(", ");
        format!("node literal {id} color:{model} [[{row}]];")
    };
    for m0 in Model::ALL {
        for m1 in Model::ALL {
            for (generic0, generic1) in [(false, false), (true, false), (false, true), (true, true)]
            {
                let [t0, t1] = [(m0, generic0), (m1, generic1)].map(|(m, generic)| {
                    if generic {
                        &COLOR
                    } else {
                        rasl_color::payloads::type_of_model(m)
                    }
                });
                let planned = rasl_color::payloads::common_type(t0, t1);
                let config = graph(&[
                    &literal("a", m0),
                    &literal("b", m1),
                    "node TestAnyColor any_a { connect a; }",
                    "node TestAnyColor any_b { connect b; }",
                    SELECT,
                    &format!(
                        "node Crossfade fade {{ connect {} input0; connect {} input1; connect sel selector; }}",
                        if generic0 { "any_a" } else { "a" },
                        if generic1 { "any_b" } else { "b" },
                    ),
                    &sink("fade"),
                ]);
                let (runtime, seen) = ticked(&config).await;
                assert!(seen.failures.is_empty(), "{config}{:?}", seen.failures);
                let out = &runtime.executor().latest[&key("fade", "out")];
                let got = out.payload().payload_type();
                if std::ptr::eq(planned, &COLOR) {
                    let model = rasl_color::payloads::model_of(out.payload().as_matrix().unwrap());
                    assert_eq!(model, Some(m0), "{config}");
                } else {
                    assert!(is(out, planned), "{} from {config}", got.class_name);
                }
            }
        }
    }
}

/// Checks that the plan gives every one of `nodes`' `out` as OKLab, and that a frame of it
/// comes out as that.
async fn all_oklab(config: &str, nodes: &[&str]) {
    let plan = parse_config(config).unwrap_or_else(|e| panic!("{e}"));
    let (runtime, seen) = ticked(config).await;
    assert!(seen.failures.is_empty(), "{:?}", seen.failures);
    for node in nodes {
        let port = key(node, "out");
        let ty = plan.output_types[&port];
        assert!(std::ptr::eq(ty, &OKLAB), "{node}: {}", ty.class_name);
        let out = runtime.executor().latest.get(&port);
        assert!(out.is_some_and(|f| is(f, &OKLAB)), "{node}'s frame");
    }
}

/// A loop back into a fade takes the model of the fade's other input all the way round.
#[tokio::test]
async fn test_a_fade_fed_by_its_own_output_takes_its_other_inputs_model() {
    for (first, second, select) in [("lab", "dimmed", 0), ("dimmed", "lab", 1)] {
        let config = graph(&[
            "node literal lab color:oklab [[0.6, 0.1, 0.05]];",
            "node literal half matrix [[0.5, 0.5, 0.5]];",
            &format!("node literal sel matrix [[{select}]];"),
            &format!("node Crossfade fade {{ seconds 0; connect {first} input0; connect {second} input1; connect sel selector; }}"),
            "node Math dimmed { operation multiply; connect fade a; connect half b; }",
            "node Lift up { connect dimmed input; }",
            &sink("up"),
        ]);
        all_oklab(&config, &["fade", "dimmed"]).await;
    }
}

/// Two fades feeding each other: the later input's feed is cut first, so `f1` still takes the
/// model of its `input0`, `f2`'s, and not of the sRGB beside it.
#[tokio::test]
async fn test_two_fades_feeding_each_other_keep_their_input0s_model() {
    let config = graph(&[
        "node literal lab color:oklab [[0.6, 0.1, 0.05]];",
        "node literal rgb color:srgb [[1, 0, 0]];",
        "node literal half matrix [[0.5, 0.5, 0.5]];",
        SELECT,
        "node Crossfade f1 { connect m2 input0; connect rgb input1; connect sel selector; }",
        "node Crossfade f2 { connect lab input0; connect m1 input1; connect sel selector; }",
        "node Math m1 { operation multiply; connect f1 a; connect half b; }",
        "node Math m2 { operation multiply; connect f2 a; connect half b; }",
        &sink("f1"),
    ]);
    all_oklab(&config, &["f1", "f2", "m1", "m2"]).await;
}

#[test]
fn test_a_faded_lifx_color_is_refused_by_a_port_of_three_columns() {
    refused(
        &graph(&[
            "node literal white color:hsbk [[0, 0, 1, 0.25]];",
            SELECT,
            "node Crossfade fade { connect white input0; connect white input1; connect sel selector; }",
            "node Lift up { connect fade input; }",
            &sink("up"),
        ]),
        r"HsbkColorPayload",
    );
}

#[test]
fn test_a_plain_matrix_into_lift_is_refused_at_build() {
    // Lift takes the models whose light it scales in their own space: a plain matrix names
    // none of them
    for source in [
        "node literal src matrix [[1, 0, 0], [0, 0, 1]];",
        "node Waveform src { output_channels 3; fps 10; }",
    ] {
        refused(
            &graph(&[source, "node Lift full { connect src; }"]),
            "does not accept",
        );
    }
}

#[test]
fn test_a_hue_table_into_lift_or_accent_is_refused_at_build() {
    for reader in [
        "node Lift r { connect hist; }",
        "node Accent r { connect hist; }",
    ] {
        refused(
            &graph(&[
                "node literal pic color:srgb [[1, 0, 0]];",
                "node HueHistogram hist { connect pic; }",
                reader,
            ]),
            "does not accept",
        );
    }
}

#[tokio::test]
async fn test_two_hsl_sources_merged_into_one_color_port_stay_hsl() {
    let (runtime, seen) = ticked(&graph(&[
        &hsl("a", 0.1, 1.0, 0.5),
        &hsl("b", 0.6, 0.5, 0.25),
        "node literal other color:hsl [[0, 0, 0], [0, 0, 0]];",
        SELECT,
        "node Crossfade fade { seconds 0; connect a input0[0~1]; connect b input0[1~2]; connect other input1; connect sel selector; }",
        &sink("fade"),
    ]))
    .await;
    let frame = input(&seen, "fade", "input0");
    assert!(is(frame, &HSL));
    assert_close(&data(frame), &[&[0.1, 1.0, 0.5], &[0.6, 0.5, 0.25]], 1e-6);
    let out = &runtime.executor().latest[&key("fade", "out")];
    assert_close(&data(out), &[&[0.1, 1.0, 0.5], &[0.6, 0.5, 0.25]], 1e-6);
}

#[test]
fn test_colors_of_two_models_merged_into_one_color_port_are_refused_when_the_config_loads() {
    // Accent passes nothing on and takes no plain matrix: its input program could not build
    // the frame
    let error = refused(
        &graph(&[
            &hsl("a", 0.1, 1.0, 0.5),
            "node literal b color:srgb [[0, 0, 1]];",
            "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
            &sink("pick"),
        ]),
        r"b\.out brings RgbColorPayload to pick\.input.*one model only",
    );
    // The second connect
    assert_eq!((error.line, error.column), (4, Some(45)));
}

#[test]
fn test_a_color_merged_with_a_plain_matrix_into_a_color_port_is_refused_when_the_config_loads() {
    refused(
        &graph(&[
            &hsl("a", 0.1, 1.0, 0.5),
            "node literal b matrix [[0, 0, 1]];",
            "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
            &sink("pick"),
        ]),
        r"b\.out brings MatrixPayload to pick\.input.*one model only",
    );
}

#[test]
fn test_colors_of_two_models_merged_into_a_port_of_some_models_are_refused_when_the_config_loads() {
    // Each is a model Lift takes (srgb, oklab); together they share none
    refused(
        &graph(&[
            "node literal a color:srgb [[1, 0, 0]];",
            "node literal b color:oklab [[0.5, 0.1, 0.0]];",
            "node literal lvl matrix [[0.5]];",
            "node Lift soft { connect a input[0~1]; connect b input[1~2]; connect lvl level; }",
            &sink("soft"),
        ]),
        r"b\.out brings OklabColorPayload to soft\.input.*one model only",
    );
}

#[test]
fn test_colors_of_two_models_merged_into_a_matrix_port_that_passes_nothing_on_load() {
    // Energy reads its rows as plain numbers and writes a measure of them: any mix is taken
    let config = graph(&[
        &hsl("a", 0.1, 1.0, 0.5),
        "node literal b color:srgb [[0, 0, 1]];",
        "node Energy e { connect a input[0~1]; connect b input[1~2]; }",
        &sink("e.energy"),
    ]);
    parse_config(&config).unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn test_a_source_whose_model_is_known_only_as_it_runs_is_refused_on_its_first_frame() {
    // TestAnyColor's output is the generic colour type: its model is not known when the
    // config loads
    let (runtime, seen) = ticked(&graph(&[
        &hsl("hsl", 0.1, 1.0, 0.5),
        "node TestAnyColor a { connect hsl; }",
        "node literal b color:srgb [[0, 0, 1]];",
        "node Accent pick { connect a input[0~1]; connect b input[1~2]; }",
        &sink("pick"),
    ]))
    .await;
    // The node failed on the frame
    assert!(!runtime.executor().latest.contains_key(&key("pick", "out")));
    let failure = seen.failures.get("pick").expect("pick failed");
    let re = regex::Regex::new(r"different models.*cannot share pick\.input").expect("a pattern");
    assert!(re.is_match(failure), "{failure}");
}

#[tokio::test]
async fn test_a_port_of_some_models_takes_a_literal_and_a_color_node_of_one_of_them() {
    let out2 = sink("b").replacen("out", "out2", 1);
    let (_, seen) = ticked(&graph(&[
        "node literal lab color:oklab [[0.5, 0.1, 0.0]];",
        "node literal pic color:hsl [[0.5, 1, 0.5]];",
        "node Color rgb rgb { connect pic; }",
        "node TestRgbOrOklab a { connect lab; }",
        "node TestRgbOrOklab b { connect rgb; }",
        &sink("a"),
        &out2,
    ]))
    .await;
    assert!(is(input(&seen, "a", "input"), &OKLAB));
    assert!(is(input(&seen, "b", "input"), &RGB));
}

#[test]
fn test_a_port_of_some_models_refuses_any_other_model_and_a_plain_matrix_at_build() {
    for source in [
        "node literal src color:hsl [[0.5, 1, 0.5]];",
        "node literal pic color:srgb [[1, 0, 0]]; node Color src hsl { connect pic; }",
        "node literal src matrix [[1, 0, 0]];",
    ] {
        refused(
            &graph(&[source, "node TestRgbOrOklab a { connect src; }"]),
            "does not accept",
        );
    }
}

#[tokio::test]
async fn test_rows_of_one_model_sliced_into_a_port_of_some_models_keep_the_model() {
    let (_, seen) = ticked(&graph(&[
        "node literal lab color:oklab [[0.5, 0.1, 0.0], [0.7, 0.0, 0.2]];",
        "node TestRgbOrOklab a { connect lab[1~2] input[0~1]; connect lab[0~1] input[1~2]; }",
        &sink("a"),
    ]))
    .await;
    let frame = input(&seen, "a", "input");
    assert!(is(frame, &OKLAB));
    assert_close(&data(frame), &[&[0.7, 0.0, 0.2], &[0.5, 0.1, 0.0]], 1e-6);
}

#[tokio::test]
async fn test_rows_of_one_model_merged_into_a_matrix_port_keep_the_model_through_a_pass_through() {
    let (runtime, seen) = ticked(&graph(&[
        "node literal lab color:oklab [[0.5, 0.1, 0.0], [0.7, 0.0, 0.2]];",
        "node Smooth soft { smooth_period 0ms; connect lab[1~2] input[0~1]; connect lab[0~1] input[1~2]; }",
        &sink("soft"),
    ]))
    .await;
    assert!(is(input(&seen, "soft", "input"), &OKLAB));
    assert!(is(
        &runtime.executor().latest[&key("soft", "output")],
        &OKLAB
    ));
}

#[test]
fn test_colours_of_two_models_or_a_colour_and_plain_rows_into_a_port_a_pass_through_follows_are_refused_at_build(
) {
    for other in [
        "node literal b color:srgb [[0, 0, 1]];",
        "node literal b matrix [[0, 0, 1]];",
    ] {
        refused(
            &graph(&[
                &hsl("a", 0.1, 1.0, 0.5),
                other,
                "node Smooth soft { smooth_period 0ms; connect a input[0~1]; connect b input[1~2]; }",
                &sink("soft"),
            ]),
            r"b\.out brings .* to soft\.input.*one model only",
        );
    }
}

#[tokio::test]
async fn test_rows_of_two_models_merged_into_a_port_that_reads_plain_numbers_arrive_as_a_plain_matrix(
) {
    let (_, seen) = ticked(&graph(&[
        &hsl("a", 0.1, 1.0, 0.5),
        "node literal b color:srgb [[0, 0, 1]];",
        "node ConsoleSink soft { fps 10; connect a dmx[0~1]; connect b dmx[1~2]; }",
    ]))
    .await;
    let frame = input(&seen, "soft", "dmx");
    assert!(
        is(frame, &MATRIX),
        "{}",
        frame.payload().payload_type().class_name
    );
    assert_close(&data(frame), &[&[0.1, 1.0, 0.5], &[0.0, 0.0, 1.0]], 1e-6);
}

#[test]
fn test_match_distribution_refuses_a_hue_angle_and_wide_shares_when_the_config_loads() {
    let config = |model: &str, shares: &str| {
        graph(&[
            "node literal cells color:srgb [[1, 0, 0], [0, 0, 1]];",
            &format!("node Color rows {{ model {model}; connect cells; }}"),
            &format!("node literal shares matrix {shares};"),
            "node MatchDistribution out { count 5; connect rows rows; connect shares shares; }",
        ])
    };
    for model in ["hsl", "hsv", "okhsl", "okhsv", "hsbk", "oklch"] {
        refused(&config(model, "[[1], [1]]"), "does not accept");
    }
    refused(&config("oklab", "[[1, 2], [1, 2]]"), "shares");
    for model in ["oklab", "srgb", "linear"] {
        assert!(rasl_config::parse_config(&config(model, "[[1], [1]]")).is_ok());
    }
}
