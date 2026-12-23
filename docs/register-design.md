# `register`: one operation for what a peer does at a path

Status: the owner decided on 2026-12-21 that `register` replaces `claim` and `subscribe`, and on
2026-12-22 that it has the two roles `subscriber` and `owner`. The owner accepted the fields and
the other sections on 2026-12-22. The operation with the roles, `handles` with `call`,
`refresh`, `check` and `apply`, and `unregister` are built: the hub, `Peer`, `ypeer`, `libydbx`
and the four bindings.
[ipc-design.md](ipc-design.md) has the fields and the rules as they are built. This document
keeps the reasons and the parts that are not built ("Remaining work").

## Intent

A peer tells the hub what it does at a path. Until now two operations did this. `claim` said "I
write this path". `subscribe` said "send me the content and the changes". The delivery of a
configuration change adds two more tasks: to examine a change and to apply it
([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack). A daemon does all of them at the same path, and for one reason: it is the owner
of the path. So one operation replaces the two.

The word `claim` also caused doubt: it can mean "to demand". The role `owner` says what is meant.

## Approaches

| | Approach | For | Against |
|---|---|---|---|
| A | `claim` and `subscribe` stay. `subscribe` gets the roles validator and applier. The library joins them. | no change of the code that exists | two operations with fields of the same name and different meanings |
| B | `claim` gets the roles | one operation for a provider | a claim then means "I write" in one datastore and "I apply" in another. An applier needs a subscription too. |
| **C** | `register` with a list of roles | one concept, one `priority`, one id, one way to end it | all peers, bindings and documents change |

The owner chose C. The library keeps no `claim` and no `subscribe` function (owner).

## Prior art

Read: `struct mgmt_msg_subscribe` in `lib/mgmt_msg_native.h`, the callbacks structure in
`lib/mgmt_be_client.h`, and "Back-End XPATH mappings" in `doc/developer/mgmtd-dev.rst`, commit
`48e4c1b614ae2388a51787ca0d758b73285f42eb` of <https://github.com/FRRouting/frr>. The names of
the subscribe functions in `src/sysrepo.h`, commit `d7965f40f76422cd6cca25aa4b5a2e665d713281`
of <https://github.com/sysrepo/sysrepo>.

- A backend daemon of FRR sends one `SUBSCRIBE` message to `mgmtd` after it connects. The
  message has four lists of XPath prefixes: configuration, operational state, notifications and
  RPCs.
- sysrepo has one function for each kind, and each name has `subscribe` in it:
  `sr_module_change_subscribe`, `sr_oper_get_subscribe`, `sr_rpc_subscribe`.
- No one of them has a word for ownership. They make state when a client reads it. Our hub
  keeps the state, so it must know who writes it.

## The operation

```yaml
type: request
id: 7
op: register
reg: 1                         # chosen by the peer, unique on its connection
datastore: main
path: /interfaces
roles: [owner]
handles: [check, apply, call, refresh]
priority: 10
```

| Role | What the peer does | Was |
|---|---|---|
| `subscriber` | reads: it gets the content and each change | `subscribe` |
| `owner` | is responsible for the path | `claim`, and the new tasks |

The tasks of an owner follow from the kind of the node
([datastore-pair-design.md](datastore-pair-design.md)):

| At its path | The owner |
|---|---|
| another peer writes configuration | examines it (`check`) and applies it to the device (`apply`) |
| state | writes it, and sends events |
| a `call` or a `refresh` comes | answers it |

To examine and to apply are not roles of their own. An owner does them because it is the owner
(owner, 2026-12-22). In a datastore with configuration only, such as `running`, to own a path
means to apply it.

- `roles` has one role or both.
- `handles` lists the requests that the owner answers: `check`, `apply`, `call`, `refresh`. The
  hub sends an owner only these requests, and waits only for them.
- `unregister` with `reg` ends the registration. It replaces `unclaim` and `unsubscribe`.
- A notice has `reg` in place of `sub`.
- A peer can have more than one registration.
- With `owner`, a path names its node and all below it. It can have `*` and `[key=*]`, and
  a registration can have more than one path ("The paths of an owner that examines or
  applies"). A path of a subscriber can be a pattern with each wildcard, and a subscriber
  can have more than one path too. Its paths can have the same data: a change comes one time.
- `check` and `apply` are for each datastore. With a schema, the owner gets the changes of its
  configuration nodes. Without a schema, an owner with one of them takes the changes of the
  other peers at its paths ([write-rule-design.md](write-rule-design.md)).
- With `running` and `operational`, a provider sends two registrations: one in `operational` for
  its state, and one in `running` with `check` and `apply`. With one datastore it sends one.

Examples:

```yaml
# ypeer: only reads
{op: register, reg: 1, datastore: running, path: /interfaces/**, roles: [subscriber]}
# the executor: applies configuration, writes no state
{op: register, reg: 1, datastore: running, path: /interfaces, roles: [owner],
 handles: [apply], priority: 5}
```

## More than one owner of a path

One path has the owners of one group only (owner, 2026-12-23). Two programs that are not
copies own different paths. Example: `ifd` owns `/interfaces`, and `ospfd` owns
`/interfaces/interface[name=*]/ospf`.

| Task | For one change at the paths of `ifd` (`priority` 10) and of `ospfd` (`priority` 5) |
|---|---|
| `check` | each owner that handles it, at the same time, each with its part |
| `apply` | each owner that handles it, in the order of `priority`: `ifd`, then `ospfd` |
| an `apply` that takes a change back | each owner that applied, at the same time |
| state writes | the owner of the node |
| `call`, `refresh` | the owner with the most exact path that handles the request |

- For a change of configuration, the owner of the node that changes takes part. An owner above
  does not get the part of a more exact owner of another group that has `check` or `apply`
  ([write-rule-design.md](write-rule-design.md)). For state, the owner of the deepest path
  writes.
- If no owner handles a `call`, the answer is `no_owner`.

## The library

This section is the aim. It is not built: `Peer` has no callbacks ("Remaining work"). Now
`Peer::register(datastore, path, registration)` takes a `Registration` with the roles and
`handles`, and returns the number of the registration. `Peer::unregister(reg)` ends it.

`Peer::register(datastore, path, options, functions)` is the one function. The library takes
the roles and `handles` from the functions that the program gives:

| Function | Result |
|---|---|
| `on_change` | the role `subscriber` |
| `check`, `apply`, `call`, `refresh` | the role `owner`, and the entry in `handles` |
| the option `own` | the role `owner`, for a program that only writes state |

If the datastore has `config_from` and the program gives `check` or `apply`, the library sends
the second registration to that datastore. So a program has one call for both arrangements.
`Peer::claim`, `Peer::subscribe` and the functions like them in the bindings go away.

## The paths of an owner that examines or applies

Steps 1 and 2 of "Order of the work" are built (owner, 2026-12-23). Step 3 is not built. It is step 3
of [write-rule-design.md](write-rule-design.md) now: its rule and the field `group` come
first.

An owner registration can name more than one path, and a path can be a pattern. This is for
each handle and each field of an owner, with a schema or without one.

```yaml
op: register
reg: 1
datastore: running
paths:
  - /if:interfaces/interface[name=*]/mtu
  - /if:interfaces/interface[name=*]/ospf      # a container of this program in each interface
roles: [owner]
handles: [apply]
```

| Point | Decision |
|---|---|
| the reason | A program names only the nodes that it handles. The hub then sends only these nodes, and only those that change. A program that owns `/if:interfaces` gets the whole list two times for a change of one leaf. |
| what a path names | a leaf, a container, a list, a list entry, a leaf-list, or one value of a leaf-list (`[.=value]`). The path does not have to end at a leaf. The content of a path is the node and all below it. |
| a path that the hub cannot find in a content | `bad_value` for an owner with `check` or `apply` (owner, 2026-12-24): an entry by its position (`[0]`), and an entry of a list inside `anydata`, where the schema gives no keys. The owner would get no request. A member of a mapping inside `anydata` is accepted. |
| the pattern | `*` for one level, and `[key=*]` for each entry of a list, as in a subscription. `**` is `bad_value`, because a path names the node and all below it. |
| one change | The owner gets one `check` and one `apply` for one `edit` or `commit`, with one entry for each node that a path matches and that changes ([transaction-design.md](transaction-design.md)). So the owner knows where the change ends. |
| two paths of one registration that can match the same node | `bad_value`. Example: `/a` and `/a/b`. |
| an owner with a pattern and an owner with a fixed path at the same node | the owner with the most exact path owns the node. A change goes to it, and the other owner gets the rest ([write-rule-design.md](write-rule-design.md)). |
| `path` | the short form of `paths` with one path |
| `call`, state writes, `refresh` and `on_lost` | An owner with a pattern takes them too (owner, 2026-12-23). The owner with the most exact path gets them: a fixed step comes before a pattern step, then the longer path. `on_lost` is for each node that a path matches when the owner is lost. A `get` above the path asks the owner at the part of the path before the first pattern step. |

All of this is built in the hub. The hub has one list of owner registrations.

## Fields

The aim is that a field has one meaning for all roles, and that few fields are for one role
only.

| Field | Values | Meaning | Was |
|---|---|---|---|
| `priority` | a number, default 0 | the higher value gets `apply` first | `priority` of `claim` |
| `initial` | `true`, `false` | send the content of now first. An owner that handles `apply` gets it as its first `apply`. | `initial` of `subscribe` |
| `tags`, `schema` | as now | the form of the content that the peer gets | `subscribe` |
| `on_lost` | a list, see "A lost peer" | what the hub does when the peer is lost | `on_lost` of `claim` |
| `refresh_ms` | a number | a `get` asks the owner for fresh data | `claim` |

- An owner that handles `check` or `apply` gets the content and the changes, because it needs the
  data near a change. It needs no `subscriber` role. `subscriber` adds the `change` events for
  the program.
- `handles`, `priority`, `on_lost` and `refresh_ms` are for an owner.
  Without `owner` they are `bad_value`.
- A registration that gets no content ignores `initial`, `tags` and `schema`.

## Copies of one program

The peers with the same `group` are copies of one program for redundancy. One peer of a
group is active, and the others wait ([write-rule-design.md](write-rule-design.md), "Groups").
Peers without `group`, or with different groups, are all active, and they own different paths.

- Only the active peer gets `check`, `apply`, `call` and `refresh`, and writes state.
- The notice `owner` tells a registration its state: `first` (its peer is active) or
  `waiting`.
- An owner that becomes active applies all of the configuration.

## A lost owner

`on_lost` is a list of marks. Each mark answers one question.

| Mark | When the owner is lost |
|---|---|
| `stale` (default), `remove`, `keep` | the hub marks its state stale, removes it, or keeps it |
| `refuse` | the hub refuses each edit of configuration at the path, with `owner_lost`, until a peer with the same name registers the path again. Without the mark, the hub accepts the edit. |

```yaml
on_lost: [stale, refuse]
```

## Requests of the hub to a peer

`call`, `refresh`, `check` and `apply` have one form: a request with an id, a time
limit, a reply with `ok` or an error, and `cancel` at the time limit. A peer without a function
for the request answers `no_handler`.

## Tests

Each role, each entry of `handles`, each rule of "The operation" and each row of the tables gets a success and a failure
test through a real hub. The tests of `claim` and `subscribe` move to `register`.

## Remaining work

- The mark `refuse` in `on_lost`, and the state `active`. The hub answers `bad_value` to
  `refuse` now. For `call`, `refresh` and state writes, only the owner with the highest
  `priority` of a path is active now, also among peers with different names. For `check` and
  `apply`, each owner registration takes part, also among peers with the same name
  ([transaction-design.md](transaction-design.md)).
- `on_lost` is a list on the wire, and the hub uses its first mark. The libraries give one mark.
- The library does not take the roles from functions ("The library"). `Peer` gets events from
  `poll`, and a program gives the roles and `handles` itself. `libydbx` has callbacks, and it
  also takes `roles` and `handles` from the program.
- The second registration for a datastore with `config_from` is not sent by the library.
- No operation changes `priority`, `on_lost` or `refresh_ms` of an owner registration. A peer
  ends the registration and registers again, and the end follows `on_lost`. An update, or a
  `register` with the same `reg` and path as an update, is not decided.
- After `Peer` connects again, it does not write the data of an owner registration with a
  pattern or with more than one path again ([reconnect-design.md](reconnect-design.md)). This
  is also so when the registration has the role `subscriber` and the peer keeps the data.
  The program writes it.
- A subscriber with more than one path gets no subset of the schema
  ([peer-schema-design.md](peer-schema-design.md)). Its peer works as it does without a
  subset.
- The notice `owner` of a registration with more than one path has the first path only.
- Without a schema, a pattern step matches a member of a mapping. It does not match an entry
  of a list in the form `[key=value]`.
- An owner with `initial` gets all of the configuration as one `apply`. The hub then has no
  earlier edit to refuse if it fails. The result goes to `operational`. This is not built.
