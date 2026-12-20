//! The shipped example configs load, read and expand.

mod common;

use rasl_config::expand::expand;
use rasl_config::load_document;
use rasl_config::structure::read_graph_lines;

#[test]
fn the_shipped_configs_read_and_expand() {
    for name in ["family_room.conf", "hyperhdr.conf", "virtual.conf"] {
        let path = format!("{}/../../examples/{name}", env!("CARGO_MANIFEST_DIR"));
        let tree = load_document(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let lines = read_graph_lines(&tree).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expansion = expand(&lines).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!expansion.nodes.is_empty(), "{name}");
    }
}
