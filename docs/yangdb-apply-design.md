# Yangdb::apply: edit operations for NETCONF and gNMI

Status: built (2026-12-12): `Yangdb::apply`, `Edit`, `EditOp`, the errors `DataExists` and `DataMissing`. Tests: `ydb/tests/yangdb_apply.rs`.

`Yangdb::edit` merges one YAML text at one path, and `Yangdb::remove` does not fail when the
node is missing. NETCONF `<edit-config>` and gNMI `Set` need more. This document defines one
function, `Yangdb::apply`, that both protocols use through the command provider
([architecture.md](architecture.md), section 4.3).

## What the standards say

Read: RFC 6241 §7.2 (`<edit-config>`), RFC 7950 §8.2 and §8.3 to §8.3.3, §7.7.7, §7.7.9, §7.8.6
and §15.7 (`insert`), gNMI §3.4 to §3.4.7, and the `union_replace` document (all of it except
the figure and the bootz and gNSI references). The first version of this document skipped
`insert` and `union_replace` without a good reason. They are read now.

### `insert` (RFC 7950 §7.8.6, §7.7.9, §15.7)

- Only for a list or leaf-list that is `ordered-by user`. The attributes are `insert`
  (`first`, `last`, `before`, `after`) and `key` (list) or `value` (leaf-list). `before` and
  `after` need `key` or `value`, and it must name an existing entry.
- `insert` works with `create`, `merge` and `replace`. With `merge` or `replace` on an
  existing entry, the entry moves. Without `insert` an existing entry does not move.
- `create` without `insert` puts the entry last.
- Several entries in one request are handled one at a time, in the order of the request.
  A `replace` of the whole list sets the order of the request.
- Errors: `key` or `value` names a missing entry: `bad-attribute`, app-tag `missing-instance`
  (§15.7). `before` or `after` with a bad key value: `bad-attribute` (§8.3.1). `insert` on a node
  that is not an `ordered-by user` list: `unknown-attribute` (§8.3.1).
- gNMI has no `insert`. gNMI `replace` of a whole list takes the order of the value.

### `union_replace` (gNMI §3.4.1 and the `union_replace` document, §5.2.2, §5.3)

- It replaces the whole configuration by the union of its `Update` messages. A request with
  `union_replace` MUST NOT have `delete`, `replace` or `update` (gNMI §3.4).
- The union comes from several origins (OpenConfig, native YANG, CLI). A conflict between two
  origins is the error `INVALID_ARGUMENT` (§5.3.3.2, §5.3.4). A failure of the replacement is
  `INTERNAL` and the rollback of §3.4.3 applies (§5.2.2).
- The rules about factory defaults, bootz precedence and gNSI (§5.3.1, §5.3.2) belong to a
  device with several origins. We have one data tree, so they do not apply.

| Operation | NETCONF (RFC 6241 §7.2) | gNMI (§3.4) |
|---|---|---|
| merge | `merge`, the default. Merges the data. | `update`. Adds new entries to a collection. |
| replace | `replace`. The node is created if it does not exist. Only the data in the request is affected. | `replace`. Entries of a collection that the request does not give are removed. A leaf that the request does not give takes its default value, or is deleted when it has none. |
| create | `create`. Error `data-exists` if the data exists. | none |
| delete | `delete`. Error `data-missing` if the data does not exist. | `delete`. Silently accepted if the data does not exist. Children are deleted. A wildcard is expanded. |
| remove | `remove`. Silently ignored if the data does not exist. | the same as gNMI `delete` |
| none | `none` as `default-operation`: nothing changes. A node in the request that has no level in the datastore gives `data-missing`. | none |

Other rules:

- One request is one transaction. NETCONF has `error-option`. The default `stop-on-error`
  stops at the first error, and RFC 6241 §7.2 requires the rollback only for
  `rollback-on-error`. gNMI requires the rollback always (§3.4.3, §3.4.7). We always roll back.
  So `continue-on-error` is not supported.
- The order is significant. gNMI processes `delete`, then `replace`, then `update` (§3.4).
  NETCONF has no order inside a request, and several operations on the same node give an
  undefined result (§7.2). The caller builds the list in the order that it needs.
- The constraints are enforced at the end of the request for `running` and `startup`, and later
  for `candidate` (RFC 7950 §8.3.3). `Yangdb` already does this.
- A request that creates data in a choice deletes the other cases. A request that makes a
  `when` false deletes the node. Data that the request writes under a false `when` is refused
  (RFC 7950 §8.2, §8.3.2). `Yangdb` already does this at the end of each modification.
- RFC 7950 §8.3.2 lists the errors in the processing step: delete of missing data, create of
  existing data, insert with a missing `before` or `after`, and data under a false `when`.

## The function

```rust
pub enum EditOp { Merge, Replace, Create, Delete, Remove, None }

pub struct Edit { pub op: EditOp, pub path: String, pub yaml: Option<String>, pub insert: Option<Insert> }

pub enum Insert { First, Last, Before(String), After(String) }

impl Yangdb {
    pub fn apply(&mut self, session: &str, s: Store, edits: &[Edit]) -> Result<Vec<Change>>;
}
```

`apply` runs the edits in order as one transaction on the store `s`. If one edit fails, the
store keeps its state from before the call.

