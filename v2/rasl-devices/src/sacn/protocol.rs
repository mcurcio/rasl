//! E1.31-2016 (sACN) data and synchronization packets, the sequence rule and source
//! arbitration, with no I/O. A port of `rasl/devices/sacn/protocol.py`.
//!
//! Nothing here opens a socket or reads a clock: every time is passed in, in seconds from
//! a monotonic clock.
//!
//! Universe 0 is outside E1.31's range (1..63999) but some devices (WLED) send and expect
//! it, so [`encode_data`] and [`decode`] accept it; it has no multicast group.
//!
//! Data packet layout (byte offsets; integers big-endian):
//!
//! ```text
//! 0-1     preamble size 0x0010        2-3     postamble size 0x0000
//! 4-15    ACN packet identifier       16-17   root flags (0x7) and length
//! 18-21   root vector 0x00000004      22-37   CID (16 bytes)
//! 38-39   framing flags and length    40-43   framing vector 0x00000002
//! 44-107  source name (UTF-8, NUL padded to 64 bytes)
//! 108     priority (0..200)           109-110 synchronization address
//! 111     sequence number             112     options (bit 7 preview, bit 6 terminated,
//!                                             bit 5 force synchronization)
//! 113-114 universe                    115-116 DMP flags and length
//! 117     DMP vector 0x02             118     address and data type 0xa1
//! 119-120 first property address 0   121-122 address increment 1
//! 123-124 property value count (1 + number of slots)
//! 125     DMX start code              126-    slots (0..512 bytes)
//! ```
//!
//! Synchronization packet layout (E1.31 6.3; 49 bytes): bytes 0-37 as above with root
//! vector 0x00000008; 38-39 framing flags and length; 40-43 framing vector 0x00000001;
//! 44 sequence; 45-46 synchronization address (1..63999); 47-48 reserved.

use std::collections::HashMap;

/// UDP port E1.31 senders send to and receivers listen on.
pub const E131_PORT: u16 = 5568;
/// Seconds of silence after which a source is lost (E1.31 6.7.1).
pub const LOSS_TIMEOUT_S: f64 = 2.5;

/// A source's 16-byte component identifier.
pub type Cid = [u8; 16];

const ACN_IDENTIFIER: &[u8; 12] = b"ASC-E1.17\x00\x00\x00";
const PREAMBLE: &[u8; 4] = b"\x00\x10\x00\x00";
const VECTOR_ROOT_E131_DATA: u32 = 0x0000_0004;
const VECTOR_E131_DATA_PACKET: u32 = 0x0000_0002;
const VECTOR_ROOT_E131_EXTENDED: u32 = 0x0000_0008;
const VECTOR_E131_EXTENDED_SYNCHRONIZATION: u32 = 0x0000_0001;
const SYNC_LEN: usize = 49;
const VECTOR_DMP_SET_PROPERTY: u8 = 0x02;
const DMP_ADDRESS_AND_DATA_TYPE: u8 = 0xA1;
const HEADER_LEN: usize = 126;
/// Most slots in a packet.
pub const MAX_SLOTS: usize = 512;
/// The highest universe.
pub const MAX_UNIVERSE: u16 = 63999;
/// The highest priority.
pub const MAX_PRIORITY: u8 = 200;
const SOURCE_NAME_LEN: usize = 64;
const FLAGS: u16 = 0x7;
const OPTION_PREVIEW: u8 = 0x80;
const OPTION_TERMINATED: u8 = 0x40;
const SEQUENCE_WINDOW: i32 = 20;

/// An argument out of range (Python's `ValueError`), with Python's message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ProtocolError(pub String);

/// The IPv4 multicast group of a universe, `239.255.<hi>.<lo>` (E1.31 9.3.1).
///
/// # Errors
/// For universe 0, which has no group, and a universe above 63999.
pub fn multicast_group(universe: u16) -> Result<std::net::Ipv4Addr, ProtocolError> {
    if !(1..=MAX_UNIVERSE).contains(&universe) {
        return Err(ProtocolError(format!(
            "universe {universe} has no multicast group (must be 1..{MAX_UNIVERSE})"
        )));
    }
    Ok(std::net::Ipv4Addr::new(
        239,
        255,
        (universe >> 8) as u8,
        (universe & 0xFF) as u8,
    ))
}

