//! DDP (Distributed Display Protocol): pixel data to LED controllers over UDP. A port of
//! `rasl.devices.ddp`.
//!
//! - [`DdpClient`]: the packets (10-byte header, at most 1440 data bytes each).
//! - [`DdpSinkNode`] (`DdpSink`): a rate-driving sink that sends its input each pull.
//!
//! Protocol reference: <http://www.3waylabs.com/ddp/>

mod client;
mod sink;

pub use client::{
    encode_header, DdpClient, DDP_DATATYPE_RGB, DDP_DEFAULT_DEST_ID, DDP_HEADER_LEN,
    DDP_MAX_DATALEN, DDP_PORT, DDP_PUSH, DDP_VER1,
};
pub use sink::{DdpSinkConfig, DdpSinkNode};
