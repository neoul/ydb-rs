# Local data of a peer

Status: proposed. Nothing of this document is built.

## Purpose

A program keeps the current values of a part of a datastore, and reads them without a
message to the hub. It can register a path in two ways:

1. **Kept subscription.** The hub sends the content of now and then each change. The peer
   puts them into its local tree.
2. **Kept claim.** The peer owns the path and provides its data. When the hub accepts an
   edit of the peer, the peer puts that edit into its local tree.

```text
kept subscription:  subscribe -> reply (schema) -> change ... -> synced -> change ...
kept claim:         claim     -> reply (schema) ;  edit -> reply ok -> apply own edit
                                          |
                                   local data tree <- local read
```

The tree holds the current values. It is not a history, and it does not hold events
(`Peer::event`). It is not the [configuration executor](executor-design.md): it applies
nothing to a system.

## Approaches

The tree is inside `Peer` (owner). Each message goes through `Peer`, so a program cannot
miss one, and all languages get the same behavior.

How the peer learns the lists. A message holds a list as a sequence, and does not say
which leaf is the key. Without the keys the peer cannot merge an entry into the entry that
it has.

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | The hub sends a reduced schema of the registered nodes with the reply | The peer builds the same schema nodes as the hub and uses the same merge code. No new message. |
| Tags | The hub writes `!yang!list:...` tags into the data | Also right for a datastore without a schema. But the IPC refuses tags today, the hub turns its data into plain values, and each `change` needs the tags added. |
| Files | The program loads the YANG modules of the hub | Each program needs the right files and revisions. |

A `local` notification for each change was also considered. The owner did not accept it,
because it does not fit the kinds of notification.

## The reduced schema

The `subscribe` and `claim` requests get an optional field `schema: true`. The reply of
such a request carries the field `schema`:

```yaml
type: reply
id: 1
status: ok
payload:
  schema:
    dev:ifs:
      kind: container
      children:
        dev:if:
          kind: list
          keys: [name]
          children:
            dev:name: {kind: leaf}
            dev:addr:
              kind: list
              keys: [ip]
              children:
                dev:ip: {kind: leaf}
            dev:tag: {kind: leaf-list}
```

| Field of a node | Content |
|---|---|
| the name | `module:name` |
| `kind` | `container`, `list`, `leaf-list`, `leaf` or `anydata` |
| `keys` | the key names of a list |
| `ordered-by` | `user`, only for a list or leaf-list that the user orders |
| `children` | the child data nodes |

- It holds no type, no default and no constraint. The hub does all checks.
- `choice` and `case` are not nodes. Their data nodes are children of the parent.
- It holds the nodes at and below the registered path, and the nodes above it. For a
  pattern with a wildcard, the part before the first wildcard is the path.
- A list in a list needs nothing more. A definition is at its place in the schema, so it
  is right for each entry of the outer list.
- The hub sends the reply before the content of now, so the schema is there in time.

The peer turns the field back into the schema nodes of the `ydb` crate (`SNode`), with a
type that accepts each value for a leaf. Its local tree uses them as the hub tree does.

A datastore without a schema sends no `schema` field.

## Interface

In Rust:

| Item | Meaning |
|---|---|
| `Peer::subscribe_kept(datastore, pattern)` | A subscription with the content of now, kept in the local tree |
| `Peer::claim_kept(datastore, path, priority, on_lost)` | A claim whose data is kept |
| `keep: bool` in `Request::Subscribe` and `Request::Claim` | The same for `Peer::start` |
| `Peer::local(datastore, path)` | Read the local tree. No message goes to the hub. |

`local` takes a path without a wildcard. It returns the content as YAML, or nothing if
there is no data, and the stale paths that touch the path. If no kept registration touches
the path, it is an error. So a program can tell "no data" from "not kept".

`unsubscribe` and `unclaim` end the registration. When the hub accepts them, the peer
removes the data that no other kept registration covers.

A registration without `keep` works as today.

## Rules of the local tree

- There is one tree for each datastore.
- The tree holds only what a kept pattern or a kept claim covers. The hub can send more
  than the pattern, so the peer cuts off the rest. The key leaves of a list entry stay.
- A kept subscription always asks for the content of now. It is complete after `synced`.
  The program gets the events as it does without `keep`.
- A `change` merges its payload at its path, or deletes the path.
- The peer changes the tree when it reads a message from the socket. This also happens
  while a function of `Peer` waits. So `local` can be newer than the last event that the
  program took.
- The peer remembers each edit that waits for its reply. On `ok` it applies the edit. So
  the tree has the edit when the edit function returns.
- The peer applies its own edit only to data that no kept subscription covers. For the
  covered data, the `change` of the hub comes before the reply.
- An edit with `ignore` does not go into the tree. The hub replies `ok` also when it
  dropped the edit.
- A kept claim does not ask for the content of now. A program that needs the data that the
  hub already has also keeps a subscription on the path.
- Two kept subscriptions of one peer must not overlap. The second one is an error, because
  each change would come two times.
- A `stale` notification marks the path. A change at or above the path removes the mark.
- When the connection is lost, the data stays and all of it is stale. `Peer` does not
  connect again.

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
the pattern, replace, delete, lists, a list in a list, leaf-lists and a provider that is
lost.

## Order of work

1. The `ydb` crate: encode and decode the reduced schema. Confirm that a tree with the
   decoded schema takes each value and merges as the hub tree does.
2. The hub: the `schema` field of the reply ([ipc-design.md](ipc-design.md)).
3. `Peer`: the tree, kept subscriptions, then kept claims, then `local`.
4. `libydbx`, then the packages.

## Remaining work

- All of "Order of work".
- Lists in a datastore without a schema. The reply has no schema, so the peer cannot know
  their keys.
- The reply of an edit does not name the data that the hub removed for `when` or `choice`
  (RFC 7950 §8.2). A kept claim without a kept subscription keeps that data.
- A claim of a higher priority takes the path away without a message to the old owner.
  The tree of the old owner keeps its values.
- A write below a stale mark leaves the whole mark in the peer. The hub splits it.
- No limit on the size of the local tree. The size of the reduced schema was not measured.
- No save of the local tree to disk.
- No new connection after a loss, so the data then stays stale.
