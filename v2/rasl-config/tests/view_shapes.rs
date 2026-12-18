//! Ported from Python's `tests/config/test_view_shapes.py`: the editor's view of an output
//! that passes on what feeds it. Test names are Python's.
//!
//! `describe_config` builds each plan node on its own for its ports. An output with
//! `same_as` (`PadRows`, `Smooth`, a graph type's input) declares only a plain matrix of
//! unknown width; the view follows the connections (`GraphBuilder::output_shapes`) so it
//! shows what the port carries, as the config builder types it.

mod common;

use common::Dir;
use rasl_color as _;
use rasl_config::view::{describe_config, ConfigView, NodeView, PortView};
use rasl_nodes as _;

const PALETTE: &str = "@include \"rasl:palette\";
graph {
    node literal pic color:srgb [[1, 0, 0], [0, 0, 1]];
    node HueHistogram hist { connect pic; }
    node HueSlots meter { connect hist; }
    node HueSlice slice { connect hist table; connect meter slots; }
    node Lift lift { connect slice.colors; }
    node literal lab color:oklab [[0.7, 0.1, 0.05]];
    node PadRows padded { connect lab; }
    node ConsoleSink level { fps 1; connect lift; }
}
";

fn port(ports: &[PortView], name: &str) -> (Vec<String>, Option<usize>) {
    let port = ports.iter().find(|p| p.name == name).unwrap();
    (port.types.clone(), port.components)
}

fn node<'v>(nodes: &'v [NodeView], id: &str) -> &'v NodeView {
    nodes.iter().find(|n| n.id == id).unwrap()
}

fn shape(name: &str, components: Option<usize>) -> (Vec<String>, Option<usize>) {
    (vec![name.to_string()], components)
}

fn describe(text: &str) -> ConfigView {
    let dir = Dir::new("view-shapes");
    describe_config(&dir.write("rasl.conf", text)).unwrap()
}

#[test]
fn test_a_graph_type_nodes_output_through_pad_rows_is_its_colors_type_and_width() {
    let view = describe(PALETTE);
    assert!(view.error.is_none(), "{:?}", view.error);
    let slice = node(&view.nodes, "slice");
    // HueColor's, through PadRows
    assert_eq!(
        port(&slice.outputs, "colors"),
        shape("color:oklab", Some(3))
    );
    assert_eq!(port(&slice.outputs, "shares"), shape("matrix", Some(1)));
    let inner = slice.inner.as_ref().unwrap();
    assert_eq!(
        port(&node(&inner.nodes, "slice/colors").outputs, "out"),
        shape("color:oklab", Some(3))
    );
    // the hook's width
    assert_eq!(
        port(&node(&inner.nodes, "slice/sums").outputs, "sums"),
        shape("matrix", Some(7))
    );
    // a graph input
    assert_eq!(
        port(&node(&inner.nodes, "slice/table").outputs, "out"),
        shape("hue_table", Some(7))
    );
}

#[test]
fn test_a_plain_pass_through_node_shows_what_feeds_it() {
    let view = describe(PALETTE);
    // A colour literal declares its model's own type, and the pass-through shows it
    let padded = port(&node(&view.nodes, "padded").outputs, "out");
    assert_eq!(padded, port(&node(&view.nodes, "lab").outputs, "out"));
    assert_eq!(padded, shape("color:oklab", Some(3)));
}

#[test]
fn test_a_graph_types_own_outputs_follow_its_inner_connections() {
    let view = describe(PALETTE);
    let of = |name: &str| view.graph_types.iter().find(|t| t.name == name).unwrap();
    assert_eq!(
        port(&of("HueSlice").outputs, "colors"),
        shape("color:oklab", Some(3))
    );
    // HueSmooth's Smooth passes it on
    assert_eq!(
        port(&of("Palette").outputs, "table"),
        shape("hue_table", Some(7))
    );
}

#[test]
fn test_lift_and_the_palette_types_show_the_model_lift_passes_on() {
    let view = describe(PALETTE);
    // HueSlice's model, kept
    assert_eq!(
        port(&node(&view.nodes, "lift").outputs, "out"),
        shape("color:oklab", Some(3))
    );
    let palette = view
        .graph_types
        .iter()
        .find(|t| t.name == "Palette")
        .unwrap();
    assert_eq!(
        port(&palette.outputs, "colors"),
        shape("color:oklab", Some(3))
    );
}

#[test]
fn test_a_palette_string_node_shows_oklab_lights() {
    let view = describe(&PALETTE.replace(
        "    node ConsoleSink level",
        "    node PaletteString tv { count 2; lights 10; connect pic; }\n    node ConsoleSink level",
    ));
    assert!(view.error.is_none(), "{:?}", view.error);
    assert_eq!(
        port(&node(&view.nodes, "tv").outputs, "out"),
        shape("color:oklab", Some(3))
    );
}

#[test]
fn test_a_config_that_does_not_build_is_still_described() {
    let view = describe(&PALETTE.replace("connect lab;", "connect nowhere;"));
    assert!(view.error.is_some());
    assert_eq!(
        port(&node(&view.nodes, "slice").outputs, "colors"),
        shape("color:oklab", Some(3))
    );
    // nothing feeds it
    assert_eq!(
        port(&node(&view.nodes, "padded").outputs, "out"),
        shape("matrix", None)
    );
}
