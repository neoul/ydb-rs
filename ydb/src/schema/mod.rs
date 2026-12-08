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
//! * turns lists and leaf-lists into keyed `!yang!list` / `!yang!leaf-list`
//!   storage automatically, so `[key=value]` paths work without tags,
//! * answers reads of missing leaves with their `default`,
//! * checks the whole tree on demand ([`Ydb::validate`](crate::Ydb::validate)):
//!   `mandatory`, `min-elements`/`max-elements`, `unique`, one case per
//!   `choice`, leafref targets that must exist,
//! * prints a pyang-style tree ([`SchemaSet::tree`]).
//!
//! Not evaluated: `when`, `must`, `if-feature` (all features are on),
//! deviations other than `not-supported`.

mod compile;
mod data;
pub mod parse;
mod tree;
pub mod types;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};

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
    /// `config true` (configuration) or `false` (state data).
    pub config: bool,
    /// Child schema nodes (data nodes, cases, input/output).
    pub children: Vec<SNode>,
    /// Has a `when` condition (not evaluated).
    pub when: bool,
    /// Number of `must` constraints (not evaluated).
    pub must: usize,
    /// `description`.
    pub description: Option<String>,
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

/// Facts about a loaded module.
#[derive(Clone, Debug)]
pub struct ModuleInfo {
    /// Module name.
    pub name: String,
    /// Prefix the module declares.
    pub prefix: String,
    /// XML namespace.
    pub namespace: String,
    /// Latest `revision`.
    pub revision: Option<String>,
    /// File it was loaded from.
    pub file: PathBuf,
}

pub(crate) struct Source {
    pub stmt: Stmt,
    pub file: PathBuf,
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

/// A set of compiled YANG modules.
#[derive(Default)]
pub struct SchemaSet {
    search: Vec<PathBuf>,
    sources: BTreeMap<String, Source>,
    modules: Vec<ModuleInfo>,
    roots: Vec<SNode>,
    ops: Vec<SNode>,
    identities: HashMap<QName, Vec<QName>>,
    prefixes: HashMap<String, String>,
    warnings: Vec<String>,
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

    /// Add a directory to look for imported and included modules in.
    pub fn add_search_path(&mut self, dir: impl AsRef<FsPath>) {
        let d = dir.as_ref().to_path_buf();
        if !self.search.contains(&d) {
            self.search.push(d);
        }
    }

    /// Load a `.yang` file and everything it imports or includes, then
    /// recompile. Returns the module name. The file's directory is added to
    /// the search path.
    pub fn load_file(&mut self, file: impl AsRef<FsPath>) -> Result<String> {
        let file = file.as_ref();
        if let Some(dir) = file.parent() {
            self.add_search_path(if dir.as_os_str().is_empty() {
                FsPath::new(".")
            } else {
                dir
            });
        }
        let name = self.read(file)?;
        self.resolve_deps()?;
        self.recompile();
        Ok(name)
    }

    /// Load a module by name from the search path (latest revision), then recompile.
    pub fn load_module(&mut self, name: &str) -> Result<()> {
        if !self.sources.contains_key(name) {
            let f = self
                .locate(name, None)
                .ok_or_else(|| Error::NotFound(format!("module {name} in {:?}", self.search)))?;
            self.read(&f)?;
        }
        self.resolve_deps()?;
        self.recompile();
        Ok(())
    }

    fn read(&mut self, file: &FsPath) -> Result<String> {
        let text = std::fs::read_to_string(file)?;
        let mut stmts = parse::parse(&text, &file.display().to_string())?;
        let idx = stmts
            .iter()
            .position(|s| s.keyword == "module" || s.keyword == "submodule")
            .ok_or_else(|| Error::Yaml(format!("{}: no module statement", file.display())))?;
        let stmt = stmts.swap_remove(idx);
        let name = stmt.arg().to_owned();
        self.sources.insert(
            name.clone(),
            Source {
                stmt,
                file: file.to_path_buf(),
            },
        );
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
                let f = self.locate(&name, rev.as_deref()).ok_or_else(|| {
                    Error::NotFound(format!(
                        "YANG module `{name}` (search path: {:?})",
                        self.search
                    ))
                })?;
                self.read(&f)?;
            }
        }
    }

    /// `name.yang`, or the latest (or requested) `name@revision.yang`.
    fn locate(&self, name: &str, rev: Option<&str>) -> Option<PathBuf> {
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

    fn recompile(&mut self) {
        let out = compile::compile(&self.sources);
        self.modules = out.modules;
        self.roots = out.roots;
        self.ops = out.ops;
        self.identities = out.identities;
        self.prefixes = out.prefixes;
        self.warnings = out.warnings;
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
    /// Constructs that were skipped or could not be resolved.
    pub fn warnings(&self) -> &[String] {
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

/// Resolve a leafref `path` (absolute or relative to the leaf at
/// `leaf_names`) to schema names, dropping prefixes and predicates.
pub(crate) fn leafref_names(path: &str, leaf_names: &[String]) -> Vec<String> {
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
            names.push(step.rsplit(':').next().unwrap_or(step).to_owned());
        }
    }
    names
}
