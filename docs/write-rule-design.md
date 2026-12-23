# The registrations decide who writes a node

Status: the owner decided the direction on 2026-12-23. Not built. The hub of today has the
setting `write_permission` ([ipc-design.md](ipc-design.md), "Datastore settings"). This
document says what replaces it. The decisions that the owner did not make are marked "my
call".

## Intent

The setting `write_permission` of a datastore goes away. A registration says who writes the
data at its path. The reasons of the owner (2026-12-23):

1. The border between `owner` and `any` is not clear. The setting decides six things at one
   time: who sends an `edit`, how many owners a path has, what an owner does, what occurs when
   an owner is lost, if `refresh` and `event` are permitted, and if a pattern is permitted. A
   registration says most of them already.
2. ydb does not take the datastores of NETCONF as its model. `running` and `operational` are
   names of RFC 8342. gNMI has no datastores: a path tells configuration from state. A rule
   that follows the datastore makes the meaning of a datastore unclear when gNMI comes.
3. The permission comes from what a peer says in `register`, not from a set of datastores.

Result: one datastore can hold the configuration that clients write and the state that daemons
write. No setting is necessary for it.

## Approaches

| | Who writes a node | For | Against |
|---|---|---|---|
| **A (chosen)** | the registrations at its path say it | one rule for each datastore. gNMI and NETCONF map to it in their daemons. | the hub tests and each layer change |
| B | the kind of the node in the schema, with `write_permission` for the configuration nodes | small change | the setting stays, with a narrower meaning. A datastore without a schema has a different rule. |
| C | the datastore, as now | no change | a management daemon and a daemon with state cannot use one datastore |

## The rule

For a write of one node, the hub uses the first row that fits.

| The node | Who writes it | The others get |
|---|---|---|
| is at or below a path of an owner registration with `exclusive: true` | the peer of that registration, if it is active ("Groups") | `not_owner` |
| is a `config false` node of a schema | nobody | `not_owner` |
| all other nodes | each peer. With a lock, only the holder. | `in_use` with a lock |

- A path without a registration is open (owner, 2026-12-23). `ypeer merge` writes it without a
  registration. The schema keeps a client from a state node.
- A datastore without a schema has no kinds of nodes. A path there is open until an exclusive
  owner registers. A program that needs the protection registers before the others write.
- If two exclusive registrations fit, the one with the most exact path owns the node, as now
  ([write-ownership-design.md](write-ownership-design.md)). `on_not_owner: ignore` stays.
- A write of an exclusive owner does not go to `check` and `apply`. It is a fact of the device,
  not a request. `check` and `apply` are for the nodes that each peer writes
  ([transaction-design.md](transaction-design.md)).

## The fields of `register`

Two new fields, for the role `owner`:

| Field | Values | Default | Meaning |
|---|---|---|---|
| `exclusive` | `true`, `false` | `false` | `true`: only this owner writes the data at its paths |
| `group` | a name | none | the peers with the same `group` are copies of one function. One of them is active. |

What an owner registration can have:

| | `exclusive: true` | `exclusive: false` |
|---|---|---|
| who writes at the path | this owner | each peer |
| `handles` | `call`, `refresh` | `call`, `check`, `apply` |
| `on_lost`, `refresh_ms` | yes | `bad_value` |
| more than one registration at the same path | only in one `group`. One is active. | each one takes part, in the order of `priority` |
| `priority` | no effect at the same path. It decides a `call` between paths of the same exactness. | the order of `apply`, and of a `call` |
| a pattern, or more than one path | yes | yes |
| the owner is lost | `on_lost` for the data at its paths | nothing. The data stays. |

- `check` and `apply` in an exclusive registration are `bad_value`: nobody other than the owner
  writes there. `refresh`, `on_lost` and `refresh_ms` without `exclusive` are `bad_value`: the
  owner has no data of its own there.
- A program that writes state and applies configuration makes two registrations: an exclusive
  one for its state paths, and one with `check` and `apply` for its configuration paths.
- An `event` comes from an active owner of its path, exclusive or not (my call).
- A second exclusive registration at the same path, from a peer that is not in the same
  `group`, is refused with `denied` (owner, 2026-12-23. The code `denied` is my call). Two
  programs that write the same state are an error of the setup, not redundancy. "The same
  path" is the same text after the canonical form. A longer or more exact path is not the same
  path: it owns its part.

```yaml
# ifd: the state of each interface. Only ifd writes it.
{op: register, reg: 1, datastore: main, path: "/interfaces/interface[name=*]/state",
 roles: [owner], exclusive: true, on_lost: [stale], group: ifd}
# ifd: the configuration of each interface. A client writes it, ifd applies it.
{op: register, reg: 2, datastore: main, path: "/interfaces/interface[name=*]/config",
 roles: [owner], handles: [check, apply], priority: 10, group: ifd}
```

## Groups

A group is for an active program and its standby copies (owner, 2026-12-23).

- The hub has one active peer for each group. It is the peer that made the first registration
  with that group.
- Only the registrations of the active peer work: its writes, `call`, `refresh`, `check`,
  `apply` and `event`. The registrations of the other peers of the group wait. A write of a
  peer that waits is `not_owner`.
- The notice `owner` tells each registration its state: `first` or `waiting`, as now.
- When the active peer is lost, or ends its last registration of the group, the peer of the
  group that came first of the others is active. All its registrations of the group start at
  the same time.