/// One decoded E1.31 data packet.
///
/// `slots` holds the property values after the start code, unpadded (0..512 bytes).
/// `source_name` stops at its first NUL; bytes that are not UTF-8 become U+FFFD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFrame {
    /// The sender's CID.
    pub cid: Cid,
    /// 0..63999.
    pub universe: u16,
    /// 0..200.
    pub priority: u8,
    /// 0..255.
    pub sequence: u8,
    /// The source's name.
    pub source_name: String,
    /// 0x00 levels, 0xDD per-address priority.
    pub start_code: u8,
    /// The slots after the start code.
    pub slots: Vec<u8>,
    /// The stream-terminated option.
    pub terminated: bool,
    /// The preview option.
    pub preview: bool,
    /// The synchronization address, 0 for none.
    pub sync_address: u16,
}

fn flags_and_length(length: usize) -> [u8; 2] {
    ((FLAGS << 12) | length as u16).to_be_bytes()
}

/// What [`encode_data`] sends besides the CID, universe and slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataOptions {
    /// Set the stream-terminated option.
    pub terminated: bool,
    /// The synchronization address, 0 for none.
    pub sync_address: u16,
    /// The DMX start code.
    pub start_code: u8,
}

impl Default for DataOptions {
    fn default() -> Self {
        Self {
            terminated: false,
            sync_address: 0,
            start_code: 0,
        }
    }
}

/// An E1.31 data packet of 126 + `slots.len()` bytes, ready to send. The preview and
/// force-synchronization options are always clear.
///
/// # Errors
/// [`ProtocolError`] when `cid` is not 16 bytes, `universe` is above 63999, `priority`
/// above 200, `source_name` longer than 63 bytes, `slots` longer than 512 bytes, or the
/// synchronization address above 63999.
pub fn encode_data(
    cid: &[u8],
    universe: u16,
    sequence: u8,
    priority: u8,
    source_name: &str,
    slots: &[u8],
    options: DataOptions,
) -> Result<Vec<u8>, ProtocolError> {
    if cid.len() != 16 {
        return Err(ProtocolError(format!("cid must be 16 bytes, got {}", cid.len())));
    }
    if universe > MAX_UNIVERSE {
        return Err(ProtocolError(format!(
            "universe must be 0..{MAX_UNIVERSE}, got {universe}"
        )));
    }
    if priority > MAX_PRIORITY {
        return Err(ProtocolError(format!(
            "priority must be 0..{MAX_PRIORITY}, got {priority}"
        )));
    }
    let name = source_name.as_bytes();
    if name.len() > SOURCE_NAME_LEN - 1 {
        return Err(ProtocolError(format!(
            "source name must be at most 63 bytes in UTF-8, got {}",
            name.len()
        )));
    }
    if slots.len() > MAX_SLOTS {
        return Err(ProtocolError(format!(
            "at most {MAX_SLOTS} slots, got {}",
            slots.len()
        )));
    }
    if options.sync_address > MAX_UNIVERSE {
        return Err(ProtocolError(format!(
            "sync address must be 0..{MAX_UNIVERSE}, got {}",
            options.sync_address
        )));
    }
    let total = HEADER_LEN + slots.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(PREAMBLE);
    out.extend_from_slice(ACN_IDENTIFIER);
    out.extend_from_slice(&flags_and_length(total - 16));
    out.extend_from_slice(&VECTOR_ROOT_E131_DATA.to_be_bytes());
    out.extend_from_slice(cid);
    out.extend_from_slice(&flags_and_length(total - 38));
    out.extend_from_slice(&VECTOR_E131_DATA_PACKET.to_be_bytes());
    out.extend_from_slice(name);
    out.resize(44 + SOURCE_NAME_LEN, 0);
    out.push(priority);
    out.extend_from_slice(&options.sync_address.to_be_bytes());
    out.push(sequence);
    out.push(if options.terminated { OPTION_TERMINATED } else { 0 });
    out.extend_from_slice(&universe.to_be_bytes());
    out.extend_from_slice(&flags_and_length(total - 115));
    out.push(VECTOR_DMP_SET_PROPERTY);
    out.push(DMP_ADDRESS_AND_DATA_TYPE);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(&((slots.len() + 1) as u16).to_be_bytes());
    out.push(options.start_code);
    out.extend_from_slice(slots);
    debug_assert_eq!(out.len(), total);
    Ok(out)
}

