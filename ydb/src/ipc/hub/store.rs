//! The state of one datastore of the hub.
//!
//! [`Backend`] is what the hub needs from a datastore: write, delete and read data, and mark
//! paths stale. [`TreeStore`] is the schemaless backend for both write permissions: a `Ydb`
//! tree, plus the paths that are marked stale (only an `owner` datastore has such paths). A
//! backend with a schema (docs/crates-design.md, step 2) will use the same trait.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::path::{parse_path, starts_with, to_string};
use super::undo::Undo;
use crate::ipc::op::EditKind;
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
}

/// Why an edit was not applied.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditError {
    /// `create` found data at the path.
    Exists(String),
    /// `delete` found no data at the path.
    Missing(String),
    /// The tree does not accept the path or the value.
    Bad(String),
    /// The schema of the datastore does not permit the result.
    Invalid(String),
}

/// One entry of an edit: what to do, where, and the value.
pub(crate) type Entry = (EditKind, Vec<String>, Option<Value>);

/// The operations of the hub on the data of one datastore. A path is a list of segments;
/// the empty list is the root.
pub(crate) trait Backend: Send {
    /// Merge `value` at `path`. A write at or above a stale path makes it current.
    fn put(&mut self, path: &[String], value: &Value) -> Result<(), String>;
    /// Delete the node at `path` (the whole tree for the root). A missing node is no error.
    fn delete(&mut self, path: &[String]) -> Result<(), String>;
    /// The content at `path`, if there is any.
    fn get(&mut self, path: &[String]) -> Option<Value>;
    /// Apply all the entries in their order, or none of them.
    fn edit(&mut self, entries: &[Entry]) -> Result<Vec<Done>, EditError>;
    /// Mark `path` and everything below it as stale.
    fn mark_stale(&mut self, path: &[String]);
    /// The stale marks that touch `path`: at or below it, or above it.
    fn stale_marks(&self, path: &[String]) -> Vec<Vec<String>>;
    /// Is `path` at or below a stale mark?
    #[cfg(test)]
    fn is_stale(&self, path: &[String]) -> bool;
}

/// The backend of a schemaless datastore.
pub(crate) struct TreeStore {
    db: Ydb,
    stale: BTreeSet<Vec<String>>,
    checks: Checks,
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
    }
}

fn value_of_json(j: &serde_json::Value) -> Value {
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
        }
    }

    #[cfg(test)]
    pub(super) fn tree(&self) -> &Node {
        self.db.root()
    }

    fn apply(
        &mut self,
        entries: &[Entry],
        mut undo: Option<&mut Vec<Undo>>,
    ) -> Result<Vec<Done>, EditError> {
        let mut done = Vec::new();
        for (kind, path, value) in entries {
            let there = self.get(path).is_some();
            match kind {
                EditKind::Create if there => return Err(EditError::Exists(to_string(path))),
                EditKind::Delete if !there => return Err(EditError::Missing(to_string(path))),
                EditKind::Remove if !there => continue,
                _ => {}
            }
            if let Some(u) = undo.as_deref_mut() {
                u.push(Undo::note(self.db.root(), path));
            }
            if matches!(kind, EditKind::Delete | EditKind::Remove)
                || (*kind == EditKind::Replace && there)
            {
                if *kind != EditKind::Replace {
                    self.keeps_keys(path)?;
                }
                self.delete(path).map_err(EditError::Bad)?;
                done.push(Done {
                    path: path.clone(),
                    delete: true,
                    payload: None,
                });
            }
            if let (true, Some(v)) = (kind.has_payload(), value) {
                self.put(path, v).map_err(EditError::Bad)?;
                done.push(Done {
                    path: path.clone(),
                    delete: false,
                    payload: Some(v.clone()),
                });
            }
        }
        Ok(done)
    }

    pub(crate) fn new(name: &str) -> TreeStore {
        TreeStore {
            db: Ydb::new(name),
            stale: BTreeSet::new(),
            checks: Checks::None,
        }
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
    fn keeps_keys(&self, path: &[String]) -> Result<(), EditError> {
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
                    format!("`{}` is a key of its list entry", to_string(path)),
                )),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// After the entries: the deletes of §8.2, then every constraint.
    fn check_all(&mut self, before: Option<&Node>, done: &mut Vec<Done>) -> Result<(), EditError> {
        if let Some(before) = before {
            let gone =
                settle(&mut self.db, before).map_err(|e| EditError::Invalid(e.to_string()))?;
            for p in gone {
                let path = parse_path(&p.to_slash()).map_err(EditError::Bad)?;
                self.stale.retain(|s| !starts_with(s, &path));
                done.push(Done {
                    path,
                    delete: true,
                    payload: None,
                });
            }
        }
        match self.db.validate().first() {
            Some(issue) => Err(EditError::Invalid(issue.to_string())),
            None => Ok(()),
        }
    }
}

