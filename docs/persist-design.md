# Saved data of a hub datastore (`persist`)

Status: proposed on 2026-12-13. The owner chose approach B. The code does not exist yet.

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

`yhub -D running:write_permission=any,persist=/var/ydb/running`, or
`DatastoreSpec::persist` in the library. The value is a directory. The hub makes it if it does
not exist. A path with `,` cannot be given to `yhub`.

In this first part only an `any` datastore can have `persist` (my call). The data of an `owner`
datastore would come back without a claim, and nothing says if that data is stale.

The hub does not start if

- an `owner` datastore has `persist`
- another process or another datastore uses the directory (a lock on the file `lock`)
- the saved data cannot be read, or the schema of the datastore refuses it

## Files

| File | Content |
|---|---|
| `snapshot.yaml` | the whole datastore, and the number of the last change that it holds |
| `log` | one JSON line for each `edit` after that: its number and its changes |
| `lock` | empty. The hub holds a lock on it while it runs. |

A line holds the changes that the `edit` made, not the request: each delete and each written
value. The deletes of RFC 7950 §8.2 are in it. So the replay needs no checks and gives the
same tree.

## Write

1. Apply the `edit` and check it, as today.
2. Append the line and call `fdatasync`.
3. Send the reply and the notifications.

If step 2 fails, the hub takes the `edit` back and answers `storage_failed` (a new error
code). No subscriber hears of it. After that the datastore refuses each `edit` until the hub
starts again, because the state of the file is not sure. It is possible that the refused
`edit` is on the disk and comes back at the next start.

## Snapshot

The hub writes a new snapshot when the log is larger than the last snapshot and larger than
1 MiB (my call), and after a start that replayed a log. It writes a temporary file, calls
`fsync`, renames it, calls `fsync` on the directory and then empties the log. A line with a
number that the snapshot holds is skipped, so a crash between these steps does no harm.

## Start

1. Read the snapshot.
2. Apply the lines of the log. An incomplete last line is cut off: its `edit` got no reply. A
   bad line before it stops the start.
3. With a schema, check the tree at the level of the datastore.

A lock of a datastore is not saved, because it ends with the connection.

## Cost

A change of a saved datastore takes about 1.4 ms and no longer 2 µs. The hub handles one
message at a time, so other requests wait too. A snapshot of 100,000 entries stops the hub
for about 0.1 s. Measure both after the build.

## Tests

- data is there after a restart: merge, replace, delete, lists with their order, with and
  without a schema
- the start: an incomplete last line, a bad line, data that the schema refuses, a directory in
  use, `persist` on an `owner` datastore
- a crash between the snapshot and the empty log
- a failed write: the `edit` is taken back, and the next one is refused

## Remaining work

Everything above is open. Not in this design:

- `persist` for an `owner` datastore
- a disk thread, so that other requests do not wait (see also the `full` check in
  [schema-datastore-design.md](schema-datastore-design.md))
- several changes in one `fdatasync`
- backup, compression, encryption, the permissions of the files
- the copy to a standby hub (O8)
