//! What a port takes or makes. A port of `graph/ports/spec.py`.
//!
//! Field meanings follow Python's `InputPortSpec` and `OutputPortSpec` docstrings, which
//! remain the reference for the rules (`device_model`, `same_as`, `keeps`, `count_of`).

use std::borrow::Cow;

use rasl_signal::{get_payload_type, PayloadType};

/// A payload type a port names: a type, or a registered name resolved when the graph is
/// built (a name nothing registers is refused at connect).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRef {
    /// A type.
    Type(&'static PayloadType),
    /// A registered name (`matrix`, `color:rgb`).
    Name(Cow<'static, str>),
}

impl TypeRef {
    /// The type, if it is one or its name is registered.
    pub fn resolve(&self) -> Option<&'static PayloadType> {
        match self {
            TypeRef::Type(ty) => Some(ty),
            TypeRef::Name(name) => get_payload_type(name),
        }
    }

    /// The domain name Python's `accepted_types` reports: a type's domain, or the name as written.
    pub fn domain_name(&self) -> &str {
        match self {
            TypeRef::Type(ty) => ty.domain,
            TypeRef::Name(name) => name,
        }
    }
}

impl From<&'static PayloadType> for TypeRef {
    fn from(ty: &'static PayloadType) -> Self {
        TypeRef::Type(ty)
    }
}

impl From<&'static str> for TypeRef {
    fn from(name: &'static str) -> Self {
        TypeRef::Name(Cow::Borrowed(name))
    }
}

/// How many elements a port has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CountSpec {
    /// Any number (Python `None` or `(0,)`).
    #[default]
    Any,
    /// Exactly this many (Python `512`).
    Fixed(usize),
    /// At least `min`, at most `max` if given (Python `(min,)` or `(min, max)`).
    Range {
        /// Fewest elements.
        min: usize,
        /// Most elements, or `None` for no bound.
        max: Option<usize>,
    },
}

impl CountSpec {
    /// A checked range.
    ///
    /// # Errors
    /// Python's message if `max < min`.
    pub fn range(min: usize, max: Option<usize>) -> Result<Self, String> {
        if let Some(max) = max {
            if max < min {
                return Err(format!("Maximum count ({max}) must be >= minimum ({min})"));
            }
        }
        Ok(CountSpec::Range { min, max })
    }

    /// Whether the count is not fixed.
    pub fn is_variable(&self) -> bool {
        !matches!(self, CountSpec::Fixed(_))
    }

    /// The fixed count, if any.
    pub fn fixed_count(&self) -> Option<usize> {
        match self {
            CountSpec::Fixed(n) => Some(*n),
            _ => None,
        }
    }

    /// The fewest elements: the fixed count, the minimum, or 0.
    pub fn min_count(&self) -> usize {
        match self {
            CountSpec::Any => 0,
            CountSpec::Fixed(n) => *n,
            CountSpec::Range { min, .. } => *min,
        }
    }

    /// The most elements: the fixed count, the maximum, or `None`.
    pub fn max_count(&self) -> Option<usize> {
        match self {
            CountSpec::Any => None,
            CountSpec::Fixed(n) => Some(*n),
            CountSpec::Range { max, .. } => *max,
        }
    }

    /// Whether element `index` exists on such a port.
    pub fn validate_index(&self, index: usize) -> bool {
        self.max_count().is_none_or(|max| index < max)
    }

    /// Whether `[start, end)` fits such a port (an empty range always does).
    pub fn validate_range(&self, start: usize, end: usize) -> bool {
        if end < start {
            return false;
        }
        end == start || self.validate_index(end - 1)
    }
}

/// What an input port takes. See Python's `InputPortSpec` for each field's rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPortSpec {
    /// The payload types taken, with their descendants; empty takes any.
    pub accepts: Vec<TypeRef>,
    /// How many elements.
    pub count: CountSpec,
    /// Human-readable description.
    pub description: Cow<'static, str>,
    /// Total values (rows x components) must be a multiple of this.
    pub values_multiple_of: Option<usize>,
    /// Always reads its source's frame from the previous tick (a back edge).
    pub feedback: bool,
    /// Columns per element, when the types do not fix them.
    pub components: Option<usize>,
    /// For a sink's port, the color type of its device: colors convert to it on input.
    pub device_model: Option<&'static PayloadType>,
    /// Types refused although `accepts` takes them, with their descendants.
    pub refuses: Vec<&'static PayloadType>,
}

