//! CueStack: N looks and triggered, timed moves between them, after the RATS show library's
//! TransGroup. Rust only: Python has no cue stack.
//!
//! The behaviour is pinned in the design "Rust rasl: remaining features design", section 1.
//! Where the design is silent this module decides, and each such choice is marked
//! "(choice)" in the docs below.

use std::collections::BTreeMap;
use std::sync::Arc;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, Edge, FrameHeader, InputCountError,
    InputPortSpec, InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec,
    OutputSize, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{quintic, Frame, MatrixPayload, PayloadType, BOOL, MATRIX};
use serde::Deserialize;

use crate::support::{check, header, node_accessors, parse, schema, stamp, NodeBase};

/// The most cues one stack holds.
pub const MAX_CUES: usize = 256;
/// The longest fade, delay or follow, in seconds: the reload transition's cap.
pub const MAX_SECONDS: f64 = 3600.0;

/// One cue's settings.
#[derive(Debug, Clone, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CueConfig {
    /// A name for `home` to refer to; unique within the stack when given.
    #[serde(default)]
    pub name: Option<String>,
    /// Seconds of wall time the fade into this cue takes, 0 to 3600 (0 cuts).
    #[serde(default)]
    pub fade: f64,
    /// Seconds of wall time between the move being triggered and its fade starting, 0 to 3600.
    #[serde(default)]
    pub delay: f64,
    /// When set, seconds after the fade into this cue ends to `go` on by itself, 0 to 3600.
    #[serde(default)]
    pub follow: Option<f64>,
}

/// The cue shown at start: an index or a cue's name.
#[derive(Debug, Clone, PartialEq, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum CueRef {
    /// A 0-based index.
    Index(i64),
    /// A cue's `name`.
    Name(String),
}

impl Default for CueRef {
    fn default() -> Self {
        Self::Index(0)
    }
}

/// Settings of a CueStack node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CueStackConfig {
    /// The node settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// One entry per cue, 1 to 256: input `cue<i>` is entry i's look. In a config file each
    /// is a `cues { ... }` block, repeated; one block alone is one cue.
    #[serde(deserialize_with = "one_or_many")]
    #[schemars(with = "Vec<CueConfig>")]
    pub cues: Vec<CueConfig>,
    /// The cue shown at start (default 0).
    #[serde(default)]
    pub home: CueRef,
    /// Whether `go` on the last cue goes to the first (and `back` on the first to the last).
    #[serde(default)]
    pub wrap: bool,
}

crate::support::with_base!(CueStackConfig);

/// A list, or one entry alone (a config block written once reads as a map, not a list).
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<CueConfig>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<CueConfig>),
        One(CueConfig),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::Many(v) => v,
        OneOrMany::One(c) => vec![c],
    })
}

impl CueStackConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for no cues or more than [`MAX_CUES`], a time out of 0 to
    /// [`MAX_SECONDS`], a name given twice, or a `home` that names no cue.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::min_length("cues", c.cues.len(), 1)?;
        check::le("cues", c.cues.len() as f64, MAX_CUES as f64)
            .map_err(|_| NodeConfigError::field("cues", format!("at most {MAX_CUES} cues")))?;
        let mut names = std::collections::BTreeSet::new();
        for (i, cue) in c.cues.iter().enumerate() {
            check::range(&format!("cues[{i}].fade"), cue.fade, 0.0, MAX_SECONDS)?;
            check::range(&format!("cues[{i}].delay"), cue.delay, 0.0, MAX_SECONDS)?;
            if let Some(f) = cue.follow {
                check::range(&format!("cues[{i}].follow"), f, 0.0, MAX_SECONDS)?;
            }
            if let Some(name) = &cue.name {
                if !names.insert(name.as_str()) {
                    return Err(NodeConfigError::field(
                        "cues",
                        format!("cue name '{name}' is given twice"),
                    ));
                }
            }
        }
        c.home_index()?;
        Ok(c)
    }

    /// The index `home` names.
    ///
    /// # Errors
    /// [`NodeConfigError`] on `home` when it is out of range or names no cue.
    pub fn home_index(&self) -> Result<usize, NodeConfigError> {
        let n = self.cues.len();
        match &self.home {
            CueRef::Index(i) => usize::try_from(*i).ok().filter(|i| *i < n).ok_or_else(|| {
                NodeConfigError::field("home", format!("{i} is not a cue index (0 to {})", n - 1))
            }),
            CueRef::Name(name) => self
                .cues
                .iter()
                .position(|c| c.name.as_deref() == Some(name.as_str()))
                .ok_or_else(|| NodeConfigError::field("home", format!("no cue is named '{name}'"))),
        }
    }
}

