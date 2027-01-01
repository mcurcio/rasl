//! The `rasl` command line. A port of `rasl/app/cli.py`.
//!
//! ```text
//! rasl CONFIG                 run the config until SIGINT or SIGTERM
//! rasl CONFIG --validate      load it, print the node count and order, and exit
//! rasl CONFIG --describe      print the graph as JSON and exit (logs go to stderr)
//! ```
//!
//! `--api-port`, `--api-host`, `--no-watch` and `--profile` are accepted as Python accepts
//! them. The config is reloaded when its files change ([`rasl_config::reload`]) unless
//! `--no-watch`. The web server ([`crate::server`]) runs on `--api-host` and `--api-port`, or
//! without `--api-port` on the config's `ui` block's host and port; with neither, none runs.
//! Profiling is not ported yet: `--profile` logs a warning.
//!
//! The web UI's files are served from `RASL_UI_DIR` when it is set (the container image sets
//! it), else from [`crate::server::default_ui_dir`]. `--version` prints the release version the
//! binary was built with (`RASL_VERSION` at build time; the container image passes its
//! `VERSION`), else the crate's version. Log lines carry colours only when their stream is a
//! terminal and `NO_COLOR` is unset.
//!
//! On SIGINT or SIGTERM the run stops at the next tick boundary, then stops every node and
//! closes every resource. Python cancels its task group instead, mid-tick if need be.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rasl_config::edit::Authoring;
use rasl_config::reload::{applying, watch_files, Applying, Changes, Status, Watching};

use rasl_nodes::recorder::folder::{recordings_dir, RECORDINGS_DIR};

use crate::engine::Engine;

/// The version `--version` prints: the release version this binary was built with
/// (`RASL_VERSION` in the build's environment), else the crate's version.
pub const VERSION: &str = match option_env!("RASL_VERSION") {
    Some(release) if !release.is_empty() => release,
    _ => env!("CARGO_PKG_VERSION"),
};

/// The environment variable naming the directory of the built web UI's files.
pub const UI_DIR_ENV: &str = "RASL_UI_DIR";

/// The command line, parsed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    /// The config file.
    pub config: Option<PathBuf>,
    /// Load the config, report, and exit.
    pub validate: bool,
    /// Print the graph as JSON and exit.
    pub describe: bool,
    /// Serve the web API on this port.
    pub api_port: Option<u16>,
    /// The web API's address.
    pub api_host: String,
    /// Do not reload the config when its files change.
    pub no_watch: bool,
    /// Profile graph execution.
    pub profile: bool,
}

/// What parsing the command line asks for instead of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// Print this to stdout and exit 0 (`--help`, `--version`).
    Print(String),
    /// Print this usage error to stderr and exit 2 (argparse's code).
    Usage(String),
}

const HELP: &str =
    "usage: rasl [-h] [-v] [--validate] [--describe] [--api-port PORT] [--api-host HOST]
            [--no-watch] [--profile]
            [config]

RASL - Real-time Async Streaming for Lighting

positional arguments:
  config           Path to configuration file

options:
  -h, --help       show this help message and exit
  -v, --version    show program's version number and exit
  --validate       Validate config and exit without running
  --describe       Print graph structure as JSON and exit
  --api-port PORT  Start web API server on this port (e.g., 8080)
  --api-host HOST  Host for web API server (default: 127.0.0.1)
  --no-watch       Do not reload the config when its files change
  --profile        Enable detailed profiling of graph execution
";

/// Parse the arguments after the program name.
///
/// # Errors
/// [`Exit`] for `--help`, `--version` or a usage error.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, Exit> {
    let mut out = Args {
        api_host: "127.0.0.1".into(),
        ..Args::default()
    };
    let mut it = args.into_iter();
    let usage = |m: String| {
        Exit::Usage(format!(
            "{}rasl: error: {m}",
            &HELP[..HELP.find("\n\n").unwrap_or(0) + 1]
        ))
    };
    while let Some(arg) = it.next() {
        let arg = arg.to_string_lossy().into_owned();
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = |flag: &str| -> Result<String, Exit> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .map(|v| v.to_string_lossy().into_owned())
                    .ok_or_else(|| usage(format!("argument {flag}: expected one argument"))),
            }
        };
        match name.as_str() {
            "-h" | "--help" => return Err(Exit::Print(HELP.into())),
            "-v" | "--version" => return Err(Exit::Print(version_text(VERSION))),
            "--validate" => out.validate = true,
            "--describe" => out.describe = true,
            "--no-watch" => out.no_watch = true,
            "--profile" => out.profile = true,
            "--api-host" => out.api_host = value("--api-host HOST")?,
            "--api-port" => {
                let v = value("--api-port PORT")?;
                out.api_port = Some(v.parse().map_err(|_| {
                    usage(format!("argument --api-port: invalid int value: '{v}'"))
                })?);
            }
            s if s.starts_with('-') && s.len() > 1 => {
                return Err(usage(format!("unrecognized arguments: {s}")));
            }
            _ if out.config.is_none() => out.config = Some(PathBuf::from(arg)),
            _ => return Err(usage(format!("unrecognized arguments: {arg}"))),
        }
    }
    Ok(out)
}

