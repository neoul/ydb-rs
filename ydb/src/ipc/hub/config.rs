//! Which part of a tree is configuration, and which part is state.
//!
//! A change that has state in it can create a list entry, which is configuration. So the
//! hub compares the configuration at the places of such a change before and after it.

use super::canon;
use super::path::{levels_of, starts_with, to_string};
use super::store::Done;
use crate::ipc::wire::Value;
use crate::node::{self, Node};
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};
use crate::yang::Schema as Tag;

pub(super) fn is_state(schema: &SchemaSet, path: &Path) -> bool {
    matches!(
        schema.find(path),
        Some(Found::Node(s) | Found::Entry(s) | Found::Value(s) | Found::Any(s)) if !s.config
    )
}

/// What the schema has at a path and below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// Configuration only.
    Config,
    /// State only.
    State,
    /// Configuration, with state below it.
    Both,
}

/// What the schema has at `path` and below it (docs/write-rule-design.md). A path that the
/// schema does not have is configuration: the store refuses it.
pub(crate) fn part(schema: &SchemaSet, path: &[String]) -> Part {
    fn state_below(s: &crate::schema::SNode) -> bool {
        s.children.iter().any(|c| !c.config || state_below(c))
    }
    if path.is_empty() {
        return Part::Both;
    }
    let found = parsed(path).and_then(|p| match schema.find(&p) {
        Some(Found::Node(s) | Found::Entry(s) | Found::Value(s) | Found::Any(s)) => Some(s),
        _ => None,
    });
    match found {
        Some(s) if !s.config => Part::State,
        Some(s) if state_below(s) => Part::Both,
        _ => Part::Config,
    }
}

/// The path, if the hub path `path` can be read.
fn parsed(path: &[String]) -> Option<Path> {
    Path::parse(&to_string(path)).ok()
}

/// Is there state at `path` or in the value written there?
pub(super) fn has_state(schema: &SchemaSet, path: &[String], value: Option<&Value>) -> bool {
    state_in(schema, path, value).is_some()
}

/// Is there configuration in the value written at `path`? A key of a list entry does not
/// count: a write of state gives it to name the entry.
pub(super) fn has_config(schema: &SchemaSet, path: &[String], value: &Value) -> bool {
    fn inside(schema: &SchemaSet, at: &Path, value: &Value) -> bool {
        if is_state(schema, at) {
            return false;
        }
        let keys: &[String] = match schema.find(at) {
            Some(Found::Entry(s)) => match &s.kind {
                SKind::List { keys, .. } => keys,
                _ => &[],
            },
            _ => &[],
        };
        match value {
            Value::Map(m) => m
                .iter()
                .filter(|(k, _)| !keys.contains(k))
                .any(|(k, v)| inside(schema, &at.join(Seg::Key(k.clone())), v)),
            Value::List(l) => l.iter().any(|v| match entry(schema, at, v) {
                // a value of a leaf-list
                Seg::Key(_) if !matches!(v, Value::Map(_)) => true,
                seg => inside(schema, &at.join(seg), v),
            }),
            Value::Tagged(_, v) => inside(schema, at, v),
            Value::Scalar(_) => true,
        }
    }
    parsed(path).is_some_and(|at| inside(schema, &at, value))
}

/// The segment of the list entry `v`: its keys, if it gives them.
fn entry(schema: &SchemaSet, list: &Path, v: &Value) -> Seg {
    let keys = match schema.find(list) {
        Some(Found::Node(s)) => match &s.kind {
            SKind::List { keys, .. } => keys
                .iter()
                .map(|k| Some((k.clone(), v.get(k)?.as_str()?.to_owned())))
                .collect::<Option<Vec<_>>>(),
            _ => None,
        },
        _ => None,
    };
    match keys {
        Some(kv) if !kv.is_empty() => Seg::Keys(kv),
        _ => Seg::Key("0".into()),
    }
}

