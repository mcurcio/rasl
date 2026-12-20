//! A rendered config: the directives knobly gives back once variables, snippets and included
//! files are worked out. The data half of Python's `rasl.config.document`.
//!
//! This is rasl's own model of knobly's rendered layer (`knobly.rendered`), so the rest of the
//! crate never names knobly: a loader fills it (today the JSON bridge, [`crate::bridge`]; the
//! knobly Rust binding once it lands) and everything after reads only these types.
//!
//! The tree is an arena: a [`Rendered`] owns every directive, and a [`Directive`] is a cheap
//! `Copy` handle into it (the tree and an index), so a directive's `parent` is as cheap to
//! follow as its block.

use std::fmt;

/// A position in a file: 0-based line and column (characters), and the offset from the
/// file's start (characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Deserialize)]
pub struct Position {
    /// Characters from the start of the file.
    pub offset: usize,
    /// 0-based line.
    pub line: usize,
    /// 0-based column, in characters.
    pub column: usize,
}

/// A run of a file's text, `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Deserialize)]
pub struct Span {
    /// Where it starts.
    pub start: Position,
    /// Where it ends (exclusive).
    pub end: Position,
}

/// Where something is written: a span of a file, or a variable given on the command line
/// (knobly's `Override`), which is written in no file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Place {
    /// A span of a file.
    File {
        /// The file's identity, as the document source gave it.
        path: String,
        /// Where in the file.
        span: Span,
    },
    /// A variable's value given from outside the files.
    Override {
        /// The variable's name, without `$`.
        variable: String,
    },
}

impl Place {
    /// The file's path, or `None` for an override.
    pub fn path(&self) -> Option<&str> {
        match self {
            Place::File { path, .. } => Some(path),
            Place::Override { .. } => None,
        }
    }

    /// The span in the file, or `None` for an override.
    pub fn span(&self) -> Option<Span> {
        match self {
            Place::File { span, .. } => Some(*span),
            Place::Override { .. } => None,
        }
    }
}

impl fmt::Display for Place {
    /// knobly's text: `path:line:column` (1-based), or `override <variable>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::File { path, span } => {
                write!(
                    f,
                    "{path}:{}:{}",
                    span.start.line + 1,
                    span.start.column + 1
                )
            }
            Place::Override { variable } => write!(f, "override {variable}"),
        }
    }
}

/// What kind of step brought text to where it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepKind {
    /// A `$variable` replaced by its value.
    Variable,
    /// A `@use` of a snippet.
    Use,
    /// An extension directive, such as `@include`.
    Extension,
}

impl StepKind {
    /// knobly's name for the kind (`variable`, `use`, `extension`).
    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Variable => "variable",
            StepKind::Use => "use",
            StepKind::Extension => "extension",
        }
    }
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One step on the way to a line: a variable replaced, a `@use` of a snippet, or an
/// `@include` of a file (knobly's `Step`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Step {
    /// What the step is.
    pub kind: StepKind,
    /// The variable (without `$`), snippet or extension directive's name.
    pub name: String,
    /// Where the reference is written: the `$name` token, the `@use` keyword, the
    /// `@include` token.
    pub place: Place,
}

impl fmt::Display for Step {
    /// knobly's text: `<kind> <name> at <place>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} at {}", self.kind, self.name, self.place)
    }
}

/// Where a directive or a value is written, and the steps that brought it to where it is
/// read, innermost first.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    /// Where it is written.
    pub place: Place,
    /// The variables, uses and extension directives that brought it here; innermost first.
    pub via: Vec<Step>,
}

/// How bad a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    /// The config does not load.
    Error,
    /// Logged; loading goes on.
    Warning,
}

/// One problem placed in the files (knobly's `LocatedDiagnostic`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    /// knobly's code (`E3001`) or rasl's (`rasl/<name>`).
    pub code: String,
    /// How bad it is.
    pub severity: Severity,
    /// For people.
    pub message: String,
    /// Where it is.
    pub place: Place,
    /// The steps that brought the text to `place`'s reader; innermost first.
    pub via: Vec<Step>,
}

impl fmt::Display for Diagnostic {
    /// knobly's text: `<place>: <code>: <message>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.place, self.code, self.message)
    }
}

/// What a value is (knobly's expanded value kinds).
#[derive(Debug, Clone, PartialEq)]
pub enum ValueKind {
    /// A bare word: its text.
    Word,
    /// A quoted string, with its decoded text.
    String(String),
    /// A list of values.
    List(Vec<Value>),
    /// A slice of a name: `leds[0~3]`, either end left out.
    Slice {
        /// The name sliced.
        name: String,
        /// First element, or `None` when left out.
        start: Option<i64>,
        /// Element after the last, or `None` when left out.
        end: Option<i64>,
    },
    /// An index of a name: `leds[3]`.
    Index {
        /// The name indexed.
        name: String,
        /// The index.
        index: i64,
    },
}

/// One value of a directive (knobly's `ExpandedValue`).
#[derive(Debug, Clone, PartialEq)]
pub struct Value {
    /// What it is.
    pub kind: ValueKind,
    /// Its canonical text (a string keeps its quotes, a list its brackets, a slice is
    /// written `name[a~b]`).
    pub text: String,
    /// Where it is written.
    pub origin: Origin,
}

/// One file the config read, and its text as loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The file's identity (its resolved path).
    pub path: String,
    /// Its text.
    pub text: String,
}

/// The index of a directive in its [`Rendered`].
pub type DirectiveId = usize;

