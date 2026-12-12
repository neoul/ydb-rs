# IPC layers: messages and operations

Status: design for the owner's approval (2026-12-12). No code follows this document yet.
The code and [ipc-design.md](ipc-design.md) still use the message types of today.

## Problem

Today the field `type` tells two things at the same time: how a message travels, and what the
sender wants.

- `state` is a write command from a peer, and a change notice from the hub.
- `get`, `claim`, `subscribe` and `peers` are one message type for each operation.
- `request` is a message type that names no operation.
- `response` and `ack` are both replies.

The `session` datastores will add operations (`apply`, `commit`, `lock`, ...). Without a rule,
some operations become message types and some go inside `request`.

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
- One word has one meaning. The word `session` is the exception that stays: the handshake
  layer and the write mode `session` ([architecture.md](architecture.md) §5.2).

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

## Operation layer

The column "Answer from" tells who makes the `reply`.

| `op` | Parameters | `id` | Answer from | Write mode | Today |
|---|---|---|---|---|---|
| `get` | `datastore`, `path` | needed | hub | both | `get` |
| `subscribe` | `datastore`, `path`, `initial` | needed, it becomes `sub` | hub | both | `subscribe` |
| `unsubscribe` | `sub` | optional | hub | both | `unsubscribe` |
| `claim` | `datastore`, `path`, `priority`, `on_lost` | optional | hub | `provider` | `claim` |
| `unclaim` | `datastore`, `path` | optional | hub | `provider` | `unclaim` |
| `merge` | `datastore`, `path`, `payload`, `ack`, `on_not_owner` | optional | hub | `provider` | `state` |
| `delete` | `datastore`, `path`, `ack`, `on_not_owner` | optional | hub | `provider` | `state` with `op: delete` |
| `publish` | `datastore`, `path`, `payload` | optional | hub | `provider` | `event` |
| `call` | `datastore`, `path`, `payload`, `timeout_ms` | needed | owner of the path | `provider` | `request` |
| `cancel` | `target` (the `id` of the call) | not used | none | `provider` | `cancel` |
| `peers` | `name` | needed | hub | no datastore | `peers` |

Operations of the `session` datastores, not built (O1 in [architecture.md](architecture.md)).
All have an `id` and the hub answers: `apply`, `union_replace`, `validate`, `lock`, `unlock`,
`commit`, `discard`, `copy`. `lock` and `unlock` name one datastore. `commit` and `copy` name a
source and a destination.

An operation in the wrong write mode gets `bad_request`. So `merge` and `delete` cannot write
a `session` datastore: a session writes with `apply`, with validation and locks. An `op` that
the hub does not know gets the new error code `unknown_op`.

### Notifications

| `kind` | Fields | Meaning | Today |
|---|---|---|---|
| `change` | `datastore`, `path`, `edit`, `payload` | the content changed, also the initial content | `state` with `sub` |
| `event` | `datastore`, `path`, `payload` | a provider published an event | `event` with `sub` |
| `stale` | `datastore`, `path` | the data belongs to a provider that is gone | `stale` |
| `synced` | none | the initial content is complete | `synced` |

The order for one subscription does not change: `reply`, `change`, `stale`, `synced`, then
live notifications.

## Library and command line

One word for one operation in all places. These names are a proposal.

| Today | New |
|---|---|
| `Peer::write` | `Peer::merge` |
| `Peer::event` | `Peer::publish` |
| `Peer::request` | `Peer::call` |
| `Incoming::Request`, `IncomingRequest` | `Incoming::Call`, `IncomingCall` |
| `ypeer put`, `event`, `request` | `ypeer merge`, `publish`, `call` |

`Peer::get`, `claim`, `unclaim`, `delete`, `subscribe`, `unsubscribe`, `respond`, `peers` and
`poll` keep their names.

## The project

| Part | Task | State |
|---|---|---|
| `ydb` core | data tree, paths, YAML, XPath | built |
| `ydb` schema and `Yangdb` | YANG, validation, stores, edit operations | built as a library |
| IPC (`ydb/src/ipc`) | layers above | built for `provider` datastores |
| `ydb`, `yhub`, `ypeer` | command line tools | built |
| `session` datastores in the hub | O1 | design |
| `netconfd`, `gnmid`, command provider | protocol daemons | design |

The full picture of the daemons and datastores stays in [architecture.md](architecture.md).

## Work order

1. Split `ipc/hub/mod.rs` (2187 lines) by operation group: claims and writes, subscriptions,
   calls. No behavior change.
2. Change the wire to `request`, `reply` and `notify`, with the names of this document. The
   codec, the hub, the peer, `ypeer`, the tests and `ipc-design.md` change in one pull
   request, because old and new peers cannot talk to each other.
3. O1: the `session` datastores and their operations.

Each rule of the message and operation tables gets a test with a success case and a failure
case.

## Remaining work

- Nothing in this document is built.
- Not decided: the library and command line names (section "Library and command line").
- Not decided: whether `publish` is possible in a `session` datastore.
- The parameters of the `session` operations are not defined. O1 defines them.
- `mid` and `re` ([ipc-design.md](ipc-design.md), "Message id") belong to the message layer.
  Only `ping` has `mid` today.
- Not read: RFC 6241 §4.3 to §4.4 (`rpc-error`) for the error fields of `reply`, RFC 5277,
  RFC 8639 and RFC 8641 (notifications and subscriptions), gNMI §3.5.