impl Backend for TreeStore {
    fn edit(&mut self, entries: &[Entry]) -> Result<Vec<Done>, EditError> {
        // One merge, create, delete or remove changes the tree once or not at all.
        // More than that can fail half way, so note what each entry can change.
        // With `full`, the check after the entries can fail too. The deletes of §8.2 can
        // change places that no entry names, so then the whole tree is kept.
        let full = matches!(self.checks, Checks::Full { .. });
        let copy =
            matches!(self.checks, Checks::Full { settles: true }).then(|| self.db.root().clone());
        let many = full || entries.len() > 1 || entries.iter().any(|e| e.0 == EditKind::Replace);
        let stale = many.then(|| self.stale.clone());
        let mut undo = Vec::new();
        let notes = (many && copy.is_none()).then_some(&mut undo);
        let mut r = self.apply(entries, notes);
        if full {
            r = r.and_then(|mut done| {
                self.check_all(copy.as_ref(), &mut done)?;
                Ok(done)
            });
        }
        if let (Err(_), Some(stale)) = (&r, stale) {
            match copy {
                Some(root) => *self.db.root_mut() = root,
                // the latest first: an earlier note saw the tree before the later entries
                None => {
                    for u in undo.into_iter().rev() {
                        u.restore(self.db.root_mut());
                    }
                }
            }
            self.stale = stale;
        }
        // what a schema refuses is `invalid`, not a bad request
        match r {
            Err(EditError::Bad(m)) if self.checks != Checks::None => Err(EditError::Invalid(m)),
            r => r,
        }
    }

    /// Merge `value` at `path`; a write above stale paths makes them current.
    fn put(&mut self, path: &[String], value: &Value) -> Result<(), String> {
        let node = node_of(value);
        if path.is_empty() {
            self.db.put("/", node).map_err(|e| e.to_string())?;
        } else {
            self.db
                .put(&to_string(path), node)
                .map_err(|e| e.to_string())?;
        }
        self.stale.retain(|s| !starts_with(s, path));
        Ok(())
    }

    /// Delete the node at `path` (the whole tree for the root).
    fn delete(&mut self, path: &[String]) -> Result<(), String> {
        if path.is_empty() {
            self.db.clear();
        } else {
            self.db
                .remove(&to_string(path))
                .map_err(|e| e.to_string())?;
        }
        self.stale.retain(|s| !starts_with(s, path));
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

    fn mark_stale(&mut self, path: &[String]) {
        self.stale.insert(path.to_vec());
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
        assert!(s.put(&p("/a[b"), &v("1")).is_err());
    }

    #[test]
    fn stale_marks_cover_the_subtree_and_a_write_clears_them() {
        let mut s = TreeStore::new("t");
        s.put(&p("/a/b"), &v("1")).unwrap();
        s.mark_stale(&p("/a"));
        assert!(s.is_stale(&p("/a")));
        assert!(s.is_stale(&p("/a/b")));
        assert!(!s.is_stale(&p("/c")));
        // a write below the mark does not make the rest of the subtree current
        s.put(&p("/a/b"), &v("2")).unwrap();
        assert!(s.is_stale(&p("/a/b")));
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
        assert!(s.put(&p("/a[b"), &v("1")).is_err());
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
            let create = (EditKind::Merge, p("/ports/new"), Some(v("1")));
            let gone = (EditKind::Remove, p("/ports/new"), None);
            let cases: [(&str, Vec<Entry>); 4] = [
                ("1 merge", vec![set(0)]),
                ("2 merges", vec![set(0), set(1)]),
                ("1 replace", vec![replace]),
                ("new key", vec![create, gone]),
            ];
            for (name, edit) in cases {
                let rounds = 50;
                let t = Instant::now();
                for _ in 0..rounds {
                    s.edit(&edit).unwrap();
                }
                println!(
                    "{entries:>7} entries, {name:<9}: {:?}",
                    t.elapsed() / rounds
                );
            }
        }
    }
}
