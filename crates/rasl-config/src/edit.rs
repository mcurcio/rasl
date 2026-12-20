//! Edit the config files from a program (the web editor). A port of Python's
//! `rasl.config.edit`.
//!
//! The editor changes the files, never the running graph: a batch of edits is applied to the
//! config as written (comments and layout kept), rendered and built as a dry run, and saved
//! only when that succeeds. The config's watch then sees the files change and the running
//! graph follows by the usual reload ([`crate::reload`]), as for an edit in a text editor;
//! [`Authoring`] has the watch look at once after a save, so it goes live without waiting.
//!
//! Edits name what to do, not text ([`Edit`]). A batch edits one graph: the running graph,
//! or, sent with a graph type's name, that type's graph, by its local ids; the type's own
//! edits ([`Edit::is_type_edit`]) need it.
//!
//! A clock edit ([`Edit::SetClockRate`] ... [`Edit::RemoveClockInput`]) writes a
//! `clock { ... }` block: a nested graph's node line's, or the edited graph's own (the
//! running graph's sets the show's clock; a graph type's body sets its default). It checks
//! nothing the build checks: a rate, a live input or a block where the config takes none
//! is refused by the dry-run build, as in a file written by hand.
//!
//! Where a new node goes: in the block of the nodes the batch connects it to; after the last
//! node it reads from, in the order the graph lists them; else before the first node that
//! reads from it; else, sent with a frame, at the end of the last unnamed `graph` block in
//! that frame's file; with none there (or no frame), the root file's last one; when that
//! file has none, the first the config reads (the type's block, in a type's graph).
//!
//! A line read more than once (a file included twice), written in a `@snippet`, or in a
//! graph file shipped with rasl is locked ([`crate::written`]): such edits are refused with
//! the reason.
//!
//! Every call loads the files again. An edit sent with a version that no longer matches the
//! files' (knobly's `graph.version`) is a conflict, and knobly's lost-update check refuses a
//! save when a file changed between load and write.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use regex::Regex;

use crate::document::{children, include_chain, print_directive};
use crate::error::ConfigError;
use crate::frames::frame_id;
use crate::load::FilesVersion;
use crate::py::repr;
use crate::structure::{
    built_in_type, node_id_of, parse_port_ref, read_graph_lines, GraphLines, GraphType, NodeLine,
    PortRef, CLOCK, ROUTING_KEYWORDS, WRITTEN_ID,
};
use crate::tree::{Directive, Rendered};
use crate::written::{
    config_text, outermost_use, statement_lock, FileChange, Resolution, Resolved, SaveRefused,
    Snapshot, Statement, StatementKind, StatementView, UseStep, Variable, VariableView,
    WrittenConfig, WrittenError, WrittenKind, WrittenValue,
};
use crate::ReadError;

/// One edit of a batch (Python's `AddNode` ... `RemoveGraphType`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Add a node: `node <type> <id> [values];`, placed by the placement rule.
    AddNode {
        /// The node type, as the config names it.
        type_name: String,
        /// The new node's id; unique in the graph.
        id: String,
        /// Values after the id, as config text; empty for none.
        values: String,
        /// The node's block, as `(key, values)` pairs of config text, in order.
        settings: Vec<(String, String)>,
        /// The frame the node is added in, for placing a node with no connection.
        frame: Option<String>,
    },
    /// Remove a node's line and every `connect` line that reads from it.
    RemoveNode {
        /// The node.
        id: String,
    },
    /// Give a node a new id, and rewrite every `connect` line that reads from it.
    RenameNode {
        /// Its id now.
        id: String,
        /// Its new id.
        new_id: String,
    },
    /// Add `connect <source> [<port>];` to the target node's block.
    Connect {
        /// What is read, in config notation.
        source: String,
        /// The node that receives.
        target: String,
        /// The input port, in config notation; `None` for the default.
        port: Option<String>,
        /// Copies of the source written back to back.
        repeat: Option<i64>,
        /// Rows to fill by repeating the source.
        repeat_until: Option<i64>,
    },
    /// Remove the `connect` line in the target's block that reads `source` [into `port`].
    Disconnect {
        /// The line's first value.
        source: String,
        /// The node whose block holds the line.
        target: String,
        /// The line's second value; `None` for a line with only a source.
        port: Option<String>,
    },
    /// Set a line of a node's block, `<key> <values>;`, or what that line reads.
    SetSetting {
        /// The node's id.
        node: String,
        /// The line's name.
        key: String,
        /// Its new values, as config text.
        values: String,
        /// Which line of that key; one past the last adds one.
        index: i64,
        /// `line` writes on the line itself; `definition` where its one value comes from.
        scope: String,
    },
    /// Remove a line of a node's block.
    RemoveSetting {
        /// The node's id.
        node: String,
        /// The line's name.
        key: String,
        /// Which line of that key.
        index: i64,
    },
    /// Set the values written after a node's id.
    SetNodeValues {
        /// The node's id.
        node: String,
        /// The new values, as config text; empty for none.
        values: String,
    },
    /// Write out every node a `@use` line makes, in place of that line.
    Detach {
        /// The id of a node the `@use` line makes.
        node: String,
    },
    /// Add a port to the graph type being edited.
    AddPort {
        /// `input` or `output`.
        kind: String,
        /// The port's name.
        name: String,
        /// For an output, what it reads in the type's graph.
        source: Option<String>,
    },
    /// Remove a port of the graph type being edited, and every `connect` line through it.
    RemovePort {
        /// The port's name.
        name: String,
    },
    /// Rename a port of the graph type being edited, and every line naming it explicitly.
    RenamePort {
        /// Its name now.
        name: String,
        /// Its new name.
        new_name: String,
    },
    /// Add or change a setting of the graph type being edited.
    SetParam {
        /// The setting's name.
        name: String,
        /// The inner node it gives its value to.
        node: String,
        /// That inner node's setting key.
        key: String,
    },
    /// Remove a setting of the graph type being edited, and the line of every node of the
    /// type that sets it.
    RemoveParam {
        /// The setting's name.
        name: String,
    },
    /// Rename the graph type being edited, and every node line of the type.
    RenameGraphType {
        /// The type's new name.
        new_name: String,
    },
    /// Remove the graph type being edited; refused while any node is of the type.
    RemoveGraphType,
    /// Set a clock's rate, `rate <r>;` in a `clock { ... }` block: a nested graph's node
    /// line's, or (`node` `None`) the edited graph's own (the running graph's, the show's
    /// clock; a graph type's body's, the type's default). The block is added when there is
    /// none.
    SetClockRate {
        /// The nested graph's node, or `None` for the edited graph's own clock.
        node: Option<String>,
        /// The rate, as config text (a number, 0 or more).
        rate: String,
    },
    /// Remove a clock's `rate` line (and its `clock` block, when that was its only line):
    /// the rate falls back to the type's default, then 1.
    RemoveClockRate {
        /// The nested graph's node, or `None` for the edited graph's own clock.
        node: Option<String>,
    },
    /// Set a nested graph's live rate input, `connect <node>[.<port>];` in its node line's
    /// `clock { ... }` block, added when there is none.
    SetClockInput {
        /// The nested graph's node.
        node: String,
        /// What it reads, in config notation, as its other `connect` lines name nodes.
        source: String,
    },
    /// Remove a nested graph's live rate input (and its `clock` block, when that was its
    /// only line).
    RemoveClockInput {
        /// The nested graph's node.
        node: String,
    },
}

