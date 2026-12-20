//! The Govee capability check: Govee's LAN scan. A `scan` request goes to the multicast
//! group 239.255.255.250 port 4001 (and to the device itself); devices answer on the
//! asking host's port 4002 with their address and SKU. Answers are shared: a scan that
//! finished within [`FRESH`] serves every Govee node that asks, and scans never overlap,
//! so nodes on one host do not fight over port 4002.
//!
//! The SKU table ([`known_segments`]) is empty until real devices are measured: every SKU
//! is then reported, and never refused. **Not tested on hardware.**

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::check::{Verdict, CHECK_TIMEOUT};

/// The scan request.
pub const SCAN_REQUEST: &[u8] = br#"{"msg":{"cmd":"scan","data":{"account_topic":"reserve"}}}"#;
/// Where scans go.
pub const SCAN_GROUP: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 4001);
/// Where answers come.
pub const ANSWER_PORT: u16 = 4002;
/// How long a scan's answers stay fresh for other nodes.
pub const FRESH: Duration = Duration::from_secs(5);

struct Last {
    at: Instant,
    found: HashMap<IpAddr, String>,
}

fn lock() -> &'static tokio::sync::Mutex<Option<Last>> {
    static LAST: OnceLock<tokio::sync::Mutex<Option<Last>>> = OnceLock::new();
    LAST.get_or_init(|| tokio::sync::Mutex::new(None))
}

/// The SKU and IP of a scan answer, else `None`.
pub fn decode_answer(packet: &[u8]) -> Option<(IpAddr, String)> {
    let v: serde_json::Value = serde_json::from_slice(packet).ok()?;
    let data = v.get("msg")?.get("data")?;
    let ip = data.get("ip")?.as_str()?.parse().ok()?;
    let sku = data.get("sku")?.as_str()?.to_string();
    Some((ip, sku))
}

/// Whether any SKU's segments are known: until one is, the capability check does not scan
/// (it could only report every device as an unknown model).
pub fn any_known() -> bool {
    false
}

/// Segments the string of `sku` has, when measured. Empty until Matt's devices are
/// measured.
pub fn known_segments(sku: &str) -> Option<usize> {
    let _ = sku;
    None
}

/// What a device answering with `sku` can show for a node sending `segments` colours (or
/// one colour, `None`).
pub fn judge(sku: &str, segments: Option<usize>) -> Verdict {
    match (known_segments(sku), segments) {
        (None, _) => Verdict::Unknown(format!("Govee {sku}")),
        (Some(n), Some(want)) if n < want => Verdict::Fails(format!(
            "Govee {sku} has {n} segments, fewer than the {want} sent"
        )),
        (Some(_), _) => Verdict::Fits(format!("Govee {sku}")),
    }
}

/// Scan (or reuse a fresh scan) and judge the device at `device`.
pub async fn check(device: SocketAddr, segments: Option<usize>) -> Verdict {
    let mut last = lock().lock().await;
    let fresh = last.as_ref().is_some_and(|l| l.at.elapsed() < FRESH);
    if !fresh
        || !last
            .as_ref()
            .is_some_and(|l| l.found.contains_key(&device.ip()))
    {
        let mut found = if fresh {
            last.take().map(|l| l.found).unwrap_or_default()
        } else {
            HashMap::new()
        };
        match scan(device.ip(), &mut found).await {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(event = "govee_scan_failed", error = %e,
                    note = "port 4002 may be taken by another program");
            }
        }
        *last = Some(Last {
            at: Instant::now(),
            found,
        });
    }
    match last.as_ref().and_then(|l| l.found.get(&device.ip())) {
        Some(sku) => judge(sku, segments),
        None => Verdict::Silent,
    }
}

/// Send a scan and gather answers until `device` answers or [`CHECK_TIMEOUT`] passes.
async fn scan(device: IpAddr, found: &mut HashMap<IpAddr, String>) -> std::io::Result<()> {
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from(([0, 0, 0, 0], ANSWER_PORT)).into())?;
    let socket = tokio::net::UdpSocket::from_std(socket.into())?;
    socket.send_to(SCAN_REQUEST, SCAN_GROUP).await?;
    let _ = socket.send_to(SCAN_REQUEST, (device, SCAN_GROUP.1)).await;
    let gather = async {
        let mut buf = [0u8; 2048];
        loop {
            let Ok((n, _)) = socket.recv_from(&mut buf).await else {
                return;
            };
            if let Some((ip, sku)) = decode_answer(&buf[..n]) {
                found.insert(ip, sku);
                if ip == device {
                    return;
                }
            }
        }
    };
    let _ = tokio::time::timeout(CHECK_TIMEOUT, gather).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_scan_answer_gives_its_ip_and_sku() {
        let answer = br#"{"msg":{"cmd":"scan","data":{"ip":"192.168.1.23","device":"1F:80:C5:32:32:36:72:4E","sku":"H618A","bleVersionHard":"3.01.01","bleVersionSoft":"1.03.01","wifiVersionHard":"1.00.10","wifiVersionSoft":"1.02.03"}}}"#;
        assert_eq!(
            decode_answer(answer),
            Some(("192.168.1.23".parse().unwrap(), "H618A".to_string()))
        );
        assert_eq!(decode_answer(b"not json"), None);
    }

    #[test]
    fn test_an_unmeasured_sku_is_reported_not_refused() {
        assert!(matches!(judge("H618A", Some(10)), Verdict::Unknown(_)));
    }
}
