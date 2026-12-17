//! Config tests on the path the binary runs today (load, build, the shipped palette), ported
//! from `tests/config/test_build.py`, `test_document.py`, `test_samples.py`, `test_types.py`
//! and `test_shipped_palette_layout.py`. Their editor, view, reload and lock tests wait for
//! those parts (beads rasl-e7v, rasl-r8l).

use std::path::{Path, PathBuf};

use rasl_color::hue_table::{Col, DARK_ROW, HUE_ROWS, NEUTRAL_ROW, ROWS};
use rasl_color::{COLOR, HSL};
use rasl_config::expand::expand;
use rasl_config::node_directive::node_settings;
use rasl_config::structure::read_graph_lines;
use rasl_config::{load_config, parse_config, parse_document, ConfigValue};
use rasl_graph::{Edge, ExecutionPlan, PlanView};
use rasl_nodes::debug::console_sink::ConsoleSinkConfig;
use rasl_nodes::debug::sine_source::SineSourceConfig;
use rasl_nodes::effects::slot_picker::SlotPickerConfig;
use rasl_nodes::effects::slot_sum::SlotSumConfig;
use rasl_nodes::support::parse;

// The node crates register their types through `inventory`, which only links a crate that is
// named.
use rasl_devices as _;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn built(config: &str) -> ExecutionPlan {
    parse_config(config).unwrap_or_else(|e| panic!("{e}"))
}

#[track_caller]
fn refused(config: &str, wanted: &str) -> rasl_config::ConfigError {
    let error = parse_config(config).expect_err("refused");
    let re = regex::Regex::new(wanted).expect("a pattern");
    assert!(re.is_match(&error.to_string()), "{wanted:?} not in {error}");
    error
}

fn setting<'p>(plan: &'p ExecutionPlan, node: &str) -> &'p ConfigValue {
    plan.node_config(node)
        .unwrap_or_else(|| panic!("{node} has no settings"))
}

// --- test_build.py -----------------------------------------------------------------------------

/// Python's `TestParseConfig`.
mod test_parse_config {
    use super::*;

    #[test]
    fn test_parse_sine_source_with_defaults() {
        let plan = built("\ngraph {\n    node SineSource sine {\n    }\n}\n");
        let config: SineSourceConfig = parse(setting(&plan, "sine")).expect("its settings");
        assert_eq!(config.output_channels, 512);
        assert_eq!(config.frequency_hz, 1.0);
        assert_eq!(config.amplitude, 0.5);
        assert_eq!(config.offset, 0.5);
    }

    #[test]
    fn test_parse_console_sink() {
        let plan = built(
            "\ngraph {\n    node ConsoleSink console {\n        input_port dmx;\n        max_channels 24;\n        as_bytes true;\n    }\n}\n",
        );
        assert!(plan.nodes().contains("console"));
        let config: ConsoleSinkConfig = parse(setting(&plan, "console")).expect("its settings");
        assert_eq!(config.input_port, "dmx");
        assert_eq!(config.max_channels, 24);
        assert!(config.as_bytes);
    }
}

/// Python's `TestValuesAfterTheNodeName`.
mod test_values_after_the_node_name {
    use super::*;

    #[test]
    fn test_cron_takes_one_to_five_fields() {
        built("graph {\n    node cron every * * * * *;\n}\n");
        refused(
            "graph {\n    node cron every * * * * * *;\n}\n",
            "cron node supports 1-5 fields, got 6",
        );
        // With no fields on the line, the schedule comes from the block
        let plan = built("graph {\n    node cron every { schedule \"*/5 * * * *\"; }\n}\n");
        assert!(plan.nodes().contains("every"));
    }
}

// --- test_document.py --------------------------------------------------------------------------

/// Python's `TestDdpSinkConfig`.
mod test_ddp_sink_config {
    use super::*;

    #[test]
    fn test_ddp_sink_accepts_max_channels() {
        let plan = built(
            "\ngraph {\n    node literal src matrix [[1,2,3]];\n    node DdpSink leds {\n        target \"10.0.0.1\";\n        fps 20hz;\n        input_port pixels;\n        max_count 2284;\n        connect src pixels;\n    }\n}\n",
        );
        assert!(plan.nodes().contains("leds"));
    }
}

