//! Bins and slots: positions as fractions of a range, the bins of a table, and slots of
//! bins. A port of `signal/bins.py`, whose docstrings remain the reference for each rule.
//!
//! A **binned table** is an R x C matrix whose first `bins` rows are bins over positions
//! 0..1 and whose last `extras` rows are extra rows. A **slot** is one row of a slots
//! matrix (k x 3, [`SlotCol`]): a window of bins, one extra row, or nothing. [`encode_slots`]
//! writes slots and [`slot_rows`] reads them; [`pick`] and [`assign`] are the slot decision
//! and [`slot_sums`] the segment sum that reads it. All arithmetic is float64, as in Python.

use ndarray::{Array2, ArrayView2};

/// A part at or under this counts as none.
pub const PART_EPS: f64 = 1e-6;
/// A cover or score at or under this is none.
const EPS: f64 = 1e-9;
/// Weight of the triangle-summed score in a window's rank (a tie-break only).
const TIE: f64 = 1e-6;

/// What one row of a slots matrix holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SlotKind {
    /// No slot: sums to 0.
    Empty = 0,
    /// A window of bins.
    Range = 1,
    /// One extra row.
    Extra = 2,
}

/// The columns of a slots matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum SlotCol {
    /// [`SlotKind`], as a float.
    Kind = 0,
    /// A range: its centre bin's centre in [0, 1). An extra: its index. Empty: NaN.
    Centre = 1,
    /// A range: its span over the bins, in (0, 1]. Otherwise NaN.
    Width = 2,
}

/// Columns of a slots matrix.
pub const SLOT_COLUMNS: usize = 3;

/// The layout of a slots matrix in words: what every slots port's description starts from.
pub const SLOTS_LAYOUT: &str = "k x 3, one row per slot: kind (0 empty, 1 range of bins, 2 extra row), centre (a range: its centre bin's centre as a fraction 0..1 of the range, a turn for hue; an extra row: its index after the bins, from 0; else NaN), width (a range: its bins over all bins, 0..1; else NaN)";

/// A value Python refuses with `ValueError`; the message is Python's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BinsError(pub String);

/// Python's `repr()` of a float, for messages.
fn r(v: f64) -> String {
    rasl_units::py_float_repr(v)
}

/// How a table's bins cover the positions 0..1: how many, and whether 1 wraps to 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Binning {
    bins: usize,
    circular: bool,
}

impl Binning {
    /// A binning of `bins` bins.
    ///
    /// # Errors
    /// If `bins` is under 1.
    pub fn new(bins: i64, circular: bool) -> Result<Self, BinsError> {
        if bins < 1 {
            return Err(BinsError(format!(
                "a binning has at least 1 bin, got {bins}"
            )));
        }
        Ok(Self {
            bins: bins as usize,
            circular,
        })
    }

    /// The binning of a table of `rows` rows whose last `extras` are extra rows.
    ///
    /// # Errors
    /// If `extras` is negative or `rows - extras` is under 1.
    pub fn from_rows(rows: i64, extras: i64, circular: bool) -> Result<Self, BinsError> {
        if extras < 0 {
            return Err(BinsError(format!("extra rows are 0 or more, got {extras}")));
        }
        if rows - extras < 1 {
            return Err(BinsError(format!(
                "a table of {rows} rows with {extras} extra rows leaves no bin"
            )));
        }
        Self::new(rows - extras, circular)
    }

    /// Bins.
    pub fn bins(&self) -> usize {
        self.bins
    }

    /// Whether positions wrap.
    pub fn circular(&self) -> bool {
        self.circular
    }

    /// The bin a position falls in: `floor(position * bins)`, wrapped or clipped.
    pub fn bin(&self, position: f64) -> usize {
        let scaled = (position * self.bins as f64).floor() as i64;
        let n = self.bins as i64;
        if self.circular {
            scaled.rem_euclid(n) as usize
        } else {
            scaled.clamp(0, n - 1) as usize
        }
    }

    /// [`Binning::bin`] of each position.
    pub fn digitize(&self, positions: &[f64]) -> Vec<usize> {
        positions.iter().map(|&p| self.bin(p)).collect()
    }

    /// Bin `b`'s centre, `(b + 0.5) / bins`.
    ///
    /// # Errors
    /// If `b` is not in 0..bins - 1.
    pub fn centre(&self, b: i64) -> Result<f64, BinsError> {
        if !(0..self.bins as i64).contains(&b) {
            return Err(BinsError(format!("bin {b} is not in 0..{}", self.bins - 1)));
        }
        Ok((b as f64 + 0.5) / self.bins as f64)
    }

