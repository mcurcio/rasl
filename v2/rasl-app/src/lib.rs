//! The `rasl` application: loading a config into a runnable engine, and the command line. A
//! port of `src/rasl/app/` (stream S9).
//!
//! - [`engine`]: a config file as a [`rasl_runtime::Runtime`] ready to run, with its
//!   settings. The one place the crates are put together: the parity tracer uses it too.
//! - [`cli`]: the `rasl` command line (Python's `rasl.app.cli`).
//! - [`reload`]: reloading the config when its files change.
//!
//! Not ported yet: the web server (`/health`, the runtime GraphQL API, the editor API and the
//! static UI) and profiling. The command line accepts their options and says so.

pub mod cli;
pub mod engine;
pub mod reload;
