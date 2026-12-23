//! Crossfade: fade between two colour inputs under a boolean selector. A port of
//! `nodes/effects/crossfade.py`.

use std::collections::BTreeMap;

use rasl_color::{
    coerce_color, difference, mix_into, new_color,
    payloads::{as_model_rows, common_type, model_of, model_of_type, type_of_model},
    wrap_hues,
};
use rasl_graph::{
    register_node, BaseNodeConfig, ConfigValue, CountSpec, Edge, InputCountError, InputPortSpec,
    InputSize, Node, NodeConfigError, NodeError, NodeKind, NodeType, OutputPortSpec, OutputSize,
    PortIo, PortSpecs, TickContext,
};
use rasl_signal::{MatrixPayload, BOOL};
use serde::Deserialize;

use crate::support::{
    blank_header, check, node_accessors, parse, retag, schema, stamp_from, NodeBase,
};

fn one() -> f64 {
    1.0
}

/// Settings of a Crossfade node.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrossfadeConfig {
    /// The base settings.
    #[serde(skip, default = "crate::support::unset_base")]
    pub base: BaseNodeConfig,
    /// Fade time in seconds, 0 or more.
    #[serde(default = "one")]
    pub seconds: f64,
}

crate::support::with_base!(CrossfadeConfig);

impl CrossfadeConfig {
    /// Read and check the settings.
    ///
    /// # Errors
    /// [`NodeConfigError`] for a negative `seconds`.
    pub fn parse(value: &ConfigValue) -> Result<Self, NodeConfigError> {
        let c: Self = parse(value)?;
        check::ge("seconds", c.seconds, 0.0)?;
        Ok(c)
    }
}

/// Fades between two colour inputs when a selector changes: a false `selector` shows
/// `input0`, a true one `input1`; on a change the mix moves linearly over `seconds`.
///
/// The blend and the output are in the one model that carries what both inputs can
/// ([`common_type`]): the model with more than a colour's three components (HSBK, RGBW) if one
/// input has it, whichever input that is, else `input0`'s; the other input is converted to it.
/// The model follows from the two inputs' types when the graph is built; where that names no
/// model (an `input0` that may send any), it is the model of the colour that arrives there.
///
/// A hue column goes the short way round the wheel, and holds while a colour fades to or from a
/// gray, which has no hue. A plain k x 3 matrix is taken as sRGB.
///
/// While one input has sent nothing yet, the other is shown whenever the selector picks it; a
/// fade towards the one that is missing starts when its first frame arrives.
pub struct CrossfadeNode {
    base: NodeBase,
    inputs: PortSpecs<InputPortSpec>,
    outputs: PortSpecs<OutputPortSpec>,
    seconds: f64,
    mix: Option<f64>,
    /// Each input converted to the output's model, when it must be, the labels of a colour in
    /// that model, when no input has them, and the output's header: kept so a pull allocates
    /// nothing.
    scratch: [ndarray::Array2<f32>; 2],
    labels: Option<MatrixPayload>,
    header: rasl_graph::FrameHeader,
}

impl CrossfadeNode {
    /// A node with these settings.
    pub fn new(config: &CrossfadeConfig) -> Self {
        Self {
            base: NodeBase::new(&config.base),
            inputs: PortSpecs::new([
                ("input0", InputPortSpec::new(&rasl_color::COLOR)),
                ("input1", InputPortSpec::new(&rasl_color::COLOR)),
                (
                    "selector",
                    InputPortSpec::new(&BOOL).count(CountSpec::Fixed(1)),
                ),
            ]),
            outputs: PortSpecs::new([(
                "out",
                OutputPortSpec::new(&rasl_color::COLOR)
                    .same_as(&["input0", "input1"])
                    .joins(common_type),
            )]),
            seconds: config.seconds,
            mix: None,
            scratch: Default::default(),
            labels: None,
            header: blank_header(&NodeBase::new(&config.base), &rasl_color::COLOR),
        }
    }

    fn build(value: &ConfigValue) -> Result<Box<dyn Node>, NodeConfigError> {
        Ok(Box::new(Self::new(&CrossfadeConfig::parse(value)?)))
    }

