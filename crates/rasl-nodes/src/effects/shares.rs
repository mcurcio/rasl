//! Shares: parts of a whole as shares, with an off row for the rest. A port of
//! `nodes/effects/shares.py`.

use std::collections::BTreeMap;

use ndarray::Array2;
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, InputCountError, InputPortSpec,
    InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize,
    PortIo, PortSpecs, TickContext,
};
use rasl_signal::MATRIX;
use serde::Deserialize;

use crate::support::{header, matrix_of, node_accessors, parse, schema, stamp, sum_f64, NodeBase};

/// A sum of parts at or under this is none.
const NONE: f64 = 1e-9;

/// k parts of a whole and its off part as k + 1 shares (the off row last), and the part
/// counted nowhere.
///
/// `uncounted = clip(1 - off - sum(parts), 0, 1)`. With `spread` the parts are scaled to
/// fill `1 - off` and the off row is `off`; without it, or when the parts sum to 1e-9 or
/// less, the parts stay and the off row is `off + uncounted`. Then shares are clipped at 0
/// and divided by their sum (1e-9 at least), so they sum to 1.
pub fn shares_of(parts: &[f64], off: f64, spread: bool) -> (Vec<f64>, f64) {
    let mut shares = Vec::with_capacity(parts.len() + 1);
    let uncounted = shares_into(parts, off, spread, &mut shares);
    (shares, uncounted)
}

/// [`shares_of`] into `shares` (cleared first), allocating only when it outgrows its
/// capacity: the part counted nowhere.
pub fn shares_into(parts: &[f64], off: f64, spread: bool, shares: &mut Vec<f64>) -> f64 {
    let counted = sum_f64(parts);
    let lit = 1.0 - off;
    // Python's min(max(x, 0), 1), which keeps a NaN as f64::clamp does
    let uncounted = (lit - counted).clamp(0.0, 1.0);
    shares.clear();
    shares.extend_from_slice(parts);
    shares.push(off);
    let k = parts.len();
    if spread && counted > NONE {
        for s in &mut shares[..k] {
            *s *= lit / counted;
        }
    } else {
        shares[k] += uncounted;
    }
    for s in shares.iter_mut() {
        if *s < 0.0 {
            *s = 0.0; // np.clip keeps NaN
        }
    }
    let total = sum_f64(shares).max(NONE);
    for s in shares.iter_mut() {
        *s /= total;
    }
    uncounted
}

/// Where the part no part counts goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum Rest {
    /// Shared among the parts.
    #[default]
    Spread,
    /// Given to the off row.
    Off,
}

/// Settings of a Shares node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SharesConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// The part no part counts: `spread` shares it among the parts, `off` gives it to the off row.
    #[serde(default)]
    pub rest: Rest,
}

crate::support::with_base!(SharesConfig);

/// Turns k parts of a whole and its off part into k + 1 shares summing to 1, the off row
/// last ([`shares_of`]), and reports the uncounted part. No state.
pub struct SharesNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    spread: bool,
    /// The parts and shares of this pull, and the two outputs' header: kept so a pull
    /// allocates nothing.
    parts: Vec<f64>,
    shares: Vec<f64>,
    header: rasl_graph::FrameHeader,
}

impl SharesNode {
    /// A node with these settings.
    pub fn new(config: &SharesConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                (
                    "parts",
                    InputPortSpec::new(&MATRIX)
                        .components(1)
                        .describe("k x 1, each >= 0: the parts of the whole"),
                ),
                (
                    "off",
                    InputPortSpec::new(&MATRIX)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe("1 x 1, 0..1: the off part"),
                ),
            ]),
            outputs: PortSpecs::new([
                (
                    "shares",
                    OutputPortSpec::new(&MATRIX)
                        .components(1)
                        .describe("(k + 1) x 1, >= 0, summing to 1: each part's share, then off"),
                ),
                (
                    "uncounted",
                    OutputPortSpec::new(&MATRIX)
                        .count(CountSpec::Fixed(1))
                        .components(1)
                        .describe("1 x 1, 0..1: the part counted by no part and not off"),
                ),
            ]),
            parts: Vec::new(),
            shares: Vec::new(),
            header: header(
                &NodeBase::new(&config.base),
                &format!("shares.{}", config.base.id).into(),
                0.0,
                &MATRIX,
            ),
            spread: config.rest == Rest::Spread,
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&parse(value)?)))
    }
}

