# IPC layers: messages and operations

Status: approved by the owner (2026-12-12). The work order is below. The wire is not changed yet.
The code and [ipc-design.md](ipc-design.md) still use the message types of today.

## Problem

Today the field `type` tells two things at the same time: how a message travels, and what the
sender wants.

- `state` is a write command from a peer, and a change notice from the hub.
- `get`, `claim`, `subscribe` and `peers` are one message type for each operation.
- `request` is a message type that names no operation.
- `response` and `ack` are both replies.

The `session` datastores will add operations (`commit`, `lock`, ...). Without a rule, some
operations become message types and some go inside `request`.

The write modes `provider` and `session` are also not clear. The names tell a kind of peer and
a kind of connection, not a rule.

## Approaches

| | Approach | Trade-off |
|---|---|---|
| **A** | Separate the layers on the wire: `request`, `reply`, `notify`, and `op` | The codec, the hub, the peer and the tests change. New functions add only an `op`. |
| B | Keep the wire, describe the layers in the documents | Small cost. The confusion stays in the wire and in the code. |
| C | One `reply` type, new operations under `request` | Two styles stay. |

The owner chose **A** (2026-12-12).

## The layers

The split follows the four layers of NETCONF (RFC 6241 §1.2: Secure Transport, Messages,
Operations, Content). This design adds a session layer for the handshake and keep-alive.

| Layer | Task | On the wire | Code |
|---|---|---|---|
| transport | move one byte string | frames | `ipc/transport.rs`, `ipc/addr.rs` |
| session | open and keep a connection | `hello`, `welcome`, `error`, `ping` | `ipc/session.rs`, `ipc/handshake.rs` |
| message | who gets it, is there an answer | `request`, `reply`, `notify` | `ipc/message.rs` |
| operation | what to do | `op` and its parameters | new `ipc/op.rs`, `ipc/hub/` |
| content | the data and its rules | `path`, `payload` | `ydb` core: `db.rs`, `yangdb.rs`, `schema/` |

`ipc/wire.rs` is the codec. It turns a message into wire YAML and back, for the session and
message layers.

Rules:

- A layer uses only the layer below it.
- A new function is a new `op` or a new parameter. It is not a new message type.
- One word has one meaning. `session` means only the layer of the handshake.

## Message layer

There are three message types.

| Type | Direction | Fields of the message layer |
|---|---|---|
| `request` | peer to hub. Hub to owner for `call` and `cancel`. | `op`, `id` (optional), `from` (only the hub writes it) |
| `reply` | the answer to a `request` | `id`, `to` (only owner to hub), `status`, `code`, `message`, `payload` |
| `notify` | hub to peer only | `sub`, `kind` |

