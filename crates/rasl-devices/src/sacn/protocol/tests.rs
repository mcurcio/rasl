//! E1.31 codec, sequence rule and universe arbitration (`tests/devices/sacn/test_protocol.py`).
//!
//! The `sacn` library is the oracle: `tests/fixtures/oracle.json` holds packets it made
//! (`gen_oracle.py`). Python tests that pass arguments of the wrong type (a negative
//! universe or sequence, `decode` of a str) have no Rust counterpart: the types refuse them.

use super::*;

const CID_A: Cid = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const CID_B: Cid = [
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
];
const CID_C: Cid = [
    32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
];

fn oracle() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../tests/fixtures/oracle.json")).unwrap()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// `_packet(**overrides)`: universe 1, sequence 0, priority 100, "rasl", slots 1 2 3.
struct P {
    cid: Vec<u8>,
    universe: u16,
    sequence: u8,
    priority: u8,
    name: String,
    slots: Vec<u8>,
    options: DataOptions,
}

impl Default for P {
    fn default() -> Self {
        Self {
            cid: CID_A.to_vec(),
            universe: 1,
            sequence: 0,
            priority: 100,
            name: "rasl".into(),
            slots: vec![1, 2, 3],
            options: DataOptions::default(),
        }
    }
}

impl P {
    fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        encode_data(
            &self.cid,
            self.universe,
            self.sequence,
            self.priority,
            &self.name,
            &self.slots,
            self.options,
        )
    }
    fn packet(&self) -> Vec<u8> {
        self.encode().unwrap()
    }
}

fn packet() -> Vec<u8> {
    P::default().packet()
}

/// `_frame(cid, sequence, priority, **overrides)`.
fn frame(cid: Cid, sequence: u8, priority: u8) -> DataFrame {
    DataFrame {
        cid,
        universe: 1,
        priority,
        sequence,
        source_name: "src".into(),
        start_code: 0,
        slots: vec![0x10, 0x20],
        terminated: false,
        preview: false,
        sync_address: 0,
    }
}

fn terminated(cid: Cid, sequence: u8, priority: u8) -> DataFrame {
    DataFrame {
        terminated: true,
        ..frame(cid, sequence, priority)
    }
}

fn patched(raw: &[u8], offset: usize, value: &[u8]) -> Vec<u8> {
    let mut out = raw.to_vec();
    out[offset..offset + value.len()].copy_from_slice(value);
    out
}

// --- constants and multicast -----------------------------------------------------------

#[test]
fn test_constants() {
    assert_eq!(E131_PORT, 5568);
    assert_eq!(LOSS_TIMEOUT_S, 2.5);
}

#[test]
fn test_multicast_group() {
    for (universe, group) in [
        (1, "239.255.0.1"),
        (255, "239.255.0.255"),
        (256, "239.255.1.0"),
        (63999, "239.255.249.255"),
    ] {
        assert_eq!(multicast_group(universe).unwrap().to_string(), group);
    }
}

#[test]
fn test_multicast_group_rejects_universes_without_a_group() {
    for universe in [0, 64000] {
        assert!(multicast_group(universe).is_err());
    }
}

// --- sequence rule ---------------------------------------------------------------------

#[test]
fn test_sequence_accepts() {
    for (last, new, accepted) in [
        (5, 250, false),
        (250, 5, true),
        (100, 81, false),
        (100, 100, false),
        (100, 80, true),
        (100, 101, true),
        (255, 0, true),
        (0, 255, false),
        (10, 246, true),
        (10, 247, false),
        (0, 128, true),
        (0, 127, true),
    ] {
        assert_eq!(sequence_accepts(last, new), accepted, "{last} -> {new}");
    }
}

#[test]
fn test_sequence_tracker_accepts_the_first_packet_and_is_per_cid() {
    let mut tracker = SequenceTracker::new();
    assert!(tracker.accept(&CID_A, 200));
    assert!(tracker.accept(&CID_B, 10));
    assert!(!tracker.accept(&CID_A, 200));
    assert!(tracker.accept(&CID_B, 11));
    assert!(tracker.accept(&CID_A, 201));
    assert!(!tracker.accept(&CID_B, 11));
}