    /// Whole bins in a width: `width * bins` rounded half to even, at most `bins`.
    ///
    /// # Errors
    /// If `width` is not finite or the span is under 1.
    pub fn span(&self, width: f64) -> Result<usize, BinsError> {
        if !width.is_finite() {
            return Err(BinsError(format!("a width is finite, got {}", r(width))));
        }
        let span = (width * self.bins as f64)
            .round_ties_even()
            .min(self.bins as f64);
        if span < 1.0 {
            return Err(BinsError(format!(
                "a width of {} is under one of {} bins",
                r(width),
                self.bins
            )));
        }
        Ok(span as usize)
    }

    /// A span of bins as a width, `span / bins`.
    ///
    /// # Errors
    /// If `span` is not in 1..bins.
    pub fn width(&self, span: i64) -> Result<f64, BinsError> {
        self.check_span(span)?;
        Ok(span as f64 / self.bins as f64)
    }

    fn check_span(&self, span: i64) -> Result<(), BinsError> {
        if !(1..=self.bins as i64).contains(&span) {
            return Err(BinsError(format!(
                "a span is 1..{} bins, got {span}",
                self.bins
            )));
        }
        Ok(())
    }

    fn offsets(span: usize) -> std::ops::Range<i64> {
        let half = (span / 2) as i64;
        -half..(span as i64 - half)
    }

    /// The bins `centre + offsets`: wrapped (circular), or those inside the bins (linear).
    fn near(&self, centre: i64, offsets: std::ops::Range<i64>) -> Vec<usize> {
        let n = self.bins as i64;
        offsets
            .map(|o| centre + o)
            .filter_map(|b| {
                if self.circular {
                    Some(b.rem_euclid(n) as usize)
                } else if (0..n).contains(&b) {
                    Some(b as usize)
                } else {
                    None
                }
            })
            .collect()
    }

    /// The bins of the window `span(width)` bins wide centred on `bin(centre)`, in order.
    ///
    /// # Errors
    /// As [`Binning::span`], or if `centre` is not finite.
    pub fn rows(&self, centre: f64, width: f64) -> Result<Vec<usize>, BinsError> {
        if !centre.is_finite() {
            return Err(BinsError(format!("a centre is finite, got {}", r(centre))));
        }
        let span = self.span(width)?;
        Ok(self.near(self.bin(centre) as i64, Self::offsets(span)))
    }

    /// Bins between `a` and `b`: the short way round (circular) or `|a - b|` (linear).
    pub fn gap(&self, a: usize, b: usize) -> usize {
        let d = a.abs_diff(b);
        if !self.circular {
            return d;
        }
        let d = d % self.bins;
        d.min(self.bins - d)
    }

    /// For each bin, the sum of `values` over the window of `span` bins centred on it;
    /// linear: `-inf` where the window does not fit.
    ///
    /// # Errors
    /// If `values` is not `bins` long or `span` is not in 1..bins.
    pub fn window_sums(&self, values: &[f64], span: i64) -> Result<Vec<f64>, BinsError> {
        if values.len() != self.bins {
            return Err(BinsError(format!(
                "window sums take {} values, one per bin, got {}",
                self.bins,
                values.len()
            )));
        }
        self.check_span(span)?;
        let span = span as usize;
        let (before, after) = (span / 2, span - span / 2 - 1);
        if self.circular {
            let padded: Vec<f64> = values[self.bins - before..]
                .iter()
                .chain(values)
                .chain(&values[..after])
                .copied()
                .collect();
            return Ok(convolve_valid(&padded, &vec![1.0; span]));
        }
        let mut sums = vec![f64::NEG_INFINITY; self.bins];
        let valid = convolve_valid(values, &vec![1.0; span]);
        sums[before..self.bins - after].copy_from_slice(&valid);
        Ok(sums)
    }
}

/// numpy's `convolve(a, v, mode="valid")` for `len(a) >= len(v)`: output k is
/// `sum_j a[k + j] * v[len(v) - 1 - j]`, summed in that order.
fn convolve_valid(a: &[f64], v: &[f64]) -> Vec<f64> {
    let m = v.len();
    if a.len() < m {
        return Vec::new();
    }
    (0..=a.len() - m)
        .map(|k| {
            let mut acc = 0.0;
            for j in 0..m {
                acc += a[k + j] * v[m - 1 - j];
            }
            acc
        })
        .collect()
}

