//! JSON encoding of YANG data (RFC 7951), driven by the schema.
//!
//! [`SchemaSet::to_json`] writes data as RFC 7951 describes: member names are
//! the node name, qualified with the module name (`mod:name`) at the top level
//! and wherever the module differs from the parent's (§4); a list is an array
//! of objects (§5.4), a leaf-list an array of values (§5.3), `empty` is
//! `[null]` (§6.9), 64-bit integers and `decimal64` are strings (§6.1), an
//! identityref is qualified when its identity is in another module (§6.8).
//! [`SchemaSet::from_json`] reads it back and checks that each JSON value has
//! the JSON type its YANG type calls for (§6), then returns the node in the
//! form `Ydb::write` takes.
//!
//! RFC 7951 sections read: 3 to 7 in full. Not done: `anyxml` and metadata
//! members (`@`, §5.7), which are rejected on input.

use serde_json::{Map, Value as J};

use super::data::Env;
use super::types::Type;
use super::{data_child, leafref_names, Found, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::yang::LeafType;

/// Schemas attached below the one being encoded: the schema for the node at a
/// concrete path, when that node is the mount point of one.
pub(crate) type MountAt<'a> = &'a dyn Fn(&Path) -> Option<&'a SchemaSet>;

/// What the encoder needs besides the data: the schemas attached below, and whether
/// the metadata annotations go out (RFC 7952 §5.2).
#[derive(Clone, Copy)]
pub(crate) struct Enc<'m> {
    pub mounts: MountAt<'m>,
    pub meta: bool,
}

fn bad<T>(path: &Path, msg: impl Into<String>) -> Result<T> {
    Err(Error::Validation(format!("{path}: {}", msg.into())))
}

impl SchemaSet {
    /// RFC 7951 JSON of the data at `at` in `data` (`Path::root()` for all of
    /// it). At the root the result is the top-level object; at a node it is an
    /// object with that node as its only member (a list entry is wrapped in
    /// its list's array).
    pub fn to_json(&self, data: &Node, at: &Path) -> Result<J> {
        self.encode_with(
            data,
            at,
            Enc {
                mounts: &|_| None,
                meta: false,
            },
        )
    }

    pub(crate) fn encode_with(&self, data: &Node, at: &Path, cx: Enc<'_>) -> Result<J> {
        let Some(node) = data.at_path(at) else {
            return Err(Error::NotFound(format!("{at}")));
        };
        match self.find(at) {
            Some(Found::Root) => Ok(J::Object(self.enc_children(
                node,
                &self.roots,
                None,
                at,
                cx,
            )?)),
            Some(Found::Node(s)) => {
                let parent_mod = self.parent_module(&at.parent());
                let mut m = Map::new();
                let name = member(s, parent_mod.as_deref());
                // A leaf or leaf-list at the path carries its `@name`
                // member beside it, as in its parent (RFC 7952 §5.2).
                if cx.meta {
                    if let Some(b) = self.enc_beside(node, s) {
                        m.insert(format!("@{name}"), b);
                    }
                }
                m.insert(name, self.enc_node(node, s, at, cx)?);
                Ok(J::Object(m))
            }
            Some(Found::Entry(l)) => {
                let parent_mod = self.parent_module(&at.parent());
                let mut m = Map::new();
                m.insert(
                    member(l, parent_mod.as_deref()),
                    J::Array(vec![self.enc_entry(node, l, at, cx)?]),
                );
                Ok(J::Object(m))
            }
            _ => bad(
                at,
                "not a container, list, list entry or leaf of the schema",
            ),
        }
    }

    /// Module of the schema node at `p`, `None` at the root.
    pub(super) fn parent_module(&self, p: &Path) -> Option<String> {
        match self.find(p)? {
            Found::Node(s) | Found::Entry(s) => Some(s.module.clone()),
            _ => None,
        }
    }

    fn enc_children(
        &self,
        node: &Node,
        schema: &[SNode],
        parent_mod: Option<&str>,
        at: &Path,
        cx: Enc<'_>,
    ) -> Result<Map<String, J>> {
        let mut out = Map::new();
        self.enc_level(node, schema, parent_mod, at, cx, &mut out)?;
        Ok(out)
    }