#[derive(Debug, Clone)]
pub(crate) struct DirectiveData {
    pub(crate) name: String,
    pub(crate) values: Vec<Value>,
    pub(crate) block: Option<Vec<DirectiveId>>,
    pub(crate) parent: Option<DirectiveId>,
    pub(crate) origin: Origin,
}

/// A loaded config: its top-level directives, every file it read, and what knobly found
/// wrong (knobly's `rendered.Rendered`).
#[derive(Debug, Clone)]
pub struct Rendered {
    pub(crate) root: String,
    pub(crate) documents: Vec<Document>,
    pub(crate) origin: Origin,
    pub(crate) directives: Vec<DirectiveData>,
    pub(crate) top: Vec<DirectiveId>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl Rendered {
    /// The path of the root file as it was given.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Every file the config read, in load order.
    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    /// The text of the file at `path`, if the config read it.
    pub fn document_text(&self, path: &str) -> Option<&str> {
        self.documents
            .iter()
            .find(|d| d.path == path)
            .map(|d| d.text.as_str())
    }

    /// Where the config as a whole is placed (the start of the root file).
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The top-level directives.
    pub fn block(&self) -> Block<'_> {
        Block {
            tree: self,
            ids: &self.top,
        }
    }

    /// Everything knobly found, errors and warnings, in its order.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The directive with index `id`.
    ///
    /// # Panics
    /// If `id` is not a directive of this tree.
    pub fn directive(&self, id: DirectiveId) -> Directive<'_> {
        assert!(id < self.directives.len(), "no directive {id}");
        Directive { tree: self, id }
    }

    /// A tree from its parts. Directives are given nested; their parents and ids are set here.
    pub fn new(
        root: String,
        documents: Vec<Document>,
        origin: Origin,
        top: Vec<NewDirective>,
        diagnostics: Vec<Diagnostic>,
    ) -> Self {
        let mut tree = Rendered {
            root,
            documents,
            origin,
            directives: Vec::new(),
            top: Vec::new(),
            diagnostics,
        };
        let mut ids = Vec::with_capacity(top.len());
        for directive in top {
            ids.push(tree.push(directive, None));
        }
        tree.top = ids;
        tree
    }

    fn push(&mut self, directive: NewDirective, parent: Option<DirectiveId>) -> DirectiveId {
        let id = self.directives.len();
        self.directives.push(DirectiveData {
            name: directive.name,
            values: directive.values,
            block: None,
            parent,
            origin: directive.origin,
        });
        if let Some(children) = directive.block {
            let mut ids = Vec::with_capacity(children.len());
            for child in children {
                ids.push(self.push(child, Some(id)));
            }
            self.directives[id].block = Some(ids);
        }
        id
    }
}

/// A directive as given to [`Rendered::new`]: nested, before it has an id.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDirective {
    /// Its keyword.
    pub name: String,
    /// Its values.
    pub values: Vec<Value>,
    /// Its block, or `None` without one.
    pub block: Option<Vec<NewDirective>>,
    /// Where it is written.
    pub origin: Origin,
}

/// A directive of a loaded config (knobly's `rendered.Directive`): its name, values, block
/// and where it is written. A handle into its [`Rendered`]; two are equal when they are the
/// same directive of the same tree.
#[derive(Clone, Copy)]
pub struct Directive<'t> {
    tree: &'t Rendered,
    id: DirectiveId,
}

impl<'t> Directive<'t> {
    fn data(&self) -> &'t DirectiveData {
        &self.tree.directives[self.id]
    }

    /// Its index in its tree.
    pub fn id(&self) -> DirectiveId {
        self.id
    }

    /// The tree it belongs to.
    pub fn tree(&self) -> &'t Rendered {
        self.tree
    }

    /// Its keyword.
    pub fn name(&self) -> &'t str {
        &self.data().name
    }

    /// Its values.
    pub fn values(&self) -> &'t [Value] {
        &self.data().values
    }

    /// Its block, or `None` without one (an empty block is `Some`).
    pub fn block(&self) -> Option<Block<'t>> {
        self.data().block.as_ref().map(|ids| Block {
            tree: self.tree,
            ids,
        })
    }

    /// The directive whose block holds it, or `None` at the top level.
    pub fn parent(&self) -> Option<Directive<'t>> {
        self.data().parent.map(|id| Directive {
            tree: self.tree,
            id,
        })
    }

    /// Where it is written.
    pub fn origin(&self) -> &'t Origin {
        &self.data().origin
    }
}

impl PartialEq for Directive<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.id == other.id
    }
}

impl Eq for Directive<'_> {}

impl std::hash::Hash for Directive<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for Directive<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Directive({:?} at {})", self.name(), self.origin().place)
    }
}

/// The directives of a block, in order.
#[derive(Clone, Copy)]
pub struct Block<'t> {
    tree: &'t Rendered,
    ids: &'t [DirectiveId],
}

impl<'t> Block<'t> {
    /// How many directives it holds.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Its directives, in order.
    pub fn iter(&self) -> impl Iterator<Item = Directive<'t>> + 't {
        let tree = self.tree;
        self.ids.iter().map(move |&id| Directive { tree, id })
    }

    /// Its directives named `name`, in order.
    pub fn directives(&self, name: &'t str) -> impl Iterator<Item = Directive<'t>> + 't {
        self.iter().filter(move |d| d.name() == name)
    }

    /// The directive at `index`.
    pub fn get(&self, index: usize) -> Option<Directive<'t>> {
        self.ids.get(index).map(|&id| Directive {
            tree: self.tree,
            id,
        })
    }
}

impl fmt::Debug for Block<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
