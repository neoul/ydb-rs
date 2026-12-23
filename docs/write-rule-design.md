# The registrations decide who writes a node

Status: the owner decided the direction on 2026-12-23. All steps of "Order of
the work" are built. The setting `write_permission` of a datastore is gone. This document says what is in
its place. The decisions that the owner did not make are marked "my call".

"More than one owner of a node" is a decision of 2026-12-24. It is not built. Where it
differs from the sections before it, those sections tell what the code does now.

## Intent

A datastore has no setting `write_permission`. A registration says who is
responsible for the data at its path. The reasons of the owner (2026-12-23):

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
| **A (chosen)** | the owner of the node and the kind of the node say it | one rule for each datastore. No new field for the permission. gNMI and NETCONF map to it in their daemons. | one path has one responsible program |
| A with a field `exclusive` | each registration says if only its owner writes | a program can own the configuration nodes for its own writes | one more field. A container with configuration and state needs two registrations or a third value. |
| B | the kind of the node in the schema, with `write_permission` for the configuration nodes | small change | the setting stays, with a narrower meaning |
| C | the datastore, as now | no change | a management daemon and a daemon with state cannot use one datastore |

The owner chose A without the field (2026-12-23): "owners of the same path only in the same
group. A deeper path can have a different owner."

## The owner of a node

- One path has the owner registrations of one group only ("Groups"). A registration of a
  different group at the same path is refused with `denied` (the code is my call).
- "The same path" is the same text after the canonical form. A longer or more exact path is a
  different path. It can have a different owner.
- The owner of a node is the registration with the most exact path at the node or above it, as
  now ([write-ownership-design.md](write-ownership-design.md)). So a node has one owner or
  none.

```yaml
# ifd is responsible for each interface.
{op: register, reg: 1, datastore: main, path: "/interfaces/interface[name=*]",
 roles: [owner], handles: [check, apply], on_lost: [stale], group: ifd}
# ospfd is responsible for the ospf part of each interface. Its path is more exact.
{op: register, reg: 1, datastore: main, path: "/interfaces/interface[name=*]/ospf",
 roles: [owner], handles: [check, apply], group: ospfd}
```

`/interfaces/interface[name=eth0]/mtu` has the owner `ifd`.
`/interfaces/interface[name=eth0]/ospf/cost` has the owner `ospfd`.

## The rule

With a schema, the kind of the node decides what its owner does.

| The node | Who writes it | What its owner does |
|---|---|---|
| `config false`, with an owner | the owner only. The others get `not_owner`. | writes the node, and gets `refresh` if it has that handle |
| `config false`, without an owner | nobody (`not_owner`) | |
| `config true`, with an owner | each peer. With a lock, only the holder. | gets `check` and `apply` for each change |
| `config true`, without an owner | each peer. With a lock, only the holder. | |

- A path without a registration is open (owner, 2026-12-23). `ypeer merge` writes a
  configuration node without a registration.
- One registration can have all handles. `check` and `apply` are for the configuration nodes
  below its paths. `refresh` and `refresh_ms` are for the state nodes below them.
- `on_lost` is a field of `register`, not a handle and not a message. It says what the hub
  does with the state nodes of an owner when the owner is lost: `stale` (mark them), `remove`
  or `keep` ([ipc-design.md](ipc-design.md), "Registrations"). The configuration nodes stay
  as they are: a client wrote them.
- A change goes to the owner of each node that changes. An owner above a more exact owner does
  not get the part of the more exact owner (my call). If a change removes an interface, `ifd`
  gets its part and `ospfd` gets the `ospf` part, each in one `check` and one `apply`.
- With a schema, only `check` and `apply` make an owner responsible for the configuration at
  its path (owner, 2026-12-24). A more exact owner without the two takes no part out of the
  content of the owner above. If `ospfd` has no `apply`, `ifd` gets the `ospf` part too.
  Without a schema, an owner without the two is the only writer of its path, so its part is
  not in the content of the owner above.
- `priority` gives the order of `apply` between the owners that one change goes to. It does
  not choose between owners of one path: the group does that (my call).
- An owner that writes a `config true` node is a client for that write. The change goes to
  the `check` and `apply` of the other owners. The peer of a change gets no request for it,
  as now ([transaction-design.md](transaction-design.md)).
- A write of a `config false` node by its owner does not go to `check` and `apply`. It is a
  fact of the device, not a request.
