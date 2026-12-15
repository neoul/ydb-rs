//! The parts of a payload that is too large for one message (docs/ipc-design.md, "Content
//! in parts").
//!
//! Each part has the form of the whole payload, with only some of its content. A peer that
//! merges the parts in their order has the data of the whole payload:
//!
//! - a mapping is split between its members,
//! - a sequence is split between its items, because a merge adds the items of a sequence at
//!   the end,
//! - an entry of a list with keys is split between its members, and each part has the key
//!   leaves. The tag of the list names the keys.
//!
//! A scalar and an item of a sequence without keys have no parts.

use std::sync::Arc;

use crate::ipc::wire::Value;
use crate::yang::Schema;

/// About the number of bytes of `v` in a message, `depth` levels below the top.
fn weight(v: &Value, depth: usize) -> usize {
    let line = 2 * depth + 3;
    match v {
        Value::Scalar(s) => s.len() + 3,
        Value::List(l) => 3 + l.iter().map(|i| line + weight(i, depth + 1)).sum::<usize>(),
        Value::Map(m) => {
            let members = m.iter().map(|(k, c)| line + k.len() + weight(c, depth + 1));
            3 + members.sum::<usize>()
        }
        Value::Tagged(tag, inner) => tag.len() + 1 + weight(inner, depth),
    }
}

/// Groups of `members` in their order. Each group weighs `budget` at the most, if its
/// members let it. `open` gives the parts of a member that is too large. Each of them is a
/// group.
fn pack<T: Clone>(
    members: &[T],
    budget: usize,
    weigh: impl Fn(&T) -> usize,
    open: impl Fn(&T) -> Vec<T>,
) -> Vec<Vec<T>> {
    let mut groups = Vec::new();
    let mut group = Vec::new();
    let mut used = 0;
    for member in members {
        let w = weigh(member);
        if w > budget || used + w > budget {
            if !group.is_empty() {
                groups.push(std::mem::take(&mut group));
            }
            used = 0;
        }
        if w > budget {
            groups.extend(open(member).into_iter().map(|part| vec![part]));
        } else {
            group.push(member.clone());
            used += w;
        }
    }
    if !group.is_empty() {
        groups.push(group);
    }
    groups
}

/// The parts of the entry `entry` of a list with the keys `keys`. Each part has the key
/// leaves. An entry without all its keys has no parts.
fn entry_parts(entry: &Value, keys: &[String], budget: usize, depth: usize) -> Vec<Value> {
    let Value::Map(members) = entry else {
        return vec![entry.clone()];
    };
    let is_key = |name: &String| keys.contains(name);
    let (key_leaves, rest): (Vec<_>, Vec<_>) =
        members.iter().cloned().partition(|(name, _)| is_key(name));
    if key_leaves.len() != keys.len() || rest.is_empty() {
        return vec![entry.clone()];
    }
    let used = weight(&Value::Map(key_leaves.clone()), depth);
    parts(&Value::Map(rest), budget.saturating_sub(used), depth)
        .into_iter()
        .map(|part| match part {
            Value::Map(rest) => Value::Map(key_leaves.iter().cloned().chain(rest).collect()),
            other => other,
        })
        .collect()
}

fn parts(v: &Value, budget: usize, depth: usize) -> Vec<Value> {
    if weight(v, depth) <= budget {
        return vec![v.clone()];
    }
    let below = depth + 1;
    match v {
        Value::Map(m) if !m.is_empty() => {
            let weigh = |(k, c): &(String, Value)| k.len() + weight(c, below);
            let open = |(k, c): &(String, Value)| {
                let room = budget.saturating_sub(k.len());
                let parts = parts(c, room, below).into_iter();
                parts.map(|part| (k.clone(), part)).collect()
            };
            let groups = pack(m, budget, weigh, open).into_iter();
            groups.map(Value::Map).collect()
        }
        Value::List(l) if !l.is_empty() => {
            // An item has no keys, so a second part of it is a second item.
            let whole = |item: &Value| vec![item.clone()];
            let groups = pack(l, budget, |item| weight(item, below), whole).into_iter();
            groups.map(Value::List).collect()
        }
        Value::Tagged(tag, inner) => {
            let again = |part| Value::Tagged(tag.clone(), Box::new(part));
            let room = budget.saturating_sub(tag.len());
            match (Schema::from_tag(tag), &**inner) {
                (Some(Schema::List { keys, .. }), Value::List(entries)) if !entries.is_empty() => {
                    let weigh = |entry: &Value| weight(entry, below);
                    let open = |entry: &Value| entry_parts(entry, &keys, room, below);
                    let groups = pack(entries, room, weigh, open).into_iter();
                    groups.map(|g| again(Value::List(g))).collect()
                }
                _ => parts(inner, room, depth).into_iter().map(again).collect(),
            }
        }
        _ => vec![v.clone()],
    }
}

/// The parts of `v`, in the order in which a peer merges them. A part weighs about `budget`
/// bytes at the most, if the value has parts that small. A value that is small enough is
/// its one part.
pub(super) fn split(v: &Value, budget: usize) -> Vec<Value> {
    parts(v, budget, 0)
}

