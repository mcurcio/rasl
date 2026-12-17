//! LIFX LAN client: target parsing and `LightSetColor` packets over UDP. A port of
//! `rasl/devices/lifx/client.py`.

use std::io;
use std::net::{SocketAddr, UdpSocket};

/// The UDP port LIFX bulbs listen on.
pub const LIFX_DEFAULT_PORT: u16 = 56700;
const LIGHT_SET_COLOR: u16 = 102;
const PROTOCOL_NUMBER: u16 = 0x400;

/// A configured LIFX target: an address, a port and optionally the bulb's MAC (6 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifxEndpoint {
    /// The IP address or host name.
    pub ip: String,
    /// The UDP port.
    /// As written: Python parses any integer, and a port outside 0..65535 fails only
    /// that target when the sink starts.
    pub port: i64,
    /// The bulb's MAC; `None` sends to every bulb at the address (tagged).
    pub mac: Option<Vec<u8>>,
}

/// Comma-separated targets (`ip`, `ip:port`, `mac@ip`, `mac@ip:port`, `[ipv6]:port`);
/// empty parts are skipped.
///
/// # Errors
/// Python's message for a bad MAC, host or port.
pub fn parse_target_list(value: &str) -> Result<Vec<LifxEndpoint>, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_single_target)
        .collect()
}

fn parse_single_target(spec: &str) -> Result<LifxEndpoint, String> {
    let (mac, target) = match spec.split_once('@') {
        Some((mac, target)) => (Some(parse_mac(mac.trim())?), target),
        None => (None, spec),
    };
    let (ip, port) = parse_host_port(target.trim())?;
    Ok(LifxEndpoint { ip, port, mac })
}

fn parse_mac(value: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = value.chars().filter(|&c| c != ':' && c != '-').collect();
    let invalid = || format!("invalid MAC '{value}'");
    if cleaned.len() != 12 && cleaned.len() != 16 {
        return Err(invalid());
    }
    let bytes: Vec<u8> = (0..cleaned.len())
        .step_by(2)
        .map(|i| {
            cleaned
                .get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        })
        .collect::<Option<_>>()
        .ok_or_else(invalid)?;
    Ok(bytes[..6].to_vec())
}

/// Python's `int(text, 10)` for a port: an error message like its `ValueError`.
fn parse_port(text: &str) -> Result<i64, String> {
    text.trim()
        .parse::<i64>()
        .map_err(|_| format!("invalid literal for int() with base 10: '{text}'"))
}

fn parse_host_port(target: &str) -> Result<(String, i64), String> {
    if target.is_empty() {
        return Err("target host cannot be empty".into());
    }
    if let Some(rest) = target.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(format!("invalid IPv6 target '{target}'"));
        };
        let host = &rest[..end];
        let remainder = &rest[end + 1..];
        if remainder.is_empty() {
            return Ok((host.into(), LIFX_DEFAULT_PORT.into()));
        }
        let Some(port) = remainder.strip_prefix(':') else {
            return Err(format!("invalid IPv6 target '{target}'"));
        };
        return Ok((host.into(), parse_port(port)?));
    }
    if target.matches(':').count() == 1 {
        let (host, port) = target.rsplit_once(':').expect("one colon");
        if host.is_empty() {
            return Err(format!("invalid host in target '{target}'"));
        }
        return Ok((host.into(), parse_port(port)?));
    }
    Ok((target.into(), LIFX_DEFAULT_PORT.into()))
}

/// A `LightSetColor` command: HSBK in LIFX units and a fade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetColor {
    /// Hue, 0..65535.
    pub hue: u16,
    /// Saturation, 0..65535.
    pub saturation: u16,
    /// Brightness, 0..65535.
    pub brightness: u16,
    /// Kelvin, 1500..9000.
    pub kelvin: u16,
    /// Fade, milliseconds.
    pub duration_ms: u32,
}

