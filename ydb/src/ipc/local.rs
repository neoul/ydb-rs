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

impl Tree {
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

    /// The content of now of `sub` is complete.
    pub(crate) fn synced(&mut self, sub: u64) {
        for tree in self.trees.values_mut() {
            tree.renew(sub);
        }
    }

    /// The data at `path` with the tags of its lists, if a local subscription has the
    /// path and all that is below it. The inner `None` means that no data is there.
    pub(crate) fn held(&self, datastore: &str, path: &str) -> Option<Option<Value>> {
        let parts = parse_path(path).ok()?;
        let tree = self.trees.get(datastore).filter(|t| t.holds(&parts))?;
        let node = match parts.as_slice() {
            [] => Some(tree.db.root()).filter(|n| !n.is_empty()),
            _ => tree
                .db
                .root()
                .at_path(&Path::parse(&to_string(&parts)).ok()?),
        };
        Some(node.map(|n| with_tags(n, &value_of_json(&n.to_json()))))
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
