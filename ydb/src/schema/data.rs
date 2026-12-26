//! Checking data against a [`SchemaSet`].

use std::collections::HashSet;
use std::fmt;

use super::types::{QName, Type, TypeEnv, TypeError};
use super::xtree::{DNode, Scope, Tree};
use super::{data_child, data_names, leafref_names, Condition, Found, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::{Path, Seg};
use crate::yang::Schema as Tag;

/// One problem found by [`SchemaSet::validate`] or by a write.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Issue {
    /// Where.
    pub path: Path,
    /// What.
    pub message: String,
    /// The `error-tag` (RFC 6241 Appendix A, RFC 7950 §15).
    pub error_tag: &'static str,
    /// The `error-app-tag`, of the module or of RFC 7950 §15.
    pub error_app_tag: Option<String>,
    /// The `error-info` elements: name and value (§15.1, §15.6).
    pub error_info: Vec<(String, String)>,
}

impl Issue {
    pub(crate) fn new(path: Path, error_tag: &'static str, message: impl Into<String>) -> Issue {
        // RFC 6241 Appendix A: these two tags name the element in `error-info`
        let element = matches!(error_tag, "bad-element" | "unknown-element")
            .then(|| {
                path.segments().iter().rev().find_map(|s| match s {
                    Seg::Key(k) => Some(("bad-element".to_owned(), k.clone())),
                    _ => None,
                })
            })
            .flatten();
        Issue {
            path,
            message: message.into(),
            error_tag,
            error_app_tag: None,
            error_info: element.into_iter().collect(),
        }
    }

    pub(crate) fn app_tag(mut self, app_tag: impl Into<String>) -> Issue {
        self.error_app_tag = Some(app_tag.into());
        self
    }

    fn info(mut self, name: &str, value: impl Into<String>) -> Issue {
        self.error_info.push((name.to_owned(), value.into()));
        self
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// Type checks for one leaf: identityref through the identity table,
/// leafref through the target leaf's type (and, with `data`, its instances).
pub(super) struct Env<'a> {
    pub(super) set: &'a SchemaSet,
    pub(super) leaf: Vec<String>,
}

impl TypeEnv for Env<'_> {
    fn check_identity(
        &self,
        value: &str,
        bases: &[QName],
        module: &str,
    ) -> std::result::Result<(), String> {
        let id = self
            .set
            .identity(value, module)
            .ok_or_else(|| format!("`{value}` is not a known identity"))?;
        for b in bases {
            if !self.set.derived(&id, b, 0) {
                return Err(format!(
                    "identity `{value}` is not derived from `{}:{}`",
                    b.0, b.1
                ));
            }
        }
        Ok(())
    }

    fn check_leafref(&self, lr: &Type, value: &str) -> std::result::Result<(), String> {
        // A lenient schema can have a circular chain of leafrefs, also through a union.
        // Such a chain has no type at its end, so the value is accepted.
        let _step = match LeafrefStep::begin() {
            Some(step) => step,
            None => return Ok(()),
        };
        let Some(names) = leafref_names(lr, &self.leaf) else {
            return Ok(());
        };
        let Some(target) = self.set.find_names(&names) else {
            return Ok(());
        };
        let ty = match &target.kind {
            SKind::Leaf { ty, .. } | SKind::LeafList { ty, .. } => ty,
            _ => return Ok(()),
        };
        // Guard against leafrefs that point at leafrefs in a loop.
        if names == self.leaf {
            return Ok(());
        }
        ty.check(
            value,
            &Env {
                set: self.set,
                leaf: names,
            },
        )
        .map_err(|e| e.message)
    }
}

/// A leafref that points to a leafref is followed this number of times, as in the subset of
/// a schema.
const MAX_LEAFREFS: usize = 8;