- A `request` with an `id` gets exactly one `reply`. A `request` without an `id` gets none.
- A `notify` gets no answer.
- The `reply` does not repeat the `op`. The sender knows the `op` from the `id`.
- A `reply` comes from the hub or from the owner. The rules for `from`, `to`, deadlines,
  `owner_lost` and late answers do not change ([ipc-design.md](ipc-design.md), "Requests,
  answers and acknowledgements").
- A message that the hub cannot read as one of these gets the session message `error`.

```yaml
type: request          # peer -> hub
id: 11
op: get
datastore: operational
path: /sys

type: reply            # hub -> peer
id: 11
status: ok
payload: {fan: {speed: 10}}
stale: [/sys/fan]      # a result field of `get`

type: notify           # hub -> peer
sub: 3
kind: change
edit: delete           # merge (default) or delete
datastore: operational
path: /sys/fan
```

## Datastore settings

The write permission of a datastore tells who can change its content. It replaces the write
mode (owner's direction, 2026-12-12): `provider` becomes `owner`, and `session` becomes `any`.

| `write_permission` | Who can write | Also used here |
|---|---|---|
| `owner` | only the peer that owns the path by a claim | `claim`, `unclaim`, `event`, `call` |
| `any` | each permitted peer. If there is a lock, only the holder of the lock. | `lock`, `unlock`, `commit`, `discard` |

`any` does not remove authorization. Authorization (O6 in [architecture.md](architecture.md))
can refuse a peer later. The other settings do not depend on the write permission:

| Setting | Values | Meaning |
|---|---|---|
| `schema` | a schema name, or none | the YANG modules of the datastore |
| `validate` | `syntax` or `full` | `syntax` checks names, hierarchy and types. `full` also checks `must`, `when`, `mandatory` and the other constraints. |
| `persist` | a file, or none | the hub saves the content |

The default of `validate` is `syntax` for `owner` and `full` for `any` (my call). `operational`
is `owner` and `syntax`, because the semantic constraints can be broken there (RFC 8342 §5.3).
`running` is `any`, `full` and saved.

## Operation layer

One operation, `edit`, changes content in all datastores. The write permission decides who can
use it, not the form of the message.

```yaml
type: request
id: 12                  # optional
op: edit
datastore: running      # the same form for operational
edits:                  # all of them apply, or none
  - {op: merge,  path: /system, payload: {hostname: r1}}
  - {op: delete, path: /system/motd}
```

The `op` of an entry is `merge`, `replace`, `create`, `delete` or `remove`, with `insert` for
a list entry, as in `Yangdb::apply` ([yangdb-apply-design.md](yangdb-apply-design.md)).

In an `owner` datastore the peer must own every path of the `edit`. If it does not own one of
them, nothing changes. `on_not_owner: ignore` then drops the whole `edit` without an error.

The operations are in four groups. Only `edit` changes content.

| Group | `op` | What it does |
|---|---|---|
| read | `get`, `subscribe`, `unsubscribe`, `peers` | read content, or watch it |
| write | `edit` | change the stored content |
| ownership | `claim`, `unclaim` | tell who takes care of a path. No content changes, but `unclaim` follows `on_lost`. |
| delivery | `event`, `call`, `cancel` | `event` tells the subscribers that something happened, and the hub does not store it. `call` asks the owner to do something and returns its result, as a YANG `rpc` or `action` does (RFC 7950 §7.14, §7.15). |

The column "Answer from" tells who makes the `reply`.

| `op` | Parameters | `id` | Answer from | `write_permission` | Today |
|---|---|---|---|---|---|
| `get` | `datastore`, `path` | needed | hub | both | `get` |
| `subscribe` | `datastore`, `path`, `initial` | needed, it becomes `sub` | hub | both | `subscribe` |
| `unsubscribe` | `sub` | optional | hub | both | `unsubscribe` |
| `peers` | `name` | needed | hub | no datastore | `peers` |
| `edit` | `datastore`, `edits`, `ack`, `on_not_owner` | optional | hub | both | `state` |
| `claim` | `datastore`, `path`, `priority`, `on_lost` | optional | hub | `owner` | `claim` |
| `unclaim` | `datastore`, `path` | optional | hub | `owner` | `unclaim` |
| `event` | `datastore`, `path`, `payload` | optional | hub | `owner` | `event` |
| `call` | `datastore`, `path`, `payload`, `timeout_ms` | needed | owner of the path | `owner` | `request` |
| `cancel` | `target` (the `id` of the call) | not used | none | `owner` | `cancel` |

Operations for later, not built (O1 in [architecture.md](architecture.md)). All have an `id`
and the hub answers: `union_replace`, `validate`, `lock`, `unlock`, `commit`, `discard`,
`copy`. `commit` and `copy` name a source and a destination, and the destination is `any`.

An operation that the write permission does not allow gets `bad_request`. An `op` that the
hub does not know gets the new error code `unknown_op`.

### Notifications

| `kind` | Fields | Meaning | Today |
|---|---|---|---|
| `change` | `datastore`, `path`, `edit`, `payload` | the content changed, also the initial content | `state` with `sub` |
| `event` | `datastore`, `path`, `payload` | a provider sent an event | `event` with `sub` |
| `stale` | `datastore`, `path` | the data belongs to a provider that is gone | `stale` |
| `synced` | none | the initial content is complete | `synced` |

The order for one subscription does not change: `reply`, `change`, `stale`, `synced`, then
live notifications.

## Library and command line

One word for one operation in all places. These names are a proposal.

| Today | New |
|---|---|
| `Peer::write` | `Peer::merge`. New: `Peer::edit` for more than one change. |
| `Peer::request` | `Peer::call` |
| `Incoming::Request`, `IncomingRequest` | `Incoming::Call`, `IncomingCall` |
| `ypeer put`, `request` | `ypeer merge`, `call` |

`Peer::merge` and `Peer::delete` send an `edit` with one entry.
`Peer::event`, `get`, `claim`, `unclaim`, `delete`, `subscribe`, `unsubscribe`, `respond`, `peers` and
`poll` keep their names.

## The project

| Part | Task | State |
|---|---|---|
| `ydb` core | data tree, paths, YAML, XPath | built |
| `ydb` schema and `Yangdb` | YANG, validation, stores, edit operations | built as a library |
| IPC (`ydb/src/ipc`) | layers above | built for datastores without a schema, written by their owner |
| `ydb`, `yhub`, `ypeer` | command line tools | built |
| `any` datastores in the hub | O1 | design |
| `netconfd`, `gnmid`, command provider | protocol daemons | design |

The full picture of the daemons and datastores stays in [architecture.md](architecture.md).

## Work order

The owner approved the design and this order (2026-12-12).

1. Split `ipc/hub/mod.rs` by operation group: `read.rs` (get, subscriptions, peers,
   notifications), `write.rs`, `ownership.rs` and `delivery.rs` (events and calls). Move the
   tests to `tests.rs`. No behavior change, and the number of tests stays the same.
2. Change the wire to `request`, `reply` and `notify`, with `edit`, `write_permission` and the
   other names of this document. The codec, the hub, the peer, `ypeer`, `yhub` and the tests
   change in one pull request, because old and new peers cannot talk to each other.
3. O1: the `any` datastores and their operations.

**Required by the owner:** this structure is the core logic of the IPC. When the work is
complete, [ipc-design.md](ipc-design.md) MUST explain it: the layers, the three message types,
the datastore settings, the operation groups and the notifications. Step 2 writes it there,
and this document then keeps only the decisions and the history.

Each rule of the message and operation tables gets a test with a success case and a failure
case.

## Remaining work

- Nothing in this document is built.
- Not decided: the library and command line names (section "Library and command line").
- Not decided: whether `event` is possible in an `any` datastore.
- No replay of events: a subscriber that comes later does not get them. Decide this with
  `netconfd`, after RFC 5277 and RFC 8639 are read.
- The parameters of the operations for later are not defined. O1 defines them.
- [architecture.md](architecture.md) still uses the write modes. It changes with step 2.
- `mid` and `re` ([ipc-design.md](ipc-design.md), "Message id") belong to the message layer.
  Only `ping` has `mid` today.
- Not read: RFC 6241 §4.3 to §4.4 (`rpc-error`) for the error fields of `reply`, RFC 5277,
  RFC 8639 and RFC 8641 (notifications and subscriptions), gNMI §3.5.
