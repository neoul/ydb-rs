//! What an edit of several entries must note to take its changes back: only the part of the
//! tree that one entry can change, not the whole tree.
//!
//! A datastore without a schema keeps its mappings sorted, so a child that is put back by
//! its key is where it was. A sequence, or a path that the walk cannot follow, is noted
//! as a whole.

use std::collections::BTreeMap;

use super::path::to_string;
use super::times::{self, Stamp};
use crate::names::local_name;
use crate::node::{Node, Value};
use crate::path::{Path, Seg};

/// The state of one place of the tree before an entry changed it.
#[derive(Clone)]
pub(super) struct Undo {
    /// The mapping keys from the root to the place. Empty for the root.
    at: Vec<String>,
    /// What was there; `None` if nothing was.
    old: Option<Node>,
    /// The position in an ordered mapping (a list with a schema), if the place is there.
    index: Option<usize>,
    /// The time of the node above the place, which changes when the place goes away.
    above: u64,
}

/// The node at `at`, the mapping keys from the root, and its path. An edit can store a node
/// again under its name with or without the module.
fn node_at<'n>(root: &'n mut Node, at: &[String]) -> Option<(&'n mut Node, Path)> {
    let (mut node, mut path) = (root, Path::root());
    for name in at {
        let name = node.resolve_key(name)?.to_owned();
        path = path.join(times::step(node, &name));
        node = match &mut node.value {
            Value::Map(m) => m.get_mut(&name)?,
            Value::OMap(m) => m.get_mut(&name)?,
            _ => return None,
        };
    }
    Some((node, path))
}

/// If a list whose order the user gives has the place of `note` at another position now.
fn moved(root: &mut Node, note: &Undo) -> bool {
    let (Some(index), Some((last, parents))) = (note.index, note.at.split_last()) else {
        return false;
    };
    match node_at(root, parents) {
        Some((above, _)) if times::user_ordered(above) => match &above.value {
            Value::OMap(m) => m.get_index_of(last).is_some_and(|now| now != index),
            _ => false,
        },
        _ => false,
    }
}

/// Set the times of the nodes that an edit changed. `notes` are those of the edit, and `root`
/// is the tree after it (docs/node-metadata-design.md).
pub(super) fn stamp_places(notes: &[Undo], root: &mut Node, stamp: Stamp) {
    // the first note of each place, by its names without the modules
    let mut first: BTreeMap<Vec<&str>, &[String]> = BTreeMap::new();
    let mut places = Vec::new();
    // The notes of two entries are for one place: only all the notes together give the tree
    // before the edit.
    let mut mixed = false;
    for note in notes {
        let at = note.at.as_slice();
        let short: Vec<&str> = at.iter().map(|k| local_name(k).unwrap_or(k)).collect();
        let above = (0..=at.len()).find_map(|len| Some((len, *first.get(&short[..len])?)));
        if let Some((len, above)) = above {
            // the same place with another form of its name can be another node
            mixed |= above != &at[..len];
            continue;
        }
        let below = first.range(short.clone()..).next();
        mixed |= below.is_some_and(|(below, _)| below.starts_with(&short)) || moved(root, note);
        first.insert(short, at);
        places.push(note);
    }
    if mixed {
        let mut before = root.clone();
        for note in notes.iter().rev() {
            note.clone().restore(&mut before);
        }
        return stamp.node(&Path::root(), Some(&before), root);
    }
    for note in places {
        if let Some((new, path)) = node_at(root, &note.at) {
            stamp.node(&path, note.old.as_ref(), new);
        } else if let (Some(_), Some((last, parents))) = (&note.old, note.at.split_last()) {
            if let Some((above, path)) = node_at(root, parents) {
                stamp.gone(&path, above, last);
            }
        }
    }
}

/// The key under which `node` stores the child that `seg` names, if `node` is a mapping
/// and `seg` names one child of it.
fn key_of(node: &Node, seg: &Seg) -> Option<String> {
    if !matches!(node.value, Value::Map(_) | Value::OMap(_)) {
        return None;
    }
    match seg {
        // an entry of a YANG list is stored under its key values
        Seg::Keys(_) => node.list_internal_key(seg),
        Seg::Key(k) if node.schema().is_none() => Some(node.resolve_key(k).unwrap_or(k).to_owned()),
        _ => None,
    }
}

impl Undo {
    /// Note what an edit at `path` can change. That is the node at the path, or the first
    /// node of the path that is missing, or the last node that the walk can follow.
    pub(super) fn note(root: &Node, path: &[String]) -> Undo {
        let whole = |at: Vec<String>, node: &Node, above: u64| Undo {
            at,
            old: Some(node.clone()),
            index: None,
            above,
        };
        let mut above = 0;
        let mut at = Vec::new();
        let mut node = root;
        let mut index = None;
        if path.is_empty() {
            return whole(at, node, above);
        }
        let Ok(parsed) = Path::parse(&to_string(path)) else {
            return whole(at, node, above);
        };
        for seg in parsed.segments() {
            let Some(key) = key_of(node, seg) else {
                return whole(at, node, above);
            };
            let (child, position) = match &node.value {
                Value::Map(m) => (m.get(&key), None),
                Value::OMap(m) => (m.get(&key), m.get_index_of(&key)),
                _ => return whole(at, node, above),
            };
            at.push(key);
            above = node.modified;
            index = position;
            match child {
                Some(c) => node = c,
                None => {
                    return Undo {
                        at,
                        old: None,
                        index,
                        above,
                    }
                }
            }
        }
        Undo {
            index,
            ..whole(at, node, above)
        }
    }