thread_local! {
    /// How many leafrefs the check of one value follows now.
    static LEAFREFS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One step along a chain of leafrefs. It ends when it is dropped.
struct LeafrefStep;

impl LeafrefStep {
    /// `None` if the chain is too long.
    fn begin() -> Option<LeafrefStep> {
        LEAFREFS.with(|n| {
            (n.get() < MAX_LEAFREFS).then(|| {
                n.set(n.get() + 1);
                LeafrefStep
            })
        })
    }
}

impl Drop for LeafrefStep {
    fn drop(&mut self) {
        LEAFREFS.with(|n| n.set(n.get() - 1));
    }
}

fn refused(issue: Issue) -> Error {
    Error::Constraint(Box::new(issue))
}

/// The data has the wrong shape for its node.
fn invalid(path: &Path, msg: impl fmt::Display) -> Error {
    refused(Issue::new(path.clone(), "bad-element", msg.to_string()))
}

fn unknown(path: &Path) -> Error {
    let msg = "not defined in the loaded YANG modules";
    refused(Issue::new(path.clone(), "unknown-element", msg))
}

/// A value that does not fit its type.
fn bad_value(path: &Path, e: TypeError) -> Issue {
    let mut issue = Issue::new(path.clone(), "invalid-value", e.message);
    issue.error_app_tag = e.app_tag;
    issue
}

impl SchemaSet {
    fn check_value(&self, ty: &Type, v: &str, path: &Path) -> Result<()> {
        let env = Env {
            set: self,
            leaf: self.names_along(path),
        };
        ty.check(v, &env).map_err(|e| refused(bad_value(path, e)))
    }

    /// Check `node`, about to be written at `path`, and give lists and
    /// leaf-lists their storage tags. In strict mode nodes the schema does
    /// not define are errors; otherwise they are left alone.
    pub fn annotate(&self, node: &mut Node, path: &Path, strict: bool) -> Result<()> {
        self.lift_metadata(node, path)?;
        match self.find(path) {
            Some(Found::Root) => self.children(node, &self.roots, path, strict),
            Some(Found::Node(s)) => self.node(node, s, path, strict),
            Some(Found::Entry(l)) => self.entry(node, l, path, strict),
            Some(Found::Value(ll)) => match (&ll.kind, node.as_str()) {
                (SKind::LeafList { ty, .. }, Some(v)) if !node.is_delete_marker() => {
                    self.check_value(ty, v, path)
                }
                _ => Ok(()),
            },
            Some(Found::Any(_)) => Ok(()),
            None if strict => Err(unknown(path)),
            None => Ok(()),
        }
    }

    /// Move the metadata keys of `node` (RFC 7952 §5.2: `@` in a mapping, `@name`
    /// beside the child `name`) into the annotations of the nodes they annotate, and
    /// check each annotation: the schema defines it, and its value has its type.
    fn lift_metadata(&self, node: &mut Node, path: &Path) -> Result<()> {
        let keys: Vec<String> = match &node.value {
            Value::Map(m) => m.keys().filter(|k| k.starts_with('@')).cloned().collect(),
            Value::OMap(m) => m.keys().filter(|k| k.starts_with('@')).cloned().collect(),
            Value::Seq(_) => {
                if let Value::Seq(items) = &mut node.value {
                    for (i, item) in items.iter_mut().enumerate() {
                        self.lift_metadata(item, &path.join(Seg::Index(i)))?;
                    }
                }
                return Ok(());
            }
            Value::Scalar(_) => return Ok(()),
        };
        for k in keys {
            let v = match &mut node.value {
                Value::Map(m) => m.remove(&k),
                Value::OMap(m) => m.shift_remove(&k),
                _ => None,
            }
            .expect("the key is there");
            let p = path.join(Seg::Key(k.clone()));
            if k == "@" {
                let m = self.metadata_object(&v, &p)?;
                node.merge_metadata(Some(Box::new(m)));
                continue;
            }
            let name = &k[1..];
            let child = match &mut node.value {
                Value::Map(m) => m.get_mut(name),
                Value::OMap(m) => m.get_mut(name),
                _ => None,
            };
            let Some(child) = child else {
                return Err(invalid(
                    &p,
                    format!("`{k}` annotates `{name}`, which is not here"),
                ));
            };
            match (&mut child.value, &v.value) {
                (Value::Seq(items), Value::Seq(objects)) => {
                    if objects.len() > items.len() {
                        let m = format!("`{k}` has more entries than `{name}`");
                        return Err(invalid(&p, m));
                    }
                    for (item, o) in items.iter_mut().zip(objects) {
                        if !matches!(&o.value, Value::Scalar(s) if crate::de::is_null(s)) {
                            let m = self.metadata_object(o, &p)?;
                            item.merge_metadata(Some(Box::new(m)));
                        }
                    }
                }
                (Value::Seq(_), _) => {
                    let m = format!("`{k}` is a sequence of metadata objects, one per entry");
                    return Err(invalid(&p, m));
                }
                _ => {
                    let m = self.metadata_object(&v, &p)?;
                    child.merge_metadata(Some(Box::new(m)));
                }
            }
        }
        let children: Vec<(String, &mut Node)> = match &mut node.value {
            Value::Map(m) => m.iter_mut().map(|(k, c)| (k.clone(), c)).collect(),
            Value::OMap(m) => m.iter_mut().map(|(k, c)| (k.clone(), c)).collect(),
            _ => Vec::new(),
        };
        for (k, c) in children {
            self.lift_metadata(c, &path.join(Seg::Key(k)))?;
        }
        Ok(())
    }

    /// The annotations of the metadata object `v` (RFC 7952 §5.2.1): names
    /// `module:name` that the schema defines, values of their types.
    pub(crate) fn metadata_object(&self, v: &Node, path: &Path) -> Result<crate::node::Metadata> {
        let entries: Vec<(&String, &Node)> = match &v.value {
            Value::Map(m) => m.iter().collect(),
            Value::OMap(m) => m.iter().collect(),
            _ => return Err(invalid(path, "a metadata object (a mapping) is expected")),
        };
        let mut out = crate::node::Metadata::new();
        for (name, value) in entries {
            let Some(a) = self.annotation(name) else {
                let m =
                    format!("`{name}` is not an annotation of the loaded modules (`module:name`)");
                return Err(invalid(path, m));
            };
            let Some(text) = value.as_str() else {
                return Err(invalid(
                    path,
                    format!("the value of `{name}` is not a scalar"),
                ));
            };
            self.check_value(&a.ty, text, path)?;
            out.insert(name.clone(), text.to_owned());
        }
        Ok(out)
    }

    fn children(&self, node: &mut Node, schema: &[SNode], path: &Path, strict: bool) -> Result<()> {
        let entries: Vec<(&String, &mut Node)> = match &mut node.value {
            Value::Map(m) => m.iter_mut().collect(),
            Value::OMap(m) => m.iter_mut().collect(),
            Value::Scalar(s) if s.is_empty() => return Ok(()),
            _ => return Err(invalid(path, "a mapping is expected here")),
        };
        for (k, child) in entries {
            let p = path.join(Seg::Key(k.clone()));
            match data_child(schema, k) {
                Some(s) => self.node(child, s, &p, strict)?,
                None if strict => return Err(unknown(&p)),
                None => {}
            }
        }
        Ok(())
    }

    fn node(&self, n: &mut Node, s: &SNode, path: &Path, strict: bool) -> Result<()> {
        if n.is_delete_marker() {
            return Ok(());
        }
        match &s.kind {
            SKind::Container { .. } => {
                if n.is_scalar() && !n.is_empty() {
                    return Err(invalid(path, format!("`{}` is a container", s.name)));
                }
                self.children(n, &s.children, path, strict)
            }
            SKind::List {
                keys, user_ordered, ..
            } => {
                if n.is_scalar() && !n.is_empty() {
                    return Err(invalid(path, format!("`{}` is a list", s.name)));
                }
                if !keys.is_empty() && n.tag.is_none() {
                    n.tag = Some(
                        Tag::List {
                            keys: keys.clone(),
                            user_ordered: *user_ordered,
                        }
                        .tag(),
                    );
                }
                self.check_entry_names(n, s, keys, path)?;
                let entries: Vec<&mut Node> = match &mut n.value {
                    Value::Seq(q) => q.iter_mut().collect(),
                    Value::Map(m) => m.values_mut().collect(),
                    Value::OMap(m) => m.values_mut().collect(),
                    Value::Scalar(_) => Vec::new(),
                };
                for (i, e) in entries.into_iter().enumerate() {
                    // Name the entry in error messages: `[name=eth0]`, or `[i]` without keys.
                    let seg = match crate::yang::key_values(e, keys) {
                        Some(v) if !keys.is_empty() => Seg::Keys(
                            keys.iter()
                                .cloned()
                                .zip(v.into_iter().map(str::to_owned))
                                .collect(),
                        ),
                        _ => Seg::Index(i),
                    };
                    self.entry(e, s, &path.join(seg), strict)?;
                }
                Ok(())
            }
            SKind::LeafList {
                ty, user_ordered, ..
            } => {
                if n.tag.is_none() || matches!(n.schema(), Some(Tag::LeafList { .. })) {
                    n.tag = Some(
                        Tag::LeafList {
                            user_ordered: *user_ordered,
                            repeats: s.repeats(),
                        }
                        .tag(),
                    );
                }
                let values: Vec<&Node> = match &n.value {
                    Value::Seq(q) => q.iter().collect(),
                    Value::Scalar(s) if s.is_empty() => Vec::new(),
                    Value::Scalar(_) => vec![&*n],
                    _ => return Err(invalid(path, format!("`{}` is a leaf-list", s.name))),
                };
                for v in values {
                    match v.as_str() {
                        Some(x) => self.check_value(ty, x, path)?,
                        None => return Err(invalid(path, "leaf-list values must be scalars")),
                    }
                }
                Ok(())
            }
            SKind::Leaf { ty, .. } => match n.as_str() {
                Some(v) => self.check_value(ty, v, path),
                None => Err(invalid(
                    path,
                    format!("`{}` is a leaf, not a {:?}", s.name, n.kind()),
                )),
            },
            _ => Ok(()),
        }
    }

    /// A list as a mapping: the name of each entry is the value of the key of the list. So
    /// it has the type of the key leaf, and a key leaf in the entry has the same value.
    fn check_entry_names(
        &self,
        n: &Node,
        list: &SNode,
        keys: &[String],
        path: &Path,
    ) -> Result<()> {
        let [key] = keys else {
            return Ok(());
        };
        let entries: Vec<(&String, &Node)> = match &n.value {
            Value::Map(m) => m.iter().collect(),
            Value::OMap(m) => m.iter().collect(),
            _ => return Ok(()),
        };
        let Some(SNode {
            kind: SKind::Leaf { ty, .. },
            ..
        }) = data_child(&list.children, key)
        else {
            return Ok(());
        };
        for (name, e) in entries {
            if e.is_delete_marker() {
                continue;
            }
            let at = path.join(Seg::Keys(vec![(key.clone(), name.clone())]));
            match e.get(key).and_then(Node::as_str) {
                Some(v) if v != name => {
                    return Err(invalid(
                        &at,
                        format!("the entry `{name}` has the key `{key}: {v}`"),
                    ))
                }
                _ => self.check_value(ty, name, &at.join(Seg::Key(key.clone())))?,
            }
        }
        Ok(())
    }

    fn entry(&self, e: &mut Node, list: &SNode, path: &Path, strict: bool) -> Result<()> {
        if e.is_delete_marker() || (e.is_scalar() && e.is_empty()) {
            return Ok(());
        }
        if !e.is_mapping() {
            return Err(invalid(
                path,
                format!("entries of list `{}` must be mappings", list.name),
            ));
        }
        self.children(e, &list.children, path, strict)
    }

    /// Check the list keys a path names (`[ip=192.0.2.1]`) against the key
    /// leaves' types: writing through the path creates those entries.
    pub fn check_path(&self, path: &Path) -> Result<()> {
        for len in 1..=path.len() {
            let prefix = Path::from_segments(path.segments()[..len].iter().cloned());
            let Some(Found::Entry(list)) = self.find(&prefix) else {
                continue;
            };
            let SKind::List { keys, .. } = &list.kind else {
                continue;
            };
            let kv: Vec<(String, String)> = match &prefix.segments()[len - 1] {
                Seg::Keys(kv) => kv.clone(),
                Seg::Key(k) if keys.len() == 1 => vec![(keys[0].clone(), k.clone())],
                _ => continue,
            };
            for (k, v) in kv {
                if let Some(SNode {
                    kind: SKind::Leaf { ty, .. },
                    ..
                }) = data_child(&list.children, &k)
                {
                    self.check_value(ty, &v, &prefix.join(Seg::Key(k.clone())))?;
                }
            }
        }
        Ok(())
    }

    /// The `default` of the leaf at `path`, if the schema gives one.
    pub fn default_at(&self, path: &Path) -> Option<&str> {
        match self.find(path)? {
            Found::Node(SNode {
                kind: SKind::Leaf {
                    default: Some(d), ..
                },
                ..
            }) => Some(d),
            _ => None,
        }
    }

    /// Check a whole data tree: types, unknown nodes (strict), `mandatory`,
    /// `min-elements`/`max-elements`, `unique`, choices and leafref targets.
    pub fn validate(&self, root: &Node, strict: bool) -> Vec<Issue> {
        let mut out = Vec::new();
        let mut path = Path::root();
        let tree = Tree::new(self, root, Scope::new("", Default::default()));
        self.v_children(root, &self.roots, &mut path, strict, &tree, false, &mut out);
        // `when` and `must` (RFC 7950 §7.5.3, §7.21.5).
        self.v_xpath(&tree, &DNode::root(&tree), &mut out);
        out.extend(tree.cycles.take());
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn v_children<'a>(
        &'a self,
        n: &Node,
        schema: &'a [SNode],
        path: &mut Path,
        strict: bool,
        x: &Tree<'a>,
        exists: bool,
        out: &mut Vec<Issue>,
    ) {
        let issue = |out: &mut Vec<Issue>, p: &Path, m: String| {
            out.push(Issue::new(p.clone(), "unknown-element", m))
        };
        // Data children.
        for (k, c) in n.children() {
            let k = k.to_string();
            path.push(Seg::Key(k.clone()));
            match data_child(schema, &k) {
                Some(s) => self.v_node(c, s, path, strict, x, out),
                None if strict => issue(out, path, "not defined in the loaded YANG modules".into()),
                None => {}
            }
            path.pop();
        }
        if !exists {
            return;
        }
        // Constraints of an existing container or list entry.
        self.v_level(n, schema, path, x, &[], out);
    }

    /// mandatory leaves, min-elements and choices at one level.
    /// `chain` holds the `when`s of the choices and cases above `schema`.
    fn v_level<'a>(
        &'a self,
        n: &Node,
        schema: &'a [SNode],
        path: &mut Path,
        x: &Tree<'a>,
        chain: &[&'a Condition],
        out: &mut Vec<Issue>,
    ) {
        // State data (config false) is not required to be present.
        for s in schema.iter().filter(|s| s.config || x.operation.get()) {
            match &s.kind {
                // §8.1: not required while the node or an ancestor has a `when` that is false.
                SKind::Leaf {
                    mandatory: true, ..
                } if n.get(&s.name).is_none() && !self.exempt(x, path, s, chain) => {
                    let p = path.join(Seg::Key(s.name.clone()));
                    out.push(Issue::new(p, "data-missing", "mandatory leaf is missing"))
                }
                SKind::List { min, .. } | SKind::LeafList { min, .. } if *min > 0 => {
                    let have = n.get(&s.name).map_or(0, Node::len) as u64;
                    if have < *min && !self.exempt(x, path, s, chain) {
                        let p = path.join(Seg::Key(s.name.clone()));
                        let m = format!("{have} entries; min-elements is {min}");
                        out.push(Issue::new(p, "operation-failed", m).app_tag("too-few-elements"));
                    }
                }
                SKind::Container { presence: false } if n.get(&s.name).is_none() => {
                    // A non-presence container exists implicitly; its mandatory leaves still count.
                    path.push(Seg::Key(s.name.clone()));
                    self.v_level(&Node::map(), &s.children, path, x, chain, out);
                    path.pop();
                }
                SKind::Choice { mandatory, .. } => {
                    let present: Vec<&SNode> = s
                        .children
                        .iter()
                        .filter(|case| case_present(n, case))
                        .collect();
                    if present.len() > 1 {
                        let names: Vec<&str> = present.iter().map(|c| c.name.as_str()).collect();
                        let m = format!(
                            "choice `{}` has data from several cases: {}",
                            s.name,
                            names.join(", ")
                        );
                        out.push(Issue::new(path.clone(), "bad-element", m));
                    } else if present.is_empty() && *mandatory && !self.exempt(x, path, s, chain) {
                        let m = format!("mandatory choice `{}` has no case", s.name);
                        out.push(
                            Issue::new(path.clone(), "data-missing", m)
                                .app_tag("missing-choice")
                                .info("missing-choice", s.name.as_str()),
                        );
                    } else if let Some(case) = present.first() {
                        let mut inner = chain.to_vec();
                        inner.extend(s.whens.iter());
                        inner.extend(case.whens.iter());
                        self.v_level(n, &case.children, path, x, &inner, out);
                    }
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn v_node<'a>(
        &'a self,
        n: &Node,
        s: &'a SNode,
        path: &mut Path,
        strict: bool,
        x: &Tree<'a>,
        out: &mut Vec<Issue>,
    ) {
        let mut issue = |m: String| out.push(Issue::new(path.clone(), "bad-element", m));
        match &s.kind {
            SKind::Container { .. } => {
                if n.is_scalar() && !n.is_empty() {
                    return issue(format!("`{}` is a container", s.name));
                }
                self.v_children(n, &s.children, path, strict, x, true, out);
            }
            SKind::List {
                keys, max, unique, ..
            } => {
                if let Some(m) = max {
                    if n.len() as u64 > *m {
                        let msg = format!("{} entries; max-elements is {m}", n.len());
                        out.push(
                            Issue::new(path.clone(), "operation-failed", msg)
                                .app_tag("too-many-elements"),
                        );
                    }
                }
                let mut seen_unique: Vec<HashSet<Vec<String>>> = vec![HashSet::new(); unique.len()];
                for (seg, e) in n.entries() {
                    path.push(seg);
                    for k in keys {
                        if e.get(k).is_none() {
                            let m = format!("list key `{k}` is missing");
                            out.push(Issue::new(path.clone(), "missing-element", m));
                        }
                    }
                    for (u, set) in unique.iter().zip(seen_unique.iter_mut()) {
                        let vals: Option<Vec<String>> = u
                            .iter()
                            .map(|p| e.at(p).and_then(Node::as_str).map(str::to_owned))
                            .collect();
                        if let Some(vals) = vals {
                            if !set.insert(vals.clone()) {
                                let m = format!(
                                    "unique ({}) = ({}) is repeated",
                                    u.join(" "),
                                    vals.join(" ")
                                );
                                let mut issue = Issue::new(path.clone(), "operation-failed", m)
                                    .app_tag("data-not-unique");
                                for leaf in u {
                                    let at = format!("{}/{leaf}", path.to_slash());
                                    issue = issue.info("non-unique", at);
                                }
                                out.push(issue);
                            }
                        }
                    }
                    self.v_children(e, &s.children, path, strict, x, true, out);
                    path.pop();
                }
            }
            SKind::LeafList {
                ty, max, yang_1_1, ..
            } => {
                if let Some(m) = max {
                    if n.len() as u64 > *m {
                        let msg = format!("{} values; max-elements is {m}", n.len());
                        out.push(
                            Issue::new(path.clone(), "operation-failed", msg)
                                .app_tag("too-many-elements"),
                        );
                    }
                }
                // the input of an operation is not configuration
                let repeats = s.repeats() || (*yang_1_1 && x.operation.get());
                let mut seen = std::collections::HashSet::new();
                for (i, (_, v)) in n.children().enumerate() {
                    path.push(Seg::Index(i));
                    self.v_value(ty, v, path, out);
                    let text = v.as_str().filter(|_| !repeats);
                    if let Some(text) = text.filter(|t| !seen.insert(*t)) {
                        let msg = format!("the value `{text}` is there two times (RFC 7950 §7.7)");
                        out.push(Issue::new(path.clone(), "operation-failed", msg));
                    }
                    path.pop();
                }
            }
            SKind::Leaf { ty, .. } => self.v_value(ty, n, path, out),
            _ => {}
        }
    }

    fn v_value(&self, ty: &Type, v: &Node, path: &Path, out: &mut Vec<Issue>) {
        let Some(value) = v.as_str() else {
            let m = "a scalar value is expected";
            return out.push(Issue::new(path.clone(), "bad-element", m));
        };
        let env = Env {
            set: self,
            leaf: data_names(path),
        };
        if let Err(e) = ty.check(value, &env) {
            out.push(bad_value(path, e));
        }
    }
}

/// The leafref type of `ty` whose instance must exist (RFC 7950 §9.9.3). A union passes
/// if any member does, so the leafrefs of its members are not checked.
pub(super) fn required_leafref(ty: &Type) -> Option<&Type> {
    (ty.base == crate::yang::LeafType::Leafref && ty.require_instance && ty.path.is_some())
        .then_some(ty)
}

pub(super) fn case_present(n: &Node, case: &SNode) -> bool {
    case.children.iter().any(|c| match c.kind {
        SKind::Choice { .. } | SKind::Case => case_present(n, c),
        _ => n.get(&c.name).is_some(),
    })
}

// -- choices with data in several cases (RFC 7950 §8.2) -----------------------------

impl SchemaSet {
    /// For every choice that has data in more than one case, the data nodes of each
    /// of those cases (nodes below the choice's parent, nested choices included).
    pub fn case_conflicts(&self, root: &Node) -> Vec<Vec<Vec<Path>>> {
        let mut out = Vec::new();
        self.conflicts_in(root, &self.roots, &mut Path::root(), &mut out);
        out
    }

    fn conflicts_in(
        &self,
        n: &Node,
        schema: &[SNode],
        path: &mut Path,
        out: &mut Vec<Vec<Vec<Path>>>,
    ) {
        for s in schema {
            match &s.kind {
                SKind::Choice { .. } => {
                    let present: Vec<&SNode> =
                        s.children.iter().filter(|c| case_present(n, c)).collect();
                    if present.len() > 1 {
                        out.push(
                            present
                                .iter()
                                .map(|c| {
                                    let mut v = Vec::new();
                                    case_nodes(n, c, path, &mut v);
                                    v
                                })
                                .collect(),
                        );
                    }
                    for c in present {
                        self.conflicts_in(n, &c.children, path, out);
                    }
                }
                SKind::Container { .. } => {
                    if let Some(c) = n.get(&s.name) {
                        path.push(Seg::Key(s.name.clone()));
                        self.conflicts_in(c, &s.children, path, out);
                        path.pop();
                    }
                }
                SKind::List { .. } => {
                    if let Some(l) = n.get(&s.name) {
                        for (seg, e) in l.entries() {
                            path.push(Seg::Key(s.name.clone()));
                            path.push(seg);
                            self.conflicts_in(e, &s.children, path, out);
                            path.pop();
                            path.pop();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The data nodes of `case` that exist in `n`, as paths below `path`.
fn case_nodes(n: &Node, case: &SNode, path: &Path, out: &mut Vec<Path>) {
    for c in &case.children {
        match c.kind {
            SKind::Choice { .. } | SKind::Case => case_nodes(n, c, path, out),
            _ if n.get(&c.name).is_some() => out.push(path.join(Seg::Key(c.name.clone()))),
            _ => {}
        }
    }
}