impl Edit {
    /// The edit's name, as Python's class names it in messages.
    pub fn name(&self) -> &'static str {
        match self {
            Edit::AddNode { .. } => "AddNode",
            Edit::RemoveNode { .. } => "RemoveNode",
            Edit::RenameNode { .. } => "RenameNode",
            Edit::Connect { .. } => "Connect",
            Edit::Disconnect { .. } => "Disconnect",
            Edit::SetSetting { .. } => "SetSetting",
            Edit::RemoveSetting { .. } => "RemoveSetting",
            Edit::SetNodeValues { .. } => "SetNodeValues",
            Edit::Detach { .. } => "Detach",
            Edit::AddPort { .. } => "AddPort",
            Edit::RemovePort { .. } => "RemovePort",
            Edit::RenamePort { .. } => "RenamePort",
            Edit::SetParam { .. } => "SetParam",
            Edit::RemoveParam { .. } => "RemoveParam",
            Edit::RenameGraphType { .. } => "RenameGraphType",
            Edit::RemoveGraphType => "RemoveGraphType",
            Edit::SetClockRate { .. } => "SetClockRate",
            Edit::RemoveClockRate { .. } => "RemoveClockRate",
            Edit::SetClockInput { .. } => "SetClockInput",
            Edit::RemoveClockInput { .. } => "RemoveClockInput",
        }
    }

    /// Whether it edits a graph type itself: only in a batch sent with the type's name.
    pub fn is_type_edit(&self) -> bool {
        matches!(
            self,
            Edit::AddPort { .. }
                | Edit::RemovePort { .. }
                | Edit::RenamePort { .. }
                | Edit::SetParam { .. }
                | Edit::RemoveParam { .. }
                | Edit::RenameGraphType { .. }
                | Edit::RemoveGraphType
        )
    }
}

/// Why a batch was not applied.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EditError {
    /// An edit cannot be made: an unknown node, a locked line, bad text.
    #[error("Edit {}: {message}", .index + 1)]
    Refused {
        /// Position of the edit in its batch.
        index: usize,
        /// Why.
        message: String,
    },
    /// The files changed since the version the edits were made against.
    #[error("{0}")]
    Conflict(String),
    /// The root file cannot be read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// Writing the files failed.
    #[error(transparent)]
    Save(SaveRefused),
}

/// What a batch of edits does, or why it cannot be saved.
#[derive(Debug, Clone, PartialEq)]
pub struct EditResult {
    /// The batch applies and the edited config builds.
    pub ok: bool,
    /// The files the batch changes, in the order the config reads them.
    pub changes: Vec<FileChange>,
    /// Why the edited config does not build; `None` when `ok`.
    pub error: Option<ConfigError>,
    /// The files' version after the call: the saved files' when it saved, else the version
    /// the batch was made against.
    pub version: String,
    /// Paths written; empty for a preview or a batch not saved.
    pub saved: Vec<String>,
    /// For a batch on a graph type's graph, the running graph's ids of the nodes of that
    /// type the batch changes; empty otherwise.
    pub nodes_of_type: Vec<String>,
}

impl EditResult {
    /// Every changed file's unified diff, one after another.
    pub fn diff(&self) -> String {
        self.changes.iter().map(FileChange::diff).collect()
    }
}

/// What [`ConfigEditor::edited`] made.
// Made once per preview and taken apart at once: never stored, so its size costs nothing
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Edited {
    /// The files were at the base version: the config with the batch applied, or the
    /// problem it loads with.
    Ready {
        /// The files' version (the base).
        version: FilesVersion,
        /// The edited config, rendered.
        tree: Result<Rendered, ConfigError>,
    },
    /// The files are no longer at the base version.
    Changed {
        /// Their version now.
        now: FilesVersion,
    },
}

/// Applies edit batches to the config files at one path. Holds no state but the path: every
/// call loads the files again. Blocking file I/O.
#[derive(Debug, Clone)]
pub struct ConfigEditor {
    path: PathBuf,
}

impl ConfigEditor {
    /// An editor of the config whose root file is `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The root file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The version of the files now on disk.
    ///
    /// # Errors
    /// [`ReadError`] when the root file cannot be read.
    pub fn version(&self) -> Result<String, ReadError> {
        Ok(WrittenConfig::load(&self.path)?.version().to_string())
    }

    /// Apply `edits` to a copy and check it; write nothing. `graph_type` names the graph the
    /// batch edits: `None` for the running graph, else that graph type's graph.
    ///
    /// # Errors
    /// [`EditError::Conflict`] when the files are no longer at `base_version`;
    /// [`EditError::Refused`] when an edit cannot be made.
    pub fn preview(
        &self,
        edits: &[Edit],
        base_version: &str,
        graph_type: Option<&str>,
    ) -> Result<EditResult, EditError> {
        let written = self.load(base_version)?;
        let (changes, error, nodes_of_type) = apply_batch(&written, edits, graph_type)?;
        Ok(EditResult {
            ok: error.is_none(),
            changes,
            error,
            version: base_version.to_string(),
            saved: Vec::new(),
            nodes_of_type,
        })
    }

    /// The config the running graph's `edits` would make of the files at `base_version`,
    /// rendered in memory, for the editor's preview; writes nothing and builds nothing. An
    /// empty batch gives the files as saved. Files no longer at `base_version` are
    /// [`Edited::Changed`], with their version now, whatever the batch; files that load with
    /// a problem are `Edited::Ready` with that problem, before any edit is tried.
    ///
    /// # Errors
    /// [`EditError::Refused`] when an edit cannot be made; [`EditError::Read`] when the root
    /// file cannot be read.
    pub fn edited(&self, edits: &[Edit], base_version: &str) -> Result<Edited, EditError> {
        let written = WrittenConfig::load(&self.path)?;
        let version = written.version();
        if version.as_str() != base_version {
            return Ok(Edited::Changed { now: version });
        }
        if let Err(problem) = written.snapshot() {
            return Ok(Edited::Ready {
                version,
                tree: Err(problem),
            });
        }
        apply_edits(&written, edits, None)?;
        let tree = written.snapshot().map(|s| s.tree().clone());
        Ok(Edited::Ready { version, tree })
    }

    /// Apply `edits`, check the result, and save the files when it builds; nothing is
    /// written when it does not (`ok` false, `error` says why). Two calls at once can both
    /// pass the version check and the later save overwrite the earlier: [`Authoring::apply`]
    /// runs them one at a time.
    ///
    /// # Errors
    /// [`EditError::Conflict`] when the files are no longer at `base_version`, or changed on
    /// disk while the batch was being applied; [`EditError::Refused`] when an edit cannot be
    /// made; [`EditError::Save`] when writing failed.
    pub fn apply(
        &self,
        edits: &[Edit],
        base_version: &str,
        graph_type: Option<&str>,
    ) -> Result<EditResult, EditError> {
        let written = self.load(base_version)?;
        let (changes, error, nodes_of_type) = apply_batch(&written, edits, graph_type)?;
        if error.is_some() || changes.is_empty() {
            return Ok(EditResult {
                ok: error.is_none(),
                changes,
                error,
                version: base_version.to_string(),
                saved: Vec::new(),
                nodes_of_type,
            });
        }
        let saved = written.save().map_err(|e| match e {
            SaveRefused::LostUpdate(_) => EditError::Conflict(e.to_string()),
            other => EditError::Save(other),
        })?;
        Ok(EditResult {
            ok: true,
            version: saved_version(&self.path, &changes),
            changes,
            error: None,
            saved,
            nodes_of_type,
        })
    }

    fn load(&self, base_version: &str) -> Result<WrittenConfig, EditError> {
        let written = WrittenConfig::load(&self.path)?;
        if written.version().as_str() != base_version {
            return Err(EditError::Conflict(
                "The config files changed since this edit was made; reload them".into(),
            ));
        }
        Ok(written)
    }
}

/// The version of the files just saved: knobly's version of a fresh load, when it reads every
/// changed file as saved; else empty, which no files have (something else wrote meanwhile,
/// so the next batch made against it is a conflict).
fn saved_version(root: &Path, changes: &[FileChange]) -> String {
    let Ok(again) = WrittenConfig::load(root) else {
        return String::new();
    };
    let same = changes
        .iter()
        .all(|c| again.text_of(&c.path).as_deref() == Some(c.after.as_str()));
    if same {
        again.version().to_string()
    } else {
        String::new()
    }
}

