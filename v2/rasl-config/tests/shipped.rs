//! Ported from Python's `tests/config/test_shipped.py` (`TestResolution`): graph files shipped
//! with rasl, read by `@include "rasl:<name>";`. Test names are Python's.
//!
//! Python reads the shipped files from a package folder, which its tests point elsewhere;
//! Rust compiles them in, so these tests hand `shipped_source` their own set. The tests of
//! the folder (`TestIsShipped`, `test_the_folder_is_read_when_called`) are exempt. The
//! editor's are elsewhere: `TestSave` and `TestLocks` in `src/written.rs`, the view's and
//! `TestEdits` in `tests/view.rs`.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use common::{codes, doc};
use knobly::io::{memory_source, LoadContext};
use rasl_config::load::shipped_source;

const GLOW: &str = "graph Glow {\n    node TestWave wave;\n    output out wave;\n}\n";

fn resolve(
    spec: &str,
    shipped: &[(&str, &str)],
    files: &[(&str, &str)],
) -> Result<Vec<String>, String> {
    let map: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
    let source = shipped_source(memory_source(Arc::new(RwLock::new(map))), shipped);
    source
        .resolve(spec, &LoadContext::new("/user/rasl.conf"))
        .map_err(|e| e.0)
}

#[test]
fn test_a_shipped_name_resolves_to_its_file() {
    assert_eq!(
        resolve("rasl:glow", &[("glow", GLOW)], &[]).unwrap(),
        ["rasl:glow.conf"]
    );
}

#[test]
fn test_a_missing_shipped_file_resolves_to_nothing() {
    assert!(resolve("rasl:nothing", &[("glow", GLOW)], &[])
        .unwrap()
        .is_empty());
}

#[test]
fn test_any_other_spelling_is_refused() {
    let shipped = [("glow", GLOW), ("Glow", GLOW), ("a/b", GLOW)];
    for spec in [
        "rasl:glow.conf",
        "rasl:../glow",
        "rasl:a/b",
        "rasl:*",
        "rasl:",
        "rasl:gl?w",
        "rasl:Glow",
    ] {
        let error = resolve(spec, &shipped, &[]).unwrap_err();
        assert!(
            error.contains("lower-case letters, digits, _ and -"),
            "{spec}: {error}"
        );
    }
}

#[test]
fn test_never_joins_the_including_files_folder() {
    let files = [("/user/local.conf", GLOW), ("/user/rasl:local", GLOW)];
    assert!(resolve("rasl:local", &[("glow", GLOW)], &files)
        .unwrap()
        .is_empty());
}

#[test]
fn test_every_other_spec_goes_to_inner_unchanged() {
    let files = [("/user/types.conf", GLOW)];
    assert_eq!(
        resolve("types.conf", &[("glow", GLOW)], &files).unwrap(),
        ["/user/types.conf"]
    );
    assert_eq!(
        resolve("*.conf", &[("glow", GLOW)], &files).unwrap(),
        ["/user/types.conf"]
    );
}

#[test]
fn test_a_missing_one_is_e3001_at_the_include_line_naming_the_spec() {
    let e = doc("graph {}\n@include \"rasl:nothing\";\n").unwrap_err();
    assert_eq!(e.line, 2);
    assert_eq!(codes(&e)[0], "E3001");
    assert!(e.message.contains("rasl:nothing"), "{e}");
}

#[test]
fn test_a_misspelt_one_fails_the_load_at_the_include_line_naming_the_spec() {
    for spec in ["rasl:palette.conf", "rasl:pal*", "rasl:Palette"] {
        let e = doc(&format!("graph {{}}\n@include \"{spec}\";\n")).unwrap_err();
        assert_eq!(e.line, 2, "{spec}");
        assert_eq!(codes(&e)[0], "E3004", "{spec}");
        assert!(e.message.contains(spec), "{spec}: {e}");
    }
}

// ── TestLoading ─────────────────────────────────────────────────────

const ROOT: &str = "@include \"rasl:glow\";\ngraph {\n    node TestWave wave;\n    \
                    node Glow left;\n    node TestSink sink { connect left; }\n}\n";

fn load(
    text: &str,
    shipped: &[(&str, &str)],
) -> Result<rasl_config::Rendered, rasl_config::ConfigError> {
    match rasl_config::load::load_texts_with_shipped(&[("config", text)], "config", shipped) {
        Ok(tree) => Ok(tree),
        Err(rasl_config::LoadError::Config(e)) => Err(e),
        Err(other) => panic!("{other}"),
    }
}

fn node_ids(tree: &rasl_config::Rendered) -> Vec<String> {
    let plan = rasl_config::build_plan(tree).unwrap_or_else(|e| panic!("{e}"));
    let mut ids: Vec<String> = plan.nodes().ids().map(|id| id.to_string()).collect();
    ids.sort();
    ids
}

#[test]
fn test_a_text_uses_a_shipped_graph_type() {
    let tree = load(ROOT, &[("glow", GLOW)]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(node_ids(&tree), ["left/wave", "sink", "wave"]);
}

#[test]
fn test_a_shipped_file_includes_another_by_its_shipped_name() {
    let shipped = [("glow", GLOW), ("both", "@include \"rasl:glow\";\n")];
    let tree =
        load(&ROOT.replace("rasl:glow", "rasl:both"), &shipped).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(node_ids(&tree), ["left/wave", "sink", "wave"]);
}

#[test]
fn test_a_shipped_file_never_reads_beside_itself_by_a_plain_path() {
    // Nor beside the process: a plain spec would otherwise resolve against the working folder
    let shipped = [("glow", GLOW), ("both", "@include \"glow.conf\";\n")];
    let e = load(&ROOT.replace("rasl:glow", "rasl:both"), &shipped).unwrap_err();
    assert!(e.to_string().contains("glow.conf"), "{e}");
    let globbed = [("glow", GLOW), ("both", "@include \"*.conf\";\n")];
    assert!(load(&ROOT.replace("rasl:glow", "rasl:both"), &globbed).is_err());
}

#[test]
fn test_the_shipped_files_are_the_shipped_folder() {
    // SHIPPED is written by hand: every file in Python's shipped folder must be in it
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/rasl/config/shipped");
    let mut on_disk: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".conf").map(str::to_string))
        .collect();
    on_disk.sort();
    let mut compiled: Vec<String> = rasl_config::load::SHIPPED
        .iter()
        .map(|(n, _)| n.to_string())
        .collect();
    compiled.sort();
    assert_eq!(compiled, on_disk);
    for (name, text) in rasl_config::load::SHIPPED {
        let disk = std::fs::read_to_string(format!("{folder}/{name}.conf")).unwrap();
        assert_eq!(*text, disk, "{name}");
    }
}