fn be16(raw: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([raw[at], raw[at + 1]])
}

fn be32(raw: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]])
}

/// The 12-bit length at `offset`, or `None` when the flags nibble is not 0x7.
fn pdu_length(raw: &[u8], offset: usize) -> Option<usize> {
    let field = be16(raw, offset);
    (field >> 12 == FLAGS).then_some((field & 0x0FFF) as usize)
}

fn cid_at(raw: &[u8]) -> Cid {
    raw[22..38].try_into().expect("16 bytes")
}

/// Decode an E1.31 data packet; `None` for anything that is not a valid one. Never panics.
///
/// `None` for synchronization and discovery packets (root vector 0x08), a wrong preamble,
/// identifier or vector, a property value count outside 1..513, input shorter than the
/// count needs, PDU lengths that disagree with the count, a universe above 63999 and a
/// priority above 200. Bytes after the root PDU are ignored.
pub fn decode(raw: &[u8]) -> Option<DataFrame> {
    if raw.len() < HEADER_LEN || &raw[0..4] != PREAMBLE || &raw[4..16] != ACN_IDENTIFIER {
        return None;
    }
    if be32(raw, 18) != VECTOR_ROOT_E131_DATA || be32(raw, 40) != VECTOR_E131_DATA_PACKET {
        return None;
    }
    if raw[117] != VECTOR_DMP_SET_PROPERTY
        || raw[118] != DMP_ADDRESS_AND_DATA_TYPE
        || raw[119..123] != [0, 0, 0, 1]
    {
        return None;
    }
    let count = be16(raw, 123) as usize;
    if !(1..=MAX_SLOTS + 1).contains(&count) {
        return None;
    }
    let total = 125 + count;
    if raw.len() < total
        || pdu_length(raw, 16) != Some(total - 16)
        || pdu_length(raw, 38) != Some(total - 38)
        || pdu_length(raw, 115) != Some(total - 115)
    {
        return None;
    }
    let universe = be16(raw, 113);
    let priority = raw[108];
    if universe > MAX_UNIVERSE || priority > MAX_PRIORITY {
        return None;
    }
    let name_field = &raw[44..108];
    let name = match name_field.iter().position(|&b| b == 0) {
        Some(nul) => &name_field[..nul],
        None => name_field,
    };
    let options = raw[112];
    Some(DataFrame {
        cid: cid_at(raw),
        universe,
        priority,
        sequence: raw[111],
        source_name: String::from_utf8_lossy(name).into_owned(),
        start_code: raw[125],
        slots: raw[126..total].to_vec(),
        terminated: options & OPTION_TERMINATED != 0,
        preview: options & OPTION_PREVIEW != 0,
        sync_address: be16(raw, 109),
    })
}

/// A decoded synchronization packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncFrame {
    /// The sender's CID.
    pub cid: Cid,
    /// The synchronization address it releases (1..63999).
    pub sync_universe: u16,
    /// Its sequence number, counted per source and address.
    pub sequence: u8,
}

