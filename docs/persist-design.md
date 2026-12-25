# Saved data of a hub datastore (`persist`)

Status: proposed on 2026-12-13 and changed the same day on the direction of the owner. The
owner approved it. Built on 2026-12-13.

## Intent

A datastore with `persist` keeps its data when the hub stops. An `edit` that the hub answers
with "ok" is on the disk.

## Approaches

| | Content | Cost of one change | Data lost at a crash |
|---|---|---|---|
| A | write the whole datastore after each `edit` | grows with the size (101 ms at 100,000 entries) | none |
| **B** | append each `edit` to a log, and write the whole datastore from time to time | about 1.4 ms | none |
| C | write the whole datastore each few seconds | almost none | the last seconds |

The owner chose B on 2026-12-13. The costs are from a measurement on 2026-12-13 (WSL2, ext4,
release build): an append with `fdatasync` took 1.4 ms.

## Configuration

```
yhub -D running:schema=device,persist=/var/ydb/running,persist_content=config
yhub -D operational:persist=/var/ydb/operational,restore=stale
```

| Key | Values | Meaning |
|---|---|---|
| `persist` | a directory | save the datastore there. The hub makes the directory. |
| `persist_content` | `all` (default), `config` | what is saved. `config` saves only `config true` nodes and needs a schema. |
| `restore` | `current` (default), `stale`, `after_load` | with `stale`, all data that the hub loads is marked stale. With `after_load`, the files hold the saved copy of the datastore, and the datastore starts empty ([owner-load-design.md](owner-load-design.md)) |

`DatastoreSpec` gets the fields `persist`, `persist_content` and `restore`. A path with `,`
cannot be given to `yhub`.

With `persist_content=config`, a write of state that changes no configuration does not touch the disk. The saved
configuration stays valid, because a constraint on configuration reads only configuration
(RFC 7950 §6.4.1).

The hub saves the list of the owners (`owners.yaml`, below). A restart does not apply `on_lost`.

The hub does not start if

- `persist_content` or `restore` has no `persist`, or `config` has no schema
- another process or another datastore uses the directory (a lock on the file `lock`)
- the saved data cannot be read, or the schema of the datastore refuses it

### Stale marks

A write below a stale mark takes only the written part out of the mark. The other
children on the way keep a mark. This applies to every stale mark, also after the loss of an
owner.

## Files

| File | Content |
|---|---|
| `snapshot.yaml` | the YAML dump of the tree, with its `!ydb!` tags. The first line is a comment with the number of the last change that it holds. |
| `log` | one YAML document for each `edit` after that: its number and its changes. The line `...` ends it. |
| `lock` | empty. The hub holds a lock on it while it runs. |
| `owners.yaml` | the list of the owner registrations of the datastore, without those that wait in their group: the name of the peer, the group and the paths of each ([owner-load-design.md](owner-load-design.md)). The hub writes a temporary file and renames it at each registration, at each `unregister`, and when a group gets another active peer. |

A record holds the changes that the `edit` made, not the request: each delete and each written
value. The deletes of RFC 7950 §8.2 are in it. So the replay needs no checks and gives the
same tree.

## Write

1. Apply the `edit` and check it, as today.
2. Append the record and call `fdatasync`.
3. Send the reply and the notifications.

With the option `persist_thread`, another thread does step 2, and the rules for a write
that fails are different ([hub-threads-design.md](hub-threads-design.md)).

If step 2 fails, the hub takes the `edit` back and answers `storage_failed`
([errors.md](errors.md)). No subscriber hears of it. After that the datastore refuses each `edit` until the hub
starts again, because the state of the file is not sure. It is possible that the refused
`edit` is on the disk and comes back at the next start.

## Snapshot

The hub writes a new snapshot when the log is larger than the last snapshot and larger than
1 MiB (a ydb-rs choice), and after a start that replayed a log. It writes a temporary file, calls
`fsync`, renames it, calls `fsync` on the directory and then empties the log. A record with a
number that the snapshot holds is skipped, so a crash between these steps does no harm.

