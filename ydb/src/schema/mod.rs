//! YANG schemas from `.yang` files.
//!
//! [`SchemaSet`] loads modules (with their imports and includes from search
//! paths), compiles them into a tree of [`SNode`]s, and checks data against
//! it. Attached to a [`Ydb`](crate::Ydb) with
//! [`Ydb::load_yang`](crate::Ydb::load_yang), it:
//!
//! * rejects writes that do not fit the schema (unknown nodes in strict mode,
//!   wrong node kinds, leaf values outside their type: range, length,
//!   pattern, enumeration, bits, union, identityref, leafref target type),
//! * turns lists and leaf-lists into keyed `!ydb!list` / `!ydb!leaf-list`
//!   storage automatically, so `[key=value]` paths work without tags,
//! * answers reads of missing leaves with their `default`,
//! * checks the whole tree on demand ([`Ydb::validate`](crate::Ydb::validate)):
//!   `mandatory`, `min-elements`/`max-elements`, `unique`, one case per
//!   `choice`, leafref targets that must exist, `must` and `when`
//!   (XPath 1.0, RFC 7950 §6.4),
//! * prints a pyang-style tree ([`SchemaSet::tree`]).
//!
//! Not supported: deviations other than `not-supported`.

mod cbor;
mod compile;
mod data;
mod edit_tree;
pub(crate) mod json;
pub mod parse;
mod status;
mod subset;
mod tree;
pub mod types;
mod version;
mod xml;
pub use cbor::Cbor;
pub(crate) mod xtree;
pub use xtree::XValue;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::path::{Path, Seg};
pub use data::Issue;
use parse::Stmt;
pub use types::{QName, Type};

/// A compiled schema node.
#[derive(Clone, Debug)]
pub struct SNode {
    /// Node name (without prefix).
    pub name: String,
    /// Module whose namespace the node is in.
    pub module: String,
    /// What the node is.
    pub kind: SKind,
    /// `config true` (configuration) or `false` (state data), as it applies
    /// to this node: its own `config` statement, or the one it inherits.
    pub config: bool,
    /// The `config` statement of this node itself, if it has one. A child
    /// without one follows its parent when a deviation changes the parent.
    pub own_config: Option<bool>,
    /// Child schema nodes (data nodes, cases, input/output).
    pub children: Vec<SNode>,
    /// Has a `when` condition (own, or inherited from `uses`/`augment`).
    pub when: bool,
    /// Number of `must` constraints.
    pub must: usize,
    /// The `when` conditions, parsed (RFC 7950 §7.21.5).
    pub whens: Vec<Condition>,
    /// The `must` constraints, parsed (RFC 7950 §7.5.3).
    pub musts: Vec<Condition>,
    /// `description`.
    pub description: Option<String>,
    /// `status` (RFC 7950 §7.21.2). An obsolete node stays in the schema.
    pub status: Status,
}

/// The `status` of a definition (RFC 7950 §7.21.2), from the highest to the lowest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Current and valid (the default).
    #[default]
    Current,
    /// Obsolete, but it can be implemented for interoperability.
    Deprecated,
    /// Obsolete. It is not to be implemented.
    Obsolete,
}

impl Status {
    /// The status of the argument of a `status` statement. Another argument is
    /// `Current`.
    pub fn parse(arg: &str) -> Status {
        match arg {
            "deprecated" => Status::Deprecated,
            "obsolete" => Status::Obsolete,
            _ => Status::Current,
        }
    }

    /// The keyword of the status.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Current => "current",
            Status::Deprecated => "deprecated",
            Status::Obsolete => "obsolete",
        }
    }
}

/// An XPath expression of a `when` or `must` statement, parsed when the module
/// is loaded, with what is needed to evaluate it (RFC 7950 §6.4.1).
#[derive(Clone, Debug)]
pub struct Condition {
    /// The expression as written.
    pub source: String,
    /// Module the statement is written in. Its imports give the prefixes.
    pub module: String,
    /// Prefix → module name, for the module the statement is written in
    /// (its own prefix included).
    pub prefixes: Arc<HashMap<String, String>>,
    /// `when` of an `augment`, `uses`, `choice` or `case`: the context node is
    /// the parent data node of the instance, not the instance (§7.21.5).
    pub on_parent: bool,
    /// `error-message` of a `must`.
    pub message: Option<String>,
    /// `error-app-tag` of a `must`.
    pub app_tag: Option<String>,
    pub(crate) expr: crate::xpath::Xpath,
    /// Names the statement the condition was written in; its copies on the nodes
    /// that statement adds keep it (§7.21.5 removes those nodes while it is evaluated).
    pub(crate) id: usize,
}

