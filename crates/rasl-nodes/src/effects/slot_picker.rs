//! SlotPicker: which windows of bins (and which extra rows) a binned table's main parts take.
//! A port of `nodes/effects/slot_picker.py`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputCountError, InputPortSpec,
    InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize,
    PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::bins::{
    assign_into, encode_slots_into, pick_into, Binning, BinsError, Candidate, PickRules,
    PickScratch, SLOTS_LAYOUT, SLOT_COLUMNS,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, node_accessors, parse, schema, stamp as stamp_header, NodeBase,
};

/// Default window width, a fraction of the range: 22 degrees of hue, in turns.
pub const DEFAULT_WIDTH: f64 = 22.0 / 360.0;

fn default_count() -> i64 {
    4
}
fn yes() -> bool {
    true
}
fn default_width() -> f64 {
    DEFAULT_WIDTH
}
fn default_min_coverage() -> f64 {
    0.03
}
fn default_stickiness() -> f64 {
    1.2
}

/// Settings of a SlotPicker node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotPickerConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// How many slots (rows of slots), 1..64.
    #[serde(default = "default_count")]
    pub count: i64,
    /// Rows after the bins that are extra rows (each competes alone), 0 or more.
    #[serde(default)]
    pub extras: i64,
    /// Whether position 1 wraps to 0 (an angle, such as hue).
    #[serde(default = "yes")]
    pub circular: bool,
    /// Each window's width, a fraction of the range over 0 up to 1, rounded to whole bins: at
    /// least one bin of cover's, checked at load.
    #[serde(default = "default_width")]
    pub width: f64,
    /// Least cover (sum of cover over its rows) a slot needs to be taken, 0..1.
    #[serde(default = "default_min_coverage")]
    pub min_coverage: f64,
    /// Edge a slot already shown has over a newcomer, 1..3.
    #[serde(default = "default_stickiness")]
    pub stickiness: f64,
}

crate::support::with_base!(SlotPickerConfig);

impl SlotPickerConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::range("count", c.count as f64, 1.0, 64.0)?;
        check::ge("extras", c.extras as f64, 0.0)?;
        check::gt("width", c.width, 0.0)?;
        check::le("width", c.width, 1.0)?;
        check::range("min_coverage", c.min_coverage, 0.0, 1.0)?;
        check::range("stickiness", c.stickiness, 1.0, 3.0)?;
        Ok(c)
    }
}

/// Picks a binned table's `count` main parts (slots), each keeping its row: the decision, not
/// the sums. See the Python node for the rules; decisions move once per new set of input
/// timestamps, and `slots` is written on every pull once every connected input has come.
///
/// A reload that changes `count`, `extras` or `circular` is [`UpdatePlan::Restart`](rasl_graph::UpdatePlan::Restart)
/// (the runtime restarts the node); one whose `width` is under one bin of a table it was built
/// for or has decided on is refused whole.
pub struct SlotPickerNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    count: usize,
    extras: i64,
    circular: bool,
    width: f64,
    min_coverage: f64,
    stickiness: f64,
    /// The binnings of the tables built for or decided on, by rows: what a reload's `width`
    /// is checked against. In a `RefCell` because `output_counts` takes `&self` (a node is
    /// `Send`, not `Sync`, so no lock is needed on the show thread).
    binnings: RefCell<BTreeMap<i64, Binning>>,
    /// The input timestamps last decided on: cover, score and, when gated, part.
    pair: Option<(f64, f64, Option<f64>)>,
    /// The newest of them: the held slots' timestamp.
    stamp: f64,
    held: Vec<Option<usize>>,
    /// The held slots (`count` x 3), written on every pull once decided.
    slots: Option<Array2<f32>>,
    /// Working arrays of a decision, kept so a pull allocates nothing.
    work: Work,
    /// The header of every commit (a plain matrix), kept so a pull allocates nothing.
    header: rasl_graph::FrameHeader,
}

