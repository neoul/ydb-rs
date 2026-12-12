//! What an edit of several entries must note to take its changes back: only the part of the
//! tree that one entry can change, not the whole tree.
//!
//! A datastore without a schema keeps its mappings sorted, so a child that is put back by
//! its key is where it was. A sequence, or a path that the walk cannot follow, is noted
//! as a whole.

use super::path::to_string;
use crate::node::{Node, Value};
use crate::path::{Path, Seg};

/// The state of one place of the tree before an entry changed it.
pub(super) struct Undo {
    /// The mapping keys from the root to the place. Empty for the root.
    at: Vec<String>,
    /// What was there; `None` if nothing was.
    old: Option<Node>,
}

/// The key under which `node` stores the child that `seg` names, if `node` is a mapping
/// and `seg` names one child of it.
fn key_of(node: &Node, seg: &Seg) -> Option<String> {
    if !matches!(node.value, Value::Map(_)) {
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
        let whole = |at: Vec<String>, node: &Node| Undo {
            at,
            old: Some(node.clone()),
        };
        let mut at = Vec::new();
        let mut node = root;
        if path.is_empty() {
            return whole(at, node);
        }
        let Ok(parsed) = Path::parse(&to_string(path)) else {
            return whole(at, node);
        };
        for seg in parsed.segments() {
            let Some(key) = key_of(node, seg) else {
                return whole(at, node);
            };
            let Value::Map(m) = &node.value else {
                return whole(at, node);
            };
            let child = m.get(&key);
            at.push(key);
            match child {
                Some(c) => node = c,
                None => return Undo { at, old: None },
            }
        }
        whole(at, node)
    }

    /// Put the noted place back as it was.
    pub(super) fn restore(self, root: &mut Node) {
        let Some((last, parents)) = self.at.split_last() else {
            if let Some(old) = self.old {
                *root = old;
            }
            return;
        };
        let mut node = root;
        for k in parents {
            let Value::Map(m) = &mut node.value else {
                return;
            };
            let Some(child) = m.get_mut(k) else { return };
            node = child;
        }
        if let Value::Map(m) = &mut node.value {
            match self.old {
                Some(old) => m.insert(last.clone(), old),
                None => m.remove(last),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::path::parse_path;
    use super::super::store::{node_of, Backend, EditError, Entry, OwnerStore};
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
            let mut s = OwnerStore::with(tree());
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
