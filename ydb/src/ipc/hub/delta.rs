//! The change set: the entries that make one content from another, each with the old and
//! the new value (docs/transaction-design.md).

use super::path;
use crate::ipc::wire::Value;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};

/// What happens to the node of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeltaOp {
    Created,
    Modified,
    Deleted,
}

/// One entry of a change set: a leaf, an entry of a leaf-list, an entry of a list or a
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
fn keyed<'v>(keys: &[String], value: &'v Value) -> Option<Members<'v>> {
    let Value::List(entries) = value else {
        return None;
    };
    entries
        .iter()
        .map(|e| {
            let kv = keys
                .iter()
                .map(|k| Some((k.clone(), e.get(k)?.as_str()?.to_owned())))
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

/// `value` without the tag of a list.
fn plain(value: &Value) -> &Value {
    match value {
        Value::Tagged(_, inner) => plain(inner),
        other => other,
    }
}

/// The value at `at` in `root`, which is the content of a datastore.
pub(crate) fn value_at<'v>(root: &'v Value, at: &Path) -> Option<&'v Value> {
    // a name of a path can have its module, and a name of the content can have it too
    let bare = |name: &str| name.rsplit_once(':').map_or(name, |(_, n)| n).to_owned();
    let mut value = plain(root);
    for seg in at.segments() {
        let next = match (seg, value) {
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
        value = plain(next);
    }
    Some(value)
}

/// The parts of the node at `at`, if the change set has an entry for each part and not
/// for the node: the children of a container without presence, the entries of a list of
/// the system, and the values of a leaf-list of the system.
fn parts<'v>(schema: &SchemaSet, at: &Path, value: &'v Value) -> Option<Members<'v>> {
    match schema.find(at)? {
        Found::Root => match value {
            Value::Map(m) => Some(members(m)),
            _ => None,
        },
        Found::Node(n) => match (&n.kind, value) {
            (
                SKind::Container {
                    presence: false, ..
                },
                Value::Map(m),
            ) => Some(members(m)),
            (
                SKind::List {
                    keys,
                    user_ordered: false,
                    ..
                },
                _,
            ) => keyed(keys, value),
            (
                SKind::LeafList {
                    user_ordered: false,
                    ..
                },
                _,
            ) => values(value),
            _ => None,
        },
        _ => None,
    }
}

/// The children of a node that is there before and after, if the change set looks into it.
fn inside<'v>(schema: &SchemaSet, at: &Path, value: &'v Value) -> Option<Members<'v>> {
    match value {
        Value::Map(m) => Some(members(m)),
        _ => parts(schema, at, value),
    }
}

struct Walk<'s> {
    schema: &'s SchemaSet,
    deleted: Vec<(usize, Delta)>,
    written: Vec<Delta>,
}

impl Walk<'_> {
    fn hub_path(at: &Path) -> Vec<String> {
        path::parse_path(&at.to_slash()).unwrap_or_default()
    }

    /// A node that is only before (`old`) or only after (`new`).
    fn alone(&mut self, at: &Path, value: &Value, created: bool) {
        if let Some(below) = parts(self.schema, at, value) {
            for (seg, v) in below {
                self.alone(&at.join(seg), plain(v), created);
            }
            return;
        }
        let path = Self::hub_path(at);
        if created {
            self.written.push(Delta {
                op: DeltaOp::Created,
                path,
                old: None,
                new: Some(value.clone()),
            });
        } else {
            let depth = path.len();
            let delta = Delta {
                op: DeltaOp::Deleted,
                path,
                old: Some(value.clone()),
                new: None,
            };
            self.deleted.push((depth, delta));
        }
    }

    fn both(&mut self, at: &Path, old: &Value, new: &Value) {
        if old == new {
            return;
        }
        let below = inside(self.schema, at, old).zip(inside(self.schema, at, new));
        let Some((was, now)) = below else {
            self.written.push(Delta {
                op: DeltaOp::Modified,
                path: Self::hub_path(at),
                old: Some(old.clone()),
                new: Some(new.clone()),
            });
            return;
        };
        for (seg, v) in &was {
            if !now.iter().any(|(s, _)| s == seg) {
                self.alone(&at.join(seg.clone()), plain(v), false);
            }
        }
        for (seg, v) in now {
            let at = at.join(seg.clone());
            match was.iter().find(|(s, _)| *s == seg) {
                Some((_, before)) => self.both(&at, plain(before), plain(v)),
                None => self.alone(&at, plain(v), true),
            }
        }
    }
}

/// The entries that make `new` from `old`. Both are the content at `at`, and `None` is no
/// content. The entries that delete come first, a lower node before an upper node. Then
/// the other entries follow in the order of the content, an upper node before a lower node.
pub(crate) fn deltas(
    schema: &SchemaSet,
    at: &Path,
    old: Option<&Value>,
    new: Option<&Value>,
) -> Vec<Delta> {
    let mut walk = Walk {
        schema,
        deleted: Vec::new(),
        written: Vec::new(),
    };
    match (old.map(plain), new.map(plain)) {
        (None, None) => {}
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
