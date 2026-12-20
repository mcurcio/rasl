//! The rasl command: what it prints, and where. A port of `tests/app/test_cli.py`, run
//! against the built binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The example configs, where each run starts.
fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn rasl(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rasl"))
        .args(args)
        .env_remove("RUST_LOG")
        .env("NO_COLOR", "1")
        .current_dir(examples())
        .output()
        .expect("rasl runs")
}

/// A config file with `text` in a fresh directory of its own.
fn config(name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rasl-test-cli-{}-{}",
        std::process::id(),
        name.replace('.', "-")
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write config");
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn test_stdout_is_only_the_json_description() {
    let out = rasl(&["--describe", "virtual.conf"]);
    assert_eq!(out.status.code(), Some(0));
    let description: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("nothing but JSON on stdout");
    assert!(!description["nodes"].as_array().expect("nodes").is_empty());
    assert!(text(&out.stderr).contains("config_loaded")); // the log lines go to stderr
}

#[test]
fn test_a_bad_ui_port_is_a_config_error_not_a_crash() {
    let path = config("bad.conf", "ui {\n    port \"abc\";\n}\ngraph { }\n");
    let out = rasl(&["--validate", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("bad.conf:2:5"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn test_a_good_config_is_reported_valid() {
    let path = config(
        "good.conf",
        "graph {\n    node cron minute;\n    node ConsoleSink sink { fps 1; connect minute; }\n}\n",
    );
    let out = rasl(&["--validate", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("Config valid: 2 nodes"));
    assert!(!text(&out.stderr).contains("Warning"));
}

#[test]
fn test_nodes_that_nothing_pulls_are_named_in_a_warning() {
    let path = config("undriven.conf", "graph {\n    node cron lonely;\n}\n");
    let out = rasl(&["--validate", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0)); // it loads: the nodes just never run
    assert!(text(&out.stderr).contains("never run"));
}

#[test]
fn test_an_unknown_node_type_is_an_error() {
    let path = config("unknown.conf", "graph {\n    node NoSuchNode x;\n}\n");
    let out = rasl(&["--validate", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("Error loading config"));
}

#[test]
fn test_no_config_prints_the_help_and_fails() {
    let out = rasl(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("usage: rasl"));
}

#[test]
fn test_a_missing_config_file_fails() {
    let out = rasl(&["nothing.conf"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("Config file not found"));
}

#[test]
fn test_version_prints_and_exits_0() {
    let out = rasl(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).starts_with("rasl "));
}
