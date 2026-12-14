# Local data of a peer

Status: proposed. Nothing of this document is built.

The `local` message is on hold (owner). Its name does not fit the notifications: their
`kind` says what happened, and `local` says where the peer puts the data. The sections
that name it are open.

## Purpose

A program keeps the current values of a part of a datastore, and reads them without a
message to the hub. It can register a path in two ways:

1. **Kept subscription.** The hub sends the content of now and then each change. The peer
   puts them into its local tree.
2. **Kept claim.** The peer owns the path and provides its data. Each value that it sends
   and that the hub accepts goes into the local tree too.

```text
          ┌──────────────── peer ────────────────┐
          │            local data tree           │ <── local get
          │                  ^                   │
          └──────────────────┼───────────────────┘
                             │ one `local` message for each change
    own edits ─────────────> hub <───────────── edits of other peers
```

The tree holds the current values. It is not a history, and it does not hold events
(`Peer::event`). It is not the [configuration executor](executor-design.md): it applies
nothing to a system.

## Approaches

Where the tree is:

| | Approach | Result |
|---|---|---|
| **A (chosen by the owner)** | Inside `Peer` | Each message goes through `Peer`, so the program cannot miss one. All languages get the same behavior. |
| B | A `Mirror` object beside `Peer` | The program gives it each event and each write. A missed one makes the values wrong, in each language again. |

Where the content of the tree comes from:

| | Approach | Result |
|---|---|---|
| **1 (proposed)** | Only from the hub. The hub also sends the accepted edits of a kept claim back to its owner. | The hub tree and the local tree follow one order. A refused or ignored edit is never stored. |
| 2 | The peer stores its own edits when the hub replies `ok` | With a subscription on the same path, the peer applies an edit two times. It does not hear of the data that the hub deletes for its schema (RFC 7950 §8.2). |

How the peer learns the list keys (see "The `local` message"):

| | Approach | Result |
|---|---|---|
| **1 (proposed)** | Each `local` message names the keys of its lists | Right for schema lists, for lists without a schema and for new lists. |
| 2 | The program loads the YANG modules of the hub | Each program must have the right files. A datastore without a schema has none. |
| 3 | The peer sends `get` after each change | One more message for each change. The result can be newer than the change. |

## Interface

In Rust:

| Item | Meaning |
|---|---|
| `Peer::subscribe_kept(datastore, pattern)` | A subscription with the content of now, kept in the local tree |
| `Peer::claim_kept(datastore, path, priority, on_lost)` | A claim whose data is kept |
| `keep: bool` in `Request::Subscribe` and `Request::Claim` | The same for `Peer::start` |
| `Peer::local(datastore, path)` | Read the local tree. No message goes to the hub. |

`local` takes a path without a wildcard. It returns the content as YAML, or nothing if
there is no data, and the stale paths that touch the path, as `get` does. If no kept
registration touches the path, it is an error. So a program can tell "no data" from
"not kept".

`unsubscribe` and `unclaim` end the registration. When the hub accepts them, the peer
removes the data that no other kept registration covers.

A registration without `keep` works as today.

## Rules of the local tree

- There is one tree for each datastore.
- The tree holds only what a kept pattern or a kept claim covers. The hub can send more
  than the pattern, so the peer cuts off the rest. The key leaves of a list entry stay.
- The peer changes the tree when it reads a `local` message, in the order of the
  messages. This also happens while a function of `Peer` waits for a reply. So `local`
  can be newer than the last event that the program took.
- The hub sends the `local` message of an edit before the reply. So the tree has an edit
  of this peer when the edit function returns.
- The data of a kept subscription is complete after the event `synced`.
- A kept claim does not ask for the content of now. Data that the hub held before the
  claim is not in the tree. A program that needs it also keeps a subscription on the path.
- After a claim, the tree follows the hub. It also gets the changes of another owner
  that takes the path, and the changes of other peers in an `any` datastore.
- When the connection is lost, the data stays and all of it is stale. `Peer` does not
  connect again.

## The `local` message

A connection with a kept registration gets the notification `local`. The hub sends **one**
`local` message for each change, also when more than one registration covers it. So the
peer applies each change one time.

| Field | Content |
|---|---|
| `datastore`, `path`, `edit`, `payload` | as in `change` |
| `subs` | the kept subscriptions that the change concerns. It is empty for a kept claim only. |
| `lists`, `leaf-lists` | the lists on the path and in the payload, with their keys |
| `stale` | the stale marks of the hub that touch the path, after the change |
| `reset` | the payload is all the content at the path, not a merge |

- The peer applies the message, then makes one `change` event for each entry of `subs`.
  So a kept subscription gets no separate `change` message.
- The content of now for a new registration has `reset: true`. The peer replaces the node,
  so an overlapping registration gets no double entries in a list without keys.
- A new stale mark also comes as a `local` message.
- The peer takes the stale marks from `stale`. It does not compute them. A write below a
  mark splits the mark in the hub, and only the hub has all the siblings.

### Lists

The hub sends a list as a sequence:

```yaml
ifs:
  if:
    - {name: e0, mtu: 1500}
```

A later change can have the path `/dev:ifs/if[name=e0]/mtu`, or a merge at `/dev:ifs`
with one more entry. The content does not say that `name` is the key. So the message
names it, from the tree of the hub:

```yaml
lists:
  - {path: /dev:ifs/if, keys: [name]}
leaf-lists:
  - {path: /dev:ifs/tag}
```

The path of a definition has node names and no predicate. So one definition is right for
each entry of an outer list. The definitions include the lists above the path of the
message. The peer marks each list with its definition when it makes the node.

The IPC has no `insert`, so the order of a user-ordered list needs no other field.

## C library and packages

| | Kept registration | Local read |
|---|---|---|
| C | `ydbx_subscribe_kept`, `ydbx_claim_kept`, flag `YDBX_KEEP` of `ydbx_request` | `ydbx_local` |
| C++, Python | argument `keep` | `local` |
| Go | field `Keep` of `Request`, `SubscribeKept`, `ClaimKept` | `Local` |
| Node | option `keep` | `local` |

No struct changes and no function changes, so `YDBX_ABI_VERSION` stays 2.

## Tests

Each rule above gets a success case and a failure case against a real hub. The main test
compares `local` with `get` of the hub after a series of edits: merge at, above and below
the pattern, replace, delete, lists of a schema, nested lists, leaf-lists, a provider
that is lost, and a datastore without a schema.

## Order of work

1. The `ydb` tree: read the keys of a list node, and confirm that a marked list merges
   as the hub tree does. Do this for a datastore with and without a schema.
2. The hub: the `local` message ([ipc-design.md](ipc-design.md)).
3. `Peer`: the tree, kept subscriptions, then kept claims, then `local`.
4. `libydbx`, then the packages.

## Remaining work

- A new design of the `local` message, its name and its fields.
- All of "Order of work".
- No limit on the size of the local tree.
- No notice to a program that only wants "the local data of a claim changed".
- No save of the local tree to disk.
- No new connection after a loss, so the data then stays stale.
