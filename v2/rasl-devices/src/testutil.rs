//! Loopback sockets standing in for devices, for the tests.

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

/// A UDP socket on 127.0.0.1 standing in for a device, with a one-second read timeout.
pub(crate) struct Device {
    pub sock: UdpSocket,
}

impl Device {
    /// A device on an ephemeral port.
    pub fn new() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind loopback");
        sock.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("timeout");
        Self { sock }
    }

    /// Its address.
    pub fn addr(&self) -> SocketAddr {
        self.sock.local_addr().expect("bound")
    }

    /// The next datagram.
    pub fn recv(&self) -> Vec<u8> {
        let mut buf = vec![0u8; 2048];
        let n = self.sock.recv(&mut buf).expect("a datagram within a second");
        buf.truncate(n);
        buf
    }

    /// `n` datagrams.
    pub fn recv_n(&self, n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|_| self.recv()).collect()
    }

    /// Every datagram that arrives within `wait`.
    pub fn drain(&self, wait: Duration) -> Vec<Vec<u8>> {
        std::thread::sleep(wait);
        self.sock.set_nonblocking(true).expect("nonblocking");
        let mut out = Vec::new();
        let mut buf = vec![0u8; 2048];
        while let Ok(n) = self.sock.recv(&mut buf) {
            out.push(buf[..n].to_vec());
        }
        self.sock.set_nonblocking(false).expect("blocking");
        out
    }
}

/// A UDP port on 127.0.0.1 that nothing listens on.
pub(crate) fn closed_port() -> u16 {
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind");
    sock.local_addr().expect("bound").port()
}
