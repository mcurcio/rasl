//! Device nodes and clients: DDP, sACN, Govee, LIFX. A port of `src/rasl/devices/` (stream S6).
//!
//! Each protocol is a module with the same split as Python: a codec or client that knows the
//! wire format and nothing about the graph, and a node that reads its input port and hands
//! the client bytes. Every send is non-blocking (`pull` is synchronous): a full socket buffer
//! drops the packet and counts it, never waits.
//!
//! - [`ddp`]: `DdpSink` and the DDP client.
//! - [`sacn`]: `SacnUniverse` (sends and receives one universe), the E1.31 codec and source
//!   arbitration, and the shared receiver, sender and per-universe outputs.
//! - [`govee`]: `GoveeLight`, one `colorwc` JSON datagram per pull over UDP (as mcurcio/rasl
//!   PR 32 has it).
//! - [`lifx`]: `LifxSink` and the LIFX LAN `LightSetColor` packet.
//!
//! None of this has been run against real lights from the port: the tests check bytes on a
//! loopback socket.

pub mod color;
pub mod ddp;
pub mod govee;
pub mod lifx;
pub mod net;
pub mod sacn;

mod common;
#[cfg(test)]
mod testutil;

pub use common::monotonic;