/// A new id for a [`Condition`].
pub(crate) fn next_condition_id() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Kind of a schema node.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub enum SKind {
    Container {
        presence: bool,
    },
    List {
        keys: Vec<String>,
        user_ordered: bool,
        min: u64,
        max: Option<u64>,
        unique: Vec<Vec<String>>,
    },
    LeafList {
        ty: Type,
        user_ordered: bool,
        /// The module is of YANG 1.1. See [`SNode::repeats`].
        yang_1_1: bool,
        min: u64,
        max: Option<u64>,
        defaults: Vec<String>,
    },
    Leaf {
        ty: Type,
        default: Option<String>,
        mandatory: bool,
    },
    Choice {
        default: Option<String>,
        mandatory: bool,
    },
    Case,
    Anydata,
    Rpc,
    Action,
    Input,
    Output,
    Notification,
}

impl SNode {
    /// True for nodes that can appear in a data tree (not choice, case,
    /// operations or notifications).
    pub fn is_data(&self) -> bool {
        matches!(
            self.kind,
            SKind::Container { .. }
                | SKind::List { .. }
                | SKind::LeafList { .. }
                | SKind::Leaf { .. }
                | SKind::Anydata
        )
    }

    /// A leaf-list that can have a value more than one time: YANG 1.1 allows it for data that
    /// is not configuration (RFC 7950 §7.7).
    pub fn repeats(&self) -> bool {
        !self.config && matches!(self.kind, SKind::LeafList { yang_1_1: true, .. })
    }

    /// The data child called `name` (`module:name` also accepted), looking
    /// through choices and cases.
    pub fn data_child(&self, name: &str) -> Option<&SNode> {
        data_child(&self.children, name)
    }
}

/// Find a data node by name among `nodes`, looking through choice/case.
pub(crate) fn data_child<'a>(nodes: &'a [SNode], name: &str) -> Option<&'a SNode> {
    let (module, local) = match name.split_once(':') {
        Some((m, l)) => (Some(m), l),
        None => (None, name),
    };
    for n in nodes {
        match n.kind {
            SKind::Choice { .. } | SKind::Case => {
                if let Some(f) = data_child(&n.children, name) {
                    return Some(f);
                }
            }
            _ if !n.is_data() => {}
            _ if n.name == local && module.is_none_or(|m| m == n.module) => return Some(n),
            _ => {}
        }
    }
    None
}

/// The YANG language version a module is written in (`yang-version`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum YangVersion {
    /// YANG 1.0 (RFC 6020): `yang-version 1`, or no `yang-version` at all.
    V1,
    /// YANG 1.1 (RFC 7950): `yang-version 1.1`.
    V11,
}

impl YangVersion {
    /// Parse the argument of `yang-version`; `None` if it is neither `1` nor `1.1`.
    pub fn parse(s: &str) -> Option<YangVersion> {
        match s {
            "1" => Some(YangVersion::V1),
            "1.1" => Some(YangVersion::V11),
            _ => None,
        }
    }
}

/// A `feature` of a loaded module and whether it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureInfo {
    /// Module that defines the feature.
    pub module: String,
    /// Feature name.
    pub name: String,
    /// On when the caller chose it (all features are on by default) and its own
    /// `if-feature` conditions hold.
    pub enabled: bool,
}

/// Facts about a loaded module. Only the crate makes it, so a new field does not break
/// other code.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ModuleInfo {
    /// Module name.
    pub name: String,
    /// Prefix the module declares.
    pub prefix: String,
    /// XML namespace.
    pub namespace: String,
    /// Latest `revision`.
    pub revision: Option<String>,
    /// Language version from `yang-version` (1.0 when absent or not understood).
    pub version: YangVersion,
    /// The file it was loaded from. For a text of [`SchemaSet::add_text`], the name that a
    /// file of the text would have (`name.yang` or `name@revision.yang`), without a directory.
    pub file: PathBuf,
    /// The submodules that it includes, with their newest revision, sorted by name.
    pub submodules: Vec<(String, Option<String>)>,
    /// The other loaded modules that deviate it (RFC 8525 §3), sorted.
    pub deviations: Vec<String>,
    /// It was named by `load_file` or `load_module`, not only imported (RFC 7950 §5.6.5).
    pub implemented: bool,
}

pub(crate) struct Source {
    pub stmt: Stmt,
    pub file: PathBuf,
    /// The text that was parsed, without a change.
    pub text: String,
    /// Version-dependent lexical facts (see `parse::LexNote`).
    pub notes: Vec<parse::LexNote>,
}

/// The text of a loaded module or submodule ([`SchemaSet::module_texts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleSource<'a> {
    /// The name of the module or the submodule.
    pub name: &'a str,
    /// Its newest `revision`.
    pub revision: Option<&'a str>,
    /// It is a submodule.
    pub submodule: bool,
    /// The text that was loaded, without a change.
    pub text: &'a str,
}

/// A text that [`SchemaSet::add_text`] got. It is loaded when a load needs it.
struct Given {
    name: String,
    /// The newest revision, or "" (as a file name without `@`).
    revision: String,
    text: String,
}

