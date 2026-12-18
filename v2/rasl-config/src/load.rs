//! Loading config files through knobly: the one module of rasl that names knobly, as
//! `rasl.config.document` is in Python.
//!
//! knobly parses the files, works out variables (`@set`), snippets (`@snippet` / `@use`) and
//! included files (`@include`), and gives back a rendered tree. This module loads that tree
//! and copies it into rasl's own model ([`crate::tree`]), so nothing after it names knobly:
//!
//! - [`load_document`] / [`parse_document`]: a file or a text as a [`Rendered`]; any error knobly
//!   finds is a [`ConfigError`], and its warnings are logged.
//! - [`load_files`] / [`Load::of_texts`]: one [`Load`] of a config's files, with their
//!   [`FilesVersion`] and every file read (what the config reload hands on and watches).
//! - [`shipped_source`]: the graph files that ship with rasl, included as
//!   `@include "rasl:<name>";`. They are compiled into the binary ([`SHIPPED`]), so a config
//!   finds them wherever rasl runs; their resolved path is `rasl:<name>.conf`.
//!
//! knobly for Rust counts columns and offsets in bytes; rasl counts characters, as Python does
//! (error messages, and the editor's columns, are in characters). The copy converts them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use knobly::io::{memory_source, DocumentSource, LoadContext, PortError};
use knobly::shared::{Place as KPlace, PlaceOrOverride, Step as KStep};
use knobly::written::{ExpandedValue, Processor};
use knobly::{SourcePosition, SourceSpan, StepKind as KStepKind, ValueKind as KValueKind};
use regex::Regex;

use crate::document::SHIPPED_PREFIX;
use crate::error::{check_rendered, ConfigError};
use crate::tree::{
    Diagnostic, Document, NewDirective, Origin, Place, Position, Rendered, Severity, Span, Step,
    StepKind, Value, ValueKind,
};

/// The graph files shipped with rasl, by name: what `@include "rasl:<name>";` reads. Python
/// ships them as package data (`src/rasl/config/shipped/`); the Rust port compiles the same
/// files in.
pub const SHIPPED: &[(&str, &str)] = &[(
    "palette",
    include_str!("../../../src/rasl/config/shipped/palette.conf"),
)];

/// The name a config given as text has in error messages.
pub const TEXT_PATH: &str = "config";

static SHIPPED_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-z0-9_-]+\z").expect("valid pattern"));

/// Loading a config file failed.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// The file does not exist (Python's `FileNotFoundError`).
    #[error("Config file not found: {0}")]
    NotFound(String),
    /// knobly could not read the root file.
    #[error("{0}")]
    Read(String),
    /// knobly or rasl found a problem in the files.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// The resolved path of the shipped file `name` (`rasl:palette.conf`).
pub fn shipped_path(name: &str) -> String {
    format!("{SHIPPED_PREFIX}{name}.conf")
}

/// Whether `resolved_path` is a shipped graph file, which rasl never writes.
pub fn is_shipped(resolved_path: &str) -> bool {
    resolved_path.starts_with(SHIPPED_PREFIX)
}

/// How an `@include` names the shipped file at `resolved_path`: `rasl:<name>`.
pub fn shipped_spec(resolved_path: &str) -> String {
    resolved_path
        .strip_suffix(".conf")
        .unwrap_or(resolved_path)
        .to_string()
}

struct ShippedSource {
    inner: Arc<dyn DocumentSource>,
    files: BTreeMap<String, String>,
}

impl DocumentSource for ShippedSource {
    fn resolve(&self, spec: &str, context: &LoadContext) -> Result<Vec<String>, PortError> {
        let Some(name) = spec.strip_prefix(SHIPPED_PREFIX) else {
            if is_shipped(context.parent_path()) {
                // A shipped file has no folder to read beside it: knobly would join the spec
                // to the working directory
                return Err(PortError(format!(
                    "a shipped graph file includes only other shipped files, as {SHIPPED_PREFIX}<name>; \
                     it cannot include '{spec}'"
                )));
            }
            return self.inner.resolve(spec, context);
        };
        if !SHIPPED_NAME.is_match(name) {
            return Err(PortError(format!(
                "a shipped graph file is named {SHIPPED_PREFIX}<name>: lower-case letters, digits, _ and -, \
                 with no suffix, folder or glob"
            )));
        }
        let path = shipped_path(name);
        Ok(if self.files.contains_key(&path) {
            vec![path]
        } else {
            Vec::new()
        })
    }

    fn read(&self, resolved_path: &str) -> Result<String, PortError> {
        match self.files.get(resolved_path) {
            Some(text) => Ok(text.clone()),
            None => self.inner.read(resolved_path),
        }
    }
}

