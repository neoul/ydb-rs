//! The local data of a peer (docs/local-data-design.md): the current values under the
//! local subscriptions, in one tree for each datastore.
//!
//! The trees have no schema. The payloads of the hub have the tags of the lists, so a
//! tree merges them as the tree of the hub does.

use std::collections::{BTreeSet, HashMap};

use super::hub::path::{
    literal_prefix, parse_path, parse_pattern, relevant, same, starts_with, to_string, Seg as Part,
};
use super::hub::store::{node_of, value_of_json, with_tags};
use super::message::Code;
use super::op::{Change, EditKind};
use super::wire::{self, Value};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::{yang, Ydb};

/// A local subscription: its number and its pattern.
struct Kept {
    sub: u64,
    pattern: Vec<Part>,
    /// The hub sends the content of now again. The first message of it removes the data
    /// that the subscription has from before.
    again: bool,
    /// The content of now came one time or more. Before that, the peer does not know the
    /// data of the hub, so it does not hold the data.
    synced: bool,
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

/// True if a node of one pattern can be a node of the other, or be above or below one.
/// Then the hub sends a change of that data for each of the two subscriptions.
fn clash(a: &[Part], b: &[Part]) -> bool {
    match (a.first(), b.first()) {
        (None, _) | (_, None) => true,
        (Some(Part::Any), _) => clash(&a[1..], b) || clash(a, &b[1..]),
        (_, Some(Part::Any)) => clash(a, &b[1..]) || clash(&a[1..], b),
        (Some(Part::Lit(x)), Some(Part::Lit(y))) => same(x, y) && clash(&a[1..], &b[1..]),
        _ => clash(&a[1..], &b[1..]),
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
    fn write(&mut self, change: &Change) -> std::result::Result<(), (Code, String)> {
        let bad = |message: String| (Code::BadValue, message);
        let parts = parse_path(&change.path).map_err(bad)?;
        let text = to_string(&parts);
        let at = Path::parse(&text).map_err(|e| bad(e.to_string()))?;
        let node = match parts.as_slice() {
            [] => Some(self.db.root()).filter(|n| !n.is_empty()),
            _ => self.db.root().at_path(&at),
        };
        match change.kind {
            EditKind::Create if node.is_some() => {
                return Err((Code::Exists, format!("data exists at `{text}`")))
            }
            EditKind::Delete if node.is_none() => {
                return Err((Code::Missing, format!("data is missing at `{text}`")))
            }
            EditKind::Remove if node.is_none() => return Ok(()),
            _ => {}
        }
        // the lists that the tree knows get their tags
        let value = match (&change.payload, node) {
            (Some(v), Some(n)) => Some(with_tags(n, v)),
            (v, _) => v.clone(),
        };
        if value.as_ref().is_some_and(plain_sequence) {
            return Err(bad(format!(
                "the peer does not know the keys of a sequence at `{text}`: \
                 give it the tag of a list, or write with the key in the path"
            )));
        }
        let delete = matches!(change.kind, EditKind::Delete | EditKind::Remove);
        if delete {
            if let [.., Seg::Keys(keys), Seg::Key(leaf)] = at.segments() {
                if keys.iter().any(|(k, _)| k == leaf) {
                    return Err((
                        Code::Invalid,
                        format!("`{text}` is a key of its list entry"),
                    ));
                }
            }
        }
        if delete || (change.kind == EditKind::Replace && node.is_some()) {
            self.delete(&parts);
        }
        if let (true, Some(v)) = (change.kind.has_payload(), value) {
            self.db
                .put(if parts.is_empty() { "/" } else { &text }, node_of(&v))
                .map_err(|e| bad(e.to_string()))?;
        }
        Ok(())
    }

    /// Remove the data that `sub` has from before the peer subscribed again.
    fn renew(&mut self, sub: u64) {
        let Some(at) = self.kept.iter().position(|k| k.sub == sub && k.again) else {
            return;
        };
        let mut kept = self.kept.remove(at);
        self.prune(&Path::root());
        let marks = std::mem::take(&mut self.stale);
        self.stale = marks
            .into_iter()
            .filter(|m| !relevant(&kept.pattern, m))
            .collect();
        kept.again = false;
        self.kept.insert(at, kept);
    }

    /// True if `path` is in the data of a local subscription.
    fn holds(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| holds(&k.pattern, path))
    }

    /// True if `path` is in the data of a local subscription, or is above such data.
    fn touches(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| relevant(&k.pattern, path))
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
    /// The pattern of a new local subscription. It must not have data that another one
    /// can have: the hub sends each change one time for each subscription.
    pub(crate) fn pattern(&self, datastore: &str, pattern: &str) -> Result<Vec<Part>> {
        let parts = parse_pattern(pattern).map_err(invalid)?;
        let other = self
            .trees
            .get(datastore)
            .and_then(|t| t.kept.iter().find(|k| clash(&k.pattern, &parts)));
        match other {
            Some(_) => Err(invalid(format!(
                "`{pattern}` can have the data of another local subscription"
            ))),
            None => Ok(parts),
        }
    }

    pub(crate) fn add(&mut self, datastore: &str, sub: u64, pattern: Vec<Part>) {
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
            pattern,
            again: false,
            synced: false,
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
            }
        }
    }

    /// The data at `path` with the tags of its lists, if a local subscription has the
    /// path and all that is below it, and got the content of now. The inner `None` means
    /// that no data is there.
    pub(crate) fn held(&self, datastore: &str, path: &str) -> Option<Option<Value>> {
        let parts = parse_path(path).ok()?;
        let tree = self.trees.get(datastore)?;
        let known = |k: &Kept| k.synced && holds(&k.pattern, &parts);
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

    /// Apply the changes of an edit to the local data: all of them, or none. The peer has
    /// no connection, and it holds the data of each path (docs/reconnect-design.md). The
    /// error has the code that the hub gives.
    pub(crate) fn write(
        &mut self,
        datastore: &str,
        changes: &[Change],
    ) -> std::result::Result<(), (Code, String)> {
        let bad = |message: String| (Code::BadValue, message);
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

    fn tree_of(&mut self, datastore: &str, sub: u64) -> Option<&mut Tree> {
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
        let Some(tree) = self.tree_of(datastore, sub) else {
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

    /// A `stale` message of the local subscription `sub`.
    pub(crate) fn stale(&mut self, datastore: &str, sub: u64, path: &str) {
        if let (Some(tree), Ok(parts)) = (self.tree_of(datastore, sub), parse_path(path)) {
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
            let tops = tree.kept.iter().map(|k| literal_prefix(&k.pattern));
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
