//! The config as written, for the editor: knobly's document graph loaded for editing, its
//! render with each line's written statement, the lock rule, and saving. With [`crate::load`]
//! and the watch adapter, the only modules of rasl that name knobly (Python keeps the same in
//! `rasl.config.document` and `rasl.config.locks`); the editor's modules ([`crate::view`],
//! [`crate::edit`]) reach knobly's written handles and its error only through the names this
//! module gives.
//!
//! A line in a graph file shipped with rasl is locked: rasl never writes those files. A line
//! read more than once (a file included twice) or written in a `@snippet` is locked: an edit
//! to it would change every place that reads it ([`statement_lock`]).

use std::path::{Path, PathBuf};

pub(crate) use knobly::written::{
    text as config_text, Resolution, Resolved, Statement, StatementView, Variable, VariableView,
    WrittenValue,
};
pub(crate) use knobly::{Error as WrittenError, StatementKind, ValueKind as WrittenKind};

use knobly::written::DocumentGraph;

use crate::error::ConfigError;
use crate::load::{files_processor, is_shipped, render_with_handles, shipped_spec};
use crate::tree::{Directive, Rendered};
use crate::{FilesVersion, ReadError};

/// One file an edit batch changes: its resolved path, its text now and with the batch applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The file's resolved path.
    pub path: String,
    /// Its text as loaded.
    pub before: String,
    /// Its text with the batch applied.
    pub after: String,
}

impl FileChange {
    /// The change as a unified diff, three lines of context (Python's `difflib.unified_diff`).
    pub fn diff(&self) -> String {
        crate::diff::unified_diff(&self.before, &self.after, &self.path)
    }
}

/// Why a save wrote nothing, or not everything.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveRefused {
    /// A file changed on disk since it was loaded: nothing was written.
    #[error("Changed on disk while saving: {}", .0.join(", "))]
    LostUpdate(Vec<String>),
    /// An edited file is a graph file shipped with rasl, which is never written.
    #[error("{0} is a graph file shipped with rasl; it is never written")]
    Shipped(String),
    /// Writing failed.
    #[error("Saving {} failed: {cause}", .paths.join(", "))]
    Failed {
        /// The files handed to the writer.
        paths: Vec<String>,
        /// Why.
        cause: String,
    },
}

/// A config's files loaded for editing (Python's `WrittenGraph`, `load_written`): edits change
/// its texts in memory; [`WrittenConfig::save`] writes the changed files.
pub struct WrittenConfig {
    root: PathBuf,
    graph: DocumentGraph,
}

impl WrittenConfig {
    /// Load the config at `root` and every file it includes (shipped ones too), as written.
    /// Problems in the files are not raised here: [`WrittenConfig::snapshot`] raises them.
    /// Blocking file I/O.
    ///
    /// # Errors
    /// [`ReadError`] when the root file cannot be read.
    pub fn load(root: &Path) -> Result<Self, ReadError> {
        match files_processor().load(&root.to_string_lossy()) {
            Ok(graph) => Ok(Self {
                root: root.to_path_buf(),
                graph,
            }),
            Err(_) if !root.exists() => Err(ReadError::NotFound(root.display().to_string())),
            Err(e) => Err(ReadError::Read(e.to_string())),
        }
    }

    /// The root file, as given.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The version of the files as loaded (knobly's `graph.version`): what an edit batch is
    /// made against, and what the config's watch reports for the same files.
    pub fn version(&self) -> FilesVersion {
        FilesVersion::of(&self.graph)
    }

    /// The config as it reads now, edits included (Python's `render_written`).
    ///
    /// # Errors
    /// knobly's errors in the files.
    pub fn snapshot(&self) -> Result<Snapshot, ConfigError> {
        let (tree, rendered, handles) =
            render_with_handles(&self.graph, &self.root.to_string_lossy())?;
        Ok(Snapshot {
            tree,
            rendered,
            handles,
        })
    }