/// `inner`, with the path specs `rasl:<name>` resolved to the shipped graph files.
///
/// A spec after the prefix that is a plain file name (lower-case letters, digits, `_` and
/// `-`) resolves to the shipped file of that name, or to nothing when there is none (knobly's
/// E3001 at the `@include`). Any other spelling (a suffix, a folder, a glob, capitals) is
/// refused (E3004), so a glob never loads the config without it. Every other spec goes to
/// `inner` unchanged.
pub fn shipped_source(
    inner: Arc<dyn DocumentSource>,
    shipped: &[(&str, &str)],
) -> Arc<dyn DocumentSource> {
    Arc::new(ShippedSource {
        inner,
        files: shipped
            .iter()
            .map(|(name, text)| (shipped_path(name), text.to_string()))
            .collect(),
    })
}

fn processor(source: Arc<dyn DocumentSource>) -> Processor {
    processor_with(source, SHIPPED)
}

fn processor_with(source: Arc<dyn DocumentSource>, shipped: &[(&str, &str)]) -> Processor {
    Processor::new(
        shipped_source(source, shipped),
        vec![knobly::extensions::include()],
    )
}

/// Whether `code` is a program's own diagnostic code, `<namespace>/<name>` (knobly's program
/// code pattern; Python's knobly refuses any other code a program places).
pub fn is_program_code(code: &str) -> bool {
    knobly::shared::is_program_code(code)
}

/// Load a config file, and every file it includes (shipped ones too), as a rendered tree.
///
/// # Errors
/// [`LoadError::NotFound`] if the file does not exist, [`LoadError::Config`] for a problem
/// knobly finds in the files, [`LoadError::Read`] if knobly cannot read the root file.
pub fn load_document(path: impl AsRef<Path>) -> Result<Rendered, LoadError> {
    load_files(path.as_ref()).into_tree()
}

/// Config texts in memory, by path, loaded from `root` (its `@include` lines read the others):
/// for tests, and for a config that is not on disk.
///
/// # Errors
/// [`LoadError::Config`] for a problem in the texts, [`LoadError::Read`] if `root` is not one of them.
pub fn load_texts(files: &[(&str, &str)], root: &str) -> Result<Rendered, LoadError> {
    load_texts_with_shipped(files, root, SHIPPED)
}

/// [`load_texts`] with `shipped` in place of rasl's own shipped files ([`SHIPPED`]): for
/// tests of the `rasl:` includes, which hold apart from the files rasl ships.
///
/// # Errors
/// As [`load_texts`].
pub fn load_texts_with_shipped(
    files: &[(&str, &str)],
    root: &str,
    shipped: &[(&str, &str)],
) -> Result<Rendered, LoadError> {
    texts_load(files, root, shipped).into_tree()
}

fn texts_load(files: &[(&str, &str)], root: &str, shipped: &[(&str, &str)]) -> Load {
    let map: BTreeMap<String, String> = files
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
    load_with(
        processor_with(memory_source(Arc::new(RwLock::new(map))), shipped),
        root,
    )
}

/// One load of `root` through `processor`: knobly reads the files, rasl converts and checks
/// the tree. A root knobly cannot read gives [`Load::Unreadable`].
fn load_with(processor: Processor, root: &str) -> Load {
    let graph = match processor.load(root) {
        Ok(graph) => graph,
        Err(e) => {
            return Load::Unreadable {
                error: ReadError::Read(e.to_string()),
                paths: vec![PathBuf::from(root)],
            }
        }
    };
    let tree = convert(&knobly::rendered::render(&graph), root);
    let version = FilesVersion::of(tree.documents());
    let paths = tree
        .documents()
        .iter()
        .map(|d| PathBuf::from(&d.path))
        .collect();
    Load::Loaded {
        version,
        tree: check_rendered(tree),
        paths,
    }
}

/// Parse config text as a rendered tree, named [`TEXT_PATH`] in messages. An `@include` in it
/// finds no file but a shipped one.
///
/// # Errors
/// [`ConfigError`] if knobly finds a problem in the text.
pub fn parse_document(text: &str) -> Result<Rendered, ConfigError> {
    match load_texts(&[(TEXT_PATH, text)], TEXT_PATH) {
        Ok(tree) => Ok(tree),
        Err(LoadError::Config(error)) => Err(error),
        Err(other) => Err(ConfigError::new(other.to_string(), 0, None)),
    }
}

