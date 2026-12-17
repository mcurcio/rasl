//! Bands: a few colours laid out along a light string as bands sized by their shares. A port
//! of `nodes/effects/bands.py`.

use std::sync::Arc;

use ndarray::Array2;
use rasl_color::payloads::{as_model_rows, default_encoding, tags};
use rasl_color::{Model, COLOR, OKLAB};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputPortSpec, Node, NodeConfigError,
    NodeError, NodeKind, NodeType, OutputPortSpec, PortIo, PortSpecs, TickContext, UpdatePlan,
};
use rasl_signal::{Frame, MATRIX};
use serde::Deserialize;

use crate::support::{
    check, header, matrix_of, mod_f64, node_accessors, parse, schema, stamp, sum_f64, Eased,
    NodeBase,
};

fn one() -> i64 {
    1
}
fn default_blend() -> f64 {
    0.3
}
fn default_min_share() -> f64 {
    0.02
}

/// Settings of a Bands node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BandsConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Number of lights in the output, 1 or more.
    pub count: i64,
    /// How many times the pattern repeats along the string, 1 or more.
    #[serde(default = "one")]
    pub repeat: i64,
    /// Fraction of each band edge cross-faded into its neighbour (mixed in OKLab), 0..1.
    #[serde(default = "default_blend")]
    pub blend: f64,
    /// Lights per second the pattern scrolls; negative scrolls the other way.
    #[serde(default)]
    pub drift: f64,
    /// Bands whose share of the total is below this are dropped, 0..1.
    #[serde(default = "default_min_share")]
    pub min_share: f64,
}

crate::support::with_base!(BandsConfig);

impl BandsConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a setting out of its range.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("count", c.count as f64, 1.0)?;
        check::ge("repeat", c.repeat as f64, 1.0)?;
        check::range("blend", c.blend, 0.0, 1.0)?;
        check::range("min_share", c.min_share, 0.0, 1.0)?;
        Ok(c)
    }
}

/// Lays the input colours along the string as bands as wide as their shares, `repeat` times,
/// edges blended in OKLab and the pattern drifting `drift` lights a second. Writes OKLab, of
/// `count` rows, on every pull once both inputs have a frame and some share counts. A reload
/// that changes `count` is [`UpdatePlan::Restart`](rasl_graph::UpdatePlan::Restart) (the runtime restarts the node);
/// any other keeps the drift offset.
pub struct BandsNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    count: usize,
    repeat: f64,
    /// Eases over a reload's transition ([`Eased`]); the other settings step.
    blend: Eased,
    drift: f64,
    min_share: f64,
    /// Lights, 0 <= offset < count.
    offset: f64,
    scratch: Scratch,
    /// The header of each commit (OKLab, as `new_color` tags it), kept so a pull allocates
    /// nothing.
    header: rasl_graph::FrameHeader,
}

/// Per light: its band, and the mix weights toward the previous and the next band.
/// Working arrays a pull refills, kept so it allocates nothing once they have grown.
#[derive(Default)]
struct Scratch {
    /// The colours as OKLab rows, when they are not OKLab already.
    lab: Array2<f32>,
    weights: Vec<f64>,
    raw: Vec<f64>,
    frac: Vec<f64>,
    keep: Vec<usize>,
    kept: Vec<f64>,
    widths: Vec<f64>,
    ends: Vec<f64>,
    starts: Vec<f64>,
    pos: Vec<f64>,
    band: Vec<usize>,
    prev: Vec<f64>,
    next: Vec<f64>,
}