#[test]
fn test_sequence_tracker_does_not_record_rejected_numbers() {
    let mut tracker = SequenceTracker::new();
    assert!(tracker.accept(&CID_A, 50));
    assert!(!tracker.accept(&CID_A, 45));
    assert!(tracker.accept(&CID_A, 51));
}

#[test]
fn test_sequence_tracker_forget_makes_the_next_packet_a_first_packet() {
    let mut tracker = SequenceTracker::new();
    assert!(tracker.accept(&CID_A, 50));
    tracker.forget(&CID_A);
    assert!(tracker.accept(&CID_A, 50));
    tracker.forget(&CID_C);
}

// --- encode / decode -------------------------------------------------------------------

#[test]
fn test_round_trip() {
    let slots: Vec<u8> = (0..200).map(|i| i as u8).collect();
    let options = DataOptions {
        terminated: true,
        sync_address: 9,
        start_code: 0,
    };
    let raw = encode_data(&CID_A, 7, 42, 150, "Wohnzimmer ✓", &slots, options).unwrap();
    assert_eq!(raw.len(), 126 + 200);
    assert_eq!(
        decode(&raw).unwrap(),
        DataFrame {
            cid: CID_A,
            universe: 7,
            priority: 150,
            sequence: 42,
            source_name: "Wohnzimmer ✓".into(),
            start_code: 0,
            slots,
            terminated: true,
            preview: false,
            sync_address: 9,
        }
    );
}

#[test]
fn test_three_slots_decode_to_three_slots() {
    let raw = P {
        slots: vec![0x0a, 0x0b, 0x0c],
        ..P::default()
    }
    .packet();
    assert_eq!(decode(&raw).unwrap().slots, vec![0x0a, 0x0b, 0x0c]);
}

#[test]
fn test_zero_slots_round_trip() {
    let raw = P {
        slots: vec![],
        ..P::default()
    }
    .packet();
    assert_eq!(decode(&raw).unwrap().slots, Vec::<u8>::new());
}

#[test]
fn test_universe_zero_round_trips() {
    let raw = P {
        universe: 0,
        ..P::default()
    }
    .packet();
    assert_eq!(decode(&raw).unwrap().universe, 0);
}

#[test]
fn test_per_address_priority_start_code_is_flagged() {
    let options = DataOptions {
        start_code: 0xDD,
        ..DataOptions::default()
    };
    let raw = P {
        slots: vec![100; 512],
        options,
        ..P::default()
    }
    .packet();
    let frame = decode(&raw).unwrap();
    assert_eq!(frame.start_code, 0xDD);
    assert_eq!(frame.slots.len(), 512);
}

#[test]
fn test_preview_bit_decodes() {
    let mut raw = packet();
    raw[112] |= 0x80;
    let frame = decode(&raw).unwrap();
    assert!(frame.preview && !frame.terminated);
}

#[test]
fn test_matches_the_sacn_library_byte_for_byte() {
    let oracle = oracle();
    let slots: Vec<u8> = (0..512).map(|i| ((i * 7) & 0xFF) as u8).collect();
    for case in oracle["sacn"]["library_data"].as_array().unwrap() {
        let universe = case["universe"].as_u64().unwrap() as u16;
        let options = DataOptions {
            sync_address: 3,
            ..DataOptions::default()
        };
        let ours = encode_data(&CID_A, universe, 77, 120, "rasl oracle", &slots, options).unwrap();
        assert_eq!(
            ours,
            unhex(case["hex"].as_str().unwrap()),
            "universe {universe}"
        );
    }
}

#[test]
fn test_matches_the_sacn_library_for_a_terminated_packet() {
    let options = DataOptions {
        terminated: true,
        ..DataOptions::default()
    };
    let ours = encode_data(&CID_B, 5, 0, 100, "x", &[0; 512], options).unwrap();
    assert_eq!(
        ours,
        unhex(oracle()["sacn"]["library_terminated"].as_str().unwrap())
    );
}