fn shape(a: &Array2<f32>) -> String {
    format!("({}, {})", a.nrows(), a.ncols())
}

#[async_trait::async_trait]
impl Node for SharesNode {
    node_accessors!();

    /// Pure: Shares of this tick's input.
    fn time_model(&self, _wiring: &rasl_graph::Wiring) -> rasl_graph::TimeModel {
        rasl_graph::TimeModel::Pure
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let count = inputs.get("parts").and_then(|p| p.count).map(|c| c + 1);
        Ok(BTreeMap::from([(
            "shares".to_string(),
            OutputSize {
                count,
                components: Some(1),
            },
        )]))
    }

    fn pull(&mut self, _tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let (Some(parts), Some(off)) = (io.read("parts")?.cloned(), io.read("off")?.cloned())
        else {
            return Ok(());
        };
        let values = matrix_of(&parts, self.base.id())?.data();
        let rest = matrix_of(&off, self.base.id())?.data();
        if values.ncols() != 1 {
            return Err(NodeError::new(format!(
                "Shares {}: parts are k x 1, got {}",
                self.base.id(),
                shape(values)
            )));
        }
        if rest.dim() != (1, 1) {
            return Err(NodeError::new(format!(
                "Shares {}: off is 1 x 1, got {}",
                self.base.id(),
                shape(rest)
            )));
        }
        self.parts.clear();
        self.parts.extend(values.iter().map(|&v| f64::from(v)));
        let uncounted = shares_into(
            &self.parts,
            f64::from(rest[[0, 0]]),
            self.spread,
            &mut self.shares,
        );
        // Both outputs filled in their buffers, plain matrices with the node's topic
        stamp(
            &mut self.header,
            &self.base,
            parts.timestamp().max(off.timestamp()),
        );
        let mut out = io.acquire_with("shares", self.shares.len(), Some(1))?.buf;
        for (o, &s) in out.iter_mut().zip(&self.shares) {
            *o = s as f32;
        }
        io.commit("shares", &self.header)?;
        io.acquire_with("uncounted", 1, Some(1))?
            .buf
            .fill(uncounted as f32);
        io.commit("uncounted", &self.header)
    }
}