impl InputPortSpec {
    /// A port taking `accepts` (one type or name), any count, no other rule.
    pub fn new(accepts: impl Into<TypeRef>) -> Self {
        Self {
            accepts: vec![accepts.into()],
            count: CountSpec::Any,
            description: Cow::Borrowed(""),
            values_multiple_of: None,
            feedback: false,
            components: None,
            device_model: None,
            refuses: Vec::new(),
        }
    }

    /// Set the count.
    pub fn count(mut self, count: CountSpec) -> Self {
        self.count = count;
        self
    }

    /// Set the description.
    pub fn describe(mut self, text: impl Into<Cow<'static, str>>) -> Self {
        self.description = text.into();
        self
    }

    /// Set the columns per element.
    ///
    /// # Panics
    /// If `n` is 0 (a programming error, as in Python's `InputPortSpec`).
    pub fn components(mut self, n: usize) -> Self {
        assert!(n >= 1, "components must be at least 1, got {n}");
        self.components = Some(n);
        self
    }

    /// Require the total values (rows x components) to be a multiple of `n`.
    ///
    /// # Panics
    /// If `n` is 0.
    pub fn values_multiple_of(mut self, n: usize) -> Self {
        assert!(n >= 1, "values_multiple_of must be at least 1, got {n}");
        self.values_multiple_of = Some(n);
        self
    }

    /// Mark the port as a feedback port.
    pub fn feedback(mut self) -> Self {
        self.feedback = true;
        self
    }

    /// The registered types `accepts` names (unknown names skipped).
    pub fn resolve_payload_types(&self) -> Vec<&'static PayloadType> {
        self.accepts.iter().filter_map(TypeRef::resolve).collect()
    }

    /// Names in `accepts` that nothing registers.
    pub fn unknown_type_names(&self) -> Vec<&str> {
        self.accepts
            .iter()
            .filter_map(|t| match t {
                TypeRef::Name(name) if get_payload_type(name).is_none() => Some(name.as_ref()),
                _ => None,
            })
            .collect()
    }

    /// `components`, else the width every accepted type fixes, else `None`.
    pub fn known_components(&self) -> Option<usize> {
        if self.components.is_some() {
            return self.components;
        }
        let mut widths = self
            .resolve_payload_types()
            .into_iter()
            .map(|t| t.components);
        let first = widths.next()?;
        if widths.all(|w| w == first) {
            first
        } else {
            None
        }
    }

    fn refused(&self, ty: &'static PayloadType) -> bool {
        self.refuses.iter().any(|r| ty.is_a(r))
    }

    /// Whether the port takes `ty` as it is.
    pub fn accepts_payload_type(&self, ty: &'static PayloadType) -> bool {
        if self.refused(ty) {
            return false;
        }
        let types = self.resolve_payload_types();
        types.is_empty() || types.iter().any(|a| a.is_compatible_with(ty))
    }

    /// The type the port retypes `ty` as when it does not take it as it is: the one
    /// accepted type that coerces from it; `None` with none, two, or a refused type.
    pub fn coercion_target(&self, ty: &'static PayloadType) -> Option<&'static PayloadType> {
        if self.refused(ty) {
            return None;
        }
        let candidates: Vec<_> = self
            .resolve_payload_types()
            .into_iter()
            .filter(|a| a.coerces_from(ty))
            .collect();
        match candidates[..] {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The type a frame of `ty` arrives as.
    pub fn received_type(&self, ty: &'static PayloadType) -> &'static PayloadType {
        if self.accepts_payload_type(ty) {
            return ty;
        }
        self.coercion_target(ty)
            .map_or(ty, |target| target.coerced_type(ty))
    }
}

/// What an output port makes. See Python's `OutputPortSpec` for each field's rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPortSpec {
    /// The payload type made, unless `same_as` carries an input's type.
    pub produces: TypeRef,
    /// How many elements.
    pub count: CountSpec,
    /// Human-readable description.
    pub description: Cow<'static, str>,
    /// Input ports, in order of preference, whose type and width this output passes on.
    pub same_as: Vec<Cow<'static, str>>,
    /// Columns per element always made, when the type does not fix them.
    pub components: Option<usize>,
    /// Written from outside `pull`; published at the start of the next tick.
    pub pushed: bool,
    /// An input port whose element count this output has.
    pub count_of: Option<Cow<'static, str>>,
    /// With `same_as`, the family a carried type must belong to (a strict descendant of
    /// one type) or the types it must be one of.
    pub keeps: Option<Keeps>,
    /// With `same_as`, how the types of several inputs make the one carried; without it, the
    /// first input's is.
    pub joins: Option<Joins>,
}

/// The one payload type that carries what two inputs bring: given the type so far and the
/// next input's, in `same_as` order. The node that sets it makes its output by the same rule.
#[derive(Clone, Copy)]
pub struct Joins(
    /// The rule.
    pub fn(&'static PayloadType, &'static PayloadType) -> &'static PayloadType,
);

impl PartialEq for Joins {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.0, other.0)
    }
}

