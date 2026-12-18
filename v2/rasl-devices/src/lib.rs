//! Device nodes and clients: DDP, sACN, Govee, LIFX, Home Assistant over MQTT. A port of `src/rasl/devices/` (stream S6).
//!
//! Each protocol is a module with the same split as Python: a codec or client that knows the
//! wire format and nothing about the graph, and a node that reads its input port and hands
//! the client bytes. No socket is touched on the show thread (owner, 2026-12-17): a pull
//! copies its frame into a mailbox and the node's sending task, or the shared sACN sender's,
//! sends it. [`net`] can take every device offline for the parity tracer; packets are then
//! recorded in pull order on the show thread instead.
//!
//! - [`ddp`]: `DdpSink` and the DDP client.
//! - [`sacn`]: `SacnUniverse` (sends and receives one universe), the E1.31 codec and source
//!   arbitration, and the shared receiver, sender and per-universe outputs.
//! - [`govee`]: `GoveeLight`, one `colorwc` JSON datagram per pull over UDP (as mcurcio/rasl
//!   PR 32 has it).
//! - [`lifx`]: `LifxSink` and the LIFX LAN `LightSetColor` packet.
//! - [`mqtt`]: rasl's one shared MQTT broker connection, set by its environment (no nodes), and
//!   [`homeassistant`]: `HassLight` and `HassBinarySensor`, entities in Home Assistant
//!   through its MQTT discovery.
//!
//! None of this has been run against real lights from the port: the tests check bytes on a
//! loopback socket.

pub mod check;
pub mod ddp;
pub mod govee;
pub mod homeassistant;
pub mod lifx;
pub mod mqtt;
pub mod net;
pub mod sacn;

mod common;

pub use common::SinkStats;
#[cfg(test)]
mod testutil;

/// Counts allocator calls, for the real-time tests (`allocations`); otherwise the system
/// allocator.
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: rasl_graph::testing::alloc::CountingAllocator =
    rasl_graph::testing::alloc::CountingAllocator;
