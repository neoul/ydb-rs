//! The time of the last change of each node (docs/node-metadata-design.md).

use super::config::is_state;
use crate::node::{Node, Value};
use crate::path::{Path, Seg};
use crate::schema::SchemaSet;
use crate::yang::{self, Schema};

#[cfg(test)]
thread_local! {
    /// The time that a test sets for the hub on its thread.
    pub(super) static CLOCK: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The clock of the hub: milliseconds since 1970-01-01 UTC.
pub(super) fn now() -> u64 {
    #[cfg(test)]
    if let Some(ms) = CLOCK.get() {
        return ms;
    }
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

/// The place of a node in the tree before a change.
enum Place<'a> {
    /// The path of a node.
    At(&'a Path),
    /// The member of a mapping with this name.
    Below(&'a Place<'a>, &'a Node, &'a str),
}

impl Place<'_> {
    fn path(&self) -> Path {
        match self {
            Place::At(path) => (*path).clone(),
            Place::Below(above, node, name) => above.path().join(step(node, name)),
        }
    }
}

/// The step from the mapping `node` to its member `name`.
pub(super) fn step(node: &Node, name: &str) -> Seg {
    match yang::list_keys(node) {
        Some((_, keys, _)) => yang::entry_seg(&keys, name),
        None => Seg::Key(name.to_owned()),
    }
}

/// Sets the times of the nodes that a change made different.
#[derive(Clone, Copy)]
pub(super) struct Stamp<'a> {
    pub schema: Option<&'a SchemaSet>,
    /// The time of the change.
    pub now: u64,
}

impl Stamp<'_> {
    /// Set the time of `new`, the node at `path`, and of each node below it. `old` is the same
    /// place before the change. What did not change keeps its time.
    pub(super) fn node(&self, path: &Path, old: Option<&Node>, new: &mut Node) {
        self.place(&Place::At(path), old, new);
    }

    /// The member `name` of `node`, which is at `path`, went away.
    pub(super) fn gone(&self, path: &Path, node: &mut Node, name: &str) {
        if self.counts(&Place::At(path), node, name) {
            node.modified = self.now;
        }
    }

    fn place(&self, at: &Place, old: Option<&Node>, new: &mut Node) {
        let same = old.is_some_and(|old| match (&old.value, &new.value) {
            (Value::Map(_) | Value::OMap(_), Value::Map(_) | Value::OMap(_)) => {
                self.keeps_members(at, old, new)
            }
            // the entries of a sequence have no lasting name, so it is one node
            _ => old == new,
        });
        new.modified = match old {
            Some(old) if same => old.modified,
            _ => self.now,
        };
        let below = |(name, child): (&String, &mut Node)| match old {
            Some(old) => self.place(&Place::Below(at, old, name), old.get(name), child),
            None => self.place(at, None, child),
        };
        match &mut new.value {
            Value::Map(m) => m.iter_mut().for_each(below),
            Value::OMap(m) => m.iter_mut().for_each(below),
            _ => {}
        }
    }

    /// If `new` has each member of the mapping `old`, in the same order if a user gives the
    /// order.
    fn keeps_members(&self, at: &Place, old: &Node, new: &Node) -> bool {
        let kept = |name: &&String| new.get(name).is_some();
        if user_ordered(new) {
            let there = names(new).filter(|name| old.get(name).is_some());
            if !names(old).filter(kept).eq(there) {
                return false;
            }
        }
        let mut gone = names(old).filter(|name| !kept(name));
        !gone.any(|name| self.counts(at, old, name))
    }

    /// If `node` gets a new time because its member `name` went away. State that goes away
    /// changes no configuration (RFC 8040 §3.5.1).
    fn counts(&self, at: &Place, node: &Node, name: &str) -> bool {
        self.schema.is_none_or(|schema| {
            let path = at.path();
            is_state(schema, &path) || !is_state(schema, &path.join(step(node, name)))
        })
    }
}

fn names(node: &Node) -> Box<dyn Iterator<Item = &String> + '_> {
    match &node.value {
        Value::Map(m) => Box::new(m.keys()),
        Value::OMap(m) => Box::new(m.keys()),
        _ => Box::new(std::iter::empty()),
    }
}

/// If `node` is a list whose order the user gives.
pub(super) fn user_ordered(node: &Node) -> bool {
    matches!(
        node.schema(),
        Some(Schema::List {
            user_ordered: true,
            ..
        })
    )
}
