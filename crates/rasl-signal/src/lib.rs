//! What flows through a graph: frames and their payloads.
//!
//! - [`Frame`]: a payload with a topic, a timestamp and metadata; cheap to clone.
//! - [`Payload`]: what a frame carries: a [`MatrixPayload`] (numeric rows, of a
//!   [`PayloadType`] such as `matrix`, `bool`, `levels` or a color type) or a
//!   [`RollingCounter`].
//! - [`counter`]: counts and their sources, the [`CountReader`] a node reads one with, and
//!   the rising-edge rule ([`rose`]).
//! - [`PayloadType`]: a payload type's static descriptor. Types form a single-parent tree
//!   (Python's class chain) and register by name with [`register_payload_type!`], so
//!   another crate (`rasl-color`) adds types without this crate knowing them.
//! - [`smoothing::share`]: how far an exponential filter moves in a step.
//! - [`rng`]: numpy-compatible random numbers (PCG64, SeedSequence, Generator methods).
//! - [`timewarp`]: show clocks in closed form (eased rates and their exact integrals).
//! - [`bins`]: positions as fractions of a range, the bins of a table, and slots of bins.

pub mod bins;
pub mod clock;
pub mod counter;
pub mod distribution;
pub mod frame;
pub mod matrix;
pub mod payload;
pub mod rng;
pub mod smoothing;
pub mod timewarp;

pub use clock::monotonic;
pub use counter::{rose, CountReader, CountSource, RollingCounter};
pub use frame::{Frame, MetaValue, Metadata};
pub use matrix::{largest_difference, MatrixPayload, Tags};
pub use payload::{
    get_payload_type, list_payload_types, mix_linear, payload_registry, MixError, MixFn, Payload,
    PayloadCoercionError, PayloadDescriptor, PayloadError, PayloadKind, PayloadRegistration,
    PayloadType, ToModelFn, ToModelIntoFn, BOOL, COUNTER, FRAME_PAYLOAD, LEVELS, MATRIX,
};
pub use rng::RngError;
pub use smoothing::{quintic, share};

#[doc(hidden)]
pub use inventory as __inventory;
