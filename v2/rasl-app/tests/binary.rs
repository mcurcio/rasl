//! The `rasl` binary itself: `--validate` prints what Python prints for the shipped configs,
//! a run stops cleanly on SIGTERM, and a run that asks for the web server is refused unless
//! `--headless` says to run without it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rasl() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rasl"));
    cmd.env("RUST_LOG", "off").current_dir(root());
    cmd
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn test_validate_prints_what_python_prints_for_the_shipped_configs() {
    for name in ["family_room", "hyperhdr", "virtual"] {
        let out = rasl()
            .args([&format!("{name}.conf"), "--validate"])
            .output()
            .expect("rasl runs");
        assert_eq!(out.status.code(), Some(0), "{name}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            fixture(&format!("{name}.validate.stdout")),
            "{name}: stdout"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            fixture(&format!("{name}.validate.stderr")),
            "{name}: stderr"
        );
    }
}

#[test]
fn test_a_missing_config_fails() {
    let out = rasl().arg("no_such.conf").output().expect("rasl runs");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Config file not found"));
}

#[test]
fn test_a_run_that_asks_for_the_web_server_is_refused_without_headless() {
    // family_room.conf has a ui block
    let out = rasl().arg("family_room.conf").output().expect("rasl runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--headless"));
    let out = rasl()
        .args(["virtual.conf", "--api-port", "8089"])
        .output()
        .expect("rasl runs");
    assert_eq!(out.status.code(), Some(2));
}

#[cfg(unix)]
fn run_then_sigterm(args: &[&str]) -> Option<i32> {
    let mut child = rasl()
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        child.try_wait().expect("wait").is_none(),
        "rasl exited before SIGTERM"
    );
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return status.code();
        }
        assert!(
            Instant::now() < deadline,
            "rasl did not stop within 10 s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn test_a_run_stops_cleanly_on_sigterm() {
    assert_eq!(run_then_sigterm(&["virtual.conf"]), Some(0));
    assert_eq!(
        run_then_sigterm(&["virtual.conf", "--api-port", "8089", "--headless"]),
        Some(0)
    );
}

/// The text of `path`, or "" while it does not exist.
#[cfg(unix)]
fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Wait up to 10 s for `path` to hold `needle` `count` times.
#[cfg(unix)]
fn wait_for(path: &Path, needle: &str, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while text(path).matches(needle).count() < count {
        assert!(
            Instant::now() < deadline,
            "no {needle} ({count}) in:\n{}",
            text(path)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A run reloads when its config changes; a reload that fails on a new include keeps
/// watching that include, so fixing it reloads.
#[cfg(unix)]
#[test]
fn test_a_run_reloads_when_a_broken_new_include_is_fixed() {
    let dir = std::env::temp_dir().join(format!("rasl-watch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.conf");
    let graph = "graph {\n    node literal a matrix [[1.0]];\n    node ConsoleSink out { fps 1; connect a; }\n}\n";
    std::fs::write(&main, graph).unwrap();
    let log = dir.join("log.txt");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rasl"))
        .arg(&main)
        .env("RUST_LOG", "rasl_app=info")
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    wait_for(&log, "starting_scheduler", 1);
    std::thread::sleep(Duration::from_millis(700));
    let include = dir.join("new.conf");
    std::fs::write(&include, "graph { node literal b matrix [[2.0]; }\n").unwrap();
    std::fs::write(&main, format!("{graph}@include \"new.conf\";\n")).unwrap();
    wait_for(&log, "config_reload_failed", 1);
    // Only the include changes: the fix is seen because the failed load read it
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(&include, "graph { node literal b matrix [[2.0]]; }\n").unwrap();
    wait_for(&log, "added node", 1);
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).unwrap();
}
