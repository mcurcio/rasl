//! Ported from Python's `tests/config/test_settings.py` and the pure part of
//! `tests/config/test_frames.py`. Test names are Python's.
//!
//! Not ported here: `test_a_node_can_set_its_own_limit` (builds the real `ConsoleSink`), and
//! the frames tests that read frames through the editor's view (`describe_config`, not part
//! of the config stream).

mod common;

use common::tree;
use rasl_config::frames::{frame_id, frames_of};
use rasl_config::settings::{runtime_settings, ui_settings, RuntimeSettings, UiSettings};

// ── TestUi ──────────────────────────────────────────────────────────

#[test]
fn test_no_block_means_no_server_from_the_config() {
    assert_eq!(
        ui_settings(&tree("graph { }")).unwrap(),
        UiSettings::default()
    );
}

#[test]
fn test_host_and_port() {
    let t = tree("ui { host 0.0.0.0; port 9000; }\ngraph { }");
    assert_eq!(
        ui_settings(&t).unwrap(),
        UiSettings {
            enabled: true,
            host: "0.0.0.0".into(),
            port: 9000
        }
    );
}

#[test]
fn test_a_bad_port_is_a_located_error() {
    for port in ["\"abc\"", "0", "70000", "1 2"] {
        let t = tree(&format!("ui {{\n    port {port};\n}}\ngraph {{ }}"));
        let error = ui_settings(&t).unwrap_err();
        assert!(error.to_string().contains("'port'"), "{port}: {error}");
        assert_eq!(error.line, 2, "{port}");
    }
}

// ── TestRuntime ─────────────────────────────────────────────────────

#[test]
fn test_defaults_to_ten() {
    assert_eq!(
        runtime_settings(&tree("graph { }")).unwrap(),
        RuntimeSettings {
            max_consecutive_errors: 10,
            debug_frames: false,
            transition: rasl_units::Duration::from_seconds(0.0).unwrap(),
        }
    );
}

#[test]
fn test_a_limit_and_zero() {
    let t = tree("runtime { max_consecutive_errors 0; }\ngraph { }");
    assert_eq!(runtime_settings(&t).unwrap().max_consecutive_errors, 0);
}

#[test]
fn test_a_negative_limit_and_an_unknown_setting_are_errors() {
    let e =
        runtime_settings(&tree("runtime { max_consecutive_errors -1; }\ngraph { }")).unwrap_err();
    assert!(
        e.to_string()
            .contains("'max_consecutive_errors' must be a whole number 0 or more"),
        "{e}"
    );
    let e = runtime_settings(&tree("runtime { retries 3; }\ngraph { }")).unwrap_err();
    assert!(
        e.to_string().contains("Unknown runtime setting 'retries'"),
        "{e}"
    );
}

#[test]
fn test_debug_frames_is_off_unless_set_true() {
    assert!(!runtime_settings(&tree("graph { }")).unwrap().debug_frames);
    let t = tree("runtime { debug_frames true; }\ngraph { }");
    assert_eq!(
        runtime_settings(&t).unwrap(),
        RuntimeSettings {
            max_consecutive_errors: 10,
            debug_frames: true,
            transition: rasl_units::Duration::from_seconds(0.0).unwrap(),
        }
    );
    let e = runtime_settings(&tree("runtime { debug_frames yes; }\ngraph { }")).unwrap_err();
    assert!(
        e.to_string()
            .contains("'debug_frames' must be true or false, got 'yes'"),
        "{e}"
    );
}

// ── test_frames.py ──────────────────────────────────────────────────

#[test]
fn test_frames_of_lists_every_prefix_once_parents_first() {
    let chains: Vec<Vec<&str>> = vec![
        vec!["/c/b.conf", "/c/c.conf"],
        vec![],
        vec!["/c/a.conf"],
        vec!["/c/b.conf", "/c/c.conf"],
        vec!["/c/b.conf", "/c/d.conf"],
    ];
    let frames: Vec<(String, String, Option<String>)> = frames_of(&chains)
        .into_iter()
        .map(|f| (f.id, f.label, f.parent))
        .collect();
    let s = |x: &str| x.to_string();
    assert_eq!(
        frames,
        [
            (s("/c/b.conf"), s("b.conf"), None),
            (s("/c/b.conf|/c/c.conf"), s("c.conf"), Some(s("/c/b.conf"))),
            (s("/c/a.conf"), s("a.conf"), None),
            (s("/c/b.conf|/c/d.conf"), s("d.conf"), Some(s("/c/b.conf"))),
        ]
    );
    assert_eq!(frame_id::<&str>(&[]), None);
    assert_eq!(
        frame_id(&["/c/b.conf", "/c/c.conf"]).as_deref(),
        Some("/c/b.conf|/c/c.conf")
    );
}

#[test]
fn test_a_node_can_set_its_own_limit() {
    let plan = rasl_config::parse_config(
        "graph {\n    node TestDmx c { fps 1; max_consecutive_errors 3; }\n}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        plan.nodes().get("c").unwrap().max_consecutive_errors(),
        Some(3)
    );
}

#[test]
fn test_transition_is_a_duration_up_to_an_hour() {
    let seconds = |text: &str| runtime_settings(&tree(text)).unwrap().transition.seconds();
    assert_eq!(seconds("graph { }"), 0.0);
    assert_eq!(seconds("runtime { transition 500ms; }\ngraph { }"), 0.5);
    assert_eq!(seconds("runtime { transition 1h; }\ngraph { }"), 3600.0);
    for (bad, message) in [
        (
            "0.5",
            "'transition': a duration needs a unit, such as 0.5ms or 0.5s (got '0.5')",
        ),
        (
            "-1s",
            "'transition': a duration cannot be negative (got '-1s')",
        ),
        ("2hz", "'transition': a duration takes a time"),
        (
            "soon",
            "'transition': cannot read 'soon' as a number with a unit",
        ),
        ("61min", "'transition' must be at most 3600s, got '61min'"),
    ] {
        let e = runtime_settings(&tree(&format!(
            "runtime {{ transition {bad}; }}\ngraph {{ }}"
        )))
        .unwrap_err();
        assert!(e.to_string().contains(message), "{bad}: {e}");
    }
}

#[test]
fn test_the_transition_bound_is_the_runtimes() {
    assert_eq!(
        rasl_config::settings::MAX_TRANSITION_S,
        rasl_runtime::MAX_TRANSITION_S
    );
}