    fn enc_level(
        &self,
        node: &Node,
        schema: &[SNode],
        parent_mod: Option<&str>,
        at: &Path,
        cx: Enc<'_>,
        out: &mut Map<String, J>,
    ) -> Result<()> {
        for s in schema {
            match s.kind {
                SKind::Choice { .. } | SKind::Case => {
                    self.enc_level(node, &s.children, parent_mod, at, cx, out)?;
                }
                _ if !s.is_data() => {}
                _ => {
                    let Some(child) = node
                        .get(&s.name)
                        .or_else(|| node.get(&format!("{}:{}", s.module, s.name)))
                    else {
                        continue;
                    };
                    let p = at.join(Seg::Key(s.name.clone()));
                    let name = member(s, parent_mod);
                    if cx.meta {
                        if let Some(m) = self.enc_beside(child, s) {
                            out.insert(format!("@{name}"), m);
                        }
                    }
                    out.insert(name, self.enc_node(child, s, &p, cx)?);
                }
            }
        }
        // A mount point the schema does not define: the attached schema's
        // top-level nodes are its members.
        for (k, child) in node.children() {
            let name = k.to_string();
            if data_child(schema, &name).is_some() || out.contains_key(&name) {
                continue;
            }
            let p = at.join(Seg::Key(name.clone()));
            if let Some(m) = (cx.mounts)(&p) {
                out.insert(
                    name,
                    J::Object(m.enc_children(child, &m.roots, None, &p, cx)?),
                );
            }
        }
        Ok(())
    }

    fn enc_node(&self, n: &Node, s: &SNode, at: &Path, cx: Enc<'_>) -> Result<J> {
        match &s.kind {
            SKind::Container { .. } => {
                if let Some(m) = (cx.mounts)(at) {
                    // The mount point holds the top-level nodes of the mounted schema.
                    return Ok(J::Object(m.enc_children(n, &m.roots, None, at, cx)?));
                }
                let mut o = self.enc_children(n, &s.children, Some(&s.module), at, cx)?;
                self.enc_own(n, cx, &mut o);
                Ok(J::Object(o))
            }
            SKind::List { .. } => {
                let mut items = Vec::new();
                for (seg, e) in n.entries() {
                    items.push(self.enc_entry(e, s, &at.join(seg), cx)?);
                }
                Ok(J::Array(items))
            }
            SKind::LeafList { ty, .. } => {
                let mut items = Vec::new();
                for (seg, v) in n.entries() {
                    items.push(self.enc_value(ty, v, &at.join(seg), s)?);
                }
                Ok(J::Array(items))
            }
            SKind::Leaf { ty, .. } => {
                if let Some(m) = (cx.mounts)(at) {
                    return Ok(J::Object(m.enc_children(n, &m.roots, None, at, cx)?));
                }
                self.enc_value(ty, n, at, s)
            }
            _ => Ok(n.to_json()),
        }
    }

    fn enc_entry(&self, e: &Node, l: &SNode, at: &Path, cx: Enc<'_>) -> Result<J> {
        let mut o = self.enc_children(e, &l.children, Some(&l.module), at, cx)?;
        self.enc_own(e, cx, &mut o);
        Ok(J::Object(o))
    }

    /// The metadata object of the annotations `m` (RFC 7952 §5.2.1): each value as
    /// the JSON value of a leaf of the type of the annotation.
    fn enc_metadata(&self, m: &crate::node::Metadata) -> J {
        let mut o = Map::new();
        for (name, v) in m {
            let j = self
                .annotation(name)
                .and_then(|a| self.json_from_text(&a.ty, v, &a.module, &[], 0))
                .unwrap_or_else(|| J::String(v.clone()));
            o.insert(name.clone(), j);
        }
        J::Object(o)
    }

    /// The member `@` of a container or list entry `n` with annotations (§5.2.2).
    fn enc_own(&self, n: &Node, cx: Enc<'_>, o: &mut Map<String, J>) {
        if let (true, Some(m)) = (cx.meta, n.meta.as_deref()) {
            o.shift_insert(0, "@".to_owned(), self.enc_metadata(m));
        }
    }

    /// The value of the member `@name` beside the leaf or leaf-list `n` (§5.2.3,
    /// §5.2.4), if it has annotations. A leaf-list gives one metadata object or null
    /// per entry, without the nulls at the end.
    fn enc_beside(&self, n: &Node, s: &SNode) -> Option<J> {
        match s.kind {
            SKind::Leaf { .. } => n.meta.as_deref().map(|m| self.enc_metadata(m)),
            SKind::LeafList { .. } => {
                let mut items: Vec<J> = n
                    .entries()
                    .map(|(_, v)| v.meta.as_deref().map_or(J::Null, |m| self.enc_metadata(m)))
                    .collect();
                while items.last() == Some(&J::Null) {
                    items.pop();
                }
                (!items.is_empty()).then_some(J::Array(items))
            }
            _ => None,
        }
    }