register_node!(NodeType::new(
    "SharesNode",
    NodeKind::Transform,
    SharesNode::build,
    schema::<SharesConfig>
)
.with_aliases(&["Shares"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use rasl_graph::testing::TestIo;
    use rasl_signal::MatrixPayload;
    use serde_json::json;

    fn approx(a: &[f64], b: &[f64]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() <= 1e-6 * y.abs().max(1e-6), "{a:?} != {b:?}");
        }
    }

    #[test]
    fn test_spread_scales_the_parts_to_fill_the_lit_part() {
        let (shares, uncounted) = shares_of(&[0.5, 0.2], 0.1, true);
        approx(&shares, &[0.5 * 0.9 / 0.7, 0.2 * 0.9 / 0.7, 0.1]);
        approx(&[uncounted], &[0.2]);
    }

    #[test]
    fn test_off_gives_the_uncounted_part_to_the_off_row() {
        let (shares, uncounted) = shares_of(&[0.5, 0.2], 0.1, false);
        approx(&shares, &[0.5, 0.2, 0.3]);
        approx(&[uncounted], &[0.2]);
    }

    #[test]
    fn test_spread_with_no_part_counted_falls_back_to_off() {
        let (shares, uncounted) = shares_of(&[0.0, 0.0], 0.4, true);
        approx(&shares, &[0.0, 0.0, 1.0]);
        approx(&[uncounted], &[0.6]);
        let (shares, _) = shares_of(&[1e-10], 0.4, true);
        approx(&shares[1..], &[1.0]);
        let (shares, uncounted) = shares_of(&[], 0.0, true);
        assert_eq!((shares, uncounted), (vec![1.0], 1.0));
    }

    #[test]
    fn test_shares_always_sum_to_1_even_when_parts_overlap_the_off_part() {
        for spread in [true, false] {
            let (shares, uncounted) = shares_of(&[0.5], 0.9, spread);
            approx(&[shares.iter().sum()], &[1.0]);
            assert!(shares.iter().all(|&s| s >= 0.0));
            assert_eq!(uncounted, 0.0);
            let (shares, _) = shares_of(&[0.7, 0.6], 0.0, spread);
            approx(&[shares.iter().sum()], &[1.0]);
        }
    }

    #[test]
    fn test_a_90_percent_black_picture_gives_its_tenth_to_its_one_part() {
        for spread in [true, false] {
            let (shares, uncounted) = shares_of(&[0.1, 0.0, 0.0, 0.0], 0.9, spread);
            approx(&shares, &[0.1, 0.0, 0.0, 0.0, 0.9]);
            assert!(uncounted.abs() < 1e-12);
        }
    }

    #[test]
    fn test_shares_and_uncounted_are_written_once_both_have_a_frame_stamped_with_the_newer() {
        let mut node = SharesNode::new(&parse(&with_id("shares", json!({"rest": "off"}))).unwrap());
        let mut io = TestIo::for_node(&node);
        io.set("parts", frame(4.0, col(&[0.5, 0.2])));
        rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap();
        assert!(io.last("shares").is_none() && io.last("uncounted").is_none());
        io.set("off", frame(2.0, col(&[0.1])));
        for n in 1..3 {
            rasl_graph::testing::pull(&mut node, &tick(n, 0.0, 0.0), &mut io).unwrap();
            let shares = io.last("shares").unwrap();
            let uncounted = io.last("uncounted").unwrap();
            assert_eq!((shares.timestamp(), uncounted.timestamp()), (4.0, 4.0));
            let got: Vec<f64> = flat(shares).iter().map(|&v| f64::from(v)).collect();
            approx(&got, &[0.5, 0.2, 0.3]);
            assert!((flat(uncounted)[0] - 0.2).abs() < 1e-6);
            assert_eq!(shares.payload().payload_type(), &MATRIX);
            assert_eq!(uncounted.payload().payload_type(), &MATRIX);
        }
    }

    #[test]
    fn test_shares_has_one_row_more_than_parts_when_the_plan_is_built() {
        let node = SharesNode::new(&parse(&with_id("shares", json!({}))).unwrap());
        let sizes = |parts: Option<usize>| {
            BTreeMap::from([
                (
                    "parts".to_string(),
                    InputSize {
                        count: parts,
                        components: Some(1),
                    },
                ),
                (
                    "off".to_string(),
                    InputSize {
                        count: Some(1),
                        components: Some(1),
                    },
                ),
            ])
        };
        assert_eq!(
            node.output_counts(&sizes(Some(4))).unwrap()["shares"],
            InputSize {
                count: Some(5),
                components: Some(1)
            }
        );
        assert_eq!(
            node.output_counts(&sizes(None)).unwrap()["shares"].count,
            None
        );
    }

    #[test]
    fn test_wrong_shapes_raise_at_run_time() {
        let mut node = SharesNode::new(&parse(&with_id("shares", json!({}))).unwrap());
        let mut io = TestIo::for_node(&node);
        io.set(
            "parts",
            frame(0.0, MatrixPayload::new(Array2::zeros((2, 2)))),
        );
        io.set("off", frame(0.0, col(&[0.1])));
        let e = rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
        assert!(e.message.contains("Shares shares: parts are k x 1"), "{e}");
        io.set(
            "parts",
            frame(0.0, MatrixPayload::new(Array2::zeros((2, 1)))),
        );
        io.set("off", frame(0.0, MatrixPayload::new(Array2::zeros((2, 1)))));
        let e = rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.0), &mut io).unwrap_err();
        assert!(e.message.contains("Shares shares: off is 1 x 1"), "{e}");
    }

    #[test]
    fn test_rest_is_spread_or_off_and_a_change_rebuilds_the_node() {
        let c: SharesConfig = parse(&with_id("s", json!({}))).unwrap();
        assert_eq!(c.rest, Rest::Spread);
        assert!(parse::<SharesConfig>(&with_id("s", json!({"rest": "all"}))).is_err());
        let mut node = SharesNode::new(&c);
        assert!(matches!(
            reload(
                "SharesNode",
                &mut node,
                &with_id("s", json!({})),
                &with_id("s", json!({"rest": "off"}))
            ),
            Reloaded::Restart
        ));
    }
}
