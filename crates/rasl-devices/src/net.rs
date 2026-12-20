//! Where device packets go: the network, or a recorder that keeps them off it.
//!
//! Every device sends through [`UdpOut`] (DDP, Govee, LIFX) or a [`crate::sacn::transport`]
//! sender, and every sACN receiver is opened through this module. Normally that is a real
//! socket. With [`set_offline`] it is an [`Offline`] network instead, for the parity tracer
//! (Python's `tools/parity/trace.py` patches the same places): every packet is handed to a
//! [`PacketTap`] and nothing leaves the process, sACN's CID and LIFX's source id are fixed,
//! and sACN receivers are opened without a socket so the caller can feed them packets
//! ([`Offline::receivers`]).
//!
//! The setting is process-wide, like the sockets it replaces: set it before the nodes start
//! and clear it after they stop.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::sacn::protocol::Cid;
use crate::sacn::transport::SacnReceiver;

/// Receives every packet a device sends while offline.
pub trait PacketTap: Send + Sync {
    /// `data` was sent over `proto` (`"udp"` or `"tcp"`) to `dest`.
    fn sent(&self, proto: &'static str, dest: SocketAddr, data: &[u8]);
}

/// A network that records instead of sending (see the module docs).
pub struct Offline {
    tap: Arc<dyn PacketTap>,
    /// The CID every sACN sender and receiver uses (random in a real run).
    pub sacn_cid: Cid,
    /// The source id every LIFX client uses (random in a real run).
    pub lifx_source: u32,
    receivers: Mutex<Vec<Weak<SacnReceiver>>>,
}

impl std::fmt::Debug for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Offline")
            .field("sacn_cid", &self.sacn_cid)
            .field("lifx_source", &self.lifx_source)
            .finish_non_exhaustive()
    }
}

impl Offline {
    /// An offline network handing packets to `tap`, with these fixed ids.
    pub fn new(tap: Arc<dyn PacketTap>, sacn_cid: Cid, lifx_source: u32) -> Self {
        Self {
            tap,
            sacn_cid,
            lifx_source,
            receivers: Mutex::new(Vec::new()),
        }
    }

    /// Record a packet.
    pub fn sent(&self, proto: &'static str, dest: SocketAddr, data: &[u8]) {
        self.tap.sent(proto, dest, data);
    }

    /// The sACN receivers opened while offline that are still open, in the order opened.
    pub fn receivers(&self) -> Vec<Arc<SacnReceiver>> {
        let mut list = self.receivers.lock().expect("receivers lock");
        list.retain(|r| r.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    }

    pub(crate) fn add_receiver(&self, receiver: &Arc<SacnReceiver>) {
        self.receivers
            .lock()
            .expect("receivers lock")
            .push(Arc::downgrade(receiver));
    }
}

static OFFLINE: RwLock<Option<Arc<Offline>>> = RwLock::new(None);

/// Send every device's packets to `offline` from now on, or (with `None`) to the network
/// again. Sockets already open keep where they were opened to.
pub fn set_offline(offline: Option<Arc<Offline>>) {
    *OFFLINE.write().expect("offline lock") = offline;
}

/// The offline network, if one is set.
pub fn offline() -> Option<Arc<Offline>> {
    OFFLINE.read().expect("offline lock").clone()
}

/// A UDP socket connected to one device, or the offline recorder standing in for it.
#[derive(Debug)]
pub enum UdpOut {
    /// A real, non-blocking socket.
    Socket(UdpSocket),
    /// Packets go to the offline recorder, addressed to `peer`.
    Offline {
        /// The recorder.
        offline: Arc<Offline>,
        /// Where packets are addressed.
        peer: SocketAddr,
    },
}

impl UdpOut {
    /// A non-blocking socket on an ephemeral port connected to `peer`, or the offline
    /// recorder if one is set.
    ///
    /// # Errors
    /// If the socket cannot be opened or connected.
    pub fn connect(peer: SocketAddr) -> io::Result<Self> {
        if let Some(offline) = offline() {
            return Ok(Self::Offline { offline, peer });
        }
        let any: SocketAddr = if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()
        .expect("literal");
        let socket = UdpSocket::bind(any)?;
        socket.connect(peer)?;
        socket.set_nonblocking(true)?;
        Ok(Self::Socket(socket))
    }

    /// Send one datagram to the connected peer.
    ///
    /// # Errors
    /// What the socket reports (`WouldBlock` for a full buffer).
    pub fn send(&self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::Socket(s) => s.send(data),
            Self::Offline { offline, peer } => {
                offline.sent("udp", *peer, data);
                Ok(data.len())
            }
        }
    }

    /// Send one datagram to `addr`.
    ///
    /// # Errors
    /// What the socket reports (`WouldBlock` for a full buffer).
    pub fn send_to(&self, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
        match self {
            Self::Socket(s) => s.send_to(data, addr),
            Self::Offline { offline, .. } => {
                offline.sent("udp", addr, data);
                Ok(data.len())
            }
        }
    }

    /// The socket's pending error, if any (never one offline).
    ///
    /// # Errors
    /// If the socket cannot be asked.
    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        match self {
            Self::Socket(s) => s.take_error(),
            Self::Offline { .. } => Ok(None),
        }
    }

    /// The local address (an error offline: there is no socket).
    ///
    /// # Errors
    /// Offline, or if the socket cannot be asked.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Socket(s) => s.local_addr(),
            Self::Offline { .. } => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "offline: no local socket",
            )),
        }
    }

    /// Set the socket blocking or not (nothing offline).
    ///
    /// # Errors
    /// If the socket refuses it.
    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Self::Socket(s) => s.set_nonblocking(nonblocking),
            Self::Offline { .. } => Ok(()),
        }
    }
}

/// An sACN sender's socket while offline: packets go to the recorder.
pub(crate) struct OfflineSendSocket(pub(crate) Arc<Offline>);

impl crate::sacn::transport::SendSocket for OfflineSendSocket {
    fn send_to(&self, packet: &[u8], addr: SocketAddr) -> io::Result<usize> {
        self.0.sent("udp", addr, packet);
        Ok(packet.len())
    }
    fn set_multicast_ttl(&self, _ttl: u32) -> io::Result<()> {
        Ok(())
    }
}

/// An sACN receiver's group membership while offline: joining and leaving always succeed.
pub(crate) struct OfflineMembership;

impl crate::sacn::transport::Membership for OfflineMembership {
    fn join(&self, _group: std::net::Ipv4Addr) -> io::Result<()> {
        Ok(())
    }
    fn leave(&self, _group: std::net::Ipv4Addr) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Kept(Mutex<Vec<(&'static str, SocketAddr, Vec<u8>)>>);

    impl PacketTap for Kept {
        fn sent(&self, proto: &'static str, dest: SocketAddr, data: &[u8]) {
            self.0.lock().unwrap().push((proto, dest, data.to_vec()));
        }
    }

    #[test]
    fn offline_udp_records_what_is_sent_to_the_peer() {
        let kept = Arc::new(Kept::default());
        let offline = Arc::new(Offline::new(kept.clone(), [7; 16], 42));
        let peer: SocketAddr = "10.0.0.9:4048".parse().unwrap();
        let out = UdpOut::Offline { offline, peer };
        assert_eq!(out.send(b"abc").unwrap(), 3);
        assert_eq!(
            *kept.0.lock().unwrap(),
            vec![("udp", peer, b"abc".to_vec())]
        );
        assert!(out.local_addr().is_err());
    }
}