/// Authoring: edit batches on the watched config, and after a save the config's watch looks
/// at once, so the saved files go live without waiting for its next look. The editor's one
/// writer of the files: an Authoring and its clones apply one batch at a time (load, version
/// check, apply, save under one lock), so of two batches made against one version, one saves
/// and the other is a conflict; neither write is lost.
#[derive(Clone)]
pub struct Authoring {
    editor: ConfigEditor,
    look_now: Arc<dyn Fn() + Send + Sync>,
    writer: Arc<Mutex<()>>,
}

impl std::fmt::Debug for Authoring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authoring")
            .field("path", &self.editor.path)
            .finish_non_exhaustive()
    }
}

impl Authoring {
    /// Authoring of the config at `root`, whose watch looks at once when `look_now` is
    /// called ([`crate::reload::Watching::look_now`]). Build one per root and share it by
    /// cloning: saves are serialized only among clones of one `Authoring`.
    pub fn new(root: impl Into<PathBuf>, look_now: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            editor: ConfigEditor::new(root),
            look_now,
            writer: Arc::new(Mutex::new(())),
        }
    }

    /// The root file.
    pub fn path(&self) -> &Path {
        self.editor.path()
    }

    /// [`ConfigEditor::preview`].
    ///
    /// # Errors
    /// As [`ConfigEditor::preview`].
    pub fn preview(
        &self,
        edits: &[Edit],
        base_version: &str,
        graph_type: Option<&str>,
    ) -> Result<EditResult, EditError> {
        self.editor.preview(edits, base_version, graph_type)
    }

    /// [`ConfigEditor::apply`], one batch at a time across this Authoring and its clones; when
    /// it saved, the config's watch looks at once. Blocks the calling thread while another
    /// batch applies.
    ///
    /// # Errors
    /// As [`ConfigEditor::apply`].
    pub fn apply(
        &self,
        edits: &[Edit],
        base_version: &str,
        graph_type: Option<&str>,
    ) -> Result<EditResult, EditError> {
        // The lock guards no data: each batch loads the files again and checks their version,
        // so a batch that panicked holding it leaves nothing to clear.
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.editor.apply(edits, base_version, graph_type)?;
        if !result.saved.is_empty() {
            (self.look_now)();
        }
        Ok(result)
    }
}

type Applied = (Vec<FileChange>, Option<ConfigError>, Vec<String>);

fn apply_batch(
    written: &WrittenConfig,
    edits: &[Edit],
    graph_type: Option<&str>,
) -> Result<Applied, EditError> {
    let nodes_of_type = apply_edits(written, edits, graph_type)?;
    let changes = written.changes();
    let nodes_of_type = if changes.is_empty() {
        Vec::new()
    } else {
        nodes_of_type
    };
    let error = written
        .snapshot()
        .and_then(|s| crate::build::build_plan(s.tree()).map(|_| ()))
        .err();
    Ok((changes, error, nodes_of_type))
}

/// Apply `edits`, in order, to `written` in memory. Returns, for a batch on a graph type's
/// graph, the running graph's ids of the nodes of that type.
fn apply_edits(
    written: &WrittenConfig,
    edits: &[Edit],
    graph_type: Option<&str>,
) -> Result<Vec<String>, EditError> {
    if let Some(removal) = edits.iter().position(|e| *e == Edit::RemoveGraphType) {
        if edits.len() != 1 {
            return Err(refused(
                removal,
                "RemoveGraphType is the only edit of its batch",
            ));
        }
    }
    let mut nodes_of_type = Vec::new();
    let mut scope = graph_type.map(str::to_string);
    for (index, edit) in edits.iter().enumerate() {
        let snapshot = written
            .snapshot()
            .map_err(|e| refused(index, &format!("The config does not load: {}", e.message)))?;
        let lines = read_graph_lines(snapshot.tree())
            .map_err(|e| refused(index, &format!("The config does not load: {}", e.message)))?;
        let batch = Batch::new(written, &snapshot, &lines, edits, index, scope.as_deref())?;
        if index == 0 {
            if let Some(name) = graph_type {
                nodes_of_type = lines.used_by(name);
            }
        }
        batch.apply(edit)?;
        if let Some(shipped) = written.changed_shipped() {
            return Err(refused(
                index,
                &format!("It would change {shipped}, a graph file shipped with rasl"),
            ));
        }
        if let Edit::RenameGraphType { new_name } = edit {
            scope = Some(new_name.clone());
        }
    }
    Ok(nodes_of_type)
}

/// A `clock` block's rate line.
const RATE: &str = "rate";
/// A `clock` block's live rate input line.
const CONNECT: &str = "connect";

fn refused(index: usize, message: &str) -> EditError {
    EditError::Refused {
        index,
        message: message.to_string(),
    }
}

/// A port reference in config notation (`hue.out[0~3]`), parsed; `None` when it does not.
fn source_ref(text: &str) -> Option<PortRef> {
    parse_port_ref(&text.replace('~', ":")).ok()
}

/// The node a port reference in config notation names.
fn source_node(text: &str) -> Option<String> {
    source_ref(text).and_then(|r| r.node)
}

/// The input port a `connect` line names; `None` when it names none, or it does not parse.
fn target_port(connect: &Directive<'_>) -> Option<String> {
    connect.values().get(1).and_then(|v| source_node(&v.text))
}

/// A line, for a message: `The connect line in node 'sink'`, `The line 'param'`.
fn line_name(line: &Directive<'_>) -> String {
    if line.name() == "node" {
        return format!("Node '{}'", node_id_of(line).unwrap_or_default());
    }
    if let Some(parent) = line.parent().filter(|p| p.name() == "node") {
        let kind = if line.name() == "connect" {
            "connect line".to_string()
        } else {
            format!("line '{}'", line.name())
        };
        return format!(
            "The {kind} in node '{}'",
            node_id_of(&parent).unwrap_or_default()
        );
    }
    format!("The line '{}'", line.name())
}

/// The message for text knobly refused where an edit put it: its first diagnostic, quoting
/// the text the edit was given (Python's `edit_error`).
fn bad_text(error: &WrittenError, what: &str) -> String {
    match error {
        WrittenError::BadText(bad) => match bad.diagnostics().first() {
            Some(first) => format!("{} in {}", first.message(), repr(what)),
            None => format!("{bad} in {}", repr(what)),
        },
        other => format!("{other} in {}", repr(what)),
    }
}

fn set_statement(statement: &Statement, text: &str) -> Result<(), WrittenError> {
    // Every line an edit sets is a rasl directive: a directive of knobly's written tree
    let StatementView::Directive(directive) = statement.view() else {
        unreachable!("a rendered directive is written as a directive")
    };
    directive.set(&config_text(text))
}

/// Give a directive written without a block one holding `line`: the directive is written
/// again with `{ line }` in place of its `;`; the comments it owns stay (a trailing comment
/// moves after the `}`).
fn add_block(statement: &Statement, line: &str) -> Result<(), WrittenError> {
    let text = statement.text();
    let semicolon = final_semicolon(&text).unwrap_or(text.len());
    let head = text[..semicolon].trim_end();
    let tail = text.get(semicolon + 1..).unwrap_or_default();
    // knobly takes the first line as unindented and keeps the others' indentation relative
    // to it, so the head's later lines drop the indentation they carry in the file
    let indent = " ".repeat(statement.place().span().start().column());
    let mut head_lines = head.split('\n');
    let mut rebuilt = head_lines.next().unwrap_or_default().to_string();
    for part in head_lines {
        rebuilt.push('\n');
        rebuilt.push_str(part.strip_prefix(indent.as_str()).unwrap_or(part));
    }
    let inner: String = line.lines().map(|part| format!("    {part}\n")).collect();
    statement
        .replace_with_text(&config_text(&format!("{rebuilt} {{\n{inner}}}{tail}")))
        .map(|_| ())
}

/// The byte index of the `;` that ends a statement's text, skipping strings and comments.
fn final_semicolon(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut end = None;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' && q == b'"' {
                i += 1;
            } else if c == q {
                quote = None;
            }
        } else if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'#' {
            match text[i..].find('\n') {
                Some(newline) => i += newline,
                None => break,
            }
        } else if c == b';' {
            end = Some(i);
        }
        i += 1;
    }
    end
}