/// The first `config false` node at `path` or in the value written there.
pub(super) fn state_in(schema: &SchemaSet, path: &[String], value: Option<&Value>) -> Option<Path> {
    fn inside(schema: &SchemaSet, at: &Path, value: &Value) -> Option<Path> {
        if is_state(schema, at) {
            return Some(at.clone());
        }
        match value {
            Value::Map(m) => m
                .iter()
                .find_map(|(k, v)| inside(schema, &at.join(Seg::Key(k.clone())), v)),
            Value::List(l) => l
                .iter()
                .find_map(|v| inside(schema, &at.join(entry(schema, at, v)), v)),
            Value::Tagged(_, v) => inside(schema, at, v),
            Value::Scalar(_) => None,
        }
    }
    let at = parsed(path)?;
    match value {
        Some(v) => inside(schema, &at, v),
        None => is_state(schema, &at).then_some(at),
    }
}

/// Where the configuration that a change at `path` can touch is. For a path into state that
/// is the last list entry above the state, which the change can create; `None` if there is
/// no such entry. An entry of a list that the user orders stands for its list, so that the
/// order stays.
pub(super) fn place(schema: &SchemaSet, path: &[String]) -> Option<Path> {
    place_of(schema, &parsed(path)?)
}

fn place_of(schema: &SchemaSet, at: &Path) -> Option<Path> {
    let segments = at.segments();
    let prefix = |len: usize| Path::from_segments(segments[..len].iter().cloned());
    let state = (1..=segments.len()).find(|&len| is_state(schema, &prefix(len)));
    let mut len = match state {
        None => segments.len(),
        Some(first) => (1..first)
            .rev()
            .find(|&len| matches!(schema.find(&prefix(len)), Some(Found::Entry(_))))?,
    };
    if let Some(Found::Entry(list)) = schema.find(&prefix(len)) {
        if matches!(
            list.kind,
            SKind::List {
                user_ordered: true,
                ..
            }
        ) {
            len -= 1;
        }
    }
    Some(prefix(len))
}

/// The places of a `merge` of `value` at `at`: [`place`] of the path, but a list that the
/// system orders stands for the entries that are written, not for the whole list.
pub(super) fn merge_places(schema: &SchemaSet, at: &Path, value: &Value, out: &mut Vec<Path>) {
    let found = schema.find(at);
    match (found, value) {
        (Some(Found::Node(s)), Value::List(entries)) if !is_state(schema, at) => {
            if let SKind::List {
                keys,
                user_ordered: false,
                ..
            } = &s.kind
            {
                let places: Option<Vec<Path>> = entries
                    .iter()
                    .map(|e| {
                        let kv = keys
                            .iter()
                            .map(|k| Some((k.clone(), e.get(k)?.as_str()?.to_owned())))
                            .collect::<Option<Vec<_>>>()?;
                        (!kv.is_empty()).then(|| at.join(Seg::Keys(kv)))
                    })
                    .collect();
                if let Some(places) = places {
                    out.extend(places);
                    return;
                }
            }
        }
        (found, Value::Map(m)) if at.is_empty() || is_container(found) => {
            for (k, v) in m {
                merge_places(schema, &at.join(Seg::Key(k.clone())), v, out);
            }
            return;
        }
        _ => {}
    }
    out.extend(place_of(schema, at));
}

fn is_container(found: Option<Found>) -> bool {
    matches!(found, Some(Found::Node(s)) if s.config && matches!(s.kind, SKind::Container { .. }))
}

/// Take the `config false` nodes out of the tree below `path`.
pub(super) fn prune_state(schema: &SchemaSet, path: &Path, node: &mut Node) {
    let mut keep = |k: &String, child: &mut Node| {
        let at = path.join(Seg::Key(k.clone()));
        if is_state(schema, &at) {
            return false;
        }
        // what held only state goes with it
        let held = !child.is_empty();
        prune_state(schema, &at, child);
        !(held && child.is_empty())
    };
    match &mut node.value {
        node::Value::Map(m) => m.retain(&mut keep),
        node::Value::OMap(m) => m.retain(&mut keep),
        _ => {}
    }
}

