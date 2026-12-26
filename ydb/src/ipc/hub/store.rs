//! The state of one datastore of the hub.
//!
//! [`Backend`] is what the hub needs from a datastore: write, delete and read data, and mark
//! paths stale. [`TreeStore`] is the schemaless backend for both write permissions: a `Ydb`
//! tree, plus the paths that are marked stale (only an `owner` datastore has such paths). A
//! backend with a schema (docs/crates-design.md, step 2) will use the same trait.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::config::{config_at, has_state, merge_places, place, position_in, state_in, value_of};
use super::operation::{self, Part};
use super::owner_regs::Zone;
use super::path::{is_key, is_name, levels_of, parse_path, starts_with, to_string};
use super::times::{self, Stamp};
use super::undo::{stamp_places, Undo};
use crate::error::{ErrorDetail, Layer};
use crate::ipc::message::Fault;
use crate::ipc::op::{EditKind, Nodes};
use crate::ipc::wire::Value;
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};
use crate::yangdb::settle;
use crate::Ydb;

/// A change that an edit made, for the subscribers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Done {
    pub path: Vec<String>,
    pub delete: bool,
    pub payload: Option<Value>,
    /// The change goes through a position in a list: the list as it is after the change.
    pub list: Option<List>,
}

/// A list without names for its entries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct List {
    /// How many steps of the path of the change it has.
    pub len: usize,
    pub value: Option<Value>,
}

/// What [`Backend::trial`] gives: the datastore as it is after the entries.
pub(crate) struct Trial {
    /// The tree after the entries.
    pub tree: Node,
    /// The paths that the entries touched: the path of each entry that changed the tree,
    /// and the path of each node that a delete of RFC 7950 §8.2 removed.
    pub touched: Vec<Vec<String>>,
    /// What the entries changed, as an edit gives it.
    done: Vec<Done>,
    /// The marks of the store after the entries.
    stale: BTreeSet<Vec<String>>,
    /// The number of writes of the store that this tree is good for.
    writes: u64,
}

/// Why an edit was not applied.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditError {
    /// `create` found data at the path.
    Exists(String),
    /// `delete` found no data at the path.
    Missing(String),
    /// The tree does not accept the path or the value.
    Bad(String, Option<Box<ErrorDetail>>),
    /// The schema of the datastore does not permit the result.
    Invalid(String, Option<Box<ErrorDetail>>),
    /// The entry changes the data of another owner at this path.
    NotOwner(String),
}

/// How an edit handles the data of other owners below its paths
/// (docs/write-ownership-design.md).
pub(crate) struct Guard<'a> {
    /// The owner of a path and of all below it, for the peer of the edit.
    pub zone: &'a dyn Fn(&[String]) -> Zone,
    /// Drop a change of the data of another owner. Without it, such a change is an error.
    pub ignore: bool,
}

/// The parts of the tree below a path, by their owner.
#[derive(Default)]
struct Parts {
    own: Vec<Vec<String>>,
    foreign: Vec<(Vec<String>, Node)>,
}

/// One entry of an edit: what to do, where, and the value.
pub(crate) type Entry = (EditKind, Vec<String>, Option<Value>);

impl EditError {
    /// The reason for people, without the path.
    pub(super) fn message(&self) -> String {
        match self {
            EditError::Exists(_) => "data exists".into(),
            EditError::Missing(_) => "data is missing".into(),
            EditError::NotOwner(_) => "the edit changes the data of another owner".into(),
            EditError::Bad(m, _) | EditError::Invalid(m, _) => m.clone(),
        }
    }

    /// The path and the reason, for the log of the hub.
    pub(super) fn text(&self) -> String {
        let path = match self {
            EditError::Exists(p) | EditError::Missing(p) | EditError::NotOwner(p) => {
                Some(p.clone())
            }
            EditError::Bad(_, d) | EditError::Invalid(_, d) => {
                d.as_ref().and_then(|d| d.error_path.clone())
            }
        };
        match path {
            Some(p) => format!("{p}: {}", self.message()),
            None => self.message(),
        }
    }
}

/// The error of the tree: a refusal of the schema keeps its detail.
fn refusal(e: crate::Error) -> EditError {
    match &e {
        crate::Error::Constraint(i) => {
            EditError::Invalid(e.message(), Some(Box::new(ErrorDetail::from(&**i))))
        }
        _ => EditError::Bad(e.message(), Some(Box::new(ErrorDetail::from(&e)))),
    }
}

/// Apply one entry to `db` as a datastore of the hub does: one with `schema`, or one
/// without a schema. `db` has no schema of its own. A peer uses this for a write without
/// a connection, so the hub and the peer refuse the same writes with the same answer
/// (docs/peer-schema-design.md).
pub(crate) fn edit_as_the_hub(
    db: &mut Ydb,
    schema: Option<Arc<SchemaSet>>,
    entry: Entry,
) -> Result<(), EditError> {
    let mut store = match &schema {
        Some(schema) => TreeStore::checked("", schema.clone(), false),
        None => TreeStore::new(""),
    };
    std::mem::swap(&mut store.db, db);
    if let Some(schema) = schema {
        store.db.share_schema(schema);
    }
    let done = store.edit(&[entry]).map(drop);
    store.db.drop_schema();
    std::mem::swap(&mut store.db, db);
    done
}