/// An E1.31 synchronization packet (49 bytes).
///
/// # Errors
/// [`ProtocolError`] when `cid` is not 16 bytes or `sync_universe` is outside 1..63999.
pub fn encode_sync(cid: &[u8], sync_universe: u16, sequence: u8) -> Result<Vec<u8>, ProtocolError> {
    if cid.len() != 16 {
        return Err(ProtocolError(format!("cid must be 16 bytes, got {}", cid.len())));
    }
    if !(1..=MAX_UNIVERSE).contains(&sync_universe) {
        return Err(ProtocolError(format!(
            "sync_universe must be 1..{MAX_UNIVERSE}, got {sync_universe}"
        )));
    }
    let mut out = Vec::with_capacity(SYNC_LEN);
    out.extend_from_slice(PREAMBLE);
    out.extend_from_slice(ACN_IDENTIFIER);
    out.extend_from_slice(&flags_and_length(SYNC_LEN - 16));
    out.extend_from_slice(&VECTOR_ROOT_E131_EXTENDED.to_be_bytes());
    out.extend_from_slice(cid);
    out.extend_from_slice(&flags_and_length(SYNC_LEN - 38));
    out.extend_from_slice(&VECTOR_E131_EXTENDED_SYNCHRONIZATION.to_be_bytes());
    out.push(sequence);
    out.extend_from_slice(&sync_universe.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// Decode a synchronization packet; `None` for anything that is not one. Never panics.
pub fn decode_sync(raw: &[u8]) -> Option<SyncFrame> {
    if raw.len() < SYNC_LEN || &raw[0..4] != PREAMBLE || &raw[4..16] != ACN_IDENTIFIER {
        return None;
    }
    if be32(raw, 18) != VECTOR_ROOT_E131_EXTENDED
        || be32(raw, 40) != VECTOR_E131_EXTENDED_SYNCHRONIZATION
        || pdu_length(raw, 16) != Some(SYNC_LEN - 16)
        || pdu_length(raw, 38) != Some(SYNC_LEN - 38)
    {
        return None;
    }
    let sync_universe = be16(raw, 45);
    if !(1..=MAX_UNIVERSE).contains(&sync_universe) {
        return None;
    }
    Some(SyncFrame {
        cid: cid_at(raw),
        sync_universe,
        sequence: raw[44],
    })
}

/// E1.31 6.7.2: whether sequence `new` may follow `last`. With the signed distance
/// `d = ((new - last + 128) mod 256) - 128`, a packet is out of order when `-20 < d <= 0`.
pub fn sequence_accepts(last: u8, new: u8) -> bool {
    let d = (i32::from(new) - i32::from(last) + 128).rem_euclid(256) - 128;
    !(-SEQUENCE_WINDOW < d && d <= 0)
}

/// The last accepted sequence number of each source, for one universe.
#[derive(Debug, Clone, Default)]
pub struct SequenceTracker {
    last: HashMap<Cid, u8>,
}

impl SequenceTracker {
    /// A tracker that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Check `sequence` from `cid` and record it when accepted. A source's first packet
    /// (or first since [`SequenceTracker::forget`]) is accepted.
    pub fn accept(&mut self, cid: &Cid, sequence: u8) -> bool {
        if let Some(&last) = self.last.get(cid) {
            if !sequence_accepts(last, sequence) {
                return false;
            }
        }
        self.last.insert(*cid, sequence);
        true
    }

    /// Forget `cid`, so its next packet is a first packet.
    pub fn forget(&mut self, cid: &Cid) {
        self.last.remove(cid);
    }
}

/// What a receiver does with a frame the arbiter has seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// From the winning source: use its slots.
    Data,
    /// The winner ended its stream and no other live source remains.
    Terminated,
    /// Drop it: not from the winner, out of order, preview, non-zero start code, or a
    /// repeated termination.
    Ignored,
}

/// A source sending to a universe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// Its CID.
    pub cid: Cid,
    /// Its name.
    pub name: String,
    /// Its priority, 0..200.
    pub priority: u8,
}

#[derive(Debug, Clone)]
struct Source {
    info: SourceInfo,
    first_seen: f64,
    last_seen: f64,
}

/// Sequence checking and source arbitration for one universe.
///
/// The live source with the highest priority wins; at equal priority the first seen holds
/// the universe until it terminates or is silent for more than [`LOSS_TIMEOUT_S`]. Expiry
/// is lazy, at the start of [`UniverseArbiter::accept`] or [`UniverseArbiter::expire`].
/// When the winner is lost, the highest-priority, first-seen live source wins at once.
///
/// A lower-priority source's in-order level packets keep it live (and are ignored).
/// Preview packets and non-zero start codes are ignored and change no state. There is no
/// change suppression: every in-order level packet from the winner is data.
#[derive(Debug, Clone, Default)]
pub struct UniverseArbiter {
    sequences: SequenceTracker,
    /// Live sources in the order first seen (a Python dict keeps insertion order).
    sources: Vec<Source>,
    winner: Option<Cid>,
}