/// Python checks that the `sacn` library decodes our packet; here, that ours equals what
/// Python's encoder made for the same arguments, which the library decodes there.
#[test]
fn test_library_decodes_our_packet() {
    for case in oracle()["sacn"]["rasl_data"].as_array().unwrap() {
        let options = DataOptions {
            terminated: case
                .get("terminated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            sync_address: case
                .get("sync_address")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u16,
            start_code: case.get("start_code").and_then(|v| v.as_u64()).unwrap_or(0) as u8,
        };
        let ours = encode_data(
            &CID_A,
            case["universe"].as_u64().unwrap() as u16,
            case["sequence"].as_u64().unwrap() as u8,
            case["priority"].as_u64().unwrap() as u8,
            case["source_name"].as_str().unwrap(),
            &unhex(case["slots"].as_str().unwrap()),
            options,
        )
        .unwrap();
        assert_eq!(ours, unhex(case["hex"].as_str().unwrap()));
    }
}

#[test]
fn test_encode_rejects_bad_arguments() {
    let bad = [
        P {
            cid: vec![0; 15],
            ..P::default()
        },
        P {
            universe: 64000,
            ..P::default()
        },
        P {
            priority: 201,
            ..P::default()
        },
        P {
            name: "x".repeat(64),
            ..P::default()
        },
        P {
            name: "✓".repeat(22),
            ..P::default()
        },
        P {
            slots: vec![0; 513],
            ..P::default()
        },
        P {
            options: DataOptions {
                sync_address: 64000,
                ..DataOptions::default()
            },
            ..P::default()
        },
    ];
    for p in bad {
        assert!(p.encode().is_err());
    }
}

#[test]
fn test_encode_accepts_a_63_byte_name_and_512_slots() {
    let raw = P {
        name: "n".repeat(63),
        slots: vec![0; 512],
        ..P::default()
    }
    .packet();
    let frame = decode(&raw).unwrap();
    assert_eq!(frame.source_name, "n".repeat(63));
    assert_eq!(frame.slots.len(), 512);
}

fn sync_packet() -> Vec<u8> {
    let mut raw = b"\x00\x10\x00\x00ASC-E1.17\x00\x00\x00".to_vec();
    raw.extend_from_slice(&(0x7000u16 | 33).to_be_bytes());
    raw.extend_from_slice(&[0, 0, 0, 8]);
    raw.extend_from_slice(&CID_A);
    raw.extend_from_slice(&(0x7000u16 | 11).to_be_bytes());
    raw.extend_from_slice(&[0, 0, 0, 1, 5, 0, 1, 0, 0]);
    assert_eq!(raw.len(), 49);
    raw
}

fn discovery_packet() -> Vec<u8> {
    let universes = [0u8, 1, 0, 2];
    let total = 120 + universes.len();
    let mut raw = b"\x00\x10\x00\x00ASC-E1.17\x00\x00\x00".to_vec();
    raw.extend_from_slice(&(0x7000 | (total - 16) as u16).to_be_bytes());
    raw.extend_from_slice(&[0, 0, 0, 8]);
    raw.extend_from_slice(&CID_A);
    raw.extend_from_slice(&(0x7000 | (total - 38) as u16).to_be_bytes());
    raw.extend_from_slice(&[0, 0, 0, 2]);
    let mut name = b"disc".to_vec();
    name.resize(64, 0);
    raw.extend_from_slice(&name);
    raw.extend_from_slice(&[0, 0, 0, 0]);
    raw.extend_from_slice(&(0x7000 | (total - 112) as u16).to_be_bytes());
    raw.extend_from_slice(&[0, 0, 0, 1, 0, 0]);
    raw.extend_from_slice(&universes);
    assert_eq!(raw.len(), total);
    raw
}

#[test]
fn test_decode_returns_none() {
    let p = packet();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("universe 64000", patched(&p, 113, &64000u16.to_be_bytes())),
        ("priority 250", patched(&p, 108, &[250])),
        ("sync packet", sync_packet()),
        ("discovery packet", discovery_packet()),
        ("one byte short", p[..p.len() - 1].to_vec()),
        ("no start code", p[..125].to_vec()),
        ("empty", vec![]),
        ("wrong identifier", patched(&p, 4, b"ASC-E1.18")),
        ("wrong preamble", patched(&p, 0, b"\x00\x11")),
        ("extended root vector", patched(&p, 21, b"\x08")),
        ("wrong framing vector", patched(&p, 43, b"\x01")),
        ("wrong DMP vector", patched(&p, 117, b"\x01")),
        ("wrong address type", patched(&p, 118, b"\xa0")),
        ("property count 0", patched(&p, 123, b"\x00\x00")),
        ("property count 514", patched(&p, 123, b"\x02\x02")),
        (
            "count disagrees with PDU lengths",
            patched(&p, 123, b"\x00\x03"),
        ),
        ("root length wrong", patched(&p, 16, b"\x70\x00")),
        ("framing flags wrong", patched(&p, 38, b"\x60\x5b")),
    ];
    for (id, raw) in cases {
        assert_eq!(decode(&raw), None, "{id}");
    }
}