// --- test_samples.py ---------------------------------------------------------------------------

#[test]
fn test_sample_config_loads() {
    for name in ["virtual.conf", "hyperhdr.conf", "family_room.conf"] {
        let plan = load_config(repo().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(plan.nodes().ids().next().is_some(), "{name}");
    }
}

/// How many examples Python's `test_docstring_examples_load` finds in `src/rasl` (Python's
/// source is frozen while the port runs, so a change here is a change to that source).
const DOCSTRING_EXAMPLES: usize = 28;

/// Every `graph { ... }` example in the Python source's docstrings (`src/rasl`), as Python's
/// test reads them, builds in Rust too.
///
/// Python's pattern is `^([ \t]*)graph \{\n.*?^\1\}` (multi-line, dot matches newline): from a
/// `graph {` line to the first later line that starts with the same indent and then `}`. The
/// `regex` crate has no backreference, so this scans lines the same way.
#[test]
fn test_docstring_examples_load() {
    let mut files = Vec::new();
    let mut dirs = vec![repo().join("src/rasl")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("a source dir") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "py") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut seen = 0;
    for path in files {
        let text = std::fs::read_to_string(&path).expect("a source file");
        let lines: Vec<&str> = text.split('\n').collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
            if &line[indent.len()..] != "graph {" || i + 1 == lines.len() {
                i += 1;
                continue;
            }
            let Some(close) = (i + 1..lines.len()).find(|&j| {
                lines[j]
                    .strip_prefix(indent)
                    .is_some_and(|rest| rest.starts_with('}'))
            }) else {
                i += 1;
                continue;
            };
            let example: Vec<&str> = lines[i..=close]
                .iter()
                .map(|l| l.strip_prefix(indent).unwrap_or(l))
                .collect();
            // the match ends at the `}`, so drop whatever follows it on the closing line
            let mut example = example.join("\n");
            let tail = lines[close].len() - indent.len() - 1;
            example.truncate(example.len() - tail);
            let plan = parse_config(&example)
                .unwrap_or_else(|e| panic!("{}: {e}\n{example}", path.display()));
            assert!(plan.nodes().ids().next().is_some(), "{}", path.display());
            seen += 1;
            i = close + 1;
        }
    }
    assert_eq!(
        seen, DOCSTRING_EXAMPLES,
        "Python's test finds {DOCSTRING_EXAMPLES} examples"
    );
}

// --- test_types.py -----------------------------------------------------------------------------

const WAVE: &str = "node Waveform wave { output_channels 3; fps 10; }";
const COLOR_NODE: &str = "node Color rgb srgb { connect wave; }";

fn lifx(source: &str) -> String {
    format!("node LifxSink bulbs {{ target \"192.168.1.60\"; fps 10; connect {source}; }}")
}

fn graph(nodes: &[&str]) -> String {
    let lines: Vec<String> = nodes.iter().map(|n| format!("    {n}")).collect();
    format!("graph {{\n{}\n}}\n", lines.join("\n"))
}

/// Python's `TestKinds`.
mod test_kinds {
    use super::*;

    #[test]
    fn test_a_plain_matrix_of_another_width_does_not_feed_a_generic_color_input() {
        // Owner, 2026-12-05: a matrix coerces into the generic ColorPayload (as sRGB), 3 columns
        refused(
            &graph(&[WAVE, &lifx("wave")]),
            r"wave.out emits 1 columns, but bulbs.color takes ColorPayload \(3 components\)",
        );
    }

    #[test]
    fn test_a_k_x_3_literal_matrix_feeds_a_generic_color_input() {
        let plan = built(&graph(&[
            "node literal m matrix [[1, 0, 0], [0, 0, 1]];",
            &lifx("m"),
        ]));
        assert!(plan
            .input_programs
            .keys()
            .any(|(n, p)| &**n == "bulbs" && &**p == "color"));
    }