    /// The mix after one more pull towards `target` (0 or 1).
    fn step(&self, target: f64, dt: f64) -> f64 {
        match self.mix {
            None => target,
            Some(_) if self.seconds <= 0.0 => target,
            Some(mix) => {
                let step = dt / self.seconds;
                if target > mix {
                    target.min(mix + step)
                } else if target < mix {
                    target.max(mix - step)
                } else {
                    mix
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl Node for CrossfadeNode {
    node_accessors!();

    fn validate_connections(&self, incoming: &[Edge]) -> Result<(), String> {
        for required in ["input0", "input1", "selector"] {
            if !incoming.iter().any(|e| &*e.target_port == required) {
                return Err(format!(
                    "Crossfade requires input '{required}' to be connected"
                ));
            }
        }
        Ok(())
    }

    fn output_counts(
        &self,
        inputs: &BTreeMap<String, InputSize>,
    ) -> Result<BTreeMap<String, OutputSize>, InputCountError> {
        let count = |port: &str| inputs.get(port).and_then(|s| s.count);
        if let (Some(c0), Some(c1)) = (count("input0"), count("input1")) {
            if c0 != c1 {
                return Err(InputCountError {
                    port: "input1".to_string(),
                    message: format!(
                        "Crossfade inputs must have one element count, got input0={c0}, input1={c1}"
                    ),
                });
            }
        }
        Ok(BTreeMap::new())
    }

    fn pull(&mut self, tick: &TickContext, io: &mut dyn PortIo) -> Result<(), NodeError> {
        let frame0 = io.read("input0")?.cloned();
        let frame1 = io.read("input1")?.cloned();
        let Some(selector) = io.read("selector")?.cloned() else {
            return Ok(());
        };
        let Some(first) = selector
            .payload()
            .as_matrix()
            .and_then(|m| m.data().iter().next().copied())
        else {
            return Ok(());
        };
        let target = if first != 0.0 { 1.0 } else { 0.0 };
        // The plan's type, which the ports after this one were checked against. It names no
        // model when input0's is only known as it runs, and the output is then in that one
        let planned = io.carries("out").filter(|ty| model_of_type(ty).is_some());
        // An input that has sent nothing yet is needed only to blend with it: at either end the
        // other stands in for it, and a fade towards it waits
        let (has0, has1) = (frame0.is_some(), frame1.is_some());
        let ready = |mix: f64| (has0 || (mix >= 1.0 && planned.is_some())) && (has1 || mix <= 0.0);
        let next = self.step(target, tick.dt);
        let Some(mix) = [Some(next), self.mix]
            .into_iter()
            .flatten()
            .find(|mix| ready(*mix))
        else {
            return Ok(());
        };
        self.mix = Some(mix);
        let (Some(frame0), Some(frame1)) = (
            frame0.as_ref().or(frame1.as_ref()),
            frame1.as_ref().or(frame0.as_ref()),
        ) else {
            return Ok(());
        };
        let fail = |e: rasl_color::ColorError| NodeError::new(e.to_string());
        let c0 = coerce_color(frame0.payload()).map_err(fail)?;
        let c1 = coerce_color(frame1.payload()).map_err(fail)?;
        let [m0, m1] = [&c0, &c1].map(|c| model_of(c).expect("a coerced colour has a model"));
        let target_type = planned.unwrap_or_else(|| type_of_model(m0));
        let model = model_of_type(target_type).expect("a model's type");
        // The labels of what comes out: an input's that is in the model, else that model's own
        // (the input in it has sent nothing yet), made when the model changes
        if m0 == model {
            retag(&mut self.header, &c0);
        } else if m1 == model {
            retag(&mut self.header, &c1);
        } else {
            let labels = match self.labels.take() {
                Some(labels) if std::ptr::eq(labels.payload_type(), target_type) => labels,
                _ => {
                    let none = ndarray::Array2::zeros((0, model.components()));
                    new_color(target_type, none, None).map_err(fail)?
                }
            };
            retag(&mut self.header, self.labels.insert(labels));
        }
        if let Some(planned) = planned {
            self.header.payload_type = planned;
        }
        stamp_from(&mut self.header, frame0);
        // Input side: each input in the one model; the blend and the output stay in it
        let mut scratch = std::mem::take(&mut self.scratch);
        let result = (|| {
            let [scratch0, scratch1] = &mut scratch;
            let d0 = if m0 == model {
                c0.data().view()
            } else {
                as_model_rows(frame0.payload(), target_type, scratch0).map_err(fail)?
            };
            let d1 = if m1 == model {
                c1.data().view()
            } else {
                as_model_rows(frame1.payload(), target_type, scratch1).map_err(fail)?
            };
            if d0.nrows() != d1.nrows() {
                return Err(NodeError::new(format!(
                    "Crossfade inputs must have matching count, got input0={}, input1={}",
                    d0.nrows(),
                    d1.nrows()
                )));
            }
            if d0.dim() != d1.dim() || d0.ncols() != model.components() {
                // The blend's own error (a width that is not the model's)
                let delta = difference(d1, d0, Some(model)).map_err(fail)?;
                let blended = &d0 + &(delta * mix as f32);
                wrap_hues(blended.view(), Some(model)).map_err(fail)?;
                return Err(NodeError::new("Crossfade inputs do not blend"));
            }
            // The blend, computed into the buffer
            let out = io.acquire_with("out", d0.nrows(), Some(d0.ncols()))?.buf;
            mix_into(d0, d1, mix as f32, Some(model), out).map_err(fail)?;
            io.commit("out", &self.header)
        })();
        self.scratch = scratch;
        result
    }
}

register_node!(NodeType::new(
    "CrossfadeNode",
    NodeKind::Transform,
    CrossfadeNode::build,
    schema::<CrossfadeConfig>
)
.with_aliases(&["Crossfade", "crossfade"]));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::*;
    use ndarray::{array, Array2};
    use rasl_color::{color_rows, HSBK, HSL, OKLAB, RGB, RGBW};
    use rasl_graph::testing::TestIo;
    use rasl_signal::{Frame, Payload};
    use serde_json::json;

    fn fade(seconds: f64) -> (CrossfadeNode, TestIo) {
        let node = CrossfadeNode::new(
            &CrossfadeConfig::parse(&with_id("x", json!({"seconds": seconds}))).unwrap(),
        );
        let io = TestIo::for_node(&node);
        (node, io)
    }

    fn hsl(data: Array2<f32>) -> MatrixPayload {
        new_color(&HSL, data, None).unwrap()
    }

    fn select(io: &mut TestIo, on: bool) {
        let v = if on { 1.0 } else { 0.0 };
        io.set(
            "selector",
            frame(
                0.0,
                MatrixPayload::of_type(&BOOL, array![[v]], Default::default()).unwrap(),
            ),
        );
    }

    fn pulled(node: &mut CrossfadeNode, io: &mut TestIo, dt: f64) -> Frame {
        rasl_graph::testing::pull(&mut *node, &tick(0, 0.0, dt), io).unwrap();
        io.last("out").unwrap().clone()
    }

    fn close(a: &Array2<f32>, b: &Array2<f32>, atol: f32) {
        assert_eq!(a.dim(), b.dim());
        for (x, y) in a.iter().zip(b.iter()) {
            assert!((x - y).abs() <= atol + 1e-7 * y.abs(), "{a} vs {b}");
        }
    }

    fn start(
        c0: MatrixPayload,
        c1: MatrixPayload,
        seconds: f64,
        on: bool,
    ) -> (CrossfadeNode, TestIo) {
        let (node, mut io) = fade(seconds);
        io.set_carries("out", common_type(c0.payload_type(), c1.payload_type()));
        io.set("input0", frame(0.0, c0));
        io.set("input1", frame(0.0, c1));
        select(&mut io, on);
        (node, io)
    }

    #[test]
    fn test_crossfade_initial_false_outputs_input0() {
        let c0 = hsl(array![[0.1, 0.2, 0.3]]);
        let (mut node, mut io) = start(c0.clone(), hsl(array![[0.9, 0.8, 0.7]]), 1.0, false);
        let out = pulled(&mut node, &mut io, 0.1);
        let p = out.payload().as_matrix().unwrap();
        assert!(std::ptr::eq(p.payload_type(), &HSL));
        close(p.data(), c0.data(), 0.0);
    }

    #[test]
    fn test_crossfade_initial_true_outputs_input1() {
        let c1 = hsl(array![[0.9, 0.8, 0.7]]);
        let (mut node, mut io) = start(hsl(array![[0.1, 0.2, 0.3]]), c1.clone(), 1.0, true);
        let out = pulled(&mut node, &mut io, 0.1);
        let p = out.payload().as_matrix().unwrap();
        assert_eq!(model_of(p), Some(rasl_color::Model::Hsl));
        close(p.data(), c1.data(), 0.0);
    }

    #[test]
    fn test_crossfade_progresses_over_seconds() {
        let c1 = hsl(array![[0.5, 1.0, 0.5]]);
        let (mut node, mut io) = start(hsl(array![[0.0, 0.0, 0.0]]), c1.clone(), 1.0, false);
        pulled(&mut node, &mut io, 0.1);
        select(&mut io, true); // after 0.5 s, halfway
        let out = pulled(&mut node, &mut io, 0.5);
        // The black has no hue of its own, so the colour's holds
        close(data(&out), &array![[0.5, 0.5, 0.25]], 0.0);
        let out = pulled(&mut node, &mut io, 0.5); // another 0.5 s: all the way
        close(data(&out), c1.data(), 0.0);
    }

    #[test]
    fn test_crossfade_seconds_zero_is_instant() {
        let c1 = hsl(array![[0.8, 0.8, 0.8]]);
        let (mut node, mut io) = start(hsl(array![[0.2, 0.2, 0.2]]), c1.clone(), 0.0, false);
        pulled(&mut node, &mut io, 0.1);
        select(&mut io, true);
        let out = pulled(&mut node, &mut io, 0.0001);
        close(data(&out), c1.data(), 0.0);
    }

    #[test]
    fn test_crossfade_hue_wrap_shortest_path() {
        let (mut node, mut io) = start(
            hsl(array![[0.1, 0.5, 0.5]]),
            hsl(array![[0.9, 0.5, 0.5]]),
            1.0,
            false,
        );
        pulled(&mut node, &mut io, 0.0);
        select(&mut io, true); // halfway wraps to 0, not 0.5
        let out = pulled(&mut node, &mut io, 0.5);
        let d = data(&out);
        let hue = d[[0, 0]];
        assert!(hue.abs().min((hue - 1.0).abs()) <= 1e-6);
        close(
            &d.slice(ndarray::s![.., 1..]).to_owned(),
            &array![[0.5, 0.5]],
            1e-6,
        );
    }

    /// tests/graph/test_counts.py: input0 with 2 colours and input1 with 1 are refused when
    /// the plan is built, naming both counts.
    #[test]
    fn test_crossfade_inputs_must_match() {
        let node = CrossfadeNode::build(&with_id("x", json!({}))).unwrap();
        let size = |count| rasl_graph::InputSize {
            count: Some(count),
            components: Some(3),
        };
        let e = node
            .output_counts(&BTreeMap::from([
                ("input0".to_string(), size(2)),
                ("input1".to_string(), size(1)),
                ("selector".to_string(), size(1)),
            ]))
            .unwrap_err();
        assert!(
            e.message
                .contains("Crossfade inputs must have one element count, got input0=2, input1=1"),
            "{}",
            e.message
        );
    }

    #[test]
    fn test_crossfade_count_mismatch_is_error() {
        let (mut node, mut io) = start(
            hsl(array![[0.1, 0.2, 0.3]]),
            hsl(array![[0.9, 0.8, 0.7], [0.8, 0.7, 0.6]]),
            0.0,
            true,
        );
        let error = rasl_graph::testing::pull(&mut node, &tick(0, 0.0, 0.1), &mut io).unwrap_err();
        assert!(error.to_string().contains("matching count"), "{error}");
    }

    /// Crossfade's output `at` of the way from `c0` to `c1` (a 1 s fade).
    fn halfway(c0: MatrixPayload, c1: MatrixPayload, at: f64) -> Frame {
        let (mut node, mut io) = start(c0, c1, 1.0, false);
        pulled(&mut node, &mut io, 0.0);
        select(&mut io, true);
        pulled(&mut node, &mut io, at)
    }

    #[test]
    fn test_rgb_inputs_blend_in_srgb_and_stay_rgb() {
        let a: Array2<f32> = array![[1.0, 0.0, 0.2], [0.0, 0.5, 1.0]];
        let b: Array2<f32> = array![[0.0, 1.0, 0.6], [1.0, 0.5, 0.0]];
        let out = halfway(
            new_color(&RGB, a.clone(), None).unwrap(),
            new_color(&RGB, b.clone(), None).unwrap(),
            0.5,
        );
        assert!(std::ptr::eq(
            out.payload().as_matrix().unwrap().payload_type(),
            &RGB
        ));
        close(data(&out), &((a + b) / 2.0), 1e-6); // the sRGB mean, not an HSL one
    }

    #[test]
    fn test_hsl_hues_095_and_005_meet_at_0_and_stay_hsl() {
        let out = halfway(
            hsl(array![[0.95, 0.8, 0.5]]),
            hsl(array![[0.05, 0.4, 0.3]]),
            0.5,
        );
        assert!(std::ptr::eq(
            out.payload().as_matrix().unwrap().payload_type(),
            &HSL
        ));
        let d = data(&out);
        let hue = d[[0, 0]];
        assert!((0.0..1.0).contains(&hue) && hue.min(1.0 - hue) <= 1e-6);
        close(
            &d.slice(ndarray::s![.., 1..]).to_owned(),
            &array![[0.6, 0.4]],
            1e-6,
        );
    }

    #[test]
    fn test_oklab_input0_takes_srgb_input1_converted_and_ends_at_it_in_oklab() {
        let lab = new_color(&OKLAB, array![[0.4, 0.1, -0.05]], None).unwrap();
        let rgb = new_color(&RGB, array![[0.2, 0.9, 0.3]], None).unwrap();
        let out = halfway(lab, rgb.clone(), 1.0);
        assert!(std::ptr::eq(
            out.payload().as_matrix().unwrap().payload_type(),
            &OKLAB
        ));
        let expected = color_rows(&Payload::Matrix(rgb), &OKLAB).unwrap();
        close(data(&out), &expected, 1e-6);
    }

    #[test]
    fn test_an_input_with_more_than_a_color_sets_the_model_whichever_it_is() {
        let lab = || new_color(&OKLAB, array![[0.4, 0.1, -0.05]], None).unwrap();
        let white = || new_color(&HSBK, array![[0.0, 0.0, 1.0, 0.25]], None).unwrap();
        let as_hsbk = color_rows(&Payload::Matrix(lab()), &HSBK).unwrap();
        let is_hsbk = |f: &Frame| std::ptr::eq(f.payload().payload_type(), &HSBK);
        for (c0, c1, first, last) in [
            (lab(), white(), &as_hsbk, white().data()),
            (white(), lab(), white().data(), &as_hsbk),
        ] {
            let (mut node, mut io) = start(c0, c1, 1.0, false);
            let out = pulled(&mut node, &mut io, 0.0);
            assert!(is_hsbk(&out));
            close(data(&out), first, 0.0);
            select(&mut io, true);
            let out = pulled(&mut node, &mut io, 0.5);
            assert!(is_hsbk(&out));
            let kelvin = (as_hsbk[[0, 3]] + 0.25) / 2.0;
            assert!((data(&out)[[0, 3]] - kelvin).abs() < 1e-6);
            let out = pulled(&mut node, &mut io, 0.5);
            close(data(&out), last, 0.0);
        }
    }

    #[test]
    fn test_two_inputs_that_each_have_more_than_a_color_stay_in_input0s_model() {
        let hsbk = new_color(&HSBK, array![[0.0, 0.0, 1.0, 0.25]], None).unwrap();
        let rgbw = new_color(&RGBW, array![[0.2, 0.4, 0.6, 0.5]], None).unwrap();
        for (c0, c1, ty) in [(hsbk.clone(), rgbw.clone(), &HSBK), (rgbw, hsbk, &RGBW)] {
            let out = halfway(c0, c1, 0.5);
            assert!(std::ptr::eq(out.payload().payload_type(), ty));
        }
    }

    #[test]
    fn test_an_input_that_has_sent_nothing_holds_back_only_a_fade_towards_it() {
        let (c0, c1) = (array![[0.1, 0.5, 0.5]], array![[0.3, 0.5, 0.5]]);
        for missing in ["input0", "input1"] {
            let (mut node, mut io) = start(hsl(c0.clone()), hsl(c1.clone()), 1.0, false);
            io.clear(missing);
            let (there, late) = if missing == "input0" {
                (&c1, &c0)
            } else {
                (&c0, &c1)
            };
            let mut pull = |io: &mut TestIo, dt| {
                rasl_graph::testing::pull(&mut node, &tick(0, 0.0, dt), io).unwrap();
                io.last("out").map(|f| data(f).clone())
            };
            // Nothing to show while the selector picks the missing one
            select(&mut io, missing == "input1");
            assert!(pull(&mut io, 0.1).is_none(), "{missing}");
            // The other is shown at once: nothing was shown to fade from
            select(&mut io, missing == "input0");
            close(&pull(&mut io, 0.1).unwrap(), there, 0.0);
            // A fade towards the missing one waits for it, showing the other
            select(&mut io, missing == "input1");
            close(&pull(&mut io, 0.5).unwrap(), there, 0.0);
            io.set(missing, frame(0.0, hsl(late.clone())));
            close(&pull(&mut io, 0.5).unwrap(), &array![[0.2, 0.5, 0.5]], 1e-6);
            close(&pull(&mut io, 0.5).unwrap(), late, 1e-6);
        }
    }

    #[test]
    fn test_validate_connections_needs_all_three_inputs() {
        let (node, _) = fade(1.0);
        let error = node.validate_connections(&[]).unwrap_err();
        assert_eq!(error, "Crossfade requires input 'input0' to be connected");
    }
}
