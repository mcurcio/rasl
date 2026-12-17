//! [`DdpClient`]: DDP packets over UDP. A port of `rasl/devices/ddp/client.py`.

use std::io;
use std::net::SocketAddr;

use crate::net::UdpOut;

/// The UDP port DDP devices listen on.
pub const DDP_PORT: u16 = 4048;
/// Bytes in a DDP header (no timecode).
pub const DDP_HEADER_LEN: usize = 10;
/// Most data bytes per packet: 480 RGB pixels.
pub const DDP_MAX_DATALEN: usize = 1440;
/// Flags: version 1.
pub const DDP_VER1: u8 = 0x40;
/// Flags: push, display the data received so far.
pub const DDP_PUSH: u8 = 0x01;
/// Data type: RGB, 8 bits a channel (0x00 as real devices expect it).
pub const DDP_DATATYPE_RGB: u8 = 0x00;
/// The default output device id.
pub const DDP_DEFAULT_DEST_ID: u8 = 0x01;

/// One DDP header: flags, sequence (low 4 bits), data type, destination id, then the
/// data's byte offset (u32) and length (u16), big-endian (Python's `"!BBBBLH"`).
pub fn encode_header(
    flags: u8,
    sequence: u8,
    destination_id: u8,
    byte_offset: u32,
    data_len: u16,
) -> [u8; DDP_HEADER_LEN] {
    let mut h = [0u8; DDP_HEADER_LEN];
    h[0] = flags;
    h[1] = sequence & 0x0F;
    h[2] = DDP_DATATYPE_RGB;
    h[3] = destination_id;
    h[4..8].copy_from_slice(&byte_offset.to_be_bytes());
    h[8..10].copy_from_slice(&data_len.to_be_bytes());
    h
}

/// Sends pixel data to one device as DDP packets.
///
/// The address is resolved once, by the caller, not on every packet. Sequence numbers run
/// 1 to 15 and wrap, one per packet; only a frame's last packet carries the push flag
/// unless asked for on every packet.
#[derive(Debug)]
pub struct DdpClient {
    target: SocketAddr,
    destination_id: u8,
    socket: Option<UdpOut>,
    sequence: u8,
    packet: Vec<u8>,
}

impl DdpClient {
    /// A client for the device at `target`, not yet connected.
    pub fn new(target: SocketAddr) -> Self {
        Self::with_destination(target, DDP_DEFAULT_DEST_ID)
    }

    /// A client for output device `destination_id` at `target`.
    pub fn with_destination(target: SocketAddr, destination_id: u8) -> Self {
        Self {
            target,
            destination_id,
            socket: None,
            sequence: 0,
            packet: Vec::with_capacity(DDP_HEADER_LEN + DDP_MAX_DATALEN),
        }
    }

    /// Where packets go.
    pub fn target(&self) -> SocketAddr {
        self.target
    }

    /// Open the UDP socket (an ephemeral local port, `SO_REUSEADDR`), blocking or not.
    /// Opening twice keeps the socket and only sets the mode.
    ///
    /// # Errors
    /// If the socket cannot be opened.
    pub fn connect(&mut self, blocking: bool) -> io::Result<()> {
        if self.socket.is_none() {
            if let Some(offline) = crate::net::offline() {
                self.socket = Some(UdpOut::Offline {
                    offline,
                    peer: self.target,
                });
                return Ok(());
            }
            let domain = socket2::Domain::for_address(self.target);
            let sock =
                socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
            sock.set_reuse_address(true)?;
            let any: SocketAddr = if self.target.is_ipv4() {
                "0.0.0.0:0".parse().expect("literal")
            } else {
                "[::]:0".parse().expect("literal")
            };
            sock.bind(&any.into())?;
            self.socket = Some(UdpOut::Socket(sock.into()));
        }
        if let Some(sock) = &self.socket {
            sock.set_nonblocking(!blocking)?;
        }
        Ok(())
    }

    /// Close the socket. Closing twice does nothing.
    pub fn close(&mut self) {
        self.socket = None;
    }

    /// Whether the socket is open.
    pub fn is_connected(&self) -> bool {
        self.socket.is_some()
    }

    /// The local address packets leave from.
    ///
    /// # Errors
    /// If the client is not connected.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket()?.local_addr()
    }

    fn socket(&self) -> io::Result<&UdpOut> {
        self.socket.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "DDPClient not connected. Call connect() first.",
            )
        })
    }

    /// Send float levels: each clipped to 0..1 and sent as `v * 255` truncated (Python's
    /// `send` with a float array). The whole frame goes, one packet after another.
    ///
    /// # Errors
    /// If not connected, or a send fails (a full buffer of a blocking socket waits).
    pub fn send(&mut self, levels: &[f32]) -> io::Result<()> {
        let bytes: Vec<u8> = levels
            .iter()
            .map(|&v| crate::common::level_byte(v))
            .collect();
        self.send_bytes(&bytes)
    }

    /// Send bytes as they are, every packet (Python's `send` with a uint8 array).
    ///
    /// # Errors
    /// If not connected, or a send fails.
    pub fn send_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.socket()?;
        for (i, chunk) in bytes.chunks(DDP_MAX_DATALEN).enumerate() {
            let offset = i * DDP_MAX_DATALEN;
            let is_last = offset + chunk.len() >= bytes.len();
            self.send_packet(offset, chunk, is_last, false)?;
        }
        Ok(())
    }

    /// Send as many packets of `bytes`, from `start_offset`, as go without blocking.
    ///
    /// Returns the byte offset to resume from, or 0 when the frame went whole (or was
    /// empty, or `start_offset` is past its end). A full send buffer stops early.
    ///
    /// # Errors
    /// If not connected, or a send fails for any reason other than a full buffer.
    pub fn send_nonblocking(
        &mut self,
        bytes: &[u8],
        start_offset: usize,
        push_every_packet: bool,
    ) -> io::Result<usize> {
        self.socket()?;
        let total = bytes.len();
        let mut offset = start_offset;
        while offset < total {
            let end = (offset + DDP_MAX_DATALEN).min(total);
            let chunk = &bytes[offset..end];
            let is_last = end >= total;
            match self.send_packet(offset, chunk, is_last, push_every_packet) {
                Ok(()) => offset = end,
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    return Ok(offset)
                }
                Err(e) => return Err(e),
            }
        }
        Ok(0)
    }

    fn send_packet(
        &mut self,
        byte_offset: usize,
        data: &[u8],
        is_last: bool,
        push_every_packet: bool,
    ) -> io::Result<()> {
        // The sequence advances before the send, as Python's does, so a packet the
        // kernel refuses still uses its number
        self.sequence = (self.sequence % 15) + 1;
        let flags = DDP_VER1
            | if push_every_packet || is_last {
                DDP_PUSH
            } else {
                0
            };
        let header = encode_header(
            flags,
            self.sequence,
            self.destination_id,
            byte_offset as u32,
            data.len() as u16,
        );
        self.packet.clear();
        self.packet.extend_from_slice(&header);
        self.packet.extend_from_slice(data);
        let sock = self.socket.as_ref().expect("checked by the caller");
        sock.send_to(&self.packet, self.target).map(|_| ())
    }
}

#[cfg(test)]
mod tests;