- A `call` goes to the owner with `call` that has the most exact path
  ([ipc-design.md](ipc-design.md)). An `event` comes from the owner of its path.
- A datastore without a schema has no kinds of nodes. There the handles of the owner say the
  kind (owner, 2026-12-23). An owner with `check` or `apply` accepts the changes of other
  peers: each peer writes at or below its paths, and the owner gets `check` and `apply`. An
  owner without them is the only writer there. All other paths are open.
- A program that has state and configuration in a datastore without a schema registers them
  at different paths.

## More than one owner of a node

Not built. The owner decided this on 2026-12-24, after a look at the original libydb
([original-libydb.md](original-libydb.md), section 4). There each process has its own hooks,
so two processes with a hook at the same path each get a change.

The reason: `check` and `apply` examine and handle a change. Two programs can do that for one
node, and they do not conflict. The rule "one node has one owner" made the hub cut the
content of an owner, and each cut made a case in which no owner got a part.

| Function | With more than one registration that has the node |
|---|---|
| `check`, `apply` | each registration gets the change. The hub cuts no part out of a content. |
| a write of state | each owner with the most exact path at the node or above it writes |
| `refresh` | each of these owners with `refresh` gets the request (my call) |
| `on_lost` | when the last of these owners is lost (my call) |
| `call` | one registration only. See below. |

Rules:

1. A change goes to each registration with `check` or `apply` whose path has a node that
   changes. A registration that waits and the peer of the change take no part, as now. If
   `ifd` has `/ifs/if[name=*]` and `ospfd` has `/ifs/if[name=*]/ospf`, a change of the cost of
   OSPF goes to the two: `ifd` gets the entry, and `ospfd` gets the `ospf` part. A program
   that does not want a part registers the nodes that it handles.
2. Registrations of different groups can have the same path. Before, the second one was
   `denied`. In one group, the first peer is active and the others wait, as now ("Groups").
3. The order of `apply` is the order of `priority` (owner, 2026-12-24). The hub cannot find
   the order in the schema: a `leafref` says that a node must be there, not which program
   handles its change first. The default `priority` is 0, so by default each owner gets
   `apply` at the same time. `check` goes to each owner at the same time, as now.
4. A removal has the opposite order (owner, 2026-12-24). The base comes first when nodes are
   made, and last when they go away. The hub finds the order from the old and the new
   content, not from the kinds of the entries of the `edit`:
   - The removed nodes are the leaves and the values of leaf-lists that the old content has
     and the new content does not have.
   - The written nodes are the leaves and the values of leaf-lists of the new content that
     are new or that have another value.
   - A container without a leaf counts as a leaf: a presence container, and an empty mapping
     in a datastore without a schema.
   - A registration matches a node if one of its paths is the path of the node or the first
     part of it.
   - A registration that matches a written node writes. Its key is its `priority`.
   - A registration that matches removed nodes only removes. Its key is its `priority` with
     the opposite sign.
   - A registration that matches no node gets no request.
   - The owners get `apply` in the order of the key, the highest first. Owners with the same
     key get `apply` at the same time.
   - An owner gets one `check` and one `apply` for one change, as now. The request has the
     old and the new content of each node of its paths that changes, as now.
   - The hub takes a change back in the opposite order of the `apply` requests.
5. Only one registration with `call` in `handles` can have a path (owner, 2026-12-24). A
   second one of a different group is refused. A `call` has one answer, so it goes to one
   owner: the one with `call` and the most exact path, as now.

Example for rule 4. `vland` has the VLANs with `priority: 10`. `ifd` has the interfaces with
`priority: 5`. `ospfd` has `/ifs/if[name=*]/ospf` with `priority: 3`.

| The change | Keys | Order of `apply` |
|---|---|---|
| makes VLAN 20 and the interface `e5` | `vland` 10, `ifd` 5 | `vland`, then `ifd` |
| removes VLAN 20 and `e5` | `ifd` -5, `vland` -10 | `ifd`, then `vland` |
| removes the `ospf` part of `e0` | `ospfd` -3, `ifd` -5 | `ospfd`, then `ifd` |
| changes the MTU of `e0` and removes its `ospf` part | `ifd` 5, `ospfd` -3 | `ifd`, then `ospfd` |

With a `priority` above 0, the owners that write come before the owners that remove. A
`priority` below 0 gives the opposite.

