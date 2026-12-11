# Yangdb::apply: edit operations for NETCONF and gNMI

Status: built (2026-12-12): `Yangdb::apply`, `Edit`, `EditOp`, the errors `DataExists` and `DataMissing`. Tests: `ydb/tests/yangdb_apply.rs`.

`Yangdb::edit` merges one YAML text at one path, and `Yangdb::remove` does not fail when the
node is missing. NETCONF `<edit-config>` and gNMI `Set` need more. This document defines one
function, `Yangdb::apply`, that both protocols use through the command provider
([architecture.md](architecture.md), section 4.3).

## What the standards say

Read: RFC 6241 §7.2 (`<edit-config>`), RFC 7950 §8.2 and §8.3 to §8.3.3, gNMI §3.4 to §3.4.7.
Not read: RFC 7950 §7.8 (`insert`, `before`, `after` of ordered-by-user lists) and the gNMI
`union_replace` document.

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

pub struct Edit { pub op: EditOp, pub path: String, pub yaml: Option<String> }

impl Yangdb {
    pub fn apply(&mut self, session: &str, s: Store, edits: &[Edit]) -> Result<Vec<Change>>;
}
```

`apply` runs the edits in order as one transaction on the store `s`. If one edit fails, the
store keeps its state from before the call.

| `EditOp` | The edit does | Needs `yaml` |
|---|---|---|
| `Merge` | merges `yaml` at `path` (creates the parents) | yes |
| `Replace` | deletes the node at `path` if it exists, then writes `yaml` there | yes |
| `Create` | like `Merge`, but gives `data-exists` if the node exists | yes |
| `Delete` | deletes the nodes at `path`, and gives `data-missing` if there are none | no |
| `Remove` | deletes the nodes at `path`, and ignores a missing node | no |
| `None` | changes nothing, and gives `data-missing` if the node does not exist | no |

Rules for the arguments:

- The path `/` is the whole store. `Replace` at `/` replaces the whole store. This is the
  NETCONF `default-operation` `replace`.
- An edit with a missing or an extra `yaml` gives `invalid-value`.
- Another session's lock on the path of an edit refuses the request (`in-use`, as for
  `transaction`).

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
- O2: `insert`, `before` and `after` for lists that are ordered by user (RFC 7950 §7.8) are not
  supported. `Edit` has no field for them.
- O3: the NETCONF `error-option` values `continue-on-error` and `rollback-on-error` are not
  supported. The behavior is always the rollback of gNMI.
- O4: the key rules of gNMI §3.4.5 (a path with a subset of the keys, a key that conflicts with
  its own element) are not checked in `apply`. The path parser and `Ydb` decide today.
- O5: a `Replace` of an entry in an `ordered-by user` list: the position of the new entry is not
  decided and no test covers it.
- O6: the NETCONF side (`netconfd`) and the gNMI side (`gnmid`) do not exist. The mapping above
  is a plan.
- O7: `error-path` and `error-app-tag` for these errors are not carried on the wire
  ([protocol-mapping.md](protocol-mapping.md), O2).