/// Take the `config true` nodes out of the tree below `path`. The keys of a list entry
/// with state stay.
pub(super) fn prune_config(schema: &SchemaSet, path: &Path, node: &mut Node) {
    // the segment of each child: that of a list entry has its keys
    let mut segs = std::collections::HashMap::new();
    for ((seg, _), (key, _)) in node.entries().zip(node.children()) {
        if let node::Key::Name(name) = key {
            segs.insert(name.to_owned(), seg);
        }
    }
    let keys = match schema.find(path) {
        Some(Found::Entry(s)) => match &s.kind {
            SKind::List { keys, .. } => keys.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let mut keep = |k: &String, child: &mut Node| {
        if keys.contains(k) {
            return true;
        }
        let seg = segs.get(k).cloned().unwrap_or_else(|| Seg::Key(k.clone()));
        let at = path.join(seg);
        if is_state(schema, &at) {
            return true;
        }
        match child.value {
            node::Value::Map(_) | node::Value::OMap(_) => {
                prune_config(schema, &at, child);
                !child.is_empty()
            }
            // a leaf or a leaf-list of the configuration
            _ => false,
        }
    };
    match &mut node.value {
        node::Value::Map(m) => m.retain(&mut keep),
        node::Value::OMap(m) => m.retain(&mut keep),
        _ => {}
    }
    // an entry with its keys only has no state
    let only_keys = !keys.is_empty()
        && node.children().all(|(k, _)| match k {
            node::Key::Name(name) => keys.iter().any(|key| key == name),
            node::Key::Index(_) => false,
        });
    if only_keys {
        match &mut node.value {
            node::Value::Map(m) => m.retain(|_, _| false),
            node::Value::OMap(m) => m.retain(|_, _| false),
            _ => {}
        }
    }
}

/// The nodes of one kind at `place`: the configuration or the state.
pub(super) fn nodes_at(
    schema: &SchemaSet,
    root: &Node,
    place: &Path,
    nodes: crate::ipc::op::Nodes,
) -> Option<Node> {
    use crate::ipc::op::Nodes;
    let mut node = root.at_path(place)?.clone();
    let state = !place.is_empty() && is_state(schema, place);
    match (nodes, state) {
        (Nodes::All, _) | (Nodes::State, true) => {}
        (Nodes::Config, true) => return None,
        (Nodes::Config, false) => {
            let held = !node.is_empty();
            prune_state(schema, place, &mut node);
            if held && node.is_empty() {
                return None;
            }
        }
        (Nodes::State, false) => {
            if !matches!(node.value, node::Value::Map(_) | node::Value::OMap(_)) {
                return None;
            }
            prune_config(schema, place, &mut node);
            if node.is_empty() {
                return None;
            }
        }
    }
    Some(node)
}

/// What an edit made new.
#[derive(Clone, Copy)]
pub(super) struct Fresh<'a> {
    /// The time of the edit.
    pub now: u64,
    /// The places that the edit deleted before the change.
    pub gone: &'a [&'a [String]],
}

impl Fresh<'_> {
    /// If a subscriber does not have the list entry `node` at `at`.
    fn has(&self, at: &Path, node: &Node) -> bool {
        let levels = levels_of(at);
        // an entry that was there keeps its time
        node.modified == self.now || self.gone.iter().any(|g| starts_with(&levels, g))
    }
}

/// The configuration of a change at `path`, for a subscriber without state: where it is, and
/// its value. `tree` is the content after the change, and `payload` has the tags of the
/// lists. `None`: the change has state only.
///
/// A write of state can make a list entry. Its keys are configuration, so the entry is a
/// part of the result with its keys (RFC 7950 §7.8.2).
pub(super) fn of_change(
    schema: &SchemaSet,
    (tree, fresh): (&Node, Fresh),
    path: &[String],
    delete: bool,
    payload: Option<&Value>,
) -> Option<(Vec<String>, Option<Value>)> {
    let at = parsed(path)?;
    let segments = at.segments();
    let prefix = |len: usize| Path::from_segments(segments[..len].iter().cloned());
    let state = (1..=segments.len()).any(|len| is_state(schema, &prefix(len)));
    if !state {
        if delete {
            return Some((path.to_vec(), None));
        }
        let value = config_in(schema, &at, (tree.at_path(&at), fresh), payload?)?;
        return Some((path.to_vec(), Some(value)));
    }
    if delete {
        return None;
    }
    // the entries on the way to the state that are new
    let entry = (1..segments.len()).rev().find(|&len| {
        matches!(schema.find(&prefix(len)), Some(Found::Entry(_)))
            && !is_state(schema, &prefix(len))
    })?;
    let place = prefix(entry);
    tree.at_path(&place).filter(|n| fresh.has(&place, n))?;
    let Some(Seg::Keys(keys)) = segments.get(entry - 1) else {
        return None;
    };
    let keys = keys
        .iter()
        .map(|(k, v)| (k.clone(), Value::Scalar(v.clone())));
    let levels = levels_of(&place);
    Some((levels, Some(Value::Map(keys.collect()))))
}