/// Where a module comes from: a file, or a given text (an index in `given`).
enum Origin {
    File(PathBuf),
    Text(usize),
}

/// The revision in the name of a file `name@revision.yang`, or "".
fn revision_of(file: &FsPath) -> &str {
    file.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split_once('@'))
        .map_or("", |(_, r)| r)
}

/// The newest `revision` of a module or a submodule statement.
fn newest_revision(stmt: &Stmt) -> Option<&str> {
    stmt.subs_with("revision").map(Stmt::arg).max()
}

/// The `module` or `submodule` statement of a parsed text, with the lexical notes.
fn module_stmt(text: &str, origin: &str) -> Result<(Stmt, Vec<parse::LexNote>)> {
    let (mut stmts, notes) = parse::parse_with_notes(text, origin)?;
    let idx = stmts
        .iter()
        .position(|s| s.keyword == "module" || s.keyword == "submodule")
        .ok_or_else(|| Error::Schema {
            file: origin.to_owned(),
            line: 0,
            msg: "no module or submodule statement".into(),
        })?;
    Ok((stmts.swap_remove(idx), notes))
}

/// Where a data path lands in the schema.
#[derive(Clone, Copy, Debug)]
pub enum Found<'a> {
    /// The data tree root.
    Root,
    /// A data node (container, list as a whole, leaf-list as a whole, leaf).
    Node(&'a SNode),
    /// An entry of a list.
    Entry(&'a SNode),
    /// A value of a leaf-list.
    Value(&'a SNode),
    /// Somewhere inside an anydata node.
    Any(&'a SNode),
}

/// What kind of problem a [`Warning`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WarningKind {
    /// A `uses` names a grouping that does not exist.
    UnknownGrouping,
    /// A grouping uses itself, directly or through other groupings.
    RecursiveGrouping,
    /// Groupings nest too deeply (more than 64 levels without repeating).
    GroupingTooDeep,
    /// A `refine` target is not in the grouping.
    RefineTargetNotFound,
    /// An `augment` target does not exist.
    AugmentTargetNotFound,
    /// A `type` names an unknown type; it is treated as `string`.
    UnknownType,
    /// The XPath expression of a `when` or `must` does not parse; the
    /// condition is dropped.
    InvalidXPath,
    /// A `range` or `length` restriction cannot be parsed and is dropped.
    InvalidRestriction,
    /// A `pattern` cannot be expressed as a Rust regex and is not checked.
    PatternNotEnforced,
    /// A `deviation` target does not exist.
    DeviationTargetNotFound,
    /// A substatement of a `deviate` that ydb-rs does not apply (an extension) is
    /// ignored.
    DeviationIgnored,
    /// A `deviate add`, `replace` or `delete` breaks a rule of RFC 7950 §7.20.3.2:
    /// `add` of a property that the target has, `replace` of one that it does not
    /// have, `delete` with another argument, or a property that does not apply to
    /// the target. That property is not changed.
    InvalidDeviate,
    /// A definition references a definition of the same module with a lower status: a
    /// `current` one a `deprecated` or `obsolete` one, or a `deprecated` one an
    /// `obsolete` one (RFC 7950 §7.21.2).
    StatusReference,
    /// `yang-version` is neither `1` nor `1.1`; the module is read as YANG 1.0.
    InvalidYangVersion,
    /// A statement that exists only in YANG 1.1 is used in a YANG 1.0 module.
    Yang11InYang10,
    /// A name that YANG 1.0 forbids (it starts with `xml`) in a YANG 1.0 module.
    ReservedName,
    /// `when` or `if-feature` on a list key in a YANG 1.1 module.
    ConditionOnKey,
    /// A module includes a submodule of another YANG version.
    MixedVersionInclude,
    /// A YANG 1.0 module imports a YANG 1.1 module by revision.
    ImportOfNewerVersion,
    /// A derived type lists an `enum` or `bit` its base type does not have.
    EnumNotSubset,
    /// An `if-feature` names a feature that does not exist; it counts as off.
    UnknownFeature,
    /// An `if-feature` expression cannot be parsed; it counts as true.
    InvalidIfFeature,
    /// A backslash escape other than `\n`, `\t`, `\"`, `\\` in a YANG 1.1 module.
    InvalidEscape,
    /// A quote character inside an unquoted string in a YANG 1.1 module.
    QuoteInUnquoted,
    /// A control character or noncharacter in a YANG 1.1 module.
    IllegalCharacter,
    /// A chain of leafrefs comes back to its first leaf (RFC 7950 §9.9). A value of such a
    /// leaf has no type to check.
    CircularLeafref,
    /// An `import` or `include` names a `revision-date` that is not the revision loaded.
    /// A set has one revision of each module, so the loaded revision is used (RFC 7950
    /// §7.1.5 allows imports of several revisions).
    RevisionNotLoaded,
    /// A structure breaks a rule of RFC 8791 or RFC 8040 §8: its name is the name of
    /// another top-level node of the module, or a `rc:yang-data` does not give exactly
    /// one container.
    InvalidStructure,
    /// A `must` of a `sx:structure` itself is kept but not checked.
    StructureMustNotEnforced,
}

/// How much a [`Warning`] matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WarningClass {
    /// A YANG feature this crate does not implement. Nothing is lost that was
    /// not documented.
    Unsupported,
    /// A restriction that is kept in the schema but cannot be checked.
    NotEnforced,
    /// A reference that could not be resolved. The schema silently differs
    /// from the module: nodes are missing, or a type fell back to `string`.
    Unresolved,
    /// The module breaks a rule of its own YANG version. Like `Unresolved`, it
    /// fails the load unless the schema is lenient.
    Conformance,
}

impl WarningKind {
    /// The class of this kind of warning.
    pub fn class(self) -> WarningClass {
        use WarningKind::*;
        match self {
            DeviationIgnored | RevisionNotLoaded => WarningClass::Unsupported,
            PatternNotEnforced | StructureMustNotEnforced => WarningClass::NotEnforced,
            InvalidYangVersion | Yang11InYang10 | ReservedName | ConditionOnKey
            | MixedVersionInclude | ImportOfNewerVersion | EnumNotSubset | InvalidEscape
            | QuoteInUnquoted | IllegalCharacter | CircularLeafref | InvalidDeviate
            | StatusReference | InvalidStructure => WarningClass::Conformance,
            UnknownGrouping
            | RecursiveGrouping
            | GroupingTooDeep
            | RefineTargetNotFound
            | AugmentTargetNotFound
            | UnknownType
            | InvalidXPath
            | InvalidRestriction
            | UnknownFeature
            | InvalidIfFeature
            | DeviationTargetNotFound => WarningClass::Unresolved,
        }
    }
}

/// A construct that was skipped or could not be resolved while compiling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// The kind of problem.
    pub kind: WarningKind,
    /// Module the statement is in.
    pub module: String,
    /// 1-based line in the module source.
    pub line: usize,
    /// Human-readable detail.
    pub message: String,
}