/// What `--version` prints for `version`.
fn version_text(version: &str) -> String {
    format!("rasl {version}\n")
}

/// Where the built web UI's files are: `from_env` (the value of [`UI_DIR_ENV`]) when it is set
/// and not empty, else [`crate::server::default_ui_dir`].
pub fn ui_dir(from_env: Option<OsString>) -> PathBuf {
    from_env
        .filter(|dir| !dir.is_empty())
        .map_or_else(crate::server::default_ui_dir, PathBuf::from)
}

/// Whether log lines carry colours: only on a terminal, and never with `NO_COLOR` set to
/// anything but the empty string (<https://no-color.org>).
fn colours(terminal: bool, no_color: Option<OsString>) -> bool {
    terminal && no_color.is_none_or(|v| v.is_empty())
}

/// Log lines to stdout, or to stderr when stdout carries `--describe`'s JSON. `RUST_LOG`
/// filters them (default `info`). Plain text, without colours, unless the stream is a
/// terminal ([`colours`]).
fn init_logging(to_stderr: bool) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let terminal = if to_stderr {
        std::io::stderr().is_terminal()
    } else {
        std::io::stdout().is_terminal()
    };
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(colours(terminal, std::env::var_os("NO_COLOR")));
    let _ = if to_stderr {
        builder.with_writer(std::io::stderr).try_init()
    } else {
        builder.try_init()
    };
}

/// Run the command line on `args` (after the program name). Returns the exit code.
pub fn main(args: impl IntoIterator<Item = OsString>) -> i32 {
    let args = match parse(args) {
        Ok(a) => a,
        Err(Exit::Print(text)) => {
            print!("{text}");
            return 0;
        }
        Err(Exit::Usage(text)) => {
            eprintln!("{text}");
            return 2;
        }
    };
    init_logging(args.describe);

    let Some(config) = args.config.clone() else {
        print!("{HELP}");
        return 1;
    };
    if !config.exists() {
        tracing::error!(path = %config.display(), "config_not_found");
        eprintln!("Error: Config file not found: {}", config.display());
        return 1;
    }

    if let Some(folder) = recordings_dir().filter(|folder| is_within(folder, &config)) {
        eprintln!(
            "Error: {RECORDINGS_DIR} is {}, in the config file's own folder: recordings would be \
             kept, watched and copied with the config. Name a folder outside it",
            folder.display()
        );
        return 1;
    }

    tracing::info!(path = %config.display(), "loading_config");
    // The one decision point for --no-watch: a watched config starts from its watch's first
    // load, so a save made after it is seen however soon it comes
    let (first, watch) = if args.no_watch {
        (rasl_config::load_files(&config), None)
    } else {
        let (first, watch) = watch_files(&config);
        (first, Some(watch))
    };
    let engine = match Engine::of_load(&config, first) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!(error = %e, "config_error");
            eprintln!("Error loading config: {e}");
            return 1;
        }
    };
    let order = engine.order();
    tracing::info!(nodes = engine.nodes.len(), order = ?order, "config_loaded");

    // --validate before --describe, as Python checks them
    if args.validate {
        println!(
            "Config valid: {} nodes, order: {}",
            engine.nodes.len(),
            py_tuple(&order)
        );
        let undriven = match engine.undriven() {
            Ok(u) => u,
            Err(e) => {
                eprintln!("Error loading config: {e}");
                return 1;
            }
        };
        if !undriven.is_empty() {
            eprintln!(
                "Warning: nothing pulls these nodes, so they will never run (no node that drives \
                 the graph at a rate is downstream of them): {}",
                undriven.join(", ")
            );
        }
        for input in engine.unheard(&undriven) {
            eprintln!(
                "Warning: '{}' only listens, so its input '{}' will stay empty: nothing runs '{}', \
                 which feeds it",
                input.listener, input.port, input.source
            );
        }
        return 0;
    }

    if args.describe {
        match serde_json::to_string_pretty(&engine.description) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("Error: {e}");
                return 1;
            }
        }
        return 0;
    }

    // --api-port wins over the whole ui block; --api-host alone does nothing
    let api = args
        .api_port
        .map(|port| (args.api_host.clone(), port))
        .or_else(|| {
            engine
                .ui
                .enabled
                .then(|| (engine.ui.host.clone(), engine.ui.port))
        });

    // Worked out while the engine still holds its node objects
    let graph = match engine.running() {
        Ok(running) => Arc::new(running),
        Err(e) => {
            tracing::error!(error = %e, "config_error");
            eprintln!("Error loading config: {e}");
            return 1;
        }
    };
    let started = watch.map(|watch| (engine.started(Arc::clone(&graph)), watch));
    let fixed = Status {
        watching: None,
        files: Some(engine.version.clone()),
        running: engine.version.clone(),
        last_reload: None,
        restart_changes: Vec::new(),
        graph,
        settled: true,
    };
    let (runtime, updater) = match engine.into_runtime(None, rasl_runtime::ShowMode::default()) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "config_error");
            eprintln!("Error loading config: {e}");
            return 1;
        }
    };
    // Applying fed by the config's watch, or a STATUS that never changes. Under
    // `--no-watch` the updater is dropped: nothing in this process can update the show
    let (watched, changes) = match started {
        Some((started, watch)) => {
            let Applying {
                changes,
                watch: step,
                reload,
            } = applying(started, updater);
            (Some((reload, watch.feed(step))), changes)
        }
        None => {
            drop(updater);
            (None, Changes::fixed(fixed))
        }
    };
    let (reload, watching) = watched.unzip();

    if args.profile {
        tracing::warn!(
            "profiling is not ported to the Rust runtime yet (rasl-s7p); running without it"
        );
    }

    // Also looks every maths function up now, so no colour conversion on the show thread runs
    // dlsym
    if let Some(why) = rasl_color::maths_drift() {
        tracing::warn!(
            reason = %why,
            "colour maths differ from the parity reference (x86_64, {}): colours may differ from Python's by 5e-4 or more",
            rasl_color::REFERENCE_LIBC
        );
    }
    tracing::info!("starting_scheduler");
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Runtime error: {e}");
            return 1;
        }
    };
    let authoring = watching.as_ref().map(Watching::authoring);
    let ui = ui_dir(std::env::var_os(UI_DIR_ENV));
    let code = rt.block_on(run_until_signal(
        runtime, reload, changes, authoring, api, ui,
    ));
    // Closes knobly's watch without waiting for its thread, which may be blocked reading a
    // hung network share
    if let Some(watching) = watching {
        watching.close();
    }
    // A device's host lookup runs getaddrinfo on a blocking thread that cannot be cancelled;
    // during a DNS outage it can hang for the resolver's timeout. Don't let it hold up exit.
    rt.shutdown_timeout(SHUTDOWN_WAIT);
    tracing::info!("shutdown_complete");
    code
}