Limits that the owner accepted:

- If a registration matches written nodes and removed nodes in one change, it writes. The
  order of its removal is not kept.
- Two owners that write the same state node write one after the other. The last value stays.
  The hub does not know which owner wrote a node. So the state of an owner that is lost stays
  without a mark while another owner of the same path is there. A program that needs the
  mark registers a path of its own.

My calls, for the owner to change:

- Without a schema, a path is open for the other peers if one of its owners has `check` or
  `apply`.
- If the owners of a path have different `on_lost`, the hub uses that of the owner that is
  lost last.
- The error for a second registration with `call` is `denied`, as for the group rule now.
- A `get` waits for the answer of each owner that gets `refresh`.

What goes away in the code: the cut of the content of an owner above, and the rule that one
path has the registrations of one group only.

## Watch the data of a different owner

To watch is the role `subscriber`, not the role `owner`. The limit "one group for one path" is
for owners only. Each peer can subscribe to each path.

| | `owner` | `subscriber` |
|---|---|---|
| meaning | the peer is responsible for the node | the peer watches the node |
| at one path | one group | no limit |
| gets | `check`, `apply`, before the change | `change`, after the change |
| can refuse a change | yes | no |
| writes state | yes | no |

`ospfd` must know if an interface is up. `ifd` is responsible for that state, and `ospfd`
watches it:

```yaml
{op: register, reg: 2, datastore: main,
 paths: ["/interfaces/interface[name=*]/oper-status",
         "/interfaces/interface[name=*]/enabled"],
 roles: [subscriber]}
```

The library of the peer keeps the data of a subscription and applies each change to it
([local-data-design.md](local-data-design.md)). The program reads it without a message to the
hub: `Peer::read`, `ydbx_read`. So `ospfd` reads `oper-status` of `eth0` while it applies an
OSPF change.

This is the option `local`. It is the default for the role `subscriber` (owner, 2026-12-23,
built). What follows (my call):

- `local: false` stays, for a peer that only passes the changes on, such as `netconfd`.
- A subscription with `initial: false` keeps no data. A copy needs the content of now.
- Two local subscriptions of one peer can have the same data (built). With the default on,
  subscriptions that overlap are common. The peer has one tree for a datastore, and a change
  that comes a second time changes nothing.
- A subscriber registration takes `paths`, as an owner registration does (built).

What the copy does not give:

- The copy has the value after a change. `ospfd` cannot refuse a change of `enabled`, and
  cannot act before `ifd` applies it. Only the owner of a node gets its `check`.
- If one request changes `enabled` and `ospf`, the copy of `ospfd` has the old `enabled`
  while `ospfd` examines the `ospf` part.

## The fields of `register`

One new field, for the role `owner`:

| Field | Values | Default | Meaning |
|---|---|---|---|
| `group` | a name | none | the peers with the same `group` are copies of one program. One of them is active. |

A peer that gives no `group` is a group of its own. So two registrations of one peer at one
path are permitted, and a registration of a different peer at that path is `denied`.

## Groups

A group is for an active program and its standby copies (owner, 2026-12-23).

- The hub has one active peer for each group. It is the peer that made the first registration
  with that group.
- Only the registrations of the active peer work: its writes of state, `call`, `refresh`,
  `check`, `apply` and `event`. The registrations of the other peers of the group wait. A
  write of state by a peer that waits is `not_owner`.
- The notice `owner` tells each registration its state: `first` or `waiting`, as now.
- When the active peer is lost, or ends its last registration of the group, the peer of the
  group that came first of the others is active. All its registrations of the group start at
  the same time. `on_lost` is for the time when no peer of the group is left.
- A peer that comes back waits. It does not take the group back.
- A group is for the whole hub, not for one datastore or one path. So the registrations of one
  program cannot have different active peers.
- The hub does not compare the registrations of the peers of a group (my call). Copies of one
  program make the same registrations.
- A path that only a peer that waits has is of no peer (owner, 2026-12-24). No peer writes the
  state there, and the active peer of the group does not write there too: it did not
  register the path. The peer that waits knows this from the notice `waiting`.
- The hub tells a registration its state with a `notify` of the kind `owner` (`datastore`,
  `path`, `state`, and the `reg`). A registration that is alone at its path gets no notice. A
  new registration that waits gets `waiting` before the reply to `register`, so a peer that
  connects again knows the state before `Connected`. A registration that starts gets `first`.
  The program gets the event `Owner` (C: `YDBX_EVENT_OWNER` with `YDBX_OWNER_FIRST` or
  `YDBX_OWNER_WAITING`).
