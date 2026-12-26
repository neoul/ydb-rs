//! The data tree node.

use crate::names::{is_identifier, local_name, Names};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::ops::ControlFlow;

use indexmap::IndexMap;

use crate::error::Result;
use crate::path::{Expr, Path, Seg};
use crate::yang::{self, Schema};

/// Tag that marks a node for deletion inside [`Ydb::write`](crate::Ydb::write) input.
pub const DELETE_TAG: &str = "!ydb!delete";

/// The shape of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A leaf value (always stored as a string).
    Scalar,
    /// A mapping with keys kept in sorted order (`!!map`, `!!set`).
    Map,
    /// A mapping that keeps insertion order (`!!omap`).
    OMap,
    /// A sequence (`!!seq`).
    Seq,
}

/// The content of a node.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A leaf value. The empty string represents YAML null.
    Scalar(String),
    /// Sorted mapping.
    Map(Names<BTreeMap<String, Node>>),
    /// Insertion-ordered mapping.
    OMap(Names<IndexMap<String, Node>>),
    /// Sequence.
    Seq(VecDeque<Node>),
}

/// A node of the YAML data tree.
///
/// Scalars are stored as strings without type conversion, as in libydb; tags
/// such as `!!binary` are kept and written back out. Use
/// [`from_node`](crate::from_node) to convert a node into a typed Rust value.
///
/// A node can carry metadata annotations (RFC 7952): `module:name` → value. They are
/// beside the node and are not data: a comparison of nodes does not see them.
#[derive(Clone)]
pub struct Node {
    pub(crate) value: Value,
    pub(crate) tag: Option<String>,
    pub(crate) meta: Option<Box<Metadata>>,
    /// When the hub changed the node, in milliseconds since 1970. 0 is no time. It is not
    /// data, as the annotations (docs/node-metadata-design.md).
    pub(crate) modified: u64,
}

/// The metadata annotations of a node: `module:name` → value (RFC 7952 §5.2.1).
pub type Metadata = BTreeMap<String, String>;

impl PartialEq for Node {
    /// Compares value and tag. The metadata annotations are not compared.
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value && self.tag == other.tag
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("Node");
        d.field("value", &self.value);
        if let Some(t) = &self.tag {
            d.field("tag", t);
        }
        if let Some(m) = &self.meta {
            d.field("meta", m);
        }
        d.finish()
    }
}

impl Default for Node {
    /// An empty sorted mapping.
    fn default() -> Self {
        Node::map()
    }
}

impl fmt::Display for Node {
    /// The node as a YAML document.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::emit::to_yaml(self))
    }
}

/// The key of a child node: a mapping key or a sequence index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key<'a> {
    /// Mapping key.
    Name(&'a str),
    /// Sequence index.
    Index(usize),
}

impl Key<'_> {
    /// Convert to an owned path segment.
    pub fn to_seg(self) -> Seg {
        match self {
            Key::Name(k) => Seg::Key(k.to_owned()),
            Key::Index(i) => Seg::Index(i),
        }
    }
}

impl fmt::Display for Key<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Name(k) => f.write_str(k),
            Key::Index(i) => write!(f, "{i}"),
        }
    }
}

/// Iterator over the children of a node.
pub struct Children<'a>(ChildIter<'a>);

enum ChildIter<'a> {
    Empty,
    Map(std::collections::btree_map::Iter<'a, String, Node>),
    OMap(indexmap::map::Iter<'a, String, Node>),
    Seq(std::iter::Enumerate<std::collections::vec_deque::Iter<'a, Node>>),
}

impl<'a> Iterator for Children<'a> {
    type Item = (Key<'a>, &'a Node);
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            ChildIter::Empty => None,
            ChildIter::Map(it) => it.next().map(|(k, v)| (Key::Name(k.as_str()), v)),
            ChildIter::OMap(it) => it.next().map(|(k, v)| (Key::Name(k.as_str()), v)),
            ChildIter::Seq(it) => it.next().map(|(i, v)| (Key::Index(i), v)),
        }
    }
}

