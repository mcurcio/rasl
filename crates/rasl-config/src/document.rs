//! Reading a rendered config's directives and values the way rasl does. The helper half of
//! Python's `rasl.config.document`: `arg_text`, `arg_texts`, `scalar`, `print_directive`,
//! `line_of`, `children`, `use_origin` and `include_chain`.

use crate::tree::{Directive, Step, StepKind, Value, ValueKind};
use crate::ConfigValue;

/// How an `@include` names a graph file shipped with rasl: `@include "rasl:palette";`.
pub const SHIPPED_PREFIX: &str = "rasl:";

/// The line a directive is written on (1-based).
pub fn line_of(directive: &Directive<'_>) -> usize {
    directive
        .origin()
        .place
        .span()
        .map_or(0, |span| span.start.line + 1)
}

/// The directives in a directive's block (none without a block), all or by name.
pub fn children<'t>(directive: &Directive<'t>, name: Option<&str>) -> Vec<Directive<'t>> {
    match directive.block() {
        None => Vec::new(),
        Some(block) => block
            .iter()
            .filter(|d| name.is_none_or(|n| d.name() == n))
            .collect(),
    }
}

/// A value as the string rasl's own parsers take.
///
/// A word is its text; a string is its decoded text; a slice or an index is a port
/// reference in rasl's notation (`leds[0:3]`, `leds[0:]`, `leds[3]`; the config file writes
/// `leds[0~3]`); a list is its canonical text (`[[1, 0, 0], [0.5, 0, 0]]`).
pub fn arg_text(value: &Value) -> String {
    match &value.kind {
        ValueKind::String(decoded) => decoded.clone(),
        ValueKind::Slice { name, start, end } => format!(
            "{name}[{}:{}]",
            start.map(|s| s.to_string()).unwrap_or_default(),
            end.map(|e| e.to_string()).unwrap_or_default()
        ),
        ValueKind::Index { name, index } => format!("{name}[{index}]"),
        ValueKind::Word | ValueKind::List(_) => value.text.clone(),
    }
}

/// A directive's values, each as [`arg_text`] gives it.
pub fn arg_texts(directive: &Directive<'_>) -> Vec<String> {
    directive.values().iter().map(arg_text).collect()
}

/// Whether `text` is spelled as Python's `int(text)` reads it: an optional sign, then digits
/// with single `_` between them.
fn is_python_int(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    !(digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_'))
}

/// Python's `float(text)` for a word: Rust's own float grammar (which already takes `inf`,
/// `infinity` and `nan` in any case), plus `_` between digits.
fn python_float(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let before = i.checked_sub(1).map(|j| bytes[j]);
            let after = bytes.get(i + 1);
            if !before.is_some_and(|c| c.is_ascii_digit()) || !after.is_some_and(u8::is_ascii_digit)
            {
                return None;
            }
        }
    }
    text.replace('_', "").parse().ok()
}

/// A bare word as a boolean or a number when it is spelled as one, else the word.
///
/// Differs from Python only where JSON cannot follow: an integer outside `i64` and `u64`
/// stays a word (so a numeric setting refuses it, where Python would take an arbitrary-size
/// int), and `inf` and `nan` stay words (a [`ConfigValue`] holds no non-finite number).
fn coerce_word(word: &str) -> ConfigValue {
    match word.to_lowercase().as_str() {
        "true" | "on" | "yes" => return ConfigValue::Bool(true),
        "false" | "off" | "no" => return ConfigValue::Bool(false),
        _ => {}
    }
    if is_python_int(word) {
        let digits = word.replace('_', "");
        if let Ok(int) = digits.parse::<i64>() {
            return ConfigValue::from(int);
        }
        if let Ok(int) = digits.trim_start_matches('+').parse::<u64>() {
            return ConfigValue::from(int);
        }
        // Never a float: a seed of 2^64 must not round silently
        return ConfigValue::String(word.to_string());
    }
    if let Some(float) = python_float(word) {
        if let Some(number) = serde_json::Number::from_f64(float) {
            return ConfigValue::Number(number);
        }
    }
    ConfigValue::String(word.to_string())
}

/// A value as the setting a node's config reads (Python's `scalar`).
///
/// A bare word becomes a bool (`true`/`on`/`yes`, `false`/`off`/`no`), an int or a float
/// when it is spelled as one, else stays a string. A quoted string is always a string. A
/// list becomes a list of its items, read the same way. A slice or an index is the string
/// [`arg_text`] gives.
pub fn scalar(value: &Value) -> ConfigValue {
    match &value.kind {
        ValueKind::Word => coerce_word(&value.text),
        ValueKind::List(items) => ConfigValue::Array(items.iter().map(scalar).collect()),
        _ => ConfigValue::String(arg_text(value)),
    }
}

/// A rendered directive written out as config text (values in canonical form): the one
/// printer of rendered lines (a reload compares nodes by what it prints).
pub fn print_directive(directive: &Directive<'_>, indent: &str) -> String {
    let mut head = directive.name().to_string();
    for value in directive.values() {
        head.push(' ');
        head.push_str(&value.text);
    }
    match directive.block() {
        None => format!("{indent}{head};"),
        Some(block) if block.is_empty() => format!("{indent}{head} {{}}"),
        Some(block) => {
            let inner_indent = format!("{indent}    ");
            let inner: Vec<String> = block
                .iter()
                .map(|child| print_directive(&child, &inner_indent))
                .collect();
            format!("{indent}{head} {{\n{}\n{indent}}}", inner.join("\n"))
        }
    }
}

/// The written `@use` line that made a line (Python's `UseOrigin`). Two lines made by one
/// `@use` line have equal values.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UseOrigin {
    /// The snippet's name, as the `@use` line names it.
    pub snippet: String,
    /// The resolved path of the file the `@use` line is written in.
    pub path: String,
    /// Where the `@use` line starts in that file (characters from its start).
    pub offset: usize,
}

/// The outermost `@use` step of `via` (a directive's or a value's origin steps, innermost
/// first), or `None` when no `@use` made the line.
pub fn use_origin(via: &[Step]) -> Option<UseOrigin> {
    let step = via.iter().rev().find(|step| step.kind == StepKind::Use)?;
    Some(UseOrigin {
        snippet: step.name.clone(),
        path: step.place.path().unwrap_or_default().to_string(),
        offset: step.place.span().map_or(0, |span| span.start.offset),
    })
}

fn is_include(step: &Step) -> bool {
    step.kind == StepKind::Extension && step.name == "include"
}

/// The resolved paths of the files the `@include` steps to `directive` entered, outermost
/// first; empty for a line the root file reads itself.
///
/// Each step is placed where it is written: the file an `@include` step entered is where the
/// next inner step is written, or the directive's own file for the innermost step.
pub fn include_chain(directive: &Directive<'_>) -> Vec<String> {
    let origin = directive.origin();
    let via = &origin.via;
    let mut entered: Vec<String> = via
        .iter()
        .enumerate()
        .filter(|(_, step)| is_include(step))
        .map(|(index, _)| {
            let place = if index > 0 {
                &via[index - 1].place
            } else {
                &origin.place
            };
            place.path().unwrap_or_default().to_string()
        })
        .collect();
    entered.reverse();
    entered
}