    /// Put the noted place back as it was.
    pub(super) fn restore(self, root: &mut Node) {
        let Some((last, parents)) = self.at.split_last() else {
            if let Some(old) = self.old {
                *root = old;
            }
            return;
        };
        let Some((node, _)) = node_at(root, parents) else {
            return;
        };
        node.modified = self.above;
        // the edit can have stored the node with the other form of its name
        if let Some(now) = node.resolve_key(last).filter(|now| now != last) {
            let now = now.to_owned();
            match &mut node.value {
                Value::Map(m) => m.remove(&now),
                Value::OMap(m) => m.shift_remove(&now),
                _ => None,
            };
        }
        match (&mut node.value, self.old) {
            (Value::Map(m), Some(old)) => {
                m.insert(last.clone(), old);
            }
            (Value::Map(m), None) => {
                m.remove(last);
            }
            (Value::OMap(m), Some(old)) => {
                // back to where it was, also if the entry is there under another position
                m.shift_remove(last);
                let at = self.index.unwrap_or(m.len()).min(m.len());
                m.shift_insert(at, last.clone(), old);
            }
            (Value::OMap(m), None) => {
                m.shift_remove(last);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::path::parse_path;
    use super::super::store::{node_of, Backend, EditError, Entry, TreeStore};
    use super::*;
    use crate::ipc::op::EditKind;
    use crate::ipc::wire::parse;
    use crate::Ydb;

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    fn v(s: &str) -> crate::ipc::wire::Value {
        parse(s, &Default::default()).unwrap()
    }

    fn tree() -> Ydb {
        let mut db = Ydb::new("u");
        let data = "sys: {name: r1, fan: {speed: 1}, modes: [a, b, c]}\nif: {eth0: {mtu: 1}, eth1: {mtu: 2}}\n";
        db.put("/", node_of(&v(data))).unwrap();
        db.put("/peers/peer[name=a]", node_of(&v("cost: 1")))
            .unwrap();
        db.put("/peers/peer[name=b]", node_of(&v("cost: 2")))
            .unwrap();
        db
    }

    fn merge(path: &str, yaml: &str) -> Entry {
        (EditKind::Merge, p(path), Some(v(yaml)))
    }

    fn of(kind: EditKind, path: &str, yaml: Option<&str>) -> Entry {
        (kind, p(path), yaml.map(v))
    }

    /// Each edit is followed by an entry that fails: the tree must be as it was, the
    /// order of sequences included.
    #[test]
    fn a_failed_edit_leaves_the_tree_as_it_was() {
        let fail = || of(EditKind::Delete, "/no/such/node", None);
        let cases: Vec<Vec<Entry>> = vec![
            vec![merge("/sys/name", "r2")],
            vec![merge("/sys/fan", "{speed: 9, mode: x}")],
            vec![merge("/new/deep/er", "1")],
            vec![merge("/sys/name/below-a-scalar", "1")],
            vec![merge("/sys/modes", "[d]")],
            vec![of(EditKind::Delete, "/sys/modes[0]", None)],
            vec![of(EditKind::Delete, "/if/eth0", None)],
            vec![of(EditKind::Replace, "/sys", Some("{name: z}"))],
            vec![merge("/peers/peer[name=a]/cost", "7")],
            vec![of(EditKind::Delete, "/peers/peer[name=a]", None)],
            vec![merge("/peers/peer[name=c]", "cost: 3")],
            vec![merge("/", "{other: 1, sys: {name: q}}")],
            vec![of(EditKind::Delete, "/", None)],
            // later entries work on what earlier ones made
            vec![
                merge("/a/b", "1"),
                merge("/a/c", "2"),
                of(EditKind::Delete, "/a/b", None),
                of(EditKind::Replace, "/a", Some("5")),
                of(EditKind::Remove, "/if", None),
                merge("/if/eth9", "{mtu: 9}"),
            ],
        ];
        for mut entries in cases {
            let mut s = TreeStore::with(tree());
            let before = s.tree().to_yaml();
            let name = format!("{entries:?}");
            entries.push(fail());
            assert!(
                matches!(s.edit(&entries), Err(EditError::Missing(_))),
                "{name}: {:?}",
                s.edit(&entries)
            );
            assert_eq!(s.tree().to_yaml(), before, "{name}");
            // and without the failing entry the edit does change the tree
            entries.pop();
            s.edit(&entries).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_ne!(s.tree().to_yaml(), before, "{name}");
        }
    }

    #[test]
    fn only_the_place_that_can_change_is_noted() {
        let db = tree();
        let u = Undo::note(db.root(), &p("/if/eth0/mtu"));
        assert_eq!(u.at, ["if", "eth0", "mtu"]);
        // the first missing node
        let u = Undo::note(db.root(), &p("/if/eth7/mtu"));
        assert_eq!(
            (u.at.as_slice(), u.old.is_none()),
            (&["if".to_owned(), "eth7".to_owned()][..], true)
        );
        // a sequence is noted as a whole
        let u = Undo::note(db.root(), &p("/sys/modes[1]"));
        assert_eq!(u.at, ["sys", "modes"]);
        // the root
        assert!(Undo::note(db.root(), &[]).at.is_empty());
    }
}