impl BandsNode {
    /// A node with these settings.
    pub fn new(config: &BandsConfig) -> Self {
        let count = config.count as usize;
        let base = NodeBase::new(&config.base);
        let topic: Arc<str> = format!("bands.{}", config.base.id).into();
        let mut header = header(&base, &topic, 0.0, &OKLAB);
        header.tags = tags(Model::Oklab, default_encoding(&OKLAB));
        let mut node = Self {
            base,
            inputs: PortSpecs::new([
                (
                    "colors",
                    InputPortSpec::new(&COLOR)
                        .describe("k colours of any model; a plain k x 3 matrix is taken as sRGB"),
                ),
                ("shares", InputPortSpec::new(&MATRIX)),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&OKLAB).count(CountSpec::Fixed(count)),
            )]),
            count,
            repeat: 1.0,
            blend: Eased::new(config.blend),
            drift: 0.0,
            min_share: 0.0,
            offset: 0.0,
            scratch: Scratch::default(),
            header,
        };
        node.apply_settings(config, 0.0);
        node
    }

    fn apply_settings(&mut self, config: &BandsConfig, seconds: f64) {
        self.repeat = config.repeat as f64;
        self.blend.retarget(config.blend, seconds);
        self.drift = config.drift;
        self.min_share = config.min_share;
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&BandsConfig::parse(value)?)))
    }

    /// The pull's work, with its scratch arrays lent out of the node.
    fn mix_into(
        &mut self,
        colors: &Frame,
        shares: &Frame,
        tick: &TickContext,
        io: &mut dyn PortIo,
        s: &mut Scratch,
    ) -> Result<(), NodeError> {
        let mut lab_scratch = std::mem::take(&mut s.lab);
        let result = (|| {
            let lab = as_model_rows(colors.payload(), &OKLAB, &mut lab_scratch)
                .map_err(|e| NodeError::new(format!("Bands {}: {e}", self.base.id())))?;
            s.weights.clear();
            s.weights.extend(
                matrix_of(shares, self.base.id())?
                    .data()
                    .iter()
                    .map(|&v| f64::from(v)),
            );
            let k = lab.nrows().min(s.weights.len());
            if k == 0 {
                return Ok(());
            }
            let weights = std::mem::take(&mut s.weights);
            let kept_any = Self::bands_into(self.min_share, &weights[..k], s);
            s.weights = weights;
            if !kept_any {
                return Ok(());
            }
            self.layout_into(s);
            let kept = s.keep.len();
            // OKLab 0 (black) for a NaN or inf value
            let row = |b: usize, j: usize| {
                let v = lab[[s.keep[b], j]];
                f64::from(if v.is_finite() { v } else { 0.0 })
            };
            let mut mixed = io.acquire_with("out", self.count, Some(3))?.buf;
            for (i, mut out) in mixed.rows_mut().into_iter().enumerate() {
                let (b, wp, wn) = (s.band[i], s.prev[i], s.next[i]);
                let (bp, bn) = ((b + kept - 1) % kept, (b + 1) % kept);
                for j in 0..3 {
                    out[j] =
                        ((1.0 - wp - wn) * row(b, j) + wp * row(bp, j) + wn * row(bn, j)) as f32;
                }
            }
            stamp(&mut self.header, &self.base, tick.wall_time);
            io.commit("out", &self.header)
        })();
        s.lab = lab_scratch;
        result
    }

    /// The kept bands and their widths (summing to 1) into `s.keep` and `s.widths`, or
    /// `false` if no share counts.
    fn bands_into(min_share: f64, shares: &[f64], s: &mut Scratch) -> bool {
        s.raw.clear();
        s.raw.extend(
            shares
                .iter()
                .map(|&v| if v.is_finite() { v.max(0.0) } else { 0.0 }),
        );
        let total = sum_f64(&s.raw);
        if total <= 0.0 {
            return false;
        }
        s.frac.clear();
        s.frac.extend(s.raw.iter().map(|v| v / total));
        s.keep.clear();
        s.keep
            .extend((0..s.frac.len()).filter(|&i| s.frac[i] >= min_share));
        s.kept.clear();
        s.kept.extend(s.keep.iter().map(|&i| s.frac[i]));
        if s.keep.is_empty() || sum_f64(&s.kept) <= 0.0 {
            // np.argmax: the first largest
            let frac = &s.frac;
            let best = (0..frac.len()).fold(0, |b, i| if frac[i] > frac[b] { i } else { b });
            s.keep.clear();
            s.keep.push(best);
        }
        s.widths.clear();
        s.widths.extend(s.keep.iter().map(|&i| s.frac[i]));
        let sum = sum_f64(&s.widths);
        for w in &mut s.widths {
            *w /= sum;
        }
        true
    }

    /// Each light's band and its shares of the bands before and after, from `s.widths`,
    /// into `s.band`, `s.prev` and `s.next`.
    fn layout_into(&self, s: &mut Scratch) {
        let n = self.count;
        let k = s.widths.len();
        s.ends.clear();
        let mut acc = 0.0;
        for &w in &s.widths {
            acc += w;
            s.ends.push(acc);
        }
        s.starts.clear();
        s.starts
            .extend(s.ends.iter().zip(&s.widths).map(|(e, w)| e - w));
        s.ends[k - 1] = 1.0;
        let scale = self.repeat / n as f64;
        s.pos.clear();
        s.pos.extend(
            (0..n).map(|i| mod_f64((i as f64 + 0.5 - self.offset) * scale, 1.0)), // within one copy
        );
        // searchsorted(ends, pos, side="right"): how many ends are at or below pos
        s.band.clear();
        let ends = &s.ends;
        s.band.extend(
            s.pos
                .iter()
                .map(|&p| ends.partition_point(|&e| e <= p).min(k - 1)),
        );
        let blend = self.blend.value();
        s.prev.clear();
        s.next.clear();
        if k == 1 || blend <= 0.0 {
            s.prev.resize(n, 0.0);
            s.next.resize(n, 0.0);
            return;
        }
        let weight = |distance: f64, half: f64| {
            // Share of the neighbour at `distance` from an edge: 0.5 at the edge, 0 at `half`
            let s = if half > 0.0 {
                (distance / half).clamp(0.0, 1.0)
            } else {
                1.0
            };
            0.5 * (1.0 - s * s * (3.0 - 2.0 * s))
        };
        let widths = &s.widths;
        for (&b, &p) in s.band.iter().zip(&s.pos) {
            let before = widths[(b + k - 1) % k];
            let after = widths[(b + 1) % k];
            let half_lo = 0.5 * blend * widths[b].min(before);
            let half_hi = 0.5 * blend * widths[b].min(after);
            s.prev.push(weight(p - s.starts[b], half_lo));
            s.next.push(weight(s.ends[b] - p, half_hi));
        }
    }
}

