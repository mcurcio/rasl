//! The `rasl` application: loading a config into a runnable engine, and the command line. A
//! port of `src/rasl/app/` (stream S9).
//!
//! - [`engine`]: a config file as a [`rasl_runtime::Runtime`] ready to run, with its
//!   settings. The one place the crates are put together: the parity tracer uses it too.
//! - [`cli`]: the `rasl` command line (Python's `rasl.app.cli`): the composition root, which
//!   starts the runtime, the config reload (`rasl_config::reload`) and the web server.
//! - [`server`]: the web server (`/health`, the GraphQL API, the built web UI).
//! - [`healthcheck`]: the container's health check (`rasl-healthcheck`), which asks the
//!   server's `/health`.
//!
//! Not ported yet: viewing and editing the config through the server (the editor's part of
//! the GraphQL API answers as Python's does without a watched config), and profiling. The
//! command line accepts `--profile` and says so.

pub mod cli;
pub mod engine;
pub mod healthcheck;
pub mod server;