impl DoubleEndedIterator for Children<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            ChildIter::Empty => None,
            ChildIter::Map(it) => it.next_back().map(|(k, v)| (Key::Name(k.as_str()), v)),
            ChildIter::OMap(it) => it.next_back().map(|(k, v)| (Key::Name(k.as_str()), v)),
            ChildIter::Seq(it) => it.next_back().map(|(i, v)| (Key::Index(i), v)),
        }
    }
}

/// Options for [`Node::walk`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WalkOptions {
    /// Only visit nodes without children (scalars and empty containers).
    pub leaf_only: bool,
    /// Only visit scalars.
    pub value_only: bool,
    /// Within each container, visit leaf children before branch children.
    pub leaf_first: bool,
}

impl Node {
    /// A scalar node.
    pub fn scalar(v: impl Into<String>) -> Self {
        Node {
            value: Value::Scalar(v.into()),
            tag: None,
            meta: None,
            modified: 0,
        }
    }
    /// A null (empty) scalar.
    pub fn null() -> Self {
        Node::scalar("")
    }
    /// An empty sorted mapping.
    pub fn map() -> Self {
        Node {
            value: Value::Map(Default::default()),
            tag: None,
            meta: None,
            modified: 0,
        }
    }
    /// An empty ordered mapping (`!!omap`).
    pub fn omap() -> Self {
        Node {
            value: Value::OMap(Default::default()),
            tag: None,
            meta: None,
            modified: 0,
        }
    }
    /// An empty sequence.
    pub fn seq() -> Self {
        Node {
            value: Value::Seq(VecDeque::new()),
            tag: None,
            meta: None,
            modified: 0,
        }
    }
    /// An empty node of the given kind.
    pub fn empty(kind: Kind) -> Self {
        match kind {
            Kind::Scalar => Node::null(),
            Kind::Map => Node::map(),
            Kind::OMap => Node::omap(),
            Kind::Seq => Node::seq(),
        }
    }
    /// Parse the first document of a YAML string. An empty input gives an empty map.
    pub fn from_yaml(yaml: &str) -> Result<Node> {
        Ok(crate::yaml::parse_documents(yaml)?
            .into_iter()
            .next()
            .unwrap_or_default())
    }