impl std::fmt::Display for Warning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.module, self.line, self.message)
    }
}

/// A metadata annotation that `md:annotation` defines (RFC 7952 §3). An annotation
/// whose `if-feature` is false is not in the schema.
#[derive(Clone, Debug)]
pub struct Annotation {
    /// The module that defines it.
    pub module: String,
    /// The name of the annotation.
    pub name: String,
    /// The type of its value.
    pub ty: types::Type,
    /// `status` (RFC 7950 §7.21.2).
    pub status: Status,
    /// `description`.
    pub description: Option<String>,
}

/// The extension that defines a [`Structure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureKind {
    /// `sx:structure` (RFC 8791): the name of the structure is its top container.
    Structure,
    /// `rc:yang-data` (RFC 8040 §8): its one container is the top element.
    YangData,
}

/// A YANG data structure: `sx:structure` (RFC 8791) or `rc:yang-data` (RFC 8040 §8).
/// It is not data of the datastore. [`SchemaSet::structure_schema`] gives a schema to
/// check its data with.
#[derive(Clone, Debug)]
pub struct Structure {
    /// The module that defines it.
    pub module: String,
    /// The argument of the extension.
    pub name: String,
    /// The extension.
    pub kind: StructureKind,
    /// The nodes of its data-def statements, with those that `sx:augment-structure`
    /// adds. They are the children of the XPath document root.
    pub nodes: Vec<SNode>,
    /// `status` (RFC 8791 §4).
    pub status: Status,
    /// `description`.
    pub description: Option<String>,
    /// For `rc:yang-data`: the modules whose identities an identityref can take, the
    /// module and its imports (RFC 8040 §8).
    pub(crate) identity_modules: Option<BTreeSet<String>>,
    /// The line of the extension statement.
    pub(crate) line: usize,
}

/// A set of compiled YANG modules.
#[derive(Default)]
pub struct SchemaSet {
    search: Vec<PathBuf>,
    given: Vec<Given>,
    /// The modules that `load_file` or `load_module` named.
    implemented: BTreeSet<String>,
    sources: BTreeMap<String, Source>,
    modules: Vec<ModuleInfo>,
    roots: Vec<SNode>,
    ops: Vec<SNode>,
    annotations: Vec<Annotation>,
    structures: Vec<Structure>,
    identities: HashMap<QName, Vec<QName>>,
    prefixes: HashMap<String, String>,
    warnings: Vec<Warning>,
    features: Vec<FeatureInfo>,
    /// Features switched on per module by `set_features`; absent = all on.
    chosen: BTreeMap<String, BTreeSet<String>>,
    lenient: bool,
    journal: Vec<(String, Option<Source>)>,
}

