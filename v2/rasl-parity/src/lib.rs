//! The parity harness's Rust side: read golden traces recorded from the Python runtime
//! (`tools/parity/trace.py`) and compare a candidate trace with them.
//!
//! The trace format is documented in `v2/parity/README.md`. A candidate comes from the Rust
//! runtime run the same way the tracer runs Python: a synthetic clock from `t0 = 0`, no
//! network (packets recorded), the same sACN stimulus and the same fixed ids, all named in
//! the golden trace's header.
//!
//! ```no_run
//! use rasl_parity::{compare, Tolerance, Trace};
//! let golden = Trace::read_path("v2/parity/golden/family_room.jsonl.gz").unwrap();
//! let candidate = Trace::read_path("/tmp/family_room.jsonl").unwrap();
//! let report = compare(&golden, &candidate, &Tolerance::default(), 10);
//! assert!(report.passed(), "{report}");
//! ```

pub mod compare;
pub mod trace;
pub mod tracer;

pub use compare::{compare, ulp_distance, Divergence, Report, Tolerance};
pub use trace::{Array, FrameRow, PacketRow, Row, TickRows, Trace, TraceError};