/// The size of a part, if the largest message of the connection is not smaller. The value
/// is not measured.
pub(super) const PART_SIZE: usize = 1024 * 1024;

/// Put the messages of the parts of `v` into `out`. `message` makes the message of a part.
/// A part whose message is larger than `limit` is split again with half the budget.
pub(super) fn fit(
    message: &dyn Fn(&Value) -> Arc<[u8]>,
    v: &Value,
    budget: usize,
    limit: usize,
    out: &mut Vec<Arc<[u8]>>,
) {
    for part in split(v, budget) {
        let bytes = message(&part);
        if bytes.len() > limit && budget > 0 {
            fit(message, &part, budget / 2, limit, out);
        } else {
            out.push(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::wire::{emit, parse, Limits};

    fn v(text: &str) -> Value {
        let text = format!("%TAG !ydb! {}\n---\n{text}", crate::yaml::YDB_PREFIX);
        parse(&text, &Limits::default().with_tags()).unwrap()
    }

    fn texts(parts: &[Value]) -> Vec<String> {
        parts.iter().map(emit).collect()
    }

    #[test]
    fn a_value_that_is_small_enough_is_its_one_part() {
        let whole = v("{a: 1, b: {c: [x, y]}}");
        assert_eq!(split(&whole, 1000), [whole]);
    }

    #[test]
    fn a_mapping_is_split_between_its_members_and_keeps_the_levels_above() {
        let whole = v("{a: {b: {k1: v1, k2: v2, k3: v3}}, z: 1}");
        let parts = split(&whole, 1);
        let want = [
            "{a: {b: {k1: v1}}}",
            "{a: {b: {k2: v2}}}",
            "{a: {b: {k3: v3}}}",
            "{z: 1}",
        ];
        assert_eq!(parts, want.map(v));
    }

    #[test]
    fn the_members_that_fit_together_are_in_one_part() {
        let whole = v("{k1: v1, k2: v2, k3: v3, k4: v4, k5: v5}");
        let one = weight(&v("{k1: v1}"), 0);
        let parts = split(&whole, 2 * one);
        assert!(parts.len() < 5 && parts.len() > 1, "{:?}", texts(&parts));
        let members = |p: &Value| match p {
            Value::Map(m) => m.clone(),
            other => panic!("{other:?}"),
        };
        let all: Vec<_> = parts.iter().flat_map(members).collect();
        assert_eq!(Value::Map(all), whole);
    }

    #[test]
    fn a_sequence_is_split_between_its_items_and_an_item_has_no_parts() {
        let whole = v("{s: [x, x, {a: 1, b: 2}, y]}");
        let parts = split(&whole, 1);
        let want = ["{s: [x]}", "{s: [x]}", "{s: [{a: 1, b: 2}]}", "{s: [y]}"];
        assert_eq!(parts, want.map(v));
    }

    #[test]
    fn each_part_of_a_list_entry_has_the_key_leaves_and_the_tag() {
        let whole = v("{if: !ydb!list:name [{name: e0, mtu: 1, up: yes}, {name: e1}]}");
        let parts = split(&whole, 1);
        let want = [
            "{if: !ydb!list:name [{name: e0, mtu: 1}]}",
            "{if: !ydb!list:name [{name: e0, up: yes}]}",
            "{if: !ydb!list:name [{name: e1}]}",
        ];
        assert_eq!(parts, want.map(v));
    }

    #[test]
    fn a_list_in_a_list_has_the_keys_of_each_level() {
        let whole =
            v("{if: !ydb!list:name [{name: e0, addr: !ydb!list:ip [{ip: a, len: 8, x: 1}]}]}");
        let parts = split(&whole, 1);
        let want = [
            "{if: !ydb!list:name [{name: e0, addr: !ydb!list:ip [{ip: a, len: 8}]}]}",
            "{if: !ydb!list:name [{name: e0, addr: !ydb!list:ip [{ip: a, x: 1}]}]}",
        ];
        assert_eq!(parts, want.map(v));
    }

    #[test]
    fn a_leaf_list_is_split_between_its_values() {
        let whole = v("{tag: !ydb!leaf-list [a, b]}");
        let parts = split(&whole, 1);
        let want = ["{tag: !ydb!leaf-list [a]}", "{tag: !ydb!leaf-list [b]}"];
        assert_eq!(parts, want.map(v));
    }

    #[test]
    fn a_value_without_parts_stays_whole_when_it_is_too_large() {
        for text in [
            "long-text",
            "{}",
            "[]",
            "{a: {}}",
            "{a: []}",
            "{if: !ydb!list:name []}",
            // an entry without its key cannot be found again
            "{if: !ydb!list:name [{mtu: 1, up: yes}]}",
            // an entry that has only its keys
            "{r: !ydb!list:dst;via [{dst: a, via: b}]}",
        ] {
            let whole = v(text);
            assert_eq!(split(&whole, 0), [whole], "{text}");
        }
    }
}