/// Byte positions to character positions, per file, each file indexed once by line so a
/// position costs the length of its line, not of the file before it.
struct Columns<'a> {
    files: BTreeMap<&'a str, Lines<'a>>,
}

/// One file's text and where each of its lines starts, as (byte, character) offsets.
struct Lines<'a> {
    text: &'a str,
    starts: Vec<(usize, usize)>,
}

impl<'a> Lines<'a> {
    /// `text` indexed by line: linear in its length.
    fn of(text: &'a str) -> Self {
        let mut starts = vec![(0, 0)];
        for (chars, (byte, c)) in text.char_indices().enumerate() {
            if c == '\n' {
                starts.push((byte + 1, chars + 1));
            }
        }
        Self { text, starts }
    }
}

impl<'a> Columns<'a> {
    /// The files `texts`, by path, each indexed once.
    fn of(texts: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self {
            files: texts
                .into_iter()
                .map(|(path, text)| (path, Lines::of(text)))
                .collect(),
        }
    }

    fn position(&self, path: &str, at: SourcePosition) -> Position {
        let Some(Lines { text, starts }) = self.files.get(path) else {
            return Position {
                offset: at.offset(),
                line: at.line(),
                column: at.column(),
            };
        };
        let offset = at.offset().min(text.len());
        let line_start = offset.saturating_sub(at.column());
        // A byte position inside a character (never expected from knobly) counts as the
        // character's start, so a placed error stays placed rather than aborting a load
        let start_of = |mut at: usize| {
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        let chars = |range: std::ops::Range<usize>| {
            text[start_of(range.start)..start_of(range.end)]
                .chars()
                .count()
        };
        // The indexed line start at or before the position's line start
        let (byte, before) = starts[starts.partition_point(|(b, _)| *b <= line_start) - 1];
        Position {
            offset: before + chars(byte..offset),
            line: at.line(),
            column: chars(line_start..offset),
        }
    }

    fn span(&self, path: &str, span: SourceSpan) -> Span {
        Span {
            start: self.position(path, span.start()),
            end: self.position(path, span.end()),
        }
    }

    fn place(&self, place: &KPlace) -> Place {
        let path = place.resolved_path();
        Place::File {
            path: path.to_string(),
            span: self.span(path, place.span()),
        }
    }

    fn place_or_override(&self, place: &PlaceOrOverride) -> Place {
        match place {
            PlaceOrOverride::Place(p) => self.place(p),
            PlaceOrOverride::Override(o) => Place::Override {
                variable: o.variable().to_string(),
            },
        }
    }

    fn steps(&self, via: &[KStep]) -> Vec<Step> {
        via.iter()
            .map(|step| Step {
                kind: match step.kind() {
                    KStepKind::Variable => StepKind::Variable,
                    KStepKind::Use => StepKind::Use,
                    KStepKind::Extension => StepKind::Extension,
                },
                name: step.name().to_string(),
                place: self.place(step.place()),
            })
            .collect()
    }

    fn value(&self, value: &ExpandedValue) -> Value {
        let kind = match value.kind() {
            KValueKind::String => ValueKind::String(value.string().unwrap_or_default()),
            KValueKind::List => {
                ValueKind::List(value.items().iter().map(|v| self.value(v)).collect())
            }
            KValueKind::Slice | KValueKind::Index => match value.slice() {
                Ok(knobly::written::SliceOrIndex::Slice { name, start, end }) => {
                    ValueKind::Slice { name, start, end }
                }
                Ok(knobly::written::SliceOrIndex::Index { name, index }) => {
                    ValueKind::Index { name, index }
                }
                Err(_) => ValueKind::Word,
            },
            _ => ValueKind::Word,
        };
        Value {
            kind,
            text: value.text().to_string(),
            origin: Origin {
                place: self.place_or_override(value.origin().place()),
                via: self.steps(value.origin().via()),
            },
        }
    }

    fn directive(&self, directive: &knobly::rendered::Directive) -> NewDirective {
        NewDirective {
            name: directive.name().to_string(),
            values: directive.values().iter().map(|v| self.value(v)).collect(),
            block: directive
                .block()
                .map(|block| block.iter().map(|d| self.directive(&d)).collect()),
            origin: Origin {
                place: self.place(directive.origin().place()),
                via: self.steps(directive.origin().via()),
            },
        }
    }
}

/// knobly's rendered tree as rasl's own.
fn convert(tree: &knobly::rendered::Rendered, root: &str) -> Rendered {
    let documents: Vec<Document> = tree
        .graph()
        .documents()
        .iter()
        .map(|d| Document {
            path: d.resolved_path().to_string(),
            text: d.text().to_string(),
        })
        .collect();
    let columns = Columns::of(documents.iter().map(|d| (d.path.as_str(), d.text.as_str())));
    let diagnostics = tree
        .diagnostics()
        .iter()
        .map(|d| Diagnostic {
            code: d.code().to_string(),
            severity: match d.severity() {
                knobly::Severity::Warning => Severity::Warning,
                _ => Severity::Error,
            },
            message: d.message().to_string(),
            place: columns.place(d.place()),
            via: columns.steps(d.via()),
        })
        .collect();
    let origin = Origin {
        place: columns.place(tree.origin().place()),
        via: columns.steps(tree.origin().via()),
    };
    let top = tree.block().iter().map(|d| columns.directive(&d)).collect();
    Rendered::new(
        root.to_string(),
        documents.clone(),
        origin,
        top,
        diagnostics,
    )
}

/// A fingerprint of the saved files one load read: every file, by path and text (Python's
/// `rasl.config.locks.version_of`). Equal for two loads of the same texts.
///
/// Made only by a load ([`load_files`], [`Load::of_texts`]), never from a client's text:
/// a version a client sends back is a plain string, compared with [`FilesVersion::as_str`].
/// Until knobly's own version lands (editor slice 3e) it is the sha-256 Python computes, as
/// 64 lower-case hex digits; then it is knobly's `graph.version`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FilesVersion(Arc<str>);

impl FilesVersion {
    /// The version as text, as the API sends it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The version of `documents`, in load order: each path, a NUL, its text, a NUL.
    fn of(documents: &[Document]) -> Self {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        let mut digest = Sha256::new();
        for document in documents {
            digest.update(document.path.as_bytes());
            digest.update(b"\0");
            digest.update(document.text.as_bytes());
            digest.update(b"\0");
        }
        let mut hex = String::with_capacity(64);
        for byte in digest.finalize() {
            let _ = write!(hex, "{byte:02x}");
        }
        Self(Arc::from(hex))
    }
}

impl std::fmt::Display for FilesVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why no load happened: the root file could not be read at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// The root file does not exist.
    #[error("Config file not found: {0}")]
    NotFound(String),
    /// knobly could not read it (mid-rename, a permission, the share gone).
    #[error("{0}")]
    Read(String),
}

