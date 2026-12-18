//! Config documents, and building a graph from them. A port of `src/rasl/config/` (stream S8),
//! with the editor (`edit.py`, `view.py`).
//!
//! - [`tree`]: a rendered config (directives, values, where each is written, diagnostics).
//! - [`load`]: config files loaded through knobly (with `reload`'s watch adapter, the only
//!   modules that name knobly), and the graph files shipped with rasl.
//! - [`error`]: [`ConfigError`], placed on a directive, a value or the whole config, and
//!   printed as knobly prints a diagnostic.
//! - [`document`]: values as rasl reads them (`arg_text`, `scalar`) and a directive's origin.
//! - [`structure`]: the one reader of graph lines and of the names they write.
//! - [`expand`]: the running graph as the plan nodes it runs (graph types expanded).
//! - [`connect`]: `connect` lines parsed, and resolved to edges through a scope.
//! - [`node_directive`]: a `node` line as its registered type and settings.
//! - [`build`]: a rendered config as an execution plan.
//! - [`settings`]: the `ui` and `runtime` blocks.
//! - [`frames`]: the included files an editor draws around their nodes.
//! - [`written`]: the config as written, for the editor: knobly's editable graph, its lines'
//!   statements, the lock rule and saving (the third module that names knobly).
//! - [`view`]: the graph as the files write it (Python's `rasl.config.view`).
//! - [`edit`]: edit batches written to the files, and Authoring, which saves them and has
//!   the config's watch look at once (Python's `rasl.config.edit`).
//! - [`reload`]: Applying: a change to the files, seen by knobly's watch, taken to the
//!   running show, reported as change events and STATUS.

pub mod build;
pub mod connect;
mod diff;
pub mod document;
pub mod edit;
pub mod error;
pub mod expand;
pub mod frames;
pub mod load;
pub mod node_directive;
mod py;
pub mod reload;
pub mod settings;
pub mod structure;
pub mod tree;
pub mod view;
pub mod written;

pub use build::{build, build_plan, load_config, parse_config, Built};
pub use error::{config_error, config_warning, ConfigError};
pub use load::{
    load_document, load_files, parse_document, FilesVersion, Load, LoadError, ReadError,
};
pub use rasl_graph::ConfigValue;
pub use tree::{Directive, Rendered, Value};