    fn enc_value(&self, ty: &Type, v: &Node, at: &Path, s: &SNode) -> Result<J> {
        let Some(text) = v.as_str() else {
            return bad(at, "a scalar value is expected");
        };
        let leaf = super::data_names(at);
        self.json_from_text(ty, text, &s.module, &leaf, 0)
            .ok_or_else(|| {
                Error::Validation(format!("{at}: `{text}` has no JSON form for its type"))
            })
    }

    /// The JSON value of `text` for type `ty` (RFC 7951 §6).
    fn json_from_text(
        &self,
        ty: &Type,
        text: &str,
        module: &str,
        leaf: &[String],
        depth: usize,
    ) -> Option<J> {
        if depth > 16 {
            return None;
        }
        match ty.base {
            LeafType::Leafref => {
                let names = leafref_names(ty, leaf)?;
                match &self.find_names(&names)?.kind {
                    SKind::Leaf { ty: t, .. } | SKind::LeafList { ty: t, .. } => {
                        self.json_from_text(t, text, module, &names, depth + 1)
                    }
                    _ => None,
                }
            }
            LeafType::Union => {
                let env = Env {
                    set: self,
                    leaf: leaf.to_vec(),
                };
                let m = ty.union.iter().find(|m| m.check(text, &env).is_ok())?;
                self.json_from_text(m, text, module, leaf, depth + 1)
            }
            LeafType::Identityref => {
                // §6.8: qualified when the identity is in another module.
                let (m, n) = self.identity(text, &ty.module)?;
                Some(J::String(if m == module { n } else { format!("{m}:{n}") }))
            }
            t => Some(t.json(text)),
        }
    }

    // -- decoding -------------------------------------------------------------

    /// Read RFC 7951 JSON for the node at `at` (`Path::root()`: the top-level
    /// object; a node: an object with that node as its only member, as
    /// `to_json` writes it). The result is the node to write at `at`.
    pub fn from_json(&self, json: &J, at: &Path) -> Result<Node> {
        self.decode_with(json, at, &|_| None)
    }

    pub(crate) fn decode_with(&self, json: &J, at: &Path, mounts: MountAt<'_>) -> Result<Node> {
        let J::Object(obj) = json else {
            return bad(at, "a JSON object is expected");
        };
        match self.find(at) {
            Some(Found::Root) => self.dec_children(obj, &self.roots, None, at, mounts),
            Some(Found::Node(s)) | Some(Found::Entry(s)) => {
                let parent_mod = self.parent_module(&at.parent());
                // The member of the node, and the `@name` member beside a
                // leaf or leaf-list at the path (RFC 7952 §5.2).
                let mut found = None;
                let mut beside = None;
                for (name, v) in obj {
                    if name.starts_with('@') {
                        if beside.replace((name, v)).is_some() {
                            return bad(at, "one metadata member is expected");
                        }
                    } else if found.replace((name, v)).is_some() {
                        return bad(at, "an object with exactly one member is expected");
                    }
                }
                let Some((name, v)) = found else {
                    return bad(at, "an object with exactly one member is expected");
                };
                let got = self.resolve(name, std::slice::from_ref(s), parent_mod.as_deref(), at)?;
                let mut node = match (&s.kind, v) {
                    (SKind::List { .. }, J::Array(a)) if a.len() == 1 => {
                        self.dec_entry(&a[0], got, at, mounts)?
                    }
                    _ => self.dec_node(v, got, at, mounts)?,
                };
                if let Some((at_name, meta)) = beside {
                    let want = format!("@{}", member(got, parent_mod.as_deref()));
                    if *at_name != want
                        || !matches!(got.kind, SKind::Leaf { .. } | SKind::LeafList { .. })
                    {
                        return bad(at, format!("`{at_name}` does not annotate this node"));
                    }
                    // Checked as a write checks them, then carried by the
                    // node itself: a leaf, or each entry of a leaf-list.
                    let meta = self.dec_metadata(meta, at)?;
                    match &mut node.value {
                        crate::node::Value::Seq(items) => {
                            let crate::node::Value::Seq(objects) = meta.value else {
                                return bad(at, "a sequence of metadata objects is expected");
                            };
                            if objects.len() > items.len() {
                                return bad(at, "more metadata objects than entries");
                            }
                            for (item, o) in items.iter_mut().zip(objects.iter()) {
                                if !matches!(&o.value, crate::node::Value::Scalar(t) if crate::de::is_null(t))
                                {
                                    let m = self.metadata_object(o, at)?;
                                    item.merge_metadata(Some(Box::new(m)));
                                }
                            }
                        }
                        _ => {
                            let m = self.metadata_object(&meta, at)?;
                            node.merge_metadata(Some(Box::new(m)));
                        }
                    }
                }
                Ok(node)
            }
            _ => bad(
                at,
                "not a container, list, list entry or leaf of the schema",
            ),
        }
    }

