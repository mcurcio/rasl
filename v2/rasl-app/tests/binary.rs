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