/// The changes `done` of one edit without positions. A position has a meaning only in the list
/// as it was at that time. So a change that goes through a position is a new value of all
/// of the list.
pub(super) fn without_positions(done: Vec<Done>) -> Vec<Done> {
    let mut all: Vec<Done> = Vec::new();
    let mut changes = done.into_iter().peekable();
    while let Some(d) = changes.next() {
        let Some(list) = d.list else {
            all.push(d);
            continue;
        };
        let path = &d.path[..list.len];
        let same = |next: &Done| {
            let next = next.list.as_ref().map(|l| &next.path[..l.len]);
            next == Some(path)
        };
        if changes.peek().is_some_and(same) {
            // the next change has the list with this change in it
            continue;
        }
        let change = |delete, payload| Done {
            path: path.to_vec(),
            delete,
            payload,
            list: None,
        };
        all.push(change(true, None));
        all.extend(list.value.map(|v| change(false, Some(v))));
    }
    all
}

/// The length of the path of the first list that `done` goes through by a position. `tree` is
/// the content after the change.
pub(super) fn position_in(tree: &Node, done: &Done) -> Option<usize> {
    let path = &done.path;
    let node = |len: usize| parsed(&path[..len]).and_then(|at| tree.at_path(&at));
    // The names in a leaf-list are its values. A write at one value can make another value of
    // it, and the hub can have one value two times.
    let by_name = |n: &Node, len: usize| {
        let leaf_list = matches!(n.schema(), Some(Tag::LeafList { .. }));
        let there = node(len + 1).is_some();
        // a write without a value adds the name, but it makes a value that is there empty
        let has = |v: &str| n.children().any(|(_, c)| c.as_str() == Some(v));
        let same = || match done.payload.as_ref().and_then(Value::as_str) {
            Some("") => !has(""),
            Some(v) => {
                let at = parsed(&path[..=len]);
                let step = at.as_ref().and_then(|at| at.segments().last());
                matches!(step, Some(Seg::Keys(keys)) if keys[0].1 == v)
            }
            None => false,
        };
        leaf_list && path[len].contains('=') && if done.delete { !there } else { there && same() }
    };
    (0..path.len()).find(|&len| match node(len) {
        Some(n) => n.kind() == node::Kind::Seq && !by_name(n, len),
        // the last value went away, and the list too
        None => {
            let step = path[len].trim_start_matches('[').trim_end_matches(']');
            done.delete && step.parse::<i64>().is_ok()
        }
    })
}