    #[test]
    fn test_any_color_model_feeds_a_color_input() {
        // Nodes convert colors on arrival, so the model does not have to match
        built(&graph(&[
            WAVE,
            "node Color hsl hsl { connect wave; }",
            &lifx("hsl"),
        ]));
    }

    #[test]
    fn test_a_typed_literal_and_compose_declare_their_type() {
        let plan = built(&graph(&[
            "node literal warm color:srgb [[1, 0.6, 0.2]];",
            "node Compose hsl { ports { h; s; l; } output_type color:hsl; fill h 0; fill s 1; fill l 0.5; }",
            &lifx("warm"),
        ]));
        let out = |node: &str| {
            *plan
                .output_types
                .iter()
                .find(|((n, p), _)| &**n == node && &**p == "out")
                .unwrap_or_else(|| panic!("{node}.out has no type"))
                .1
        };
        // A color literal is a ColorPayload that carries its model
        assert!(out("warm").is_a(&COLOR), "{}", out("warm").class_name);
        assert!(std::ptr::eq(out("hsl"), &HSL), "{}", out("hsl").class_name);
    }
}

/// Python's `TestPassThrough`.
mod test_pass_through {
    use super::*;

    #[test]
    fn test_color_through_a_pass_through_node_feeds_a_color_input() {
        built(&graph(&[
            WAVE,
            COLOR_NODE,
            "node Smooth calm { connect rgb input; }",
            &lifx("calm"),
        ]));
    }

    #[test]
    fn test_a_plain_matrix_of_another_width_through_it_is_refused_on_the_line_it_feeds() {
        // The width a pass-through carries is known once the counts are (errata E14)
        let error = refused(
            &graph(&[
                WAVE,
                "node Smooth calm { connect wave input; }",
                &lifx("calm"),
            ]),
            r"calm.output passes on 1 columns from its 'input' input, but bulbs.color takes ColorPayload \(3 components\)",
        );
        assert_eq!(error.line, 4);
    }

    #[test]
    fn test_a_plain_matrix_of_three_columns_through_it_feeds_a_color_input() {
        // Owner, 2026-12-05: a matrix coerces into a generic color; the port retypes each frame
        built(&graph(&[
            "node literal rows matrix [[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]];",
            "node Smooth calm { connect rows input; }",
            &lifx("calm"),
        ]));
    }

    #[test]
    fn test_types_follow_a_chain_of_pass_through_nodes() {
        built(&graph(&[
            WAVE,
            COLOR_NODE,
            "node Smooth calm { connect rgb input; }",
            "node RangeMap squash { ranges [0, 1] [0, 1] [0, 1]; connect calm; }",
            &lifx("squash"),
        ]));
    }
}

// --- test_shipped_palette_layout.py ------------------------------------------------------------
// The hue table's indices written in `rasl:palette` (palette.conf) are the hue table's own.

const PALETTE: &str = "@include \"rasl:palette\";\ngraph {\n    node literal pic color:srgb [[1, 0, 0]];\n    node HueHistogram table { connect pic; }\n    node literal meter matrix [[1, 0.0819, 0.111]];\n    node HueSlice x { connect table table; connect meter slots; }\n    node HueSlots y { connect table; }\n}\n";

/// The settings of the inner node `path` of [`PALETTE`], as its type reads them.
fn inner(path: &str) -> ConfigValue {
    let tree = parse_document(PALETTE).unwrap_or_else(|e| panic!("{e}"));
    let lines = read_graph_lines(&tree).unwrap_or_else(|e| panic!("{e}"));
    let expansion = expand(&lines).unwrap_or_else(|e| panic!("{e}"));
    let node = expansion
        .nodes
        .iter()
        .find(|n| n.path_id == path)
        .unwrap_or_else(|| panic!("no node {path}"));
    node_settings(&node.type_name, path, node.directive, &tree, &node.params)
        .unwrap_or_else(|e| panic!("{e}"))
        .config
}

fn columns(path: &str) -> Vec<u64> {
    inner(path)["columns"]
        .as_array()
        .unwrap_or_else(|| panic!("{path} has no columns"))
        .iter()
        .map(|c| c.as_u64().expect("a column index"))
        .collect()
}

