//! Port specifications and a node's set of them. A port of `graph/ports/`.
//!
//! Python's ports are also run-time objects holding buffers (`InputPort`, `OutputPort`,
//! `FrameBuffers`); here frames are shared copy-on-write, and reading and writing go
//! through [`crate::PortIo`], which the runtime implements.

pub mod group;
pub mod names;
pub mod spec;