/// A decision's working arrays.
#[derive(Default)]
struct Work {
    cover: Vec<f64>,
    score: Vec<f64>,
    part: Vec<f64>,
    chosen: Vec<Candidate>,
    next_held: Vec<Option<usize>>,
    encoded: Option<Array2<f32>>,
    pick: PickScratch,
}

impl SlotPickerNode {
    /// A node with these settings; `slots` declares `count` rows.
    pub fn new(config: &SlotPickerConfig) -> Self {
        let count = config.count as usize;
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("slot_picker.{}", config.base.id).into();
        let header = header(&base, &topic, 0.0, &MATRIX);
        Self {
            base,
            inputs: PortSpecs::new([
                (
                    "cover",
                    InputPortSpec::new(&MATRIX)
                        .components(1)
                        .describe("R x 1, >= 0 (negatives taken as 0): each row's part"),
                ),
                (
                    "score",
                    InputPortSpec::new(&MATRIX)
                        .components(1)
                        .describe("R x 1, >= 0 (negatives taken as 0): each row's score"),
                ),
                (
                    "part",
                    InputPortSpec::new(&MATRIX)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe(
                            "Optional, 1 x 1: the part of the whole the rows stand for, when \
                             measured elsewhere; at or under PART_EPS every slot is empty (else \
                             the cover's sum decides)",
                        ),
                ),
            ]),
            outputs: PortSpecs::new([(
                "slots",
                OutputPortSpec::new(&MATRIX)
                    .components(SLOT_COLUMNS)
                    .count(CountSpec::Fixed(count))
                    .describe(format!("The slots ({SLOTS_LAYOUT})")),
            )]),
            count,
            extras: config.extras,
            circular: config.circular,
            width: config.width,
            min_coverage: config.min_coverage,
            stickiness: config.stickiness,
            binnings: RefCell::new(BTreeMap::new()),
            pair: None,
            stamp: 0.0,
            held: vec![None; count],
            slots: None,
            work: Work::default(),
            header,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&SlotPickerConfig::parse(value)?)))
    }

    /// What each slot row holds now: a bin (a window's centre), `bins + e` (extra row e), or
    /// `None`.
    pub fn held(&self) -> &[Option<usize>] {
        &self.held
    }

    /// The window width in use, a fraction of the range.
    pub fn width(&self) -> f64 {
        self.width
    }

    /// The edge a shown slot has, in use.
    pub fn stickiness(&self) -> f64 {
        self.stickiness
    }

    /// The binning of a table of `rows` rows, kept per rows.
    fn binning(&self, rows: i64) -> Result<Binning, BinsError> {
        let mut binnings = self.binnings.borrow_mut();
        if let Some(b) = binnings.get(&rows) {
            return Ok(*b);
        }
        let b = Binning::from_rows(rows, self.extras, self.circular)?;
        binnings.insert(rows, b);
        Ok(b)
    }

    /// Move the held slots for the inputs in `self.work` (`pick`, then `assign`) and encode
    /// them as the slots matrix: the held rows and slots change only once the whole
    /// decision has succeeded.
    fn decide(&mut self, part: Option<f64>) -> Result<(), BinsError> {
        let rows = self.work.cover.len();
        if self.work.score.len() != rows {
            return Err(BinsError(format!(
                "cover has {rows} rows and score {}",
                self.work.score.len()
            )));
        }
        let binning = self.binning(rows as i64)?;
        let span = binning.span(self.width)?;
        let rules = PickRules {
            count: self.count,
            span,
            min_coverage: self.min_coverage,
            stickiness: self.stickiness,
        };
        let w = &mut self.work;
        pick_into(
            &w.cover,
            &w.score,
            &binning,
            rules,
            &self.held,
            part,
            &mut w.pick,
            &mut w.chosen,
        )?;
        assign_into(
            &w.chosen,
            &self.held,
            &binning,
            &mut w.next_held,
            &mut w.pick,
        )?;
        let held = &w.next_held;
        let encoded = w
            .encoded
            .get_or_insert_with(|| Array2::zeros((held.len(), SLOT_COLUMNS)));
        encode_slots_into(
            held.iter().map(|h| h.map(|r| r as i64)),
            &binning,
            span as i64,
            encoded.view_mut(),
        )?;
        std::mem::swap(&mut self.held, &mut w.next_held);
        std::mem::swap(&mut self.slots, &mut w.encoded);
        Ok(())
    }
}