- A peer that comes back waits. It does not take the group back.
- A group is for the whole hub, not for one datastore or one path. So the registrations of one
  program cannot have different active peers.
- A registration without `group` is a group of its own.
- Registrations of different groups work together as now: each one takes part in `check` and
  `apply`.
- The hub does not compare the registrations of the peers of a group (my call). Copies of one
  program make the same registrations.
- The role `subscriber` is not part of this. A peer that waits gets its changes.

Why the group and not the path decides: a program makes more than one registration. If each
path had its own choice, a start in a bad order gave the state to one copy and the
configuration to the other. And `priority` then had two meanings, so a failover changed the
order of `apply`.

## What goes away

| Gone | In its place |
|---|---|
| the setting `write_permission`: `-D name:write_permission=`, `DatastoreSpec`, `welcome`, `DatastoreInfo`, `ydbx_datastore`, the four packages, `ypeer info` | "The rule" |
| "the owner with the higher `priority` owns the path, the other waits" | `group` |
| `preempt`, `restore`, `preempt_grace_ms`, `yhub --preempt-grace` ([preempt-design.md](preempt-design.md)) | a peer that comes back waits |
| `event`, `refresh`, `on_lost`: only for an `owner` datastore | only for an exclusive registration (`event`: for each owner) |
| a pattern owner: only for an `any` datastore with a schema | for each owner. `check` and `apply` need a schema. |
| `lock`: only for an `any` datastore | for each datastore. It does not stop an exclusive owner. |
| a second owner of a path and a `call`: by the datastore | by `exclusive` |
| `ypeer merge` registers as owner first in an `owner` datastore | it writes without a registration |

`validate` had a default that followed the permission: `syntax` for `owner`, `full` for `any`.
New default (my call): a write of an exclusive owner gets the syntax check (RFC 8342 §5.3 for
state). Each other write gets the full check, if the datastore has a schema. The setting
`validate` of a datastore, if it is there, is for all writes. A candidate keeps `syntax`.

## The datastores

A hub can have one datastore or more, with free names, as now. The settings `content=config`,
`config_from` and `commit_to` stay in this step. They have the form of RFC 8342. "Remaining
work" has the decision about them.

How the standards map to one datastore `main` with a schema:

| | Reads | Writes |
|---|---|---|
| NETCONF `<get-config>` of `running` | the `config true` nodes | `edit` of the `config true` nodes |
| NETCONF `<get>`, `<get-data>` of `operational` | all nodes | none |
| gNMI `Get` with `type` CONFIG, STATE or ALL | the nodes of that kind | `Set`: `edit` |

`get` needs a field `content` with `all`, `config` or `state` for it
([datastores.md](datastores.md), section 3). It is not built.

Limit: a node has one value. A device that uses `mtu` 1500 while the configuration says 9000
cannot show the two values in one datastore. The schema then has a state node for the value in
use, as the `config` and `state` containers of OpenConfig. Or the hub has two datastores.

## Order of the work

Each step keeps all tests green.

1. `exclusive` in `register`, and "The rule" in the hub in place of the permission of the
   datastore. The setting `write_permission` goes away in the hub, `Peer`, libydbx, the four
   packages, `ypeer` and the documents. ydb-netconf follows.
2. `group`. The choice by `priority`, `preempt`, `restore` and `preempt_grace_ms` go away.
3. An exclusive owner with a pattern or with more than one path. The two lists of owner
   registrations of the hub become one.
4. `lock` and `validate` as "What goes away" says, and `content` of `get`.

## Tests

For each rule, one test that passes and one that fails, in the hub and through a peer:

- a write at an exclusive path by its owner, and by another peer (`not_owner`)
- a write of a `config false` node without an owner (`not_owner`), and of a `config true` node
- a write at a path without a registration, with a schema and without one
- `check` or `apply` with `exclusive` (`bad_value`), `refresh` or `on_lost` without it
  (`bad_value`)
- a second exclusive registration at the same path: in the same group it waits, in another
  group it is `denied`
- a group: the first peer is active for all its registrations, the second waits for all, and
  takes all when the first is lost. A peer that comes back waits.
- two groups at one path without `exclusive`: the two get `apply`
- a lock does not stop an exclusive owner, and stops a client

## Remaining work

- All steps of "Order of the work".
- The settings `content=config`, `config_from` and `commit_to` have the form of RFC 8342. The
  owner does not want the NETCONF datastores as the model of ydb (2026-12-23). The decision if
  they stay in the hub or go to `netconfd` is open.
- A group has no order of its peers other than the time of arrival. A device that wants a
  preferred active peer needs a rank in the group. Not designed.
- The hub does not check that the peers of a group make the same registrations.
- In a datastore without a schema, a path is open until its exclusive owner registers.
- The first `apply` of a peer that becomes active: it gets no content of the configuration
  ([transaction-design.md](transaction-design.md), "Remaining work").
- The documents that describe the permission of a datastore change with step 1:
  [any-datastore-design.md](any-datastore-design.md), [datastores.md](datastores.md) section
  2.1, [preempt-design.md](preempt-design.md), [write-ownership-design.md](write-ownership-design.md)
  and "The combined datastore" of [datastore-pair-design.md](datastore-pair-design.md).
