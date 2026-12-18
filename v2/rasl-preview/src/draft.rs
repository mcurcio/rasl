//! The draft source: the config a preview runs, as saved or with an unsaved edit batch
//! applied in memory (through `rasl_config::edit`). Writes nothing; names no knobly type.

use std::path::PathBuf;

use rasl_config::edit::{ConfigEditor, Edit, EditError};
use rasl_config::{ConfigError, FilesVersion, Load, ReadError, Rendered};

/// A config to preview, and the files version it came from.
#[derive(Debug, Clone)]
pub struct Draft {
    /// The saved files' version.
    pub version: FilesVersion,
    /// The config.
    pub tree: Rendered,
}

/// Where a preview's config comes from: the port unit 5's editing plugs in behind.
pub trait DraftSource: Send + Sync + 'static {
    /// The config as saved now, if its files version is still `base`. Blocking file I/O;
    /// called on the preview worker's thread.
    ///
    /// # Errors
    /// [`DraftError::Conflict`] when the saved files' version is not `base`;
    /// [`DraftError::Unreadable`]; [`DraftError::Config`] when they load with a problem.
    fn saved(&self, base: &str) -> Result<Draft, DraftError>;

    /// The config the running graph's `edits` would make of the files at `base`, in memory;
    /// the draft's version is `base` (the files are untouched). An empty batch gives the
    /// same tree as [`Self::saved`]. Blocking file I/O; called on the preview worker's
    /// thread.
    ///
    /// # Errors
    /// As [`Self::saved`], and [`DraftError::Refused`] when an edit cannot be made.
    fn edited(&self, base: &str, edits: &[Edit]) -> Result<Draft, DraftError>;
}

/// Why there is no draft.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DraftError {
    /// The files changed since the client looked: reload, then ask again.
    #[error("the config files changed since this page loaded them (now {now})")]
    Conflict {
        /// Their version now.
        now: FilesVersion,
    },
    /// The root file could not be read.
    #[error(transparent)]
    Unreadable(#[from] ReadError),
    /// The files load with a problem, placed where it is written.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// An edit of the batch cannot be made (an unknown node, a locked line, bad text).
    #[error("Edit {}: {message}", .index + 1)]
    Refused {
        /// Position of the edit in its batch.
        index: usize,
        /// Why.
        message: String,
    },
}

/// The saved files of the config at `root`, through `rasl_config::load_files`.
#[derive(Debug, Clone)]
pub struct SavedFiles {
    /// The root file.
    pub root: PathBuf,
}

impl DraftSource for SavedFiles {
    fn saved(&self, base: &str) -> Result<Draft, DraftError> {
        match rasl_config::load_files(&self.root) {
            Load::Unreadable { error, .. } => Err(DraftError::Unreadable(error)),
            Load::Loaded { version, .. } if version.as_str() != base => {
                Err(DraftError::Conflict { now: version })
            }
            Load::Loaded { version, tree, .. } => Ok(Draft {
                version,
                tree: tree?,
            }),
        }
    }

    fn edited(&self, base: &str, edits: &[Edit]) -> Result<Draft, DraftError> {
        let editor = ConfigEditor::new(&self.root);
        match editor.edited(edits, base) {
            Ok((version, tree)) => Ok(Draft {
                version,
                tree: tree?,
            }),
            Err(EditError::Refused { index, message }) => {
                Err(DraftError::Refused { index, message })
            }
            Err(EditError::Read(error)) => Err(DraftError::Unreadable(error)),
            // The files are no longer at `base`: their version now, as `saved` says it
            Err(EditError::Conflict(_)) => match self.saved(base) {
                Err(error) => Err(error),
                // Back at `base` since: the client may ask again
                Ok(draft) => Err(DraftError::Conflict { now: draft.version }),
            },
            Err(EditError::Save(_)) => unreachable!("an edited draft saves nothing"),
        }
    }
}