fn sub_first(pattern: &str, text: &str, replacement: &str) -> String {
    Regex::new(pattern)
        .expect("a valid pattern")
        .replacen(text, 1, regex::NoExpand(replacement))
        .into_owned()
}

/// One edit applied to the written config, with the batch around it for placement. A batch
/// edits one graph: the running graph or one graph type's graph.
struct Batch<'a, 't> {
    written: &'a WrittenConfig,
    snapshot: &'t Snapshot,
    lines: &'a GraphLines<'t>,
    edits: &'a [Edit],
    index: usize,
    graph_type: Option<&'a GraphType<'t>>,
    /// The nodes of the graph the batch edits, in order, by id.
    nodes: Vec<(String, Directive<'t>)>,
}

/// A written value an edit sets, with the pattern and the text that replaces its match.
type ValueChange = (WrittenValue, String, String);

impl<'a, 't> Batch<'a, 't> {
    fn new(
        written: &'a WrittenConfig,
        snapshot: &'t Snapshot,
        lines: &'a GraphLines<'t>,
        edits: &'a [Edit],
        index: usize,
        graph_type: Option<&str>,
    ) -> Result<Self, EditError> {
        let mut batch = Self {
            written,
            snapshot,
            lines,
            edits,
            index,
            graph_type: None,
            nodes: Vec::new(),
        };
        let node_lines: &[NodeLine<'t>] = match graph_type {
            None => &lines.nodes,
            Some(name) => {
                let found = lines.graph_type(name).ok_or_else(|| {
                    batch.refuse(&format!("No graph type '{name}' in the config"))
                })?;
                batch.graph_type = Some(found);
                &found.nodes
            }
        };
        batch.nodes = node_lines
            .iter()
            .map(|l| (l.id.clone(), l.directive))
            .collect();
        Ok(batch)
    }

    fn where_(&self) -> String {
        match self.graph_type {
            None => "the graph".into(),
            Some(t) => format!("graph {}", t.name),
        }
    }

    fn refuse(&self, message: &str) -> EditError {
        refused(self.index, message)
    }

    fn apply(&self, edit: &Edit) -> Result<(), EditError> {
        if edit.is_type_edit() && self.graph_type.is_none() {
            return Err(self.refuse(&format!(
                "{} works on a graph type: send it with graphType",
                edit.name()
            )));
        }
        match edit {
            Edit::AddNode {
                type_name,
                id,
                values,
                settings,
                frame,
            } => self.add_node(type_name, id, values, settings, frame.as_deref()),
            Edit::RemoveNode { id } => self.remove_node(id),
            Edit::RenameNode { id, new_id } => self.rename_node(id, new_id),
            Edit::Connect {
                source,
                target,
                port,
                repeat,
                repeat_until,
            } => self.connect(source, target, port.as_deref(), *repeat, *repeat_until),
            Edit::Disconnect {
                source,
                target,
                port,
            } => self.disconnect(source, target, port.as_deref()),
            Edit::SetSetting {
                node,
                key,
                values,
                index,
                scope,
            } => self.set_setting(node, key, values, *index, scope),
            Edit::RemoveSetting { node, key, index } => self.remove_setting(node, key, *index),
            Edit::SetNodeValues { node, values } => self.set_node_values(node, values),
            Edit::Detach { node } => self.detach(node),
            Edit::AddPort { kind, name, source } => self.add_port(kind, name, source.as_deref()),
            Edit::RemovePort { name } => self.remove_port(name),
            Edit::RenamePort { name, new_name } => self.rename_port(name, new_name),
            Edit::SetParam { name, node, key } => self.set_param(name, node, key),
            Edit::RemoveParam { name } => self.remove_param(name),
            Edit::RenameGraphType { new_name } => self.rename_graph_type(new_name),
            Edit::RemoveGraphType => self.remove_graph_type(),
            Edit::SetClockRate { node, rate } => self.set_clock_line(node.as_deref(), RATE, rate),
            Edit::RemoveClockRate { node } => self.remove_clock_line(node.as_deref(), RATE),
            Edit::SetClockInput { node, source } => {
                self.set_clock_line(Some(node), CONNECT, source)
            }
            Edit::RemoveClockInput { node } => self.remove_clock_line(Some(node), CONNECT),
        }
    }

    // -- lookups -----------------------------------------------------------------------

    fn node(&self, node_id: &str) -> Result<Directive<'t>, EditError> {
        self.nodes
            .iter()
            .find(|(id, _)| id == node_id)
            .map(|(_, d)| *d)
            .ok_or_else(|| self.refuse(&format!("No node '{node_id}' in {}", self.where_())))
    }

    fn has_node(&self, node_id: &str) -> bool {
        self.nodes.iter().any(|(id, _)| id == node_id)
    }

    /// The line `directive` is written on, when an edit there changes only it.
    fn editable(&self, directive: &Directive<'_>, what: &str) -> Result<Statement, EditError> {
        match self.snapshot.lock_reason(directive) {
            Some(reason) => Err(self.refuse(&format!("{what} {reason}; it is locked"))),
            None => Ok(self.snapshot.statement(directive)),
        }
    }

