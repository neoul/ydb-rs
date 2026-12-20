//! The list of `Edit` of an edit tree: the NETCONF `<config>` that
//! `SchemaSet::edit_tree_from_xml` read (RFC 6241 §7.2, docs/edit-tree-design.md).

use super::xml::OPERATION;
use super::{data_child, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::{Path, Seg};
use crate::yangdb::{Edit, EditOp};

/// The edits that a walk found below a point or below the root.
type Points = Vec<Edit>;

impl SchemaSet {
    /// The edits of an edit tree. `default` is the `default-operation` of
    /// `<edit-config>`: `Merge`, `Replace` or `None` (RFC 6241 §7.2).
    pub fn edits_of(&self, tree: &Node, default: EditOp) -> Result<Vec<Edit>> {
        let mut points = Points::new();
        let rest = self.et_map(tree, (&self.roots, &[]), &Path::root(), None, &mut points)?;
        let mut out = Vec::new();
        if default == EditOp::None {
            self.et_none(&rest, (&self.roots, &[]), &Path::root(), &mut out);
            out.extend(points);
            return Ok(out);
        }
        let rest = pruned(rest);
        match default {
            EditOp::Merge => {
                if !rest.is_empty() {
                    out.push(Edit::merge("/", &rest.to_yaml()));
                }
            }
            EditOp::Replace => out.push(Edit::replace("/", &rest.to_yaml())),
            other => {
                return Err(Error::InvalidValue(format!(
                    "the default operation is merge, replace or none, not {other:?}"
                )))
            }
        }
        out.extend(points);
        Ok(out)
    }

    /// The rest of the mapping `map` (a container, a list entry or the root) at `at`,
    /// without its points. The points go to `points`, the parent first.
    fn et_map(
        &self,
        map: &Node,
        (schema, keys): (&[SNode], &[String]),
        at: &Path,
        under: Option<EditOp>,
        points: &mut Points,
    ) -> Result<Node> {
        let mut rest = Node::map();
        let members: Vec<(&String, &Node)> = match map.value() {
            Value::Map(m) => m.iter().collect(),
            Value::OMap(m) => m.iter().collect(),
            _ => return Ok(map.clone()),
        };
        for (name, child) in &members {
            if *name == "@" {
                if let Some(m) = without_operation(child) {
                    rest.insert("@", m);
                }
                continue;
            }
            if name.starts_with('@') {
                continue;
            }
            let beside = map.get(&format!("@{name}"));
            let p = at.join(Seg::Key((*name).clone()));
            let Some(s) = data_child(schema, name) else {
                rest.insert((*name).clone(), (*child).clone());
                continue;
            };
            match &s.kind {
                SKind::Container { .. } => {
                    let op = operation(child.get("@"))?;
                    refuse_below(under, op, &p)?;
                    let mut below = Points::new();
                    let sub =
                        self.et_map(child, (&s.children, &[]), &p, op.or(under), &mut below)?;
                    match op {
                        Some(op) => points.push(point(op, &p, Some(pruned(sub)))),
                        None => {
                            rest.insert((*name).clone(), sub);
                        }
                    }
                    points.extend(below);
                }
                SKind::List { keys, .. } => {
                    let mut seq = Node::seq();
                    for entry in items(child) {
                        let kv = keys
                            .iter()
                            .map(|k| {
                                let v = entry.get(k).and_then(Node::as_str).unwrap_or_default();
                                (k.clone(), v.to_owned())
                            })
                            .collect();
                        let ep = at.join(Seg::Key((*name).clone())).join(Seg::Keys(kv));
                        let op = operation(entry.get("@"))?;
                        refuse_below(under, op, &ep)?;
                        let mut below = Points::new();
                        let sub =
                            self.et_map(entry, (&s.children, keys), &ep, op.or(under), &mut below)?;
                        match op {
                            Some(op) => points.push(point(op, &ep, Some(pruned(sub)))),
                            None => seq.push(sub),
                        }
                        points.extend(below);
                    }
                    rest.insert((*name).clone(), seq);
                }
                SKind::LeafList { .. } => {
                    let metas: Vec<Option<&Node>> = match beside {
                        Some(b) => (0..child.len()).map(|i| b.get_index(i)).collect(),
                        None => vec![None; child.len()],
                    };
                    let (mut seq, mut meta) = (Node::seq(), Node::seq());
                    let mut annotated = false;
                    for (v, m) in items(child).into_iter().zip(metas) {
                        let text = v.as_str().unwrap_or_default();
                        match operation(m)? {
                            Some(op) => {
                                refuse_below(under, Some(op), &p)?;
                                only_operation(m, &p)?;
                                let vp = p.join(Seg::Keys(vec![(".".into(), text.to_owned())]));
                                points.push(point(op, &vp, Some(v.clone())));
                            }
                            None => {
                                seq.push(v.clone());
                                let kept = m.and_then(without_operation);
                                annotated |= kept.is_some();
                                meta.push(kept.unwrap_or_else(Node::null));
                            }
                        }
                    }
                    rest.insert((*name).clone(), seq);
                    if annotated {
                        rest.insert(format!("@{name}"), meta);
                    }
                }
                SKind::Leaf { .. } => match operation(beside)? {
                    Some(op) => {
                        refuse_below(under, Some(op), &p)?;
                        only_operation(beside, &p)?;
                        if keys.contains(name) {
                            return Err(Error::InvalidValue(format!(
                                "{}: `operation` on a key of a list entry",
                                p.to_slash()
                            )));
                        }
                        points.push(point(op, &p, Some((*child).clone())));
                    }
                    None => {
                        rest.insert((*name).clone(), (*child).clone());
                        if let Some(m) = beside.and_then(without_operation) {
                            rest.insert(format!("@{name}"), m);
                        }
                    }
                },
                _ => {
                    rest.insert((*name).clone(), (*child).clone());
                }
            }
        }
        Ok(rest)
    }

    /// The `None` edits of the rest of the tree: one for each node of the rest that has
    /// no child in the rest. The keys of an entry do not count as its children.
    fn et_none(
        &self,
        rest: &Node,
        (schema, keys): (&[SNode], &[String]),
        at: &Path,
        out: &mut Points,
    ) {
        let members: Vec<(&String, &Node)> = match rest.value() {
            Value::Map(m) => m.iter().collect(),
            Value::OMap(m) => m.iter().collect(),
            _ => Vec::new(),
        };
        let children: Vec<(&String, &Node)> = members
            .into_iter()
            .filter(|(k, v)| {
                !k.starts_with('@') && !keys.contains(k) && !(v.is_seq() && v.is_empty())
            })
            .collect();
        if children.is_empty() {
            if !at.is_empty() {
                out.push(Edit::none(&at.to_slash()));
            }
            return;
        }
        for (name, child) in children {
            let p = at.join(Seg::Key(name.clone()));
            let Some(s) = data_child(schema, name) else {
                out.push(Edit::none(&p.to_slash()));
                continue;
            };
            match &s.kind {
                SKind::Container { .. } => self.et_none(child, (&s.children, &[]), &p, out),
                SKind::List { keys, .. } => {
                    for entry in items(child) {
                        let kv = keys
                            .iter()
                            .map(|k| {
                                let v = entry.get(k).and_then(Node::as_str).unwrap_or_default();
                                (k.clone(), v.to_owned())
                            })
                            .collect();
                        let ep = p.join(Seg::Keys(kv));
                        self.et_none(entry, (&s.children, keys), &ep, out);
                    }
                }
                SKind::LeafList { .. } => {
                    for v in items(child) {
                        let text = v.as_str().unwrap_or_default().to_owned();
                        out.push(Edit::none(
                            &p.join(Seg::Keys(vec![(".".into(), text)])).to_slash(),
                        ));
                    }
                }
                _ => out.push(Edit::none(&p.to_slash())),
            }
        }
    }
}

/// A point below a `delete` or a `remove` point: RFC 6241 §7.2 does not define the
/// result, so it is refused.
fn refuse_below(under: Option<EditOp>, op: Option<EditOp>, at: &Path) -> Result<()> {
    match (under, op) {
        (Some(u @ (EditOp::Delete | EditOp::Remove)), Some(_)) => Err(Error::InvalidValue(
            format!("{}: `operation` below a {u:?} point", at.to_slash()),
        )),
        _ => Ok(()),
    }
}

/// The edit of a point. `delete` and `remove` have no payload.
fn point(op: EditOp, at: &Path, payload: Option<Node>) -> Edit {
    let path = at.to_slash();
    match op {
        EditOp::Delete => Edit::delete(&path),
        EditOp::Remove => Edit::remove(&path),
        _ => {
            let yaml = payload.map(|n| n.to_yaml()).unwrap_or_default();
            match op {
                EditOp::Replace => Edit::replace(&path, &yaml),
                EditOp::Create => Edit::create(&path, &yaml),
                _ => Edit::merge(&path, &yaml),
            }
        }
    }
}

/// The operation of a metadata object, if it has one.
fn operation(meta: Option<&Node>) -> Result<Option<EditOp>> {
    let Some(v) = meta.and_then(|m| m.get(OPERATION)).and_then(Node::as_str) else {
        return Ok(None);
    };
    Ok(Some(match v {
        "merge" => EditOp::Merge,
        "replace" => EditOp::Replace,
        "create" => EditOp::Create,
        "delete" => EditOp::Delete,
        "remove" => EditOp::Remove,
        _ => return Err(Error::BadAttribute(format!("`operation` `{v}`"))),
    }))
}

/// A point on a leaf or a leaf-list value has a scalar payload, which cannot carry
/// other annotations.
fn only_operation(meta: Option<&Node>, at: &Path) -> Result<()> {
    match meta.and_then(without_operation) {
        Some(_) => Err(Error::InvalidValue(format!(
            "{}: an annotation beside `operation` on a leaf or leaf-list value is not supported",
            at.to_slash()
        ))),
        None => Ok(()),
    }
}

/// The metadata object without the operation, or `None` if nothing stays.
fn without_operation(meta: &Node) -> Option<Node> {
    let mut out = Node::map();
    if let Value::Map(m) = meta.value() {
        for (k, v) in m.iter() {
            if k != OPERATION {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The items of a sequence.
fn items(n: &Node) -> Vec<&Node> {
    (0..n.len()).filter_map(|i| n.get_index(i)).collect()
}

/// `n` without the mappings and sequences that are empty.
fn pruned(n: Node) -> Node {
    match n.value() {
        Value::Map(_) | Value::OMap(_) => {
            let mut out = Node::map();
            let members: Vec<(String, Node)> = match n.value() {
                Value::Map(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                Value::OMap(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                _ => Vec::new(),
            };
            for (k, v) in members {
                let v = pruned(v);
                if !(v.is_branch() && v.is_empty()) {
                    out.insert(k, v);
                }
            }
            out
        }
        Value::Seq(_) => {
            let mut out = Node::seq();
            for i in items(&n) {
                out.push(pruned(i.clone()));
            }
            out
        }
        Value::Scalar(_) => n,
    }
}
