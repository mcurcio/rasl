//! [`GoveeLightClient`]: `colorwc` datagrams to one Govee device. A port of
//! `rasl/devices/govee/client.py` (PR 32).
//!
//! Each command is one JSON datagram with no framing, sent to the device's control port.
//! Devices answer queries on the host's port 4002, not the sender's; `colorwc` has no
//! answer, so the client listens for nothing. UDP reports a failure only on a later send
//! (an ICMP "port unreachable" arrives after the datagram left), so an error taken with
//! [`GoveeLightClient::take_error`] may belong to an earlier datagram.

use crate::net::UdpOut;
use std::io;

/// The UDP port a Govee device takes commands on.
pub const DEFAULT_GOVEE_PORT: u16 = 4003;

/// One `colorwc` datagram setting the whole light to an RGB colour:
/// `{"msg":{"cmd":"colorwc","data":{"color":{"r":R,"g":G,"b":B},"colorTemInKelvin":0}}}`.
/// A colour temperature of 0 tells the device to show the RGB colour.
///
/// # Errors
/// A component outside 0..255, with Python's message.
pub fn encode_colorwc(r: i64, g: i64, b: i64) -> Result<Vec<u8>, String> {
    for (name, value) in [("r", r), ("g", g), ("b", b)] {
        if !(0..=255).contains(&value) {
            return Err(format!("{name}={value} is outside 0..255"));
        }
    }
    Ok(format!(
        r#"{{"msg":{{"cmd":"colorwc","data":{{"color":{{"r":{r},"g":{g},"b":{b}}},"colorTemInKelvin":0}}}}}}"#
    )
    .into_bytes())
}

/// Sends `colorwc` datagrams to one device's control port without blocking.
#[derive(Debug)]
pub struct GoveeLightClient {
    host: String,
    port: u16,
    socket: Option<UdpOut>,
    error: Option<io::Error>,
}

impl GoveeLightClient {
    /// A client for the device at `host` (an IPv4 address or host name) and UDP `port`.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            socket: None,
            error: None,
        }
    }

    /// Open a non-blocking UDP socket connected to the device, resolving a host name once.
    /// Sends nothing.
    ///
    /// # Errors
    /// The host does not resolve, or the socket cannot be opened or connected (no route).
    pub async fn start(&mut self) -> io::Result<()> {
        let addr = crate::common::resolve(&self.host, self.port).await?;
        self.start_at(addr)
    }

    /// Open (or reopen) the non-blocking UDP socket connected to `addr`, an address the
    /// caller looked up. Sends nothing.
    ///
    /// # Errors
    /// The socket cannot be opened or connected (no route).
    pub fn start_at(&mut self, addr: std::net::SocketAddr) -> io::Result<()> {
        self.socket = Some(UdpOut::connect(addr)?);
        self.error = None;
        Ok(())
    }

    /// Whether a socket is open.
    pub fn is_started(&self) -> bool {
        self.socket.is_some()
    }

    /// Close the socket. Closing twice, or before `start`, does nothing.
    pub fn close(&mut self) {
        self.socket = None;
    }

    /// Send one `colorwc` datagram without blocking.
    ///
    /// Returns `Ok(true)` when the datagram was handed to the socket, or the socket
    /// reported an error (kept for [`GoveeLightClient::take_error`], as asyncio hands it
    /// to `error_received`); `Ok(false)` when the send buffer is full, so this one is
    /// dropped rather than queued.
    ///
    /// # Errors
    /// The client is not started, or a component is outside 0..255.
    pub fn send_color(&mut self, r: i64, g: i64, b: i64) -> Result<bool, String> {
        let datagram = encode_colorwc(r, g, b)?;
        self.send_datagram(&datagram)
    }

    /// Send one datagram as it is, without blocking; returns as [`GoveeLightClient::send_color`].
    ///
    /// # Errors
    /// The client is not started.
    pub fn send_datagram(&mut self, datagram: &[u8]) -> Result<bool, String> {
        let Some(socket) = &self.socket else {
            return Err("GoveeLightClient is not started".into());
        };
        match socket.send(datagram) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => {
                self.error = Some(e);
                Ok(true)
            }
        }
    }

    /// The socket's last error since the previous call, or `None`; clears it. A failed
    /// send and an ICMP error about an earlier datagram (such as `ConnectionRefused` when
    /// nothing listens on the device's port) both land here.
    pub fn take_error(&mut self) -> Option<io::Error> {
        if let Some(e) = self.error.take() {
            return Some(e);
        }
        self.socket
            .as_ref()
            .and_then(|s| s.take_error().ok().flatten())
    }
}

#[cfg(test)]
mod tests;
