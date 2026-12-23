//! The list of differences: the entries that make one content from another, each with the
//! old and the new value (docs/transaction-design.md).
//!
//! The two contents have the `!ydb!` tags of their lists, leaf-lists and presence
//! containers. The tags tell what an entry is, so no schema is needed here.

use crate::ipc::hub::path;
use crate::ipc::wire::Value;
use crate::path::{Path, Seg};

/// The tag of the mapping of a container with presence.
pub(crate) const PRESENCE_TAG: &str = "!ydb!presence";

/// What happens to the node of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeltaOp {
    Created,
    Modified,
    Deleted,
}

/// One entry of the list: a leaf, an entry of a leaf-list, an entry of a list or a
/// presence container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Delta {
    pub op: DeltaOp,
    /// The path of the node.
    pub path: Vec<String>,
    /// The value before. `None` for [`DeltaOp::Created`].
    pub old: Option<Value>,
    /// The value after. `None` for [`DeltaOp::Deleted`].
    pub new: Option<Value>,
}

/// The nodes below a node, each with its step in a path.
type Members<'v> = Vec<(Seg, &'v Value)>;

fn members(m: &[(String, Value)]) -> Members<'_> {
    m.iter().map(|(k, v)| (Seg::Key(k.clone()), v)).collect()
}

/// The entries of a list, each with its keys. `None` if an entry has no value for a key.
fn keyed<'v>(keys: &[&str], value: &'v Value) -> Option<Members<'v>> {
    let Value::List(entries) = value else {
        return None;
    };
    entries
        .iter()
        .map(|e| {
            let kv = keys
                .iter()
                .map(|k| Some(((*k).to_owned(), plain(e).get(k)?.as_str()?.to_owned())))
                .collect::<Option<Vec<_>>>()?;
            (!kv.is_empty()).then_some((Seg::Keys(kv), e))
        })
        .collect()
}

/// The values of a leaf-list, each with its step `[.=value]`.
fn values(value: &Value) -> Option<Members<'_>> {
    let Value::List(entries) = value else {
        return None;
    };
    let step = |e: &Value| Some(Seg::Keys(vec![(".".to_owned(), e.as_str()?.to_owned())]));
    entries.iter().map(|e| Some((step(e)?, e))).collect()
}

/// `value` without its own tag.
fn plain(value: &Value) -> &Value {
    match value {
        Value::Tagged(_, inner) => plain(inner),
        other => other,
    }
}

/// The value at `at` in `root`, with its tag. `root` is the content of a datastore.
pub(crate) fn value_at<'v>(root: &'v Value, at: &Path) -> Option<&'v Value> {
    // a name of a path can have its module, and a name of the content can have it too
    let bare = |name: &str| name.rsplit_once(':').map_or(name, |(_, n)| n).to_owned();
    let mut value = root;
    for seg in at.segments() {
        value = match (seg, plain(value)) {
            (Seg::Key(k), Value::Map(m)) => {
                let exact = m.iter().find(|(name, _)| name == k);
                let found = exact.or_else(|| m.iter().find(|(name, _)| bare(name) == bare(k)));
                &found?.1
            }
            (Seg::Keys(keys), Value::List(entries)) => entries.iter().find(|e| {
                let e = plain(e);
                keys.iter().all(|(k, want)| match k.as_str() {
                    "." => e.as_str() == Some(want),
                    _ => e.get(k).and_then(Value::as_str) == Some(want),
                })
            })?,
            (Seg::Index(i), Value::List(entries)) => entries.get(*i)?,
            _ => return None,
        };
    }
    Some(value)
}

/// Remove the value at `at` from `root`. `root` is the content of a datastore.
pub(crate) fn remove_at(root: &mut Value, at: &Path) {
    fn inner(value: &mut Value) -> &mut Value {
        match value {
            Value::Tagged(_, v) => inner(v),
            other => other,
        }
    }
    let bare = |name: &str| name.rsplit_once(':').map_or(name, |(_, n)| n).to_owned();
    let Some((last, above)) = at.segments().split_last() else {
        return;
    };
    let mut value = root;
    for seg in above.iter().chain([last]) {
        let here = std::ptr::eq(seg, last);
        let found = match (seg, inner(value)) {
            (Seg::Key(k), Value::Map(m)) => {
                let exact = m.iter().position(|(name, _)| name == k);
                let i = exact.or_else(|| m.iter().position(|(name, _)| bare(name) == bare(k)));
                match (i, here) {
                    (Some(i), true) => {
                        m.remove(i);
                        return;
                    }
                    (Some(i), false) => &mut m[i].1,
                    (None, _) => return,
                }
            }
            (Seg::Keys(keys), Value::List(entries)) => {
                let i = entries.iter().position(|e| {
                    let e = plain(e);
                    keys.iter().all(|(k, want)| match k.as_str() {
                        "." => e.as_str() == Some(want),
                        _ => e.get(k).and_then(Value::as_str) == Some(want),
                    })
                });
                match (i, here) {
                    (Some(i), true) => {
                        entries.remove(i);
                        return;
                    }
                    (Some(i), false) => &mut entries[i],
                    (None, _) => return,
                }
            }
            (Seg::Index(i), Value::List(entries)) if *i < entries.len() => match here {
                true => {
                    entries.remove(*i);
                    return;
                }
                false => &mut entries[*i],
            },
            _ => return,
        };
        value = found;
    }
}