#[test]
fn test_decode_ignores_bytes_after_the_root_pdu() {
    let mut raw = packet();
    raw.extend_from_slice(&[0xff, 0xff]);
    assert_eq!(decode(&raw).unwrap().slots, vec![1, 2, 3]);
}

#[test]
fn test_decode_replaces_a_name_that_is_not_utf8() {
    let raw = patched(&packet(), 44, b"caf\xe9\xff\x00junk");
    assert_eq!(decode(&raw).unwrap().source_name, "caf\u{fffd}\u{fffd}");
}

#[test]
fn test_decode_stops_the_name_at_the_first_nul() {
    let raw = patched(&packet(), 44, b"ab\x00cd");
    assert_eq!(decode(&raw).unwrap().source_name, "ab");
}

/// A small deterministic generator for the fuzz loop (Python seeds `random.Random`).
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn test_decode_never_raises_on_random_or_mutated_input() {
    let mut rng = XorShift(0x5AC4);
    for _ in 0..3000 {
        let raw: Vec<u8> = (0..rng.below(700)).map(|_| rng.next() as u8).collect();
        let _ = decode(&raw);
        let _ = decode_sync(&raw);
    }
    let valid = P {
        slots: (0..64).collect(),
        ..P::default()
    }
    .packet();
    for _ in 0..3000 {
        let mut raw = valid.clone();
        for _ in 0..1 + rng.below(5) {
            let i = rng.below(raw.len());
            raw[i] = rng.next() as u8;
        }
        if rng.below(10) < 3 {
            raw.truncate(rng.below(raw.len() + 1));
        }
        let _ = decode(&raw);
    }
}

// --- arbitration -----------------------------------------------------------------------

#[test]
fn test_first_source_wins_and_identical_data_is_data_each_time() {
    let mut arbiter = UniverseArbiter::new();
    assert!(arbiter.winner().is_none());
    for seq in 0..5u8 {
        assert_eq!(
            arbiter.accept(&frame(CID_A, seq, 100), f64::from(seq) * 0.025),
            Verdict::Data
        );
    }
    assert_eq!(
        arbiter.winner(),
        Some(&SourceInfo {
            cid: CID_A,
            name: "src".into(),
            priority: 100
        })
    );
}

#[test]
fn test_out_of_order_packet_is_ignored() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&frame(CID_A, 10, 100), 0.0), Verdict::Data);
    assert_eq!(a.accept(&frame(CID_A, 10, 100), 0.1), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_A, 5, 100), 0.2), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_A, 11, 100), 0.3), Verdict::Data);
}

#[test]
fn test_higher_priority_wins() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&frame(CID_A, 0, 100), 0.0), Verdict::Data);
    assert_eq!(a.accept(&frame(CID_B, 0, 150), 0.1), Verdict::Data);
    assert_eq!(a.winner().unwrap().cid, CID_B);
    assert_eq!(a.accept(&frame(CID_A, 1, 100), 0.2), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_B, 1, 150), 0.3), Verdict::Data);
}