    /// Every file whose text an edit changed, in the order the config reads them.
    pub fn changes(&self) -> Vec<FileChange> {
        self.graph
            .documents()
            .iter()
            .filter_map(|d| {
                let (before, after) = (d.saved_text(), d.text());
                (before != after).then(|| FileChange {
                    path: d.resolved_path().to_string(),
                    before,
                    after,
                })
            })
            .collect()
    }

    /// How an `@include` names the first shipped file an edit changed, if any.
    pub fn changed_shipped(&self) -> Option<String> {
        self.changes()
            .into_iter()
            .find(|c| is_shipped(&c.path))
            .map(|c| shipped_spec(&c.path))
    }

    /// Write every file an edit changed; their paths. Blocking file I/O.
    ///
    /// # Errors
    /// [`SaveRefused`]: a shipped file edited, or a file changed on disk since it was loaded
    /// (both write nothing), or the write failed.
    pub fn save(&self) -> Result<Vec<String>, SaveRefused> {
        if let Some(shipped) = self.changed_shipped() {
            return Err(SaveRefused::Shipped(shipped));
        }
        self.graph
            .save(&*knobly::files::file_writer())
            .map_err(|e| match e {
                knobly::Error::Save(knobly::SaveError::LostUpdate(lost)) => {
                    SaveRefused::LostUpdate(lost.paths().to_vec())
                }
                knobly::Error::Save(failed) => SaveRefused::Failed {
                    paths: failed.paths().to_vec(),
                    cause: failed.to_string(),
                },
                other => SaveRefused::Failed {
                    paths: Vec::new(),
                    cause: other.to_string(),
                },
            })
    }

    /// The written statements of every file, each document's in text order, blocks walked.
    pub(crate) fn statements(&self) -> Vec<Statement> {
        fn walk(statements: Vec<Statement>, into: &mut Vec<Statement>) {
            for statement in statements {
                let block = statement.block();
                into.push(statement);
                if let Some(block) = block {
                    walk(block.statements(), into);
                }
            }
        }
        let mut all = Vec::new();
        for document in self.graph.documents() {
            walk(document.block().statements(), &mut all);
        }
        all
    }

    /// The text of the file at `path` as it reads now (edits included), if the config reads it.
    pub(crate) fn text_of(&self, path: &str) -> Option<String> {
        self.graph.document(path).map(|d| d.text())
    }
}

/// The config as it read at one moment: rasl's tree, and for each of its directives the line
/// it is written on (knobly's rendered directive, by [`crate::tree::DirectiveId`]).
pub struct Snapshot {
    tree: Rendered,
    rendered: knobly::rendered::Rendered,
    handles: Vec<knobly::rendered::Directive>,
}

impl Snapshot {
    /// The rendered config.
    pub fn tree(&self) -> &Rendered {
        &self.tree
    }

    fn handle(&self, directive: &Directive<'_>) -> &knobly::rendered::Directive {
        &self.handles[directive.id()]
    }

    /// The statement `directive` is written on.
    pub(crate) fn statement(&self, directive: &Directive<'_>) -> Statement {
        self.handle(directive).written().clone()
    }

    /// The written value value `index` of `directive` is read from: the `$name` on its own
    /// line that brought it, else the value itself (knobly's `ExpandedValue.written`); `None`
    /// for an index past its values.
    pub(crate) fn written_value(&self, directive: &Directive<'_>, index: usize) -> WrittenValue {
        self.handle(directive).values()[index].written()
    }

    /// Why an edit to `directive`'s line would change more than it, or `None` (Python's
    /// `lock_reason`).
    pub fn lock_reason(&self, directive: &Directive<'_>) -> Option<String> {
        statement_lock(self.handle(directive).written())
    }