    /// Every `connect` line in the graph that reads from `node_id`.
    fn readers(&self, node_id: &str) -> Vec<Directive<'t>> {
        let mut found = Vec::new();
        for (_, directive) in &self.nodes {
            for line in children(directive, Some("connect")) {
                if line
                    .values()
                    .first()
                    .is_some_and(|v| source_node(&v.text).as_deref() == Some(node_id))
                {
                    found.push(line);
                }
            }
        }
        found
    }

    fn check_new_id(&self, node_id: &str) -> Result<(), EditError> {
        if !WRITTEN_ID.is_match(node_id) {
            return Err(self.refuse(&format!(
                "'{node_id}' is not a node id: letters, digits and _, not first a digit"
            )));
        }
        if self.has_node(node_id) {
            return Err(self.refuse(&format!("A node '{node_id}' already exists")));
        }
        if let Some(t) = self.graph_type {
            if t.inputs.iter().any(|p| p.name == node_id) {
                return Err(self.refuse(&format!(
                    "graph {} has an input '{node_id}'; give the node another id",
                    t.name
                )));
            }
        }
        Ok(())
    }

    fn text_refused(&self, error: &WrittenError, what: &str) -> EditError {
        self.refuse(&bad_text(error, what))
    }

    // -- edits -------------------------------------------------------------------------

    fn add_node(
        &self,
        type_name: &str,
        id: &str,
        values: &str,
        settings: &[(String, String)],
        frame: Option<&str>,
    ) -> Result<(), EditError> {
        self.check_new_id(id)?;
        let mut head = format!("node {type_name} {id}");
        if !values.is_empty() {
            head.push(' ');
            head.push_str(values);
        }
        let line = if settings.is_empty() {
            format!("{head};")
        } else {
            let body: String = settings
                .iter()
                .map(|(key, values)| format!("    {key} {values};\n"))
                .collect();
            format!("{head} {{\n{body}}}")
        };
        self.place(id, &line, frame)
    }

    /// Insert `line` by the placement rule.
    fn place(&self, node_id: &str, line: &str, frame: Option<&str>) -> Result<(), EditError> {
        let mut upstream: HashSet<String> = HashSet::new();
        let mut downstream: HashSet<String> = HashSet::new();
        for edit in self.edits {
            if let Edit::Connect { source, target, .. } = edit {
                let from = source_node(source);
                if target == node_id && from.is_some() {
                    upstream.extend(from);
                } else if from.as_deref() == Some(node_id) {
                    downstream.insert(target.clone());
                }
            }
        }
        let before = self.nodes.iter().rfind(|(id, _)| upstream.contains(id));
        let after = self.nodes.iter().find(|(id, _)| downstream.contains(id));
        let inserted = if let Some((id, directive)) = before {
            self.editable(directive, &format!("Node '{id}'"))?
                .insert_after(&config_text(line))
        } else if let Some((id, directive)) = after {
            self.editable(directive, &format!("Node '{id}'"))?
                .insert_before(&config_text(line))
        } else {
            return self.add_to_block(line, frame);
        };
        inserted
            .map(|_| ())
            .map_err(|e| self.text_refused(&e, line))
    }

    /// Add `line` at the end of the block of the graph the batch edits.
    fn add_to_block(&self, line: &str, frame: Option<&str>) -> Result<(), EditError> {
        let graph_line = match self.graph_type {
            None => {
                let in_file = |wanted: Option<&str>| -> Vec<&Directive<'t>> {
                    self.lines
                        .blocks
                        .iter()
                        .filter(|b| frame_id(&include_chain(b)).as_deref() == wanted)
                        .collect()
                };
                let mut found = in_file(frame);
                if found.is_empty() {
                    found = in_file(None);
                }
                let block = found.last().copied().unwrap_or(&self.lines.blocks[0]);
                self.editable(block, "The graph block")?
            }
            Some(t) => self.editable(&t.directive, &format!("The line 'graph {}'", t.name))?,
        };
        let block = graph_line.block().expect("a rendered graph block has one");
        block
            .add_statements(&config_text(line))
            .map(|_| ())
            .map_err(|e| self.text_refused(&e, line))
    }

    fn remove_node(&self, node_id: &str) -> Result<(), EditError> {
        if let Some(t) = self.graph_type {
            let naming: Vec<String> = t
                .params
                .iter()
                .filter(|p| p.targets.iter().any(|target| target.node == node_id))
                .map(|p| format!("setting '{}'", p.name))
                .chain(
                    t.outputs
                        .iter()
                        .filter(|o| o.node == node_id)
                        .map(|o| format!("output '{}'", o.name)),
                )
                .collect();
            if !naming.is_empty() {
                return Err(self.refuse(&format!(
                    "Node '{node_id}' is named by the {} of graph {}: remove the setting or port first",
                    naming.join(", "),
                    t.name
                )));
            }
        }
        let statement = self.editable(&self.node(node_id)?, &format!("Node '{node_id}'"))?;
        let mut lines = Vec::new();
        for line in self.readers(node_id) {
            let Some(parent) = line.parent() else {
                continue;
            };
            let owner = node_id_of(&parent).unwrap_or_default();
            if owner == node_id {
                continue;
            }
            lines.push(self.editable(&line, &format!("The connect line in node '{owner}'"))?);
        }
        for line in lines {
            line.remove().map_err(|e| self.text_refused(&e, ""))?;
        }
        statement.remove().map_err(|e| self.text_refused(&e, ""))
    }

    fn rename_node(&self, node_id: &str, new_id: &str) -> Result<(), EditError> {
        self.check_new_id(new_id)?;
        let directive = self.node(node_id)?;
        self.editable(&directive, &format!("Node '{node_id}'"))?;
        let id_index = usize::from(directive.values().len() != 1);
        let mut values = Vec::new();
        for line in self.readers(node_id) {
            let owner = line
                .parent()
                .and_then(|p| node_id_of(&p))
                .unwrap_or_default();
            self.editable(&line, &format!("The connect line in node '{owner}'"))?;
            let value = self.snapshot.written_value(&line, 0);
            if value.kind() == WrittenKind::Reference {
                return Err(self.refuse(&format!(
                    "A connect line reads '{node_id}' through a variable; it is locked"
                )));
            }
            values.push(value);
        }
        if let Some(t) = self.graph_type {
            // The type's param and output lines name its inner nodes too: <node>.<key> (each
            // target i of a param at value 1 + i), <node>[.<port>]
            for param in &t.params {
                for (index, target) in param.targets.iter().enumerate() {
                    if target.node == node_id {
                        values.push(self.written_value(
                            &param.directive,
                            1 + index,
                            "The line 'param'",
                        )?);
                    }
                }
            }
            for output in &t.outputs {
                if output.node == node_id {
                    values.push(self.written_value(&output.directive, 1, "The line 'output'")?);
                }
            }
        }
        let id_value = self.snapshot.written_value(&directive, id_index);
        if id_value.kind() == WrittenKind::Reference {
            return Err(self.refuse(&format!(
                "Node '{node_id}' takes its id from a variable; it is locked"
            )));
        }
        id_value
            .set(&config_text(new_id))
            .map_err(|e| self.text_refused(&e, new_id))?;
        let pattern = format!(r"^{}\b", regex::escape(node_id));
        for value in values {
            let text = sub_first(&pattern, &value.text(), new_id);
            value
                .set(&config_text(&text))
                .map_err(|e| self.text_refused(&e, &text))?;
        }
        Ok(())
    }

    fn connect(
        &self,
        source: &str,
        target: &str,
        port: Option<&str>,
        repeat: Option<i64>,
        repeat_until: Option<i64>,
    ) -> Result<(), EditError> {
        if repeat.is_some() && repeat_until.is_some() {
            return Err(self.refuse("A connection takes repeat or repeat_until, not both"));
        }
        let mut line = format!("connect {source}");
        if let Some(port) = port.filter(|p| !p.is_empty()) {
            line.push(' ');
            line.push_str(port);
        }
        match (repeat, repeat_until) {
            (Some(n), _) => line.push_str(&format!(" {{\n    repeat {n};\n}}")),
            (_, Some(n)) => line.push_str(&format!(" {{\n    repeat_until {n};\n}}")),
            _ => line.push(';'),
        }
        let statement = self.editable(&self.node(target)?, &format!("Node '{target}'"))?;
        let done = match statement.block() {
            None => add_block(&statement, &line),
            Some(block) => block.add_statements(&config_text(&line)).map(|_| ()),
        };
        done.map_err(|e| self.text_refused(&e, &line))
    }

    fn disconnect(&self, source: &str, target: &str, port: Option<&str>) -> Result<(), EditError> {
        let wanted: Vec<&str> = std::iter::once(source).chain(port).collect();
        for line in children(&self.node(target)?, Some("connect")) {
            let have: Vec<&str> = line.values().iter().map(|v| v.text.as_str()).collect();
            if have == wanted {
                let statement =
                    self.editable(&line, &format!("The connect line in node '{target}'"))?;
                return statement.remove().map_err(|e| self.text_refused(&e, ""));
            }
        }
        Err(self.refuse(&format!(
            "Node '{target}' has no line 'connect {}'",
            wanted.join(" ")
        )))
    }

    fn setting_lines(&self, node_id: &str, key: &str) -> Result<Vec<Directive<'t>>, EditError> {
        if ROUTING_KEYWORDS.contains(&key) {
            return Err(self.refuse("A connection is not a setting: use connect and disconnect"));
        }
        Ok(children(&self.node(node_id)?, Some(key)))
    }

    fn set_setting(
        &self,
        node: &str,
        key: &str,
        values: &str,
        index: i64,
        scope: &str,
    ) -> Result<(), EditError> {
        let lines = self.setting_lines(node, key)?;
        let count = i64::try_from(lines.len()).unwrap_or(i64::MAX);
        if index == count {
            if scope != "line" {
                return Err(self.refuse(&format!(
                    "Node '{node}' has no line '{key}' to follow to a definition"
                )));
            }
            return self.add_setting(node, &format!("{key} {values};"), values);
        }
        if !(0..count).contains(&index) {
            return Err(self.refuse(&format!(
                "Node '{node}' has {count} lines '{key}', no line {}",
                index + 1
            )));
        }
        let line = lines[usize::try_from(index).unwrap_or_default()];
        match scope {
            "line" => {
                let statement =
                    self.editable(&line, &format!("The line '{key}' of node '{node}'"))?;
                set_statement(&statement, values).map_err(|e| self.text_refused(&e, values))
            }
            "definition" => self.set_definition(node, &line, values),
            other => Err(self.refuse(&format!("Unknown scope '{other}': 'line' or 'definition'"))),
        }
    }

    /// Add `line` to the node's block, before its `connect` lines.
    fn add_setting(&self, node_id: &str, line: &str, what: &str) -> Result<(), EditError> {
        let statement = self.editable(&self.node(node_id)?, &format!("Node '{node_id}'"))?;
        let done = match statement.block() {
            None => add_block(&statement, line),
            Some(block) => {
                let connects: Vec<Statement> = block
                    .statements()
                    .into_iter()
                    .filter(|s| {
                        s.kind() == StatementKind::Directive
                            && ROUTING_KEYWORDS.contains(&s.name().as_str())
                    })
                    .collect();
                match connects.first() {
                    Some(first) => first.insert_before(&config_text(line)).map(|_| ()),
                    None => block.add_statements(&config_text(line)).map(|_| ()),
                }
            }
        };
        done.map_err(|e| self.text_refused(&e, what))
    }

    /// Write `values` where the line's one value comes from.
    fn set_definition(
        &self,
        node_id: &str,
        line: &Directive<'_>,
        values: &str,
    ) -> Result<(), EditError> {
        let chain = self.snapshot.chain(line);
        let Some(resolution) = chain.first() else {
            return Err(self.refuse(&format!(
                "The line '{}' of node '{node_id}' does not read one $variable: set the line itself",
                line.name()
            )));
        };
        let winner = match resolution.winner() {
            Some(Resolved::Variable(variable)) => Some(variable),
            _ => None,
        };
        let view = winner.as_ref().map(Variable::view);
        match view {
            Some(VariableView::Set(set)) => {
                let name = set.as_variable().name();
                let set_line = set.line().as_statement();
                let mut parent = set_line.parent();
                while let Some(p) = parent {
                    if p.kind() == StatementKind::Snippet {
                        return Err(self.refuse(&format!(
                            "${name} is set in @snippet {}; it is locked",
                            p.name()
                        )));
                    }
                    parent = p.parent();
                }
                let copies = set_line.copies().len();
                if copies != 1 {
                    return Err(self.refuse(&format!(
                        "${name} is set in a file read {copies} times; it is locked"
                    )));
                }
                set.set(&config_text(values))
                    .map_err(|e| self.text_refused(&e, values))
            }
            Some(VariableView::Parameter(parameter)) => {
                let name = parameter.as_variable().name();
                let copy = resolution.copy();
                let Some(origin) = outermost_use(copy.via()) else {
                    return Err(self.refuse("Not made by @use"));
                };
                let use_line = self.written_use(&origin)?;
                let StatementView::Use(use_line) = use_line.view() else {
                    return Err(self.refuse("The @use line that made this node was not found"));
                };
                let snippet_name = use_line.snippet_name();
                let names: Vec<String> = use_line
                    .snippets()
                    .first()
                    .and_then(Resolution::winner)
                    .and_then(|w| match w {
                        Resolved::Snippet(statement) => Some(statement.parameters()),
                        Resolved::Variable(_) => None,
                    })
                    .unwrap_or_default()
                    .iter()
                    .map(Variable::name)
                    .collect();
                let Some(position) = names.iter().position(|n| *n == name) else {
                    return Err(self.refuse(&format!(
                        "${name} is not a parameter of @snippet {snippet_name}"
                    )));
                };
                let arguments = use_line.values();
                let Some(argument) = arguments.get(position) else {
                    return Err(
                        self.refuse(&format!("@use {snippet_name} gives no value for ${name}"))
                    );
                };
                if values.split_whitespace().count() != 1 {
                    return Err(
                        self.refuse(&format!("${name} takes one value from @use {snippet_name}"))
                    );
                }
                argument
                    .set(&config_text(values))
                    .map_err(|e| self.text_refused(&e, values))
            }
            _ => {
                let name = resolution
                    .reference()
                    .and_then(|r| r.reference_name())
                    .unwrap_or_default();
                Err(self.refuse(&format!(
                    "${name} is not set in a file: set the line itself"
                )))
            }
        }
    }

    /// The written `@use` statement `origin` names (it must be editable): the one whose
    /// owned text holds the `@use` keyword.
    fn written_use(&self, origin: &UseStep) -> Result<Statement, EditError> {
        for statement in self.written.statements() {
            if statement.kind() != StatementKind::Use {
                continue;
            }
            let place = statement.place();
            let span = place.span();
            if place.resolved_path() == origin.path
                && span.start().offset() <= origin.offset
                && origin.offset < span.end().offset()
            {
                if let Some(reason) = statement_lock(&statement) {
                    return Err(self.refuse(&format!("The @use line {reason}; it is locked")));
                }
                return Ok(statement);
            }
        }
        Err(self.refuse("The @use line that made this node was not found"))
    }

    fn remove_setting(&self, node_id: &str, key: &str, index: i64) -> Result<(), EditError> {
        let lines = self.setting_lines(node_id, key)?;
        let count = i64::try_from(lines.len()).unwrap_or(i64::MAX);
        if !(0..count).contains(&index) {
            return Err(self.refuse(&format!(
                "Node '{node_id}' has {count} lines '{key}', no line {}",
                index + 1
            )));
        }
        let line = lines[usize::try_from(index).unwrap_or_default()];
        self.editable(&line, &format!("The line '{key}' of node '{node_id}'"))?
            .remove()
            .map_err(|e| self.text_refused(&e, ""))
    }

    fn set_node_values(&self, node_id: &str, values: &str) -> Result<(), EditError> {
        let directive = self.node(node_id)?;
        let statement = self.editable(&directive, &format!("Node '{node_id}'"))?;
        if directive.values().len() < 2 {
            return Err(self.refuse(&format!(
                "Node '{node_id}' is written 'node {node_id} {{ type ...; }}': it has no values after its id"
            )));
        }
        let head: Vec<String> = statement
            .values()
            .iter()
            .take(2)
            .map(WrittenValue::text)
            .collect();
        let text = format!("{} {values}", head.join(" ")).trim().to_string();
        set_statement(&statement, &text).map_err(|e| self.text_refused(&e, values))
    }

    fn detach(&self, node_id: &str) -> Result<(), EditError> {
        let directive = self.node(node_id)?;
        let Some(origin) = self.snapshot.use_step(&directive) else {
            return Err(self.refuse("Not made by @use"));
        };
        let use_line = self.written_use(&origin)?;
        // The nodes it made are in the graph the batch edits: the running graph or a type's
        let made: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, d)| self.snapshot.use_step(d).as_ref() == Some(&origin))
            .map(|(_, d)| print_directive(d, ""))
            .collect();
        // The comments written above the @use line stay above the nodes that replace it
        let text = use_line.text();
        let start = use_line.place().span().start().offset();
        let above = text
            .get(..origin.offset.saturating_sub(start))
            .unwrap_or_default();
        let replacement = format!("{above}{}", made.join("\n"));
        use_line
            .replace_with_text(&config_text(&replacement))
            .map(|_| ())
            .map_err(|e| self.text_refused(&e, &replacement))
    }

    // -- graph types -------------------------------------------------------------------

    fn edited(&self) -> &'a GraphType<'t> {
        self.graph_type
            .expect("a type edit is refused without a graph type")
    }

    /// The written value at `position` of `line`, when an edit there changes only it.
    fn written_value(
        &self,
        line: &Directive<'_>,
        position: usize,
        what: &str,
    ) -> Result<WrittenValue, EditError> {
        self.editable(line, what)?;
        if position >= line.values().len() {
            return Err(self.refuse(&format!("{what} has no value {}", position + 1)));
        }
        let value = self.snapshot.written_value(line, position);
        if value.kind() == WrittenKind::Reference {
            return Err(self.refuse(&format!(
                "{what} writes it through a variable; it is locked"
            )));
        }
        Ok(value)
    }

    /// Every node line of the edited type, with the graph it is written in (`None` for the
    /// running graph, else that type) and that graph's node lines.
    fn nodes_of_edited_type(
        &self,
    ) -> Vec<(
        Option<&'a GraphType<'t>>,
        &'a [NodeLine<'t>],
        &'a NodeLine<'t>,
    )> {
        let name = &self.edited().name;
        let graphs = std::iter::once((None, self.lines.nodes.as_slice())).chain(
            self.lines
                .types
                .iter()
                .map(|other| (Some(other), other.nodes.as_slice())),
        );
        let mut found = Vec::new();
        for (owner, graph) in graphs {
            for line in graph {
                if &line.type_name == name {
                    found.push((owner, graph, line));
                }
            }
        }
        found
    }

    /// Every `connect` line, in any graph, that reads the output `port` of a node of the
    /// edited type: `<node>.<port>`, and `<node>` too when `port` is the default.
    fn outside_readers(&self, port: &str, default: bool) -> Vec<Directive<'t>> {
        let mut found: Vec<Directive<'t>> = Vec::new();
        for (_, graph, line) in self.nodes_of_edited_type() {
            for reader in graph {
                for connect in children(&reader.directive, Some("connect")) {
                    let Some(found_ref) =
                        connect.values().first().and_then(|v| source_ref(&v.text))
                    else {
                        continue;
                    };
                    if found_ref.node.as_deref() != Some(line.id.as_str())
                        || found.contains(&connect)
                    {
                        continue;
                    }
                    if found_ref.port.as_deref() == Some(port)
                        || (found_ref.port.is_none() && default)
                    {
                        found.push(connect);
                    }
                }
            }
        }
        found
    }

    /// Every `connect` line in a node of the edited type into its input `port` (also those
    /// naming no port, when `port` is the default).
    fn outside_lines_into(&self, port: &str, default: bool) -> Vec<Directive<'t>> {
        let mut found = Vec::new();
        for (_, _, line) in self.nodes_of_edited_type() {
            for connect in children(&line.directive, Some("connect")) {
                let target = target_port(&connect);
                if target.as_deref() == Some(port)
                    || (target.is_none() && default && connect.values().len() < 2)
                {
                    found.push(connect);
                }
            }
        }
        found
    }

    /// The edited type's port `name`: whether it is an input, and its position.
    fn port(&self, name: &str) -> Result<(bool, usize), EditError> {
        let t = self.edited();
        let input = t.inputs.iter().position(|p| p.name == name);
        let output = t.outputs.iter().position(|p| p.name == name);
        match (input, output) {
            (Some(_), Some(_)) => Err(self.refuse(&format!(
                "graph {} has an input and an output '{name}'; rename one first",
                t.name
            ))),
            (Some(at), None) => Ok((true, at)),
            (None, Some(at)) => Ok((false, at)),
            (None, None) => Err(self.refuse(&format!("graph {} has no port '{name}'", t.name))),
        }
    }

    fn check_new_port(&self, input: bool, name: &str) -> Result<(), EditError> {
        let t = self.edited();
        if !WRITTEN_ID.is_match(name) {
            return Err(self.refuse(&format!(
                "'{name}' is not a port name: letters, digits and _, not first a digit"
            )));
        }
        let taken = if input {
            t.inputs.iter().any(|p| p.name == name)
        } else {
            t.outputs.iter().any(|p| p.name == name)
        };
        if taken {
            let kind = if input { "input" } else { "output" };
            return Err(self.refuse(&format!("graph {} already has an {kind} '{name}'", t.name)));
        }
        if input && self.has_node(name) {
            return Err(self.refuse(&format!(
                "graph {} has a node '{name}'; give the input another name",
                t.name
            )));
        }
        Ok(())
    }

    /// Add a `param`, `input` or `output` line to the edited type's graph: after its last
    /// line of that kind; else `param` and `input` lines at the top of the block (inputs
    /// after the params), `output` lines at its end.
    fn add_type_line(&self, kind: &str, line: &str, what: &str) -> Result<(), EditError> {
        let lines = children(&self.edited().directive, None);
        let mut same: Vec<&Directive<'t>> = lines.iter().filter(|d| d.name() == kind).collect();
        if same.is_empty() && kind == "input" {
            same = lines.iter().filter(|d| d.name() == "param").collect();
        }
        let done = if let Some(last) = same.last() {
            self.editable(last, &format!("The line '{}'", last.name()))?
                .insert_after(&config_text(line))
        } else if kind != "output" && !lines.is_empty() {
            self.editable(&lines[0], &format!("The line '{}'", lines[0].name()))?
                .insert_before(&config_text(line))
        } else {
            return self.add_to_block(line, None);
        };
        done.map(|_| ()).map_err(|e| self.text_refused(&e, what))
    }

    fn add_port(&self, kind: &str, name: &str, source: Option<&str>) -> Result<(), EditError> {
        let line = match kind {
            "input" => {
                self.check_new_port(true, name)?;
                if source.is_some() {
                    return Err(self
                        .refuse("An input reads nothing in the type's graph: give it no source"));
                }
                format!("input {name};")
            }
            "output" => {
                self.check_new_port(false, name)?;
                let source = source.unwrap_or_default();
                let reads = source_ref(source).filter(|r| r.node.is_some() && r.slice.is_none());
                let Some(reads) = reads else {
                    return Err(self.refuse(&format!(
                        "An output reads 'node' or 'node.port' of {}, not '{source}'",
                        self.where_()
                    )));
                };
                let node = reads.node.unwrap_or_default();
                if !self.has_node(&node) {
                    return Err(self.refuse(&format!("No node '{node}' in {}", self.where_())));
                }
                format!("output {name} {source};")
            }
            other => {
                return Err(
                    self.refuse(&format!("Unknown port kind '{other}': 'input' or 'output'"))
                )
            }
        };
        self.add_type_line(kind, &line, &line)
    }

    fn remove_port(&self, name: &str) -> Result<(), EditError> {
        let (input, position) = self.port(name)?;
        let t = self.edited();
        let mut doomed: Vec<Directive<'t>> = if input {
            vec![t.inputs[position].directive]
        } else {
            vec![t.outputs[position].directive]
        };
        if input {
            doomed.extend(self.readers(name));
            doomed.extend(self.outside_lines_into(name, position == 0));
        } else {
            doomed.extend(self.outside_readers(name, position == 0));
        }
        let statements = doomed
            .iter()
            .map(|line| self.editable(line, &line_name(line)))
            .collect::<Result<Vec<_>, _>>()?;
        for statement in statements {
            statement.remove().map_err(|e| self.text_refused(&e, ""))?;
        }
        Ok(())
    }

    fn rename_port(&self, name: &str, new_name: &str) -> Result<(), EditError> {
        let (input, position) = self.port(name)?;
        self.check_new_port(input, new_name)?;
        let t = self.edited();
        let escaped = regex::escape(name);
        let (port_line, kind) = if input {
            (t.inputs[position].directive, "input")
        } else {
            (t.outputs[position].directive, "output")
        };
        let at_start = format!(r"^{escaped}\b");
        let after_dot = format!(r"\.{escaped}\b");
        let mut changes: Vec<ValueChange> = vec![(
            self.written_value(&port_line, 0, &format!("The {kind} '{name}'"))?,
            at_start.clone(),
            new_name.to_string(),
        )];
        if input {
            for line in self.readers(name) {
                changes.push((
                    self.written_value(&line, 0, &line_name(&line))?,
                    at_start.clone(),
                    new_name.to_string(),
                ));
            }
            for line in self.outside_lines_into(name, false) {
                changes.push((
                    self.written_value(&line, 1, &line_name(&line))?,
                    at_start.clone(),
                    new_name.to_string(),
                ));
            }
        } else {
            for line in self.outside_readers(name, false) {
                changes.push((
                    self.written_value(&line, 0, &line_name(&line))?,
                    after_dot.clone(),
                    format!(".{new_name}"),
                ));
            }
            // Another type's output line can read the port of a node of this type: `output x left.raw`
            for other in &self.lines.types {
                let ids: Vec<&str> = other
                    .nodes
                    .iter()
                    .filter(|l| l.type_name == t.name)
                    .map(|l| l.id.as_str())
                    .collect();
                for output in &other.outputs {
                    if ids.contains(&output.node.as_str()) && output.port.as_deref() == Some(name) {
                        let what = format!("The output '{}' of graph {}", output.name, other.name);
                        changes.push((
                            self.written_value(&output.directive, 1, &what)?,
                            after_dot.clone(),
                            format!(".{new_name}"),
                        ));
                    }
                }
            }
        }
        for (value, pattern, replacement) in changes {
            let text = sub_first(&pattern, &value.text(), &replacement);
            value
                .set(&config_text(&text))
                .map_err(|e| self.text_refused(&e, &text))?;
        }
        Ok(())
    }

    fn set_param(&self, name: &str, node: &str, key: &str) -> Result<(), EditError> {
        let t = self.edited();
        for (what, value) in [("setting", name), ("setting key", key)] {
            if !WRITTEN_ID.is_match(value) {
                return Err(self.refuse(&format!(
                    "'{value}' is not a {what} name: letters, digits and _, not first a digit"
                )));
            }
        }
        self.node(node)?;
        let text = format!("{name} {node}.{key}");
        match t.params.iter().find(|p| p.name == name) {
            Some(existing) => {
                let statement =
                    self.editable(&existing.directive, &format!("The setting '{name}'"))?;
                set_statement(&statement, &text).map_err(|e| self.text_refused(&e, &text))
            }
            None => self.add_type_line("param", &format!("param {text};"), &text),
        }
    }

    fn remove_param(&self, name: &str) -> Result<(), EditError> {
        let t = self.edited();
        let Some(param) = t.params.iter().find(|p| p.name == name) else {
            return Err(self.refuse(&format!("graph {} has no setting '{name}'", t.name)));
        };
        let mut doomed = vec![param.directive];
        for (_, _, line) in self.nodes_of_edited_type() {
            doomed.extend(children(&line.directive, Some(name)));
        }
        let statements = doomed
            .iter()
            .map(|line| self.editable(line, &line_name(line)))
            .collect::<Result<Vec<_>, _>>()?;
        for statement in statements {
            statement.remove().map_err(|e| self.text_refused(&e, ""))?;
        }
        Ok(())
    }

    fn rename_graph_type(&self, new_name: &str) -> Result<(), EditError> {
        let t = self.edited();
        if !WRITTEN_ID.is_match(new_name) {
            return Err(self.refuse(&format!(
                "'{new_name}' is not a type name: letters, digits and _, not first a digit"
            )));
        }
        if self.lines.graph_type(new_name).is_some() {
            return Err(self.refuse(&format!("A graph type '{new_name}' already exists")));
        }
        if built_in_type(new_name).is_some() {
            return Err(self.refuse(&format!("'{new_name}' is the name of a built-in node type")));
        }
        let mut values =
            vec![self.written_value(&t.directive, 0, &format!("The line 'graph {}'", t.name))?];
        for (_, _, line) in self.nodes_of_edited_type() {
            let what = format!("Node '{}'", line.id);
            if line.directive.values().len() >= 2 {
                values.push(self.written_value(&line.directive, 0, &what)?);
            } else {
                // node <id> { type <Name>; }
                let type_line = children(&line.directive, Some("type"))[0];
                values.push(self.written_value(&type_line, 0, &what)?);
            }
        }
        for value in values {
            value
                .set(&config_text(new_name))
                .map_err(|e| self.text_refused(&e, new_name))?;
        }
        Ok(())
    }

    fn remove_graph_type(&self) -> Result<(), EditError> {
        let t = self.edited();
        let users: Vec<String> = self
            .nodes_of_edited_type()
            .iter()
            .map(|(owner, _, line)| match owner {
                None => format!("'{}'", line.id),
                Some(owner) => format!("'{}' in graph {}", line.id, owner.name),
            })
            .collect();
        if !users.is_empty() {
            return Err(self.refuse(&format!(
                "graph {} is the type of {}: remove or change those nodes first",
                t.name,
                users.join(", ")
            )));
        }
        self.editable(&t.directive, &format!("The line 'graph {}'", t.name))?
            .remove()
            .map_err(|e| self.text_refused(&e, ""))
    }

    // -- clocks ------------------------------------------------------------------------

    /// A clock edit's `clock` block, if written, and what messages call it: the node
    /// `node`'s (`None`: the edited graph's own).
    fn clock_block(
        &self,
        node: Option<&str>,
    ) -> Result<(Option<Directive<'t>>, String), EditError> {
        match node {
            Some(id) => {
                let line = self.node(id)?;
                let block = children(&line, Some(CLOCK)).first().copied();
                Ok((block, format!("Node '{id}' clock")))
            }
            None => match self.graph_type {
                None => Ok((
                    self.lines.clock.as_ref().map(|c| c.directive),
                    "The show's clock".to_owned(),
                )),
                Some(t) => Ok((
                    t.clock.as_ref().map(|c| c.directive),
                    format!("graph {}'s clock", t.name),
                )),
            },
        }
    }

    /// Write `<key> <values>;` in a clock's `clock` block (see [`Edit::SetClockRate`]): on
    /// its line of that key, else added to the block, else in a new block, which goes into
    /// the node's block before its `connect` lines, or at the top of the edited graph's
    /// block.
    fn set_clock_line(&self, node: Option<&str>, key: &str, values: &str) -> Result<(), EditError> {
        let (block, what) = self.clock_block(node)?;
        let line = format!("{key} {values};");
        let Some(block) = block else {
            let text = format!("{CLOCK} {{\n    {line}\n}}");
            return match node {
                Some(id) => self.add_setting(id, &text, values),
                None => self.add_to_top(&text, values),
            };
        };
        if let Some(existing) = children(&block, Some(key)).first() {
            let statement = self.editable(existing, &format!("The line '{key}' of {what}"))?;
            return set_statement(&statement, values).map_err(|e| self.text_refused(&e, values));
        }
        let statement = self.editable(&block, &format!("The block of {what}"))?;
        let done = match statement.block() {
            None => add_block(&statement, &line),
            Some(lines) => lines.add_statements(&config_text(&line)).map(|_| ()),
        };
        done.map_err(|e| self.text_refused(&e, values))
    }

    /// Remove a clock's `<key>` line, and its `clock` block when that was its only line.
    fn remove_clock_line(&self, node: Option<&str>, key: &str) -> Result<(), EditError> {
        let (block, what) = self.clock_block(node)?;
        let lines = block.map(|b| children(&b, None)).unwrap_or_default();
        let Some(found) = lines.iter().find(|l| l.name() == key) else {
            return Err(self.refuse(&format!("{what} has no line '{key}'")));
        };
        let doomed = match block {
            Some(block) if lines.len() == 1 => block,
            _ => *found,
        };
        self.editable(&doomed, &format!("The line '{key}' of {what}"))?
            .remove()
            .map_err(|e| self.text_refused(&e, ""))
    }

    /// Add `line` at the top of the edited graph's block: the running graph's, as an added
    /// node with no connection is placed ([`Batch::add_to_block`]), or the graph type's.
    fn add_to_top(&self, line: &str, what: &str) -> Result<(), EditError> {
        let graph_line = match self.graph_type {
            None => {
                let in_root: Vec<&Directive<'t>> = self
                    .lines
                    .blocks
                    .iter()
                    .filter(|b| frame_id(&include_chain(b)).is_none())
                    .collect();
                let block = in_root.last().copied().unwrap_or(&self.lines.blocks[0]);
                self.editable(block, "The graph block")?
            }
            Some(t) => self.editable(&t.directive, &format!("The line 'graph {}'", t.name))?,
        };
        let block = graph_line.block().expect("a rendered graph block has one");
        let done = match block.statements().first() {
            Some(first) => first.insert_before(&config_text(line)).map(|_| ()),
            None => block.add_statements(&config_text(line)).map(|_| ()),
        };
        done.map_err(|e| self.text_refused(&e, what))
    }
}