/// The parts of `value`, if the list has an entry for each part and not for the value: the
/// members of a mapping without a tag, the entries of a list of the system, and the values
/// of a leaf-list of the system.
fn parts(value: &Value) -> Option<Members<'_>> {
    match value {
        Value::Map(m) => Some(members(m)),
        Value::Tagged(tag, inner) => {
            let name = tag.strip_prefix("!ydb!").unwrap_or(tag);
            match name.split_once(':') {
                Some(("list", keys)) => keyed(&keys.split(';').collect::<Vec<_>>(), inner),
                None if name == "leaf-list" => values(inner),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The parts of a value that is there before and after, if the list looks into it.
fn inside(value: &Value) -> Option<Members<'_>> {
    match value {
        Value::Tagged(tag, inner) if tag == PRESENCE_TAG => inside(inner),
        other => parts(other),
    }
}

#[derive(Default)]
struct Walk {
    deleted: Vec<(usize, Delta)>,
    written: Vec<Delta>,
}

impl Walk {
    fn hub_path(at: &Path) -> Vec<String> {
        path::parse_path(&at.to_slash()).unwrap_or_default()
    }

    /// A node that is only before (`old`) or only after (`new`).
    fn alone(&mut self, at: &Path, value: &Value, created: bool) {
        if let Some(below) = parts(value) {
            // an entry of a list and a value of a leaf-list are one entry each
            let whole = matches!(value, Value::Tagged(..));
            for (seg, v) in below {
                match whole {
                    true => self.one(&at.join(seg), v, created),
                    false => self.alone(&at.join(seg), v, created),
                }
            }
            return;
        }
        self.one(at, value, created);
    }

    /// One entry for a node that is only before or only after.
    fn one(&mut self, at: &Path, value: &Value, created: bool) {
        let path = Self::hub_path(at);
        let value = plain(value).clone();
        if created {
            self.written.push(Delta {
                op: DeltaOp::Created,
                path,
                old: None,
                new: Some(value),
            });
        } else {
            let depth = path.len();
            let delta = Delta {
                op: DeltaOp::Deleted,
                path,
                old: Some(value),
                new: None,
            };
            self.deleted.push((depth, delta));
        }
    }

    fn both(&mut self, at: &Path, old: &Value, new: &Value) {
        if old == new {
            return;
        }
        let Some((was, now)) = inside(old).zip(inside(new)) else {
            self.written.push(Delta {
                op: DeltaOp::Modified,
                path: Self::hub_path(at),
                old: Some(plain(old).clone()),
                new: Some(plain(new).clone()),
            });
            return;
        };
        // an entry of a list and a value of a leaf-list are one entry each
        let whole = !matches!(plain(new), Value::Map(_));
        let lone = |walk: &mut Walk, at: &Path, v: &Value, created: bool| match whole {
            true => walk.one(at, v, created),
            false => walk.alone(at, v, created),
        };
        for (seg, v) in &was {
            if !now.iter().any(|(s, _)| s == seg) {
                lone(self, &at.join(seg.clone()), v, false);
            }
        }
        for (seg, v) in now {
            let at = at.join(seg.clone());
            match was.iter().find(|(s, _)| *s == seg) {
                Some((_, before)) => self.both(&at, before, v),
                None => lone(self, &at, v, true),
            }
        }
    }
}

/// The entries that make `new` from `old`. Both are the content at `at` with its tags, and
/// `None` is no content. The entries that delete come first, a lower node before an upper
/// node. Then the other entries follow in the order of the content, an upper node before a
/// lower node.
pub(crate) fn deltas(at: &Path, old: Option<&Value>, new: Option<&Value>) -> Vec<Delta> {
    let mut walk = Walk::default();
    // the path of an entry of a list: that entry is one entry of the differences
    let entry = matches!(at.segments().last(), Some(Seg::Keys(_)));
    match (old, new) {
        (None, None) => {}
        (Some(v), None) | (None, Some(v)) if entry => walk.one(at, v, old.is_none()),
        (Some(old), None) => walk.alone(at, old, false),
        (None, Some(new)) => walk.alone(at, new, true),
        (Some(old), Some(new)) => walk.both(at, old, new),
    }
    // a stable sort keeps the order of the content among the nodes of one depth
    walk.deleted
        .sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
    let mut all: Vec<Delta> = walk.deleted.into_iter().map(|(_, d)| d).collect();
    all.append(&mut walk.written);
    all
}