#[async_trait::async_trait]
impl Node for BandsNode {
    /// Yes, and there is nothing to shift: its drift integrates `show.dt`, which the
    /// runtime keeps continuous across a move to another clock.
    fn rebases_show_time(&self) -> bool {
        true
    }

    node_accessors!();

    fn apply_update(&mut self, update: Box<dyn std::any::Any + Send>) {
        self.apply_update_eased(update, 0.0);
    }

    fn apply_update_eased(&mut self, update: Box<dyn std::any::Any + Send>, seconds: f64) {
        let c = *update
            .downcast::<BandsConfig>()
            .expect("update gives a BandsConfig");
        self.apply_settings(&c, seconds);
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        // Drift follows the node's show clock (time model): on the root clock show.dt is dt
        self.offset = mod_f64(self.offset + self.drift * tick.show.dt, self.count as f64);
        self.blend.at(tick.t);
        let (Some(colors), Some(shares)) =
            (io.read("colors")?.cloned(), io.read("shares")?.cloned())
        else {
            return Ok(());
        };
        let mut s = std::mem::take(&mut self.scratch);
        let result = self.mix_into(&colors, &shares, tick, io, &mut s);
        self.scratch = s;
        result
    }
}

/// The reload check ([`NodeType::with_update`]): a change of `count` restarts the node
/// (Python's `restart_on_change`); any other change is taken in place.
fn update(old: &ConfigValue, new: &ConfigValue) -> Result<UpdatePlan, NodeConfigError> {
    // The output's size is fixed when the graph is built
    let (o, c) = (BandsConfig::parse(old)?, BandsConfig::parse(new)?);
    if c.count != o.count {
        return Ok(UpdatePlan::Restart);
    }
    Ok(UpdatePlan::InPlace(Box::new(c)))
}