/// The operations of the hub on the data of one datastore. A path is a list of segments;
/// the empty list is the root.
pub(crate) trait Backend: Send {
    /// Merge `value` at `path`. A write at or above a stale path makes it current.
    fn put(&mut self, path: &[String], value: &Value) -> Result<(), EditError>;
    /// Delete the node at `path` (the whole tree for the root). A missing node is no error.
    fn delete(&mut self, path: &[String]) -> Result<(), EditError>;
    /// The content at `path`, if there is any.
    fn get(&mut self, path: &[String]) -> Option<Value>;
    /// The nodes of the kind `nodes` at `path`, if there are any.
    fn get_nodes(&mut self, path: &[String], nodes: Nodes) -> Option<Value> {
        let _ = nodes;
        self.get(path)
    }
    /// As `get_nodes`, with the times of the nodes.
    fn node_at(&self, place: &Path, nodes: Nodes) -> Option<Node>;
    /// Apply all the entries in their order, or none of them.
    fn edit(&mut self, entries: &[Entry]) -> Result<Vec<Done>, EditError> {
        self.edit_owned(entries, None, false)
    }
    /// As `edit`. With a guard, an entry changes only the data of its owner. With
    /// `before`, each entry is judged against the tree before the edit
    /// (docs/ipc-design.md).
    fn edit_owned(
        &mut self,
        entries: &[Entry],
        guard: Option<&Guard>,
        before: bool,
    ) -> Result<Vec<Done>, EditError>;
    /// The content after `entries`. The datastore does not change: the entries are taken
    /// back (docs/transaction-design.md).
    fn trial(&mut self, entries: &[Entry], before: bool) -> Result<Trial, EditError>;
    /// Make the tree of `trial` the tree of the datastore. `entries` are those of the trial.
    /// The result is that of an edit with these entries, without a second check of the
    /// tree. `None`: the datastore changed after the trial, and nothing is done
    /// (docs/transaction-design.md).
    fn adopt(&mut self, trial: Trial, entries: &[Entry]) -> Option<Result<Vec<Done>, EditError>>;
    /// A store without data and with the schema of this one. It checks the names, the
    /// types and the keys of each written value (docs/owner-load-design.md).
    fn empty(&self) -> Box<dyn Backend>;
    /// With `on`, an edit does not check the whole tree, and it deletes no node for a
    /// `when` or a `choice`. For the data of a load (docs/owner-load-design.md).
    fn syntax_only(&mut self, on: bool);
    /// The tree of the datastore.
    fn tree(&self) -> &Node;
    /// Mark `path` and everything below it as stale.
    fn mark_stale(&mut self, path: &[String]);
    /// All the content, each text as it is.
    fn content(&self) -> Value;
    fn schema(&self) -> Option<&SchemaSet>;
    /// The schema, for a holder that outlives a borrow of the store.
    fn schema_shared(&self) -> Option<std::sync::Arc<SchemaSet>>;
    /// Check all the content against the schema.
    fn validate(&self) -> Result<(), EditError>;
    /// Delete the node at `path`, the data of a lost owner, and put `kept` back: the data
    /// of the other owners below it. The result has the entries of `kept` that are there
    /// again, or `None` if nothing changed.
    fn remove_lost(
        &mut self,
        path: &[String],
        kept: Vec<(Vec<String>, Value)>,
    ) -> Option<Vec<(Vec<String>, Value)>>;
    /// The time that the last change gave to the nodes that it changed.
    fn stamped(&self) -> u64;
    /// Counts the changes of the configuration.
    fn version(&self) -> u64;
    /// Check the payload of a `call` or an `event` against the schema, if there is one.
    fn check_message(
        &self,
        path: &[String],
        part: Part,
        payload: Option<&Value>,
    ) -> Result<Option<Value>, Fault>;
    fn stale_marks(&self, path: &[String]) -> Vec<Vec<String>>;
    /// `value`, which is at `path`, with the tags of the lists of the tree.
    fn tagged(&self, path: &[String], value: &Value) -> Value;
    /// Is `path` at or below a stale mark?
    #[cfg(test)]
    fn is_stale(&self, path: &[String]) -> bool;
}

/// The way back from an edit.
struct Back {
    /// The whole tree of before, or a note for each place that the edit can change.
    tree: Result<Node, Vec<Undo>>,
    stale: BTreeSet<Vec<String>>,
    version: u64,
}

/// The backend of a schemaless datastore.
pub(crate) struct TreeStore {
    db: Ydb,
    stale: BTreeSet<Vec<String>>,
    checks: Checks,
    /// The checks of the store while [`Backend::syntax_only`] is on.
    full: Option<Checks>,
    /// Hold only the `config true` nodes (`content=config`).
    no_state: bool,
    /// The full check does not cover the state: the default of a datastore
    /// (docs/write-rule-design.md, RFC 8342 §5.3).
    state_unchecked: bool,
    /// Add the default values to the messages of `call` and `event`
    /// (`message_defaults=add`).
    add_defaults: bool,
    stamped: u64,
    version: u64,
    /// Counts the writes of the tree and of the marks. A tree of [`Backend::trial`] is
    /// good only for the number that it has (docs/transaction-design.md).
    writes: u64,
}

/// What a datastore checks beyond the form of the tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Checks {
    /// No schema.
    None,
    /// Names, types and keys of each written value (`validate=syntax`).
    Syntax,
    /// Also every constraint of the whole tree after an edit (`validate=full`).
    Full {
        /// A change can delete other data (RFC 7950 §8.2).
        settles: bool,
    },
}

/// `v` with the tag of each list and leaf-list of `node`, the node that holds it. A
/// peer needs the tags to merge the value as this tree does (docs/local-data-design.md).
pub(crate) fn with_tags(node: &Node, v: &Value) -> Value {
    let inner = match v {
        // One value of a leaf-list is one more value of it, not a leaf.
        Value::Scalar(text)
            if !text.is_empty()
                && matches!(node.schema(), Some(crate::yang::Schema::LeafList { .. })) =>
        {
            Value::List(vec![v.clone()])
        }
        Value::Scalar(_) => return v.clone(),
        Value::Tagged(_, v) => return with_tags(node, v),
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, c)| {
                    let c = node.get(k).map_or_else(|| c.clone(), |n| with_tags(n, c));
                    (k.clone(), c)
                })
                .collect(),
        ),
        Value::List(l) => match crate::yang::list_keys(node) {
            Some((_, keys, _)) => Value::List(
                l.iter()
                    .map(|e| {
                        let kv = keys
                            .iter()
                            .map(|k| Some((k.clone(), e.get(k)?.as_str()?.to_owned())))
                            .collect::<Option<Vec<_>>>();
                        kv.and_then(|kv| node.child(&Seg::Keys(kv)))
                            .map_or_else(|| e.clone(), |n| with_tags(n, e))
                    })
                    .collect(),
            ),
            // the entries of a plain sequence have positions
            None if node.schema().is_none() && node.len() == l.len() => {
                let entries = node.children().map(|(_, n)| n);
                Value::List(entries.zip(l).map(|(n, e)| with_tags(n, e)).collect())
            }
            None => v.clone(),
        },
    };
    match node.schema() {
        Some(crate::yang::Schema::List { .. } | crate::yang::Schema::LeafList { .. }) => {
            Value::Tagged(node.tag().unwrap_or_default().to_owned(), Box::new(inner))
        }
        _ => inner,
    }
}