    /// The schema node a member name refers to (§4).
    pub(super) fn resolve<'s>(
        &self,
        name: &str,
        schema: &'s [SNode],
        parent_mod: Option<&str>,
        at: &Path,
    ) -> Result<&'s SNode> {
        let (module, local) = match name.split_once(':') {
            Some((m, l)) => (Some(m), l),
            None => (None, name),
        };
        if module.is_none() && parent_mod.is_none() {
            return bad(
                at,
                format!("`{name}`: a top-level member must be qualified with its module name (RFC 7951 §4)"),
            );
        }
        let want = module.or(parent_mod);
        data_child(schema, local)
            .filter(|s| want.is_none_or(|m| m == s.module))
            .or_else(|| data_child(schema, name))
            .ok_or_else(|| {
                Error::Validation(format!("{at}: `{name}` is not defined in the schema"))
            })
    }

    fn dec_children(
        &self,
        obj: &Map<String, J>,
        schema: &[SNode],
        parent_mod: Option<&str>,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Node> {
        let mut out = Node::map();
        for (name, v) in obj {
            if let Some(of) = name.strip_prefix('@') {
                // Metadata (RFC 7952 §5.2): as the keys of a YAML write, which checks them.
                let key = match of {
                    "" => "@".to_owned(),
                    _ => {
                        let s = self.resolve(of, schema, parent_mod, at)?;
                        if parent_mod.is_some_and(|m| m != s.module) {
                            format!("@{}:{}", s.module, s.name)
                        } else {
                            format!("@{}", s.name)
                        }
                    }
                };
                out.insert(key, self.dec_metadata(v, at)?);
                continue;
            }
            // A mount point the schema does not define.
            let p = at.join(Seg::Key(name.clone()));
            if data_child(schema, name).is_none() {
                if let (Some(m), J::Object(o)) = (mounts(&p), v) {
                    out.insert(name.clone(), m.dec_children(o, &m.roots, None, &p, mounts)?);
                    continue;
                }
            }
            let s = self.resolve(name, schema, parent_mod, at)?;
            let p = at.join(Seg::Key(s.name.clone()));
            let n = self.dec_node(v, s, &p, mounts)?;
            // A name in another module than its parent keeps its module.
            let key = if parent_mod.is_some_and(|m| m != s.module) {
                format!("{}:{}", s.module, s.name)
            } else {
                s.name.clone()
            };
            out.insert(key, n);
        }
        Ok(out)
    }

    fn dec_node(&self, v: &J, s: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<Node> {
        match &s.kind {
            SKind::Container { .. } => {
                let J::Object(o) = v else {
                    return bad(at, "a JSON object is expected for a container");
                };
                match mounts(at) {
                    Some(m) => m.dec_children(o, &m.roots, None, at, mounts),
                    None => self.dec_children(o, &s.children, Some(&s.module), at, mounts),
                }
            }
            SKind::List { .. } => {
                let J::Array(a) = v else {
                    return bad(at, "a JSON array is expected for a list");
                };
                let mut seq = Node::seq();
                for e in a {
                    seq.push(self.dec_entry(e, s, at, mounts)?);
                }
                Ok(seq)
            }
            SKind::LeafList { ty, .. } => {
                let J::Array(a) = v else {
                    return bad(at, "a JSON array is expected for a leaf-list");
                };
                let mut seq = Node::seq();
                for x in a {
                    seq.push(Node::scalar(self.dec_value(ty, x, at)?));
                }
                Ok(seq)
            }
            SKind::Leaf { ty, .. } => {
                if let (Some(m), J::Object(o)) = (mounts(at), v) {
                    return m.dec_children(o, &m.roots, None, at, mounts);
                }
                Ok(Node::scalar(self.dec_value(ty, v, at)?))
            }
            _ => Ok(Node::from_json(v)),
        }
    }

    fn dec_entry(&self, v: &J, l: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<Node> {
        let J::Object(o) = v else {
            return bad(at, "a JSON object is expected for a list entry");
        };
        // The concrete path of the entry, from its key values: a mount point
        // below it is found by that path.
        let mut entry_at = at.clone();
        if let SKind::List { keys, .. } = &l.kind {
            let kv: Option<Vec<(String, String)>> = keys
                .iter()
                .map(
                    |k| match o.get(k).or_else(|| o.get(&format!("{}:{k}", l.module))) {
                        Some(J::String(s)) => Some((k.clone(), s.clone())),
                        Some(J::Number(n)) => Some((k.clone(), n.to_string())),
                        Some(J::Bool(b)) => Some((k.clone(), b.to_string())),
                        _ => None,
                    },
                )
                .collect();
            if let Some(kv) = kv {
                entry_at = at.join(Seg::Keys(kv));
            }
        }
        self.dec_children(o, &l.children, Some(&l.module), &entry_at, mounts)
    }

    /// A metadata object, or an array of them and nulls (RFC 7952 §5.2), as a node of a
    /// YAML write. Each value has the JSON type of its annotation (RFC 7951 §6).
    fn dec_metadata(&self, v: &J, at: &Path) -> Result<Node> {
        match v {
            J::Null => Ok(Node::null()),
            J::Array(a) => {
                let mut seq = Node::seq();
                for x in a {
                    seq.push(self.dec_metadata(x, at)?);
                }
                Ok(seq)
            }
            J::Object(o) => {
                let mut m = Node::map();
                for (name, x) in o {
                    let Some(a) = self.annotation(name) else {
                        return bad(
                            at,
                            format!("`{name}` is not an annotation of the loaded modules"),
                        );
                    };
                    let Some(text) = self.text_from_json(&a.ty, x, &[], 0) else {
                        return bad(
                            at,
                            format!(
                                "JSON {} is not valid for annotation `{name}` (RFC 7951 §6)",
                                kind_of(x)
                            ),
                        );
                    };
                    m.insert(name.clone(), Node::scalar(text));
                }
                Ok(m)
            }
            _ => bad(at, "a metadata object is expected (RFC 7952 §5.2)"),
        }
    }

    /// The text of a leaf value, after checking the JSON type (§6).
    fn dec_value(&self, ty: &Type, v: &J, at: &Path) -> Result<String> {
        let leaf = super::data_names(at);
        self.text_from_json(ty, v, &leaf, 0).ok_or_else(|| {
            Error::Validation(format!(
                "{at}: JSON {} is not valid for type `{}` (RFC 7951 §6)",
                kind_of(v),
                ty.name
            ))
        })
    }

    pub(super) fn text_from_json(
        &self,
        ty: &Type,
        v: &J,
        leaf: &[String],
        depth: usize,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let base = match ty.base {
            LeafType::Leafref => {
                let names = leafref_names(ty, leaf)?;
                return match &self.find_names(&names)?.kind {
                    SKind::Leaf { ty: t, .. } | SKind::LeafList { ty: t, .. } => {
                        self.text_from_json(t, v, &names, depth + 1)
                    }
                    _ => None,
                };
            }
            LeafType::Union => {
                let env = Env {
                    set: self,
                    leaf: leaf.to_vec(),
                };
                return ty.union.iter().find_map(|m| {
                    let t = self.text_from_json(m, v, leaf, depth + 1)?;
                    m.check(&t, &env).ok().map(|_| t)
                });
            }
            b => b,
        };
        match (base, v) {
            (
                LeafType::Int8
                | LeafType::Int16
                | LeafType::Int32
                | LeafType::Uint8
                | LeafType::Uint16
                | LeafType::Uint32,
                J::Number(n),
            ) => Some(n.to_string()),
            (LeafType::Int64 | LeafType::Uint64 | LeafType::Decimal64, J::String(s)) => {
                Some(s.clone())
            }
            (LeafType::Boolean, J::Bool(b)) => Some(b.to_string()),
            (LeafType::Empty, J::Array(a)) if a.len() == 1 && a[0].is_null() => Some(String::new()),
            (
                LeafType::String
                | LeafType::Enumeration
                | LeafType::Bits
                | LeafType::Binary
                | LeafType::Identityref
                | LeafType::InstanceIdentifier,
                J::String(s),
            ) => Some(s.clone()),
            _ => None,
        }
    }
}

fn kind_of(v: &J) -> &'static str {
    match v {
        J::Null => "null",
        J::Bool(_) => "boolean",
        J::Number(_) => "number",
        J::String(_) => "string",
        J::Array(_) => "array",
        J::Object(_) => "object",
    }
}

/// The member name of `s` below a parent in `parent_mod` (§4): qualified at the
/// top level and when the module differs.
fn member(s: &SNode, parent_mod: Option<&str>) -> String {
    if parent_mod == Some(s.module.as_str()) {
        s.name.clone()
    } else {
        format!("{}:{}", s.module, s.name)
    }
}
