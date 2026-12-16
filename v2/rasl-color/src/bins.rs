//! The few rules of `rasl.signal.bins` the hue table uses, until rasl-signal ports that module;
//! then these are re-exported from it.

/// A part (of a picture, a table's `n` column) at or under this counts as none.
pub const PART_EPS: f64 = 1e-6;

/// What one row of a slots matrix holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotKind {
    /// No slot: it sums to 0 (zero sums, a black colour, share 0).
    Empty = 0,
    /// A window of bins.
    Range = 1,
    /// One extra row: the table row `bins + index`.
    Extra = 2,
}

/// The bin a position falls in, of `bins` bins round a circle: `floor(position * bins) mod bins`.
pub(crate) fn digitize_circular(position: f64, bins: usize) -> usize {
    let scaled = (position * bins as f64).floor() as i64;
    scaled.rem_euclid(bins as i64) as usize
}
