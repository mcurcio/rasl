//! Frames: the included files the graph editor draws as boxes around their nodes. A port of
//! Python's `rasl.config.frames`.
//!
//! A file is a frame when it, or a file it includes, holds nodes of the running graph; the
//! root file is not one. A node's frame is the innermost file on the `@include` steps that
//! read its line ([`crate::document::include_chain`]). A frame's id is that chain of files.
//! Pure: chains in, frames out.

use std::path::Path;

/// What joins the files of a frame's include chain in its id.
pub const FRAME_ID_SEPARATOR: &str = "|";

/// One included file that holds nodes, as a box in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The chain of included files' paths that reaches it, outermost first, joined by
    /// [`FRAME_ID_SEPARATOR`].
    pub id: String,
    /// The file's name (`kitchen.conf`).
    pub label: String,
    /// The file's resolved path.
    pub path: String,
    /// The id of the frame it sits in, or `None` when the root file includes it.
    pub parent: Option<String>,
}

/// The id of the frame an include chain ends in, or `None` for an empty chain (the root file).
pub fn frame_id<S: AsRef<str>>(chain: &[S]) -> Option<String> {
    if chain.is_empty() {
        None
    } else {
        Some(
            chain
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>()
                .join(FRAME_ID_SEPARATOR),
        )
    }
}

/// One frame per distinct prefix of `chains` (the nodes' include chains), each after its
/// parent, in first-seen order. A file that includes a file with nodes is a frame even with
/// no nodes of its own.
pub fn frames_of<S: AsRef<str>>(chains: &[Vec<S>]) -> Vec<Frame> {
    let mut frames: Vec<Frame> = Vec::new();
    for chain in chains {
        for depth in 1..=chain.len() {
            let prefix = &chain[..depth];
            let key = frame_id(prefix).expect("depth >= 1");
            if frames.iter().any(|f| f.id == key) {
                continue;
            }
            let path = prefix[depth - 1].as_ref();
            frames.push(Frame {
                id: key,
                label: Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string()),
                path: path.to_string(),
                parent: frame_id(&prefix[..depth - 1]),
            });
        }
    }
    frames
}