/// Python's `round()` of a float: half to even.
fn py_round(v: f64) -> f64 {
    v.round_ties_even()
}

/// The kind one slots row is read as: its kind rounded when finite and 1 or 2, else empty.
pub fn slot_kind(slot: &[f64]) -> SlotKind {
    let kind = slot[SlotCol::Kind as usize];
    if kind.is_finite() {
        match py_round(kind) as i64 {
            1 => return SlotKind::Range,
            2 => return SlotKind::Extra,
            _ => {}
        }
    }
    SlotKind::Empty
}

/// The table rows one slots row names; empty for an empty or malformed slot. Never fails.
pub fn slot_rows(slot: &[f64], binning: &Binning, extras: usize) -> Vec<usize> {
    let kind = slot_kind(slot);
    let centre = slot[SlotCol::Centre as usize];
    if kind == SlotKind::Empty || !centre.is_finite() {
        return Vec::new();
    }
    if kind == SlotKind::Extra {
        let index = py_round(centre);
        return if index >= 0.0 && index < extras as f64 {
            vec![binning.bins + index as usize]
        } else {
            Vec::new()
        };
    }
    let width = slot[SlotCol::Width as usize];
    if !(width.is_finite() && (0.0..1.0).contains(&centre) && width > 0.0 && width <= 1.0) {
        return Vec::new();
    }
    if py_round(width * binning.bins as f64) < 1.0 {
        return Vec::new();
    }
    binning.rows(centre, width).unwrap_or_default()
}

/// The slots matrix of what each slot row holds: `held.len()` x 3, float32.
///
/// # Errors
/// If `span` is not in 1..bins, or a held row is negative.
pub fn encode_slots(
    held: &[Option<i64>],
    binning: &Binning,
    span: i64,
) -> Result<Array2<f32>, BinsError> {
    let width = binning.width(span)?;
    let mut slots = Array2::from_elem((held.len(), SLOT_COLUMNS), f32::NAN);
    for (j, row) in held.iter().enumerate() {
        slots[[j, SlotCol::Kind as usize]] = SlotKind::Empty as u8 as f32;
        let Some(row) = *row else { continue };
        if row < 0 {
            return Err(BinsError(format!("a held row is 0 or more, got {row}")));
        }
        if (row as usize) < binning.bins {
            slots[[j, 0]] = SlotKind::Range as u8 as f32;
            slots[[j, 1]] = binning.centre(row)? as f32;
            slots[[j, 2]] = width as f32;
        } else {
            slots[[j, 0]] = SlotKind::Extra as u8 as f32;
            slots[[j, 1]] = (row as usize - binning.bins) as f32;
        }
    }
    Ok(slots)
}

/// Each slot's rows of `table` summed column by column: k x C, zeros for an empty slot.
///
/// # Errors
/// If `table` has fewer than `bins` rows or `slots` is not k x 3.
pub fn slot_sums(
    table: ArrayView2<'_, f64>,
    slots: ArrayView2<'_, f64>,
    binning: &Binning,
) -> Result<Array2<f64>, BinsError> {
    let (rows, cols) = table.dim();
    if rows < binning.bins {
        return Err(BinsError(format!(
            "a table of {} bins is R x C with R >= {}, got ({rows}, {cols})",
            binning.bins, binning.bins
        )));
    }
    if slots.ncols() != SLOT_COLUMNS {
        return Err(BinsError(format!(
            "slots are k x {SLOT_COLUMNS}, got ({}, {})",
            slots.nrows(),
            slots.ncols()
        )));
    }
    let extras = rows - binning.bins;
    let mut sums = Array2::zeros((slots.nrows(), cols));
    for (j, slot) in slots.rows().into_iter().enumerate() {
        let slot: Vec<f64> = slot.to_vec();
        for row in slot_rows(&slot, binning, extras) {
            for c in 0..cols {
                sums[[j, c]] += table[[row, c]];
            }
        }
    }
    Ok(sums)
}

/// One slot [`pick`] chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    /// What it holds: a bin (its window's centre), or `bins + e` for extra row e.
    pub row: usize,
    /// The slot row it keeps, or `None` for a new slot.
    pub held: Option<usize>,
}

