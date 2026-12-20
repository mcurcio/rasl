//! The LIFX capability check: GetVersion (type 32) asks a device its product id,
//! StateVersion (33) answers, and [`super::products`] says what the product can show.

use std::net::SocketAddr;

use super::products::product;
use crate::check::{Verdict, CHECK_TIMEOUT};

const GET_VERSION: u16 = 32;
const STATE_VERSION: u16 = 33;
const PROTOCOL_NUMBER: u16 = 0x400;
/// LIFX's vendor id.
pub const LIFX_VENDOR: u32 = 1;

/// A GetVersion packet (36 bytes, header only) to the bulb with `mac`, or every bulb at the
/// address (tagged), asking for a response.
pub fn encode_get_version(source_id: u32, sequence: u8, mac: Option<&[u8]>) -> Vec<u8> {
    let tagged: u16 = u16::from(mac.is_none_or(<[u8]>::is_empty));
    let frame_flags = (PROTOCOL_NUMBER & 0x0FFF) | (1 << 12) | (tagged << 13);
    let mut target = [0u8; 8];
    if let Some(mac) = mac {
        let n = mac.len().min(8);
        target[..n].copy_from_slice(&mac[..n]);
    }
    let mut out = Vec::with_capacity(36);
    out.extend_from_slice(&36u16.to_le_bytes());
    out.extend_from_slice(&frame_flags.to_le_bytes());
    out.extend_from_slice(&source_id.to_le_bytes());
    out.extend_from_slice(&target);
    out.extend_from_slice(&[0u8; 6]);
    out.push(1); // res_required
    out.push(sequence);
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&GET_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// The (vendor, product) of a StateVersion packet answering `source_id`, else `None`.
pub fn decode_state_version(packet: &[u8], source_id: u32) -> Option<(u32, u32)> {
    if packet.len() < 44 {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([packet[i], packet[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes(packet[i..i + 4].try_into().expect("4 bytes"));
    if usize::from(u16_at(0)) != packet.len()
        || u16_at(32) != STATE_VERSION
        || u32_at(4) != source_id
    {
        return None;
    }
    Some((u32_at(36), u32_at(40)))
}

/// What a LIFX device with this vendor and product shows, for a sink that sends it one
/// colour: white-only loses colour, and zones (multizone, matrix) all get the same colour.
pub fn judge(vendor: u32, pid: u32) -> Verdict {
    if vendor != LIFX_VENDOR {
        return Verdict::Unknown(format!("vendor {vendor} product {pid}"));
    }
    let Some(p) = product(pid) else {
        return Verdict::Unknown(format!("product {pid}"));
    };
    let name = format!("{} (product {pid})", p.name);
    if p.relays {
        return Verdict::Fails(format!("{name} is a switch, not a light"));
    }
    if !p.color {
        return Verdict::Fails(format!("{name} is white only: colour is lost"));
    }
    if p.multizone || p.matrix {
        let kind = if p.matrix { "a matrix" } else { "multizone" };
        return Verdict::Fails(format!("{name} is {kind}: every zone gets the same colour"));
    }
    Verdict::Fits(name)
}

/// Ask the device at `addr` (the bulb `mac`, or any there) its version, and judge it.
/// Waits at most [`CHECK_TIMEOUT`].
pub async fn check(addr: SocketAddr, mac: Option<&[u8]>, source_id: u32) -> Verdict {
    let ask = async {
        let local: SocketAddr = if addr.is_ipv4() {
            ([0, 0, 0, 0], 0).into()
        } else {
            (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = tokio::net::UdpSocket::bind(local).await.ok()?;
        socket
            .send_to(&encode_get_version(source_id, 0, mac), addr)
            .await
            .ok()?;
        let mut buf = [0u8; 256];
        loop {
            let (n, from) = socket.recv_from(&mut buf).await.ok()?;
            if from.ip() != addr.ip() {
                continue;
            }
            if let Some(found) = decode_state_version(&buf[..n], source_id) {
                return Some(found);
            }
        }
    };
    match tokio::time::timeout(CHECK_TIMEOUT, ask).await {
        Ok(Some((vendor, pid))) => judge(vendor, pid),
        _ => Verdict::Silent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_version(source: u32, vendor: u32, pid: u32) -> Vec<u8> {
        let mut p = encode_get_version(source, 0, None);
        p[0..2].copy_from_slice(&48u16.to_le_bytes());
        p[32..34].copy_from_slice(&STATE_VERSION.to_le_bytes());
        p.extend_from_slice(&vendor.to_le_bytes());
        p.extend_from_slice(&pid.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p
    }

    #[test]
    fn test_get_version_is_a_36_byte_header_asking_for_a_response() {
        let p = encode_get_version(7, 3, Some(&[1, 2, 3, 4, 5, 6]));
        assert_eq!(p.len(), 36);
        assert_eq!(u16::from_le_bytes([p[32], p[33]]), 32);
        assert_eq!(p[22], 1, "res_required");
        assert_eq!(&p[8..14], &[1, 2, 3, 4, 5, 6]);
        // Not tagged: one bulb
        assert_eq!(u16::from_le_bytes([p[2], p[3]]) & (1 << 13), 0);
    }

    #[test]
    fn test_state_version_is_read_only_for_our_source() {
        let p = state_version(7, 1, 27);
        assert_eq!(decode_state_version(&p, 7), Some((1, 27)));
        assert_eq!(decode_state_version(&p, 8), None);
        assert_eq!(decode_state_version(&p[..40], 7), None);
    }

    #[test]
    fn test_products_are_judged_by_the_table() {
        // From LIFX's products.json: 1 Original (colour), 10 White 800 (white only),
        // 31 LIFX Z (multizone), 55 LIFX Tile (matrix)
        assert!(matches!(judge(1, 1), Verdict::Fits(_)));
        assert!(matches!(judge(1, 10), Verdict::Fails(w) if w.contains("white only")));
        assert!(matches!(judge(1, 70), Verdict::Fails(w) if w.contains("a switch, not a light")));
        assert!(matches!(judge(1, 31), Verdict::Fails(w) if w.contains("multizone")));
        assert!(matches!(judge(1, 55), Verdict::Fails(w) if w.contains("matrix")));
        assert!(matches!(judge(1, 99_999), Verdict::Unknown(_)));
        assert!(matches!(judge(2, 1), Verdict::Unknown(_)));
    }

    #[tokio::test]
    async fn test_a_device_on_loopback_is_asked_and_judged() {
        let device = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = device.local_addr().unwrap();
        let answer = tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (n, from) = device.recv_from(&mut buf).await.unwrap();
            let source = u32::from_le_bytes(buf[4..8].try_into().unwrap());
            assert_eq!(n, 36);
            device
                .send_to(&state_version(source, 1, 31), from)
                .await
                .unwrap();
        });
        let verdict = check(addr, None, 1234).await;
        answer.await.unwrap();
        assert!(matches!(verdict, Verdict::Fails(_)), "{verdict:?}");
    }

    #[tokio::test]
    async fn test_a_silent_target_times_out() {
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let verdict = check(silent.local_addr().unwrap(), None, 1).await;
        assert_eq!(verdict, Verdict::Silent);
    }
}