    /// Set the tag (builder style). Use the short form, e.g. `!!binary`.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = Some(tag.into());
        self
    }
    /// Set the tag.
    pub fn set_tag(&mut self, tag: Option<String>) {
        self.tag = tag;
    }

    /// Insert or replace a child of a mapping (builder style). A scalar or
    /// sequence is turned into a sorted mapping first.
    pub fn with(mut self, key: impl Into<String>, child: Node) -> Self {
        self.insert(key, child);
        self
    }
    /// Insert or replace a child of a mapping. A scalar or sequence is turned
    /// into a sorted mapping first. Returns the previous child.
    pub fn insert(&mut self, key: impl Into<String>, child: Node) -> Option<Node> {
        if !self.is_mapping() {
            self.value = Value::Map(Default::default());
        }
        match &mut self.value {
            Value::Map(m) => m.insert(key.into(), child),
            Value::OMap(m) => m.insert(key.into(), child),
            _ => unreachable!(),
        }
    }
    /// Append to a sequence (builder style). Other kinds become a sequence first.
    pub fn with_item(mut self, child: Node) -> Self {
        self.push(child);
        self
    }
    /// Append to a sequence. Other kinds become a sequence first.
    pub fn push(&mut self, child: Node) {
        if !matches!(self.value, Value::Seq(_)) {
            self.value = Value::Seq(VecDeque::new());
        }
        if let Value::Seq(q) = &mut self.value {
            q.push_back(child);
        }
    }

    /// The shape of this node.
    pub fn kind(&self) -> Kind {
        match self.value {
            Value::Scalar(_) => Kind::Scalar,
            Value::Map(_) => Kind::Map,
            Value::OMap(_) => Kind::OMap,
            Value::Seq(_) => Kind::Seq,
        }
    }
    /// The content of this node.
    pub fn value(&self) -> &Value {
        &self.value
    }
    /// The explicit tag (`!!str`, `!!binary`, `!!set`, `!custom`...), if any.
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }
    /// True for a leaf value.
    pub fn is_scalar(&self) -> bool {
        matches!(self.value, Value::Scalar(_))
    }
    /// True for a sorted or ordered mapping.
    pub fn is_mapping(&self) -> bool {
        matches!(self.value, Value::Map(_) | Value::OMap(_))
    }
    /// True for a sequence.
    pub fn is_seq(&self) -> bool {
        matches!(self.value, Value::Seq(_))
    }
    /// True for a container (mapping or sequence).
    pub fn is_branch(&self) -> bool {
        !self.is_scalar()
    }
    /// True for a null scalar or a container without children.
    pub fn is_empty(&self) -> bool {
        match &self.value {
            Value::Scalar(s) => s.is_empty(),
            _ => self.len() == 0,
        }
    }
    /// True for a scalar or an empty container.
    pub fn is_leaf(&self) -> bool {
        self.is_scalar() || self.is_empty()
    }
    /// Number of children (0 for scalars).
    pub fn len(&self) -> usize {
        match &self.value {
            Value::Scalar(_) => 0,
            Value::Map(m) => m.len(),
            Value::OMap(m) => m.len(),
            Value::Seq(q) => q.len(),
        }
    }
    /// The scalar value, or `None` for containers.
    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            Value::Scalar(s) => Some(s),
            _ => None,
        }
    }

    /// Child by mapping key, or by index (decimal string) for sequences.
    ///
    /// Module-qualified names (RFC 7951) match their local names both ways:
    /// `ipv4` finds a stored `ietf-ip:ipv4` and the reverse.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.value {
            Value::Map(m) => m
                .get(key)
                .or_else(|| self.resolve_key(key).and_then(|k| m.get(k))),
            Value::OMap(m) => m
                .get(key)
                .or_else(|| self.resolve_key(key).and_then(|k| m.get(k))),
            Value::Seq(q) => key.parse::<usize>().ok().and_then(|i| q.get(i)),
            Value::Scalar(_) => None,
        }
    }
    /// Sequence entry by index.
    pub fn get_index(&self, i: usize) -> Option<&Node> {
        match &self.value {
            Value::Seq(q) => q.get(i),
            _ => None,
        }
    }
    pub(crate) fn child(&self, seg: &Seg) -> Option<&Node> {
        if let Seg::Keys(kv) = seg {
            return match &self.value {
                Value::Seq(q) => q.iter().find(|n| matches_kv(n, kv)),
                Value::Map(_) | Value::OMap(_) => match self.list_internal_key(seg) {
                    Some(k) => self.get(&k),
                    None => self.children().map(|(_, n)| n).find(|n| matches_kv(n, kv)),
                },
                Value::Scalar(_) => None,
            };
        }
        match &self.value {
            Value::Seq(q) => seg.as_index().and_then(|i| q.get(i)),
            Value::Map(_) | Value::OMap(_) => self.get(seg.as_key().as_ref()),
            Value::Scalar(_) => None,
        }
    }

    /// The stored key that `key` refers to: itself, or the same name with a `module:`
    /// qualifier on one side only (RFC 7951 §4). Names of two modules are two names.
    ///
    /// Only YANG identifiers (RFC 7950 §6.2) are names. A key such as an address is matched
    /// as it is, and so is the key of a list entry, which is a value. A name without a
    /// qualifier is compared with every key, but only in a mapping that has a qualified one.
    pub(crate) fn resolve_key(&self, key: &str) -> Option<&str> {
        match &self.value {
            Value::Map(m) => {
                self.resolve_in(key, m.get_key_value(key), m.keys(), m.qualified(), |k| {
                    m.get_key_value(k).map(|(k, _)| k)
                })
            }
            Value::OMap(m) => {
                self.resolve_in(key, m.get_key_value(key), m.keys(), m.qualified(), |k| {
                    m.get_key_value(k).map(|(k, _)| k)
                })
            }
            _ => None,
        }
    }

    fn resolve_in<'a>(
        &'a self,
        key: &str,
        exact: Option<(&'a String, &'a Node)>,
        keys: impl Iterator<Item = &'a String>,
        qualified: usize,
        find: impl Fn(&str) -> Option<&'a String>,
    ) -> Option<&'a str> {
        if let Some((k, _)) = exact {
            return Some(k);
        }
        if matches!(self.schema(), Some(Schema::List { .. })) {
            return None;
        }
        if let Some(local) = local_name(key) {
            return find(local).map(String::as_str);
        }
        if qualified == 0 || !is_identifier(key) {
            return None;
        }
        let mut hits = keys.filter(|k| local_name(k) == Some(key));
        match (hits.next(), hits.next()) {
            (Some(k), None) => Some(k.as_str()),
            _ => None,
        }
    }

    pub(crate) fn child_mut(&mut self, seg: &Seg) -> Option<&mut Node> {
        if let Seg::Keys(kv) = seg {
            let internal = self.list_internal_key(seg);
            return match &mut self.value {
                Value::Seq(q) => q.iter_mut().find(|n| matches_kv(n, kv)),
                Value::Map(m) => match internal {
                    Some(k) => m.get_mut(&k),
                    None => m.values_mut().find(|n| matches_kv(n, kv)),
                },
                Value::OMap(m) => match internal {
                    Some(k) => m.get_mut(&k),
                    None => m.values_mut().find(|n| matches_kv(n, kv)),
                },
                Value::Scalar(_) => None,
            };
        }
        let key = match &self.value {
            Value::Map(_) | Value::OMap(_) => {
                let k = seg.as_key();
                Some(
                    self.resolve_key(&k)
                        .map_or_else(|| k.into_owned(), str::to_owned),
                )
            }
            _ => None,
        };
        match &mut self.value {
            Value::Seq(q) => seg.as_index().and_then(move |i| q.get_mut(i)),
            Value::Map(m) => m.get_mut(key.as_deref().unwrap()),
            Value::OMap(m) => m.get_mut(key.as_deref().unwrap()),
            Value::Scalar(_) => None,
        }
    }

    /// The storage key of a list entry addressed by `seg`, if this node is a
    /// keyed YANG list.
    pub(crate) fn list_internal_key(&self, seg: &Seg) -> Option<String> {
        let (_, keys, _) = yang::list_keys(self)?;
        yang::seg_entry_key(&keys, seg).ok().map(|(k, _)| k)
    }

    /// The YANG meaning of this node, from its `!ydb!` tag.
    pub fn schema(&self) -> Option<Schema> {
        self.tag.as_deref().and_then(Schema::from_tag)
    }

    /// Children with their path segments: `[name=eth0]` for YANG list
    /// entries, `[i]` for sequence entries, `.key` otherwise.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = (Seg, &Node)> + '_ {
        let keys = yang::list_keys(self).map(|(_, k, _)| k);
        self.children().map(move |(k, n)| {
            let seg = match (&keys, k) {
                (Some(ks), Key::Name(name)) => yang::entry_seg(ks, name),
                _ => k.to_seg(),
            };
            (seg, n)
        })
    }

    /// The entry that `seg` names, with its place and its segment as
    /// [`Node::entries`] gives them. It does not make the segments of the other entries.
    pub(crate) fn entry_at(&self, seg: &Seg) -> Option<(usize, Seg, &Node)> {
        let found = self.child(seg)?;
        let (pos, (key, node)) = self
            .children()
            .enumerate()
            .find(|(_, (_, n))| std::ptr::eq(*n, found))?;
        let keys = yang::list_keys(self).map(|(_, k, _)| k);
        let seg = match (&keys, key) {
            (Some(ks), Key::Name(name)) => yang::entry_seg(ks, name),
            (_, key) => key.to_seg(),
        };
        Some((pos, seg, node))
    }

    /// Node at a concrete path relative to this node.
    pub fn at_path(&self, path: &Path) -> Option<&Node> {
        path.segments().iter().try_fold(self, |n, s| n.child(s))
    }
    /// First node matching a path expression (slash or yq syntax).
    /// Invalid expressions give `None`.
    pub fn at(&self, expr: &str) -> Option<&Node> {
        let e = Expr::parse(expr).ok()?;
        crate::query::select(self, &e)
            .into_iter()
            .next()
            .map(|(_, n)| n)
    }
    /// Every node matching a path expression, with its concrete path.
    pub fn query(&self, expr: &str) -> Result<Vec<(Path, &Node)>> {
        let e = Expr::parse(expr)?;
        Ok(crate::query::select(self, &e))
    }

    /// Iterate over direct children.
    pub fn children(&self) -> Children<'_> {
        Children(match &self.value {
            Value::Scalar(_) => ChildIter::Empty,
            Value::Map(m) => ChildIter::Map(m.iter()),
            Value::OMap(m) => ChildIter::OMap(m.iter()),
            Value::Seq(q) => ChildIter::Seq(q.iter().enumerate()),
        })
    }

    /// Visit descendants depth-first (the node itself is not visited).
    /// Paths given to the callback are relative to this node. Return
    /// `ControlFlow::Break(())` to stop early.
    pub fn walk<F>(&self, opts: WalkOptions, mut f: F) -> ControlFlow<()>
    where
        F: FnMut(&Path, &Node) -> ControlFlow<()>,
    {
        let mut path = Path::root();
        self.walk_inner(&opts, &mut path, &mut f)
    }

    fn walk_inner<F>(&self, opts: &WalkOptions, path: &mut Path, f: &mut F) -> ControlFlow<()>
    where
        F: FnMut(&Path, &Node) -> ControlFlow<()>,
    {
        let visit = |n: &Node, opts: &WalkOptions| -> bool {
            (!opts.value_only || n.is_scalar()) && (!opts.leaf_only || n.is_leaf())
        };
        let run = |leaves: bool, path: &mut Path, f: &mut F| -> ControlFlow<()> {
            for (seg, child) in self.entries() {
                if opts.leaf_first && child.is_leaf() != leaves {
                    continue;
                }
                path.push(seg);
                let r = (|| {
                    if visit(child, opts) {
                        f(path, child)?;
                    }
                    child.walk_inner(opts, path, f)
                })();
                path.pop();
                r?;
            }
            ControlFlow::Continue(())
        };
        if opts.leaf_first {
            run(true, path, f)?;
            run(false, path, f)
        } else {
            run(true, path, f)
        }
    }

    /// Render as YAML.
    pub fn to_yaml(&self) -> String {
        crate::emit::to_yaml(self)
    }

    /// Convert to JSON. Scalars become strings (null scalars become `null`);
    /// ordered mappings keep their order. YANG-annotated nodes follow
    /// RFC 7951: lists become arrays of entries and typed leaves get their
    /// JSON type (`uint16` → number, `boolean` → bool, `empty` → `[null]`,
    /// 64-bit integers and `decimal64` → string).
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        // RFC 7951 for YANG-annotated nodes: typed leaf values, lists as arrays.
        match (self.schema(), &self.value) {
            (Some(Schema::Leaf(t)), Value::Scalar(s)) => return t.json(s),
            (Some(Schema::List { keys, .. }), Value::OMap(m)) if !keys.is_empty() => {
                return J::Array(m.values().map(Node::to_json).collect())
            }
            (Some(Schema::List { keys, .. }), Value::Map(m)) if !keys.is_empty() => {
                return J::Array(m.values().map(Node::to_json).collect())
            }
            _ => {}
        }
        match &self.value {
            Value::Scalar(s) if s.is_empty() => J::Null,
            Value::Scalar(s) => J::String(s.clone()),
            Value::Map(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), v.to_json())).collect()),
            Value::OMap(m) => J::Object(m.iter().map(|(k, v)| (k.clone(), v.to_json())).collect()),
            Value::Seq(q) => J::Array(q.iter().map(Node::to_json).collect()),
        }
    }

    /// Build from JSON. Numbers and booleans are stored as their text; JSON
    /// objects become sorted mappings.
    pub fn from_json(v: &serde_json::Value) -> Node {
        use serde_json::Value as J;
        match v {
            J::Null => Node::null(),
            J::Bool(b) => Node::scalar(b.to_string()),
            J::Number(n) => Node::scalar(n.to_string()),
            J::String(s) => Node::scalar(s.clone()),
            J::Array(a) => Node {
                value: Value::Seq(a.iter().map(Node::from_json).collect()),
                tag: None,
                meta: None,
                modified: 0,
            },
            J::Object(o) => Node {
                value: Value::Map(
                    o.iter()
                        .map(|(k, v)| (k.clone(), Node::from_json(v)))
                        .collect(),
                ),
                tag: None,
                meta: None,
                modified: 0,
            },
        }
    }

    /// The value of the metadata annotation `module:name` of this node (RFC 7952).
    pub fn metadata(&self, name: &str) -> Option<&str> {
        self.meta.as_ref()?.get(name).map(String::as_str)
    }

    /// Every metadata annotation of this node.
    pub fn metadata_entries(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.meta
            .iter()
            .flat_map(|m| m.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }

    /// Set the metadata annotation `module:name`. The value is not checked here: a
    /// write with a YANG schema checks it.
    pub fn set_metadata(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.meta
            .get_or_insert_with(Default::default)
            .insert(name.into(), value.into());
    }

    /// The `@name` value beside this node, if it is a scalar or a sequence
    /// of scalars with annotations (RFC 7952 §5.2.3, §5.2.4).
    pub(crate) fn metadata_beside(&self) -> Option<Node> {
        fn object(m: &Metadata) -> Node {
            Node::from_iter_map(m.iter().map(|(k, v)| (k.clone(), Node::scalar(v.clone()))))
        }
        match &self.value {
            Value::Scalar(_) => self.meta.as_deref().map(object),
            Value::Seq(items) if items.iter().all(Node::is_scalar) => {
                let mut out: Vec<Node> = items
                    .iter()
                    .map(|i| i.meta.as_deref().map_or_else(Node::null, object))
                    .collect();
                while out.last().is_some_and(|n| n.is_null_scalar()) {
                    out.pop();
                }
                (!out.is_empty()).then(|| Node {
                    value: Value::Seq(out.into()),
                    tag: None,
                    meta: None,
                    modified: 0,
                })
            }
            _ => None,
        }
    }

    /// A copy of the node whose metadata annotations are keys again, as in the JSON
    /// encoding (RFC 7952 §5.2): `@` in a mapping (a container or list entry), and
    /// `@name` beside a scalar or a sequence of scalars (a leaf or leaf-list). A
    /// sequence gives one metadata object or null per entry, without the nulls at the
    /// end.
    pub fn with_metadata_keys(&self) -> Node {
        fn object(m: &Metadata) -> Node {
            Node::from_iter_map(m.iter().map(|(k, v)| (k.clone(), Node::scalar(v.clone()))))
        }
        fn beside(c: &Node) -> Option<Node> {
            c.metadata_beside()
        }
        let list = matches!(self.schema(), Some(Schema::List { .. }));
        let value = match &self.value {
            Value::Map(m) => {
                let mut out: BTreeMap<String, Node> = BTreeMap::new();
                if let (Some(meta), false) = (&self.meta, list) {
                    out.insert("@".to_owned(), object(meta));
                }
                for (k, c) in m.iter() {
                    out.insert(k.clone(), c.with_metadata_keys());
                    if let Some(b) = beside(c) {
                        out.insert(format!("@{k}"), b);
                    }
                }
                Value::Map(out.into())
            }
            Value::OMap(m) => {
                let mut out: IndexMap<String, Node> = IndexMap::new();
                if let (Some(meta), false) = (&self.meta, list) {
                    out.insert("@".to_owned(), object(meta));
                }
                for (k, c) in m.iter() {
                    out.insert(k.clone(), c.with_metadata_keys());
                    if let (Some(b), false) = (beside(c), list) {
                        out.insert(format!("@{k}"), b);
                    }
                }
                Value::OMap(out.into())
            }
            Value::Seq(q) => Value::Seq(q.iter().map(Node::with_metadata_keys).collect()),
            Value::Scalar(v) => Value::Scalar(v.clone()),
        };
        Node {
            value,
            tag: self.tag.clone(),
            meta: None,
            modified: 0,
        }
    }

    // -- crate internals ---------------------------------------------------

    /// A sorted mapping of `entries`.
    fn from_iter_map(entries: impl Iterator<Item = (String, Node)>) -> Node {
        Node {
            value: Value::Map(entries.collect()),
            tag: None,
            meta: None,
            modified: 0,
        }
    }

    /// A null scalar (the placeholder of an entry without annotations).
    fn is_null_scalar(&self) -> bool {
        matches!(&self.value, Value::Scalar(s) if s.is_empty())
    }

    /// Add the annotations `m` to this node. A name that it has takes the new value.
    pub(crate) fn merge_metadata(&mut self, m: Option<Box<Metadata>>) {
        if let Some(m) = m {
            self.meta.get_or_insert_with(Default::default).extend(*m);
        }
    }

    /// Same kind and tag, no children (or a clone for scalars).
    pub(crate) fn shell(&self) -> Node {
        let value = match &self.value {
            Value::Scalar(s) => Value::Scalar(s.clone()),
            Value::Map(_) => Value::Map(Default::default()),
            Value::OMap(_) => Value::OMap(Default::default()),
            Value::Seq(_) => Value::Seq(VecDeque::new()),
        };
        Node {
            value,
            tag: self.tag.clone(),
            meta: None,
            modified: 0,
        }
    }

    pub(crate) fn is_delete_marker(&self) -> bool {
        self.tag.as_deref() == Some(DELETE_TAG)
    }

    /// Remove `!ydb!delete` markers from a subtree that is about to be created.
    pub(crate) fn strip_delete_markers(&mut self) {
        if self.is_delete_marker() {
            self.tag = None;
        }
        match &mut self.value {
            Value::Scalar(_) => {}
            Value::Map(m) => {
                m.retain(|_, c| !c.is_delete_marker());
                m.values_mut().for_each(Node::strip_delete_markers);
            }
            Value::OMap(m) => {
                m.retain(|_, c| !c.is_delete_marker());
                m.values_mut().for_each(Node::strip_delete_markers);
            }
            Value::Seq(q) => {
                q.retain(|c| !c.is_delete_marker());
                q.iter_mut().for_each(Node::strip_delete_markers);
            }
        }
    }
}