#[test]
fn test_equal_priority_first_seen_holds() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&frame(CID_A, 0, 100), 0.0), Verdict::Data);
    for seq in 1..5u8 {
        assert_eq!(
            a.accept(&frame(CID_B, seq, 100), f64::from(seq)),
            Verdict::Ignored
        );
        assert_eq!(
            a.accept(&frame(CID_A, seq, 100), f64::from(seq)),
            Verdict::Data
        );
    }
    assert_eq!(a.winner().unwrap().cid, CID_A);
}

#[test]
fn test_winner_lowering_its_priority_hands_over() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 150), 0.0);
    a.accept(&frame(CID_B, 0, 100), 0.0);
    assert_eq!(a.accept(&frame(CID_A, 1, 50), 0.1), Verdict::Ignored);
    assert_eq!(a.winner().unwrap().cid, CID_B);
}

#[test]
fn test_lower_source_takes_over_after_lazy_expiry() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&frame(CID_A, 0, 150), 0.0), Verdict::Data);
    assert_eq!(a.accept(&frame(CID_B, 0, 100), 0.0), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_B, 1, 100), 1.0), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_B, 2, 100), 2.5), Verdict::Ignored);
    assert_eq!(a.accept(&frame(CID_B, 3, 100), 2.6), Verdict::Data);
    assert_eq!(a.winner().unwrap().cid, CID_B);
    assert_eq!(a.accept(&frame(CID_A, 0, 150), 3.0), Verdict::Data);
}

#[test]
fn test_equal_priority_source_takes_over_after_expiry() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 100), 0.0);
    a.accept(&frame(CID_B, 0, 100), 1.0);
    assert_eq!(a.accept(&frame(CID_B, 1, 100), 2.6), Verdict::Data);
}

#[test]
fn test_expire_reports_the_loss_of_the_last_source() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 100), 0.0);
    assert!(!a.expire(2.5));
    assert!(a.winner().is_some());
    assert!(a.expire(2.6));
    assert!(a.winner().is_none());
    assert!(!a.expire(10.0));
}

#[test]
fn test_three_terminations_from_the_winner_give_one_terminated() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&frame(CID_A, 0, 100), 0.0), Verdict::Data);
    let verdicts: Vec<Verdict> = [1, 2, 3]
        .iter()
        .map(|&s| a.accept(&terminated(CID_A, s, 100), 0.1))
        .collect();
    assert_eq!(
        verdicts,
        vec![Verdict::Terminated, Verdict::Ignored, Verdict::Ignored]
    );
    assert!(a.winner().is_none());
    assert_eq!(a.accept(&frame(CID_A, 0, 100), 0.2), Verdict::Data);
}

#[test]
fn test_identical_repeated_terminations_give_one_terminated() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 100), 0.0);
    let verdicts: Vec<Verdict> = (0..3)
        .map(|_| a.accept(&terminated(CID_A, 1, 100), 0.1))
        .collect();
    assert_eq!(
        verdicts,
        vec![Verdict::Terminated, Verdict::Ignored, Verdict::Ignored]
    );
}

#[test]
fn test_termination_from_a_non_winner_is_ignored() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 150), 0.0);
    a.accept(&frame(CID_B, 0, 100), 0.0);
    for seq in [1, 2, 3] {
        assert_eq!(
            a.accept(&terminated(CID_B, seq, 100), 0.1),
            Verdict::Ignored
        );
    }
    assert_eq!(a.winner().unwrap().cid, CID_A);
    assert_eq!(a.accept(&frame(CID_A, 1, 150), 0.2), Verdict::Data);
}

#[test]
fn test_termination_from_an_unknown_source_is_ignored() {
    let mut a = UniverseArbiter::new();
    assert_eq!(a.accept(&terminated(CID_A, 0, 100), 0.0), Verdict::Ignored);
    assert!(a.winner().is_none());
}