/// What the stack shows when it is not fading.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Base {
    /// Cue i's live look.
    Live(usize),
    /// The still frame held in `still`.
    Still,
}

/// Where the stack is in a move. Times are on the node's own clock: wall time that stops
/// while halted.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// Showing `base`, nothing scheduled.
    Rest,
    /// Showing `base`, the fade into `cur` starts at `until`.
    Delay { until: f64 },
    /// Fading from `still` into `cur` from `start` for `seconds`.
    Fade { start: f64, seconds: f64 },
    /// Showing `cur` live; `go` fires by itself at `until`.
    Follow { until: f64 },
}

/// An edge detector for a 1-element BOOL trigger.
#[derive(Debug, Default, Clone, Copy)]
struct Edge1 {
    last: Option<bool>,
}

impl Edge1 {
    /// Whether this frame is a rising edge; the first frame never is. A missing frame
    /// leaves the state as it was.
    fn rose(&mut self, frame: Option<&Frame>) -> bool {
        let Some(on) = frame.and_then(first).map(|v| v != 0.0) else {
            return false;
        };
        let rose = self.last == Some(false) && on;
        self.last = Some(on);
        rose
    }
}

fn first(frame: &Frame) -> Option<f32> {
    frame
        .payload()
        .as_matrix()
        .and_then(|m| m.data().iter().next().copied())
}

/// Holds N looks (inputs `cue0` to `cue{N-1}`, one payload type and element count) and
/// moves between them on triggers: `go`, `back` and `halt` (BOOL, 1 element, firing on a
/// rising edge, never on their first frame) and `goto` (1 x 1, firing when its rounded value
/// changes, and on its first frame). Several in one pull apply in the order halt, goto,
/// back, go; the last movement wins, each counted from the cue before the pull (goto 2
/// with go, from cue 0, goes to 1; back with go, from 1, goes to 2). A go or back at an end
/// without wrap is no movement, so an earlier one in the pull stands.
///
/// A move to cue k waits k's `delay`, then fades over k's `fade` with the quintic ease from
/// what is shown when the fade starts (held still) to k's live look; when the fade ends and
/// k has a `follow`, it waits that long and goes on. A move during a delay or a fade
/// retargets from what is shown then. `halt` freezes every timer; `go` while halted resumes
/// without moving, and `back` or `goto` while halted cancel the halt and move. Timers run on
/// wall time (`tick.t`).
///
/// Output `out` is the look, mixed by [`PayloadType::mix_into`] (a type with no mix
/// switches halfway); a look whose type, shape or colour model differs from the held one
/// cuts to it. A move whose fade is due while the look shown has never sent a frame (a
/// home cue fed by an sACN universe not live yet) has nothing to fade from, so it cuts to
/// the new cue. Output `cue` (1 x 1) is the cue shown, or being moved to from the moment the
/// move is triggered, delay included (choice). If a cue the output needs sent no frame this
/// pull, `out` is not written and keeps its last frame.
///
/// Choices the design leaves open: the home cue's `follow` runs from the first pull, as if
/// a 0 s fade into it had just ended; `goto` (or a move) to the cue already shown at rest
/// does nothing; with `wrap`, `back` from the first cue goes to the last; a `goto` outside
/// 0..N-1 or not a number is ignored, with one warning for each run of such values.
///
/// Allocation: none after the first pull of each new shape. At rest `out` passes the live
/// cue's data on without a copy.
pub struct CueStackNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    cues: Vec<CueConfig>,
    names: Vec<String>,
    wrap: bool,
    /// Header of the frames this node fills (`out` during a fade or a still, and `cue`).
    out_header: FrameHeader,
    cue_header: FrameHeader,
    topic: Arc<str>,
    // State
    cur: usize,
    shown: Base,
    stage: Stage,
    halted: bool,
    /// The node's own clock (wall seconds, stopped while halted), and the wall time it
    /// was last advanced to.
    clock: f64,
    last_t: Option<f64>,
    go: Edge1,
    back: Edge1,
    halt: Edge1,
    goto: Option<Option<i64>>,
    /// Whether the goto value now ignored has been warned of.
    goto_warned: bool,
    /// The held look: data, type and tags.
    still: Option<Arc<Array2<f32>>>,
    still_type: &'static PayloadType,
}

