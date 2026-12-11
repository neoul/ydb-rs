//! [`Ydb`]: the YAML DataBlock instance.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mio::Token;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::change::{Change, Op};
use crate::de::{from_node, to_node};
use crate::error::{Error, Result};
use crate::ipc::addr::{Address, ConnectOptions, Role};
use crate::ipc::proto::{snapshot, Msg, WhisperOp, WireChange};
use crate::ipc::{Ipc, IpcEvent, PeerInfo};
use crate::mount::Mount;
use crate::node::{Node, WalkOptions};
use crate::path::{parse_assignment_ext, Expr, Path, Seg};
use crate::query::{resolve_for_write, select};
use crate::schema::{Found, Issue, SKind, SNode, SchemaSet};
use crate::tree::Editor;
use crate::yaml::parse_documents;
use crate::yang::{LeafType, Schema};

/// Default timeout for [`Ydb::sync`] and [`Ydb::flush`] (3 s, as in libydb).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(3000);

/// Handle returned when a hook is registered; pass it to [`Ydb::remove_hook`].
pub type HookId = u64;

type WriteFn = Box<dyn FnMut(&Node, &Change) + Send>;
type BatchFn = Box<dyn FnMut(&Node, &[Change]) + Send>;
type ReadFn = Box<dyn FnMut(&Path) -> Option<String> + Send>;

struct Hook<F> {
    id: HookId,
    path: Path,
    f: F,
}

/// A YAML DataBlock: a tree of YAML data with path access, change hooks and
/// publish/subscribe synchronisation between processes.
///
/// ```
/// let mut db = ydb::Ydb::new("demo");
/// db.write("system:\n  hostname: box\n  fan:\n    - speed: 100\n").unwrap();
/// db.set(".system.fan[0].speed", "120").unwrap();
/// assert_eq!(db.get("/system/fan/0/speed").as_deref(), Some("120"));
/// ```
pub struct Ydb {
    name: String,
    id: Arc<str>,
    root: Node,
    write_hooks: Vec<Hook<WriteFn>>,
    batch_hooks: Vec<Hook<BatchFn>>,
    read_hooks: Vec<Hook<ReadFn>>,
    next_hook: HookId,
    ipc: Option<Ipc>,
    timeout: Duration,
    sync_seq: u64,
    pending_sync: HashMap<u64, usize>,
    failed_sync: HashSet<u64>,
    origins: HashMap<String, Arc<str>>,
    schema: Option<SchemaSet>,
    /// Schemas attached below the root (see `mount.rs`).
    mounts: Vec<Mount>,
    strict: bool,
}

