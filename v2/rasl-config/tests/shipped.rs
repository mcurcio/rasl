//! Ported from Python's `tests/config/test_shipped.py` (`TestResolution`): graph files shipped
//! with rasl, read by `@include "rasl:<name>";`. Test names are Python's.
//!
//! Python reads the shipped files from a package folder, which its tests point elsewhere;
//! Rust compiles them in, so these tests hand `shipped_source` their own set. The tests of
//! the folder (`TestIsShipped`, `test_the_folder_is_read_when_called`) are exempt, and the
//! editor's (`TestSave`, `TestLocks`, `TestEdits`) wait for the editor API.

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