/// `frame`'s values, as float64, into `out`.
fn column_into(
    frame: &rasl_signal::Frame,
    node: &str,
    out: &mut Vec<f64>,
) -> Result<(), NodeError> {
    out.clear();
    out.extend(matrix_of(frame, node)?.data().iter().map(|&v| f64::from(v)));
    Ok(())
}

impl SlotPickerNode {
    /// Whether this running node can take `width`: it must be one bin or more of every
    /// table it was built for or has decided on (Python's `update_config` refuses the whole
    /// reload otherwise). The registered reload check sees only the old and new settings,
    /// not these tables, so this runs from [`Node::check_update`].
    ///
    /// # Errors
    /// [`NodeConfigError`] naming the table's bins, with Python's message.
    fn width_fits(&self, width: f64) -> Result<(), NodeConfigError> {
        let binnings = self.binnings.borrow();
        for binning in binnings.values() {
            if let Err(e) = binning.span(width) {
                return Err(NodeConfigError::node(format!(
                    "SlotPicker {}: {}; no setting was applied",
                    self.base.id(),
                    e.0
                )));
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Node for SlotPickerNode {
    node_accessors!();

    fn check_update(&self, update: &(dyn std::any::Any + Send)) -> Result<(), NodeConfigError> {
        let c = update
            .downcast_ref::<SlotPickerConfig>()
            .expect("update gives a SlotPickerConfig");
        self.width_fits(c.width)
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = *update
            .downcast::<SlotPickerConfig>()
            .expect("update gives a SlotPickerConfig");
        self.width = c.width;
        self.min_coverage = c.min_coverage;
        self.stickiness = c.stickiness;
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let id = self.base.id();
        let on = |port: &str, message: String| InputCountError {
            port: port.to_string(),
            message,
        };
        let Some(rows) = inputs.get("cover").and_then(|c| c.count) else {
            return Err(on(
                "cover",
                format!("SlotPicker {id}: cover's rows must be known when the graph is built"),
            ));
        };
        let rows = rows as i64;
        if rows - self.extras < 1 {
            return Err(on(
                "cover",
                format!(
                    "SlotPicker {id}: cover's {rows} rows with extras {} leave no bin",
                    self.extras
                ),
            ));
        }
        self.binning(rows)
            .and_then(|b| b.span(self.width))
            .map_err(|e| {
                on(
                    "cover",
                    format!(
                        "SlotPicker {id}: {}: set width to 1 bin or more for cover's {rows} rows",
                        e.0
                    ),
                )
            })?;
        let score = inputs.get("score").and_then(|s| s.count);
        if score != Some(rows as usize) {
            let got = score.map_or("not known".to_string(), |n| n.to_string());
            return Err(on(
                "score",
                format!("SlotPicker {id}: score has the rows of cover ({rows}), got {got}"),
            ));
        }
        Ok(BTreeMap::new())
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let cover = io.read("cover")?.cloned();
        let score = io.read("score")?.cloned();
        let gated = io.connected("part");
        let part = if gated {
            io.read("part")?.cloned()
        } else {
            None
        };
        if let (Some(cover), Some(score)) = (&cover, &score) {
            if part.is_some() || !gated {
                let stamps = (
                    cover.timestamp(),
                    score.timestamp(),
                    part.as_ref().map(rasl_signal::Frame::timestamp),
                );
                if self.pair != Some(stamps) {
                    let id = self.base.id();
                    column_into(cover, id, &mut self.work.cover)?;
                    column_into(score, id, &mut self.work.score)?;
                    let part = match &part {
                        Some(p) => {
                            column_into(p, id, &mut self.work.part)?;
                            Some(self.work.part.first().copied().unwrap_or(f64::NAN))
                        }
                        None => None,
                    };
                    // Taken only once decided: timestamps whose decision failed are decided
                    // again on the next pull, and the old slots are never written under them
                    if let Err(e) = self.decide(part) {
                        return Err(NodeError::new(format!(
                            "SlotPicker {}: {}",
                            self.base.id(),
                            e.0
                        )));
                    }
                    self.stamp = stamps
                        .0
                        .max(stamps.1)
                        .max(stamps.2.unwrap_or(f64::NEG_INFINITY));
                    self.pair = Some(stamps);
                }
            }
        }
        let Some(slots) = &self.slots else {
            return Ok(());
        };
        stamp_header(&mut self.header, &self.base, self.stamp);
        io.acquire_with("slots", slots.nrows(), Some(SLOT_COLUMNS))?
            .buf
            .assign(slots);
        io.commit("slots", &self.header)
    }
}

/// The reload check ([`NodeType::with_update`]): a change of `count`, `extras` or `circular` restarts the node
/// (Python's `restart_on_change`); any other change is taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (SlotPickerConfig::parse(old)?, SlotPickerConfig::parse(new)?);
    if c.count != o.count || c.extras != o.extras || c.circular != o.circular {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "SlotPickerNode",
    NodeKind::Transform,
    SlotPickerNode::build,
    schema::<SlotPickerConfig>
)
.with_update(update)
.with_aliases(&["SlotPicker"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::Frame;
    use serde_json::json;

    const EMPTY: f32 = 0.0;
    const HUE: f32 = 1.0;
    const NEUTRAL: f32 = 2.0;

    /// Ports with `part` left unconnected unless asked.
    struct Io {
        inner: TestIo,
        part_connected: bool,
    }

    impl Io {
        fn new(node: &SlotPickerNode) -> Self {
            Self {
                inner: TestIo::for_node(node),
                part_connected: false,
            }
        }
        fn slots(&self) -> Option<&Frame> {
            self.inner.last("slots")
        }
    }

    /// Pull `node` through `io` and publish what it wrote, as the runtime does.
    fn pull_io(
        node: &mut SlotPickerNode,
        tick: &TickContext,
        io: &mut Io,
    ) -> Result<(), NodeError> {
        let pulled = node.pull(tick, io);
        if pulled.is_ok() {
            io.inner.publish();
        } else {
            io.inner.discard();
        }
        pulled
    }

    impl PortIo for Io {
        fn read(&self, port: &str) -> Result<Option<&Frame>, NodeError> {
            self.inner.read(port)
        }
        fn write(&mut self, port: &str, frame: Frame) -> Result<(), NodeError> {
            self.inner.write(port, frame)
        }
        fn acquire_with(
            &mut self,
            port: &str,
            rows: usize,
            components: Option<usize>,
        ) -> Result<rasl_graph::Acquired<'_>, NodeError> {
            self.inner.acquire_with(port, rows, components)
        }
        fn commit(
            &mut self,
            port: &str,
            header: &rasl_graph::FrameHeader,
        ) -> Result<(), NodeError> {
            self.inner.commit(port, header)
        }
        fn previous(&self, port: &str) -> Option<ndarray::ArrayView2<'_, f32>> {
            self.inner.previous(port)
        }
        fn connected(&self, port: &str) -> bool {
            port != "part" || self.part_connected
        }
        fn carries(&self, port: &str) -> Option<&'static rasl_signal::PayloadType> {
            self.inner.carries(port)
        }
    }

    fn picker(settings: serde_json::Value) -> SlotPickerNode {
        SlotPickerNode::new(&SlotPickerConfig::parse(&with_id("pick", settings)).unwrap())
    }

    fn column_frame(values: &[f64], stamp: f64) -> Frame {
        let v: Vec<f32> = values.iter().map(|&x| x as f32).collect();
        frame(stamp, col(&v))
    }

    /// The slots after one pull with `cover` and `score` (`cover` when None) stamped `stamp`.
    fn picked(
        node: &mut SlotPickerNode,
        io: &mut Io,
        cover: &[f64],
        score: Option<&[f64]>,
        stamp: f64,
        n: u64,
    ) -> ndarray::Array2<f32> {
        io.inner.set("cover", column_frame(cover, stamp));
        io.inner
            .set("score", column_frame(score.unwrap_or(cover), stamp));
        pull_io(node, &tick(n, n as f64 * 0.025, 0.025), io).unwrap();
        data(io.slots().unwrap()).to_owned()
    }

    fn pick_once(settings: serde_json::Value, cover: &[f64]) -> ndarray::Array2<f32> {
        let mut node = picker(settings);
        let mut io = Io::new(&node);
        picked(&mut node, &mut io, cover, None, 0.0, 0)
    }

    fn size(rows: Option<usize>) -> InputSize {
        InputSize {
            count: rows,
            components: Some(1),
        }
    }

    fn counts(
        node: &SlotPickerNode,
        cover: Option<usize>,
        score: Option<usize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        node.output_counts(&BTreeMap::from([
            ("cover".to_string(), size(cover)),
            ("score".to_string(), size(score)),
        ]))
    }

    fn table_361(cells: &[(usize, f64)]) -> Vec<f64> {
        let mut t = vec![0.0; 361];
        for &(i, v) in cells {
            t[i] = v;
        }
        t
    }

    fn kinds(slots: &ndarray::Array2<f32>) -> Vec<f32> {
        slots.column(0).to_vec()
    }

    #[test]
    fn test_a_linear_table_of_8_bins_takes_only_windows_that_fit() {
        for extras in [0usize, 1] {
            // 2.4 bins: a span of 2
            let settings = json!({"count": 2, "extras": extras, "circular": false, "width": 0.3,
                                  "min_coverage": 0.0});
            let mut ends = vec![0.4, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.4];
            ends.extend(std::iter::repeat_n(0.0, extras));
            let slots = pick_once(settings, &ends);
            assert_eq!(kinds(&slots), [HUE, HUE]);
            let mut centres: Vec<i64> = slots
                .column(1)
                .iter()
                .map(|&c| (f64::from(c) * 8.0).floor() as i64)
                .collect();
            centres.sort_unstable();
            assert_eq!(centres, [1, 7]); // centre 0 does not fit, and 7 and 0 never join
            assert_eq!(slots.column(2).to_vec(), [(2.0f64 / 8.0) as f32; 2]);
            if extras == 1 {
                let slots = pick_once(
                    json!({"count": 2, "extras": 1, "circular": false, "width": 0.3}),
                    &[0.0, 0.0, 0.0, 0.3, 0.0, 0.0, 0.0, 0.0, 0.5],
                );
                assert_eq!(slots.row(0).to_vec()[..2], [NEUTRAL, 0.0]); // the extra row
                assert_eq!(slots[[1, 0]], HUE); // then the window
                assert_eq!((f64::from(slots[[1, 1]]) * 8.0).floor() as i64, 3);
            }
        }
    }

    #[test]
    fn test_a_new_extra_row_takes_the_row_another_extra_row_freed() {
        // 8 bins: a span of 2
        let mut node = picker(
            json!({"count": 3, "extras": 2, "circular": true, "width": 0.25, "min_coverage": 0.05}),
        );
        let mut io = Io::new(&node);
        let first = [0.6, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.3];
        picked(&mut node, &mut io, &first, None, 0.0, 0); // two windows, then extra row 1
        assert_eq!(node.held(), [Some(0), Some(4), Some(9)]);
        let next = [0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.3, 0.0];
        let slots = picked(&mut node, &mut io, &next, None, 1.0, 1); // 0 and extra row 1 go
                                                                     // extra row 0 takes extra row 1's row, not the lower row the window freed
        assert_eq!(node.held(), [None, Some(4), Some(8)]);
        assert_eq!(slots.row(2).to_vec()[..2], [NEUTRAL, 0.0]);
        assert_eq!(slots[[0, 0]], EMPTY);
    }

    #[test]
    fn test_nothing_is_written_before_both_inputs_and_the_stamp_is_the_newer_of_the_pair() {
        let mut node = picker(json!({"count": 2, "extras": 1}));
        let mut io = Io::new(&node);
        let table = table_361(&[(100, 0.6), (360, 0.4)]);
        pull_io(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert!(io.slots().is_none()); // nothing before an input
        io.inner.set("cover", column_frame(&table, 1.5));
        pull_io(&mut node, &tick(1, 0.025, 0.025), &mut io).unwrap();
        assert!(io.slots().is_none()); // nor before both
        io.inner.set("score", column_frame(&table, 1.7));
        pull_io(&mut node, &tick(2, 0.05, 0.025), &mut io).unwrap();
        let frame = io.slots().unwrap();
        assert_eq!(frame.timestamp(), 1.7);
        assert_eq!(kinds(&data(frame).to_owned()), [HUE, NEUTRAL]);
    }

    #[test]
    fn test_a_connected_part_is_held_to_part_eps_in_place_of_the_cover_sum() {
        let mut node = picker(json!({"count": 2, "extras": 1}));
        let mut io = Io::new(&node);
        io.part_connected = true; // connected, as the runtime marks it
                                  // under PART_EPS: alone, the cover's sum would empty every slot
        let faint = table_361(&[(100, 5e-7)]);
        io.inner.set("cover", column_frame(&faint, 1.0));
        io.inner.set("score", column_frame(&faint, 1.0));
        pull_io(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert!(io.slots().is_none()); // nothing before the connected part has come
        io.inner.set("part", column_frame(&[0.5], 1.2));
        pull_io(&mut node, &tick(1, 0.025, 0.025), &mut io).unwrap();
        let frame = io.slots().unwrap();
        assert_eq!(frame.timestamp(), 1.2);
        assert_eq!(kinds(&data(frame).to_owned()), [HUE, EMPTY]); // a part of 0.5
        let full = table_361(&[(100, 0.9)]);
        io.inner.set("cover", column_frame(&full, 2.0));
        io.inner.set("score", column_frame(&full, 2.0));
        io.inner.set("part", column_frame(&[1e-6], 2.0));
        pull_io(&mut node, &tick(2, 0.05, 0.025), &mut io).unwrap();
        assert_eq!(kinds(&data(io.slots().unwrap()).to_owned()), [EMPTY, EMPTY]);
        // at PART_EPS
    }

    #[test]
    fn test_decisions_move_once_per_new_pair_of_timestamps_and_slots_are_written_on_every_pull() {
        let settings = json!({"count": 2, "extras": 1, "min_coverage": 0.03});
        let mut node = picker(settings.clone());
        let mut io = Io::new(&node);
        let blue_red = table_361(&[(264, 0.7), (29, 0.3)]);
        let first = picked(&mut node, &mut io, &blue_red, None, 1.5, 0);
        assert_eq!(first.dim(), (2, 3));
        // red now under the limit
        let outcome = reload(
            "SlotPickerNode",
            &mut node,
            &with_id("pick", settings),
            &with_id(
                "pick",
                json!({"count": 2, "extras": 1, "min_coverage": 0.5}),
            ),
        );
        assert!(matches!(outcome, Reloaded::Applied));
        for n in 0..10 {
            // the same pair, pulled again: nothing recomputed, the new limit not yet applied
            pull_io(&mut node, &tick(1 + n, 0.0, 0.025), &mut io).unwrap();
            let frame = io.slots().unwrap();
            assert_eq!(frame.timestamp(), 1.5);
            let now = data(frame).to_owned();
            assert!(now
                .iter()
                .zip(first.iter())
                .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())));
        }
        // a new timestamp: decided again, with the new limit
        let moved = picked(&mut node, &mut io, &blue_red, None, 2.0, 20);
        assert_ne!(kinds(&moved), kinds(&first));
    }

    #[test]
    fn test_a_reload_restarts_it_for_a_new_count_extras_or_circular_and_takes_the_rest_in_place() {
        let mut node = picker(json!({"count": 2, "extras": 1}));
        let first = with_id("pick", json!({"count": 2, "extras": 1}));
        let outcome = reload(
            "SlotPickerNode",
            &mut node,
            &first,
            &with_id(
                "pick",
                json!({"count": 2, "extras": 1, "width": 0.1, "min_coverage": 0.2,
                   "stickiness": 2.0, "metadata": {"a": "1"}}),
            ),
        );
        assert!(matches!(outcome, Reloaded::Applied));
        assert_eq!(node.metadata().len(), 1);
        for changed in [
            json!({"count": 3, "extras": 1}),
            json!({"count": 2, "extras": 2}),
            json!({"count": 2, "extras": 1, "circular": false}),
        ] {
            let outcome = reload(
                "SlotPickerNode",
                &mut node,
                &first,
                &with_id("pick", changed),
            );
            assert!(matches!(outcome, Reloaded::Restart));
        }
    }

    #[test]
    fn test_output_counts_needs_known_rows_that_leave_a_bin_and_equal_rows_on_both_inputs() {
        let node = picker(json!({"count": 4, "extras": 1}));
        assert!(counts(&node, Some(361), Some(361)).unwrap().is_empty());
        for (cover, score, port) in [
            (Some(361), Some(362), "score"),
            (Some(361), None, "score"),
            (None, Some(361), "cover"),
            (Some(1), Some(1), "cover"), // rows - extras: no bin
        ] {
            assert_eq!(counts(&node, cover, score).unwrap_err().port, port);
        }
    }

    #[test]
    fn test_width_is_any_fraction_of_the_range_over_0_up_to_all_of_it() {
        assert_eq!(DEFAULT_WIDTH, 22.0 / 360.0);
        for good in [1e-6, 4.0 / 360.0, 0.34, 0.5, 1.0] {
            let c = SlotPickerConfig::parse(&with_id("pick", json!({"width": good}))).unwrap();
            assert_eq!(c.width, good);
        }
        for bad in [0.0, -0.1, 1.0001, 22.0] {
            assert!(SlotPickerConfig::parse(&with_id("pick", json!({"width": bad}))).is_err());
        }
    }

    #[test]
    fn test_a_window_as_wide_as_the_range_takes_every_bin() {
        for circular in [true, false] {
            let slots = pick_once(
                json!({"count": 2, "circular": circular, "width": 1.0, "min_coverage": 0.0}),
                &[0.1, 0.0, 0.3, 0.0, 0.0, 0.2, 0.0, 0.4],
            );
            assert_eq!(slots[[0, 0]], HUE);
            assert_eq!(slots[[0, 2]], 1.0); // one window of all 8 bins
            assert_eq!(slots[[1, 0]], EMPTY); // no second centre a whole range from the first
            assert!(counts(&picker(json!({"width": 1.0})), Some(8), Some(8))
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn test_a_width_under_one_bin_of_cover_is_a_load_error_on_cover() {
        // The default width (22/360) is under one bin of an 8-bin table
        for circular in [true, false] {
            let node = picker(json!({"count": 1, "circular": circular}));
            let error = counts(&node, Some(8), Some(8)).unwrap_err();
            assert_eq!(error.port, "cover");
            assert!(
                error.message.contains("under one of 8 bins"),
                "{}",
                error.message
            );
            let node = picker(json!({"count": 1, "circular": circular, "width": 0.125}));
            assert!(counts(&node, Some(8), Some(8)).unwrap().is_empty());
        }
        let node = picker(json!({"count": 1, "extras": 1}));
        assert!(counts(&node, Some(13), Some(13)).unwrap().is_empty());
    }

    #[test]
    fn test_a_pair_whose_decision_fails_is_decided_again_and_never_written_as_the_old_slots() {
        // 8 bins: a span of 2
        let mut node = picker(json!({"count": 2, "width": 0.25, "min_coverage": 0.0}));
        let mut io = Io::new(&node);
        let table = [0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0];
        picked(&mut node, &mut io, &table, None, 0.0, 0);
        let written = io.inner.written("slots").len();
        let mut longer = table.to_vec();
        longer.push(0.0);
        io.inner.set("cover", column_frame(&table, 1.0));
        io.inner.set("score", column_frame(&longer, 1.0)); // 9 against 8
        for n in 1..=3 {
            // every pull with the failed pair fails again, and writes nothing
            let error = pull_io(&mut node, &tick(n, 0.0, 0.025), &mut io).unwrap_err();
            assert!(error.to_string().contains("8 rows and score 9"), "{error}");
            assert_eq!(io.inner.written("slots").len(), written);
        }
        io.inner.set("score", column_frame(&table, 1.0));
        pull_io(&mut node, &tick(4, 0.1, 0.025), &mut io).unwrap(); // a good pair: decided and stamped
        assert_eq!(io.slots().unwrap().timestamp(), 1.0);
    }

    #[test]
    fn test_a_reload_whose_width_is_under_one_bin_of_a_table_seen_is_refused_whole() {
        let mut node = picker(json!({"count": 2, "width": 0.25, "min_coverage": 0.0}));
        assert!(counts(&node, Some(16), Some(16)).unwrap().is_empty()); // built for 16 rows
        let first = with_id(
            "pick",
            json!({"count": 2, "width": 0.25, "min_coverage": 0.0}),
        );
        let at = |width: f64| {
            with_id(
                "pick",
                json!({"count": 2, "width": width, "stickiness": 2.0}),
            )
        };
        let refused = |node: &mut SlotPickerNode, width: f64, bins: &str| {
            let Reloaded::Refused(e) = reload("SlotPickerNode", node, &first, &at(width)) else {
                panic!("width {width} was taken");
            };
            assert!(
                e.message.contains(&format!("under one of {bins} bins")),
                "{}",
                e.message
            );
            assert_eq!((node.width, node.stickiness), (0.25, 1.2)); // nothing taken
        };
        refused(&mut node, 0.03, "16");
        let mut io = Io::new(&node);
        picked(
            &mut node,
            &mut io,
            &[0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0],
            None,
            0.0,
            0,
        ); // and decided on 8
        refused(&mut node, 0.05, "8");
        let outcome = reload("SlotPickerNode", &mut node, &first, &at(0.125)); // 2 of 16, 1 of 8
        assert!(matches!(outcome, Reloaded::Applied));
        assert_eq!((node.width, node.stickiness), (0.125, 2.0));
    }

    #[test]
    fn test_rows_that_differ_or_leave_no_bin_at_run_time_raise() {
        let mut node = picker(json!({"count": 1, "extras": 1}));
        let mut io = Io::new(&node);
        io.inner.set("cover", column_frame(&[0.5, 0.5, 0.0], 0.0));
        io.inner.set("score", column_frame(&[0.5, 0.5], 0.0));
        let error = pull_io(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
        assert!(error.to_string().contains("pick"));
        io.inner.set("cover", column_frame(&[0.5], 1.0));
        io.inner.set("score", column_frame(&[0.5], 1.0));
        let error = pull_io(&mut node, &tick(1, 0.025, 0.025), &mut io).unwrap_err();
        assert!(error.to_string().contains("pick"));
    }

    #[test]
    fn test_stickiness_out_of_range_is_refused() {
        // The range half of test_stickiness_1_flips_the_slot_on_a_near_tie_and_the_default_holds_it
        for bad in [0.99, 3.01] {
            assert!(SlotPickerConfig::parse(&with_id("pick", json!({"stickiness": bad}))).is_err());
        }
    }
}
