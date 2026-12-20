//! The editor's preview: frames of chosen outputs over a span of show time, computed by the
//! real engine run headless on its own lowest-priority thread, for seekable outputs only.
//! Shares nothing with the show: it reads the files, never the running show.
//!
//! ```text
//! PreviewService::submit(PreviewRequest) -> PreviewJob
//!   worker thread: DraftSource::saved -> rasl_config::build -> rasl_graph::cut_for_seek
//!     -> Runtime::headless + Ticker at each sample time -> CaptureSink per output
//!   -> Result<PreviewAnswer, PreviewError>
//! ```
//!
//! The plan is built through the process-wide node registry: the node types a preview can
//! run are those the final binary links (rasl-app names the node and device crates).

mod answer;
mod capture;
mod draft;
mod request;
mod service;

pub use answer::{OutputAnswer, PreviewAnswer, PreviewError};
pub use capture::{capture, CaptureSink, Captured};
pub use draft::{Draft, DraftError, DraftSource, SavedFiles};
pub use request::{
    parse_output, PreviewRequest, RequestError, ShowSpan, MAX_FRAME_BYTES, MAX_OUTPUTS, MAX_SAMPLES,
};
pub use service::{PreviewJob, PreviewService};
