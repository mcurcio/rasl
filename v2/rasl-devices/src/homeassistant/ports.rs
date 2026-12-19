//! The ports Home Assistant nodes share: names written in a block that each become a port
//! (a light's effects, a select's options, an event's types), and the 1-element payloads
//! their outputs carry.

use ndarray::Array2;
use rasl_graph::ports::names::is_port_name;
use rasl_graph::{CountSpec, InputPortSpec, NodeConfigError, OutputPortSpec, PortSpecs};
use rasl_signal::{MatrixPayload, Payload, Tags, BOOL, MATRIX};

use crate::common::value_error;

/// Check names a node turns into ports, given in `setting` and called `noun` in messages
/// (`effect`, `option`): each is a port name (a letter or `_`, then letters, digits and
/// `_`), none is one of `reserved` (the node's other ports), none is named twice, and, when
/// `required`, there is at least one.
///
/// # Errors
/// [`NodeConfigError`] on `setting`, naming the first name refused.
pub fn check_port_names(
    setting: &str,
    noun: &str,
    names: &[String],
    reserved: &[&str],
    required: bool,
) -> Result<(), NodeConfigError> {
    if required && names.is_empty() {
        return Err(value_error(
            setting,
            format!("name at least one {noun}: {setting} {{ a; b; }}"),
        ));
    }
    for (i, name) in names.iter().enumerate() {
        if !is_port_name(name) {
            return Err(value_error(
                setting,
                format!(
                    "{noun} '{name}' is not a port name (a letter or _, then letters, digits and _)"
                ),
            ));
        }
        if reserved.contains(&name.as_str()) {
            return Err(value_error(
                setting,
                format!("{noun} '{name}' is taken by a port; name it otherwise"),
            ));
        }
        if names[..i].contains(name) {
            return Err(value_error(
                setting,
                format!("{noun} '{name}' is named twice"),
            ));
        }
    }
    Ok(())
}

/// A pushed bool output of 1 element.
pub fn flag_output(description: impl Into<std::borrow::Cow<'static, str>>) -> OutputPortSpec {
    OutputPortSpec::new(&BOOL)
        .count(CountSpec::Fixed(1))
        .pushed()
        .describe(description)
}

/// A pushed matrix output of 1 element, 1 column.
pub fn level_output(description: impl Into<std::borrow::Cow<'static, str>>) -> OutputPortSpec {
    OutputPortSpec::new(&MATRIX)
        .count(CountSpec::Fixed(1))
        .components(1)
        .pushed()
        .describe(description)
}

/// One pushed bool output per name, described `Whether '<name>' is selected`, after the outputs
/// already in `outputs`.
pub fn push_selection_outputs(outputs: &mut PortSpecs<OutputPortSpec>, names: &[String]) {
    for name in names {
        outputs.push(
            name.clone(),
            flag_output(format!("Whether '{name}' is selected")),
        );
    }
}

/// A bool input of 1 element (a matrix counts as true when any value is not 0).
pub fn flag_input(description: impl Into<std::borrow::Cow<'static, str>>) -> InputPortSpec {
    InputPortSpec::new(&BOOL)
        .count(CountSpec::Fixed(1))
        .describe(description)
}

/// A bool of 1 element.
pub fn flag(value: bool) -> Payload {
    MatrixPayload::of_type(
        &BOOL,
        Array2::from_elem((1, 1), if value { 1.0 } else { 0.0 }),
        Tags::default(),
    )
    .expect("a bool is a matrix")
    .into()
}

/// A plain matrix of 1 element.
pub fn level(value: f32) -> Payload {
    MatrixPayload::new(Array2::from_elem((1, 1), value)).into()
}

/// One bool per name, true for `selected` (none when it is `None`), in the order of
/// `names`: the selection outputs' payloads.
pub fn selection_flags<'a>(
    names: &'a [String],
    selected: Option<&'a str>,
) -> impl Iterator<Item = Payload> + 'a {
    names
        .iter()
        .map(move |name| flag(selected == Some(name.as_str())))
}

/// Whether a bool input's matrix is true: any value is not 0.
pub fn is_true(data: &Array2<f32>) -> bool {
    data.iter().any(|&v| v != 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn test_port_names_are_checked_once_for_every_node_that_names_ports() {
        let ok = check_port_names("options", "option", &names(&["a", "_b2"]), &["index"], true);
        assert!(ok.is_ok());
        for (list, required, part) in [
            (names(&[]), true, "at least one option"),
            (names(&["1st"]), false, "not a port name"),
            (names(&["a-b"]), false, "not a port name"),
            (names(&["index"]), false, "taken by a port"),
            (names(&["a", "a"]), false, "named twice"),
        ] {
            let e = check_port_names("options", "option", &list, &["index"], required).unwrap_err();
            assert_eq!(e.field.as_deref(), Some("options"));
            assert!(e.message.contains(part), "{list:?}: {e}");
        }
        assert!(check_port_names("effects", "effect", &[], &[], false).is_ok());
    }

    #[test]
    fn test_selection_flags_mark_the_one_selected() {
        let list = names(&["movie", "ambient"]);
        let values: Vec<f32> = selection_flags(&list, Some("ambient"))
            .map(|p| p.as_matrix().unwrap().data()[[0, 0]])
            .collect();
        assert_eq!(values, [0.0, 1.0]);
        assert!(selection_flags(&list, None).all(|p| p.as_matrix().unwrap().data()[[0, 0]] == 0.0));
    }
}