/// One `LightSetColor` packet (49 bytes, little-endian): frame header, frame address
/// (target MAC, or tagged for all), protocol header (type 102), payload. No
/// acknowledgement or response is asked for.
pub fn encode_set_color_packet(
    source_id: u32,
    sequence: u8,
    mac: Option<&[u8]>,
    color: SetColor,
) -> Vec<u8> {
    let tagged: u16 = u16::from(mac.is_none_or(<[u8]>::is_empty));
    let frame_flags = (PROTOCOL_NUMBER & 0x0FFF) | (1 << 12) | (tagged << 13);
    let mut target = [0u8; 8];
    if let Some(mac) = mac {
        let n = mac.len().min(8);
        target[..n].copy_from_slice(&mac[..n]);
    }
    let mut out = Vec::with_capacity(49);
    out.extend_from_slice(&49u16.to_le_bytes());
    out.extend_from_slice(&frame_flags.to_le_bytes());
    out.extend_from_slice(&source_id.to_le_bytes());
    out.extend_from_slice(&target);
    out.extend_from_slice(&[0u8; 6]);
    out.push(0); // res_required 0, ack_required 0
    out.push(sequence);
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&LIGHT_SET_COLOR.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&color.hue.to_le_bytes());
    out.extend_from_slice(&color.saturation.to_le_bytes());
    out.extend_from_slice(&color.brightness.to_le_bytes());
    out.extend_from_slice(&color.kelvin.to_le_bytes());
    out.extend_from_slice(&color.duration_ms.to_le_bytes());
    debug_assert_eq!(out.len(), 49);
    out
}

/// Sends `LightSetColor` packets to one endpoint.
#[derive(Debug)]
pub struct LifxLanClient {
    endpoint: LifxEndpoint,
    source_id: u32,
    sequence: u8,
    socket: Option<UdpSocket>,
    /// When a send error was last logged (monotonic seconds), and the errors since.
    pub(crate) last_error_log: Option<f64>,
    pub(crate) errors_since_log: u64,
}

/// The source id every new client takes while set (`u64::MAX`: none, a random one each).
static FIXED_SOURCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Give every client made from now on `source` as its source id, or a random one again
/// with `None`. For parity traces, which fix it as Python's tracer patches
/// `secrets.randbits` (`v2/parity/run-rules.json`, `lifx_source`); process-wide.
pub fn fix_source(source: Option<u32>) {
    FIXED_SOURCE.store(
        source.map_or(u64::MAX, u64::from),
        std::sync::atomic::Ordering::Relaxed,
    );
}

impl LifxLanClient {
    /// A client for `endpoint`, with a random source id unless one is given (or fixed by
    /// [`fix_source`]).
    pub fn new(endpoint: LifxEndpoint, source_id: Option<u32>) -> Self {
        let fixed = u32::try_from(FIXED_SOURCE.load(std::sync::atomic::Ordering::Relaxed)).ok();
        let source_id = source_id.or(fixed).unwrap_or_else(|| {
            let mut bytes = [0u8; 4];
            getrandom::fill(&mut bytes).expect("system randomness");
            u32::from_le_bytes(bytes)
        });
        Self {
            endpoint,
            source_id,
            sequence: 0,
            socket: None,
            last_error_log: None,
            errors_since_log: 0,
        }
    }

    /// Open a non-blocking UDP socket connected to the endpoint.
    ///
    /// # Errors
    /// The host does not resolve, or the socket cannot be opened or connected.
    pub async fn start(&mut self) -> io::Result<()> {
        let port = u16::try_from(self.endpoint.port)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "port must be 0-65535"))?;
        let addr = crate::common::resolve(&self.endpoint.ip, port).await?;
        let any: SocketAddr = if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()
        .expect("literal");
        let socket = UdpSocket::bind(any)?;
        socket.connect(addr)?;
        socket.set_nonblocking(true)?;
        self.socket = Some(socket);
        Ok(())
    }

    /// Close the socket.
    pub fn stop(&mut self) {
        self.socket = None;
    }

    /// The endpoint.
    pub fn endpoint(&self) -> &LifxEndpoint {
        &self.endpoint
    }

    /// The endpoint's ip, port and MAC (hex) for log lines.
    pub fn describe(&self) -> String {
        let mac = self
            .endpoint
            .mac
            .as_ref()
            .map(|m| m.iter().map(|b| format!("{b:02x}")).collect::<String>());
        format!(
            "ip={} port={} mac={}",
            self.endpoint.ip,
            self.endpoint.port,
            mac.as_deref().unwrap_or("None")
        )
    }

    /// Send a `LightSetColor` packet. The sequence advances per packet and wraps at 256.
    ///
    /// # Errors
    /// The client is not started, or the socket refuses the packet (a full buffer too:
    /// asyncio would queue it, a non-blocking socket cannot).
    pub fn send_set_color(&mut self, color: SetColor) -> io::Result<()> {
        let Some(socket) = &self.socket else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "LifxLanClient has not been started",
            ));
        };
        let packet = encode_set_color_packet(
            self.source_id,
            self.sequence,
            self.endpoint.mac.as_deref(),
            color,
        );
        self.sequence = self.sequence.wrapping_add(1);
        socket.send(&packet).map(|_| ())
    }
}

#[cfg(test)]
mod tests;
