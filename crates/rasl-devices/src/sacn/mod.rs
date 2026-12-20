//! sACN (E1.31, Streaming ACN). A port of `rasl.devices.sacn`.
//!
//! - [`SacnUniverseNode`] (`SacnUniverse`): one universe; sends it when its `dmx` input is
//!   wired and receives it when an output is.
//! - [`protocol`]: the E1.31 codec, sequence rule and source arbitration (pure).
//! - [`transport`]: the receiver, sender and per-universe outputs `SacnUniverse` nodes
//!   share through [`rasl_graph::Resources`].

pub mod protocol;
pub mod transport;
mod universe;

pub use universe::{
    plan_warnings, set_stamp_clock, SacnUniverseConfig, SacnUniverseNode, StampClock,
};