/// The editor's preview service, when it started. One that cannot start is logged and the
/// show is served without it: `previewFrames` is then refused as under `--no-watch`, and
/// the show and the editor's other parts run as usual.
fn started_preview(
    started: std::io::Result<rasl_preview::PreviewService>,
) -> Option<Arc<rasl_preview::PreviewService>> {
    match started {
        Ok(service) => Some(Arc::new(service)),
        Err(e) => {
            tracing::error!(error = %e, "preview_start_error");
            eprintln!("Warning: the editor's preview cannot start, so it is off: {e}");
            None
        }
    }
}

/// How long exit waits for the runtime's blocking threads (a hung host lookup) after every
/// node has stopped.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether `folder` is the folder the file `config` is in, or is inside it. One that does not
/// exist yet is in neither.
fn is_within(folder: &Path, config: &Path) -> bool {
    match (folder.canonicalize(), config.canonicalize()) {
        (Ok(folder), Ok(config)) => config.parent().is_some_and(|dir| folder.starts_with(dir)),
        _ => false,
    }
}

/// The reload task of a watched config ([`Applying`]'s `reload`).
type Reload = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;

/// Run until SIGINT or SIGTERM, then stop every node (at a tick boundary) and close every
/// resource. With `reload`, apply each load the config's watch hands over; with `api`,
/// serve the web server on that host and port, reading `changes`, editing and previewing
/// the config through `authoring` (a watched config's; the preview service starts here, and
/// one that cannot start is left off) and serving the web UI's files from `ui`; one
/// that cannot listen there ends the run before it starts (exit code 1).
async fn run_until_signal(
    mut runtime: rasl_runtime::Runtime,
    reload: Option<Reload>,
    changes: Changes,
    authoring: Option<Authoring>,
    api: Option<(String, u16)>,
    ui: PathBuf,
) -> i32 {
    let handle = runtime.handle();
    let server = match api {
        Some((host, port)) => match tokio::net::TcpListener::bind((host.as_str(), port)).await {
            Ok(listener) => {
                let mut state = crate::server::AppState::new(runtime.handle(), changes);
                if let Some(authoring) = authoring {
                    // The editor's preview of the watched files, on its own idle thread
                    let drafts = rasl_preview::SavedFiles {
                        root: authoring.path().to_path_buf(),
                    };
                    if let Some(service) =
                        started_preview(rasl_preview::PreviewService::start(Arc::new(drafts)))
                    {
                        state = state.with_preview(service);
                    }
                    state = state.with_authoring(authoring);
                }
                let router = crate::server::router(state, Some(&ui));
                tracing::info!(host, port, "starting_api_server");
                println!("Dashboard: http://{host}:{port}/");
                Some(tokio::spawn(crate::server::serve(
                    listener,
                    router,
                    std::future::pending(),
                )))
            }
            Err(e) => {
                tracing::error!(host, port, error = %e, "api_server_error");
                eprintln!("Error: the web server cannot listen on {host}:{port}: {e}");
                return 1;
            }
        },
        None => None,
    };
    let reload = reload.map(tokio::spawn);
    tokio::spawn(async move {
        wait_for_signal().await;
        handle.stop();
    });
    let result = runtime.run().await;
    if let Some(reload) = reload {
        reload.abort();
    }
    if let Some(server) = server {
        server.abort();
    }
    match result {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!(error = %e, "runtime_error");
            eprintln!("Runtime error: {e}");
            1
        }
    }
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!(signal = "SIGINT", "shutdown_signal_received");
            return;
        };
        let name = tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
        };
        tracing::info!(signal = name, "shutdown_signal_received");
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!(signal = "SIGINT", "shutdown_signal_received");
    }
}

