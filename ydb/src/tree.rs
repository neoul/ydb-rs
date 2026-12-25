//! Tree editing. Every mutation goes through [`Editor`], which records a
//! [`Change`] for each node it touches.
//!
//! YANG semantics (see [`crate::yang`]) are applied here: list entries are
//! merged by key, leaf-lists never hold a value twice, key leaves of an
//! existing entry cannot change, and typed leaves are validated.

use std::collections::VecDeque;

use crate::change::{Change, Op};
use crate::error::{Error, Result};
use crate::node::{matches_kv, Kind, Node, Value};
use crate::path::{Path, Seg};
use crate::yang::{self, Schema};

pub(crate) struct Editor<'c> {
    pub changes: &'c mut Vec<Change>,
}

fn compatible(a: Kind, b: Kind) -> bool {
    matches!(
        (a, b),
        (Kind::Map | Kind::OMap, Kind::Map | Kind::OMap) | (Kind::Seq, Kind::Seq)
    )
}

fn map_remove(node: &mut Node, k: &str) -> Option<Node> {
    let k = node.resolve_key(k)?.to_owned();
    let k = k.as_str();
    match &mut node.value {
        Value::Map(m) => m.remove(k),
        Value::OMap(m) => m.shift_remove(k),
        _ => None,
    }
}

/// Insert into a mapping; YANG list entries go to their ordered position.
fn map_insert(node: &mut Node, k: String, v: Node) {
    match &mut node.value {
        Value::Map(m) => {
            m.insert(k, v);
        }
        Value::OMap(m) => {
            m.insert(k, v);
        }
        _ => unreachable!("map_insert on non-mapping"),
    }
}

/// Container to create for a missing parent, from the segment that follows.
fn container_for(next: Option<&Seg>) -> Node {
    match next {
        Some(Seg::Index(_)) => Node::seq(),
        Some(Seg::Keys(kv)) if kv.iter().any(|(k, _)| k == ".") => Schema::LeafList {
            user_ordered: false,
            repeats: false,
        }
        .empty_node(),
        Some(Seg::Keys(kv)) => Schema::List {
            keys: kv.iter().map(|(k, _)| k.clone()).collect(),
            user_ordered: false,
        }
        .empty_node(),
        _ => Node::map(),
    }
}

fn is_leaf_list(n: &Node) -> bool {
    matches!(n.schema(), Some(Schema::LeafList { .. }))
}

/// Where a child lives in its parent.
enum Loc {
    Key(String),
    Idx(usize),
}

/// Find the child addressed by `seg`: its canonical segment and location.
fn locate(node: &Node, seg: &Seg) -> Option<(Seg, Loc)> {
    match &node.value {
        Value::Seq(q) => {
            let i = match seg {
                Seg::Keys(kv) => q.iter().position(|n| matches_kv(n, kv))?,
                s => s.as_index()?,
            };
            (i < q.len()).then_some((Seg::Index(i), Loc::Idx(i)))
        }
        Value::Map(_) | Value::OMap(_) => {
            if let Some((_, keys, _)) = yang::list_keys(node) {
                let (internal, kv) = yang::seg_entry_key(&keys, seg).ok()?;
                node.get(&internal)?;
                Some((Seg::Keys(kv), Loc::Key(internal)))
            } else if let Seg::Keys(kv) = seg {
                let name = node
                    .children()
                    .find(|(_, n)| matches_kv(n, kv))
                    .map(|(k, _)| k.to_string())?;
                Some((Seg::Key(name.clone()), Loc::Key(name)))
            } else {
                let k = node.resolve_key(&seg.as_key())?.to_owned();
                Some((Seg::Key(k.clone()), Loc::Key(k)))
            }
        }
        Value::Scalar(_) => None,
    }
}

fn loc_mut<'a>(node: &'a mut Node, loc: &Loc) -> &'a mut Node {
    match loc {
        Loc::Key(k) => node.child_mut(&Seg::Key(k.clone())).expect("located"),
        Loc::Idx(i) => node.child_mut(&Seg::Index(*i)).expect("located"),
    }
}

fn loc_remove(node: &mut Node, loc: &Loc) -> Option<Node> {
    match (loc, &mut node.value) {
        (Loc::Idx(i), Value::Seq(q)) => q.remove(*i),
        (Loc::Key(k), _) => map_remove(node, k),
        _ => None,
    }
}

