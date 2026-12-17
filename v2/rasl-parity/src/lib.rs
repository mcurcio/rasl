//! The parity harness's Rust side: read golden traces recorded from the Python runtime
//! (`tools/parity/trace.py`) and compare a candidate trace with them.
//!
//! The trace format is documented in `v2/parity/README.md`. A candidate comes from the Rust
//! runtime run the same way the tracer runs Python ([`rules`]: a synthetic clock from `t0`,
//! no network with packets recorded, the same sACN stimulus and fixed ids), written with
//! [`TraceWriter`], the one encoder every stream uses.
//!
//! ```no_run
//! use rasl_parity::{compare, Tolerance, Trace};
//! let golden = Trace::read_path("v2/parity/golden/family_room.jsonl.gz").unwrap();
//! let candidate = Trace::read_path("/tmp/family_room.jsonl").unwrap();
//! let report = compare(&golden, &candidate, &Tolerance::default(), 10);
//! assert!(report.passed(), "{report}");
//! ```

pub mod compare;
pub mod rules;
pub mod trace;
pub mod tracer;
pub mod writer;

pub use compare::{compare, json_eq, ulp_distance, Divergence, Report, Tolerance};
pub use rules::{RunRules, SacnPacket, SacnStimulus};
pub use trace::{Array, FrameRow, PacketRow, Row, TickRows, Trace, TraceError};
pub use writer::{Data, Frame, Header, TraceWriter};
