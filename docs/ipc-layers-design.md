# IPC layers: messages and operations

Status: approved by the owner (2026-12-12). Steps 1 and 2 of the work order are built.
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

## The design

The layers, the message types, the datastore settings, the operations and the notifications
are described in [ipc-design.md](ipc-design.md), "Structure". This document keeps the problem,
the decision and the work order.

Decisions of the owner (2026-12-12): approach A, the write permission `owner` or `any` in place
of the write modes, and the operation name `event`.

## Library and command line

One word for one operation in all places. Steps 1 and 2 made these names.

| Before | Now |
|---|---|
| `Peer::write` | `Peer::merge`. New: `Peer::edit` for more than one change. |
| `Peer::request` | `Peer::call` |
| `Incoming::State` | `Incoming::Change` |
| `Incoming::Request`, `IncomingRequest` | `Incoming::Call`, `IncomingCall` |
| `ypeer put`, `request` | `ypeer merge`, `call` |
| `write_mode: provider`, `session` | `write_permission: owner`, `any` |

`Peer::merge`, `Peer::delete` and `Peer::remove` send an `edit` with one entry. `Peer::delete`
of a node that does not exist is an error (`invalid`), as `delete` of `Yangdb::apply` is.
`Peer::remove` accepts it (owner's direction, 2026-12-13).

## Work order

The owner approved the design and this order (2026-12-12).

1. Done: split `ipc/hub/mod.rs` by operation group.
2. Done: change the wire to `request`, `reply` and `notify`, with `edit` and
   `write_permission`. Old and new peers cannot talk to each other.
3. Done: measure the cost of `edit`, and use an undo log in place of the copy of the whole
   datastore ([ipc-design.md](ipc-design.md), "Cost of `edit`").
4. Done in part: `any` datastores with `lock` and `unlock`
   ([any-datastore-design.md](any-datastore-design.md)). Schema, `candidate`, `commit` and saved
   data are open (O1).

**Required by the owner:** this structure is the core logic of the IPC, and
[ipc-design.md](ipc-design.md) MUST explain it. Step 2 wrote it there.

## Remaining work

- The open part of step 4 (O1 in [architecture.md](architecture.md)).
- The other open points are in "Remaining work" of [ipc-design.md](ipc-design.md).
- Not read: RFC 6241 §4.3 to §4.4 (`rpc-error`) for the error fields of `reply`, RFC 5277,
  RFC 8639 and RFC 8641 (notifications and subscriptions), gNMI §3.5.