- While a registration waits, the hub drops the data that the peer writes again when it
  connects again, and the local data of the peer becomes that of the hub
  ([reconnect-design.md](reconnect-design.md)). The peer does not write by itself when it
  becomes active. The program writes its data when it gets `Owner` with the state `first`.
- The role `subscriber` is not part of this. A peer that waits gets its changes, so its copy
  of the data is current when it becomes active.

Why the group and not the path decides: a program makes more than one registration. If each
path had its own choice, a start in a bad order gave the state to one copy and the
configuration to the other.

## What goes away

| Gone | In its place |
|---|---|
| the setting `write_permission`: `-D name:write_permission=`, `DatastoreSpec`, `welcome`, `DatastoreInfo`, `ydbx_datastore`, the four packages, `ypeer info` | "The rule" |
| "the owner with the higher `priority` owns the path, the other waits" | `group` |
| `preempt`, `restore`, `preempt_grace_ms`, `yhub --preempt-grace` | a peer that comes back waits |
| two programs that examine and apply the same path, in the order of `priority` (owner, 2026-12-21) | each program owns a more exact path of its own, and subscribes to the rest |
| `event`, `refresh`, `on_lost`: only for an `owner` datastore | for each owner. `refresh` and `on_lost` are for its state nodes. |
| a pattern owner: only for an `any` datastore with a schema | for each owner |
| `lock`: only for an `any` datastore | for each datastore. It does not stop an owner that writes its state. |
| `ypeer merge` registers as owner first in an `owner` datastore | it writes without a registration. A state node needs `--owner`. |
| the option `local` is off by default | on by default for a subscriber |

`validate` had a default that followed the permission: `syntax` for `owner`, `full` for `any`.
New default (my call, built): a write of state by its owner gets the syntax check (RFC 8342
§5.3 for state). Each other write gets the full check, if the datastore has a schema. The
setting `validate` of a datastore, if it is there, is for all writes. A candidate keeps
`syntax`. The hub does this in the full check: without the setting, a problem at a state node
is no problem. So the state can break a `must`, and a later write of configuration is not
refused for it.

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

`get` has the field `content` with `all`, `config` or `state` for it
([datastores.md](datastores.md), section 3). The default is `all`. `config` gives the
`config true` nodes. `state` gives the `config false` nodes, and the keys of the list
entries that have such a node. A path that has only nodes of the other kind has no content.
`config` and `state` need a datastore with a schema, else the hub answers `bad_value`. A
value that is not one of the three is `bad_request`. Rust has `Peer::get_nodes`, and
`ypeer get` has `--content`.

Limit: a node has one value. A device that uses `mtu` 1500 while the configuration says 9000
cannot show the two values in one datastore. The schema then has a state node for the value in
use, as the `config` and `state` containers of OpenConfig. Or the hub has two datastores.

## Order of the work

Each step keeps all tests green.

1. Three parts:
   - Built: the field `group`, with `denied` for a different group at the same path, in the
     hub, `Peer`, libydbx and the four packages.
   - Built: "The rule" in the hub, in place of the permission of the datastore. Each
     datastore has a lock. A change goes to the owner of the changed node only.
   - Built: the setting `write_permission` is gone in the hub, `Peer`, libydbx, the four
     packages, `ypeer` and the documents. `ypeer` has `--owner` and `--group`. Not built:
     ydb-netconf.
2. Built: one active peer for each group. The choice by `priority`, and `preempt`, `restore`,
   `preempt_grace_ms` and `yhub --preempt-grace` are gone in the hub, `Peer`, libydbx, the four
   packages and the documents.
3. Built in the hub: a pattern or more than one path for each owner, with all handles, with
   a schema or without one. The hub has one list of owner registrations. Not built: `Peer`
   does not write the data of such an owner again after it connects again
   ([register-design.md](register-design.md), "Remaining work").
4. Built: the subscriber has `paths`, and its peer keeps the copy of the data by default.
5. Built: `lock` and `validate` as "What goes away" says, and `content` of `get`. `lock` came
   with step 1.
6. Built: `check` and `apply` in a datastore without a schema. A step of a path is then a
   member of a mapping, and the content has no tags.