register_node!(NodeType::new(
    "BandsNode",
    NodeKind::Transform,
    BandsNode::build,
    schema::<BandsConfig>
)
.with_update(update)
.with_continuous(&["blend", "drift"])
.with_aliases(&["Bands"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::{array, Axis};
    use rasl_color::{color_rows, convert, new_color, Model, RGB};
    use rasl_graph::testing::TestIo;
    use rasl_signal::{MatrixPayload, Payload, PayloadType};
    use serde_json::json;
    use std::time::Instant;

    const RED: [f32; 3] = [1.0, 0.0, 0.0];
    const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
    const BLUE: [f32; 3] = [0.0, 0.0, 1.0];

    /// Feeds one Bands node and pulls it on a clock.
    struct Driver {
        node: BandsNode,
        io: TestIo,
        pulls: u64,
        t: f64,
    }

    impl Driver {
        fn new(settings: serde_json::Value) -> Self {
            let node = BandsNode::new(&BandsConfig::parse(&with_id("b", settings)).unwrap());
            let io = TestIo::for_node(&node);
            Self {
                node,
                io,
                pulls: 0,
                t: 0.0,
            }
        }

        /// Write new frames on both inputs (`None` leaves that input as it was).
        fn feed_as(
            &mut self,
            colors: Option<&[[f32; 3]]>,
            shares: Option<&[f32]>,
            ty: Option<&'static PayloadType>,
        ) {
            if let Some(colors) = colors {
                let data = Array2::from_shape_vec((colors.len(), 3), colors.concat()).unwrap();
                let payload = match ty {
                    Some(ty) => new_color(ty, data, None).unwrap(),
                    None => MatrixPayload::new(data),
                };
                self.io.set("colors", frame(self.t, payload));
            }
            if let Some(shares) = shares {
                self.io.set("shares", frame(self.t, col(shares)));
            }
        }

        fn feed(&mut self, colors: Option<&[[f32; 3]]>, shares: Option<&[f32]>) {
            self.feed_as(colors, shares, None);
        }

        /// One pull; the written OKLab colours, or `None` when nothing was written.
        fn pull_lab(&mut self, dt: f64) -> Option<Array2<f32>> {
            self.t += dt;
            let before = self.io.written("out").len();
            let t = TickContext::new(self.pulls, self.t, dt, self.t);
            rasl_graph::testing::pull(&mut self.node, &t, &mut self.io).unwrap();
            self.pulls += 1;
            if self.io.written("out").len() == before {
                return None;
            }
            let p = self
                .io
                .last("out")
                .unwrap()
                .payload()
                .as_matrix()
                .unwrap()
                .clone();
            assert!(std::ptr::eq(p.payload_type(), &OKLAB));
            Some(p.data().clone())
        }

        /// One pull; the written colours read as sRGB.
        fn pull(&mut self, dt: f64) -> Option<Array2<f32>> {
            self.pull_lab(dt)
                .map(|lab| convert(lab.view(), Model::Oklab, Model::Srgb).unwrap())
        }
    }

    fn is(row: ndarray::ArrayView1<'_, f32>, color: [f32; 3]) -> bool {
        row.iter()
            .zip(color)
            .all(|(a, b)| (a - b).abs() <= 0.02 + 1e-5 * b.abs())
    }

    fn count(out: &Array2<f32>, color: [f32; 3]) -> usize {
        out.rows().into_iter().filter(|r| is(*r, color)).count()
    }

    fn lab_of(color: [f32; 3]) -> [f32; 3] {
        let lab = color_rows(
            &Payload::Matrix(new_color(&RGB, array![color], None).unwrap()),
            &OKLAB,
        )
        .unwrap();
        [lab[[0, 0]], lab[[0, 1]], lab[[0, 2]]]
    }

    #[test]
    fn test_two_equal_shares_split_in_half() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.0}));
        d.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let out = d.pull(0.025).unwrap();
        assert_eq!(out.dim(), (100, 3));
        assert!(out.rows().into_iter().take(50).all(|r| is(r, RED)));
        assert!(out.rows().into_iter().skip(50).all(|r| is(r, GREEN)));
    }

    #[test]
    fn test_shares_three_to_one() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.0}));
        d.feed(Some(&[RED, GREEN]), Some(&[3.0, 1.0]));
        let out = d.pull(0.025).unwrap();
        assert_eq!((count(&out, RED), count(&out, GREEN)), (75, 25));
        d.feed(None, Some(&[30.0, 10.0])); // only the ratio matters
        let again = d.pull(0.025).unwrap();
        assert!(again
            .iter()
            .zip(&out)
            .all(|(a, b)| (a - b).abs() <= 1e-5 + 1e-8 * b.abs()));
    }

    #[test]
    fn test_repeat_doubles_the_pattern() {
        let mut once = Driver::new(json!({"count": 100, "blend": 0.0}));
        once.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let mut twice = Driver::new(json!({"count": 100, "repeat": 2, "blend": 0.0}));
        twice.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let (a, b) = (once.pull(0.025).unwrap(), twice.pull(0.025).unwrap());
        for i in 0..50 {
            for j in 0..3 {
                assert!((b[[i, j]] - a[[2 * i, j]]).abs() <= 0.02 + 1e-5);
                assert!((b[[i, j]] - b[[50 + i, j]]).abs() <= 1e-6);
            }
        }
        assert!(b.rows().into_iter().take(25).all(|r| is(r, RED)) && is(b.row(30), GREEN));
    }

    #[test]
    fn test_drift_moves_pattern_by_dt_times_drift() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.0, "drift": 20.0}));
        d.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        d.pull(0.0); // offset 0
        let out = d.pull(0.5).unwrap(); // 10 lights toward higher numbers
        assert!(
            is(out.row(9), GREEN)
                && is(out.row(10), RED)
                && is(out.row(59), RED)
                && is(out.row(60), GREEN)
        );
        let mut back = Driver::new(json!({"count": 100, "blend": 0.0, "drift": -20.0}));
        back.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let out = back.pull(0.5).unwrap();
        assert!(
            is(out.row(39), RED)
                && is(out.row(40), GREEN)
                && is(out.row(89), GREEN)
                && is(out.row(90), RED)
        );
    }

    #[test]
    fn test_blend_zero_hard_edges_and_blend_gives_oklab_midpoint() {
        let mut hard = Driver::new(json!({"count": 100, "blend": 0.0}));
        hard.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let out = hard.pull(0.025).unwrap();
        assert!(out.rows().into_iter().all(|r| is(r, RED) || is(r, GREEN)));

        let mut soft = Driver::new(json!({"count": 100, "blend": 0.5}));
        soft.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let out = soft.pull(0.025).unwrap();
        assert!(
            out.rows().into_iter().any(|r| !is(r, RED) && !is(r, GREEN)),
            "an edge has intermediate colours"
        );
        let lab = convert(array![RED, GREEN].view(), Model::Srgb, Model::Oklab).unwrap();
        let mean = lab.mean_axis(Axis(0)).unwrap().insert_axis(Axis(0));
        let expected = convert(mean.view(), Model::Oklab, Model::Srgb).unwrap();
        let edge = out
            .slice(ndarray::s![49..51, ..])
            .mean_axis(Axis(0))
            .unwrap();
        // the light nearest the edge at 50 is close to the OKLab midpoint
        assert!(edge
            .iter()
            .zip(expected.row(0))
            .all(|(a, b)| (a - b).abs() <= 0.05));
        // not an sRGB average
        assert!(!expected
            .row(0)
            .iter()
            .zip([0.5, 0.5, 0.0])
            .all(|(a, b)| (a - b).abs() <= 0.03));
    }

    #[test]
    fn test_blend_is_seamless_across_the_wrap() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.5}));
        d.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        let out = d.pull(0.025).unwrap();
        assert!(!is(out.row(0), RED) || !is(out.row(99), GREEN)); // edges at both ends are soft
    }

    #[test]
    fn test_small_share_change_moves_colors_a_little() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.5}));
        d.feed(Some(&[RED, GREEN]), Some(&[50.0, 50.0]));
        let a = d.pull(0.025).unwrap();
        d.feed(None, Some(&[50.5, 49.5]));
        let b = d.pull(0.025).unwrap();
        let most = a
            .iter()
            .zip(&b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f32, f32::max);
        assert!(a != b && most < 0.15);
    }

    #[test]
    fn test_zero_and_tiny_shares_are_dropped() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.0, "min_share": 0.05}));
        d.feed(Some(&[RED, GREEN, BLUE]), Some(&[1.0, 0.01, 1.0]));
        let out = d.pull(0.025).unwrap();
        assert_eq!(
            (count(&out, GREEN), count(&out, RED), count(&out, BLUE)),
            (0, 50, 50)
        );
    }

    #[test]
    fn test_writes_nothing_without_input_or_with_zero_shares() {
        let mut d = Driver::new(json!({"count": 10}));
        assert!(d.pull(0.025).is_none());
        d.feed(Some(&[RED, GREEN]), None);
        assert!(d.pull(0.025).is_none());
        d.feed(None, Some(&[0.0, 0.0]));
        assert!(d.pull(0.025).is_none());
        d.feed(None, Some(&[1.0, 1.0]));
        assert!(d.pull(0.025).is_some());
    }

    #[test]
    fn test_update_config_keeps_drift_offset() {
        let mut d = Driver::new(json!({"count": 100, "blend": 0.0, "drift": 20.0}));
        d.feed(Some(&[RED, GREEN]), Some(&[1.0, 1.0]));
        d.pull(0.0);
        d.pull(0.5);
        let outcome = reload(
            "BandsNode",
            &mut d.node,
            &with_id("b", json!({"count": 100, "blend": 0.0, "drift": 20.0})),
            &with_id("b", json!({"count": 100, "blend": 0.0, "drift": 0.0})),
        );
        assert!(matches!(outcome, Reloaded::Applied));
        let out = d.pull(1.0).unwrap();
        assert!(is(out.row(9), GREEN) && is(out.row(10), RED));
    }

    #[test]
    fn test_pull_is_well_under_a_millisecond() {
        let mut d = Driver::new(json!({"count": 530, "repeat": 2, "blend": 0.3, "drift": 3.0}));
        let mut rng = rasl_signal::rng::Generator::new(1);
        let colors: Vec<[f32; 3]> = (0..6)
            .map(|_| {
                [
                    rng.random_f64() as f32,
                    rng.random_f64() as f32,
                    rng.random_f64() as f32,
                ]
            })
            .collect();
        let shares: Vec<f32> = (0..6).map(|_| rng.random_f64() as f32).collect();
        d.feed(Some(&colors), Some(&shares));
        for _ in 0..20 {
            d.pull_lab(0.025);
        }
        let start = Instant::now();
        for _ in 0..200 {
            d.pull_lab(0.025);
        }
        let per_pull = start.elapsed().as_secs_f64() / 200.0;
        // Python's 1 ms budget in release. Debug builds (which CI tests) take about 0.4 ms,
        // and a busy runner pushed that past 1 ms, so they get 3 ms: slack for load, still
        // well under a 25 ms frame
        let budget = if cfg!(debug_assertions) { 0.003 } else { 0.001 };
        assert!(per_pull < budget, "{:.3} ms per pull", per_pull * 1000.0);
    }

    #[test]
    fn test_min_share_drops_a_band_that_would_otherwise_show() {
        let shares = [10.0, 0.4, 10.0]; // green is about 2% of the total: about two lights of 100
        let mut shown = Driver::new(json!({"count": 100, "blend": 0.0, "min_share": 0.0}));
        shown.feed(Some(&[RED, GREEN, BLUE]), Some(&shares));
        assert!(count(&shown.pull(0.025).unwrap(), GREEN) >= 1);
        let mut dropped = Driver::new(json!({"count": 100, "blend": 0.0, "min_share": 0.05}));
        dropped.feed(Some(&[RED, GREEN, BLUE]), Some(&shares));
        let out = dropped.pull(0.025).unwrap();
        assert_eq!(
            (count(&out, GREEN), count(&out, RED), count(&out, BLUE)),
            (0, 50, 50)
        );
    }

    #[test]
    fn test_when_every_share_is_below_min_share_the_largest_fills_the_string() {
        let mut d = Driver::new(json!({"count": 20, "blend": 0.0, "min_share": 0.5}));
        d.feed(Some(&[RED, GREEN, BLUE]), Some(&[1.0, 1.5, 2.0])); // 22%, 33%, 44%
        assert_eq!(count(&d.pull(0.025).unwrap(), BLUE), 20);
    }

    #[test]
    fn test_a_nan_color_reads_as_black() {
        let mut d = Driver::new(json!({"count": 20, "blend": 0.3}));
        d.feed(
            Some(&[[f32::NAN, 0.0, 0.0], [1.0, 1.0, 1.0]]),
            Some(&[1.0, 1.0]),
        );
        let out = d.pull(0.025).unwrap();
        assert!(!out.iter().any(|v| v.is_nan()));
        assert!(is(out.row(2), [0.0, 0.0, 0.0]));
    }

    #[test]
    fn test_a_new_count_takes_a_restart() {
        let mut d = Driver::new(json!({"count": 10}));
        let outcome = reload(
            "BandsNode",
            &mut d.node,
            &with_id("b", json!({"count": 10})),
            &with_id("b", json!({"count": 11})),
        );
        assert!(matches!(outcome, Reloaded::Restart));
    }

    #[test]
    fn test_blend_zero_with_oklab_input_gives_each_light_its_band_row_exactly() {
        let mut d = Driver::new(json!({"count": 30, "blend": 0.0}));
        let rows = [[0.5, 0.1, -0.1], [0.7, -0.05, 0.12], [0.3, 0.0, 0.0]];
        d.feed_as(Some(&rows), Some(&[1.0, 1.0, 1.0]), Some(&OKLAB));
        let out = d.pull_lab(0.025).unwrap();
        for (i, r) in out.rows().into_iter().enumerate() {
            assert_eq!(r.to_vec(), rows[i / 10]);
        }
    }

    #[test]
    fn test_the_middle_of_a_red_green_edge_is_their_oklab_mean() {
        // 101 lights, two equal bands: the edge falls on the centre of light 50
        let (red, green) = (lab_of(RED), lab_of(GREEN));
        let mut d = Driver::new(json!({"count": 101, "blend": 0.5}));
        d.feed_as(Some(&[red, green]), Some(&[1.0, 1.0]), Some(&OKLAB));
        let out = d.pull_lab(0.0).unwrap();
        for j in 0..3 {
            assert!((out[[50, j]] - (red[j] + green[j]) / 2.0).abs() <= 1e-6);
        }
    }

    #[test]
    fn test_a_plain_k_x_3_matrix_is_read_as_srgb() {
        let mut d = Driver::new(json!({"count": 4, "blend": 0.0}));
        d.feed(Some(&[RED, BLUE]), Some(&[1.0, 1.0]));
        let out = d.pull_lab(0.025).unwrap();
        let want = [lab_of(RED), lab_of(RED), lab_of(BLUE), lab_of(BLUE)];
        for (r, w) in out.rows().into_iter().zip(want) {
            assert!(r.iter().zip(w).all(|(a, b)| (a - b).abs() <= 1e-6));
        }
    }

    #[test]
    fn test_bands_declares_oklab() {
        let d = Driver::new(json!({"count": 10}));
        let out = d.node.outputs().get("out").unwrap();
        assert!(std::ptr::eq(out.produces.resolve().unwrap(), &OKLAB));
    }

    #[test]
    #[allow(clippy::excessive_precision)] // numpy's float32 values, written as Python prints them
    fn test_bands_matches_numpy() {
        // Recorded from the Python node (numpy 2.3.5) by fixtures/recorded.py: 37 lights,
        // repeat 2, blend 0.3, drift 3, three pulls of 25 ms
        let mut d = Driver::new(json!({"count": 37, "repeat": 2, "blend": 0.3, "drift": 3.0}));
        d.feed_as(
            Some(&[[1.0, 0.1, 0.1], [0.1, 1.0, 0.1], [0.1, 0.1, 1.0]]),
            Some(&[3.0, 2.0, 1.0]),
            Some(&RGB),
        );
        d.pull_lab(0.025);
        d.pull_lab(0.025);
        let out = d.pull_lab(0.025).unwrap();
        let want: [f32; 111] = [
            0.6042773723602295,
            0.17743028700351715,
            0.043746281415224075,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.7514746189117432,
            -0.005155356600880623,
            0.14796490967273712,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.7123168110847473,
            -0.14863257110118866,
            -0.009472581557929516,
            0.4667552709579468,
            -0.020123273134231567,
            -0.30226826667785645,
            0.4667552709579468,
            -0.020123273134231567,
            -0.30226826667785645,
            0.5103768110275269,
            0.042540017515420914,
            -0.19251367449760437,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6344448328018188,
            0.22076646983623505,
            0.1196494996547699,
            0.6904675364494324,
            0.11261666566133499,
            0.13320422172546387,
            0.8213762044906616,
            -0.14009782671928406,
            0.16487763822078705,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.8680018186569214,
            -0.23010694980621338,
            0.17615872621536255,
            0.49270176887512207,
            -0.033701810985803604,
            -0.27133092284202576,
            0.4667552709579468,
            -0.020123273134231567,
            -0.30226826667785645,
            0.4667552709579468,
            -0.020123273134231567,
            -0.30226826667785645,
        ];
        for (g, w) in out.iter().zip(want) {
            let ulps = (g.to_bits() as i64 - w.to_bits() as i64).abs();
            assert!(ulps <= 4 || (g - w).abs() <= 1e-6, "{g} vs {w}");
        }
    }
}