fn edges_into<'p>(plan: &'p ExecutionPlan, node: &str, port: &str) -> Vec<&'p Edge> {
    plan.edges()
        .filter(|e| &*e.target == node && &*e.target_port == port)
        .collect()
}

fn slice_of(edge: &Edge) -> (usize, Option<usize>) {
    let s = edge.source_slice.as_ref().expect("a source slice");
    (s.start, s.end)
}

#[test]
fn test_both_select_columns_of_hue_slice_take_the_n_column() {
    assert_eq!(columns("x/parts"), [Col::N as u64]);
    assert_eq!(columns("x/n"), [Col::N as u64]);
}

#[test]
fn test_the_off_part_is_the_dark_row_of_n() {
    let plan = built(PALETTE);
    let off = edges_into(&plan, "x/shares", "off");
    assert_eq!(off.len(), 1);
    assert_eq!(&*off[0].source, "x/n");
    assert_eq!(slice_of(off[0]), (DARK_ROW, Some(DARK_ROW + 1)));
}

#[test]
fn test_slot_sum_takes_the_tables_extra_rows() {
    let sums: SlotSumConfig = parse(&inner("x/sums")).expect("its settings");
    assert_eq!(sums.extras, (ROWS - HUE_ROWS) as i64);
    assert!(sums.circular);
}

#[test]
fn test_hue_slots_select_columns_take_the_n_and_chroma_columns() {
    assert_eq!(columns("y/n"), [Col::N as u64]);
    assert_eq!(columns("y/chroma"), [Col::Chroma as u64]);
}

#[test]
fn test_the_cover_and_score_slices_end_after_the_neutral_row_leaving_dark_out() {
    let plan = built(PALETTE);
    let mut ports: Vec<&str> = plan
        .edges()
        .filter(|e| &*e.target == "y/pick")
        .map(|e| &*e.target_port)
        .collect();
    ports.sort_unstable();
    assert_eq!(ports, ["cover", "part", "score"]);
    let cover = edges_into(&plan, "y/pick", "cover");
    let score = edges_into(&plan, "y/pick", "score");
    assert_eq!(&*cover[0].source, "y/n");
    assert_eq!(&*score[0].source, "y/score");
    for edge in [cover[0], score[0]] {
        assert_eq!(slice_of(edge), (0, Some(NEUTRAL_ROW + 1)));
    }
}

#[test]
fn test_the_part_slot_picker_holds_to_part_eps_is_1_minus_the_dark_row_of_n() {
    let plan = built(PALETTE);
    let part = edges_into(&plan, "y/pick", "part");
    assert_eq!(part.len(), 1);
    assert_eq!(&*part[0].source, "y/lit");
    let dark = edges_into(&plan, "y/lit", "b");
    assert_eq!(dark.len(), 1);
    assert_eq!(&*dark[0].source, "y/n");
    assert_eq!(slice_of(dark[0]), (DARK_ROW, Some(DARK_ROW + 1)));
    let lit = inner("y/lit");
    assert_eq!(lit["operation"].as_str(), Some("subtract"));
    assert_eq!(lit["constant_a"].as_f64(), Some(1.0));
    assert_eq!(lit["clamp"].as_bool(), Some(false));
}

#[test]
fn test_slot_picker_takes_the_neutral_row_as_its_one_extra_row_on_a_circle() {
    let pick: SlotPickerConfig = parse(&inner("y/pick")).expect("its settings");
    assert_eq!(pick.extras, (NEUTRAL_ROW + 1 - HUE_ROWS) as i64);
    assert!(pick.circular);
}

#[test]
fn test_per_scale_divides_chroma_by_its_scale_0_2() {
    let per_scale = inner("y/per_scale");
    assert_eq!(per_scale["constant_b"].as_f64(), Some(1.0 / 0.2));
    assert_eq!(per_scale["operation"].as_str(), Some("multiply"));
    assert_eq!(inner("y/boost")["operation"].as_str(), Some("multiply"));
    assert_eq!(inner("y/score")["operation"].as_str(), Some("add"));
}
