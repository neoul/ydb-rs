# `any` datastore with a lock

Status: built on 2026-12-13. The owner chose the scope (approach B) and approved the design.

## Intent

A datastore with `write_permission: any` holds data that no program owns, for example
configuration. Each peer can change it. A lock lets one peer make several changes while no
other peer changes the datastore. It is step 4 of [ipc-layers-design.md](ipc-layers-design.md),
part of O1 in [datastores.md](datastores.md).

## Approaches

| | Content | For | Against |
|---|---|---|---|
| A | `any` without a lock | smallest | two writers overwrite each other |
| **B** | A and `lock`, `unlock` | safe for several writers. No schema is needed. | no checks of the data |
| C | `Yangdb` in the hub: schema, `candidate`, `commit`, lock | the full design | large. `Yangdb` holds three stores in one object and copies a store for each transaction. |

The owner chose B on 2026-12-13. An `any` datastore can also have a schema ([schema-datastore-design.md](schema-datastore-design.md)),
saved data ([persist-design.md](persist-design.md)) and a candidate
([candidate-design.md](candidate-design.md)).

## Behavior

`yhub -D running:write_permission=any` makes the datastore. `-D NAME` stays an `owner`
datastore. The `welcome` message shows the permission.

| `op` | In an `any` datastore |
|---|---|
| `get`, `register` as a subscriber, `unregister` | as in an `owner` datastore |
| `edit` | each peer can send it, but see the lock. All entries apply, or none. `on_not_owner` has no effect. |
| `register` with the role `owner` | The owner does not write the data, and it does not keep other peers from a write. It answers `call`, and with a schema `check` and `apply` ([ipc-design.md](ipc-design.md), "A change that the owners apply"). The fields for the data of an owner are `bad_value`. |
| `call` | goes to the owner of the path, as in an `owner` datastore |
| `event` | `bad_value`: only for `owner` |
| `lock`, `unlock` | In an `owner` datastore: `bad_value`. |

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
| `lock` while the owners examine or apply a change of the datastore | `in_use` ([ipc-design.md](ipc-design.md), "A change that the owners apply") |
| the connection of the holder ends | the lock is free |

[errors.md](errors.md) has the codes `lock_denied` and `in_use`.

`ypeer merge`, `delete` and `remove` do not register as owner of the path in an `any` datastore.

The library gets `DatastoreSpec::any`, `Peer::lock` and `Peer::unlock`. `ypeer` gets the command `lock`, which holds
the lock until the user stops the program. An `unlock` command is not useful, because the lock
ends with the connection.

## Differences from RFC 6241

- The holder is a peer, not a NETCONF session (O3 of [datastores.md](datastores.md)). Until that changes, a daemon with several
  sessions must keep them apart itself.
- The rules for the lock of a candidate are in [candidate-design.md](candidate-design.md).
- There is no `kill-session`. No peer can break the lock of another peer.

## Tests

Each row of the two tables gets a test on the hub, with success and failure. `Peer::lock` and
`Peer::unlock` get a test through a real hub.

## Remaining work

Not built:

- partial lock (RFC 5717), a time limit for a lock, permission to write (O3 of [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack)
- a session id for the lock holder (O3 of [datastores.md](datastores.md))
- `copy` (see [candidate-design.md](candidate-design.md))
- events in an `any` datastore
- The setting `write_permission` tells who can send an `edit`: only the owner of the path, or
  each peer. It does not tell if a datastore has owners. The owner asked on 2026-12-22 to keep
  the name for now, and to decide it with the combined datastore
  ([datastore-pair-design.md](datastore-pair-design.md), "The combined datastore").
- An owner that writes state, `event` and `refresh` in an `any` datastore: they come with the
  combined datastore.
