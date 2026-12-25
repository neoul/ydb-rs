//! The local data of a peer (docs/local-data-design.md): the current values under the
//! local subscriptions, in one tree for each datastore.
//!
//! The trees have no schema. The payloads of the hub have the tags of the lists, so a
//! tree merges them as the tree of the hub does. A local subscription keeps the subset of the
//! schema that the hub sends, for the check of a write without a connection
//! (docs/peer-schema-design.md).

use std::collections::{BTreeSet, HashMap};

use super::hub::digest_of;
use super::hub::path::{
    literal_prefix, parse_path, parse_pattern, relevant, same, starts_with, to_string, Seg as Part,
};
use super::hub::split::join_nodes;
use super::hub::store::{edit_as_the_hub, node_of, value_of_json, with_tags};
use super::hub::write::refused;
use super::message::Code;
use super::op::{Change, Difference, EditKind};
use super::wire::{self, Value};
use crate::error::{Error, ErrorDetail, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::schema::SchemaSet;
use crate::{yang, Ydb};

/// A local subscription: its number and its patterns.
struct Kept {
    sub: u64,
    /// One pattern for each path of the registration.
    patterns: Vec<Vec<Part>>,
    /// The hub sends the content of now again. The first message of it removes the data
    /// that the subscription has from before.
    again: bool,
    /// The content of now came one time or more. Before that, the peer does not know the
    /// data of the hub, so it does not hold the data.
    synced: bool,
    /// The subset of the schema for the pattern, if the hub sent one
    /// (docs/peer-schema-design.md).
    subset: Option<Subset>,
    /// The hub of this connection told the subset, or that the peer has it.
    told: bool,
    /// The nodes of the parts of a subset that came, while more parts come.
    parts: Vec<Value>,
    /// The copy of an owner registration that is not a subscriber. The peer does not write
    /// its data again after it connects again: the copy has the configuration of the other
    /// peers too (docs/local-data-design.md).
    copy: bool,
}

impl Kept {
    /// True if `path` is a node that a pattern matches, or is below one.
    fn holds(&self, path: &[String]) -> bool {
        self.patterns.iter().any(|p| holds(p, path))
    }

    /// True if `path` is in the data of the subscription, or is above such data.
    fn touches(&self, path: &[String]) -> bool {
        self.patterns.iter().any(|p| relevant(p, path))
    }
}

/// The subset of a schema, as a schema that checks a write.
struct Subset {
    digest: String,
    schema: std::sync::Arc<SchemaSet>,
}

/// The refusal of a write into the local data: what the hub gives for the same write.
pub(crate) struct Refused {
    pub code: Code,
    pub message: String,
    pub detail: Option<Box<ErrorDetail>>,
}

impl From<(Code, String)> for Refused {
    fn from((code, message): (Code, String)) -> Refused {
        Refused {
            code,
            message,
            detail: None,
        }
    }
}

struct Tree {
    db: Ydb,
    kept: Vec<Kept>,
    stale: BTreeSet<Vec<String>>,
}

/// What [`Local::read`] found.
pub(crate) struct Found {
    pub yaml: Option<String>,
    pub stale: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Local {
    trees: HashMap<String, Tree>,
}

fn invalid(message: String) -> Error {
    Error::InvalidValue(message)
}

/// True if one of the paths is the other, or is below it.
fn touch(a: &[String], b: &[String]) -> bool {
    starts_with(a, b) || starts_with(b, a)
}

/// True if the pattern matches the node at `path`, not a node above or below it.
fn matches(pattern: &[Part], path: &[String]) -> bool {
    match (pattern.first(), path.first()) {
        (None, None) => true,
        (Some(Part::Any), _) => {
            matches(&pattern[1..], path) || (!path.is_empty() && matches(pattern, &path[1..]))
        }
        (Some(Part::One), Some(_)) => matches(&pattern[1..], &path[1..]),
        (Some(Part::Lit(l)), Some(p)) => same(l, p) && matches(&pattern[1..], &path[1..]),
        _ => false,
    }
}

/// True if `path` is a node that the pattern matches, or is below one.
fn holds(pattern: &[Part], path: &[String]) -> bool {
    (0..=path.len()).any(|n| matches(pattern, &path[..n]))
}

/// `v` with the names that a `get` gives: a member has its module only if two members of
/// one mapping have the same name. The tags stay.
fn bare_names(v: &Value) -> Value {
    match v {
        Value::Scalar(_) => v.clone(),
        Value::List(l) => Value::List(l.iter().map(bare_names).collect()),
        Value::Tagged(tag, inner) => Value::Tagged(tag.clone(), Box::new(bare_names(inner))),
        Value::Map(m) => {
            let bare = |k: &String| k.split_once(':').map_or(k.as_str(), |(_, n)| n).to_owned();
            let alone = |k: &String| m.iter().filter(|(o, _)| bare(o) == bare(k)).count() == 1;
            let name = |k: &String| if alone(k) { bare(k) } else { k.clone() };
            Value::Map(m.iter().map(|(k, v)| (name(k), bare_names(v))).collect())
        }
    }
}

/// True if the value has a sequence without the tag of a list or of a leaf-list.
fn plain_sequence(v: &Value) -> bool {
    match v {
        Value::Scalar(_) => false,
        Value::List(_) => true,
        Value::Map(m) => m.iter().any(|(_, c)| plain_sequence(c)),
        Value::Tagged(_, inner) => match &**inner {
            Value::List(l) => l.iter().any(plain_sequence),
            other => plain_sequence(other),
        },
    }
}

impl Tree {
    /// One change of an edit that the peer applies without the hub.
    fn write(&mut self, change: &Change) -> std::result::Result<(), Refused> {
        let bad = |message: String| Refused::from((Code::BadValue, message));
        let parts = parse_path(&change.path).map_err(bad)?;
        // The store code of the hub does the write. So the peer refuses what the hub
        // refuses, with the same code, tag and path.
        let as_the_hub = |e| {
            let fault = refused(e);
            Refused {
                code: fault.code,
                message: fault.message,
                detail: fault.detail,
            }
        };
        let held = |k: &&Kept| k.holds(&parts);
        if let Some(subset) = self.kept.iter().find(held).and_then(|k| k.subset.as_ref()) {
            let entry = (change.kind, parts, change.payload.clone());
            let schema = Some(subset.schema.clone());
            return edit_as_the_hub(&mut self.db, schema, entry).map_err(as_the_hub);
        }
        // Without a subset the peer does not know the lists of the schema.
        let text = to_string(&parts);
        let at = Path::parse(&text).map_err(|e| bad(e.to_string()))?;
        let node = match parts.as_slice() {
            [] => Some(self.db.root()).filter(|n| !n.is_empty()),
            _ => self.db.root().at_path(&at),
        };
        // the lists that the tree knows get their tags
        let value = match (&change.payload, node) {
            (Some(v), Some(n)) => Some(with_tags(n, v)),
            (v, _) => v.clone(),
        };
        if value.as_ref().is_some_and(plain_sequence) && change.kind.has_payload() {
            return Err(bad(format!(
                "the peer does not know the keys of a sequence at `{text}`: \
                 give it the tag of a list, or write with the key in the path"
            )));
        }
        if matches!(change.kind, EditKind::Delete | EditKind::Remove) && node.is_some() {
            if let [.., Seg::Keys(keys), Seg::Key(leaf)] = at.segments() {
                if keys.iter().any(|(k, _)| k == leaf) {
                    return Err(Refused {
                        code: Code::Invalid,
                        message: format!("`{text}` is a key of its list entry"),
                        detail: Some(Box::new(ErrorDetail::new("bad-element", &text))),
                    });
                }
            }
        }
        edit_as_the_hub(&mut self.db, None, (change.kind, parts, value)).map_err(as_the_hub)
    }

    /// Remove the data that `sub` has from before the peer subscribed again. Data that a
    /// subscription has from the hub of this connection stays. The data of each other
    /// subscription that waits for its content goes away too: the hub sends it again.
    fn renew(&mut self, sub: u64) {
        if !self.kept.iter().any(|k| k.sub == sub && k.again) {
            return;
        }
        let all = std::mem::take(&mut self.kept);
        let (old, fresh): (Vec<Kept>, Vec<Kept>) = all.into_iter().partition(|k| k.again);
        self.kept = fresh;
        self.prune(&Path::root());
        let marks = std::mem::take(&mut self.stale);
        let gone = |m: &Vec<String>| old.iter().any(|k| k.touches(m));
        self.stale = marks.into_iter().filter(|m| !gone(m)).collect();
        for mut kept in old {
            // The data is not that of the hub until the last part and `synced`
            // (docs/reconnect-design.md).
            kept.synced = false;
            kept.again &= kept.sub != sub;
            self.kept.push(kept);
        }
        self.kept.sort_by_key(|k| k.sub);
    }

    /// True if `path` is in the data of a local subscription.
    fn holds(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| k.holds(path))
    }

    /// True if `path` is in the data of a local subscription, or is above such data.
    fn touches(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| k.touches(path))
    }

    fn delete(&mut self, path: &[String]) {
        let done = match path {
            [] => {
                self.db.clear();
                Ok(0)
            }
            _ => self.db.remove(&to_string(path)),
        };
        if let Err(e) = done {
            log::warn!("ypeer: local data: delete {}: {e}", to_string(path));
        }
    }

    /// Remove what no local subscription holds, at and below `at`. The keys of a list
    /// entry stay.
    fn prune(&mut self, at: &Path) {
        let mut gone = Vec::new();
        if let Some(node) = self.db.root().at_path(at) {
            self.unheld(node, at, &[], &mut gone);
        }
        for path in gone {
            if let Err(e) = self.db.remove(&path) {
                log::warn!("ypeer: local data: prune {path}: {e}");
            }
        }
    }

    /// Remove each sequence without members and each mapping without members that is no
    /// data, at and below `at`. With `schema`, a mapping without members is data if it has
    /// the tag of a container with presence. Without it, such a mapping is data if a
    /// local subscription holds its path (docs/transaction-design.md). True if the node
    /// at `at` has no member then.
    fn trim(&mut self, at: &Path, schema: bool) -> bool {
        let Some(node) = self.db.root().at_path(at) else {
            return true;
        };
        if !node.is_branch() {
            return false;
        }
        let below: Vec<Path> = node.entries().map(|(seg, _)| at.join(seg)).collect();
        let mut empty = true;
        for path in below {
            if !self.trim(&path, schema) {
                empty = false;
                continue;
            }
            let text = path.to_slash();
            let node = self.db.root().at_path(&path);
            let data = node.is_some_and(Node::is_mapping)
                && match schema {
                    true => node.and_then(Node::schema) == Some(yang::Schema::Presence),
                    false => parse_path(&text)
                        .is_ok_and(|parts| self.kept.iter().any(|k| k.holds(&parts))),
                };
            if data {
                empty = false;
            } else if let Err(e) = self.db.remove(&text) {
                log::warn!("ypeer: local data: trim {text}: {e}");
            }
        }
        empty
    }

    fn unheld(&self, node: &Node, at: &Path, keys: &[String], gone: &mut Vec<String>) {
        let entry_keys = yang::list_keys(node).map(|(_, k, _)| k).unwrap_or_default();
        for (seg, child) in node.entries() {
            if matches!(&seg, Seg::Key(k) if keys.contains(k)) {
                continue;
            }
            let path = at.join(seg);
            let text = path.to_slash();
            let Ok(parts) = parse_path(&text) else {
                continue;
            };
            if self.holds(&parts) {
                continue;
            }
            if self.touches(&parts) && child.is_branch() {
                self.unheld(child, &path, &entry_keys, gone);
            } else {
                gone.push(text);
            }
        }
    }
}