impl UniverseArbiter {
    /// An arbiter with no sources.
    pub fn new() -> Self {
        Self::default()
    }

    fn source(&self, cid: &Cid) -> Option<&Source> {
        self.sources.iter().find(|s| &s.info.cid == cid)
    }

    /// The source driving the universe as of the last `accept` or `expire`, if any.
    pub fn winner(&self) -> Option<&SourceInfo> {
        self.winner
            .and_then(|cid| self.source(&cid))
            .map(|s| &s.info)
    }

    /// Forget sources silent for more than [`LOSS_TIMEOUT_S`] at `now`, electing a new
    /// winner if the winner was among them. True when the universe had a winner and now
    /// has none.
    pub fn expire(&mut self, now: f64) -> bool {
        let had_winner = self.winner.is_some();
        let lost: Vec<Cid> = self
            .sources
            .iter()
            .filter(|s| now - s.last_seen > LOSS_TIMEOUT_S)
            .map(|s| s.info.cid)
            .collect();
        for cid in &lost {
            self.drop_source(cid);
        }
        if self.winner.is_none() {
            self.elect();
        }
        had_winner && self.winner.is_none()
    }

    /// Arbitrate `frame`, received at `now` (the clock of earlier calls).
    pub fn accept(&mut self, frame: &DataFrame, now: f64) -> Verdict {
        self.expire(now);
        if frame.preview || frame.start_code != 0x00 {
            return Verdict::Ignored;
        }
        let cid = frame.cid;
        if frame.terminated {
            if self.source(&cid).is_none() || !self.sequences.accept(&cid, frame.sequence) {
                return Verdict::Ignored;
            }
            let was_winner = self.winner == Some(cid);
            self.drop_source(&cid);
            self.elect();
            if was_winner && self.winner.is_none() {
                return Verdict::Terminated;
            }
            return Verdict::Ignored;
        }
        if !self.sequences.accept(&cid, frame.sequence) {
            return Verdict::Ignored;
        }
        let info = SourceInfo {
            cid,
            name: frame.source_name.clone(),
            priority: frame.priority,
        };
        match self.sources.iter_mut().find(|s| s.info.cid == cid) {
            Some(source) => {
                source.info = info;
                source.last_seen = now;
            }
            None => self.sources.push(Source {
                info,
                first_seen: now,
                last_seen: now,
            }),
        }
        let top = self
            .sources
            .iter()
            .map(|s| s.info.priority)
            .max()
            .expect("a source was just added");
        let winner_priority = self
            .winner
            .and_then(|w| self.source(&w))
            .map(|s| s.info.priority);
        if winner_priority.is_none_or(|p| p < top) {
            self.elect();
        }
        if self.winner == Some(cid) {
            Verdict::Data
        } else {
            Verdict::Ignored
        }
    }

    fn drop_source(&mut self, cid: &Cid) {
        self.sources.retain(|s| &s.info.cid != cid);
        self.sequences.forget(cid);
        if self.winner.as_ref() == Some(cid) {
            self.winner = None;
        }
    }

    /// The highest-priority, first-seen live source wins; ties on both keep dict order,
    /// as Python's `min` returns the first minimum.
    fn elect(&mut self) {
        let mut best: Option<&Source> = None;
        for s in &self.sources {
            let better = match best {
                None => true,
                Some(b) => (std::cmp::Reverse(s.info.priority), s.first_seen)
                    .partial_cmp(&(std::cmp::Reverse(b.info.priority), b.first_seen))
                    == Some(std::cmp::Ordering::Less),
            };
            if better {
                best = Some(s);
            }
        }
        self.winner = best.map(|s| s.info.cid);
    }
}

#[cfg(test)]
mod tests;