/// The settings of [`pick`] besides the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickRules {
    /// Most slots, at least 1.
    pub count: usize,
    /// Bins per window, 1..bins.
    pub span: usize,
    /// Least cover a new slot needs, 0..1.
    pub min_coverage: f64,
    /// A shown slot's edge, at least 1.
    pub stickiness: f64,
}

/// Up to `count` slots for one table, best first (see Python's `pick` for every rule).
///
/// `part` is the part of the whole the rows stand for; `None` uses `cover`'s sum.
///
/// # Errors
/// If `cover` and `score` differ in length, have fewer than `bins` rows, or `shown` is not
/// `count` long.
pub fn pick(
    cover: &[f64],
    score: &[f64],
    binning: &Binning,
    rules: PickRules,
    shown: &[Option<usize>],
    part: Option<f64>,
) -> Result<Vec<Candidate>, BinsError> {
    let cover: Vec<f64> = cover
        .iter()
        .map(|&v| if v.is_nan() { v } else { v.max(0.0) })
        .collect();
    let score: Vec<f64> = score
        .iter()
        .map(|&v| if v.is_nan() { v } else { v.max(0.0) })
        .collect();
    if cover.len() != score.len() {
        return Err(BinsError(format!(
            "cover and score are on the same rows, got {} and {}",
            cover.len(),
            score.len()
        )));
    }
    if cover.len() < binning.bins {
        return Err(BinsError(format!(
            "a table of {} bins has at least {} rows, got {}",
            binning.bins,
            binning.bins,
            cover.len()
        )));
    }
    if shown.len() != rules.count {
        return Err(BinsError(format!(
            "shown names what each of the {} slot rows held, got {}",
            rules.count,
            shown.len()
        )));
    }
    let whole = part.unwrap_or_else(|| cover.iter().sum());
    if whole <= PART_EPS {
        return Ok(Vec::new());
    }
    let mut chosen = select(
        &cover,
        &score,
        binning,
        rules.span,
        rules.min_coverage,
        rules.stickiness,
        shown,
        rules.count,
    )?;
    if chosen.is_empty() {
        chosen = select(
            &cover,
            &score,
            binning,
            rules.span,
            0.0,
            rules.stickiness,
            shown,
            1,
        )?;
    }
    Ok(chosen)
}

/// `values` convolved with the triangle `half + 1 - |j|`, wrapping when circular.
fn triangle_sums(values: &[f64], binning: &Binning, span: usize) -> Vec<f64> {
    let half = span / 2;
    let kernel: Vec<f64> = (-(half as i64)..=half as i64)
        .map(|j| (half as i64 + 1 - j.abs()) as f64)
        .collect();
    let bins = binning.bins;
    let padded: Vec<f64> = if binning.circular {
        let tiles = half.div_ceil(bins) + 1;
        let ring: Vec<f64> = values
            .iter()
            .copied()
            .cycle()
            .take(bins * (2 * tiles + 1))
            .collect();
        let start = tiles * bins - half;
        ring[start..start + bins + 2 * half].to_vec()
    } else {
        std::iter::repeat_n(0.0, half)
            .chain(values.iter().copied())
            .chain(std::iter::repeat_n(0.0, half))
            .collect()
    };
    convolve_valid(&padded, &kernel)
}

/// numpy's `argmax`: the first index of the largest value (NaN wins, as in numpy).
fn argmax(values: impl Iterator<Item = f64>) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (i, v) in values.enumerate() {
        match best {
            None => best = Some((i, v)),
            Some((_, b)) if b.is_nan() => {}
            Some((_, b)) if v.is_nan() || v > b => best = Some((i, v)),
            _ => {}
        }
    }
    best.map(|(i, _)| i)
}