/// A wire value as a node (scalars are text).
pub(crate) fn node_of(v: &Value) -> Node {
    match v {
        Value::Scalar(s) => Node::scalar(s.clone()),
        Value::List(l) => {
            let mut n = Node::seq();
            for i in l {
                n.push(node_of(i));
            }
            n
        }
        Value::Map(m) => {
            let mut n = Node::map();
            for (k, i) in m {
                n.insert(k.clone(), node_of(i));
            }
            n
        }
        Value::Tagged(tag, v) => node_of(v).with_tag(tag.clone()),
    }
}

pub(crate) fn value_of_json(j: &serde_json::Value) -> Value {
    use serde_json::Value as J;
    match j {
        J::Null => Value::Scalar(String::new()),
        J::Bool(b) => Value::scalar(b),
        J::Number(n) => Value::scalar(n),
        J::String(s) => Value::Scalar(s.clone()),
        J::Array(a) => Value::List(a.iter().map(value_of_json).collect()),
        J::Object(o) => Value::Map(
            o.iter()
                .map(|(k, v)| (k.clone(), value_of_json(v)))
                .collect(),
        ),
    }
}

impl TreeStore {
    #[cfg(test)]
    pub(super) fn with(db: Ydb) -> TreeStore {
        TreeStore {
            db,
            stale: BTreeSet::new(),
            checks: Checks::None,
            full: None,
            no_state: false,
            state_unchecked: false,
            add_defaults: false,
            stamped: 0,
            version: 0,
            writes: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn tree(&self) -> &Node {
        self.db.root()
    }

    /// The configuration at `path`. A datastore without a schema has configuration only.
    fn config(&mut self, path: &[String]) -> Option<Value> {
        match self.db.schema() {
            Some(s) => {
                let at = Path::parse(&to_string(path)).ok()?;
                config_at(s, self.db.root(), &at)
            }
            None => self.get(path),
        }
    }

    /// The configuration at each place, as it is now.
    fn config_at_places(&self, places: &[Path]) -> Vec<Option<Value>> {
        match self.db.schema() {
            Some(s) => places
                .iter()
                .map(|p| config_at(s, self.db.root(), p))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The places to compare before and after an edit that has state in it
    /// (see [`super::config`]); `None` if the edit has no state.
    fn state_places(&self, entries: &[Entry]) -> Option<Vec<Path>> {
        let schema = self.db.schema()?;
        let state = entries
            .iter()
            .any(|(_, path, value)| has_state(schema, path, value.as_ref()));
        state.then(|| {
            let mut places = Vec::new();
            for (kind, path, value) in entries {
                match (kind, value, Path::parse(&to_string(path))) {
                    (EditKind::Merge, Some(v), Ok(at)) => merge_places(schema, &at, v, &mut places),
                    _ => places.extend(place(schema, path)),
                }
            }
            places.sort_by_key(Path::to_slash);
            places.dedup();
            places
        })
    }

    /// Is this change one of configuration?
    fn is_config(&self, d: &Done) -> bool {
        self.db
            .schema()
            .is_none_or(|s| !has_state(s, &d.path, d.payload.as_ref()))
    }

    /// Go back to the tree of before an edit.
    fn go_back(&mut self, back: Back) {
        self.writes += 1;
        match back.tree {
            Ok(root) => *self.db.root_mut() = root,
            // the latest first: an earlier note saw the tree before the later entries
            Err(notes) => {
                for u in notes.into_iter().rev() {
                    u.restore(self.db.root_mut());
                }
            }
        }
        self.stale = back.stale;
        self.version = back.version;
    }

    /// A write or delete at `path` makes that part of the stale marks current. A mark
    /// above `path` is split: the other children on the way keep a mark.
    fn written(&mut self, path: &[String]) {
        let Ok(to) = Path::parse(&to_string(path)) else {
            self.stale.retain(|s| !starts_with(s, path));
            return;
        };
        for mark in std::mem::take(&mut self.stale) {
            let Ok(from) = Path::parse(&to_string(&mark)) else {
                self.stale.insert(mark);
                continue;
            };
            if starts_with(&mark, path) {
                continue;
            }
            if !starts_with(path, &mark) {
                self.stale.insert(mark);
                continue;
            }
            self.split(&from, &to);
        }
    }

    /// Mark the children below `from` that are not on the way to `to`.
    fn split(&mut self, from: &Path, to: &Path) {
        let mut at = from.segments().to_vec();
        let mut node = self.db.root().at_path(from);
        let mut marks = Vec::new();
        for seg in &to.segments()[from.len()..] {
            let Some(n) = node else { break };
            // the entries of a sequence have no lasting name: the mark stays
            if n.is_seq() {
                marks.push(Path::from_segments(at.iter().cloned()));
                break;
            }
            let next = n.child(seg);
            for (name, child) in n.entries() {
                if !next.is_some_and(|x| std::ptr::eq(x, child)) {
                    let mut other = at.clone();
                    other.push(name);
                    marks.push(Path::from_segments(other));
                }
            }
            at.push(seg.clone());
            node = next;
        }
        self.stale
            .extend(marks.iter().filter_map(|p| parse_path(&p.to_slash()).ok()));
    }

    /// The parts of the tree at `at` and below it: the highest nodes that the peer owns
    /// as a whole, and the highest nodes that it does not own, with their content.
    fn parts(&self, at: &Path, zone: &dyn Fn(&[String]) -> Zone, found: &mut Parts) {
        let Some(node) = self.db.root().at_path(at) else {
            return;
        };
        let Ok(levels) = parse_path(&at.to_slash()) else {
            return;
        };
        match zone(&levels) {
            Zone::Own => found.own.push(levels),
            Zone::Foreign => found.foreign.push((levels, node.clone())),
            // the entries of a sequence have no lasting name, and a scalar has no parts
            Zone::Mixed if node.is_seq() || node.is_scalar() => {
                found.foreign.push((levels, node.clone()))
            }
            Zone::Mixed => {
                for (name, _) in node.entries() {
                    let mut below = at.segments().to_vec();
                    below.push(name);
                    self.parts(&Path::from_segments(below), zone, found);
                }
            }
        }
    }

    /// The parts below the path of an entry.
    fn parts_below(&self, path: &[String], zone: &dyn Fn(&[String]) -> Zone) -> Parts {
        let mut found = Parts::default();
        if let Ok(at) = Path::parse(&to_string(path)) {
            self.parts(&at, zone, &mut found);
        }
        found
    }

    /// One entry at a path with the data of other owners below it. It changes only the
    /// data of its owner. A change of other data is an error, or is taken back with
    /// `ignore`.
    fn apply_owned(
        &mut self,
        entry: &Entry,
        there: bool,
        guard: &Guard,
        done: &mut Vec<Done>,
    ) -> Result<(), EditError> {
        let (kind, path, value) = entry;
        let before = self.parts_below(path, guard.zone);
        let marks: Vec<Vec<String>> = self
            .stale
            .iter()
            .filter(|m| {
                m.len() > path.len() && starts_with(m, path) && (guard.zone)(m) == Zone::Foreign
            })
            .cloned()
            .collect();
        if matches!(kind, EditKind::Delete | EditKind::Remove)
            || (*kind == EditKind::Replace && there)
        {
            if *kind != EditKind::Replace {
                self.refuse_key_leaf(path)?;
            }
            for top in &before.own {
                // a key leaf stays with its entry, which has data of another owner
                if self.refuse_key_leaf(top).is_err() {
                    continue;
                }
                self.delete(top)?;
                done.push(Done {
                    path: top.clone(),
                    delete: true,
                    payload: None,
                    list: None,
                });
            }
        }
        if let (true, Some(v)) = (kind.has_payload(), value) {
            self.put(path, v)?;
            done.push(Done {
                path: path.clone(),
                delete: false,
                payload: Some(v.clone()),
                list: None,
            });
        }
        let after = self.parts_below(path, guard.zone);
        let differs = |a: &[(Vec<String>, Node)], b: &[(Vec<String>, Node)]| {
            let there: std::collections::HashMap<&Vec<String>, &Node> =
                b.iter().map(|(q, m)| (q, m)).collect();
            a.iter()
                .filter(|(p, n)| there.get(p).is_none_or(|m| n.to_json() != m.to_json()))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (new, old) = (
            differs(&after.foreign, &before.foreign),
            differs(&before.foreign, &after.foreign),
        );
        if let Some((p, _)) = new.first().or(old.first()) {
            if !guard.ignore {
                return Err(EditError::NotOwner(to_string(p)));
            }
        }
        for (p, _) in &new {
            self.db.remove(&to_string(p)).map_err(refusal)?;
            done.push(Done {
                path: p.clone(),
                delete: true,
                payload: None,
                list: None,
            });
        }
        for (p, n) in old {
            self.db.put(&to_string(&p), n).map_err(refusal)?;
            let payload = self.get(&p);
            done.push(Done {
                path: p,
                delete: false,
                payload,
                list: None,
            });
        }
        self.stale.extend(marks);
        Ok(())
    }

    /// With `before`, check each entry against the tree before the edit (RFC 6241 §7.2).
    /// The result has, for each entry, the old data that a `merge` below an earlier
    /// `replace` writes back first.
    fn judge_before(&mut self, entries: &[Entry]) -> Result<Vec<Option<Value>>, EditError> {
        let mut old = Vec::new();
        for (i, (kind, path, _)) in entries.iter().enumerate() {
            let replaced = || {
                entries[..i]
                    .iter()
                    .any(|(k, p, _)| *k == EditKind::Replace && starts_with(path, p))
            };
            let value = match kind {
                EditKind::Create | EditKind::Delete | EditKind::None => self.get(path),
                EditKind::Merge if replaced() => self.get(path),
                _ => None,
            };
            match kind {
                EditKind::Create if value.is_some() => {
                    return Err(EditError::Exists(to_string(path)))
                }
                EditKind::Delete | EditKind::None if value.is_none() => {
                    return Err(EditError::Missing(to_string(path)))
                }
                _ => {}
            }
            old.push(value.filter(|_| *kind == EditKind::Merge));
        }
        Ok(old)
    }

    /// If there is content at `path`, as [`Backend::get`] tells. It copies nothing.
    fn has(&self, path: &[String]) -> bool {
        match path {
            [] => !self.db.root().is_empty(),
            path => self.db.root().at(&to_string(path)).is_some(),
        }
    }

    fn apply(
        &mut self,
        entries: &[Entry],
        mut undo: Option<&mut Vec<Undo>>,
        guard: Option<&Guard>,
        before: bool,
    ) -> Result<Vec<Done>, EditError> {
        let mut done = Vec::new();
        let old = if before {
            self.judge_before(entries)?
        } else {
            Vec::new()
        };
        let mut noted = 0;
        for (i, (kind, path, value)) in entries.iter().enumerate() {
            self.note_lists(&mut done[noted..]);
            noted = done.len();
            if let (true, Some(v)) = (kind.has_payload(), value) {
                self.refuse_names(path, v)?;
            }
            let there = self.has(path);
            match kind {
                EditKind::Create if there && !before => {
                    return Err(EditError::Exists(to_string(path)))
                }
                EditKind::Delete | EditKind::None if !there && !before => {
                    return Err(EditError::Missing(to_string(path)))
                }
                EditKind::Delete | EditKind::Remove if !there => continue,
                EditKind::None => continue,
                _ => {}
            }
            if let Some(u) = undo.as_deref_mut() {
                u.push(Undo::note(self.db.root(), path));
            }
            if let Some(Some(v)) = old.get(i) {
                if let Some(g) = guard.filter(|g| (g.zone)(path) == Zone::Mixed) {
                    // the data of another owner below the path stays as it is now
                    let keep = Guard {
                        zone: g.zone,
                        ignore: true,
                    };
                    let back = (EditKind::Merge, path.clone(), Some(v.clone()));
                    self.apply_owned(&back, true, &keep, &mut done)?;
                } else {
                    self.put(path, v)?;
                    done.push(Done {
                        path: path.clone(),
                        delete: false,
                        payload: Some(v.clone()),
                        list: None,
                    });
                }
            }
            if let Some(g) = guard.filter(|g| (g.zone)(path) == Zone::Mixed) {
                self.apply_owned(&(*kind, path.clone(), value.clone()), there, g, &mut done)?;
                continue;
            }
            let value_there = || self.db.is_value(&to_string(path));
            if matches!(kind, EditKind::Delete | EditKind::Remove)
                || (*kind == EditKind::Replace && there && !value_there())
            {
                if *kind != EditKind::Replace {
                    self.refuse_key_leaf(path)?;
                }
                self.delete(path)?;
                done.push(Done {
                    path: path.clone(),
                    delete: true,
                    payload: None,
                    list: None,
                });
            }
            if let (true, Some(v)) = (kind.has_payload(), value) {
                self.put(path, v)?;
                done.push(Done {
                    path: path.clone(),
                    delete: false,
                    payload: Some(v.clone()),
                    list: None,
                });
            }
        }
        self.note_lists(&mut done[noted..]);
        Ok(done)
    }

    /// Note the list of each change that goes through a position. The position has no
    /// meaning after the next change.
    fn note_lists(&self, done: &mut [Done]) {
        for d in done {
            d.list = position_in(self.db.root(), d).map(|len| List {
                len,
                value: Path::parse(&to_string(&d.path[..len]))
                    .ok()
                    .and_then(|at| self.db.root().at_path(&at))
                    .map(|n| with_tags(n, &value_of(n))),
            });
        }
    }

    pub(crate) fn new(name: &str) -> TreeStore {
        TreeStore {
            db: Ydb::new(name),
            stale: BTreeSet::new(),
            checks: Checks::None,
            full: None,
            no_state: false,
            state_unchecked: false,
            add_defaults: false,
            stamped: 0,
            version: 0,
            writes: 0,
        }
    }

    /// Add default values to each message that passes the check
    /// (docs/call-event-design.md).
    pub(crate) fn add_message_defaults(&mut self, on: bool) {
        self.add_defaults = on;
    }

    /// Refuse each `config false` node (docs/datastore-pair-design.md).
    pub(crate) fn only_config(&mut self, on: bool) {
        self.no_state = on;
    }

    /// The refusal of a `config false` node in the value at `path`, if this datastore holds
    /// configuration only.
    fn refuse_state(&self, path: &[String], value: &Value) -> Result<(), EditError> {
        let found = match self.db.schema() {
            Some(s) if self.no_state => state_in(s, path, Some(value)),
            _ => None,
        };
        let Some(at) = found else {
            return Ok(());
        };
        let mut detail = ErrorDetail {
            layer: Some(Layer::Schema),
            ..ErrorDetail::new("unknown-element", &at.to_slash())
        };
        if let Some(Seg::Key(name)) = at.segments().last() {
            detail.error_info = vec![("bad-element".into(), name.clone())];
        }
        Err(EditError::Invalid(
            "a `config false` node in a configuration datastore".into(),
            Some(Box::new(detail)),
        ))
    }

    /// Refuse the value at `path` if it has a name that no path can have: of a member, or of
    /// a key of a list (docs/ipc-design.md).
    fn refuse_names(&self, path: &[String], value: &Value) -> Result<(), EditError> {
        fn odd<'v>(db: &Ydb, at: &Path, value: &'v Value, list: bool) -> Option<&'v str> {
            match value {
                Value::Map(members) => {
                    // a list can be a mapping: a name is the value of the key then
                    let bad = members.iter().find(|(name, _)| !is_name(name));
                    let list = || list || matches!(db.order_at(at), Some((true, _)));
                    if let Some((name, _)) = bad.filter(|_| !list()) {
                        return Some(name);
                    }
                    let below = |(k, v): &'v (String, Value)| {
                        odd(db, &at.join(Seg::Key(k.clone())), v, false)
                    };
                    members.iter().find_map(below)
                }
                Value::List(entries) => {
                    let below = |(i, v)| odd(db, &at.join(Seg::Index(i)), v, false);
                    entries.iter().enumerate().find_map(below)
                }
                Value::Tagged(tag, inner) => {
                    let keys = tag.split_once("list:").map(|(_, keys)| keys);
                    let bad = keys.and_then(|keys| keys.split(';').find(|k| !is_key(k)));
                    bad.or_else(|| odd(db, at, inner, keys.is_some()))
                }
                Value::Scalar(_) => None,
            }
        }
        let place = to_string(path);
        let at = Path::parse(&place).map_err(refusal)?;
        let Some(name) = odd(&self.db, &at, value, false) else {
            return Ok(());
        };
        let m = format!("the value at `{place}` has {name:?}, and no path can have this name");
        Err(EditError::Bad(m, None))
    }

    /// The full check does not cover the state.
    pub(crate) fn state_unchecked(mut self) -> TreeStore {
        self.state_unchecked = true;
        self
    }

    /// The first problem that the full check finds. With `state_unchecked`, a problem at a
    /// state node is no problem.
    fn first_issue(&self) -> Option<crate::schema::Issue> {
        let state = |issue: &crate::schema::Issue| {
            let path = parse_path(&issue.path.to_slash()).ok();
            let part = path
                .zip(self.db.schema())
                .map(|(p, s)| super::config::part(s, &p));
            self.state_unchecked && part == Some(super::config::Part::State)
        };
        self.db.validate().into_iter().find(|i| !state(i))
    }

    /// A datastore with a schema; `full` checks every constraint after each edit.
    pub(crate) fn checked(name: &str, schema: Arc<SchemaSet>, full: bool) -> TreeStore {
        let checks = if full {
            Checks::Full {
                settles: schema.has_choice_or_when(),
            }
        } else {
            Checks::Syntax
        };
        let mut s = TreeStore::new(name);
        s.db.share_schema(schema);
        s.checks = checks;
        s
    }

    /// A key leaf goes only with its entry (RFC 7950 §8.1).
    fn refuse_key_leaf(&self, path: &[String]) -> Result<(), EditError> {
        let (Some(schema), Ok(p)) = (self.db.schema(), Path::parse(&to_string(path))) else {
            return Ok(());
        };
        let segments = p.segments();
        let [parent @ .., Seg::Key(leaf)] = segments else {
            return Ok(());
        };
        let parent = Path::from_segments(parent.iter().cloned());
        match schema.find(&parent) {
            Some(Found::Entry(list)) => match &list.kind {
                SKind::List { keys, .. } if keys.contains(leaf) => Err(EditError::Invalid(
                    "a key of its list entry".into(),
                    Some(Box::new(ErrorDetail::new("bad-element", &to_string(path)))),
                )),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// Set the times of what changed after `before`: the old tree, or the notes of the
    /// change.
    fn stamp(&mut self, before: &Result<Node, Vec<Undo>>) {
        let schema = self.db.schema_shared();
        let stamp = Stamp {
            schema: schema.as_deref(),
            now: times::now(),
        };
        self.stamped = stamp.now;
        let root = self.db.root_mut();
        match before {
            Ok(before) => stamp.node(&Path::root(), Some(before), root),
            Err(notes) => stamp_places(notes, root, stamp),
        }
    }

    /// The end of an edit with the result `r`: the times, the way back and the version.
    /// `places` and `before` are those of [`TreeStore::state_places`]. `back` is the way
    /// back to the tree of before, which also tells what gets a new time.
    fn settled(
        &mut self,
        r: Result<Vec<Done>, EditError>,
        places: Option<&[Path]>,
        before: &[Option<Value>],
        back: Back,
    ) -> Result<Vec<Done>, EditError> {
        match &r {
            Ok(done) => {
                let changed = match places {
                    // a delete of RFC 7950 §8.2 can be at another place
                    Some(places) => {
                        let levels: Vec<_> = places.iter().map(levels_of).collect();
                        let other = |d: &Done| !levels.iter().any(|l| starts_with(&d.path, l));
                        let gone = |d: &Done| d.delete && other(d) && self.is_config(d);
                        self.config_at_places(places) != before || done.iter().any(gone)
                    }
                    None => done.iter().any(|d| self.is_config(d)),
                };
                self.stamp(&back.tree);
                self.version += u64::from(changed);
            }
            Err(_) => self.go_back(back),
        }
        // what a schema refuses is `invalid`, not a bad request
        match r {
            Err(EditError::Bad(m, d)) if self.checks != Checks::None => {
                Err(EditError::Invalid(m, d))
            }
            r => r,
        }
    }

    /// After the entries: the deletes of §8.2, then every constraint.
    fn settle_and_check(
        &mut self,
        before: Option<&Node>,
        done: &mut Vec<Done>,
    ) -> Result<(), EditError> {
        if let Some(before) = before {
            let gone = settle(&mut self.db, before).map_err(refusal)?;
            for p in gone {
                let path = parse_path(&p.to_slash()).map_err(|m| EditError::Bad(m, None))?;
                self.stale.retain(|s| !starts_with(s, &path));
                done.push(Done {
                    path,
                    delete: true,
                    payload: None,
                    list: None,
                });
            }
        }
        match self.first_issue() {
            Some(issue) => Err(EditError::Invalid(
                issue.message.clone(),
                Some(Box::new(ErrorDetail::from(&issue))),
            )),
            None => Ok(()),
        }
    }
}

impl Backend for TreeStore {
    fn edit_owned(
        &mut self,
        entries: &[Entry],
        guard: Option<&Guard>,
        before_edit: bool,
    ) -> Result<Vec<Done>, EditError> {
        // The notes of what each entry can change give the way back and the times. The
        // deletes of §8.2 can change places that no entry names, so then the whole tree is
        // kept.
        self.writes += 1;
        let full = matches!(self.checks, Checks::Full { .. });
        let copy =
            matches!(self.checks, Checks::Full { settles: true }).then(|| self.db.root().clone());
        for (kind, path, value) in entries {
            if let (true, Some(v)) = (kind.has_payload(), value) {
                self.refuse_state(path, v)?;
            }
        }
        let stale = self.stale.clone();
        let mut undo = Vec::new();
        let notes = copy.is_none().then_some(&mut undo);
        let places = self.state_places(entries);
        let before = places
            .as_deref()
            .map_or_else(Vec::new, |p| self.config_at_places(p));
        let mut r = self.apply(entries, notes, guard, before_edit);
        if full {
            r = r.and_then(|mut done| {
                self.settle_and_check(copy.as_ref(), &mut done)?;
                Ok(done)
            });
        }
        let back = Back {
            tree: copy.ok_or(undo),
            stale,
            version: self.version,
        };
        self.settled(r, places.as_deref(), &before, back)
    }

    fn trial(&mut self, entries: &[Entry], before: bool) -> Result<Trial, EditError> {
        for (kind, path, value) in entries {
            if let (true, Some(v)) = (kind.has_payload(), value) {
                self.refuse_state(path, v)?;
            }
        }
        let root = self.db.root().clone();
        let stale = self.stale.clone();
        let version = self.version;
        // a trial is no write: the store is the same after it
        let writes = self.writes;
        let settles = matches!(self.checks, Checks::Full { settles: true });
        let mut r = self.apply(entries, None, None, before);
        if matches!(self.checks, Checks::Full { .. }) {
            r = r.and_then(|mut done| {
                self.settle_and_check(settles.then_some(&root), &mut done)?;
                Ok(done)
            });
        }
        // the store gets its first tree again, and the tree with the entries goes out
        let tree = std::mem::replace(self.db.root_mut(), root);
        let marks = std::mem::replace(&mut self.stale, stale);
        self.version = version;
        self.writes = writes;
        match r {
            Err(EditError::Bad(m, d)) if self.checks != Checks::None => {
                Err(EditError::Invalid(m, d))
            }
            Err(e) => Err(e),
            Ok(done) => Ok(Trial {
                tree,
                touched: done.iter().map(|d| d.path.clone()).collect(),
                done,
                stale: marks,
                writes,
            }),
        }
    }

    fn empty(&self) -> Box<dyn Backend> {
        let name = self.db.name();
        Box::new(match self.db.schema_shared() {
            Some(schema) => TreeStore::checked(name, schema, false),
            None => TreeStore::new(name),
        })
    }

    fn syntax_only(&mut self, on: bool) {
        match (on, self.checks, self.full) {
            (true, Checks::Full { .. }, _) => {
                self.full = Some(self.checks);
                self.checks = Checks::Syntax;
            }
            (false, _, Some(full)) => {
                self.checks = full;
                self.full = None;
            }
            _ => {}
        }
    }

    fn adopt(&mut self, trial: Trial, entries: &[Entry]) -> Option<Result<Vec<Done>, EditError>> {
        if trial.writes != self.writes {
            return None;
        }
        self.writes += 1;
        let places = self.state_places(entries);
        let before = places
            .as_deref()
            .map_or_else(Vec::new, |p| self.config_at_places(p));
        let back = Back {
            tree: Ok(std::mem::replace(self.db.root_mut(), trial.tree)),
            stale: std::mem::replace(&mut self.stale, trial.stale),
            version: self.version,
        };
        Some(self.settled(Ok(trial.done), places.as_deref(), &before, back))
    }

    fn tree(&self) -> &Node {
        self.db.root()
    }

    /// Merge `value` at `path`; a write above stale paths makes them current.
    fn put(&mut self, path: &[String], value: &Value) -> Result<(), EditError> {
        self.writes += 1;
        let node = node_of(value);
        if path.is_empty() {
            self.db.put("/", node).map_err(refusal)?;
        } else {
            self.db.put(&to_string(path), node).map_err(refusal)?;
        }
        self.written(path);
        Ok(())
    }

    /// Delete the node at `path` (the whole tree for the root).
    fn delete(&mut self, path: &[String]) -> Result<(), EditError> {
        self.writes += 1;
        if path.is_empty() {
            self.db.clear();
        } else {
            self.db.remove(&to_string(path)).map_err(refusal)?;
        }
        self.written(path);
        Ok(())
    }

    /// The content at `path`, if there is any.
    fn get(&mut self, path: &[String]) -> Option<Value> {
        let j = if path.is_empty() {
            let n = self.db.root();
            if n.is_empty() {
                return None;
            }
            n.to_json()
        } else {
            self.db.to_json(&to_string(path))?
        };
        Some(value_of_json(&j))
    }

    fn get_nodes(&mut self, path: &[String], nodes: Nodes) -> Option<Value> {
        let place = Path::parse(&to_string(path)).ok();
        match (nodes, self.db.schema(), place) {
            (Nodes::All, _, _) | (_, None, _) | (_, _, None) => self.get(path),
            (_, Some(s), Some(place)) => {
                super::config::nodes_at(s, self.db.root(), &place, nodes).map(|n| value_of(&n))
            }
        }
    }

    fn node_at(&self, place: &Path, nodes: Nodes) -> Option<Node> {
        match (nodes, self.db.schema()) {
            (Nodes::All, _) | (_, None) => self.db.root().at_path(place).cloned(),
            (_, Some(s)) => super::config::nodes_at(s, self.db.root(), place, nodes),
        }
    }

    fn mark_stale(&mut self, path: &[String]) {
        self.writes += 1;
        self.stale.insert(path.to_vec());
    }

    fn content(&self) -> Value {
        value_of(self.db.root())
    }

    fn schema(&self) -> Option<&SchemaSet> {
        self.db.schema()
    }

    fn schema_shared(&self) -> Option<std::sync::Arc<SchemaSet>> {
        self.db.schema_shared()
    }

    fn validate(&self) -> Result<(), EditError> {
        match self.first_issue() {
            Some(issue) => Err(EditError::Invalid(
                issue.message.clone(),
                Some(Box::new(ErrorDetail::from(&issue))),
            )),
            None => Ok(()),
        }
    }

    fn check_message(
        &self,
        path: &[String],
        part: Part,
        payload: Option<&Value>,
    ) -> Result<Option<Value>, Fault> {
        match self.db.schema() {
            Some(s) => operation::check(s, self.db.root(), path, part, payload, self.add_defaults),
            None => Ok(payload.cloned()),
        }
    }

    fn stamped(&self) -> u64 {
        self.stamped
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn remove_lost(
        &mut self,
        path: &[String],
        mut kept: Vec<(Vec<String>, Value)>,
    ) -> Option<Vec<(Vec<String>, Value)>> {
        let before = self.config(path);
        let note = Undo::note(self.db.root(), path);
        self.delete(path).ok()?;
        kept.retain(|(p, v)| self.put(p, v).is_ok());
        self.stamp(&Err(vec![note]));
        if self.config(path) != before {
            self.version += 1;
        }
        Some(kept)
    }

    fn tagged(&self, path: &[String], value: &Value) -> Value {
        let node = match path {
            [] => Some(self.db.root()),
            _ => Path::parse(&to_string(path))
                .ok()
                .and_then(|p| self.db.root().at_path(&p)),
        };
        let value = node.map_or_else(|| value.clone(), |n| with_tags(n, value));
        // the lists have their tags from the tree, and the schema knows the presence
        let at = Path::parse(&to_string(path)).ok();
        match (self.db.schema(), at) {
            (Some(schema), Some(at)) => super::tags::with_presence_tags(schema, &at, &value),
            _ => value,
        }
    }

    fn stale_marks(&self, path: &[String]) -> Vec<Vec<String>> {
        self.stale
            .iter()
            .filter(|s| starts_with(s, path) || starts_with(path, s))
            .cloned()
            .collect()
    }

    #[cfg(test)]
    fn is_stale(&self, path: &[String]) -> bool {
        self.stale.iter().any(|s| starts_with(path, s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::wire::parse;

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    fn v(s: &str) -> Value {
        parse(s, &Default::default()).unwrap()
    }

    #[test]
    fn a_written_value_can_be_read_back_at_the_path_and_above() {
        let mut s = TreeStore::new("t");
        assert_eq!(s.get(&p("/")), None);
        s.put(&p("/system/fan"), &v("speed: 50\nmodes: [auto, manual]\n"))
            .unwrap();
        assert_eq!(s.get(&p("/system/fan/speed")).unwrap().as_str(), Some("50"));
        assert_eq!(
            s.get(&p("/system/fan"))
                .unwrap()
                .get("speed")
                .unwrap()
                .as_str(),
            Some("50")
        );
        let modes = s.get(&p("/system/fan/modes")).unwrap();
        assert_eq!(modes.as_list().unwrap().len(), 2);
        assert!(s.get(&p("/")).unwrap().get("system").is_some());
        assert_eq!(s.get(&p("/system/led")), None);
    }

    #[test]
    fn writes_merge_and_deletes_remove() {
        let mut s = TreeStore::new("t");
        s.put(&p("/a"), &v("x: 1\ny: 2\n")).unwrap();
        s.put(&p("/a"), &v("y: 3\nz: 4\n")).unwrap();
        let a = s.get(&p("/a")).unwrap();
        assert_eq!(a.get("x").unwrap().as_str(), Some("1"));
        assert_eq!(a.get("y").unwrap().as_str(), Some("3"));
        assert_eq!(a.get("z").unwrap().as_str(), Some("4"));
        s.delete(&p("/a/x")).unwrap();
        assert_eq!(s.get(&p("/a/x")), None);
        s.delete(&p("/a")).unwrap();
        assert_eq!(s.get(&p("/a")), None);
        // deleting what is not there is not an error
        s.delete(&p("/nothing")).unwrap();
        s.put(&p("/b"), &v("1")).unwrap();
        s.delete(&[]).unwrap();
        assert_eq!(s.get(&[]), None);
    }

    #[test]
    fn a_bad_path_for_the_tree_is_an_error() {
        let mut s = TreeStore::new("t");
        s.put(&p("/a"), &v("[1]")).unwrap();
        assert!(s.put(&p("/a/x/y"), &v("1")).is_err());
    }

    #[test]
    fn stale_marks_cover_the_subtree_and_a_write_clears_them() {
        let mut s = TreeStore::new("t");
        s.put(&p("/a/b"), &v("1")).unwrap();
        s.mark_stale(&p("/a"));
        assert!(s.is_stale(&p("/a")));
        assert!(s.is_stale(&p("/a/b")));
        assert!(!s.is_stale(&p("/c")));
        // a write below the mark makes only the written part current
        s.put(&p("/a/c"), &v("1")).unwrap();
        s.put(&p("/a/b"), &v("2")).unwrap();
        assert!(!s.is_stale(&p("/a/b")));
        s.mark_stale(&p("/a"));
        s.put(&p("/a/b"), &v("2")).unwrap();
        assert!(s.is_stale(&p("/a/c")) && !s.is_stale(&p("/a/b")));
        // a write at the marked path does
        s.put(&p("/a"), &v("b: 3")).unwrap();
        assert!(!s.is_stale(&p("/a")));
        assert!(!s.is_stale(&p("/a/b")));
    }

    #[test]
    fn the_hub_can_use_a_store_through_the_trait() {
        let mut s: Box<dyn Backend> = Box::new(TreeStore::new("t"));
        s.put(&p("/a"), &v("x: 1")).unwrap();
        assert_eq!(s.get(&p("/a/x")).unwrap().as_str(), Some("1"));
        s.put(&p("/l"), &v("[1]")).unwrap();
        assert!(s.put(&p("/l/x/y"), &v("1")).is_err());
        s.mark_stale(&p("/a"));
        assert!(s.is_stale(&p("/a/x")));
    }

    #[test]
    fn stale_marks_are_those_at_below_or_above_the_path() {
        let mut s = TreeStore::new("m");
        s.mark_stale(&p("/a/b"));
        s.mark_stale(&p("/c"));
        for path in ["/a/b", "/a", "/a/b/d"] {
            assert_eq!(s.stale_marks(&p(path)), [p("/a/b")], "{path}");
        }
        assert_eq!(s.stale_marks(&p("/")).len(), 2);
        assert!(s.stale_marks(&p("/a/x")).is_empty());
        assert!(s.stale_marks(&p("/d")).is_empty());
    }

    #[test]
    fn an_edit_that_fails_brings_back_the_data_and_the_stale_marks() {
        let mut s = TreeStore::new("t");
        s.put(&p("/a"), &v("x: 1")).unwrap();
        s.mark_stale(&p("/a"));
        let before = s.get(&[]);
        let ok = (EditKind::Merge, p("/a"), Some(v("x: 2")));
        let bad = (EditKind::Delete, p("/none"), None);
        assert_eq!(
            s.edit(&[ok.clone(), bad]),
            Err(EditError::Missing("/none".into()))
        );
        assert_eq!(s.get(&[]), before);
        assert!(s.is_stale(&p("/a")));
        // the same change alone is made
        let done = s.edit(&[ok]).unwrap();
        assert_eq!((done.len(), done[0].delete), (1, false));
        assert!(!s.is_stale(&p("/a")));
    }

    /// The cost of an `edit` by the size of the datastore. Run it with
    /// `cargo test --release -p ydb --lib measure_edit_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn measure_edit_cost() {
        use std::time::Instant;
        for entries in [100usize, 1_000, 10_000, 100_000] {
            let mut s = TreeStore::new("m");
            for i in 0..entries {
                let port = v(&format!("speed: {i}\nstate: up\nrx: 0\n"));
                s.put(&p(&format!("/ports/p{i}")), &port).unwrap();
            }
            let set = |n: usize| (EditKind::Merge, p(&format!("/ports/p{n}/rx")), Some(v("1")));
            let replace = (EditKind::Replace, p("/ports/p1/rx"), Some(v("2")));
            let above = (EditKind::Merge, p("/ports"), Some(v("p0: {rx: 1}")));
            let create = (EditKind::Merge, p("/ports/new"), Some(v("1")));
            let gone = (EditKind::Remove, p("/ports/new"), None);
            let cases: [(&str, Vec<Entry>); 5] = [
                ("1 merge", vec![set(0)]),
                ("2 merges", vec![set(0), set(1)]),
                ("1 replace", vec![replace]),
                ("new key", vec![create, gone]),
                ("merge above", vec![above]),
            ];
            for (name, edit) in cases {
                let rounds = 50;
                let t = Instant::now();
                for _ in 0..rounds {
                    s.edit(&edit).unwrap();
                }
                println!(
                    "{entries:>7} entries, {name:<11}: {:?}",
                    t.elapsed() / rounds
                );
            }
        }
    }
}