/// True if `n` has every `key = value` of `kv` (`.` is the node's own value).
pub(crate) fn matches_kv(n: &Node, kv: &[(String, String)]) -> bool {
    kv.iter().all(|(k, v)| {
        let got = if k == "." {
            n.as_str()
        } else {
            n.get(k).and_then(Node::as_str)
        };
        got == Some(v.as_str())
    })
}

impl From<&str> for Node {
    fn from(s: &str) -> Self {
        Node::scalar(s)
    }
}

impl From<String> for Node {
    fn from(s: String) -> Self {
        Node::scalar(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Node {
        Node::from_yaml("a:\n  x: 1\n  list: [p, q]\nb: 2\nc: {}\n").unwrap()
    }

    #[test]
    fn navigation() {
        let n = sample();
        assert_eq!(n.at("/a/x").and_then(Node::as_str), Some("1"));
        assert_eq!(n.at(".a.list[1]").and_then(Node::as_str), Some("q"));
        assert_eq!(n.at(".a.list[-1]").and_then(Node::as_str), Some("q"));
        assert_eq!(n.at("/a/list/0").and_then(Node::as_str), Some("p"));
        assert!(n.at(".nope").is_none());
        assert_eq!(n.len(), 3);
        assert!(n.get("c").unwrap().is_leaf());
    }

    #[test]
    fn walk_paths() {
        let n = sample();
        let mut seen = vec![];
        let _ = n.walk(
            WalkOptions {
                value_only: true,
                ..Default::default()
            },
            |p, v| {
                seen.push(format!("{p}={}", v.as_str().unwrap()));
                ControlFlow::Continue(())
            },
        );
        assert_eq!(seen, vec![".a.list[0]=p", ".a.list[1]=q", ".a.x=1", ".b=2"]);

        let mut first = vec![];
        let _ = n.walk(
            WalkOptions {
                leaf_first: true,
                ..Default::default()
            },
            |p, _| {
                first.push(p.to_string());
                ControlFlow::Continue(())
            },
        );
        assert_eq!(first[..2], [".b".to_string(), ".c".to_string()]);

        let mut count = 0;
        let r = n.walk(WalkOptions::default(), |_, _| {
            count += 1;
            if count == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert!(r.is_break());
        assert_eq!(count, 2);
    }

    #[test]
    fn json_round_trip() {
        let n = sample();
        let j = n.to_json();
        assert_eq!(j["a"]["list"][1], "q");
        assert_eq!(Node::from_json(&j), n);
    }
}
