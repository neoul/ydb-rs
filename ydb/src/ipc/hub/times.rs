//! The time of the last change of each node (docs/node-metadata-design.md).

use crate::node::{Node, Value};
use crate::yang::Schema;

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

/// Set the time of `new` and of each node below it. `old` is the same place before the
/// change. What did not change keeps its time, and the rest gets `now`.
pub(super) fn stamp(old: Option<&Node>, new: &mut Node, now: u64) {
    let same = old.is_some_and(|old| match (&old.value, &new.value) {
        (Value::Map(_) | Value::OMap(_), Value::Map(_) | Value::OMap(_)) => keeps_members(old, new),
        // the entries of a sequence have no lasting name, so it is one node
        _ => old == new,
    });
    new.modified = match old {
        Some(old) if same => old.modified,
        _ => now,
    };
    let below = |(name, child): (&String, &mut Node)| {
        stamp(old.and_then(|old| old.get(name)), child, now);
    };
    match &mut new.value {
        Value::Map(m) => m.iter_mut().for_each(below),
        Value::OMap(m) => m.iter_mut().for_each(below),
        _ => {}
    }
}

/// If each member of the mapping `old` is in `new`, in the same order if a user gives the
/// order.
fn keeps_members(old: &Node, new: &Node) -> bool {
    fn names(node: &Node) -> Box<dyn Iterator<Item = &String> + '_> {
        match &node.value {
            Value::Map(m) => Box::new(m.keys()),
            Value::OMap(m) => Box::new(m.keys()),
            _ => Box::new(std::iter::empty()),
        }
    }
    let ordered = matches!(
        new.schema(),
        Some(Schema::List {
            user_ordered: true,
            ..
        })
    );
    match ordered {
        true => names(old).eq(names(new).filter(|name| old.get(name).is_some())),
        false => names(old).all(|name| new.get(name).is_some()),
    }
}