impl std::fmt::Debug for SchemaSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchemaSet")
            .field(
                "modules",
                &self.modules.iter().map(|m| &m.name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl SchemaSet {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// The metadata annotations that the modules define (RFC 7952 §3), sorted by
    /// module and name.
    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    /// The YANG data structures that the modules define (RFC 8791, RFC 8040 §8),
    /// sorted by module and name.
    pub fn structures(&self) -> &[Structure] {
        &self.structures
    }

    /// The schema of the data of the structure `name` of `module`: its top-level
    /// nodes are the nodes of the structure, because the XPath document root is the
    /// extension statement (RFC 8791 §4, RFC 8040 §8). For `rc:yang-data`, an
    /// identityref takes only the identities of the module and its imports. Give it to
    /// a [`Ydb`](crate::Ydb) with `set_schema` to check data of the structure.
    pub fn structure_schema(&self, module: &str, name: &str) -> Option<SchemaSet> {
        let t = self
            .structures
            .iter()
            .find(|t| t.module == module && t.name == name)?;
        let identities = match &t.identity_modules {
            Some(ms) => self
                .identities
                .iter()
                .filter(|((m, _), _)| ms.contains(m))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            None => self.identities.clone(),
        };
        Some(SchemaSet {
            modules: self.modules.clone(),
            roots: t.nodes.clone(),
            annotations: self.annotations.clone(),
            identities,
            prefixes: self.prefixes.clone(),
            features: self.features.clone(),
            chosen: self.chosen.clone(),
            lenient: self.lenient,
            ..SchemaSet::default()
        })
    }

    /// The annotation `module:name`.
    pub(crate) fn annotation(&self, qname: &str) -> Option<&Annotation> {
        let (m, n) = qname.split_once(':')?;
        self.annotations
            .iter()
            .find(|a| a.module == m && a.name == n)
    }

    /// Add a directory to look for imported and included modules in.
    pub fn add_search_path(&mut self, dir: impl AsRef<FsPath>) {
        let d = dir.as_ref().to_path_buf();
        if !self.search.contains(&d) {
            self.search.push(d);
        }
    }

    /// Keep the text of a module or a submodule, and give its name. A later load finds it
    /// before the files of the search path: `load_module`, an `import` and an `include`.
    /// Nothing is compiled now. A text with the name and the revision of an earlier text
    /// replaces it.
    pub fn add_text(&mut self, text: &str) -> Result<String> {
        let (stmt, _) = module_stmt(text, "the given text")?;
        let name = stmt.arg().to_owned();
        let revision = newest_revision(&stmt).unwrap_or("").to_owned();
        self.given
            .retain(|g| !(g.name == name && g.revision == revision));
        self.given.push(Given {
            name: name.clone(),
            revision,
            text: text.to_owned(),
        });
        Ok(name)
    }

    /// The text of each loaded module and submodule, sorted by name.
    pub fn module_texts(&self) -> Vec<ModuleSource<'_>> {
        self.sources
            .iter()
            .map(|(name, src)| ModuleSource {
                name,
                revision: newest_revision(&src.stmt),
                submodule: src.stmt.keyword == "submodule",
                text: &src.text,
            })
            .collect()
    }

    /// Load a `.yang` file and everything it imports or includes, then
    /// recompile. Returns the module name. The file's directory is added to
    /// the search path.
    ///
    /// On error nothing changes: the previously loaded modules stay as they were.
    pub fn load_file(&mut self, file: impl AsRef<FsPath>) -> Result<String> {
        self.journal.clear();
        let r = self.load_file_inner(file.as_ref());
        self.finish_load(r)
    }

    fn load_file_inner(&mut self, file: &FsPath) -> Result<String> {
        if let Some(dir) = file.parent() {
            self.add_search_path(if dir.as_os_str().is_empty() {
                FsPath::new(".")
            } else {
                dir
            });
        }
        let name = self.read(&Origin::File(file.to_path_buf()))?;
        self.resolve_deps()?;
        self.recompile_implementing(&name)?;
        Ok(name)
    }

    /// Load a module by name from the search path (latest revision), then recompile.
    ///
    /// On error nothing changes: the previously loaded modules stay as they were.
    pub fn load_module(&mut self, name: &str) -> Result<()> {
        self.journal.clear();
        let r = self.load_module_inner(name);
        self.finish_load(r)
    }

    fn finish_load<T>(&mut self, r: Result<T>) -> Result<T> {
        if r.is_err() {
            self.rollback();
        }
        self.journal.clear();
        r
    }

    fn load_module_inner(&mut self, name: &str) -> Result<()> {
        if !self.sources.contains_key(name) {
            let f = self
                .locate(name, None)
                .ok_or_else(|| self.not_found(name))?;
            self.read(&f)?;
        }
        self.resolve_deps()?;
        self.recompile_implementing(name)
    }

    /// Recompile with `name` implemented. If that fails, `name` is not marked.
    fn recompile_implementing(&mut self, name: &str) -> Result<()> {
        let added = self.implemented.insert(name.to_owned());
        let r = self.recompile();
        if r.is_err() && added {
            self.implemented.remove(name);
        }
        r
    }

    fn read(&mut self, origin: &Origin) -> Result<String> {
        let (text, file) = match origin {
            Origin::File(file) => (std::fs::read_to_string(file)?, file.clone()),
            Origin::Text(i) => {
                let g = &self.given[*i];
                // a text has no file: the name that a file of it would have
                let file = if g.revision.is_empty() {
                    format!("{}.yang", g.name)
                } else {
                    format!("{}@{}.yang", g.name, g.revision)
                };
                (g.text.clone(), PathBuf::from(file))
            }
        };
        let (stmt, notes) = module_stmt(&text, &file.display().to_string())?;
        let name = stmt.arg().to_owned();
        let old = self.sources.insert(
            name.clone(),
            Source {
                stmt,
                file,
                text,
                notes,
            },
        );
        self.journal.push((name.clone(), old));
        Ok(name)
    }

    /// Load missing imports and includes until everything is present.
    fn resolve_deps(&mut self) -> Result<()> {
        loop {
            let mut missing: Vec<(String, Option<String>)> = Vec::new();
            for src in self.sources.values() {
                for s in src
                    .stmt
                    .subs
                    .iter()
                    .filter(|s| s.keyword == "import" || s.keyword == "include")
                {
                    if !self.sources.contains_key(s.arg()) {
                        missing.push((
                            s.arg().to_owned(),
                            s.sub_arg("revision-date").map(str::to_owned),
                        ));
                    }
                }
            }
            if missing.is_empty() {
                return Ok(());
            }
            for (name, rev) in missing {
                if self.sources.contains_key(&name) {
                    continue;
                }
                let f = self
                    .locate(&name, rev.as_deref())
                    .ok_or_else(|| self.not_found(&name))?;
                self.read(&f)?;
            }
        }
    }

    fn not_found(&self, name: &str) -> Error {
        Error::ModuleNotFound {
            name: name.to_owned(),
            search: format!("{:?}", self.search),
        }
    }

    /// The module `name`: a given text, or a file of the search path (`name.yang` or
    /// `name@revision.yang`). The order: a given text with the revision `rev`, a file with
    /// it, the newest given text, the newest file. So a module without the asked revision
    /// loads from texts as it loads from files, and a given text wins over a file.
    fn locate(&self, name: &str, rev: Option<&str>) -> Option<Origin> {
        let given = || {
            self.given
                .iter()
                .enumerate()
                .filter(|(_, g)| g.name == name)
        };
        if let Some(want) = rev {
            if let Some((i, _)) = given().find(|(_, g)| g.revision == want) {
                return Some(Origin::Text(i));
            }
            if let Some(f) = self
                .locate_file(name, Some(want))
                .filter(|f| revision_of(f) == want)
            {
                return Some(Origin::File(f));
            }
        }
        if let Some((i, _)) = given().max_by(|(_, a), (_, b)| a.revision.cmp(&b.revision)) {
            return Some(Origin::Text(i));
        }
        self.locate_file(name, rev).map(Origin::File)
    }

    /// `name.yang`, or the latest (or requested) `name@revision.yang`.
    fn locate_file(&self, name: &str, rev: Option<&str>) -> Option<PathBuf> {
        let mut best: Option<(String, PathBuf)> = None;
        for dir in &self.search {
            let Ok(rd) = std::fs::read_dir(dir) else {
                continue;
            };
            for e in rd.flatten() {
                let fname = e.file_name().to_string_lossy().into_owned();
                let Some(stem) = fname.strip_suffix(".yang") else {
                    continue;
                };
                let (n, r) = stem.split_once('@').unwrap_or((stem, ""));
                if n != name {
                    continue;
                }
                if let Some(want) = rev {
                    if r == want {
                        return Some(e.path());
                    }
                }
                if best.as_ref().is_none_or(|(b, _)| r > b.as_str()) {
                    best = Some((r.to_owned(), e.path()));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Recompile from `sources`. Unless the schema is lenient, an unresolved
    /// reference fails the load and keeps the previous compiled state.
    fn recompile(&mut self) -> Result<()> {
        let out = compile::compile(&self.sources, &self.chosen);
        if !self.lenient {
            let unresolved: Vec<&Warning> = out
                .warnings
                .iter()
                .filter(|w| {
                    matches!(
                        w.kind.class(),
                        WarningClass::Unresolved | WarningClass::Conformance
                    )
                })
                .collect();
            if let Some(w) = unresolved.first() {
                let file = self
                    .sources
                    .get(&w.module)
                    .map_or_else(|| w.module.clone(), |s| s.file.display().to_string());
                return Err(Error::Schema {
                    file,
                    line: w.line,
                    msg: format!(
                        "{} ({} problem(s) in total; \
                         set_lenient_schema(true) loads the module anyway)",
                        w.message,
                        unresolved.len()
                    ),
                });
            }
        }
        self.modules = out.modules;
        for m in &mut self.modules {
            m.implemented = self.implemented.contains(&m.name);
        }
        self.roots = out.roots;
        self.ops = out.ops;
        self.annotations = out.annotations;
        self.structures = out.structures;
        self.identities = out.identities;
        self.prefixes = out.prefixes;
        self.warnings = out.warnings;
        self.features = out.features;
        Ok(())
    }

    /// Undo the source changes of a failed load.
    fn rollback(&mut self) {
        for (name, old) in self.journal.drain(..).rev() {
            match old {
                Some(src) => {
                    self.sources.insert(name, src);
                }
                None => {
                    self.sources.remove(&name);
                }
            }
        }
    }

    /// Can a change make other data void: is there a `choice` or a `when` (RFC 7950 §8.2)?
    pub(crate) fn has_choice_or_when(&self) -> bool {
        fn any(nodes: &[SNode]) -> bool {
            nodes.iter().any(|n| {
                matches!(n.kind, SKind::Choice { .. } | SKind::Case) || n.when || any(&n.children)
            })
        }
        any(&self.roots)
    }

    /// Loaded modules (submodules are folded into their modules).
    pub fn modules(&self) -> &[ModuleInfo] {
        &self.modules
    }
    /// Top-level data nodes of all modules.
    pub fn roots(&self) -> &[SNode] {
        &self.roots
    }
    /// RPCs and notifications.
    pub fn operations(&self) -> &[SNode] {
        &self.ops
    }
    /// Strict (default): loading fails with [`Error::Schema`] when a module
    /// has a [`WarningClass::Unresolved`] problem (unknown grouping or type,
    /// missing `augment`/`refine`/`deviation` target, bad range or length).
    /// Lenient: the module loads anyway, the problem is only a [`Warning`], and
    /// what could not be resolved is missing from the schema.
    pub fn set_lenient_schema(&mut self, lenient: bool) {
        self.lenient = lenient;
    }

    /// Every `feature` of the loaded modules and whether it is on.
    pub fn features(&self) -> &[FeatureInfo] {
        &self.features
    }

    /// Switch on exactly `features` of `module`; its other features are off.
    /// Nodes, cases, augments, identities, enums and bits whose `if-feature`
    /// is false are then left out of the schema. Without a call, every
    /// feature of a module is on. Fails with [`Error::ModuleNotFound`] if the
    /// module is not loaded and [`Error::Schema`] if it has no such feature or
    /// the new set makes the schema fail to compile; then nothing changes.
    pub fn set_features(&mut self, module: &str, features: &[&str]) -> Result<()> {
        let src = self
            .sources
            .get(module)
            .ok_or_else(|| self.not_found(module))?;
        let file = src.file.display().to_string();
        for f in features {
            if !self
                .features
                .iter()
                .any(|i| i.module == module && i.name == *f)
            {
                return Err(Error::Schema {
                    file,
                    line: 0,
                    msg: format!("module `{module}` has no feature `{f}`"),
                });
            }
        }
        let old = self.chosen.insert(
            module.to_owned(),
            features.iter().map(|f| (*f).to_owned()).collect(),
        );
        self.recompile().inspect_err(|_| {
            match old.clone() {
                Some(o) => self.chosen.insert(module.to_owned(), o),
                None => self.chosen.remove(module),
            };
        })
    }

    /// Back to the default for `module`: all its features on.
    pub fn enable_all_features(&mut self, module: &str) -> Result<()> {
        let old = self.chosen.remove(module);
        self.recompile().inspect_err(|_| {
            if let Some(o) = old {
                self.chosen.insert(module.to_owned(), o);
            }
        })
    }

    /// Constructs that were skipped or could not be resolved.
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Where a data path lands in the schema; `None` if it is not in it.
    pub fn find(&self, path: &Path) -> Option<Found<'_>> {
        let mut at = Found::Root;
        for seg in path.segments() {
            at = match at {
                Found::Root => Found::Node(data_child(&self.roots, &seg_name(seg)?)?),
                Found::Node(n) => match &n.kind {
                    SKind::List { .. } => Found::Entry(n),
                    SKind::LeafList { .. } => Found::Value(n),
                    SKind::Anydata => Found::Any(n),
                    SKind::Leaf { .. } => return None,
                    _ => Found::Node(n.data_child(&seg_name(seg)?)?),
                },
                Found::Entry(l) => Found::Node(l.data_child(&seg_name(seg)?)?),
                Found::Value(_) => return None,
                Found::Any(a) => Found::Any(a),
            };
            if let Found::Node(n) = at {
                if matches!(n.kind, SKind::Anydata) {
                    at = Found::Any(n);
                }
            }
        }
        Some(at)
    }

    /// Can the level `module:name` of a pattern match something, at a place that the pattern
    /// does not fix (after `**`)? It cannot if a node has the name but not the module, or if
    /// the module has no such node. A text as `eth0:1` can be the key of a list entry: no
    /// node has the name `1` and no module has the name `eth0`, so it can match.
    pub(crate) fn can_name(&self, module: &str, name: &str) -> bool {
        fn walk(nodes: &[SNode], module: &str, name: &str, seen: &mut (bool, bool)) {
            for n in nodes {
                if n.name == name {
                    seen.0 = true;
                    seen.1 |= n.module == module;
                }
                walk(&n.children, module, name, seen);
            }
        }
        let mut seen = (false, false);
        walk(&self.roots, module, name, &mut seen);
        let (a_node, of_module) = seen;
        of_module || !(a_node || self.modules.iter().any(|m| m.name == module))
    }

    /// The names of the data nodes along a data path. An entry of a list and a value of a
    /// leaf-list have no name, in each form of the path (`if[name=e0]` and `if/e0`).
    pub(crate) fn names_along(&self, path: &Path) -> Vec<String> {
        let mut names = Vec::new();
        for len in 1..=path.len() {
            let prefix = Path::from_segments(path.segments()[..len].iter().cloned());
            match self.find(&prefix) {
                Some(Found::Node(n)) => names.push(n.name.clone()),
                Some(Found::Any(n)) if names.last() != Some(&n.name) => names.push(n.name.clone()),
                Some(_) => {}
                None => return data_names(path),
            }
        }
        names
    }

    /// The data node at a schema path given as names (`["interfaces", "interface", "name"]`).
    pub(crate) fn find_names(&self, names: &[String]) -> Option<&SNode> {
        let (first, rest) = names.split_first()?;
        let mut n = data_child(&self.roots, first)?;
        for name in rest {
            n = n.data_child(name)?;
        }
        Some(n)
    }

    /// Is identity `id` (module, name) derived from `base`, directly or not?
    fn derived(&self, id: &QName, base: &QName, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        self.identities.get(id).is_some_and(|bs| {
            bs.iter()
                .any(|b| b == base || self.derived(b, base, depth + 1))
        })
    }

    /// Resolve an identityref value (`module:name`, `prefix:name` or `name`).
    fn identity(&self, value: &str, module: &str) -> Option<QName> {
        let (m, l) = match value.split_once(':') {
            Some((p, l)) => {
                let m = if self.modules.iter().any(|x| x.name == p) {
                    p.to_owned()
                } else {
                    self.prefixes.get(p)?.clone()
                };
                (m, l)
            }
            None => (module.to_owned(), value),
        };
        let q = (m, l.to_owned());
        if self.identities.contains_key(&q) {
            return Some(q);
        }
        // Unprefixed name from another module: accept if unique.
        if !value.contains(':') {
            let mut it = self.identities.keys().filter(|(_, n)| n == l);
            if let (Some(one), None) = (it.next(), it.next()) {
                return Some(one.clone());
            }
        }
        None
    }

    /// Pyang-style tree of the loaded modules.
    pub fn tree(&self) -> String {
        tree::render(self)
    }
}

/// The node name a data path segment refers to (list entries have none).
fn seg_name(seg: &Seg) -> Option<String> {
    match seg {
        Seg::Key(k) => Some(k.clone()),
        _ => None,
    }
}

/// Names of the data nodes along a data path (list entry segments dropped).
pub(crate) fn data_names(path: &Path) -> Vec<String> {
    path.segments().iter().filter_map(seg_name).collect()
}

/// Resolve the `path` of the leafref type `ty` (absolute or relative to the leaf at
/// `leaf_names`) to schema names. Predicates are dropped: they select instances, not
/// schema nodes. A name is given as `module:name` (RFC 7950 §6.4.1): a prefix names a
/// module through the imports of the module the `path` is written in, and an unprefixed
/// name is in the module of the leaf. A prefix that is not declared is dropped. `None`
/// if `ty` has no `path`.
pub(crate) fn leafref_names(ty: &types::Type, leaf_names: &[String]) -> Option<Vec<String>> {
    let path = ty.path.as_deref()?;
    let prefixes = ty.path_expr.as_ref().map(|c| &*c.prefixes);
    let mut clean = String::new();
    let mut depth = 0;
    for c in path.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            c if depth == 0 && !c.is_whitespace() => clean.push(c),
            _ => {}
        }
    }
    let mut names: Vec<String> = if clean.starts_with('/') {
        Vec::new()
    } else {
        leaf_names.to_vec()
    };
    for step in clean.split('/').filter(|s| !s.is_empty()) {
        if step == ".." {
            names.pop();
        } else if step != "." {
            let name = match step.split_once(':') {
                Some((p, local)) => match prefixes.and_then(|m| m.get(p)) {
                    Some(module) => format!("{module}:{local}"),
                    None => local.to_owned(),
                },
                None if ty.module.is_empty() => step.to_owned(),
                None => format!("{}:{step}", ty.module),
            };
            names.push(name);
        }
    }
    Some(names)
}
