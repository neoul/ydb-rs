# `any` datastore with a lock

Status: built on 2026-12-13. The owner chose the scope (approach B) and approved the design.

## Intent

A datastore with `write_permission: any` holds data that no program owns, for example
configuration. Each peer can change it. A lock lets one peer make several changes while no
other peer changes the datastore. It is step 4 of [ipc-layers-design.md](ipc-layers-design.md),
part of O1 in [architecture.md](architecture.md).

## Approaches

| | Content | For | Against |
|---|---|---|---|
| A | `any` without a lock | smallest | two writers overwrite each other |
| **B** | A and `lock`, `unlock` | safe for several writers. No schema is needed. | no checks of the data |
| C | `Yangdb` in the hub: schema, `candidate`, `commit`, lock | the full design | large. `Yangdb` holds three stores in one object and copies a store for each transaction. |

The owner chose B on 2026-12-13. C can use the lock of B.

## Behavior

`yhub -D running:write_permission=any` makes the datastore. `-D NAME` stays an `owner`
datastore. The `welcome` message shows the permission.

| `op` | In an `any` datastore |
|---|---|
| `get`, `subscribe`, `unsubscribe` | as in an `owner` datastore |
| `edit` | each peer can send it, but see the lock. All entries apply, or none. `on_not_owner` has no effect. |
| `claim`, `unclaim`, `event`, `call` | `bad_request`: only for `owner` |
| `lock`, `unlock` | new. In an `owner` datastore: `bad_request`. |

```yaml
type: request
id: 7                # needed
op: lock             # or unlock
datastore: running
```

The lock follows RFC 6241 §7.5 and §7.6:

| Case | Result |
|---|---|
| `lock`, no lock exists | the peer holds the lock |
| `lock`, a lock exists (also of the same peer) | `lock_denied`. The message names the holder. |
| `unlock` by the holder | the lock is free |
| `unlock`, no lock exists or another peer holds it | `lock_denied` |
| `edit` by a peer that is not the holder | `in_use`. The message names the holder. Nothing changes. |
| the connection of the holder ends | the lock is free |

`lock_denied` and `in_use` are new error codes, after the `error-tag` values `lock-denied` and
`in-use` (RFC 6241 Appendix A).

`ypeer merge`, `delete` and `remove` do not claim the path in an `any` datastore.

The library gets `DatastoreSpec::any`, `Peer::lock` and `Peer::unlock`. `ypeer` gets the command `lock`, which holds
the lock until the user stops the program. An `unlock` command is not useful, because the lock
ends with the connection.

## Differences from RFC 6241

- The holder is a peer, not a NETCONF session (O5). Until that changes, a daemon with several
  sessions must keep them apart itself.
- The hub has no `candidate`, so the rule about a changed `candidate` does not apply.
- There is no `kill-session`. No peer can break the lock of another peer.

## Tests

Each row of the two tables gets a test on the hub, with success and failure. `Peer::lock` and
`Peer::unlock` get a test through a real hub.

## Remaining work

Not built:

- partial lock (RFC 5717), a time limit for a lock, permission to write (O6)
- a session id for the lock holder (O5)
- schema, validation, `candidate`, `commit`, `copy` (approach C)
- saved data (`persist`): the data of an `any` datastore is lost when the hub stops
- events in an `any` datastore
