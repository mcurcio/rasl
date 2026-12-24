//! Rules of `graph/ports/spec.py` on [`OutputPortSpec`]: an output's resolved type, count,
//! width and `carried_type` (public, for the config layer and the devices), and whether a
//! payload type names a colour model. In their own module so the spec module stays the
//! contracts thread's.

use std::collections::BTreeMap;

use rasl_signal::{PayloadType, MATRIX};

use crate::ports::spec::{Keeps, OutputPortSpec};

/// Rules of Python's `OutputPortSpec` the builder, the config layer and the devices read.
impl OutputPortSpec {
    /// The produced type, if it resolves (Python's `resolve_payload_types()[0]`).
    pub fn primary_type(&self) -> Option<&'static PayloadType> {
        self.produces.resolve()
    }

    /// The produced type's name when nothing registers it.
    pub fn unknown_type_names(&self) -> Vec<&str> {
        match &self.produces {
            crate::TypeRef::Name(name) if self.produces.resolve().is_none() => vec![name.as_ref()],
            _ => Vec::new(),
        }
    }

    /// Whether the output passes on what an input receives (`same_as` given).
    pub fn is_pass_through(&self) -> bool {
        !self.same_as.is_empty()
    }

    /// The inputs whose type it passes on, in order.
    pub fn follows_types(&self) -> Vec<&str> {
        self.same_as.iter().map(AsRef::as_ref).collect()
    }

    /// The input whose element count it has: `count_of`, else the first of `same_as`.
    pub fn count_follows(&self) -> Option<&str> {
        self.count_of
            .as_deref()
            .or_else(|| self.same_as.first().map(AsRef::as_ref))
    }

    /// Columns per element known before the graph runs: declared, or the type's.
    pub fn known_components(&self) -> Option<usize> {
        self.components
            .or_else(|| self.primary_type().and_then(|t| t.components))
    }

    /// The type it carries given what feeds the inputs it follows: the first one it keeps, or
    /// with [`OutputPortSpec::joins`] the one made of all it keeps. An input fed by an unknown
    /// type ends the search: with `joins`, the carried type is then the produced one.
    pub fn carried_type(
        &self,
        feeds: &BTreeMap<String, Option<&'static PayloadType>>,
    ) -> Option<&'static PayloadType> {
        let mut joined: Option<&'static PayloadType> = None;
        for name in &self.same_as {
            let Some(fed) = feeds.get(name.as_ref()) else {
                continue;
            };
            let Some(fed) = *fed else {
                joined = None;
                break;
            };
            match &self.keeps {
                Some(Keeps::OneOf(types)) => {
                    if !types.iter().any(|t| std::ptr::eq(*t, fed)) {
                        continue;
                    }
                }
                Some(Keeps::Family(family)) => {
                    if let Some(family) = family.resolve() {
                        if !(fed.is_a(family) && !std::ptr::eq(fed, family)) {
                            continue;
                        }
                    }
                }
                None => {}
            }
            if self.components.is_some() && fed.components != self.components {
                continue;
            }
            let Some(joins) = &self.joins else {
                return Some(fed);
            };
            joined = Some(joined.map_or(fed, |so_far| (joins.0)(so_far, fed)));
        }
        joined.or_else(|| self.primary_type())
    }
}

/// Whether a type is a matrix type (a port of it carries elements).
pub(crate) fn is_matrix(ty: &'static PayloadType) -> bool {
    ty.is_a(&MATRIX)
}

/// Whether a payload type names a colour model (Python's class attribute `model_name`).
pub(crate) fn has_model(ty: &'static PayloadType) -> bool {
    ty.model.is_some()
}

#[cfg(test)]
mod tests {
    //! `TestCarriedType` of `tests/graph/test_ports.py`, by name.

    use super::*;
    use rasl_signal::{register_payload_type, PayloadKind};

    static COLOR: PayloadType = PayloadType::plain(
        "ColorPayload",
        "color",
        Some(&MATRIX),
        Some(3),
        PayloadKind::Matrix,
    );
    static RGB: PayloadType = PayloadType {
        model: Some("srgb"),
        ..PayloadType::plain(
            "RgbColorPayload",
            "color",
            Some(&COLOR),
            Some(3),
            PayloadKind::Matrix,
        )
    };
    static HSL: PayloadType = PayloadType {
        model: Some("hsl"),
        ..PayloadType::plain(
            "HslColorPayload",
            "color",
            Some(&COLOR),
            Some(3),
            PayloadKind::Matrix,
        )
    };
    static RGBW: PayloadType = PayloadType {
        model: Some("rgbw"),
        ..PayloadType::plain(
            "RgbwColorPayload",
            "color",
            Some(&COLOR),
            Some(4),
            PayloadKind::Matrix,
        )
    };
    register_payload_type!(COLOR, "color");
    register_payload_type!(RGB, "color:srgb");
    register_payload_type!(HSL, "color:hsl");
    register_payload_type!(RGBW, "color:rgbw");