    /// `directive`'s values as its line writes them (`$rate`), space-separated.
    pub fn written_text(&self, directive: &Directive<'_>) -> String {
        self.handle(directive)
            .written()
            .values()
            .iter()
            .map(WrittenValue::text)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Where the one value of a setting line comes from, when it reads one `$variable`.
    pub fn definition(&self, directive: &Directive<'_>) -> Option<Definition> {
        let values = self.handle(directive).values();
        let [value] = values else { return None };
        let chain = value.chain();
        let resolution = chain.first()?;
        let Some(Resolved::Variable(winner)) = resolution.winner() else {
            return None;
        };
        match winner.view() {
            VariableView::Set(set) => Some(Definition {
                kind: "variable".into(),
                name: winner.name(),
                values: joined(&set.line().values()),
                uses: references(&self.rendered.graph().documents(), &winner),
                locked: statement_lock(&set.line().as_statement()),
            }),
            VariableView::Parameter(_) => Some(Definition {
                kind: "parameter".into(),
                name: winner.name(),
                values: joined(&resolution.values()),
                uses: 1,
                locked: None,
            }),
            _ => None,
        }
    }

    /// The outermost `@use` step that made `directive`.
    pub(crate) fn use_step(&self, directive: &Directive<'_>) -> Option<UseStep> {
        outermost_use(self.handle(directive).origin().via())
    }

    /// The variable resolutions of `directive`'s one value, its own line's `$name` first;
    /// empty unless it has exactly one value.
    pub(crate) fn chain(&self, directive: &Directive<'_>) -> Vec<Resolution> {
        match self.handle(directive).values() {
            [value] => value.chain(),
            _ => Vec::new(),
        }
    }
}

/// The outermost `@use` step of `via` (innermost first), in knobly's terms: the snippet's
/// name, the file the `@use` is written in and its byte offset there.
pub(crate) fn outermost_use(via: &[knobly::shared::Step]) -> Option<UseStep> {
    let step = via
        .iter()
        .rev()
        .find(|step| step.kind() == knobly::StepKind::Use)?;
    Some(UseStep {
        snippet: step.name().to_string(),
        path: step.place().resolved_path().to_string(),
        offset: step.place().span().start().offset(),
    })
}

/// The written `@use` line that made a line, by where its keyword is (byte offset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UseStep {
    pub(crate) snippet: String,
    pub(crate) path: String,
    pub(crate) offset: usize,
}

/// Where a setting's one value comes from, when it reads one `$variable` (Python's
/// `rasl.config.view.Definition`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// `variable` for a `@set` line, `parameter` for a snippet parameter (its value is the
    /// `@use` line's argument).
    pub kind: String,
    /// The variable's name, without `$`.
    pub name: String,
    /// Its values as written there.
    pub values: String,
    /// How many lines read it (for a parameter, 1: this `@use`).
    pub uses: usize,
    /// Why the editor may not change it, or `None` when it may.
    pub locked: Option<String>,
}

fn joined(values: &[WrittenValue]) -> String {
    values
        .iter()
        .map(WrittenValue::text)
        .collect::<Vec<_>>()
        .join(" ")
}

/// How many written references in `documents` bind to `variable` (knobly's `references()`).
fn references(
    documents: &[knobly::written::Document],
    variable: &knobly::written::Variable,
) -> usize {
    fn count(value: &WrittenValue, variable: &knobly::written::Variable) -> usize {
        let own = usize::from(value.declaration().as_ref() == Some(variable));
        let inner: usize = value
            .items()
            .iter()
            .chain(value.name_value().iter())
            .chain(value.start().iter())
            .chain(value.end().iter())
            .chain(value.index().iter())
            .map(|v| count(v, variable))
            .sum();
        own + inner
    }
    let mut stack: Vec<Statement> = documents
        .iter()
        .flat_map(|d| d.block().statements())
        .collect();
    let mut total = 0;
    while let Some(statement) = stack.pop() {
        for value in statement.values() {
            total += count(&value, variable);
        }
        if let Some(block) = statement.block() {
            stack.extend(block.statements());
        }
    }
    total
}

