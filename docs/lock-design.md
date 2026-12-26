# The lock of a datastore

Status: built on 2026-12-13. The owner chose the scope (approach B) and approved the design.

## Intent

Each peer can change the configuration of a datastore. A lock lets one peer make several
changes while no other peer changes the datastore. It is step 4 of
[ipc-layers-design.md](ipc-layers-design.md), part of O1 in [datastores.md](datastores.md).
[write-rule-design.md](write-rule-design.md) says who writes a node.

## Approaches

| | Content | For | Against |
|---|---|---|---|
| A | no lock | smallest | two writers overwrite each other |
| **B** | A and `lock`, `unlock` | safe for several writers. No schema is needed. | no checks of the data |
| C | `Yangdb` in the hub: schema, `candidate`, `commit`, lock | the full design | large. `Yangdb` holds three stores in one object and copies a store for each transaction. |

The owner chose B on 2026-12-13. A datastore can also have a schema ([schema-datastore-design.md](schema-datastore-design.md))
and a candidate
([candidate-design.md](candidate-design.md)).

## Behavior

Each datastore has one lock. The lock stops an `edit` of a peer that is not the holder. It
does not stop an owner at its own paths: its state
([write-rule-design.md](write-rule-design.md), "The rule") and its configuration
([owner-edit-design.md](owner-edit-design.md)). This differs from RFC 6241 §7.5.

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
| `edit` by an owner with each entry at its own paths | the lock does not stop it |
| `lock` while the owners examine or apply a change of the datastore | `in_use` ([ipc-design.md](ipc-design.md), "A change that the owners apply") |
| the connection of the holder ends | the lock is free |

[errors.md](errors.md) has the codes `lock_denied` and `in_use`.

`ypeer merge`, `delete` and `remove` register as the owner of the path only with `--owner`.

The library gets `Peer::lock` and `Peer::unlock`. `ypeer` gets the command `lock`, which holds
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
- A lock of a path, not of the whole datastore.