#[allow(clippy::too_many_arguments)]
fn select(
    cover: &[f64],
    score: &[f64],
    binning: &Binning,
    span: usize,
    floor: f64,
    sticky: f64,
    shown: &[Option<usize>],
    limit: usize,
) -> Result<Vec<Candidate>, BinsError> {
    let bins = binning.bins;
    let win_cover = binning.window_sums(&cover[..bins], span as i64)?;
    let slice_score = binning.window_sums(&score[..bins], span as i64)?;
    let centred = triangle_sums(&score[..bins], binning, span);
    let top = centred
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .max(EPS);
    let rank: Vec<f64> = slice_score
        .iter()
        .zip(&centred)
        .map(|(s, c)| s * (1.0 + TIE * c / top))
        .collect();
    let usable: Vec<bool> = win_cover.iter().map(|&c| c > EPS).collect();
    let mut blocked = vec![false; bins];
    let close = 1 - span as i64..span as i64;

    let mut picked: Vec<(f64, usize, Option<usize>)> = Vec::new();
    let mut windows: Vec<(usize, usize)> = shown
        .iter()
        .enumerate()
        .filter_map(|(j, row)| row.filter(|&r| r < bins).map(|r| (j, r)))
        .collect();
    windows.sort_by(|a, b| {
        slice_score[b.1]
            .partial_cmp(&slice_score[a.1])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (j, old) in windows {
        let near: Vec<usize> = (0..bins)
            .filter(|&b| usable[b] && !blocked[b] && binning.gap(b, old) <= span)
            .collect();
        let mut centre = old;
        if !near.is_empty() {
            let best = near[argmax(near.iter().map(|&b| rank[b])).expect("not empty")];
            if blocked[old] || slice_score[best] > sticky * slice_score[old] {
                centre = best;
            }
        }
        if blocked[centre] || win_cover[centre] <= EPS || win_cover[centre] * sticky < floor {
            continue;
        }
        picked.push((slice_score[centre] * sticky, centre, Some(j)));
        for b in binning.near(centre as i64, close.clone()) {
            blocked[b] = true;
        }
    }

    let mut candidates: Vec<f64> = (0..bins)
        .map(|b| {
            if usable[b] && !blocked[b] && win_cover[b] >= floor {
                rank[b]
            } else {
                f64::NEG_INFINITY
            }
        })
        .collect();
    for _ in 0..limit {
        let centre = argmax(candidates.iter().copied()).expect("bins >= 1");
        if candidates[centre] == f64::NEG_INFINITY {
            break;
        }
        picked.push((slice_score[centre], centre, None));
        for b in binning.near(centre as i64, close.clone()) {
            candidates[b] = f64::NEG_INFINITY;
        }
    }

    for (row, &part) in cover.iter().enumerate().skip(bins) {
        let held = shown.iter().position(|s| *s == Some(row));
        let margin = if held.is_none() { 1.0 } else { sticky };
        if part > EPS && part * margin >= floor {
            picked.push((score[row] * margin, row, held));
        }
    }
    picked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(picked
        .into_iter()
        .take(limit)
        .map(|(_, row, held)| Candidate { row, held })
        .collect())
}

/// What each slot row holds now: kept slots stay, new ones take rows their kind freed.
///
/// # Errors
/// If more slots are chosen than there are rows, or two keep one row.
pub fn assign(
    chosen: &[Candidate],
    shown: &[Option<usize>],
    binning: &Binning,
) -> Result<Vec<Option<usize>>, BinsError> {
    if chosen.len() > shown.len() {
        return Err(BinsError(format!(
            "{} slots chosen for {} slot rows",
            chosen.len(),
            shown.len()
        )));
    }
    let mut rows: Vec<Option<usize>> = vec![None; shown.len()];
    for slot in chosen {
        let Some(held) = slot.held else { continue };
        if held >= shown.len() {
            return Err(BinsError(format!(
                "slot row {held} is not one of the {} rows",
                shown.len()
            )));
        }
        if rows[held].is_some() {
            return Err(BinsError(format!("two slots keep slot row {held}")));
        }
        rows[held] = Some(slot.row);
    }
    let bins = binning.bins;
    let mut freed: Vec<usize> = (0..shown.len())
        .filter(|&j| shown[j].is_some() && rows[j].is_none())
        .collect();
    for slot in chosen {
        if slot.held.is_some() {
            continue;
        }
        let window = slot.row < bins;
        let own: Vec<usize> = freed
            .iter()
            .copied()
            .filter(|&j| (shown[j].expect("freed rows held") < bins) == window)
            .collect();
        let new = if !own.is_empty() {
            let new = if window {
                *own.iter()
                    .min_by_key(|&&j| (binning.gap(shown[j].expect("held"), slot.row), j))
                    .expect("not empty")
            } else {
                *own.iter()
                    .min_by_key(|&&j| (shown[j] != Some(slot.row), j))
                    .expect("not empty")
            };
            freed.retain(|&j| j != new);
            new
        } else {
            let new = rows
                .iter()
                .position(Option::is_none)
                .expect("fewer slots than rows");
            freed.retain(|&j| j != new);
            new
        };
        rows[new] = Some(slot.row);
    }
    Ok(rows)
}
