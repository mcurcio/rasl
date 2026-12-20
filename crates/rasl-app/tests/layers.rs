//! The crates depend on each other in one direction (`docs/architecture.md`, Crates and
//! layers). Cargo refuses cycles but not an edge between siblings (`rasl-nodes` ->
//! `rasl-devices`), which the layers forbid; this checks every workspace crate's normal
//! dependencies.

use std::collections::BTreeMap;
use std::process::Command;

/// Each crate's layer: a crate may depend only on crates of a lower layer.
const LAYERS: &[(&str, u32)] = &[
    ("rasl-units", 0),
    ("rasl-signal", 1),
    ("rasl-graph", 2),
    ("rasl-color", 2),
    ("rasl-runtime", 3),
    ("rasl-nodes", 3),
    ("rasl-devices", 3),
    ("rasl-config", 4),
    ("rasl-preview", 5),
    ("rasl-app", 6),
    ("rasl-parity", 7),
    // the repository's own tasks, which use no crate
    ("xtask", 8),
];

#[test]
fn no_crate_depends_on_its_own_layer_or_above() {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
        .output()
        .expect("cargo metadata runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let layers: BTreeMap<&str, u32> = LAYERS.iter().copied().collect();
    let mut wrong = Vec::new();
    for package in metadata["packages"].as_array().unwrap() {
        let name = package["name"].as_str().unwrap();
        let layer = *layers.get(name).unwrap_or_else(|| {
            panic!("{name} has no layer: add it to LAYERS and docs/architecture.md")
        });
        for dependency in package["dependencies"].as_array().unwrap() {
            let to = dependency["name"].as_str().unwrap();
            let normal = dependency["kind"].is_null();
            if let (true, Some(&to_layer)) = (normal, layers.get(to)) {
                if to_layer >= layer {
                    wrong.push(format!("{name} (layer {layer}) -> {to} (layer {to_layer})"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "dependencies against the layers: {wrong:?}"
    );
}
