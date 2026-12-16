//! Config documents, and building a graph from them. A port of `src/rasl/config/` (stream S8),
//! without the editor (`edit.py`, `view.py`).
//!
//! - [`tree`]: a rendered config (directives, values, where each is written, diagnostics).
//! - [`load`]: config files loaded through knobly (the one module that names knobly), and the
//!   graph files shipped with rasl.
//! - [`error`]: [`ConfigError`], placed on a directive, a value or the whole config, and
//!   printed as knobly prints a diagnostic.
//! - [`document`]: values as rasl reads them (`arg_text`, `scalar`) and a directive's origin.
//! - [`structure`]: the one reader of graph lines and of the names they write.
//! - [`expand`]: the running graph as the plan nodes it runs (graph types expanded).
//! - [`connect`]: `connect` lines parsed, and resolved to edges through a scope.
//! - [`node_directive`]: a `node` line as its registered type and settings.
//! - [`settings`]: the `ui` and `runtime` blocks.
//! - [`frames`]: the included files an editor draws around their nodes.

// Python's config errors carry the whole story (places, both ends of a connection), and so
// do these; they are built once per failed load, never on a hot path.
#![allow(clippy::result_large_err)]

pub mod connect;
pub mod document;
pub mod error;
pub mod expand;
pub mod frames;
pub mod graph_shim;
pub mod load;
pub mod node_directive;
mod py;
pub mod settings;
pub mod structure;
pub mod tree;

pub use error::{config_error, config_warning, ConfigError};
pub use load::{load_document, parse_document, LoadError};
pub use rasl_graph::ConfigValue;
pub use tree::{Directive, Rendered, Value};