/// Why an edit to the line `statement` would change more than it, or `None`: a line in a
/// shipped graph file is never written; a line written in a `@snippet` is every `@use` of it;
/// a line in a file read more than once is every read of it (Python's `statement_lock`).
pub(crate) fn statement_lock(statement: &Statement) -> Option<String> {
    let path = statement.document().resolved_path().to_string();
    if is_shipped(&path) {
        return Some(format!(
            "is in {}, a graph file shipped with rasl",
            shipped_spec(&path)
        ));
    }
    let mut parent = statement.parent();
    while let Some(p) = parent {
        if p.kind() == StatementKind::Snippet {
            return Some(format!("is written in @snippet {}", p.name()));
        }
        parent = p.parent();
    }
    let reads = statement.copies().len();
    (reads != 1).then(|| format!("is in a file read {reads} times"))
}

/// Ported from Python's `tests/config/test_shipped.py` (`TestSave`, `TestLocks`): saving and
/// locking the lines of a graph file shipped with rasl, here `rasl:palette` (Rust compiles
/// its shipped files in, where Python's tests point at a folder of their own).
#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "@include \"rasl:palette\";\ngraph {\n    node Waveform wave;\n}\n";
    const LOCKED: &str = "is in rasl:palette, a graph file shipped with rasl";

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str, root: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("rasl-written-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("rasl.conf"), root).unwrap();
            Self(dir)
        }

        fn root(&self) -> PathBuf {
            self.0.join("rasl.conf")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn node_in(written: &WrittenConfig, shipped: bool) -> Statement {
        written
            .statements()
            .into_iter()
            .find(|s| {
                s.kind() == StatementKind::Directive
                    && s.name() == "node"
                    && is_shipped(s.document().resolved_path()) == shipped
            })
            .expect("a node line")
    }

    #[test]
    fn test_an_edited_shipped_file_is_refused_and_nothing_is_written() {
        let folder = Folder::new("save-shipped", ROOT);
        let written = WrittenConfig::load(&folder.root()).unwrap();
        node_in(&written, true)
            .insert_after(&config_text("node Waveform extra;"))
            .unwrap();
        node_in(&written, false)
            .insert_after(&config_text("node Waveform mine;"))
            .unwrap();
        let refused = written.save().unwrap_err();
        assert!(refused.to_string().contains("rasl:palette"), "{refused}");
        assert_eq!(std::fs::read_to_string(folder.root()).unwrap(), ROOT);
    }

    #[test]
    fn test_the_users_own_files_still_save() {
        let folder = Folder::new("save-own", ROOT);
        let written = WrittenConfig::load(&folder.root()).unwrap();
        node_in(&written, false)
            .insert_after(&config_text("node Waveform mine;"))
            .unwrap();
        assert_eq!(
            written.save().unwrap(),
            [folder.root().to_string_lossy().into_owned()]
        );
        assert!(std::fs::read_to_string(folder.root())
            .unwrap()
            .contains("node Waveform mine;"));
    }

    #[test]
    fn test_statement_lock_names_the_shipped_file() {
        let folder = Folder::new("lock-shipped", ROOT);
        let written = WrittenConfig::load(&folder.root()).unwrap();
        assert_eq!(
            statement_lock(&node_in(&written, true)).as_deref(),
            Some(LOCKED)
        );
        assert_eq!(statement_lock(&node_in(&written, false)), None);
    }

    #[test]
    fn test_the_shipped_reason_comes_before_a_file_read_twice() {
        let folder = Folder::new("lock-twice", &format!("@include \"rasl:palette\";\n{ROOT}"));
        let written = WrittenConfig::load(&folder.root()).unwrap();
        let statement = node_in(&written, true);
        assert_eq!(statement.copies().len(), 2);
        assert_eq!(statement_lock(&statement).as_deref(), Some(LOCKED));
    }
}
