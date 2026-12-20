//! The `rasl` binary itself: `--validate` prints what Python prints for the shipped configs,
//! a run stops cleanly on SIGTERM, and `--api-port` starts the web server (a port it cannot
//! listen on ends the run), `rasl-healthcheck` asks it for its health, the web UI is served
//! from `RASL_UI_DIR`, and log lines carry no colours when not on a terminal.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The example configs, where each run starts.
fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn rasl() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rasl"));
    cmd.env("RUST_LOG", "off").current_dir(examples());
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

/// A port nothing listens on now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free port")
}

#[test]
fn test_a_web_server_that_cannot_listen_ends_the_run() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = taken.local_addr().unwrap().port().to_string();
    let out = rasl()
        .args(["virtual.conf", "--api-port", &port])
        .output()
        .expect("rasl runs");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot listen"));
}

/// `GET /health` on `port`: the status line and body, once the server answers (within 10 s).
#[cfg(unix)]
fn health(port: u16) -> String {
    http(
        port,
        "GET /health HTTP/1.1\r\nHost: rasl\r\nConnection: close\r\n\r\n",
    )
}

/// A GraphQL query to `port` by POST: the status line and body, once the server answers
/// (within 10 s).
#[cfg(unix)]
fn graphql(port: u16, query: &str) -> String {
    let body = format!("{{\"query\": \"{query}\"}}");
    http(
        port,
        &format!(
            "POST /graphql HTTP/1.1\r\nHost: rasl\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// `request` sent to `port`: the status line and body, once the server answers (within
/// 10 s).
#[cfg(unix)]
fn http(port: u16, request: &str) -> String {
    use std::io::{Read, Write};
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            return response;
        }
        assert!(
            Instant::now() < deadline,
            "no web server on {port} within 10 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn test_api_port_serves_health_until_sigterm() {
    let port = free_port();
    let child = rasl()
        .args(["virtual.conf", "--api-port", &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    let response = health(port);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("\"status\":\"ok\""), "{response}");
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    let out = child.wait_with_output().expect("rasl stops");
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout)
        .contains(&format!("Dashboard: http://127.0.0.1:{port}/")));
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
        run_then_sigterm(&["virtual.conf", "--api-port", &free_port().to_string()]),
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
        .env("RUST_LOG", "rasl_app=info,rasl_config=info")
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

/// The web server sees each reload: a broken config is reported by `/health` (the graph
/// keeps running), and a fixed one that adds a node is in the `graph` query.
#[cfg(unix)]
#[test]
fn test_the_web_server_reports_each_reload() {
    let dir = std::env::temp_dir().join(format!("rasl-served-reload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.conf");
    let graph = |extra: &str| {
        format!(
            "graph {{\n    node literal a matrix [[1.0]];\n{extra}    \
             node ConsoleSink out {{ fps 20; connect a; }}\n}}\n"
        )
    };
    std::fs::write(&main, graph("")).unwrap();
    let port = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rasl"))
        .arg(&main)
        .args(["--api-port", &port.to_string()])
        .env("RUST_LOG", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    let first = health(port);
    assert!(first.contains("\"last_reload_ok\":null"), "{first}");
    // A later write gets a later modification time
    std::thread::sleep(Duration::from_millis(700));

    std::fs::write(&main, "graph { node literal a matrix [[1.0]; }\n").unwrap();
    let broken = until(|| health(port), |h| h.contains("\"last_reload_ok\":false"));
    assert!(broken.starts_with("HTTP/1.1 200"), "{broken}");
    assert!(broken.contains("\"status\":\"degraded\""), "{broken}");
    assert!(!broken.contains("\"last_reload_error\":null"), "{broken}");
    std::thread::sleep(Duration::from_millis(700));

    std::fs::write(&main, graph("    node literal b matrix [[2.0]];\n")).unwrap();
    let listed = until(
        || graphql(port, "{ graph { topologicalOrder } }"),
        |g| g.contains("\"b\""),
    );
    assert!(listed.contains("[\"a\",\"b\",\"out\"]"), "{listed}");
    let fixed = health(port);
    assert!(fixed.contains("\"last_reload_ok\":true"), "{fixed}");
    assert!(fixed.contains("\"status\":\"ok\""), "{fixed}");

    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ask `get` again until `done` holds of its answer (within 10 s); the answer.
#[cfg(unix)]
fn until(get: impl Fn() -> String, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let answer = get();
        if done(&answer) {
            return answer;
        }
        assert!(
            Instant::now() < deadline,
            "not within 10 s; last:\n{answer}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The editor through the real binary: `applyEdits` saves the watched config, answers the
/// saved files' version, and the run reloads them (Authoring has the watch look at once),
/// so the `graph` query lists the added node and `configGraph` reads the saved version.
#[cfg(unix)]
#[test]
fn test_an_applied_edit_is_saved_and_the_run_reloads_it() {
    let dir = std::env::temp_dir().join(format!("rasl-served-edit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.conf");
    std::fs::write(
        &main,
        "graph {\n    node literal a matrix [[1.0]];\n    node ConsoleSink out { fps 20; connect a; }\n}\n",
    )
    .unwrap();
    let port = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rasl"))
        .arg(&main)
        .args(["--api-port", &port.to_string()])
        .env("RUST_LOG", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    let version = || {
        let answer = graphql(port, "{ configGraph { version } }");
        let body: serde_json::Value =
            serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap();
        body["data"]["configGraph"]["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let before = version();
    let request = serde_json::json!({
        "query": "mutation($v: String!) { applyEdits(baseVersion: $v, edits: [\
                  { addNode: { type: \"literal\", id: \"b\", values: \"matrix [[2.0]]\" } }]) \
                  { ok version saved refused { message } } }",
        "variables": { "v": before },
    })
    .to_string();
    let answer = http(
        port,
        &format!(
            "POST /graphql HTTP/1.1\r\nHost: rasl\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{request}",
            request.len()
        ),
    );
    let body: serde_json::Value =
        serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap();
    let outcome = &body["data"]["applyEdits"];
    assert_eq!(outcome["ok"], true, "{body}");
    assert_eq!(
        outcome["saved"],
        serde_json::json!([main.to_string_lossy()]),
        "{body}"
    );
    assert_ne!(outcome["version"], serde_json::json!(before));
    assert!(text(&main).contains("node literal b matrix [[2.0]];"));

    let listed = until(
        || graphql(port, "{ graph { topologicalOrder } }"),
        |g| g.contains("\"b\""),
    );
    assert!(listed.contains("\"b\""), "{listed}");
    assert_eq!(serde_json::json!(version()), outcome["version"]);
    let health = health(port);
    assert!(health.contains("\"last_reload_ok\":true"), "{health}");

    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `rasl-healthcheck` with `RASL_PORT` set to `port`: its exit code and stderr.
fn healthcheck(port: u16) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rasl-healthcheck"))
        .env("RASL_PORT", port.to_string())
        .output()
        .expect("rasl-healthcheck runs");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The health check passes against a running server and fails with nothing listening; the
/// server serves the web UI from `RASL_UI_DIR`; log lines on a pipe are plain text.
#[cfg(unix)]
#[test]
fn test_the_container_settings() {
    let (code, stderr) = healthcheck(free_port());
    assert_eq!(code, Some(1));
    assert!(
        stderr.starts_with("rasl-healthcheck: http://127.0.0.1:"),
        "{stderr}"
    );

    let ui = std::env::temp_dir().join(format!("rasl-ui-dir-{}", std::process::id()));
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(ui.join("index.html"), "<div id=\"root\"></div>\n").unwrap();
    let port = free_port();
    let child = rasl()
        .args(["virtual.conf", "--api-port", &port.to_string()])
        .env("RUST_LOG", "info")
        .env_remove("NO_COLOR")
        .env("RASL_UI_DIR", &ui)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("rasl starts");
    let page = http(
        port,
        "GET / HTTP/1.1\r\nHost: rasl\r\nConnection: close\r\n\r\n",
    );
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("<div id=\"root\">"), "{page}");
    assert_eq!(healthcheck(port), (Some(0), String::new()));
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(killed.success());
    let out = child.wait_with_output().expect("rasl stops");
    std::fs::remove_dir_all(&ui).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("starting_scheduler"), "{stdout}");
    assert!(!stdout.contains('\x1b'), "colours on a pipe: {stdout:?}");
}