impl Eq for Joins {}

impl std::fmt::Debug for Joins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Joins(..)")
    }
}

/// What a carried type must be for `same_as` to pass it on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keeps {
    /// A strict descendant of this type.
    Family(TypeRef),
    /// One of these types.
    OneOf(Vec<&'static PayloadType>),
}

impl OutputPortSpec {
    /// Whether a frame of `ty` may be committed on this output (Python's
    /// `OutputPortSpec.accepts_payload_type`): every type when the produced type is not
    /// registered, else the types the produced one is compatible with.
    pub fn accepts_payload_type(&self, ty: &'static PayloadType) -> bool {
        self.produces
            .resolve()
            .is_none_or(|produced| produced.is_compatible_with(ty))
    }

    /// An output making `produces`, any count, no other rule.
    pub fn new(produces: impl Into<TypeRef>) -> Self {
        Self {
            produces: produces.into(),
            count: CountSpec::Any,
            description: Cow::Borrowed(""),
            same_as: Vec::new(),
            components: None,
            pushed: false,
            count_of: None,
            keeps: None,
            joins: None,
        }
    }

    /// Set the count.
    ///
    /// # Panics
    /// If `count_of` is set and `count` is fixed (see [`OutputPortSpec::count_of`]).
    pub fn count(mut self, count: CountSpec) -> Self {
        self.count = count;
        self.check_count_of();
        self
    }

    /// Set the description.
    pub fn describe(mut self, text: impl Into<Cow<'static, str>>) -> Self {
        self.description = text.into();
        self
    }

    /// Pass on the type and width received at these inputs.
    ///
    /// # Panics
    /// If `inputs` is empty or names an input twice, or `count_of` is set (a programming
    /// error, as in Python's `OutputPortSpec`).
    pub fn same_as(mut self, inputs: &[&'static str]) -> Self {
        let unique: std::collections::BTreeSet<_> = inputs.iter().collect();
        assert!(
            !inputs.is_empty() && unique.len() == inputs.len(),
            "OutputPortSpec.same_as must name each input once, got {inputs:?}"
        );
        self.same_as = inputs.iter().map(|s| Cow::Borrowed(*s)).collect();
        self.check_count_of();
        self
    }

    /// With [`OutputPortSpec::same_as`] (set first), the family or types a carried type must
    /// be for the output to pass it on.
    ///
    /// # Panics
    /// If `same_as` is not set yet.
    pub fn keeps(mut self, keeps: Keeps) -> Self {
        assert!(
            !self.same_as.is_empty(),
            "OutputPortSpec.keeps needs same_as"
        );
        self.keeps = Some(keeps);
        self
    }

    /// With [`OutputPortSpec::same_as`] (set first), the rule that makes the one carried type
    /// of every input's, in place of taking the first input's.
    ///
    /// # Panics
    /// If `same_as` is not set yet.
    pub fn joins(
        mut self,
        rule: fn(&'static PayloadType, &'static PayloadType) -> &'static PayloadType,
    ) -> Self {
        assert!(
            !self.same_as.is_empty(),
            "OutputPortSpec.joins needs same_as"
        );
        self.joins = Some(Joins(rule));
        self
    }

    /// Set the columns per element.
    ///
    /// # Panics
    /// If `n` is 0.
    pub fn components(mut self, n: usize) -> Self {
        assert!(n >= 1, "components must be at least 1, got {n}");
        self.components = Some(n);
        self
    }

    /// Take the element count of an input.
    ///
    /// # Panics
    /// If `same_as` (which implies it) or a count other than [`CountSpec::Any`] is set.
    pub fn count_of(mut self, input: &'static str) -> Self {
        self.count_of = Some(Cow::Borrowed(input));
        self.check_count_of();
        self
    }

    fn check_count_of(&self) {
        if let Some(count_of) = &self.count_of {
            assert!(
                self.same_as.is_empty() && self.count == CountSpec::Any,
                "OutputPortSpec.count_of is never given with same_as (which implies it) or a fixed count \
                 (count_of={count_of:?}, same_as={:?}, count={:?})",
                self.same_as,
                self.count
            );
        }
    }

    /// Mark as pushed.
    pub fn pushed(mut self) -> Self {
        self.pushed = true;
        self
    }
}
