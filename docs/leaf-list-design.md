# The values of a leaf-list

This document tells which values a leaf-list can have, and how a write changes them. The other
rules for a write are in [write-rule-design.md](write-rule-design.md).

## What the standards tell

| Topic | Rule | Source |
|---|---|---|
| configuration | the values must be unique | RFC 7950 §7.7 |
| other data, YANG 1.1 | a value can be there more than one time | RFC 7950 §1.1, RFC 8040 §3.5.3 |
| a module of YANG 1.0 | the values must be unique, also in state | RFC 6020 §7.7 |
| a write in NETCONF | an entry can be created and deleted, but not modified | RFC 7950 §7.7.9 |
| `PUT` and `PATCH` in RESTCONF | they must not change the value of an entry | RFC 8040 §4.5, §4.6 |
| the name of an entry | its value. A position is only for a list without keys. | RFC 7950 §9.13 |
| `ordered-by` | it has no effect on state | RFC 7950 §7.7.7 |

The value of an entry is its name. So a new value is another entry.

## The rules of ydb

A leaf-list is a set, or it can have a value more than one time. The schema tells which:

| Leaf-list | Tag | Values |
|---|---|---|
| configuration, or of a module of YANG 1.0 | `!ydb!leaf-list`, `!ydb!user-leaf-list` | each value one time |
| state, or data of an operation or a notification, in a module of YANG 1.1 | `!ydb!multi-leaf-list` | a value can be there more than one time |

The name of the tag tells what the leaf-list does, not where it is: state of YANG 1.0 is a set, and
a datastore without a schema has no state (owner, 2026-12-26).

The tag goes with the data in a message, as the other tags of a list do. So a local copy without
a schema has the same values as the hub.

### A merge

A merge adds the values that the leaf-list does not have. For state, it compares how many times
each value is there, and adds what is missing. So the same merge two times changes nothing:

```text
[10, 20]      merge [10, 20, 10]   -> [10, 20, 10]
[10, 20, 10]  merge [10, 20, 10]   -> [10, 20, 10]
[10, 20, 10]  merge [10]           -> [10, 20, 10]
```

A `replace` of the leaf-list gives it exactly the written values. In a set, a value that the
written list has two times goes in one time.

### A write at an entry

| Path | Configuration | State of YANG 1.1 |
|---|---|---|
| `/dns[.=v]`, `v` is not there | adds `v` | adds `v` |
| `/dns[.=v]`, `v` is there, with the value `v` or an empty value | no change | no change |
| `/dns[.=v]` or `/dns[1]`, with another value | refused | the entry gets the value |
| `/dns[+]`, or the position after the last one | adds the value, if it is not there | adds the value |

To change a value of the configuration, one edit removes the old value and adds the new one. The
refused write has the error `invalid-value`.

A read and a removal at a position stay for both. They are a convenience of ydb. `[.=v]` names
the first entry with the value `v`.

### The check of the whole tree

`validate()` tells a value that is two times in a set. A tree can have one if the data came before
the schema. RFC 7950 names no error for this. ydb uses `operation-failed`, as for `unique` (§15.1).

### Without a schema

The hub cannot tell configuration from state there. A leaf-list with the tag of a set takes each
write as before: a merge drops a value that is there, and a write at a position can make a value
two times.

## Approaches

- Keep each value that is written, and let only the check of the schema refuse a second one. Then
  a merge of the same state two times makes the list longer. Not used.
- Refuse a write at an entry only if it makes a value two times. Then a client can modify an entry,
  which NETCONF and RESTCONF do not allow. Not used (owner, 2026-12-26).
- A flag in the schema only, without a tag. A local copy has no schema, so it loses values that the
  hub has. Not used.

## Remaining work

- Without a schema, a write at a position can make a value two times in a leaf-list with the tag
  of a set.
- The hub does not send a leaf-list that can repeat a value in parts, because a merge of a part
  counts only the values of that part. So such a leaf-list must fit in one message
  (`max_frame`).