    fn keep_colors() -> OutputPortSpec {
        let mut spec = OutputPortSpec::new(&MATRIX).same_as(&["a", "b"]);
        spec.keeps = Some(Keeps::Family("color".into()));
        spec
    }

    fn feeds(
        pairs: &[(&str, Option<&'static PayloadType>)],
    ) -> BTreeMap<String, Option<&'static PayloadType>> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    fn is(found: Option<&'static PayloadType>, ty: &'static PayloadType) -> bool {
        found.is_some_and(|f| std::ptr::eq(f, ty))
    }

    #[test]
    fn test_follows_types_and_the_count_follow_the_first_name() {
        assert!(OutputPortSpec::new(&MATRIX).follows_types().is_empty());
        assert_eq!(
            OutputPortSpec::new(&MATRIX).same_as(&["x"]).follows_types(),
            ["x"]
        );
        let spec = OutputPortSpec::new(&MATRIX).same_as(&["a", "b"]);
        assert_eq!(spec.follows_types(), ["a", "b"]);
        assert_eq!(spec.count_follows(), Some("a"));
        let counted = OutputPortSpec::new(&MATRIX)
            .same_as(&["a"])
            .count(crate::CountSpec::Fixed(3));
        assert_eq!(counted.count_follows(), Some("a"));
    }

    #[test]
    fn test_one_name_without_keeps_gives_the_fed_type_as_today() {
        let spec = OutputPortSpec::new(&MATRIX).same_as(&["x"]);
        assert!(is(spec.carried_type(&feeds(&[("x", Some(&RGB))])), &RGB));
        assert!(is(spec.carried_type(&feeds(&[])), &MATRIX));
        assert!(is(spec.carried_type(&feeds(&[("x", None)])), &MATRIX));
    }

    #[test]
    fn test_the_first_input_a_model_type_feeds_sets_the_type() {
        let spec = keep_colors();
        assert!(is(
            spec.carried_type(&feeds(&[("a", Some(&RGB)), ("b", Some(&HSL))])),
            &RGB
        ));
        assert!(is(spec.carried_type(&feeds(&[("b", Some(&HSL))])), &HSL));
    }

    #[test]
    fn test_a_plain_or_generic_feed_is_passed_over_and_an_unknown_one_ends_the_search() {
        let spec = keep_colors();
        assert!(is(
            spec.carried_type(&feeds(&[("a", Some(&MATRIX)), ("b", Some(&HSL))])),
            &HSL
        ));
        assert!(is(
            spec.carried_type(&feeds(&[("a", Some(&COLOR)), ("b", Some(&HSL))])),
            &HSL
        ));
        assert!(is(
            spec.carried_type(&feeds(&[("a", None), ("b", Some(&HSL))])),
            &MATRIX
        ));
        assert!(is(
            spec.carried_type(&feeds(&[("a", Some(&MATRIX))])),
            &MATRIX
        ));
    }

    #[test]
    fn test_components_must_match_the_carried_class() {
        let mut spec = OutputPortSpec::new(&MATRIX).same_as(&["x"]).components(3);
        spec.keeps = Some(Keeps::Family("color".into()));
        assert!(is(spec.carried_type(&feeds(&[("x", Some(&RGB))])), &RGB));
        assert!(is(
            spec.carried_type(&feeds(&[("x", Some(&RGBW))])),
            &MATRIX
        ));
    }

    #[test]
    fn test_a_joining_output_makes_one_type_of_every_input_it_keeps() {
        fn wider(a: &'static PayloadType, b: &'static PayloadType) -> &'static PayloadType {
            if b.components > a.components {
                b
            } else {
                a
            }
        }
        let spec = keep_colors().joins(wider);
        for (a, b, want) in [
            (&RGB, &RGBW, &RGBW),
            (&RGBW, &RGB, &RGBW),
            (&RGB, &HSL, &RGB),
            (&MATRIX, &HSL, &HSL), // not one it keeps
        ] {
            assert!(is(
                spec.carried_type(&feeds(&[("a", Some(a)), ("b", Some(b))])),
                want
            ));
        }
        assert!(is(spec.carried_type(&feeds(&[("b", Some(&HSL))])), &HSL));
        // A type that is not known may be the wider one
        assert!(is(
            spec.carried_type(&feeds(&[("a", Some(&RGB)), ("b", None)])),
            &MATRIX
        ));
    }

    #[test]
    fn test_an_unregistered_produced_type_with_nothing_fed_gives_none() {
        let spec = OutputPortSpec::new("no-such-type").same_as(&["x"]);
        assert!(spec.carried_type(&feeds(&[])).is_none());
    }

    #[test]
    fn a_type_has_a_model_when_it_names_one() {
        assert!(has_model(&RGB) && has_model(&HSL));
        assert!(!has_model(&COLOR) && !has_model(&MATRIX));
    }
}