#[test]
fn test_winner_termination_with_another_live_source_hands_over() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 0, 150), 0.0);
    a.accept(&frame(CID_B, 0, 100), 0.0);
    assert_eq!(a.accept(&terminated(CID_A, 1, 150), 0.1), Verdict::Ignored);
    assert_eq!(a.winner().unwrap().cid, CID_B);
    assert_eq!(a.accept(&frame(CID_B, 1, 100), 0.2), Verdict::Data);
}

#[test]
fn test_winner_termination_with_only_expired_others_is_terminated() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_B, 0, 100), 0.0);
    a.accept(&frame(CID_A, 0, 150), 0.0);
    a.accept(&frame(CID_A, 1, 150), 2.0);
    assert_eq!(
        a.accept(&terminated(CID_A, 2, 150), 3.0),
        Verdict::Terminated
    );
}

#[test]
fn test_terminated_packet_failing_the_sequence_rule_is_ignored() {
    let mut a = UniverseArbiter::new();
    a.accept(&frame(CID_A, 10, 100), 0.0);
    assert_eq!(a.accept(&terminated(CID_A, 9, 100), 0.1), Verdict::Ignored);
    assert!(a.winner().is_some());
}

#[test]
fn test_preview_and_per_address_priority_are_ignored() {
    let overrides: [fn(DataFrame) -> DataFrame; 2] = [
        |f| DataFrame { preview: true, ..f },
        |f| DataFrame {
            start_code: 0xDD,
            ..f
        },
    ];
    for o in overrides {
        let mut a = UniverseArbiter::new();
        assert_eq!(a.accept(&o(frame(CID_B, 0, 200)), 0.0), Verdict::Ignored);
        assert!(a.winner().is_none());
        assert_eq!(a.accept(&frame(CID_A, 0, 100), 0.1), Verdict::Data);
        assert_eq!(a.accept(&o(frame(CID_B, 1, 200)), 0.2), Verdict::Ignored);
        assert_eq!(a.accept(&o(frame(CID_A, 1, 100)), 0.3), Verdict::Ignored);
        assert_eq!(a.winner().unwrap().cid, CID_A);
        assert_eq!(a.accept(&frame(CID_A, 1, 100), 0.4), Verdict::Data);
    }
}

// --- synchronization packets (Python's TestSyncPackets) ---------------------------------

#[test]
fn test_round_trip_sync() {
    let raw = encode_sync(&CID_A, 4000, 17).unwrap();
    assert_eq!(raw.len(), 49);
    assert_eq!(
        decode_sync(&raw),
        Some(SyncFrame {
            cid: CID_A,
            sync_universe: 4000,
            sequence: 17
        })
    );
}

#[test]
fn test_bytes_match_the_sacn_library() {
    let ours = encode_sync(&CID_A, 63999, 200).unwrap();
    assert_eq!(
        ours,
        unhex(oracle()["sacn"]["library_sync"].as_str().unwrap())
    );
}

#[test]
fn test_a_data_packet_is_not_a_sync_packet_and_the_reverse() {
    let data = encode_data(&CID_A, 1, 0, 100, "x", &[1], DataOptions::default()).unwrap();
    assert_eq!(decode_sync(&data), None);
    assert_eq!(decode(&encode_sync(&CID_A, 1, 0).unwrap()), None);
}

#[test]
fn test_garbage_is_none() {
    assert_eq!(decode_sync(b""), None);
    assert_eq!(decode_sync(&[0; 49]), None);
}

#[test]
fn test_an_address_of_zero_is_none() {
    let mut raw = encode_sync(&CID_A, 1, 0).unwrap();
    raw[45] = 0;
    raw[46] = 0;
    assert_eq!(decode_sync(&raw), None);
}

#[test]
fn test_bad_arguments_raise() {
    assert!(encode_sync(b"short", 1, 0).is_err());
    assert!(encode_sync(&[0; 16], 0, 0).is_err());
    assert!(encode_sync(&[0; 16], 64000, 0).is_err());
}
