//! Govee lights over the Govee LAN API (UDP), as mcurcio/rasl PR 32 has it. A port of
//! `rasl.devices.govee` on that branch.
//!
//! - [`GoveeLightClient`]: one `colorwc` JSON datagram per colour, to the device's control
//!   port (4003); nothing bound, nothing listened for.
//! - [`GoveeLightNode`] (`GoveeLight`): a rate-driving sink sending its input's one colour.

mod client;
mod node;
pub mod razer;
pub mod scan;

pub use client::{encode_colorwc, GoveeLightClient, DEFAULT_GOVEE_PORT};
pub use node::{GoveeLightConfig, GoveeLightNode};
