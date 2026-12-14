//! The local data of a peer (docs/local-data-design.md): the current values under the
//! kept subscriptions, in one tree for each datastore.
//!
//! The trees have no schema. The payloads of the hub have the tags of the lists, so a
//! tree merges them as the tree of the hub does.

use std::collections::{BTreeSet, HashMap};

use super::hub::path::{parse_path, parse_pattern, starts_with, to_string, Seg as Part};
use super::hub::store::{node_of, value_of_json};
use super::wire::{self, Value};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::{yang, Ydb};

/// A kept subscription: its number and the top of its data.
struct Kept {
    sub: u64,
    root: Vec<String>,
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

impl Tree {
    /// True if `path` is in the data of a kept subscription.
    fn holds(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| starts_with(path, &k.root))
    }

    /// True if `path` is above the data of a kept subscription.
    fn leads(&self, path: &[String]) -> bool {
        self.kept.iter().any(|k| starts_with(&k.root, path))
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

    /// Remove what no kept subscription holds, at and below `at`. The keys of a list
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
            if self.leads(&parts) && child.is_branch() {
                self.unheld(child, &path, &entry_keys, gone);
            } else {
                gone.push(text);
            }
        }
    }
}

impl Local {
    /// The top of the data of a new kept subscription to `pattern`. The pattern is a
    /// path, or a path and `/**`. It must not touch the data of another one.
    pub(crate) fn top(&self, datastore: &str, pattern: &str) -> Result<Vec<String>> {
        let mut parts = parse_pattern(pattern).map_err(invalid)?;
        if parts.last() == Some(&Part::Any) {
            parts.pop();
        }
        let root = parts
            .into_iter()
            .map(|p| match p {
                Part::Lit(l) => Ok(l),
                _ => Err(invalid(format!(
                    "`{pattern}`: a kept subscription has a wildcard only as `/**` at its end"
                ))),
            })
            .collect::<Result<Vec<String>>>()?;
        let other = self
            .trees
            .get(datastore)
            .and_then(|t| t.kept.iter().find(|k| touch(&k.root, &root)));
        match other {
            Some(k) => Err(invalid(format!(
                "`{pattern}` touches the kept subscription to `{}`",
                to_string(&k.root)
            ))),
            None => Ok(root),
        }
    }

    pub(crate) fn add(&mut self, datastore: &str, sub: u64, root: Vec<String>) {
        let tree = self
            .trees
            .entry(datastore.to_owned())
            .or_insert_with(|| Tree {
                db: Ydb::new(datastore),
                kept: Vec::new(),
                stale: BTreeSet::new(),
            });
        tree.kept.push(Kept { sub, root });
    }

    /// End the kept subscription `sub`, if there is one, and remove its data.
    pub(crate) fn remove(&mut self, sub: u64) {
        for tree in self.trees.values_mut() {
            if let Some(at) = tree.kept.iter().position(|k| k.sub == sub) {
                let root = tree.kept.remove(at).root;
                tree.delete(&root);
                tree.stale.retain(|s| !starts_with(s, &root));
            }
        }
        self.trees.retain(|_, t| !t.kept.is_empty());
    }

    fn tree_of(&mut self, datastore: &str, sub: u64) -> Option<&mut Tree> {
        self.trees
            .get_mut(datastore)
            .filter(|t| t.kept.iter().any(|k| k.sub == sub))
    }

    /// A `change` of the kept subscription `sub`.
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

    /// A `stale` message of the kept subscription `sub`.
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
            .filter(|t| t.kept.iter().any(|k| touch(&k.root, &parts)))
            .ok_or_else(|| {
                invalid(format!(
                    "no kept subscription of `{datastore}` has `{path}`"
                ))
            })?;
        let json = match parts.as_slice() {
            [] => Some(tree.db.root())
                .filter(|n| !n.is_empty())
                .map(Node::to_json),
            _ => tree.db.to_json(&to_string(&parts)),
        };
        let marks: Vec<&Vec<String>> = if lost {
            tree.kept.iter().map(|k| &k.root).collect()
        } else {
            tree.stale.iter().collect()
        };
        Ok(Found {
            yaml: json.map(|j| wire::emit(&value_of_json(&j))),
            stale: marks
                .into_iter()
                .filter(|m| touch(m, &parts))
                .map(|m| to_string(m))
                .collect(),
        })
    }
}