impl std::fmt::Debug for Ydb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ydb")
            .field("id", &self.id)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Ydb {
    /// Create an empty instance. Its id (used as the origin of the data it
    /// writes) is `name.pid`.
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let id: Arc<str> = format!("{}.{}", name, std::process::id()).into();
        Ydb {
            name,
            id,
            root: Node::map(),
            write_hooks: Vec::new(),
            batch_hooks: Vec::new(),
            read_hooks: Vec::new(),
            next_hook: 1,
            ipc: None,
            timeout: DEFAULT_TIMEOUT,
            sync_seq: 0,
            pending_sync: HashMap::new(),
            failed_sync: HashSet::new(),
            origins: HashMap::new(),
            schema: None,
            mounts: Vec::new(),
            strict: true,
        }
    }

    /// The name given to [`Ydb::new`].
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The instance id (`name.pid`).
    pub fn id(&self) -> &str {
        &self.id
    }
    /// Override the instance id (must be unique among connected instances).
    pub fn set_id(&mut self, id: impl Into<String>) {
        self.id = id.into().into();
    }
    /// The whole tree, without running read hooks.
    pub fn root(&self) -> &Node {
        &self.root
    }
    /// Timeout used by [`Ydb::sync`] and [`Ydb::flush`].
    pub fn set_timeout(&mut self, t: Duration) {
        self.timeout = t;
    }

    // ------------------------------------------------------------------
    // Writing
    // ------------------------------------------------------------------

    /// Merge YAML into the tree (libydb `ydb_write`/`ydb_parses`).
    ///
    /// Mappings merge key by key, scalars are replaced, sequence entries are
    /// appended, and a node tagged `!ydb!delete` is removed. Every document
    /// of a multi-document stream is applied in order.
    ///
    /// Every document is checked (YANG schema, `!yang!` annotations) before
    /// any of them is applied, so a rejected write changes nothing.
    pub fn write(&mut self, yaml: &str) -> Result<()> {
        self.write_nodes(parse_documents(yaml)?)
    }

    /// Check and apply documents as `write` does.
    fn write_nodes(&mut self, docs: Vec<Node>) -> Result<()> {
        let mut parts: Vec<Vec<(Path, Node)>> = Vec::new();
        for d in docs {
            let mut writes = self.prepare(d, &Path::root())?;
            for (_, n) in writes.iter_mut() {
                crate::yang::normalize(n)?;
            }
            parts.push(writes);
        }
        self.local(|ed, root| {
            for writes in parts {
                for (p, n) in writes {
                    if p.is_empty() {
                        ed.merge_root(root, n)?;
                    } else {
                        ed.merge_at(root, &p, n)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Load and merge a YAML file.
    pub fn load(&mut self, file: impl AsRef<std::path::Path>) -> Result<()> {
        let s = std::fs::read_to_string(file)?;
        self.write(&s)
    }

    /// Delete what the YAML describes (libydb `ydb_delete`): a key with no
    /// children removes that subtree; a sequence of N entries removes the
    /// first N entries.
    pub fn delete(&mut self, yaml: &str) -> Result<()> {
        let docs = parse_documents(yaml)?;
        self.local(|ed, root| {
            for d in &docs {
                ed.delete_template(root, d, &mut Path::root());
            }
            Ok(())
        })
    }

    /// Set a scalar. `path` is a slash path or a yq expression; wildcards and
    /// filters set every match. Returns the number of nodes written.
    ///
    /// Missing parents are created (a sequence when the next step is an
    /// index). `[+]` (or `/+`) appends to a sequence.
    pub fn set(&mut self, path: &str, value: impl Into<String>) -> Result<usize> {
        self.put(path, Node::scalar(value))
    }

    /// `path=value` (slash) or `.path = "value"` (yq) assignment
    /// (libydb `ydb_path_write`). Without a value the node is set to null.
    /// In yq syntax an unquoted `{...}` or `[...]` value is read as YAML:
    /// `.fan[+] = {speed: 50}`.
    pub fn write_path(&mut self, assignment: &str) -> Result<usize> {
        let (expr, node) = assignment_node(assignment)?;
        self.put_expr(&expr, node)
    }

    /// Merge a node (and its subtree) at `path`.
    pub fn put(&mut self, path: &str, node: Node) -> Result<usize> {
        let expr = Expr::parse(path)?;
        self.put_expr(&expr, node)
    }

    /// Merge a YAML document at `path`.
    pub fn write_at(&mut self, path: &str, yaml: &str) -> Result<usize> {
        let expr = Expr::parse(path)?;
        let mut n = 0;
        for d in parse_documents(yaml)? {
            n = self.put_expr(&expr, d)?;
        }
        Ok(n)
    }

    /// Declare a YANG `list` at `path` with its `key` leaves (in `key`
    /// statement order). Entries written later are merged by key, kept in key
    /// order (or insertion order with `user_ordered`), and addressed as
    /// `.path[key=value]`. Same as writing `!yang!list:k1;k2` in YAML.
    ///
    /// ```
    /// let mut db = ydb::Ydb::new("y");
    /// db.define_list(".interfaces.interface", &["name"], false).unwrap();
    /// db.write("interfaces:\n  interface:\n    - {name: eth1, mtu: 1500}\n").unwrap();
    /// db.write("interfaces:\n  interface:\n    - {name: eth1, enabled: true}\n").unwrap(); // merged by key
    /// assert_eq!(db.get(".interfaces.interface[name=eth1].mtu").as_deref(), Some("1500"));
    /// db.set("/interfaces/interface[name=eth0]/mtu", "9000").unwrap(); // new entry with its key leaf
    /// assert_eq!(db.get(".interfaces.interface[name=eth0].name").as_deref(), Some("eth0"));
    /// ```
    pub fn define_list(&mut self, path: &str, keys: &[&str], user_ordered: bool) -> Result<()> {
        if keys.is_empty() || keys.iter().any(|k| k.is_empty() || k.contains(';')) {
            return Err(Error::InvalidPath(format!(
                "{path}: a list needs one or more key names"
            )));
        }
        let schema = Schema::List {
            keys: keys.iter().map(|k| k.to_string()).collect(),
            user_ordered,
        };
        self.put(path, schema.empty_node()).map(|_| ())
    }

    /// Declare a YANG `leaf-list` at `path`: a sequence that never holds the
    /// same value twice. Values are addressed as `.path[.=value]`.
    pub fn define_leaf_list(&mut self, path: &str, user_ordered: bool) -> Result<()> {
        self.put(path, Schema::LeafList { user_ordered }.empty_node())
            .map(|_| ())
    }

    /// Set a leaf with a YANG built-in type; the value is validated now and
    /// on every later write (`!yang!<type>` in YAML).
    pub fn set_typed(
        &mut self,
        path: &str,
        value: impl Into<String>,
        ty: LeafType,
    ) -> Result<usize> {
        self.put(path, Node::scalar(value).with_tag(Schema::Leaf(ty).tag()))
    }

    /// Serialize a Rust value with serde and merge it at `path`.
    pub fn write_value<T: Serialize + ?Sized>(&mut self, path: &str, value: &T) -> Result<usize> {
        self.put(path, to_node(value)?)
    }

    fn put_expr(&mut self, expr: &Expr, node: Node) -> Result<usize> {
        let targets = resolve_for_write(&self.root, expr)?;
        let n = targets.len();
        // With a schema: check each write, and create missing lists and
        // leaf-lists on the way with their schema-given shape.
        let mut writes = Vec::with_capacity(targets.len());
        let mut shells: Vec<(Path, Node)> = Vec::new();
        for p in targets {
            let v = node.clone();
            let for_path = self.prepare(v, &p)?;
            match self.mount_of(&p) {
                Some((m, rel)) => m.schema.check_path(&rel)?,
                None => {
                    if let Some(s) = &self.schema {
                        s.check_path(&p)?;
                    }
                }
            }
            for len in 1..p.len() {
                let prefix = Path::from_segments(p.segments()[..len].iter().cloned());
                if self.root.at_path(&prefix).is_some() || shells.iter().any(|(q, _)| *q == prefix)
                {
                    continue;
                }
                if let Some(mut shell) = self.shell_for(&prefix, p.segments().get(len)) {
                    let (s, rel) = self.schema_of(&prefix);
                    if let Some(s) = s {
                        s.annotate(&mut shell, &rel, false)?;
                    }
                    shells.push((prefix, shell));
                }
            }
            writes.extend(for_path);
        }
        self.local(|ed, root| {
            for (p, shell) in shells {
                ed.merge_at(root, &p, shell)?;
            }
            for (p, v) in writes {
                ed.merge_at(root, &p, v)?;
            }
            Ok(n)
        })
    }

    /// Delete the node(s) at `path` (libydb `ydb_path_delete`). Returns how
    /// many existed.
    pub fn remove(&mut self, path: &str) -> Result<usize> {
        let expr = Expr::parse(path)?;
        let mut targets = if expr.is_concrete() {
            resolve_for_write(&self.root, &expr)?
        } else {
            select(&self.root, &expr)
                .into_iter()
                .map(|(p, _)| p)
                .collect()
        };
        // Later sequence entries first, so earlier indexes stay valid.
        targets.sort();
        targets.reverse();
        self.local(|ed, root| {
            let mut n = 0;
            for p in &targets {
                n += ed.delete_at(root, p)? as usize;
            }
            Ok(n)
        })
    }

    /// Replace the whole tree without hooks or checks (the caller restores a copy
    /// it took earlier, or installs data that was already checked).
    pub(crate) fn set_root(&mut self, root: Node) {
        self.root = root;
    }

    /// Remove everything (libydb `ydb_clear`).
    pub fn clear(&mut self) {
        let _ = self.local(|ed, root| {
            ed.clear(root);
            Ok(())
        });
    }

    // ------------------------------------------------------------------
    // Reading (runs read hooks and sync-before-read first)
    // ------------------------------------------------------------------

    /// The scalar at `path` (first match of an expression).
    ///
    /// With a YANG schema, a missing leaf that has a `default` reads as the
    /// default when its parent exists (or would exist implicitly).
    pub fn get(&mut self, path: &str) -> Option<String> {
        if let Some(v) = self.node(path).and_then(Node::as_str) {
            return Some(v.to_owned());
        }
        let p = Path::parse(path).ok()?;
        let (s, rel) = self.schema_of(&p);
        let d = s?.default_of(&rel)?.to_owned();
        self.implicitly_exists(&p.parent()).then_some(d)
    }

    /// The node at `p` exists, or is a non-presence container whose parent does.
    fn implicitly_exists(&self, p: &Path) -> bool {
        if p.is_empty() || self.root.at_path(p).is_some() {
            return true;
        }
        let (s, rel) = self.schema_of(p);
        match s.and_then(|s| s.find(&rel)) {
            Some(Found::Node(SNode {
                kind: SKind::Container { presence: false },
                ..
            })) => self.implicitly_exists(&p.parent()),
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // YANG schema
    // ------------------------------------------------------------------

    /// Load a `.yang` module (and what it imports or includes, from its
    /// directory and the paths added with [`Ydb::add_yang_path`]). From now
    /// on writes are checked against the loaded modules; see
    /// [`crate::schema`]. Returns the module name.
    ///
    /// Load modules before writing data: data already in the tree is not
    /// converted (use [`Ydb::validate`] to check it).
    pub fn load_yang(&mut self, file: impl AsRef<std::path::Path>) -> Result<String> {
        self.schema
            .get_or_insert_with(SchemaSet::new)
            .load_file(file)
    }

    /// Load a module by name from the YANG search path.
    pub fn load_yang_module(&mut self, name: &str) -> Result<()> {
        self.schema
            .get_or_insert_with(SchemaSet::new)
            .load_module(name)
    }

    /// Add a directory to search for YANG modules.
    pub fn add_yang_path(&mut self, dir: impl AsRef<std::path::Path>) {
        self.schema
            .get_or_insert_with(SchemaSet::new)
            .add_search_path(dir);
    }

    /// Strict (default): loading a YANG module fails when it has an unresolved
    /// reference (see [`SchemaSet::set_lenient_schema`]). Lenient: it loads and
    /// the problem is a warning. Applies to modules loaded after this call.
    pub fn set_lenient_schema(&mut self, lenient: bool) {
        self.schema
            .get_or_insert_with(SchemaSet::new)
            .set_lenient_schema(lenient);
    }

    /// Switch on exactly `features` of `module` (see [`SchemaSet::set_features`]).
    /// Every feature of a module is on until this is called for it.
    pub fn set_features(&mut self, module: &str, features: &[&str]) -> Result<()> {
        self.schema
            .get_or_insert_with(SchemaSet::new)
            .set_features(module, features)
    }

    /// Use an already loaded schema.
    pub fn set_schema(&mut self, schema: SchemaSet) {
        self.schema = Some(schema);
    }

    /// The loaded schema, if any.
    pub fn schema(&self) -> Option<&SchemaSet> {
        self.schema.as_ref()
    }

    /// Strict (default): data the schema does not define is rejected.
    /// Lenient: such data is stored unchecked; defined data is still checked.
    pub fn set_strict(&mut self, strict: bool) {
        self.strict = strict;
    }

    /// Check the input parameters of the `rpc` or `action` at `op` (given as YAML)
    /// against the schema, with the data of this tree as the context of `when` and
    /// `must` (RFC 7950 §6.4.1, §8.1). See [`SchemaSet::validate_input`]. Fails without
    /// a schema, for a path that is no `rpc` or `action`, or when the node an `action`
    /// belongs to does not exist. Schemas attached with [`Ydb::attach`] are not
    /// consulted.
    pub fn validate_input(&self, op: &str, yaml: &str) -> Result<Vec<Issue>> {
        let (s, p, n) = self.operation_args(op, yaml)?;
        s.validate_input(&self.root, &p, &n, self.strict)
    }

    /// As [`Ydb::validate_input`], for the output parameters of the reply.
    pub fn validate_output(&self, op: &str, yaml: &str) -> Result<Vec<Issue>> {
        let (s, p, n) = self.operation_args(op, yaml)?;
        s.validate_output(&self.root, &p, &n, self.strict)
    }

    /// As [`Ydb::validate_input`], for the content of the `notification` at `path`.
    pub fn validate_notification(&self, path: &str, yaml: &str) -> Result<Vec<Issue>> {
        let (s, p, n) = self.operation_args(path, yaml)?;
        s.validate_notification(&self.root, &p, &n, self.strict)
    }

    fn operation_args(&self, path: &str, yaml: &str) -> Result<(&SchemaSet, Path, Node)> {
        let s = self
            .schema
            .as_ref()
            .ok_or_else(|| Error::NotFound("no schema is set".into()))?;
        let yaml = if yaml.trim().is_empty() { "{}" } else { yaml };
        Ok((s, Path::parse(path)?, Node::from_yaml(yaml)?))
    }

    /// Check the whole tree against the schema: types, unknown nodes,
    /// `mandatory`, `min-elements`/`max-elements`, `unique`, choices and
    /// leafref targets. Empty without a schema.
    ///
    /// Schemas attached with [`Ydb::attach`] check their own subtrees; the root
    /// schema does not see them.
    pub fn validate(&self) -> Vec<Issue> {
        let mut out = Vec::new();
        let mut inner: Vec<(&Mount, Vec<(Path, &Node)>)> = Vec::new();
        for m in &self.mounts {
            inner.push((m, m.instances(&self.root)));
        }
        if let Some(s) = &self.schema {
            if inner.iter().all(|(_, i)| i.is_empty()) {
                out.extend(s.validate(&self.root, self.strict));
            } else {
                let mut outer = self.root.clone();
                for (_, inst) in &inner {
                    for (p, _) in inst {
                        crate::mount::remove_at(&mut outer, p);
                    }
                }
                out.extend(s.validate(&outer, self.strict));
            }
        }
        for (m, inst) in inner {
            for (p, n) in inst {
                for i in m.schema.validate(n, self.strict) {
                    out.push(Issue {
                        path: Path::from_segments(
                            p.segments().iter().chain(i.path.segments()).cloned(),
                        ),
                        message: i.message,
                    });
                }
            }
        }
        out
    }

    /// RFC 7951 JSON of the data at `at` (`""` or `"/"` for all of it), written
    /// with the schema that applies there: member names qualified with the
    /// module name where RFC 7951 §4 requires it, lists and leaf-lists as arrays,
    /// numbers, booleans and `[null]` as their JSON types (§6). A schema
    /// attached below is used for its subtrees. Fails without a schema for
    /// `at`, or when `at` does not exist.
    pub fn encode_json(&self, at: &str) -> Result<serde_json::Value> {
        let p = parse_at(at)?;
        let (Some(s), rel) = self.schema_of(&p) else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        match self.mount_of(&p) {
            Some((m, rel)) => {
                let sub = self
                    .root
                    .at_path(&p)
                    .ok_or_else(|| Error::NotFound(format!("{p}")))?;
                m.schema.to_json(sub, &rel)
            }
            None => {
                let hook = |abs: &Path| self.mount_point(abs);
                s.encode_with(&self.root, &rel, &hook)
            }
        }
    }

    /// Read RFC 7951 JSON (as [`Ydb::encode_json`] writes it) and merge it at
    /// `at`, checked like [`Ydb::write`]. A JSON value of the wrong type for
    /// its YANG type (a string for a `uint8`, a number for a `uint64`) is
    /// rejected, and nothing is written.
    pub fn decode_json(&mut self, at: &str, json: &serde_json::Value) -> Result<()> {
        let p = parse_at(at)?;
        let (s, rel) = self.schema_of(&p);
        let Some(s) = s else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        let node = if self.mount_of(&p).is_some() {
            s.from_json(json, &rel)?
        } else {
            let hook = |abs: &Path| self.mount_point(abs);
            s.decode_with(json, &rel, &hook)?
        };
        if p.is_empty() {
            self.write_nodes(vec![node])
        } else {
            self.put(&p.to_string(), node).map(|_| ())
        }
    }

    /// XML (RFC 7950 §7) of the data at `at`, with the schema that applies there.
    /// At the root: the top-level elements one after the other; at a node: its
    /// element. A schema attached below is used for its subtree.
    pub fn encode_xml(&self, at: &str) -> Result<String> {
        let p = parse_at(at)?;
        let (Some(s), rel) = self.schema_of(&p) else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        match self.mount_of(&p) {
            Some((m, rel)) => {
                let sub = self
                    .root
                    .at_path(&p)
                    .ok_or_else(|| Error::NotFound(format!("{p}")))?;
                m.schema.to_xml(sub, &rel)
            }
            None => {
                let hook = |abs: &Path| self.mount_point(abs);
                s.encode_xml_with(&self.root, &rel, &hook)
            }
        }
    }

    /// Read XML as [`Ydb::encode_xml`] writes it and merge it at `at`, checked
    /// like [`Ydb::write`]. Nothing is written when anything is wrong.
    pub fn decode_xml(&mut self, at: &str, xml: &str) -> Result<()> {
        let p = parse_at(at)?;
        let (s, rel) = self.schema_of(&p);
        let Some(s) = s else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        let node = if self.mount_of(&p).is_some() {
            s.from_xml(xml, &rel)?
        } else {
            let hook = |abs: &Path| self.mount_point(abs);
            s.decode_xml_with(xml, &rel, &hook)?
        };
        if p.is_empty() {
            self.write_nodes(vec![node])
        } else {
            self.put(&p.to_string(), node).map(|_| ())
        }
    }

    /// CBOR (RFC 9254, names as keys) of the data at `at`, with the schema that
    /// applies there. Shaped like [`Ydb::encode_json`]. Integers, decimal64,
    /// `empty`, `binary`, enumeration and bits take the CBOR types of RFC 9254 §6.
    pub fn encode_cbor(&self, at: &str) -> Result<Vec<u8>> {
        let p = parse_at(at)?;
        let (Some(s), rel) = self.schema_of(&p) else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        match self.mount_of(&p) {
            Some((m, rel)) => {
                let sub = self
                    .root
                    .at_path(&p)
                    .ok_or_else(|| Error::NotFound(format!("{p}")))?;
                m.schema.to_cbor(sub, &rel)
            }
            None => {
                let hook = |abs: &Path| self.mount_point(abs);
                s.encode_cbor_with(&self.root, &rel, &hook)
            }
        }
    }

    /// Read CBOR as [`Ydb::encode_cbor`] writes it and merge it at `at`, checked
    /// like [`Ydb::write`]. SIDs as keys or values are rejected. Nothing is
    /// written when anything is wrong.
    pub fn decode_cbor(&mut self, at: &str, cbor: &[u8]) -> Result<()> {
        let p = parse_at(at)?;
        let (s, rel) = self.schema_of(&p);
        let Some(s) = s else {
            return Err(Error::Validation(format!("{p}: no schema applies here")));
        };
        let node = if self.mount_of(&p).is_some() {
            s.from_cbor(cbor, &rel)?
        } else {
            let hook = |abs: &Path| self.mount_point(abs);
            s.decode_cbor_with(cbor, &rel, &hook)?
        };
        if p.is_empty() {
            self.write_nodes(vec![node])
        } else {
            self.put(&p.to_string(), node).map(|_| ())
        }
    }

    /// The schema attached exactly at the concrete path `abs`.
    fn mount_point(&self, abs: &Path) -> Option<&SchemaSet> {
        self.mounts
            .iter()
            .find(|m| m.rel(abs).is_some_and(|r| r.is_empty()))
            .map(|m| &*m.schema)
    }

    /// Attach `schema` at `at`: the data at and below that path follows it, as
    /// if the subtree were a data tree of its own (see [`crate::schema`] and
    /// `docs/yang-datastore-design.md`). `at` names nodes and list entries; the
    /// value `*` for a list key matches every entry, as in
    /// `/devices/device[name=*]/config`. The last segment must be a node, not
    /// a list entry. One schema can be attached at several paths. Attached
    /// paths must not overlap, and the root has [`Ydb::load_yang`] instead.
    ///
    /// Data already in the tree is not converted; [`Ydb::validate`] checks it.
    pub fn attach(&mut self, at: &str, schema: std::sync::Arc<SchemaSet>) -> Result<()> {
        let m = Mount::new(crate::mount::parse_pattern(at)?, schema)?;
        if let Some(o) = self.mounts.iter().find(|o| o.overlaps(&m)) {
            return Err(Error::InvalidPath(format!(
                "attach `{}`: overlaps `{}`",
                m.at, o.at
            )));
        }
        self.mounts.push(m);
        Ok(())
    }

    /// Remove the schema attached at exactly `at` (the same pattern as given to
    /// [`Ydb::attach`]). Returns whether there was one. The data stays.
    pub fn detach(&mut self, at: &str) -> Result<bool> {
        let at = crate::mount::parse_pattern(at)?;
        let n = self.mounts.len();
        self.mounts.retain(|m| m.at != at);
        Ok(self.mounts.len() != n)
    }

    /// The paths schemas are attached at, in path notation (`.a.b[k=*].c`).
    pub fn attached(&self) -> Vec<String> {
        self.mounts
            .iter()
            .map(|m| m.at.to_string().replace("=\"*\"", "=*"))
            .collect()
    }

    /// The attached schema that covers `p` and `p` relative to its mount point.
    fn mount_of(&self, p: &Path) -> Option<(&Mount, Path)> {
        self.mounts
            .iter()
            .find_map(|m| m.rel(p).map(|rel| (m, rel)))
    }

    /// The schema that applies at `p` and the path relative to where it is
    /// rooted: an attached schema, else the root schema.
    fn schema_of(&self, p: &Path) -> (Option<&SchemaSet>, Path) {
        match self.mount_of(p) {
            Some((m, rel)) => (Some(&*m.schema), rel),
            None => (self.schema.as_ref(), p.clone()),
        }
    }

    /// Check `node`, about to be written at `at`, against the schemas that
    /// apply, and split it into what is written where: the part under the root
    /// schema first, then the subtree of each attached schema.
    fn prepare(&self, node: Node, at: &Path) -> Result<Vec<(Path, Node)>> {
        prepared(&self.schema, &self.mounts, self.strict, node, at)
    }

    /// The empty list or leaf-list node to create at `prefix`, which a write
    /// to a path below it needs first: by the schema, or because the next
    /// segment is a list entry on the way to an attached schema.
    fn shell_for(&self, prefix: &Path, next: Option<&Seg>) -> Option<Node> {
        let (s, rel) = self.schema_of(prefix);
        if let Some(Found::Node(sn)) = s.and_then(|s| s.find(&rel)) {
            if matches!(sn.kind, SKind::List { .. } | SKind::LeafList { .. }) {
                return Some(Node::seq());
            }
        }
        match next {
            Some(Seg::Keys(kv)) if self.mounts.iter().any(|m| m.below(prefix).is_some()) => Some(
                Schema::List {
                    keys: kv.iter().map(|(k, _)| k.clone()).collect(),
                    user_ordered: false,
                }
                .empty_node(),
            ),
            _ => None,
        }
    }

    /// The node at `path` (first match of an expression).
    pub fn node(&mut self, path: &str) -> Option<&Node> {
        let expr = Expr::parse(path).ok()?;
        self.prepare_read(&expr);
        select(&self.root, &expr).into_iter().next().map(|(_, n)| n)
    }

    /// Every node matching a yq-style expression (or slash path), with its
    /// concrete path.
    ///
    /// ```
    /// let mut db = ydb::Ydb::new("q");
    /// db.write("ifs:\n  - {name: eth0, mtu: 1500}\n  - {name: eth1, mtu: 9000}\n").unwrap();
    /// let hits = db.query(".ifs[] | select(.name == \"eth1\") | .mtu").unwrap();
    /// assert_eq!(hits[0].0.to_string(), ".ifs[1].mtu");
    /// assert_eq!(hits[0].1.as_str(), Some("9000"));
    /// ```
    pub fn query(&mut self, path: &str) -> Result<Vec<(Path, &Node)>> {
        let expr = Expr::parse(path)?;
        self.prepare_read(&expr);
        Ok(select(&self.root, &expr))
    }

    /// Deserialize the node at `path` into a Rust value.
    pub fn read<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        let n = self
            .node(path)
            .ok_or_else(|| Error::NotFound(path.to_owned()))?;
        from_node(n)
    }

    /// YAML of the subtree at `path` (`/` or `.` for everything).
    pub fn dump(&mut self, path: &str) -> Option<String> {
        self.node(path).map(Node::to_yaml)
    }

    /// JSON of the subtree at `path`.
    pub fn to_json(&mut self, path: &str) -> Option<serde_json::Value> {
        self.node(path).map(Node::to_json)
    }

    /// Visit the descendants of the node at `path` (libydb `ydb_traverse`).
    /// Paths given to the callback are absolute.
    pub fn walk<F>(&mut self, path: &str, opts: WalkOptions, mut f: F) -> Result<()>
    where
        F: FnMut(&Path, &Node) -> ControlFlow<()>,
    {
        let expr = Expr::parse(path)?;
        self.prepare_read(&expr);
        for (base, node) in select(&self.root, &expr) {
            let r = node.walk(opts, |rel, n| {
                let mut abs = base.clone();
                abs.0.extend(rel.segments().iter().cloned());
                f(&abs, n)
            });
            if r.is_break() {
                break;
            }
        }
        Ok(())
    }

    fn prepare_read(&mut self, expr: &Expr) {
        let prefix = expr.concrete_prefix();
        self.run_read_hooks(&prefix);
        let sync = self.ipc.as_ref().is_some_and(|i| {
            i.conns
                .values()
                .any(|c| c.outbound && c.opts.sync_before_read)
        });
        if sync {
            if let Err(e) = self.sync_path(&prefix) {
                log::debug!("ydb: sync before read of {prefix} failed: {e}");
            }
        }
    }

    fn run_read_hooks(&mut self, read: &Path) {
        let mut outputs = Vec::new();
        for h in &mut self.read_hooks {
            if h.path.starts_with(read) || read.starts_with(&h.path) {
                if let Some(y) = (h.f)(read) {
                    outputs.push((h.path.clone(), y));
                }
            }
        }
        for (p, y) in outputs {
            let r = parse_documents(&y).and_then(|docs| {
                self.local(|ed, root| docs.into_iter().try_for_each(|d| ed.merge_at(root, &p, d)))
            });
            if let Err(e) = r {
                log::warn!("ydb: read hook output for {p} rejected: {e}");
            }
        }
    }

    // ------------------------------------------------------------------
    // Hooks
    // ------------------------------------------------------------------

    /// Call `f` for every node created, replaced or deleted at or below
    /// `path`. `f` gets the whole tree (after the change) and the change.
    pub fn on_write<F>(&mut self, path: &str, f: F) -> Result<HookId>
    where
        F: FnMut(&Node, &Change) + Send + 'static,
    {
        let id = self.hook_id();
        self.write_hooks.push(Hook {
            id,
            path: Path::parse(path)?,
            f: Box::new(f),
        });
        Ok(id)
    }

    /// Call `f` once per operation with every change at or below `path`
    /// (libydb's "suppressed" write hook).
    pub fn on_write_batch<F>(&mut self, path: &str, f: F) -> Result<HookId>
    where
        F: FnMut(&Node, &[Change]) + Send + 'static,
    {
        let id = self.hook_id();
        self.batch_hooks.push(Hook {
            id,
            path: Path::parse(path)?,
            f: Box::new(f),
        });
        Ok(id)
    }

    /// Call `f` before data at, above or below `path` is read. `f` gets the
    /// path being read and may return YAML, which is merged at `path` before
    /// the read completes. Use it to refresh live data (counters, status).
    pub fn on_read<F>(&mut self, path: &str, f: F) -> Result<HookId>
    where
        F: FnMut(&Path) -> Option<String> + Send + 'static,
    {
        let id = self.hook_id();
        self.read_hooks.push(Hook {
            id,
            path: Path::parse(path)?,
            f: Box::new(f),
        });
        Ok(id)
    }

    /// Unregister a hook. Returns whether it existed.
    pub fn remove_hook(&mut self, id: HookId) -> bool {
        let before = self.write_hooks.len() + self.batch_hooks.len() + self.read_hooks.len();
        self.write_hooks.retain(|h| h.id != id);
        self.batch_hooks.retain(|h| h.id != id);
        self.read_hooks.retain(|h| h.id != id);
        before != self.write_hooks.len() + self.batch_hooks.len() + self.read_hooks.len()
    }

    fn hook_id(&mut self) -> HookId {
        let id = self.next_hook;
        self.next_hook += 1;
        id
    }

    fn dispatch(&mut self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        let root = &self.root;
        for h in &mut self.write_hooks {
            for c in changes.iter().filter(|c| c.path.starts_with(&h.path)) {
                (h.f)(root, c);
            }
        }
        for h in &mut self.batch_hooks {
            let sel: Vec<Change> = changes
                .iter()
                .filter(|c| c.path.starts_with(&h.path))
                .cloned()
                .collect();
            if !sel.is_empty() {
                (h.f)(root, &sel);
            }
        }
    }

    /// Run a local edit, then notify hooks and publish the changes. Changes
    /// made before an error are still committed.
    fn local<R>(&mut self, f: impl FnOnce(&mut Editor, &mut Node) -> Result<R>) -> Result<R> {
        let mut changes = Vec::new();
        let r = {
            let mut ed = Editor {
                changes: &mut changes,
                origin: Some(self.id.clone()),
            };
            f(&mut ed, &mut self.root)
        };
        self.dispatch(&changes);
        self.publish(&changes);
        r
    }

    // ------------------------------------------------------------------
    // IPC
    // ------------------------------------------------------------------

    /// Open an IPC channel (libydb `ydb_connect`).
    ///
    /// * `addr`: `us:///path/to/socket`, `uss://name` (abstract Unix socket)
    ///   or `tcp://host:port`.
    /// * `flags`: `pub` to publish, `sub` to subscribe; for subscribers add
    ///   `w` (send local changes to the publisher), `u` (do not receive data)
    ///   and `s` (sync before every read). Example: `"sub:w"`.
    ///
    /// Call [`Ydb::serve`] regularly (or when [`Ydb::fd`] is readable) to
    /// process traffic.
    pub fn connect(&mut self, addr: &str, flags: &str) -> Result<()> {
        self.connect_with(addr, flags.parse()?)
    }

    /// [`Ydb::connect`] with typed options.
    pub fn connect_with(&mut self, addr: &str, opts: ConnectOptions) -> Result<()> {
        let address: Address = addr.parse()?;
        if self.ipc.is_none() {
            self.ipc = Some(Ipc::new()?);
        }
        let id = self.id.to_string();
        let ipc = self.ipc.as_mut().unwrap();
        if ipc.has_addr(addr) {
            return Err(Error::AlreadyConnected(addr.to_owned()));
        }
        match opts.role {
            Role::Publisher => ipc.listen(addr, &address)?,
            Role::Subscriber => {
                let t = ipc.connect(addr, &address, opts)?;
                ipc.send(
                    t,
                    &Msg::Hello {
                        name: id.clone(),
                        publisher: false,
                        writable: opts.writable,
                        subscribe: opts.subscribe,
                    },
                );
                if opts.writable {
                    let changes = snapshot(&Path::root(), &self.root, Some(&id));
                    if !changes.is_empty() {
                        ipc.send(
                            t,
                            &Msg::Patch {
                                origin: id,
                                changes,
                            },
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// Close the channel opened with `addr` (libydb `ydb_disconnect`).
    pub fn disconnect(&mut self, addr: &str) -> Result<()> {
        if self.ipc.as_mut().is_some_and(|ipc| ipc.close_addr(addr)) {
            Ok(())
        } else {
            Err(Error::NotConnected(addr.to_owned()))
        }
    }

    /// True if any channel is open.
    pub fn is_connected(&self) -> bool {
        self.ipc.as_ref().is_some_and(Ipc::has_channels)
    }

    /// The instances currently connected to this one.
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.ipc.as_ref().map_or_else(Vec::new, |i| {
            i.conns.values().filter_map(|c| c.peer.clone()).collect()
        })
    }

    /// The epoll file descriptor that becomes readable when [`Ydb::serve`]
    /// has work, for use in an external event loop (libydb `ydb_fd`).
    pub fn fd(&self) -> Option<RawFd> {
        self.ipc.as_ref().map(Ipc::fd)
    }

    /// Process IPC traffic, waiting up to `timeout` (`None` waits forever)
    /// for something to happen (libydb `ydb_serve`). Returns the number of
    /// events handled.
    pub fn serve(&mut self, timeout: Option<Duration>) -> Result<usize> {
        let ipc = self
            .ipc
            .as_mut()
            .ok_or_else(|| Error::NotConnected("no channel is open".into()))?;
        let events = ipc.poll(timeout)?;
        let n = events.len();
        for ev in events {
            match ev {
                IpcEvent::Accepted(t) => {
                    let hello = Msg::Hello {
                        name: self.id.to_string(),
                        publisher: true,
                        writable: true,
                        subscribe: true,
                    };
                    self.ipc_mut().send(t, &hello);
                }
                IpcEvent::Message(t, m) => self.on_message(t, m),
                IpcEvent::Closed { addr, peer } => {
                    log::info!(
                        "ydb: {} disconnected from {addr}",
                        peer.as_ref().map_or("peer", |p| p.name.as_str())
                    );
                    if peer.as_ref().is_some_and(|p| p.publisher) {
                        let ids: Vec<u64> = self.pending_sync.keys().copied().collect();
                        for id in ids {
                            self.pending_sync.remove(&id);
                            self.failed_sync.insert(id);
                        }
                    }
                }
            }
        }
        Ok(n)
    }

    /// Serve until every queued message has been written (or the timeout set
    /// with [`Ydb::set_timeout`] expires).
    pub fn flush(&mut self) -> Result<()> {
        let deadline = Instant::now() + self.timeout;
        while self.ipc.as_ref().is_some_and(Ipc::pending_output) {
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Timeout);
            }
            self.serve(Some((deadline - now).min(Duration::from_millis(50))))?;
        }
        Ok(())
    }

    /// Ask the publisher(s) to refresh `path` (running their read hooks) and
    /// wait for the result (libydb `ydb_sync`). Does nothing without an
    /// outbound channel.
    pub fn sync(&mut self, path: &str) -> Result<()> {
        let p = Expr::parse(path)?.concrete_prefix();
        self.sync_path(&p)
    }

    fn sync_path(&mut self, p: &Path) -> Result<()> {
        let Some(ipc) = self.ipc.as_mut() else {
            return Ok(());
        };
        let outs: Vec<Token> = ipc
            .conns
            .iter()
            .filter(|(_, c)| c.outbound)
            .map(|(t, _)| *t)
            .collect();
        if outs.is_empty() {
            return Ok(());
        }
        self.sync_seq += 1;
        let id = self.sync_seq;
        for t in &outs {
            ipc.send(
                *t,
                &Msg::SyncRequest {
                    id,
                    paths: vec![p.clone()],
                },
            );
        }
        self.pending_sync.insert(id, outs.len());
        let deadline = Instant::now() + self.timeout;
        while self.pending_sync.contains_key(&id) {
            let now = Instant::now();
            if now >= deadline {
                self.pending_sync.remove(&id);
                return Err(Error::Timeout);
            }
            self.serve(Some(deadline - now))?;
        }
        if self.failed_sync.remove(&id) {
            return Err(Error::NotConnected(
                "publisher closed the connection".into(),
            ));
        }
        Ok(())
    }

    /// Write at `path` in the instance that owns the data there (the origin
    /// of the deepest existing node on the path), instead of locally
    /// (libydb `ydb_whisper_merge`). Takes an assignment like
    /// [`Ydb::write_path`]. Data owned by this instance is written locally.
    pub fn whisper_write(&mut self, assignment: &str) -> Result<()> {
        let (expr, node) = assignment_node(assignment)?;
        self.whisper(&expr, WhisperOp::Write, Some(node))
    }

    /// Delete at `path` in the instance that owns the data (libydb
    /// `ydb_whisper_delete`).
    pub fn whisper_delete(&mut self, path: &str) -> Result<()> {
        let expr = Expr::parse(path)?;
        self.whisper(&expr, WhisperOp::Delete, None)
    }

    fn whisper(&mut self, expr: &Expr, op: WhisperOp, node: Option<Node>) -> Result<()> {
        let targets = resolve_for_write(&self.root, expr)?;
        for p in targets {
            let owner = self.owner_of(&p);
            match owner {
                Some(o) if *o != *self.id => {
                    let msg = Msg::Whisper {
                        target: o.to_string(),
                        from: self.id.to_string(),
                        op,
                        path: p,
                        yaml: node.as_ref().map(Node::to_yaml),
                    };
                    let to = self
                        .route(&o, None)
                        .ok_or_else(|| Error::NotConnected(o.to_string()))?;
                    self.ipc_mut().send(to, &msg);
                }
                _ => self.apply_whisper(op, &p, node.clone())?,
            }
        }
        Ok(())
    }

    fn apply_whisper(&mut self, op: WhisperOp, p: &Path, node: Option<Node>) -> Result<()> {
        self.local(|ed, root| match op {
            WhisperOp::Write => ed.merge_at(root, p, node.unwrap_or_else(Node::null)),
            WhisperOp::Delete => ed.delete_at(root, p).map(|_| ()),
        })
    }

    fn owner_of(&self, p: &Path) -> Option<Arc<str>> {
        let mut cur = &self.root;
        let mut owner = cur.origin.clone();
        for seg in p.segments() {
            match cur.child(seg) {
                Some(c) => {
                    if c.origin.is_some() {
                        owner.clone_from(&c.origin);
                    }
                    cur = c;
                }
                None => break,
            }
        }
        owner
    }

    /// Connection to send a message for instance `target` on: a direct
    /// peer, otherwise our publisher.
    fn route(&self, target: &str, except: Option<Token>) -> Option<Token> {
        let ipc = self.ipc.as_ref()?;
        ipc.conns
            .iter()
            .find(|(t, c)| Some(**t) != except && c.peer.as_ref().is_some_and(|p| p.name == target))
            .or_else(|| {
                ipc.conns
                    .iter()
                    .find(|(t, c)| Some(**t) != except && c.outbound)
            })
            .map(|(t, _)| *t)
    }

    fn ipc_mut(&mut self) -> &mut Ipc {
        self.ipc.as_mut().expect("ipc is open")
    }

    fn intern(&mut self, origin: &str) -> Arc<str> {
        if let Some(a) = self.origins.get(origin) {
            return a.clone();
        }
        let a: Arc<str> = origin.into();
        self.origins.insert(origin.to_owned(), a.clone());
        a
    }

    /// Send local changes to subscribers, and to our publisher if writable.
    fn publish(&mut self, changes: &[Change]) {
        let Some(ipc) = self.ipc.as_mut() else { return };
        if changes.is_empty() {
            return;
        }
        let targets: Vec<Token> = ipc
            .conns
            .iter()
            .filter(|(_, c)| {
                if c.outbound {
                    c.opts.writable
                } else {
                    c.peer.as_ref().is_some_and(|p| p.subscribe)
                }
            })
            .map(|(t, _)| *t)
            .collect();
        if targets.is_empty() {
            return;
        }
        let msg = Ipc::encode(&Msg::Patch {
            origin: self.id.to_string(),
            changes: changes.iter().map(WireChange::from_change).collect(),
        });
        for t in targets {
            ipc.send_bytes(t, msg.clone());
        }
    }

    /// Forward a remote patch to our own subscribers (except `from`).
    fn relay(&mut self, from: Token, origin: String, changes: Vec<WireChange>) {
        let Some(ipc) = self.ipc.as_mut() else { return };
        let targets: Vec<Token> = ipc
            .conns
            .iter()
            .filter(|(t, c)| {
                **t != from && !c.outbound && c.peer.as_ref().is_some_and(|p| p.subscribe)
            })
            .map(|(t, _)| *t)
            .collect();
        if targets.is_empty() {
            return;
        }
        let msg = Ipc::encode(&Msg::Patch { origin, changes });
        for t in targets {
            ipc.send_bytes(t, msg.clone());
        }
    }

    fn apply_wire(&mut self, changes: &[WireChange], default_origin: &str) -> Vec<Change> {
        let mut out = Vec::new();
        for wc in changes {
            let origin = self.intern(wc.origin.as_deref().unwrap_or(default_origin));
            let mut ed = Editor {
                changes: &mut out,
                origin: Some(origin),
            };
            let r = match wc.op() {
                Ok(Op::Delete) => ed.delete_at(&mut self.root, &wc.path).map(|_| ()),
                Ok(_) => wc.node().and_then(|n| {
                    for (p, n) in prepared(&self.schema, &self.mounts, false, n, &wc.path)? {
                        ed.merge_at(&mut self.root, &p, n)?;
                    }
                    Ok(())
                }),
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                log::warn!(
                    "ydb: remote change at {} from {default_origin} rejected: {e}",
                    wc.path
                );
            }
        }
        out
    }

    fn on_message(&mut self, t: Token, msg: Msg) {
        let Some(conn) = self.ipc.as_ref().and_then(|i| i.conns.get(&t)) else {
            return;
        };
        let outbound = conn.outbound;
        let peer = conn.peer.clone();
        match msg {
            Msg::Hello {
                name,
                publisher,
                writable,
                subscribe,
            } => {
                let info = PeerInfo {
                    name,
                    publisher,
                    writable,
                    subscribe,
                };
                log::info!("ydb: {} connected", info.name);
                if let Some(c) = self.ipc_mut().conns.get_mut(&t) {
                    c.peer = Some(info);
                }
                if !outbound && subscribe {
                    let changes = snapshot(&Path::root(), &self.root, None);
                    let origin = self.id.to_string();
                    self.ipc_mut().send(t, &Msg::Patch { origin, changes });
                }
            }
            Msg::Patch { origin, changes } => {
                if !outbound && !peer.as_ref().is_some_and(|p| p.writable) {
                    log::warn!("ydb: ignoring changes from read-only subscriber {origin}");
                    return;
                }
                let applied = self.apply_wire(&changes, &origin);
                self.dispatch(&applied);
                self.relay(t, origin, changes);
            }
            Msg::SyncRequest { id, paths } => {
                let mut changes = Vec::new();
                for p in &paths {
                    self.run_read_hooks(p);
                    if let Some(n) = self.root.at_path(p) {
                        changes.extend(snapshot(p, n, None));
                    }
                }
                self.ipc_mut().send(t, &Msg::SyncResponse { id, changes });
            }
            Msg::SyncResponse { id, changes } => {
                let origin = peer.map_or_else(|| "unknown".to_owned(), |p| p.name);
                let applied = self.apply_wire(&changes, &origin);
                self.dispatch(&applied);
                if !changes.is_empty() {
                    self.relay(t, origin, changes);
                }
                if let Some(n) = self.pending_sync.get_mut(&id) {
                    *n -= 1;
                    if *n == 0 {
                        self.pending_sync.remove(&id);
                    }
                }
            }
            Msg::Whisper {
                target,
                from,
                op,
                path,
                yaml,
            } => {
                if target == *self.id {
                    let node = match yaml.as_deref().map(parse_documents) {
                        Some(Ok(mut docs)) => docs.drain(..).next().or_else(|| Some(Node::null())),
                        Some(Err(e)) => {
                            log::warn!("ydb: bad whisper from {from}: {e}");
                            return;
                        }
                        None => None,
                    };
                    if let Err(e) = self.apply_whisper(op, &path, node) {
                        log::warn!("ydb: whisper from {from} at {path} failed: {e}");
                    }
                } else if let Some(to) = self.route(&target, Some(t)) {
                    let msg = Msg::Whisper {
                        target,
                        from,
                        op,
                        path,
                        yaml,
                    };
                    self.ipc_mut().send(to, &msg);
                } else {
                    log::warn!("ydb: no route to {target} for whisper from {from}");
                }
            }
        }
    }
}

fn assignment_node(assignment: &str) -> Result<(Expr, Node)> {
    let (expr, v, structured) = parse_assignment_ext(assignment)?;
    let v = v.unwrap_or_default();
    let node = if structured {
        Node::from_yaml(&v)?
    } else {
        Node::scalar(v)
    };
    Ok((expr, node))
}

/// The body of [`Ydb::prepare`], on the parts it needs, so that it can run while
/// the tree is borrowed for writing.
fn prepared(
    schema: &Option<SchemaSet>,
    mounts: &[Mount],
    strict: bool,
    mut node: Node,
    at: &Path,
) -> Result<Vec<(Path, Node)>> {
    let mount_of = |p: &Path| mounts.iter().find_map(|m| m.rel(p).map(|rel| (m, rel)));
    if let Some((m, rel)) = mount_of(at) {
        m.schema.annotate(&mut node, &rel, strict)?;
        return Ok(vec![(at.clone(), node)]);
    }
    let mut taken = Vec::new();
    for m in mounts {
        if let Some(rest) = m.below(at) {
            m.extract(&mut node, rest, &mut at.clone(), &mut taken);
        }
    }
    for (p, n) in taken.iter_mut() {
        if let Some((m, rel)) = mount_of(p) {
            m.schema.annotate(n, &rel, strict)?;
        }
    }
    if let Some(s) = schema {
        s.annotate(&mut node, at, strict)?;
    }
    let mut out = vec![(at.clone(), node)];
    out.extend(taken);
    Ok(out)
}

/// A path given to `encode_json` / `decode_json`: `""` and `"/"` are the root.
fn parse_at(at: &str) -> Result<Path> {
    if at.is_empty() || at == "/" {
        Ok(Path::root())
    } else {
        Path::parse(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn write_read_delete() {
        let mut db = Ydb::new("t");
        db.write("system:\n  hostname: my-machine\n  fan-speed: 100\n  fan-enable: false\n")
            .unwrap();
        assert_eq!(db.get("/system/fan-speed").as_deref(), Some("100"));
        assert_eq!(db.read::<u32>(".system.fan-speed").unwrap(), 100);
        assert!(!db.read::<bool>(".system.fan-enable").unwrap());
        assert_eq!(
            db.root().at(".system.hostname").unwrap().origin(),
            Some(db.id())
        );
        db.write("system:\n  fan-speed: !ydb!delete\n").unwrap();
        assert_eq!(db.get("/system/fan-speed"), None);
        db.delete("system:\n  hostname:\n").unwrap();
        assert_eq!(db.dump("/").unwrap(), "system:\n  fan-enable: false\n");
        assert_eq!(db.write_path(".system.fan[+] = 10").unwrap(), 1);
        assert_eq!(db.write_path("/system/fan/+=20").unwrap(), 1);
        assert_eq!(db.read::<Vec<u8>>(".system.fan").unwrap(), [10, 20]);
        db.write_path(".system.pair = {a: 1, b: [x]}").unwrap();
        assert_eq!(db.get(".system.pair.b[0]").as_deref(), Some("x"));
        db.write_path(".system.text = \"{not: yaml}\"").unwrap();
        assert_eq!(db.get(".system.text").as_deref(), Some("{not: yaml}"));
        db.remove(".system.pair").unwrap();
        db.remove(".system.text").unwrap();
        assert_eq!(db.set(".system.fan[]", "0").unwrap(), 2);
        assert_eq!(db.remove(".system.fan[]").unwrap(), 2);
        assert_eq!(db.node(".system.fan").unwrap().len(), 0);
        db.clear();
        assert_eq!(db.root().len(), 0);
    }

    #[test]
    fn hooks() {
        let mut db = Ydb::new("h");
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let l = log.clone();
        let id = db
            .on_write(".a", move |_, c| l.lock().unwrap().push(c.to_string()))
            .unwrap();
        let batches = Arc::new(Mutex::new(0));
        let b = batches.clone();
        db.on_write_batch("/", move |_, cs| {
            assert!(!cs.is_empty());
            *b.lock().unwrap() += 1;
        })
        .unwrap();
        db.write("a: {x: 1}\nb: 2\n").unwrap();
        db.set(".a.x", "2").unwrap();
        db.set(".a.x", "2").unwrap(); // no change, no batch
        db.remove(".a").unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["c .a", "c .a.x = 1", "r .a.x = 2 (was 1)", "d .a.x", "d .a"]
        );
        assert_eq!(*batches.lock().unwrap(), 3);
        assert!(db.remove_hook(id));
        assert!(!db.remove_hook(id));

        let mut calls = 0;
        db.on_read("/stats", move |_| {
            calls += 1;
            Some(format!("rx: {calls}\n"))
        })
        .unwrap();
        assert_eq!(db.get("/stats/rx").as_deref(), Some("1"));
        assert_eq!(db.get(".stats.rx").as_deref(), Some("2"));
        assert_eq!(db.get("/b").as_deref(), Some("2")); // unrelated path: hook not run
        assert!(db.dump("/").unwrap().contains("rx: 3"));
    }

    #[test]
    fn typed_values() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct If {
            name: String,
            mtu: u16,
            up: bool,
        }
        let mut db = Ydb::new("v");
        db.write_value(
            ".ifs[+]",
            &If {
                name: "eth0".into(),
                mtu: 1500,
                up: true,
            },
        )
        .unwrap();
        db.write_value(
            ".ifs[+]",
            &If {
                name: "eth1".into(),
                mtu: 9000,
                up: false,
            },
        )
        .unwrap();
        let ifs: Vec<If> = db.read(".ifs").unwrap();
        assert_eq!(ifs[1].mtu, 9000);
        let hit = db.query(".ifs[] | select(.up == false) | .name").unwrap();
        assert_eq!(hit[0].1.as_str(), Some("eth1"));
        assert!(matches!(db.read::<If>(".nope"), Err(Error::NotFound(_))));
    }
}