impl Local {
    /// The patterns of a new local subscription: one for each path. Two local
    /// subscriptions can have the same data: the hub sends a change one time for each of
    /// them, and the second one changes nothing.
    pub(crate) fn patterns<'a>(
        &self,
        paths: impl Iterator<Item = &'a String>,
    ) -> Result<Vec<Vec<Part>>> {
        paths.map(|p| parse_pattern(p).map_err(invalid)).collect()
    }

    pub(crate) fn add(&mut self, datastore: &str, sub: u64, patterns: Vec<Vec<Part>>, copy: bool) {
        let tree = self
            .trees
            .entry(datastore.to_owned())
            .or_insert_with(|| Tree {
                db: Ydb::new(datastore),
                kept: Vec::new(),
                stale: BTreeSet::new(),
            });
        tree.kept.push(Kept {
            sub,
            patterns,
            again: false,
            synced: false,
            subset: None,
            told: false,
            parts: Vec::new(),
            copy,
        });
    }

    /// End the local subscription `sub`, if there is one, and remove its data.
    pub(crate) fn remove(&mut self, sub: u64) {
        for tree in self.trees.values_mut() {
            if let Some(at) = tree.kept.iter().position(|k| k.sub == sub) {
                tree.kept.remove(at);
                tree.prune(&Path::root());
                let marks = std::mem::take(&mut tree.stale);
                tree.stale = marks.into_iter().filter(|m| tree.touches(m)).collect();
            }
        }
        self.trees.retain(|_, t| !t.kept.is_empty());
    }

    /// The peer subscribes again for `sub`, and the hub sends the content of now.
    pub(crate) fn again(&mut self, sub: u64) {
        let all = self.trees.values_mut().flat_map(|t| t.kept.iter_mut());
        for k in all.filter(|k| k.sub == sub) {
            k.again = true;
            k.told = false;
            k.parts.clear();
        }
    }

    /// The digest of the subset that the local subscription `sub` has.
    pub(crate) fn digest(&self, sub: u64) -> Option<String> {
        let mut kept = self.trees.values().flat_map(|t| &t.kept);
        let subset = kept.find(|k| k.sub == sub)?.subset.as_ref()?;
        Some(subset.digest.clone())
    }

    /// The hub sent the subset of the schema for `sub`, or a part of it if `more` parts
    /// come. Without `nodes`, the hub has the subset of `digest`, and the peer keeps the one
    /// that it has if it is that one.
    pub(crate) fn schema(&mut self, sub: u64, digest: String, nodes: Option<&Value>, more: bool) {
        let all = self.trees.values_mut().flat_map(|t| t.kept.iter_mut());
        for k in all.filter(|k| k.sub == sub) {
            let part = match nodes {
                Some(Value::List(part)) => part.clone(),
                Some(_) => continue,
                None => {
                    k.told = true;
                    k.parts.clear();
                    if k.subset.as_ref().is_none_or(|c| c.digest != digest) {
                        k.subset = None;
                    }
                    continue;
                }
            };
            let in_parts = more || !k.parts.is_empty();
            join_nodes(&mut k.parts, part);
            if more {
                continue;
            }
            k.told = true;
            let nodes = Value::List(std::mem::take(&mut k.parts));
            // The digest is that of all the nodes. So it shows a part that is not there.
            if in_parts && digest_of(&wire::emit(&nodes)) != digest {
                log::warn!("ypeer: local data: the parts of the subset do not give its digest");
                k.subset = None;
                continue;
            }
            let mut subset = Node::map();
            subset.insert("nodes", node_of(&nodes));
            k.subset = match SchemaSet::from_subset(&subset) {
                Ok(schema) => Some(Subset {
                    digest: digest.clone(),
                    schema: std::sync::Arc::new(schema),
                }),
                Err(e) => {
                    log::warn!("ypeer: local data: {e}");
                    None
                }
            };
        }
    }

    /// True if the local subscription `sub` does not wait for its content of now.
    pub(crate) fn complete(&self, sub: u64) -> bool {
        let mut kept = self.trees.values().flat_map(|t| &t.kept);
        kept.find(|k| k.sub == sub).is_none_or(|k| k.synced)
    }

    /// The content of now of `sub` is complete.
    pub(crate) fn synced(&mut self, sub: u64) {
        for tree in self.trees.values_mut() {
            tree.renew(sub);
            for k in tree.kept.iter_mut().filter(|k| k.sub == sub) {
                k.synced = true;
                // the hub of this connection has no schema, or its subset is too large
                if !k.told {
                    k.subset = None;
                }
                k.parts.clear();
            }
        }
    }

    /// The data at `path` with the tags of its lists, if a local subscription has the
    /// path and all that is below it, and got the content of now. The inner `None` means
    /// that no data is there.
    pub(crate) fn held(&self, datastore: &str, path: &str) -> Option<Option<Value>> {
        let parts = parse_path(path).ok()?;
        let tree = self.trees.get(datastore)?;
        let known = |k: &Kept| k.synced && !k.copy && k.holds(&parts);
        tree.kept.iter().find(|k| known(k))?;
        let node = match parts.as_slice() {
            [] => Some(tree.db.root()).filter(|n| !n.is_empty()),
            _ => tree
                .db
                .root()
                .at_path(&Path::parse(&to_string(&parts)).ok()?),
        };
        Some(node.map(|n| with_tags(n, &value_of_json(&n.to_json()))))
    }

    /// The data at `paths` as YAML: one tree from the root, with the tags of its lists.
    /// `None`: no local subscription holds a path, or no data is there.
    pub(crate) fn held_tree(&self, datastore: &str, paths: &[&str]) -> Option<String> {
        let mut db = Ydb::new(datastore);
        for path in paths {
            let Some(Some(value)) = self.held(datastore, path) else {
                continue;
            };
            let parts = parse_path(path).ok()?;
            db.put(&to_string(&parts), node_of(&value)).ok()?;
        }
        let root = Some(db.root()).filter(|n| !n.is_empty())?;
        Some(wire::emit(&with_tags(
            root,
            &value_of_json(&root.to_json()),
        )))
    }

    /// True if a local subscription that got the content of now has `path` in its data.
    pub(crate) fn holds(&self, datastore: &str, path: &str) -> bool {
        let (Ok(parts), Some(tree)) = (parse_path(path), self.trees.get(datastore)) else {
            return false;
        };
        let mut kept = tree.kept.iter();
        kept.any(|k| k.synced && !k.copy && k.holds(&parts))
    }

    /// Apply the changes of an edit to the local data: all of them, or none. The peer has
    /// no connection, and it holds the data of each path (docs/reconnect-design.md). The
    /// error has the code that the hub gives.
    pub(crate) fn write(
        &mut self,
        datastore: &str,
        changes: &[Change],
    ) -> std::result::Result<(), Refused> {
        let bad = |message: String| Refused::from((Code::BadValue, message));
        let tree = self
            .trees
            .get_mut(datastore)
            .ok_or_else(|| bad(format!("no local data of `{datastore}`")))?;
        let before = tree.db.root().clone();
        let done = changes.iter().try_for_each(|c| tree.write(c));
        if done.is_err() {
            tree.db.clear();
            if let Err(e) = tree.db.put("/", before) {
                log::warn!("ypeer: local data: undo of an edit: {e}");
            }
        }
        done
    }

    fn tree_for(&mut self, datastore: &str, sub: u64) -> Option<&mut Tree> {
        self.trees
            .get_mut(datastore)
            .filter(|t| t.kept.iter().any(|k| k.sub == sub))
    }

    /// A `change` of the local subscription `sub`.
    pub(crate) fn change(
        &mut self,
        datastore: &str,
        sub: u64,
        path: &str,
        delete: bool,
        payload: Option<&Value>,
    ) {
        let Some(tree) = self.tree_for(datastore, sub) else {
            return;
        };
        let Ok(parts) = parse_path(path) else {
            log::warn!("ypeer: local data: bad path {path}");
            return;
        };
        tree.renew(sub);
        tree.stale.retain(|s| !starts_with(s, &parts));
        if delete {
            return tree.delete(&parts);
        }
        let Some(value) = payload else {
            return;
        };
        if let Err(e) = tree.db.put(&to_string(&parts), node_of(value)) {
            log::warn!("ypeer: local data: merge at {path}: {e}");
            return;
        }
        if !tree.holds(&parts) {
            match Path::parse(&to_string(&parts)) {
                Ok(at) => tree.prune(&at),
                Err(e) => log::warn!("ypeer: local data: prune {path}: {e}"),
            }
        }
    }

    /// The data of the local subscription `sub` before and after `changes`, each as YAML:
    /// one tree from the root with the data of the paths of `sub` only. With `back`, the
    /// list takes a change back, and the data of now is the tree after it
    /// (docs/transaction-design.md).
    pub(crate) fn trees(
        &self,
        datastore: &str,
        sub: u64,
        changes: &[Difference],
        back: bool,
        modules: bool,
    ) -> Result<(Option<String>, Option<String>)> {
        let none = || invalid(format!("the registration {sub} keeps no data"));
        let tree = self.trees.get(datastore).ok_or_else(none)?;
        let mine = |k: &&Kept| k.sub == sub && k.synced;
        let kept = tree.kept.iter().find(mine).ok_or_else(none)?;
        let mut copy = Tree {
            db: Ydb::new(datastore),
            kept: vec![Kept {
                sub,
                patterns: kept.patterns.clone(),
                again: false,
                synced: true,
                subset: None,
                told: false,
                parts: Vec::new(),
                copy: true,
            }],
            stale: BTreeSet::new(),
        };
        if !tree.db.root().is_empty() {
            copy.db.put("/", tree.db.root().clone())?;
        }
        // the tree has the data of the other local subscriptions too
        copy.prune(&Path::root());
        // a node above the paths is there only for the data below it
        copy.trim(&Path::root(), modules);
        let yaml = |t: &Tree| {
            let root = Some(t.db.root()).filter(|n| !n.is_empty());
            let value = root.map(|n| value_of_json(&n.to_json()));
            // with a schema, a name at the root has its module: give the names of a `get`
            let value = value.map(|v| if modules { bare_names(&v) } else { v });
            value.map(|v| wire::emit(&v))
        };
        let now = yaml(&copy);
        // the list that makes the other tree from the data of now
        let list: Vec<Difference> = match back {
            false => changes.to_vec(),
            true => changes.iter().rev().map(Difference::back).collect(),
        };
        for d in &list {
            let parts = parse_path(&d.path).map_err(invalid)?;
            match &d.new {
                None => copy.delete(&parts),
                Some(v) => {
                    // only a name of a datastore with a schema has the name of its module
                    let node = if modules {
                        node_of(&bare_names(v))
                    } else {
                        node_of(v)
                    };
                    let text = to_string(&parts);
                    let at = Path::parse(&text)?;
                    let mut there = at.segments().iter();
                    let there = there.try_fold(copy.db.root_mut(), |n, seg| n.child_mut(seg));
                    match there {
                        // the new value is the whole node, and `put` merges
                        Some(old) if node.is_branch() => *old = node,
                        _ => {
                            copy.db.put(&text, node)?;
                        }
                    }
                }
            }
        }
        copy.trim(&Path::root(), modules);
        let other = yaml(&copy);
        Ok(match back {
            false => (now, other),
            true => (other, now),
        })
    }

    /// A `stale` message of the local subscription `sub`.
    pub(crate) fn stale(&mut self, datastore: &str, sub: u64, path: &str) {
        if let (Some(tree), Ok(parts)) = (self.tree_for(datastore, sub), parse_path(path)) {
            tree.stale.insert(parts);
        }
    }

    /// The local data at `path`. With `lost`, the connection is gone and all is stale.
    pub(crate) fn read(&mut self, datastore: &str, path: &str, lost: bool) -> Result<Found> {
        let parts = parse_path(path).map_err(invalid)?;
        let tree = self
            .trees
            .get_mut(datastore)
            .filter(|t| t.touches(&parts))
            .ok_or_else(|| {
                invalid(format!(
                    "no local subscription of `{datastore}` has `{path}`"
                ))
            })?;
        let json = match parts.as_slice() {
            [] => Some(tree.db.root())
                .filter(|n| !n.is_empty())
                .map(Node::to_json),
            _ => tree.db.to_json(&to_string(&parts)),
        };
        // after a loss, all the data of each subscription is stale
        let marks: Vec<Vec<String>> = if lost {
            let tops = tree.kept.iter().flat_map(|k| &k.patterns);
            let tops = tops.map(|p| literal_prefix(p));
            tops.collect::<BTreeSet<_>>().into_iter().collect()
        } else {
            tree.stale.iter().cloned().collect()
        };
        Ok(Found {
            yaml: json.map(|j| wire::emit(&value_of_json(&j))),
            stale: marks
                .iter()
                .filter(|m| touch(m, &parts))
                .map(|m| to_string(m))
                .collect(),
        })
    }
}