/// The change of `value` at `path`, from the first list on the way that a user orders. The tag
/// of the list tells the order, and a value at an entry does not have it.
pub(super) fn from_ordered_list(
    schema: &SchemaSet,
    path: Vec<String>,
    value: Value,
) -> (Vec<String>, Value) {
    // in the one form, the step of a list entry has the names of its keys
    let Some(at) = canon::one_form(schema, &path).and_then(|p| parsed(&p)) else {
        return (path, value);
    };
    let segments = at.segments();
    let prefix = |len: usize| Path::from_segments(segments[..len].iter().cloned());
    let ordered = |len: &usize| match schema.find(&prefix(*len)) {
        Some(Found::Node(n)) => match n.kind {
            SKind::List { user_ordered, .. } | SKind::LeafList { user_ordered, .. } => user_ordered,
            _ => false,
        },
        _ => false,
    };
    let Some(list) = (1..segments.len()).find(ordered) else {
        return (path, value);
    };
    let below = |value: Value, seg: &Seg| match (seg, value) {
        (Seg::Keys(keys), _) if matches!(&keys[..], [(name, _)] if name == ".") => {
            Value::List(vec![Value::Scalar(keys[0].1.clone())])
        }
        (Seg::Keys(keys), value) => {
            // an entry without a value has its keys only
            let m = match value {
                Value::Map(m) => m,
                _ => Vec::new(),
            };
            let missing = keys.iter().filter(|(k, _)| m.iter().all(|(n, _)| n != k));
            let missing = missing.map(|(k, v)| (k.clone(), Value::Scalar(v.clone())));
            Value::List(vec![Value::Map(missing.chain(m.iter().cloned()).collect())])
        }
        (_, value) => Value::Map(vec![(seg.as_key().into_owned(), value)]),
    };
    let value = segments[list..].iter().rev().fold(value, below);
    (levels_of(&prefix(list)), value)
}

/// The configuration in `value`, which was written at `at`. `node` is the node there now.
fn config_in(
    schema: &SchemaSet,
    at: &Path,
    (node, fresh): (Option<&Node>, Fresh),
    value: &Value,
) -> Option<Value> {
    if is_state(schema, at) {
        return None;
    }
    let below = |seg: Seg, v: &Value| {
        let node = node.and_then(|n| n.child(&seg));
        config_in(schema, &at.join(seg), (node, fresh), v)
    };
    match value {
        Value::Map(m) => {
            let kept: Vec<_> = m
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), below(Seg::Key(k.clone()), v)?)))
                .collect();
            let keys: &[String] = match schema.find(at) {
                Some(Found::Entry(s)) => match &s.kind {
                    SKind::List { keys, .. } => keys,
                    _ => &[],
                },
                _ => &[],
            };
            // what has state only goes, but not a new entry or an empty container
            let only_keys = kept.iter().all(|(k, _)| keys.contains(k));
            let state = kept.len() < m.len();
            let new = !keys.is_empty() && node.is_some_and(|n| fresh.has(at, n));
            match state && only_keys && !new {
                true => None,
                false => Some(Value::Map(kept)),
            }
        }
        Value::List(l) => {
            let kept: Vec<Value> = l
                .iter()
                .filter_map(|v| match entry(schema, at, v) {
                    Seg::Key(_) => Some(v.clone()),
                    seg => below(seg, v),
                })
                .collect();
            (l.is_empty() || !kept.is_empty()).then_some(Value::List(kept))
        }
        Value::Tagged(tag, v) => {
            let v = config_in(schema, at, (node, fresh), v)?;
            Some(Value::Tagged(tag.clone(), Box::new(v)))
        }
        Value::Scalar(_) => Some(value.clone()),
    }
}

/// The data of a node as a wire value, each text as it is.
pub(super) fn value_of(n: &Node) -> Value {
    match &n.value {
        node::Value::Scalar(s) => Value::Scalar(s.clone()),
        node::Value::Seq(q) => Value::List(q.iter().map(value_of).collect()),
        node::Value::OMap(m) if matches!(n.schema(), Some(Tag::List { .. })) => {
            Value::List(m.values().map(value_of).collect())
        }
        node::Value::Map(m) if matches!(n.schema(), Some(Tag::List { .. })) => {
            Value::List(m.values().map(value_of).collect())
        }
        node::Value::Map(m) => {
            Value::Map(m.iter().map(|(k, v)| (k.clone(), value_of(v))).collect())
        }
        node::Value::OMap(m) => {
            Value::Map(m.iter().map(|(k, v)| (k.clone(), value_of(v))).collect())
        }
    }
}

/// The configuration at `place`.
pub(super) fn config_at(schema: &SchemaSet, root: &Node, place: &Path) -> Option<Value> {
    let mut node = root.at_path(place)?.clone();
    let held = !node.is_empty();
    prune_state(schema, place, &mut node);
    (!(held && node.is_empty())).then(|| value_of(&node))
}
