//! The state of one datastore of the hub.
//!
//! [`Backend`] is what the hub needs from a datastore: write, delete and read data, and mark
//! paths stale. [`ProviderStore`] is the schemaless backend for the write mode `provider`: a
//! `Ydb` tree written by the owners, plus the paths that are marked stale. A backend for the
//! write mode `session` (docs/crates-design.md, step 2) will use the same trait.

use std::collections::BTreeSet;

use super::path::{starts_with, to_string};
use crate::ipc::wire::Value;
use crate::node::Node;
use crate::Ydb;

/// The operations of the hub on the data of one datastore. A path is a list of segments;
/// the empty list is the root.
pub(crate) trait Backend: Send {
    /// Merge `value` at `path`. A write at or above a stale path makes it current.
    fn put(&mut self, path: &[String], value: &Value) -> Result<(), String>;
    /// Delete the node at `path` (the whole tree for the root). A missing node is no error.
    fn delete(&mut self, path: &[String]) -> Result<(), String>;
    /// The content at `path`, if there is any.
    fn get(&mut self, path: &[String]) -> Option<Value>;
    /// Mark `path` and everything below it as stale.
    fn mark_stale(&mut self, path: &[String]);
    /// The stale marks that touch `path`: at or below it, or above it.
    fn stale_marks(&self, path: &[String]) -> Vec<Vec<String>>;
    /// Is `path` at or below a stale mark?
    #[cfg(test)]
    fn is_stale(&self, path: &[String]) -> bool;
}

/// The backend of a schemaless datastore with the write mode `provider`.
pub(crate) struct ProviderStore {
    db: Ydb,
    stale: BTreeSet<Vec<String>>,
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

impl ProviderStore {
    pub(crate) fn new(name: &str) -> ProviderStore {
        ProviderStore {
            db: Ydb::new(name),
            stale: BTreeSet::new(),
        }
    }
}

impl Backend for ProviderStore {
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
    use crate::ipc::hub::path::parse_path;
    use crate::ipc::wire::parse;

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    fn v(s: &str) -> Value {
        parse(s, &Default::default()).unwrap()
    }

    #[test]
    fn a_written_value_can_be_read_back_at_the_path_and_above() {
        let mut s = ProviderStore::new("t");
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
        let mut s = ProviderStore::new("t");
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
        let mut s = ProviderStore::new("t");
        assert!(s.put(&p("/a[b"), &v("1")).is_err());
    }

    #[test]
    fn stale_marks_cover_the_subtree_and_a_write_clears_them() {
        let mut s = ProviderStore::new("t");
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
        let mut s: Box<dyn Backend> = Box::new(ProviderStore::new("t"));
        s.put(&p("/a"), &v("x: 1")).unwrap();
        assert_eq!(s.get(&p("/a/x")).unwrap().as_str(), Some("1"));
        assert!(s.put(&p("/a[b"), &v("1")).is_err());
        s.mark_stale(&p("/a"));
        assert!(s.is_stale(&p("/a/x")));
    }

    #[test]
    fn stale_marks_are_those_at_below_or_above_the_path() {
        let mut s = ProviderStore::new("m");
        s.mark_stale(&p("/a/b"));
        s.mark_stale(&p("/c"));
        for path in ["/a/b", "/a", "/a/b/d"] {
            assert_eq!(s.stale_marks(&p(path)), [p("/a/b")], "{path}");
        }
        assert_eq!(s.stale_marks(&p("/")).len(), 2);
        assert!(s.stale_marks(&p("/a/x")).is_empty());
        assert!(s.stale_marks(&p("/d")).is_empty());
    }
}
