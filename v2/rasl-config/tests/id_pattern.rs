//! Ported from Python's `tests/config/test_id_pattern.py`: the node-name pattern and the
//! path separator are kept equal to the web editor's copies (`js/packages/web/src/model.ts`).

use rasl_config::structure::{ID_PATTERN, PATH_SEPARATOR, WRITTEN_ID};
use regex::Regex;

fn model_ts() -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../js/packages/web/src/model.ts"
    );
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn test_the_web_editors_node_name_pattern_is_the_config_languages() {
    let text = model_ts();
    let re = Regex::new(r"(?m)^const REF = /\^\((?P<node>[^()]+)\)").unwrap();
    let found = re
        .captures(&text)
        .expect("no `const REF = /^(<node name>)...` in model.ts");
    assert_eq!(&found["node"], ID_PATTERN);
    assert!(text.contains(&format!("\\.({ID_PATTERN})")));
}

#[test]
fn test_the_web_editors_path_separator_is_the_config_languages() {
    let text = model_ts();
    let re =
        Regex::new(r#"(?m)^(?:export )?const PATH_SEPARATOR = "(?P<separator>[^"]+)";"#).unwrap();
    let found = re
        .captures(&text)
        .expect("no `const PATH_SEPARATOR` in model.ts");
    assert_eq!(&found["separator"], PATH_SEPARATOR);
}

#[test]
fn test_a_written_id_never_holds_the_path_separator() {
    assert!(WRITTEN_ID.is_match("left_1"));
    assert!(!WRITTEN_ID.is_match(&format!("left{PATH_SEPARATOR}smooth")));
    assert!(!WRITTEN_ID.is_match("left\n"));
}
