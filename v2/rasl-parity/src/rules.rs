//! The run rules as code: what a Rust candidate trace must do the same way as the Python
//! tracer, read from `v2/parity/run-rules.json`, the file `tools/parity/trace.py` reads too.
//!
//! - the synthetic clock starts at [`RunRules::t0`]; a `cron` node reads
//!   [`RunRules::cron_epoch`] plus the tick's `t`;
//! - sACN senders and receivers use the CID [`RunRules::sacn_cid`], LIFX clients the source
//!   id [`RunRules::lifx_source`];
//! - before each tick, [`SacnStimulus::packets`] gives what every received universe gets.

use serde_json::Value;

/// `v2/parity/run-rules.json`, compiled in.
pub const RUN_RULES_JSON: &str = include_str!("../../parity/run-rules.json");

/// The run rules, parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRules {
    /// The synthetic clock's origin (seconds).
    pub t0: f64,
    /// What a cron node's clock reads at `t = 0`, ISO 8601, naive local time.
    pub cron_epoch: String,
    /// The sACN CID every sender and receiver uses.
    pub sacn_cid: [u8; 16],
    /// The LIFX source id every client uses.
    pub lifx_source: u32,
    /// The `stimulus` object as written: the trace header carries it verbatim.
    pub stimulus: Value,
}

impl RunRules {
    /// The compiled-in rules.
    pub fn load() -> RunRules {
        let v: Value = serde_json::from_str(RUN_RULES_JSON).expect("run-rules.json is JSON");
        RunRules {
            t0: v["t0"].as_f64().expect("t0"),
            cron_epoch: v["cron_epoch"].as_str().expect("cron_epoch").to_owned(),
            sacn_cid: hex16(v["sacn_cid"].as_str().expect("sacn_cid")),
            lifx_source: v["lifx_source"].as_u64().expect("lifx_source") as u32,
            stimulus: v["stimulus"].clone(),
        }
    }
}

fn hex16(s: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex");
    }
    out
}

/// One stimulus packet, for the device layer to encode as an E1.31 data packet and hand to
/// its receiver as if it came from the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SacnPacket {
    /// The source's CID.
    pub cid: [u8; 16],
    /// The source name.
    pub source_name: String,
    /// The universe.
    pub universe: u16,
    /// The E1.31 sequence number.
    pub sequence: u8,
    /// The priority.
    pub priority: u8,
    /// The stream-terminated option.
    pub terminated: bool,
    /// The DMX slots (start code 0 data).
    pub slots: Vec<u8>,
}

struct Source {
    cid: [u8; 16],
    name: String,
    rule: [i64; 3],
}

struct Send {
    source: usize,
    priority: u8,
    terminated: bool,
}

struct Phase {
    from: i64,
    to: i64,
    send: Vec<Send>,
}

/// The sACN stimulus: which sources send which universes before each tick. Keeps each
/// source's sequence per universe, so call [`SacnStimulus::packets`] for every tick in order,
/// recorded or not.
pub struct SacnStimulus {
    period: i64,
    slot_count: usize,
    sources: Vec<Source>,
    phases: Vec<Phase>,
    sent: std::collections::HashMap<(usize, u16), u64>,
}

impl SacnStimulus {
    /// The stimulus the run rules describe.
    pub fn new(rules: &RunRules) -> SacnStimulus {
        let s = &rules.stimulus["sacn"];
        let sources = s["sources"]
            .as_array()
            .expect("sources")
            .iter()
            .map(|x| {
                let r: Vec<i64> = x["slot_rule"]
                    .as_array()
                    .expect("slot_rule")
                    .iter()
                    .map(|n| n.as_i64().expect("int"))
                    .collect();
                Source {
                    cid: hex16(x["cid"].as_str().expect("cid")),
                    name: x["name"].as_str().expect("name").into(),
                    rule: [r[0], r[1], r[2]],
                }
            })
            .collect();
        let phases = s["phases"]
            .as_array()
            .expect("phases")
            .iter()
            .map(|p| Phase {
                from: p["from"].as_i64().expect("from"),
                to: p["to"].as_i64().expect("to"),
                send: p["send"]
                    .as_array()
                    .expect("send")
                    .iter()
                    .map(|x| Send {
                        source: x["source"].as_u64().expect("source") as usize,
                        priority: x["priority"].as_u64().expect("priority") as u8,
                        terminated: x
                            .get("terminated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                    .collect(),
            })
            .collect();
        SacnStimulus {
            period: s["period"].as_i64().expect("period"),
            slot_count: s["slot_count"].as_u64().expect("slot_count") as usize,
            sources,
            phases,
            sent: Default::default(),
        }
    }

    /// What `source` (its index) sends `universe` before `tick`: slot `i` is
    /// `(i * a + tick * b + universe * c) % 256`.
    pub fn slots(&self, source: usize, universe: u16, tick: i64) -> Vec<u8> {
        let [a, b, c] = self.sources[source].rule;
        (0..self.slot_count as i64)
            .map(|i| (i * a + tick * b + universe as i64 * c).rem_euclid(256) as u8)
            .collect()
    }

    /// The packets to deliver before `tick`: per received universe (ascending), one per
    /// source the tick's phase has sending, in the phase's order.
    pub fn packets(&mut self, universes: &[u16], tick: i64) -> Vec<SacnPacket> {
        let mut universes = universes.to_vec();
        universes.sort_unstable();
        universes.dedup();
        let at = tick.rem_euclid(self.period);
        let phase = self
            .phases
            .iter()
            .find(|p| p.from <= at && at < p.to)
            .expect("phases cover the period");
        let mut out = Vec::new();
        for &universe in &universes {
            for send in &phase.send {
                let count = self.sent.entry((send.source, universe)).or_insert(0);
                let sequence = (*count % 256) as u8;
                *count += 1;
                let source = &self.sources[send.source];
                out.push(SacnPacket {
                    cid: source.cid,
                    source_name: source.name.clone(),
                    universe,
                    sequence,
                    priority: send.priority,
                    terminated: send.terminated,
                    slots: self.slots(send.source, universe, tick),
                });
            }
        }
        out
    }
}