impl CueStackNode {
    /// A node with these settings.
    ///
    /// # Panics
    /// If the settings were not checked by [`CueStackConfig::parse`] (a bad `home`).
    pub fn new(config: &CueStackConfig) -> Self {
        let base = NodeBase::new(&config.base);
        let n = config.cues.len();
        let names: Vec<String> = (0..n).map(|i| format!("cue{i}")).collect();
        let mut inputs: Vec<(String, InputPortSpec)> = names
            .iter()
            .map(|name| (name.clone(), InputPortSpec::new(&MATRIX)))
            .collect();
        for trigger in ["go", "back", "halt"] {
            inputs.push((
                trigger.to_string(),
                InputPortSpec::new(&BOOL).count(CountSpec::Fixed(1)),
            ));
        }
        inputs.push((
            "goto".to_string(),
            InputPortSpec::new(&MATRIX).count(CountSpec::Fixed(1)),
        ));
        let topic: Arc<str> = format!("cue_stack.{}", config.base.id).into();
        let home = config.home_index().expect("checked by parse");
        let out_header = header(&base, &topic, 0.0, &MATRIX);
        let cue_header = header(&base, &topic, 0.0, &MATRIX);
        let mut node = Self {
            base,
            inputs: PortSpecs::new(inputs),
            outputs: PortSpecs::new([
                ("out", OutputPortSpec::new(&MATRIX).same_as(&["cue0"])),
                (
                    "cue",
                    OutputPortSpec::new(&MATRIX)
                        .components(1)
                        .count(CountSpec::Fixed(1)),
                ),
            ])
            .with_default("out"),
            cues: config.cues.clone(),
            names,
            wrap: config.wrap,
            out_header,
            cue_header,
            topic,
            cur: home,
            shown: Base::Live(home),
            stage: Stage::Rest,
            halted: false,
            clock: 0.0,
            last_t: None,
            go: Edge1::default(),
            back: Edge1::default(),
            halt: Edge1::default(),
            goto: None,
            goto_warned: false,
            still: None,
            still_type: &MATRIX,
        };
        node.stage = node.arrived(home, 0.0);
        node
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&CueStackConfig::parse(value)?)))
    }

    /// The cue index being shown, or moved to.
    pub fn cue(&self) -> usize {
        self.cur
    }

    /// Whether the stack is halted.
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// The stage after arriving at cue k at clock time `at`.
    fn arrived(&self, k: usize, at: f64) -> Stage {
        match self.cues[k].follow {
            Some(f) => Stage::Follow { until: at + f },
            None => Stage::Rest,
        }
    }

    /// The cue after (or before) `from`, by the wrap rule; `None` at an end without wrap.
    fn step(&self, from: usize, forward: bool) -> Option<usize> {
        let n = self.cues.len();
        match (forward, from) {
            (true, i) if i + 1 < n => Some(i + 1),
            (true, _) => self.wrap.then_some(0),
            (false, 0) => self.wrap.then_some(n - 1),
            (false, i) => Some(i - 1),
        }
    }

    /// Read the triggers of this pull: the movement they ask for, if any, after updating
    /// the halt state.
    fn triggers(&mut self, io: &dyn PortIo) -> Result<Option<usize>, NodeError> {
        let mut movement = None;
        if self.halt.rose(io.read("halt")?) {
            self.halted = true;
        }
        if let Some(frame) = io.read("goto")? {
            let value = first(frame)
                .filter(|v| v.is_finite())
                .map(|v| f64::from(v).round() as i64);
            if self.goto != Some(value) {
                self.goto = Some(value);
                match value
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|v| *v < self.cues.len())
                {
                    Some(k) => {
                        self.halted = false;
                        self.goto_warned = false;
                        movement = Some(k);
                    }
                    None if !self.goto_warned => {
                        self.goto_warned = true;
                        tracing::warn!(
                            node = self.base.id(),
                            "CueStack goto {value:?} is not a cue index (0 to {}); ignored \
                             until it is one",
                            self.cues.len() - 1
                        );
                    }
                    None => {}
                }
            }
        }
        // The last movement wins, each from the cue before this pull (design §1)
        if self.back.rose(io.read("back")?) {
            self.halted = false;
            if let Some(k) = self.step(self.cur, false) {
                movement = Some(k);
            }
        }
        if self.go.rose(io.read("go")?) {
            if self.halted {
                self.halted = false;
            } else if let Some(k) = self.step(self.cur, true) {
                movement = Some(k);
            }
        }
        Ok(movement)
    }

    /// Start a move to cue k, retargeting from what is shown.
    fn move_to(&mut self, k: usize, io: &dyn PortIo) {
        if self.shown == Base::Live(k) {
            match self.stage {
                // Already shown: nothing to do, and a running follow keeps its time
                Stage::Rest | Stage::Follow { .. } => {}
                // Back to the cue still shown during another cue's delay: cancel the move
                Stage::Delay { .. } => self.stage = self.arrived(k, self.clock),
                Stage::Fade { .. } => unreachable!("a fade shows its still"),
            }
            self.cur = k;
            return;
        }
        if let Stage::Fade { .. } = self.stage {
            // The frame shown now becomes the still the next fade runs from
            if let Some(previous) = io.previous("out") {
                self.hold(previous);
                self.shown = Base::Still;
            }
            // With no previous frame (a type the buffer cannot keep) the old still stays
        }
        self.cur = k;
        self.stage = Stage::Delay {
            until: self.clock + self.cues[k].delay,
        };
    }

    /// Copy `data` into the still buffer, reusing it when it has that shape.
    fn hold(&mut self, data: ndarray::ArrayView2<'_, f32>) {
        let reuse = self
            .still
            .as_mut()
            .and_then(Arc::get_mut)
            .filter(|s| s.dim() == data.dim());
        match reuse {
            Some(still) => still.assign(&data),
            None => self.still = Some(Arc::new(data.to_owned())),
        }
    }

    /// Hold cue i's frame as the still.
    fn hold_frame(&mut self, frame: &Frame) -> bool {
        let Some(m) = frame.payload().as_matrix() else {
            return false;
        };
        self.hold(m.data().view());
        self.still_type = m.payload_type();
        self.out_header.payload_type = m.payload_type();
        if self.out_header.tags != *m.tags() {
            self.out_header.tags = m.tags().clone();
        }
        true
    }

    /// Run the timers: start a due fade, end a finished one, fire a due follow. At most one
    /// follow per pull.
    fn advance(&mut self, io: &dyn PortIo) -> Result<(), NodeError> {
        let mut followed = false;
        loop {
            match self.stage {
                Stage::Delay { until } if self.clock >= until => {
                    let k = self.cur;
                    let seconds = self.cues[k].fade;
                    if seconds <= 0.0 || self.shown == Base::Live(k) {
                        self.shown = Base::Live(k);
                        self.stage = self.arrived(k, until);
                        continue;
                    }
                    if let Base::Live(i) = self.shown {
                        let frame = io.read(&self.names[i])?.cloned();
                        match frame {
                            Some(f) if self.hold_frame(&f) => self.shown = Base::Still,
                            // The look shown never arrived: nothing to fade from, so the
                            // move lands as a cut rather than waiting for it
                            _ => {
                                self.shown = Base::Live(k);
                                self.stage = self.arrived(k, until);
                                continue;
                            }
                        }
                    }
                    self.stage = Stage::Fade {
                        start: until,
                        seconds,
                    };
                }
                Stage::Fade { start, seconds } if self.clock - start >= seconds => {
                    self.shown = Base::Live(self.cur);
                    self.stage = self.arrived(self.cur, start + seconds);
                }
                Stage::Follow { until } if self.clock >= until && !followed => {
                    followed = true;
                    match self.step(self.cur, true) {
                        Some(k) => {
                            self.move_to(k, io);
                            // The delay counts from when the follow was due
                            if let Stage::Delay { .. } = self.stage {
                                self.stage = Stage::Delay {
                                    until: until + self.cues[k].delay,
                                };
                            }
                        }
                        None => self.stage = Stage::Rest,
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    /// Cut to cue k now (a look that cannot be mixed with the still).
    fn cut(&mut self) {
        self.shown = Base::Live(self.cur);
        self.stage = self.arrived(self.cur, self.clock);
    }

    /// Write `out` for this pull.
    fn output(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let still_payload = |s: &Self| {
            s.still.as_ref().and_then(|d| {
                MatrixPayload::shared_normalized(
                    s.still_type,
                    Arc::clone(d),
                    s.out_header.tags.clone(),
                )
                .ok()
            })
        };
        match (self.stage, self.shown) {
            (Stage::Fade { start, seconds }, _) => {
                let Some(live) = io.read(&self.names[self.cur])?.cloned() else {
                    return Ok(());
                };
                let (Some(a), Some(b)) = (still_payload(self), live.payload().as_matrix()) else {
                    self.cut();
                    return self.output(tick, io);
                };
                let w = quintic((self.clock - start) / seconds) as f32;
                let (rows, cols) = a.data().dim();
                let mixed = {
                    let mut out = io.acquire_with("out", rows, Some(cols))?.buf;
                    self.still_type.mix_into(&a, b, w, out.view_mut())
                };
                drop(a);
                if mixed.is_err() {
                    self.cut();
                    return self.output(tick, io);
                }
                stamp(&mut self.out_header, &self.base, tick.wall_time);
                io.commit("out", &self.out_header)
            }
            (_, Base::Still) => {
                let Some(a) = self.still.clone() else {
                    return Ok(());
                };
                let (rows, cols) = a.dim();
                io.acquire_with("out", rows, Some(cols))?.buf.assign(&a);
                drop(a);
                stamp(&mut self.out_header, &self.base, tick.wall_time);
                io.commit("out", &self.out_header)
            }
            (_, Base::Live(i)) => {
                let Some(live) = io.read(&self.names[i])?.cloned() else {
                    return Ok(());
                };
                let frame = Frame::with_all(
                    Arc::clone(&self.topic),
                    tick.wall_time,
                    live.payload().clone(),
                    Arc::clone(self.base.metadata_arc()),
                );
                io.write("out", frame)
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for CueStackNode {
    /// Yes, and there is nothing to shift: it reads only the wall clock (`tick.t`, `dt`),
    /// never show time, so a move to another show clock leaves it as it is (Matt,
    /// 2026-12-17: keep it running rather than restart it).
    fn rebases_show_time(&self) -> bool {
        true
    }

    node_accessors!();

    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        for name in &self.names {
            if !incoming.iter().any(|e| &*e.target_port == name.as_str()) {
                return Err(format!("CueStack requires input '{name}' to be connected"));
            }
        }
        Ok(())
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let count = |port: &str| inputs.get(port).and_then(|s| s.count);
        let first = count("cue0");
        for name in &self.names[1..] {
            if let (Some(c0), Some(c)) = (first, count(name)) {
                if c0 != c {
                    return Err(InputCountError {
                        port: name.clone(),
                        message: format!(
                            "CueStack cues must have one element count, got cue0={c0}, {name}={c}"
                        ),
                    });
                }
            }
        }
        Ok(BTreeMap::new())
    }

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        let c = update
            .downcast::<CueStackConfig>()
            .expect("the reload check gives a CueStackConfig");
        // Timings and names apply from the next move; what is shown does not change
        self.cues = c.cues;
        self.wrap = c.wrap;
    }

    /// Allocates nothing once each look's shape has been seen.
    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        if let Some(last) = self.last_t {
            if !self.halted {
                self.clock += (tick.t - last).max(0.0);
            }
        }
        self.last_t = Some(tick.t);
        if let Some(k) = self.triggers(io)? {
            self.move_to(k, io);
        }
        if !self.halted {
            self.advance(io)?;
        }
        self.output(tick, io)?;
        io.acquire("cue", 1)?.buf.fill(self.cur as f32);
        stamp(&mut self.cue_header, &self.base, tick.wall_time);
        io.commit("cue", &self.cue_header)
    }
}

/// In place when the number of cues and `home` stay; else a restart (back to home).
fn update_cue_stack(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    let (o, c) = (CueStackConfig::parse(old)?, CueStackConfig::parse(new)?);
    if c.cues.len() != o.cues.len() || c.home_index()? != o.home_index()? {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "CueStackNode",
    NodeKind::Transform,
    CueStackNode::build,
    schema::<CueStackConfig>
)
.with_update(update_cue_stack)
.with_aliases(&["CueStack"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use serde_json::json;

    /// A stack over `cues` settings, its ports, and the clock.
    struct Rig {
        node: CueStackNode,
        io: TestIo,
        n: u64,
        t: f64,
    }

    fn look(v: f32) -> Frame {
        frame(0.0, m(&[&[v], &[v + 1.0]]))
    }

    fn one(v: f32) -> Frame {
        frame(0.0, col(&[v]))
    }

    impl Rig {
        fn new(settings: serde_json::Value) -> Self {
            let node = CueStackNode::new(&CueStackConfig::parse(&with_id("s", settings)).unwrap());
            let mut io = TestIo::for_node(&node);
            for (i, name) in node.names.clone().iter().enumerate() {
                io.set(name, look(100.0 * (i as f32 + 1.0)));
            }
            for name in ["go", "back", "halt"] {
                io.set(name, one(0.0));
            }
            io.clear("goto");
            Self {
                node,
                io,
                n: 0,
                t: 10.0,
            }
        }

        /// One pull `dt` after the last.
        fn pull(&mut self, dt: f64) -> &mut Self {
            self.t += dt;
            self.n += 1;
            rasl_graph::testing::pull(&mut self.node, &tick(self.n, self.t, dt), &mut self.io)
                .unwrap();
            self
        }

        /// Pulls every 0.1 s for `seconds`.
        fn run(&mut self, seconds: f64) -> &mut Self {
            let steps = (seconds / 0.1).round() as usize;
            for _ in 0..steps {
                self.pull(0.1);
            }
            self
        }

        /// Raise a trigger for one pull 0.1 s on, then lower it in a second pull at the
        /// same time.
        fn fire(&mut self, name: &'static str) -> &mut Self {
            self.io.set(name, one(1.0));
            self.pull(0.1);
            self.io.set(name, one(0.0));
            self.pull(0.0)
        }

        fn out(&self) -> f32 {
            flat(self.io.last("out").unwrap())[0]
        }

        fn cue(&self) -> f32 {
            flat(self.io.last("cue").unwrap())[0]
        }
    }

    fn cues(list: serde_json::Value) -> serde_json::Value {
        json!({ "cues": list })
    }

    #[test]
    fn test_settings_are_checked() {
        let bad = [
            json!({"cues": []}),
            json!({"cues": [{"fade": -1.0}]}),
            json!({"cues": [{"delay": 4000.0}]}),
            json!({"cues": [{"name": "a"}, {"name": "a"}]}),
            json!({"cues": [{}], "home": 1}),
            json!({"cues": [{}], "home": "nope"}),
            json!({"cues": [{"bogus": 1}]}),
        ];
        for b in bad {
            assert!(
                CueStackConfig::parse(&with_id("s", b.clone())).is_err(),
                "{b}"
            );
        }
        let ok = CueStackConfig::parse(&with_id(
            "s",
            json!({"cues": [{"name": "a"}, {"name": "b"}], "home": "b"}),
        ))
        .unwrap();
        assert_eq!(ok.home_index().unwrap(), 1);
    }

    #[test]
    fn test_it_shows_home_and_passes_it_on_without_a_copy() {
        let mut r = Rig::new(json!({"cues": [{}, {}], "home": 1}));
        r.pull(0.1);
        assert_eq!(r.out(), 200.0);
        assert_eq!(r.cue(), 1.0);
        let input =
            r.io.read("cue1")
                .unwrap()
                .unwrap()
                .payload()
                .as_matrix()
                .unwrap();
        let output = r.io.last("out").unwrap().payload().as_matrix().unwrap();
        assert!(Arc::ptr_eq(input.shared_data(), output.shared_data()));
    }

    #[test]
    fn test_go_fires_on_a_rising_edge_only() {
        let mut r = Rig::new(cues(json!([{}, {}, {}])));
        // A trigger held true from its first frame does nothing
        r.io.set("go", one(1.0));
        r.pull(0.1).pull(0.1);
        assert_eq!(r.cue(), 0.0);
        r.io.set("go", one(0.0));
        r.pull(0.1);
        r.fire("go");
        assert_eq!((r.cue(), r.out()), (1.0, 200.0));
        // Held: no repeat
        r.io.set("go", one(1.0));
        r.pull(0.1).pull(0.1);
        assert_eq!(r.cue(), 2.0);
        r.pull(0.1);
        assert_eq!(r.cue(), 2.0);
    }

    #[test]
    fn test_a_fade_eases_from_the_shown_look_to_the_live_target() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        r.pull(0.1);
        r.fire("go");
        // The fade starts at the go's pull: w = 0
        assert_eq!((r.cue(), r.out()), (1.0, 100.0));
        r.pull(0.5);
        let w = quintic(0.5) as f32;
        assert!((r.out() - (100.0 + w * 100.0)).abs() < 1e-4, "{}", r.out());
        // The target stays live during the fade
        r.io.set("cue1", look(300.0));
        r.pull(0.25);
        let w = quintic(0.75) as f32;
        assert!((r.out() - (100.0 + w * 200.0)).abs() < 1e-3, "{}", r.out());
        r.pull(0.25);
        assert_eq!(r.out(), 300.0);
        // Its second element moves too
        assert_eq!(flat(r.io.last("out").unwrap())[1], 301.0);
    }

    #[test]
    fn test_a_delay_shows_the_old_look_then_fades() {
        let mut r = Rig::new(cues(json!([{}, {"delay": 0.5, "fade": 0.5}])));
        r.pull(0.1);
        r.fire("go");
        assert_eq!((r.cue(), r.out()), (1.0, 100.0));
        r.run(0.4);
        assert_eq!(r.out(), 100.0);
        r.run(0.3);
        assert!(r.out() > 100.0 && r.out() < 200.0);
        r.run(0.4);
        assert_eq!(r.out(), 200.0);
    }

    #[test]
    fn test_go_mid_fade_retargets_from_the_frame_shown() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}, {"fade": 1.0}])));
        r.pull(0.1);
        r.fire("go");
        r.run(0.5);
        let shown = r.out();
        assert!(shown > 100.0 && shown < 200.0);
        r.fire("go");
        // The new fade starts from the frame that was shown, without a jump
        assert_eq!(r.cue(), 2.0);
        assert!((r.out() - shown).abs() < 1e-4, "{} vs {shown}", r.out());
        r.run(1.0);
        assert_eq!(r.out(), 300.0);
    }

    #[test]
    fn test_go_on_the_last_cue_stays_unless_wrap() {
        let mut r = Rig::new(cues(json!([{}, {}])));
        r.pull(0.1);
        r.fire("go").fire("go");
        assert_eq!(r.cue(), 1.0);
        r.fire("back").fire("back");
        assert_eq!(r.cue(), 0.0);

        let mut r = Rig::new(json!({"cues": [{}, {}], "wrap": true}));
        r.pull(0.1);
        r.fire("go").fire("go");
        assert_eq!((r.cue(), r.out()), (0.0, 100.0));
        r.fire("back");
        assert_eq!(r.cue(), 1.0);
    }

    #[test]
    fn test_follow_goes_on_by_itself_after_the_fade() {
        let mut r = Rig::new(cues(
            json!([{"follow": 0.5}, {"fade": 0.5, "follow": 1.0}, {}]),
        ));
        r.pull(0.1);
        // Home's follow runs from the first pull
        r.run(0.4);
        assert_eq!(r.cue(), 0.0);
        r.run(0.2);
        assert_eq!(r.cue(), 1.0);
        r.run(0.5);
        assert_eq!(r.out(), 200.0);
        r.run(0.8);
        assert_eq!(r.cue(), 1.0);
        r.run(0.3);
        assert_eq!((r.cue(), r.out()), (2.0, 300.0));
    }

    #[test]
    fn test_halt_freezes_and_go_resumes_without_moving() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}, {}])));
        r.pull(0.1);
        r.fire("go");
        r.run(0.5);
        r.fire("halt");
        let held = r.out();
        r.run(2.0);
        assert_eq!(r.out(), held);
        assert!(r.node.is_halted());
        r.fire("go");
        assert!(!r.node.is_halted());
        assert_eq!((r.cue(), r.out()), (1.0, held));
        // The clock runs again from the resume
        r.pull(0.1);
        assert!(r.out() > held);
        r.run(1.0);
        assert_eq!(r.out(), 200.0);
    }

    #[test]
    fn test_back_while_halted_cancels_the_halt_and_moves() {
        let mut r = Rig::new(cues(json!([{}, {}, {}])));
        r.pull(0.1);
        r.fire("go").fire("halt").fire("back");
        assert!(!r.node.is_halted());
        assert_eq!((r.cue(), r.out()), (0.0, 100.0));
    }

    #[test]
    fn test_goto_fires_on_its_first_frame_and_on_change() {
        let mut r = Rig::new(cues(json!([{}, {}, {}])));
        r.io.set("goto", one(2.2));
        r.pull(0.1);
        assert_eq!((r.cue(), r.out()), (2.0, 300.0));
        r.fire("back");
        assert_eq!(r.cue(), 1.0);
        // An unchanged goto does not fire again
        r.pull(0.1);
        assert_eq!(r.cue(), 1.0);
        r.io.set("goto", one(7.0));
        r.pull(0.1);
        assert_eq!(r.cue(), 1.0);
        r.io.set("goto", one(0.0));
        r.pull(0.1);
        assert_eq!(r.cue(), 0.0);
    }

    #[test]
    fn test_in_one_pull_the_last_movement_wins() {
        let mut r = Rig::new(cues(json!([{}, {}, {}, {}])));
        r.pull(0.1);
        r.io.set("goto", one(2.0));
        r.io.set("go", one(1.0));
        r.io.set("back", one(1.0));
        r.pull(0.1);
        // goto 2, then back (none from 0), then go from 0 to 1: go is last
        assert_eq!(r.cue(), 1.0);
        // From 1: back to 0 and go to 2 in one pull; go wins
        r.io.set("go", one(0.0));
        r.io.set("back", one(0.0));
        r.pull(0.1);
        r.io.set("go", one(1.0));
        r.io.set("back", one(1.0));
        r.pull(0.1);
        assert_eq!(r.cue(), 2.0);
    }

    #[test]
    fn test_a_move_whose_shown_look_never_arrived_cuts_to_the_new_cue() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        r.io.clear("cue0");
        r.pull(0.1);
        r.fire("go");
        // Nothing was ever shown, so the move does not wait for cue 0: it lands on cue 1
        r.pull(0.1);
        assert_eq!(r.cue(), 1.0);
        assert_eq!(r.out(), 200.0);
        // and stays there when cue 0 starts sending
        r.io.set("cue0", look(100.0));
        r.pull(0.1);
        assert_eq!(r.out(), 200.0);
    }

    #[test]
    fn test_a_missing_cue_frame_writes_nothing() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        r.pull(0.1);
        let written = r.io.written("out").len();
        r.io.clear("cue0");
        r.pull(0.1);
        assert_eq!(r.io.written("out").len(), written);
        assert_eq!(r.cue(), 0.0);
    }

    #[test]
    fn test_a_look_of_another_shape_cuts() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        r.pull(0.1);
        r.io.set("cue1", frame(0.0, col(&[7.0])));
        r.fire("go");
        assert_eq!(r.out(), 7.0);
        assert_eq!(data(r.io.last("out").unwrap()).dim(), (1, 1));
    }

    #[test]
    fn test_a_type_with_no_mix_switches_halfway() {
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        let bools = |v: f32| {
            frame(
                0.0,
                rasl_signal::Payload::from(
                    MatrixPayload::of_type(&BOOL, Array2::from_elem((1, 1), v), Default::default())
                        .unwrap(),
                ),
            )
        };
        r.io.set("cue0", bools(0.0));
        r.io.set("cue1", bools(1.0));
        r.pull(0.1);
        r.fire("go");
        r.run(0.4);
        assert_eq!(r.out(), 0.0);
        r.run(0.2);
        assert_eq!(r.out(), 1.0);
    }

    #[test]
    fn test_reload_keeps_the_cue_and_takes_new_timings() {
        let old = with_id("s", cues(json!([{}, {"fade": 1.0}])));
        let new = with_id("s", cues(json!([{}, {"fade": 0.0}])));
        let mut r = Rig::new(cues(json!([{}, {"fade": 1.0}])));
        r.pull(0.1);
        r.fire("go").run(0.3);
        assert!(matches!(
            reload("CueStackNode", &mut r.node, &old, &new),
            Reloaded::Applied
        ));
        assert_eq!(r.node.cue(), 1);
        let more = with_id("s", cues(json!([{}, {}, {}])));
        assert!(matches!(
            reload("CueStackNode", &mut r.node, &old, &more),
            Reloaded::Restart
        ));
    }

    #[test]
    fn test_a_fade_pull_allocates_nothing() {
        use rasl_graph::testing::alloc::allocations;
        let mut r = Rig::new(cues(json!([{}, {"fade": 100.0}])));
        r.pull(0.1);
        r.fire("go");
        r.pull(0.1);
        let (mut node, mut io, mut t) = (r.node, r.io, r.t);
        let count = allocations(|| {
            for n in 0..50 {
                t += 0.1;
                node.pull(&tick(1000 + n, t, 0.1), &mut io).unwrap();
                for port in ["out", "cue"] {
                    io.buffers_mut(port).unwrap().publish();
                }
            }
        });
        assert_eq!(count, 0);
    }
}