/// A tuple of strings as Python prints it: `('a', 'b')`, `('a',)`, `()`.
fn py_tuple(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    if inner.len() == 1 {
        format!("({},)", inner[0])
    } else {
        format!("({})", inner.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, Exit> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    fn a_preview_that_cannot_start_is_served_without() {
        let refused = std::io::Error::other("no threads");
        assert!(started_preview(Err(refused)).is_none());
    }

    #[test]
    fn it_takes_a_config_and_the_flags_python_takes() {
        let a = args(&["c.conf", "--validate", "--api-port", "8081", "--no-watch"]).unwrap();
        assert_eq!(a.config, Some(PathBuf::from("c.conf")));
        assert!(a.validate && a.no_watch && !a.describe);
        assert_eq!(a.api_port, Some(8081));
        assert_eq!(a.api_host, "127.0.0.1");
        assert_eq!(args(&["--api-host=0.0.0.0"]).unwrap().api_host, "0.0.0.0");
    }

    #[test]
    fn a_bad_port_or_an_unknown_flag_is_a_usage_error() {
        assert!(
            matches!(args(&["--api-port", "x"]), Err(Exit::Usage(m)) if m.contains("invalid int value: 'x'"))
        );
        assert!(
            matches!(args(&["--nope"]), Err(Exit::Usage(m)) if m.contains("unrecognized arguments: --nope"))
        );
        assert!(matches!(args(&["a", "b"]), Err(Exit::Usage(_))));
    }

    #[test]
    fn help_and_version_print() {
        assert!(matches!(args(&["-h"]), Err(Exit::Print(t)) if t.starts_with("usage: rasl")));
        assert!(matches!(args(&["--version"]), Err(Exit::Print(t)) if t.starts_with("rasl ")));
    }

    #[test]
    fn version_prints_the_release_version_it_was_built_with() {
        assert_eq!(version_text("0.3.0-alpha.2"), "rasl 0.3.0-alpha.2\n");
        let expected = option_env!("RASL_VERSION")
            .filter(|v| !v.is_empty())
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        assert_eq!(VERSION, expected);
    }

    #[test]
    fn the_ui_dir_comes_from_the_environment_else_the_checkout() {
        assert_eq!(
            ui_dir(Some("/usr/share/rasl/ui".into())),
            PathBuf::from("/usr/share/rasl/ui")
        );
        assert_eq!(ui_dir(None), crate::server::default_ui_dir());
        assert_eq!(ui_dir(Some("".into())), crate::server::default_ui_dir());
    }

    #[test]
    fn log_lines_are_coloured_only_on_a_terminal_without_no_color() {
        assert!(colours(true, None));
        assert!(colours(true, Some("".into())));
        assert!(!colours(true, Some("1".into())));
        assert!(!colours(false, None));
    }

    #[test]
    fn python_tuples_quote_each_item() {
        assert_eq!(py_tuple(&["a".into(), "b".into()]), "('a', 'b')");
        assert_eq!(py_tuple(&["a".into()]), "('a',)");
        assert_eq!(py_tuple(&[]), "()");
    }
}
