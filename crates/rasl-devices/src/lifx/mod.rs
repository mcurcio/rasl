//! LIFX lights over the LIFX LAN protocol. A port of `rasl.devices.lifx`.
//!
//! - [`LifxLanClient`] and [`parse_target_list`]: `LightSetColor` packets to one bulb.
//! - [`LifxSinkNode`] (`LifxSink`): a rate-driving sink sending HSBK rows to bulbs by address.

mod client;
mod node;
pub mod products;
pub mod version;

pub use client::{
    encode_set_color_packet, fix_source, parse_target_list, LifxEndpoint, LifxLanClient, SetColor,
    LIFX_DEFAULT_PORT,
};
pub use node::{LifxSinkConfig, LifxSinkNode};