| `EditOp` | The edit does | Needs `yaml` |
|---|---|---|
| `Merge` | merges `yaml` at `path` (creates the parents) | yes |
| `Replace` | deletes the node at `path` if it exists, then writes `yaml` there (an entry of an `ordered-by user` list keeps its place) | yes |
| `Create` | like `Merge`, but gives `data-exists` if the node exists | yes |
| `Delete` | deletes the nodes at `path`, and gives `data-missing` if there are none | no |
| `Remove` | deletes the nodes at `path`, and ignores a missing node | no |
| `None` | changes nothing, and gives `data-missing` if the node does not exist | no |

Rules for the arguments:

- The path `/` is the whole store. `Replace` at `/` replaces the whole store. This is the
  NETCONF `default-operation` `replace`.
- `Delete` and `Remove` accept a path with a wildcard (`/system/user[name=*]`, `/fw/*`), as
  gNMI §3.4.6 requires. The wildcard is expanded when the edit runs. The lock check uses the
  part of the path before the first wildcard, so it covers more than the nodes that match. The
  other operations need a path without a wildcard (`invalid-path`).
- An edit with a missing or an extra `yaml` gives `invalid-value`.
- Another session's lock on the path of an edit refuses the request (`in-use`, as for
  `transaction`).

## `insert` in `apply`

`Edit::with_insert(Insert)` sets the place. It is allowed for `Merge`, `Replace` and `Create` only
(else `invalid-value`).

- A list: `path` names the entry (`/fw/rule[name=n]`). The text of `Before` and `After` is the
  key predicates of the entry that is named (`[name=b]`), as in RFC 7950 §7.8.6.
- A leaf-list: `path` names the leaf-list, `yaml` gives the values, and the text of `Before`
  and `After` is a value. The values go in one at a time, in the order of the request.
- An entry that exists moves. Without `insert`, `Merge` and `Replace` keep the place of the
  entry (`Replace` deletes and writes the entry, so `apply` puts it back). `Create` without
  `insert` puts the entry last.
- Errors: `BadAttribute` (`bad-attribute`, app-tag `missing-instance`) when the entry that is
  named does not exist, is the entry itself, or is not written as key predicates.
  `UnknownAttribute` (`unknown-attribute`) when the node is not an `ordered-by user` list or
  leaf-list.

## `union_replace`

`Yangdb::union_replace(session, store, &[(path, yaml)])` replaces the whole store by the union
of the updates, in one transaction. It runs `Remove /`, then merges each update in order. When
a merge changes the value of a leaf that an earlier update set, the call gives
`Error::Conflict` and the store keeps its state (gNMI `union_replace` §5.3.3.2, §5.3.4:
`INVALID_ARGUMENT`). The same value twice is no conflict (§5.3.3.1, rule 2). The values of a
leaf-list are joined. A lock of another session on the store refuses the request. The
rollback of §5.2.2 (`INTERNAL`) is the rollback of the transaction.

`gnmid` must still check that the request has no `delete`, `replace` or `update` with the
`union_replace` (gNMI §3.4).

## The protocols

- NETCONF `<edit-config>`: `netconfd` walks the `<config>` tree and makes one `Edit` for each
  element with an `operation` attribute, and one `Merge` for the rest. `default-operation`
  `replace` makes one `Replace` at `/`. `default-operation` `none` makes only the explicit
  edits. A container with the operation `none` makes an `Edit` with `EditOp::None`.
- gNMI `Set`: `gnmid` makes `Remove` for each `delete`, `Replace` for each `replace`, and
  `Merge` for each `update`, in this order.

## New errors

| `Error` | NETCONF `error-tag` | Source |
|---|---|---|
| `DataExists` | `data-exists` | RFC 6241 §7.2 `create` |
| `DataMissing` | `data-missing` | RFC 6241 §7.2 `delete` and `none` |

## Remaining work

- O1: the default value rule of gNMI `replace` (§3.4.4) is covered: a leaf that the request does
  not give is deleted, and `Ydb::get` returns its default (a test checks this for a leaf with a
  default). Whether the stored tree must hold the default value is not decided.
- O2: done. A `Replace` that covers the whole list or leaf-list takes the order of the request
  (RFC 7950 §7.8.6), and a test covers it for a list and a leaf-list.
- O2a: done. A path with a subset of the keys of a list with several keys (`/net/route[dst=10]`)
  deletes every entry that matches (gNMI §3.4.6; `Ydb::remove` falls back to the matching
  entries). A write with a subset of the keys is refused with `PathMismatch` (gNMI §3.4.5).
  The tests use a list with the keys `dst` and `via`.
- O3: the NETCONF `error-option` values `continue-on-error` and `rollback-on-error` are not
  supported. The behavior is always the rollback of gNMI.
- O4: done. The key rules of gNMI §3.4.5 hold: a write with a subset of the keys gives `PathMismatch`,
  and a key in the data that conflicts with the key of the path gives `Validation`. Tests cover both.
- O5: done. A `Replace` of an entry in an `ordered-by user` list keeps the place of the entry
  (RFC 7950 §7.8.6).
- O6a: done. `Yangdb::union_replace` checks the conflict (see "`union_replace`" above). It compares the
  values as text, so `1` and `01` for a number leaf count as two values. The check does not
  look at the rules about origins (CLI, native, OpenConfig) of the `union_replace` document
  §5.3, because ydb has one data tree.
- O6: the NETCONF side (`netconfd`) and the gNMI side (`gnmid`) do not exist. The mapping above
  is a plan.
- O7: `error-path` and `error-app-tag` for these errors are not carried on the wire
  ([protocol-mapping.md](protocol-mapping.md), O2).