The deletes of `on_lost: remove` are written the same way. If this write fails, the hub writes a
log line. The delete stays in memory, and the datastore then refuses each `edit`.

## Start

1. Read the snapshot.
2. Apply the records of the log. A last record without `...` is cut off: its `edit` got no
   reply. A bad record before it stops the start.
3. With a schema, check the tree at the level of the datastore.

4. Read `owners.yaml`. Each entry is a lost owner until its peer registers again. A file
   that is not a list of owners stops the start.

A lock of a datastore is not saved, because it ends with the connection.

## Cost

Measured on 2026-12-13 with `cargo test --release -p ydb --lib measure_persist_cost --
--ignored --nocapture` (WSL2, ext4; N entries of two leaves):

| N | one change | one snapshot | start (read the snapshot) |
|---|---|---|---|
| 100 | 1.3 ms | 4.6 ms | 1.5 ms |
| 10,000 | 1.4 ms | 13 ms | 30 ms |
| 100,000 | 1.5 ms | 78 ms | 0.43 s |

A change took 2 µs without `persist`.

State writes with `persist_content=config` that create nothing do not touch the disk
(`measure_state_write_cost`):

| N | one state leaf | one entry, written at the list path | the same, without `persist` |
|---|---|---|---|
| 100 | 17 µs | 96 µs | 54 µs |
| 10,000 | 17 µs | 12 ms | 5.9 ms |

The hub handles one message at a time, so other requests
wait during a change and a snapshot. The delay of the other requests is not measured.

## State and the log

With `persist_content=config`, a write of state can create a list entry. The entry and its keys
are configuration (the keys of a `config true` list, RFC 7950 §7.8.2). The log and the snapshot
must give the same tree. So:

- A change of configuration alone is logged as it is.
- A change that has state in it is logged by its result. The hub takes the configuration at the
  place of the change before and after it, in the same way as for a snapshot. If it changed, the
  log gets a delete of the place and the new configuration there.
- The place of a path into state is the last list entry above the state. The place of a `merge`
  of a list that the system orders is each written entry. An entry of an `ordered-by user`
  list stands for its list, so that the order stays.

Result: an entry that state created stays after a restart, with its keys and its configuration.
It stays also if its owner is gone. `config` is a property of the schema node and does not
say who made an entry. The hub does not record that (see "Remaining work").

## YAML round trip

The snapshot depends on this: the YAML dump of a tree, read into an empty tree, gives the same
tree. `ydb/tests/yaml_roundtrip.rs` checks it with 57 texts as values, keys and entries, with
empty nodes, tags, `!!omap` and an `ordered-by user` list. It is a set of cases, not a proof.
A dump of values only is not enough: it loses the `!ydb!` tags of the lists.

## Tests

- data is there after a restart: merge, replace, delete, lists with their order, with and
  without a schema
- the start: an incomplete last record, a bad record, data that the schema refuses, a directory in
  use, a setting that does not fit
- `persist_content=config`: state is not on the disk, configuration is
- `restore=stale`, and a write that takes only its part out of the mark
- a crash between the snapshot and the empty log
- a failed write: the `edit` is taken back, and the next one is refused

## Remaining work

- to apply `on_lost` after a restart
- the disk thread and several changes in one `fdatasync` are an option that is off
  ([hub-threads-design.md](hub-threads-design.md)). The `full` check is on the thread of
  the hub ([schema-datastore-design.md](schema-datastore-design.md)).
- backup, compression, encryption, the permissions of the files
- the copy to a standby hub ([redundancy-design.md](redundancy-design.md))
- `persist_content=config`: a write of state at a whole `ordered-by user` list, or a `replace`
  or `create` of a whole list, compares the whole list (cost grows with the list)
- `restore=stale`: a large list gets one mark for each entry after a write in it. A `get` of
  the list node itself does not name the marks of its entries. Sequences keep the whole mark.
- `on_lost: remove` keeps what other owners have below the path as values. In a datastore
  without a schema, a list there loses its `!ydb!` tag.
- the origin of an entry ([datastore-pair-design.md](datastore-pair-design.md))