## Tests

For each rule, one test that passes and one that fails, in the hub and through a peer:

- a write of a state node by its owner, by another peer (`not_owner`), and without an owner
  (`not_owner`)
- a write of a configuration node with an owner (the owner gets `check` and `apply`) and
  without one
- a write of a configuration node by its owner: the hub does not ask it
  ([transaction-design.md](transaction-design.md))
- a second owner registration at the same path: in the same group it waits, in another group
  it is `denied`
- a more exact path of another group: accepted. A change of its part goes to it only. A change
  of the two parts goes to the two owners, in the order of `priority`.
- a group: the first peer is active for all its registrations, the second waits for all, and
  takes all when the first is lost. A peer that comes back waits.
- a path that only a peer that waits has: no peer writes there, and the peer sends no event
  there
- a datastore without a schema: a write by another peer below the path of an owner with
  `check` (the owner gets `check`), and below the path of an owner without it (`not_owner`)
- a lock does not stop an owner that writes its state, and stops a client
- a subscriber reads its copy without the option, and has no copy with `local: false`
- two subscriptions of one peer that overlap: the copy gets each change one time

## Remaining work

- "More than one owner of a node" is not built.
- With a schema, an owner above gets also the state of a more exact owner without `check`
  and `apply`, if one entry of an edit has that state and configuration.
- An owner with a pattern gets the content of a node that a fixed path of another owner
  names at the same depth. The two owners get the node.
- In a datastore without a schema, a path of an owner does not match a list entry in the
  form `[key=value]`. The hub does not know the keys of a sequence. So an owner with `check`
  or `apply` gets the whole sequence at the member that its path names.
- In a datastore without a schema, the registration of the active peer says if the other
  peers write at a path. The case in which the registrations of one group at one path differ
  in `check` and `apply` has no test.
- With `on_not_owner: ignore`, an edit with an entry at a state node of another owner
  changes nothing. Only the part of another owner below the path of an entry is dropped
  alone.
- The hub makes the new content for `check` and `apply` without the rule. An owner can see
  there that a state node below a replaced configuration node goes away. The store keeps
  that node.
- The content that an owner gets for a change has the state nodes below its path too.
- A list entry with configuration and state of two owners: a replace of the whole list by a
  client can be refused as a write of the state. A replace of one entry keeps the state.
- `on_lost: remove` at a path with configuration and state is treated as `stale`, and `stale`
  marks the whole path.
- A write of state runs the full check of the whole tree, and the hub then drops the
  problems at state nodes. The cost for a datastore with much state was not measured.
- A `must` or a `when` of a configuration node that reads a state node gets the full check.
  A state value can then make a write of configuration fail.
- libydbx and the packages do not have `content` of `get`. Only Rust and `ypeer` have it.
- A datastore with `content=config` has no state. A state node there is `invalid`, not
  `not_owner`.
- `list_peers` does not give the `group` of a registration.
- A peer that is not the owner of a node cannot examine its change. Example: `ospfd` refuses
  `enabled: false` for an interface that OSPF uses. Two ways: a `check` for a peer that is not
  the owner, or a `must` of YANG. Not designed. The first one fits this structure when a real
  case comes.
- A change does not show an owner the new values of the nodes that it subscribes to. Its copy
  has them after the change.
- In a datastore without a schema, a path is open until its owner registers.
- The settings `content=config`, `config_from` and `commit_to` have the form of RFC 8342. The
  owner does not want the NETCONF datastores as the model of ydb (2026-12-23). The decision if
  they stay in the hub or go to `netconfd` is open.
- A group has no order of its peers other than the time of arrival. A device that wants a
  preferred active peer needs a rank in the group. Not designed.
- The hub does not check that the peers of a group make the same registrations.
- The first `apply` of a peer that becomes active: it gets no content of the configuration
  ([transaction-design.md](transaction-design.md), "Remaining work").
- The memory of a copy for a wide subscription was not measured.
- [local-data-design.md](local-data-design.md) changes with step 4.
- A hub that starts again has no memory of the active peer of a group. The peer that connects
  first is active.
- A peer does not learn of an owner registration on a longer path that takes a part of its
  data.
- A peer cannot give the active state away without `unregister`.
- RFC 9568 was read only for `Preempt_Mode` (§3, §6.1, §6.4.2, §6.4.3, §8.3.2).