impl From<ReadError> for LoadError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::NotFound(path) => LoadError::NotFound(path),
            ReadError::Read(message) => LoadError::Read(message),
        }
    }
}

/// One load of a config's files, as knobly's watch hands it over (`WatchEvent`, editor
/// slice 3e); until then made by [`load_files`].
#[derive(Debug, Clone)]
pub enum Load {
    /// knobly read the files. `tree` is `Err` when it or rasl found a problem in them: the
    /// files still have a version.
    Loaded {
        /// What was read.
        version: FilesVersion,
        /// The rendered config, or the problem placed in the files.
        tree: Result<Rendered, ConfigError>,
        /// Every file the load read, broken ones included (a shipped file by its `rasl:`
        /// name, which no file on disk has): what to watch next.
        paths: Vec<PathBuf>,
    },
    /// The root file could not be read: no version.
    Unreadable {
        /// Why.
        error: ReadError,
        /// What to watch next: the root file.
        paths: Vec<PathBuf>,
    },
}

impl Load {
    /// A load of config texts in memory, by path, from `root` (its `@include` lines read
    /// the others): for tests, and for a config that is not on disk. A `root` that is not
    /// one of them is [`Load::Unreadable`].
    pub fn of_texts(files: &[(&str, &str)], root: &str) -> Load {
        texts_load(files, root, SHIPPED)
    }

    /// The files the load read, or the root file when it read none.
    pub(crate) fn paths(&self) -> &[PathBuf] {
        match self {
            Load::Loaded { paths, .. } | Load::Unreadable { paths, .. } => paths,
        }
    }

    /// The rendered config, or why there is none.
    fn into_tree(self) -> Result<Rendered, LoadError> {
        match self {
            Load::Loaded { tree, .. } => Ok(tree?),
            Load::Unreadable { error, .. } => Err(error.into()),
        }
    }
}

/// Load the config at `path` and every file it includes (shipped ones too), with their
/// version. Blocking file I/O: run it off the runtime's worker threads (`spawn_blocking`).
pub fn load_files(path: &Path) -> Load {
    if !path.exists() {
        return Load::Unreadable {
            error: ReadError::NotFound(path.display().to_string()),
            paths: vec![path.to_path_buf()],
        };
    }
    load_with(
        processor(knobly::files::file_source()),
        &path.to_string_lossy(),
    )
}
