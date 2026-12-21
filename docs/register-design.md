# `register`: one operation for what a peer does at a path

Status: the owner decided on 2026-12-21 that `register` replaces `claim` and `subscribe`, with
four roles. Nothing is built. "Fields" and the sections after it are a proposal.

## Intent

A peer tells the hub what it does at a path. Until now two operations did this. `claim` said "I
write this path". `subscribe` said "send me the content and the changes". The delivery of a
configuration change adds two more tasks: to examine a change and to apply it
([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack). A daemon usually does all of them at the same path. So one operation with a list
of roles replaces the two.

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
roles: [subscriber, validator, applier, owner]
priority: 10
```

| Role | What the peer does | Was |
|---|---|---|
| `subscriber` | gets the content and each change | `subscribe` |
| `validator` | examines a change of configuration: `check` | new |
| `applier` | applies a change of configuration: `apply`, `revert` | new |
| `owner` | writes the state, sends events, answers `call` and `refresh` | `claim` |

- `roles` has one role or more.
- `unregister` with `reg` ends the registration. It replaces `unclaim` and `unsubscribe`.
- A notice has `reg` in place of `sub`.
- A peer can have more than one registration.
- With `owner`, the path is a fixed path, and the registration is for the path and all below it.
  Without `owner`, the path can be a pattern, as that of a subscription now.
- `owner` needs a datastore where a provider can write. `validator` and `applier` need a
  datastore where clients write the configuration, with a schema
  ([datastore-pair-design.md](datastore-pair-design.md)). A role that the datastore cannot
  have gets `bad_value`.
- With `running` and `operational`, a provider sends two registrations: `owner` in `operational`,
  and the other roles in `running`. With one datastore it sends one.

Examples:

```yaml
# ypeer: only reads
{op: register, reg: 1, datastore: running, path: /interfaces/**, roles: [subscriber]}
# the executor: applies configuration, writes no state
{op: register, reg: 1, datastore: running, path: /interfaces/**, roles: [applier], priority: 5}
```

## The library

`Peer::register(datastore, path, options, functions)` is the one function. The library takes
the roles from the functions that the program gives:

| Function | Role |
|---|---|
| `on_change` | `subscriber` |
| `check` | `validator` |
| `apply` | `applier` |
| `call`, `refresh`, or the option `own` | `owner` |

If the datastore has `config_from` and the program gives `check` or `apply`, the library sends
the second registration to that datastore. So a program has one call for both arrangements.
`Peer::claim`, `Peer::subscribe` and the functions like them in the bindings go away.

## Fields

The aim is that a field has one meaning for all roles, and that few fields are for one role
only.

| Field | Values | Meaning | Was |
|---|---|---|---|
| `priority` | a number, default 0 | the higher value comes first: it is the owner, and it gets `apply` first | `priority` of `claim` |
| `initial` | `true`, `false` | send the content of now first. An applier gets it as its first `apply`. | `initial` of `subscribe` |
| `tags`, `schema` | as now | the form of the content that the peer gets | `subscribe` |
| `on_lost` | a list, see "A lost peer" | what the hub does when the peer is lost | `on_lost` of `claim` |
| `preempt`, `restore` | as now | see "Active and waiting" | `claim` |
| `refresh_ms` | a number | a `get` asks the owner for fresh data | `claim` |

- A validator or an applier gets the content and the changes, because it needs the data near a
  change. It needs no `subscriber` role. `subscriber` adds the `change` events for the program.
- `refresh_ms` is the one field for one role only. Without `owner` it is `bad_value`.
- A registration that gets no content ignores `initial`, `tags` and `schema`.

## Active and waiting

A claim is the owner of its path, or it waits
([preempt-design.md](preempt-design.md)). The same idea serves the appliers.

| Role | Who is active |
|---|---|
| `owner` | one registration for a path: the highest `priority` of all peers |
| `validator`, `applier` | one registration for each peer name: the highest `priority` of the peers with that name. Peers with different names are all active. |
| `subscriber` | each registration |

- Peers with the same name are copies of one program ([ipc-design.md](ipc-design.md)). So one
  copy applies a change, and each program with another name applies it too.
- Only an active registration gets `check`, `apply`, `call` and `refresh`.
- `preempt` and `restore` have the meaning that they have now, for each role with one active
  registration.
- The notice `active` replaces the notice `owner`. It has `reg`, the role, and `true` or `false`.
  An applier that gets `active: true` applies all of the configuration.

## A lost peer

`on_lost` is a list of marks. Each mark answers one question.

| Mark | Role | When the peer is lost |
|---|---|---|
| `stale` (default), `remove`, `keep` | `owner` | the hub marks its state stale, removes it, or keeps it |
| `refuse` | `validator`, `applier` | the hub refuses each edit of the path, until a peer with the same name registers again. Without the mark, the hub accepts the edit. |

```yaml
on_lost: [stale, refuse]
```

The error code of a refused edit is `applier_lost`, next to `owner_lost`.

## Requests of the hub to a peer

`call`, `refresh`, `check`, `apply` and `revert` have one form: a request with an id, a time
limit, a reply with `ok` or an error, and `cancel` at the time limit. A peer without a function
for the request answers `no_handler`.

## Tests

Each role, each rule of "The operation" and each row of the tables gets a success and a failure
test through a real hub. The tests of `claim` and `subscribe` move to `register`.

## Remaining work

- All of this document. Nothing is built.
- The owner did not confirm "Fields", "Active and waiting", "A lost peer" and the names `reg`,
  `active` and `applier_lost`.
- The commands of `ypeer` and the functions of the four bindings for `register`.
- The handshake has `roles` (provider, consumer) for a peer. Their relation to the roles of a
  registration is not decided.
- The other documents of ydb-rs name `claim` and `subscribe`. They change when the code changes.
- The order of the work: `register` comes before `check` and `apply` are built.
- An applier with `initial` gets all of the configuration as one `apply`. The hub then has no
  earlier edit to refuse if it fails. The result goes to `operational`.