fn key_change_error(key: &str) -> Error {
    Error::Validation(format!(
        "`{key}` is a key of the list entry and cannot be changed or deleted"
    ))
}

impl Editor<'_> {
    fn record(&mut self, op: Op, path: &Path, old: Option<Node>, new: Option<Node>) {
        self.changes.push(Change {
            op,
            path: path.clone(),
            old,
            new,
        });
    }

    /// Record creation of `node` and its subtree (parent first).
    fn created(&mut self, path: &mut Path, node: &Node) {
        self.record(Op::Create, path, None, Some(node.shell()));
        for (seg, c) in node.entries() {
            path.push(seg);
            self.created(path, c);
            path.pop();
        }
    }

    /// Record deletion of `node` and its subtree (children first, sequences
    /// from the back so that replaying by index stays valid).
    fn deleted(&mut self, path: &mut Path, node: &Node) {
        for (seg, c) in node.entries().rev() {
            path.push(seg);
            self.deleted(path, c);
            path.pop();
        }
        self.record(Op::Delete, path, Some(node.shell()), None);
    }

    /// Prepare a subtree for insertion and record it.
    fn create(&mut self, path: &mut Path, mut node: Node) -> Result<Node> {
        node.strip_delete_markers();
        yang::normalize(&mut node)?;
        self.created(path, &node);
        Ok(node)
    }

    /// Merge `src` into the document root.
    pub fn merge_root(&mut self, root: &mut Node, mut src: Node) -> Result<()> {
        if src.is_scalar() {
            return Err(Error::Yaml(
                "a scalar document cannot be merged into the root".into(),
            ));
        }
        yang::normalize(&mut src)?;
        let mut path = Path::root();
        if !compatible(root.kind(), src.kind()) {
            if !root.is_empty() {
                return Err(Error::Yaml(format!(
                    "cannot merge a {:?} document into a non-empty {:?} root",
                    src.kind(),
                    root.kind()
                )));
            }
            *root = Node::empty(src.kind());
        }
        if let (Kind::Map, Kind::OMap) = (root.kind(), src.kind()) {
            if root.is_empty() && src.schema().is_none() {
                *root = Node::omap();
            }
        }
        if src.tag.is_some() && !src.is_delete_marker() {
            root.tag = src.tag.clone();
        }
        // An annotation is not data, so it is not a change (RFC 7952 §3).
        root.merge_metadata(src.meta.take());
        self.merge_children(root, src, &mut path)
    }

    /// Merge `src` onto the existing node `target` at `path`.
    pub fn merge_node(&mut self, target: &mut Node, mut src: Node, path: &mut Path) -> Result<()> {
        yang::adopt(target, &mut src)?;
        // An annotation is not data, so it is not a change (RFC 7952 §3). A node that
        // `src` replaces below takes the annotations of `src` with it.
        let scalars = target.kind() == Kind::Scalar && src.kind() == Kind::Scalar;
        if scalars || compatible(target.kind(), src.kind()) {
            target.merge_metadata(src.meta.take());
        }
        match (target.kind(), src.kind()) {
            (Kind::Scalar, Kind::Scalar) => {
                let tag_changed = src.tag.is_some() && target.tag != src.tag;
                if target.value != src.value || tag_changed {
                    let old = target.shell();
                    target.value = src.value;
                    target.tag = src.tag;
                    let new = target.shell();
                    self.record(Op::Replace, path, Some(old), Some(new));
                }
                Ok(())
            }
            (a, b) if compatible(a, b) => {
                if src.tag.is_some() && target.tag != src.tag {
                    match (target.schema(), src.schema()) {
                        (
                            Some(Schema::List { keys: k1, .. }),
                            Some(Schema::List { keys: k2, .. }),
                        ) if k1 != k2 && !target.is_empty() => {
                            return Err(Error::Validation(format!(
                                "{path}: list keys ({}) cannot change to ({})",
                                k1.join(", "),
                                k2.join(", ")
                            )));
                        }
                        _ => target.tag.clone_from(&src.tag),
                    }
                }
                self.merge_children(target, src, path)
            }
            (_, b) => {
                if target.is_branch() && target.is_empty() && b != Kind::Scalar {
                    // An empty container takes the shape of the incoming one.
                    let old = std::mem::replace(target, Node::empty(b));
                    self.deleted(path, &old);
                    target.tag = src.tag.clone();
                    let shell = target.shell();
                    self.created(path, &shell);
                    return self.merge_children(target, src, path);
                }
                let mark = self.changes.len();
                let old = std::mem::replace(target, Node::null());
                self.deleted(path, &old);
                match self.create(path, src) {
                    Ok(n) => {
                        *target = n;
                        Ok(())
                    }
                    Err(e) => {
                        // Invalid input: leave the old subtree in place.
                        *target = old;
                        self.changes.truncate(mark);
                        Err(e)
                    }
                }
            }
        }
    }

    /// Merge the children of `src` into the compatible container `target`.
    fn merge_children(&mut self, target: &mut Node, src: Node, path: &mut Path) -> Result<()> {
        match src.value {
            Value::Map(m) => {
                for (k, v) in m {
                    self.merge_entry(target, k, v, path)?;
                }
            }
            Value::OMap(m) => {
                for (k, v) in m {
                    self.merge_entry(target, k, v, path)?;
                }
            }
            Value::Seq(items) => {
                // Sequences behave as FIFO queues: new entries go to the tail.
                // Leaf-lists skip values they already hold. If a value can be there more than
                // one time, each value of `src` stands for another one of the target.
                let repeats = match target.schema() {
                    Some(Schema::LeafList { repeats, .. }) => Some(repeats),
                    _ => None,
                };
                let mut taken = std::collections::HashSet::new();
                for v in items {
                    if v.is_delete_marker() {
                        continue;
                    }
                    let end = target.len();
                    if let (Some(repeats), Value::Seq(have)) = (repeats, &mut target.value) {
                        let mut all = have.iter_mut().enumerate();
                        let same = all.find(|(i, n)| {
                            n.as_str().is_some() && n.as_str() == v.as_str() && !taken.contains(i)
                        });
                        if repeats {
                            taken.insert(same.as_ref().map_or(end, |(i, _)| *i));
                        }
                        if let Some((_, n)) = same {
                            n.merge_metadata(v.meta);
                            continue;
                        }
                    }
                    let idx = target.len();
                    path.push(Seg::Index(idx));
                    let v = self.create(path, v);
                    path.pop();
                    target.push(v?);
                }
            }
            Value::Scalar(_) => {}
        }
        Ok(())
    }

    fn merge_entry(
        &mut self,
        target: &mut Node,
        k: String,
        v: Node,
        path: &mut Path,
    ) -> Result<()> {
        // Use the stored spelling of a module-qualified name.
        let k = match target.resolve_key(&k) {
            Some(stored) if stored != k => stored.to_owned(),
            _ => k,
        };
        let seg = match yang::list_keys(target) {
            Some((_, keys, _)) => yang::entry_seg(&keys, &k),
            None => Seg::Key(k.clone()),
        };
        path.push(seg);
        let r = if v.is_delete_marker() {
            if let Some(old) = map_remove(target, &k) {
                self.deleted(path, &old);
            }
            Ok(())
        } else if let Some(existing) = target.child_mut(&Seg::Key(k.clone())) {
            self.merge_node(existing, v, path)
        } else {
            self.create(path, v).map(|v| map_insert(target, k, v))
        };
        path.pop();
        r
    }

    /// Delete what `tmpl` describes. A leaf in the template deletes the whole
    /// matching subtree; a sequence of N entries pops N entries from the head.
    /// List entries are matched by key (an entry with only its keys deletes
    /// the entry); leaf-list values are matched by value.
    pub fn delete_template(&mut self, target: &mut Node, tmpl: &Node, path: &mut Path) {
        if let Some((_, keys, _)) = yang::list_keys(target) {
            let mut t = tmpl.clone();
            t.tag.clone_from(&target.tag);
            if yang::normalize(&mut t).is_err() {
                return;
            }
            for (internal, te) in t.children() {
                let Some(loc) = target
                    .get(&internal.to_string())
                    .map(|_| Loc::Key(internal.to_string()))
                else {
                    continue;
                };
                path.push(yang::entry_seg(&keys, &internal.to_string()));
                let mut rest = te.clone();
                for k in &keys {
                    map_remove(&mut rest, k);
                }
                if rest.is_empty() {
                    if let Some(old) = loc_remove(target, &loc) {
                        self.deleted(path, &old);
                    }
                } else {
                    self.delete_template(loc_mut(target, &loc), &rest, path);
                }
                path.pop();
            }
            return;
        }
        match &tmpl.value {
            Value::Seq(t) if is_leaf_list(target) => {
                for v in t.iter().filter_map(Node::as_str) {
                    if let Value::Seq(q) = &mut target.value {
                        if let Some(i) = q.iter().position(|n| n.as_str() == Some(v)) {
                            let old = q.remove(i).unwrap();
                            path.push(Seg::Index(i));
                            self.deleted(path, &old);
                            path.pop();
                        }
                    }
                }
            }
            Value::Map(_) | Value::OMap(_) if target.is_mapping() => {
                for (k, t) in tmpl.children() {
                    let key = k.to_string();
                    path.push(Seg::Key(key.clone()));
                    if t.is_leaf() {
                        if let Some(old) = map_remove(target, &key) {
                            self.deleted(path, &old);
                        }
                    } else if let Some(child) = target.child_mut(&Seg::Key(key)) {
                        self.delete_template(child, t, path);
                    }
                    path.pop();
                }
            }
            Value::Map(_) | Value::OMap(_) if target.is_seq() => {
                // `list: {0: }` style: delete or descend by index, highest first.
                let mut entries: Vec<(usize, &Node)> = tmpl
                    .children()
                    .filter_map(|(k, t)| k.to_string().parse().ok().map(|i| (i, t)))
                    .collect();
                entries.sort_by_key(|e| std::cmp::Reverse(e.0));
                for (i, t) in entries {
                    path.push(Seg::Index(i));
                    if t.is_leaf() {
                        if let Value::Seq(q) = &mut target.value {
                            if let Some(old) = q.remove(i) {
                                self.deleted(path, &old);
                            }
                        }
                    } else if let Some(child) = target.child_mut(&Seg::Index(i)) {
                        self.delete_template(child, t, path);
                    }
                    path.pop();
                }
            }
            Value::Seq(t) => {
                if let Value::Seq(q) = &mut target.value {
                    for _ in 0..t.len().max(1) {
                        let Some(old) = q.pop_front() else { break };
                        path.push(Seg::Index(0));
                        self.deleted(path, &old);
                        path.pop();
                    }
                }
            }
            _ => {}
        }
    }

    /// Turn a scalar (or an empty plain mapping that is about to receive a
    /// list entry) on the way to a deeper path into the right container.
    fn ensure_branch(&mut self, cur: &mut Node, path: &mut Path, next: &Seg) {
        let to_list = matches!(next, Seg::Keys(_))
            && cur.is_mapping()
            && cur.is_empty()
            && cur.schema().is_none();
        if cur.is_scalar() || to_list {
            let old = std::mem::replace(cur, container_for(Some(next)));
            self.deleted(path, &old);
            let shell = cur.shell();
            self.created(path, &shell);
        }
    }

    /// Merge `src` at a concrete path, creating missing parents. A missing
    /// parent becomes a sequence when the next segment is an index, a YANG
    /// list when it is a key predicate, and a mapping otherwise. On a
    /// sequence, an index equal to its length appends.
    pub fn merge_at(&mut self, root: &mut Node, target: &Path, mut src: Node) -> Result<()> {
        let segs = target.segments();
        if segs.is_empty() {
            return self.merge_root(root, src);
        }
        yang::normalize(&mut src)?;
        let mut path = Path::root();
        let mut cur = root;
        // Key names when `cur` is a YANG list entry.
        let mut entry_keys: Option<Vec<String>> = None;
        for (i, seg) in segs.iter().enumerate() {
            let next = segs.get(i + 1);
            let last = next.is_none();
            if let (Some(keys), Seg::Key(k)) = (&entry_keys, seg) {
                if keys.contains(k) {
                    let same = last
                        && src.as_str().is_some()
                        && cur.get(k).and_then(Node::as_str) == src.as_str();
                    return if same {
                        Ok(())
                    } else {
                        Err(key_change_error(k))
                    };
                }
            }
            self.ensure_branch(cur, &mut path, seg);

            // A keyed YANG list: entries by key.
            if let Some((_, keys, _)) = yang::list_keys(cur) {
                let (internal, kv) = match seg {
                    // `[+]` on a keyed list: the entry's own key leaves say where it goes.
                    Seg::Index(_) if last => {
                        let vals = yang::key_values(&src, &keys).ok_or_else(|| {
                            Error::Validation(format!(
                                "{path}: a new list entry needs its key leaves ({})",
                                keys.join(", ")
                            ))
                        })?;
                        let kv: Vec<(String, String)> = keys
                            .iter()
                            .cloned()
                            .zip(vals.iter().map(|v| v.to_string()))
                            .collect();
                        (yang::entry_key(vals), kv)
                    }
                    Seg::Index(_) => {
                        return Err(Error::PathMismatch(format!(
                            "{path} is a keyed list; use [key=value]"
                        )))
                    }
                    _ => yang::seg_entry_key(&keys, seg)?,
                };
                path.push(Seg::Keys(kv.clone()));
                if last {
                    if src.is_delete_marker() {
                        if let Some(old) = map_remove(cur, &internal) {
                            self.deleted(&mut path, &old);
                        }
                        return Ok(());
                    }
                    let entry = entry_with_keys(src, &kv)?;
                    if let Some(existing) = cur.child_mut(&Seg::Key(internal.clone())) {
                        return self.merge_node(existing, entry, &mut path);
                    }
                    let n = self.create(&mut path, entry)?;
                    map_insert(cur, internal, n);
                    return Ok(());
                }
                if cur.get(&internal).is_none() {
                    let n = self.create(&mut path, yang::new_entry(&kv))?;
                    map_insert(cur, internal.clone(), n);
                }
                entry_keys = Some(keys);
                cur = cur.child_mut(&Seg::Key(internal)).unwrap();
                continue;
            }
            entry_keys = None;

            if cur.is_seq() {
                let len = cur.len();
                let (idx, fresh) = match seg {
                    Seg::Keys(kv) => match cur.children().position(|(_, n)| matches_kv(n, kv)) {
                        Some(i) => (i, None),
                        None if kv.len() == 1 && kv[0].0 == "." => {
                            (len, Some(Node::scalar(kv[0].1.clone())))
                        }
                        None => (len, Some(yang::new_entry(kv))),
                    },
                    _ => (
                        seg.as_index().ok_or_else(|| {
                            Error::PathMismatch(format!(
                                "{path} is a sequence; `{}` is not an index",
                                seg.as_key()
                            ))
                        })?,
                        None,
                    ),
                };
                if idx > len {
                    return Err(Error::PathMismatch(format!(
                        "{idx} is past the end of {path}"
                    )));
                }
                let by_value = matches!(seg, Seg::Keys(kv) if kv.iter().any(|(k, _)| k == "."));
                let repeats = matches!(cur.schema(), Some(Schema::LeafList { repeats: true, .. }));
                if last && is_leaf_list(cur) && idx == len && !repeats {
                    // Adding a value a leaf-list already has is a no-op.
                    let v = fresh.as_ref().map_or(src.as_str(), Node::as_str);
                    if v.is_some_and(|v| cur.children().any(|(_, n)| n.as_str() == Some(v))) {
                        return Ok(());
                    }
                }
                path.push(Seg::Index(idx));
                let Value::Seq(q) = &mut cur.value else {
                    unreachable!()
                };
                if idx == len {
                    let had_fresh = fresh.is_some();
                    let base = fresh.unwrap_or_else(|| {
                        if last {
                            src.clone()
                        } else {
                            container_for(next)
                        }
                    });
                    let n = self.create(&mut path, base)?;
                    q.push_back(n);
                    if last {
                        if had_fresh && !by_value && !src.is_empty() {
                            return self.merge_node(&mut q[idx], src, &mut path);
                        }
                        return Ok(());
                    }
                } else if last {
                    if src.is_delete_marker() {
                        let old = q.remove(idx).unwrap();
                        self.deleted(&mut path, &old);
                        return Ok(());
                    }
                    if by_value {
                        return Ok(());
                    }
                    return self.merge_node(&mut q[idx], src, &mut path);
                }
                cur = &mut q[idx];
            } else {
                let key = match seg {
                    Seg::Keys(_) => match locate(cur, seg) {
                        Some((Seg::Key(k), _)) => k,
                        _ => {
                            return Err(Error::PathMismatch(format!(
                                "{path} is not a list; no entry matches {seg}"
                            )))
                        }
                    },
                    s => s.as_key().into_owned(),
                };
                if last {
                    return self.merge_entry(cur, key, src, &mut path);
                }
                path.push(Seg::Key(key.clone()));
                if cur.get(&key).is_none() {
                    let n = self.create(&mut path, container_for(next))?;
                    map_insert(cur, key.clone(), n);
                }
                cur = cur.child_mut(&Seg::Key(key)).unwrap();
            }
        }
        Ok(())
    }

    /// Delete the node at a concrete path. Returns whether it existed.
    pub fn delete_at(&mut self, root: &mut Node, target: &Path) -> Result<bool> {
        let segs = target.segments();
        let Some((last, parents)) = segs.split_last() else {
            self.clear(root);
            return Ok(true);
        };
        let mut path = Path::root();
        let mut cur = root;
        let mut entry_keys: Option<Vec<String>> = None;
        for seg in parents {
            let Some((canon, loc)) = locate(cur, seg) else {
                return Ok(false);
            };
            entry_keys = yang::list_keys(cur).map(|(_, k, _)| k);
            path.push(canon);
            cur = loc_mut(cur, &loc);
        }
        if let (Some(keys), Seg::Key(k)) = (&entry_keys, last) {
            if keys.contains(k) && cur.get(k).is_some() {
                return Err(key_change_error(k));
            }
        }
        let Some((canon, loc)) = locate(cur, last) else {
            return Ok(false);
        };
        path.push(canon);
        match loc_remove(cur, &loc) {
            Some(old) => {
                self.deleted(&mut path, &old);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Remove every child of `node`.
    pub fn clear(&mut self, node: &mut Node) {
        let mut path = Path::root();
        let empty = match node.value {
            Value::Seq(_) => Value::Seq(VecDeque::new()),
            Value::OMap(_) => Value::OMap(Default::default()),
            _ => Value::Map(Default::default()),
        };
        let old = Node {
            value: std::mem::replace(&mut node.value, empty),
            tag: node.tag.clone(),
            meta: None,
            modified: 0,
        };
        for (seg, c) in old.entries().rev() {
            path.push(seg);
            self.deleted(&mut path, c);
            path.pop();
        }
    }
}

/// The entry to merge at `[k=v]`: `src` with its key leaves checked or added.
fn entry_with_keys(src: Node, kv: &[(String, String)]) -> Result<Node> {
    let mut e = if src.is_scalar() && src.is_empty() {
        Node::map()
    } else {
        src
    };
    if !e.is_mapping() {
        return Err(Error::Validation("a list entry must be a mapping".into()));
    }
    for (k, v) in kv {
        match e.get(k).map(|n| n.as_str()) {
            Some(Some(x)) if x == v => {}
            Some(_) => return Err(key_change_error(k)),
            None => {
                e.insert(k.clone(), Node::scalar(v.clone()));
            }
        }
    }
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_documents;

    fn doc(s: &str) -> Node {
        parse_documents(s).unwrap().remove(0)
    }

    fn run(root: &mut Node, f: impl FnOnce(&mut Editor, &mut Node)) -> Vec<String> {
        let mut ch = vec![];
        let mut ed = Editor { changes: &mut ch };
        f(&mut ed, root);
        ch.iter().map(|c| c.to_string()).collect()
    }

    /// Replaying the recorded changes on a copy of the original gives the same tree.
    fn check_replay(before: &Node, after: &Node, changes: &[Change]) {
        let mut copy = before.clone();
        let mut sink = vec![];
        let mut ed = Editor { changes: &mut sink };
        for c in changes {
            match c.op {
                Op::Delete => {
                    assert!(
                        ed.delete_at(&mut copy, &c.path).unwrap(),
                        "replay delete {}",
                        c.path
                    );
                }
                _ => ed
                    .merge_at(&mut copy, &c.path, c.new.clone().unwrap())
                    .unwrap(),
            }
        }
        assert_eq!(&copy, after);
    }

    #[test]
    fn merge_records_changes() {
        let mut root = Node::map();
        let ch = run(&mut root, |ed, r| {
            ed.merge_root(r, doc("a:\n  x: 1\n  l: [p, q]\n")).unwrap()
        });
        assert_eq!(
            ch,
            [
                "c .a",
                "c .a.l",
                "c .a.l[0] = p",
                "c .a.l[1] = q",
                "c .a.x = 1"
            ]
        );

        let before = root.clone();
        let mut changes = vec![];
        {
            let mut ed = Editor {
                changes: &mut changes,
            };
            ed.merge_root(
                &mut root,
                doc("a:\n  x: 2\n  l: [r]\n  y: !ydb!delete\n  x2: {n: !ydb!delete, m: 1}\n"),
            )
            .unwrap();
        }
        let s: Vec<String> = changes.iter().map(|c| c.to_string()).collect();
        assert_eq!(
            s,
            [
                "c .a.l[2] = r",
                "r .a.x = 2 (was 1)",
                "c .a.x2",
                "c .a.x2.m = 1"
            ]
        );
        check_replay(&before, &root, &changes);
        // merging the same thing again changes nothing
        let ch = run(&mut root, |ed, r| {
            ed.merge_root(r, doc("a:\n  x: 2\n")).unwrap()
        });
        assert!(ch.is_empty());
    }

    #[test]
    fn type_change_and_delete() {
        let mut root = doc("a:\n  b: [1, 2, 3]\n  c: v\n");
        let before = root.clone();
        let mut changes = vec![];
        {
            let mut ed = Editor {
                changes: &mut changes,
            };
            ed.merge_root(&mut root, doc("a:\n  c:\n    d: 1\n"))
                .unwrap();
            ed.delete_template(&mut root, &doc("a:\n  b: [x, y]\n"), &mut Path::root());
        }
        assert_eq!(root.at(".a.b").unwrap().len(), 1);
        assert_eq!(root.at(".a.b[0]").unwrap().as_str(), Some("3"));
        assert_eq!(root.at(".a.c.d").unwrap().as_str(), Some("1"));
        check_replay(&before, &root, &changes);

        let before = root.clone();
        let mut changes = vec![];
        {
            let mut ed = Editor {
                changes: &mut changes,
            };
            ed.delete_template(&mut root, &doc("a:\n  c:\n"), &mut Path::root());
        }
        assert_eq!(
            changes.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            ["d .a.c.d", "d .a.c"]
        );
        check_replay(&before, &root, &changes);
    }

    #[test]
    fn path_ops() {
        let mut root = Node::map();
        let before = root.clone();
        let mut changes = vec![];
        {
            let mut ed = Editor {
                changes: &mut changes,
            };
            ed.merge_at(
                &mut root,
                &Path::parse(".x.list[0].name").unwrap(),
                Node::scalar("a"),
            )
            .unwrap();
            ed.merge_at(
                &mut root,
                &Path::parse(".x.list[1]").unwrap(),
                Node::scalar("b"),
            )
            .unwrap();
            ed.merge_at(
                &mut root,
                &Path::parse("/x/list/0/name").unwrap(),
                Node::scalar("A"),
            )
            .unwrap();
            assert!(ed
                .merge_at(
                    &mut root,
                    &Path::parse(".x.list[5]").unwrap(),
                    Node::scalar("z")
                )
                .is_err());
            ed.merge_at(&mut root, &Path::parse(".x.s").unwrap(), Node::scalar("1"))
                .unwrap();
            ed.merge_at(
                &mut root,
                &Path::parse(".x.s.deeper").unwrap(),
                Node::scalar("2"),
            )
            .unwrap();
            assert!(ed
                .delete_at(&mut root, &Path::parse("/x/list/0").unwrap())
                .unwrap());
            assert!(!ed
                .delete_at(&mut root, &Path::parse("/x/nope/q").unwrap())
                .unwrap());
        }
        assert!(root.at(".x.list").unwrap().is_seq());
        assert_eq!(root.at(".x.list[0]").unwrap().as_str(), Some("b"));
        assert_eq!(root.at(".x.s.deeper").unwrap().as_str(), Some("2"));
        check_replay(&before, &root, &changes);

        let mut changes = vec![];
        let before = root.clone();
        {
            let mut ed = Editor {
                changes: &mut changes,
            };
            ed.clear(&mut root);
        }
        assert_eq!(root.len(), 0);
        check_replay(&before, &root, &changes);
    }
}
