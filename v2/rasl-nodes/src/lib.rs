//! The shipped processing nodes. A port of `src/rasl/nodes/` (streams S5a and S5b).
//!
//! Each node registers under its Python type name and aliases with
//! [`rasl_graph::register_node!`], reads the same settings as the Python `Config` class, and
//! ports its Python tests by name.

pub mod color;
pub mod debug;
pub mod effects;
pub mod literal;
pub mod support;
