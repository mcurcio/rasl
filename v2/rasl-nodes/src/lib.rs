//! The shipped processing nodes. A port of `src/rasl/nodes/` (streams S5a and S5b).
//!
//! Every node registers by its Python type name ([`rasl_graph::register_node!`]), so linking
//! this crate makes them all available to the config layer.

pub mod base;
pub mod color;
pub mod debug;
pub mod literal;
