//! Effect nodes for animation and modulation. A port of `src/rasl/nodes/effects/`.

pub mod allocate;
pub mod bands;
#[cfg(test)]
mod colour_payloads;
pub mod cron;
pub mod crossfade;
pub mod energy;
pub mod math;
pub mod matrix_multiply;
pub mod pad_rows;
pub mod propagate;
pub mod random_map;
pub mod range_map;
pub mod reshape;
#[cfg(test)]
mod same_as_hue_table;
pub mod seeded_random;
pub mod select_columns;
pub mod shares;
pub mod slot_picker;
pub mod slot_sum;
pub mod smooth;
pub mod threshold;
pub mod twinkle;
pub mod waveform;
