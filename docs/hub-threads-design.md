# Threads of the hub

State: in work. `persist_thread` is built. `io_threads` is not built.

## Purpose

The hub does all its work on one thread: it reads the sockets, reads the YAML of each
message, changes the datastores, writes the YAML of each message, writes the sockets and
saves the data. So one large message or one `fdatasync` stops all peers for its time.

Two options move work to other threads. With the two options off, the hub works as it does
today. The owner decided to build the options first and to measure them then
(2026-12-16).

## The options

| Option | Default | With the option |
|---|---|---|
| `yhub --io-threads N` (`HubOptions::io_threads`) | 0 | N threads read and write the sockets, read and write the YAML, and split a large content. |
| `yhub --persist-thread` (`HubOptions::persist_thread`, `PersistThread::Wait`) | off | one thread writes the log and the snapshot of each saved datastore. The hub sends no message before its data is on the disk. |
| `yhub --persist-thread=nowait` (`PersistThread::NoWait`) | off | the same thread, and the hub sends each message at once. |

`io_threads` is a proposal.

## What stays on one thread

One thread has the state of the hub: the connections, the claims, the subscriptions, the
datastores, the requests and the locks. It does each message from its start to its end. So
these rules of [ipc-design.md](ipc-design.md) stay as they are:

- The reply of `get` and the content of now are the content of one moment.
- No other message of a subscription comes between the parts of a large content.
- The order of the messages of one subscription.
- An `edit` changes all or none.
- Only the hub decides the owner of a path.
- A `commit` changes two datastores in one step.

The check `validate=full` stays on this thread. Its result decides if the `edit` is done,
and it reads the tree with the changes of the `edit`.

## Threads for the sockets and the YAML (`io_threads`)

```text
I/O thread 1..N                    state thread
read the socket, read the YAML --> the hub
write the YAML, split, write   <-- the messages to send
```

- One I/O thread has each connection from its start to its end. So the messages of one
  connection keep their order.
- The state thread gets a message that is read, and gives messages that are not written
  yet. The rules that need the size of a message go to the I/O thread, because the size is
  known only there: the reply that is too large, and the parts of a `change` and of a subset
  of a schema.
- The time of a message for the lease is the time when the I/O thread read it.

## A thread for the saved data (`persist_thread`)

`write` copies a record to the memory of the operating system. `fdatasync` waits until the
disk has it, and this is the slow step (1.4 ms on the test machine). Without the option, the
hub calls `fdatasync` for each `edit` and does nothing else in that time.

With the option, the hub does the `edit` in its tree, gives a copy of the record to the
persist thread, and does the next message. The persist thread writes the records that wait
and calls `fdatasync` one time for each log. The thread writes the snapshot too. One thread
serves all datastores of the hub. When the hub ends, it waits until the thread wrote each
record.

### `PersistThread::Wait`

The hub holds each message that it makes (a reply, a notification, the reply of `get`, for
each datastore) until each record that was given before is on the disk. The messages keep
their order. So an `edit` with the reply "ok" is on the disk
([persist-design.md](persist-design.md)), and no peer sees data that is not saved. A message
waits at the most for one `fdatasync` more than without the option.

If a write fails:

- Each `edit` of that datastore that is not on the disk gets the error `storage_failed`.
- The hub takes these edits back, the latest first. Nobody heard of them.
- The datastore takes no more `edit`, as without the option.
- The hub drops each other message that it held after the first of these edits, because
  the message can have data of them. It closes the connections of these messages. Such a
  peer connects again and gets the content of now ([reconnect-design.md](reconnect-design.md)).

### `PersistThread::NoWait`

The hub sends each message at once. This is for data that can lose its last changes.

- If the hub or the machine stops, an `edit` with the reply "ok" can be lost. The time is
  short: the thread writes a record as soon as it gets it.
- If a write fails, the hub does not take the edits back, because the peers heard of them.
  The datastore takes no more `edit`.

## Tokio

Not used (my call, 2026-12-16). The reasons:

- The work to move is processor work (YAML) and `fdatasync`. A thread and a channel of the
  standard library do this. Tokio is for many connections that wait.
- The hub uses `mio`, and tokio is built on `mio`.
- `Peer` and the hub use the same transport code, and `Peer` has no runtime, for the C ABI
  ([nonblocking-design.md](nonblocking-design.md)). A hub with tokio needs a second copy
  of each transport.
- The size that tokio adds to the programs is not measured.

Decide this again when a transport with TLS, QUIC or WebSocket comes. The I/O threads are
apart from the state thread, so only they change then.

## Measurements

`ydb/tests/hub_load.rs` has the load tests, and `measure_codec_share` in
`ydb/src/ipc/hub/tests.rs` measures the part of the codec. They are not checks and do not
run with the other tests:

```sh
cargo test --release -p ydb --test hub_load -- --ignored --nocapture --test-threads 1
cargo test --release -p ydb --lib measure_codec_share -- --ignored --nocapture
```

The hub with one thread, measured one time on 2026-12-16 (release build, AMD Ryzen 7 5800H,
16 threads, WSL2, ext4, unix sockets, the peers in the same process):

| Load | Result |
|---|---|
| 1 writer, small writes | 9,743 edits/s |
| 1 writer, 4 subscribers of all | 5,936 edits/s |
| 8 writers | 32,579 edits/s |
| 8 writers, 4 subscribers of all | 11,433 edits/s |
| 1 writer, 200 subscribers of all | 345 edits/s |
| 1 writer, saved datastore | 629 edits/s |
| 8 writers, saved datastore | 700 edits/s |
| 32 writers, saved datastore | 716 edits/s |
| 1 writer, writes of 31 KB | 132 edits/s (4.0 MB/s) |
| 4 writers, writes of 31 KB | 206 edits/s (6.3 MB/s) |
| 4 writers, writes of 31 KB, 4 subscribers of all | 107 edits/s (3.2 MB/s) |
| 4 local subscriptions of 10,000 entries | synced after 0.29 s. A small `get` of another peer waited 37 ms at the most. |
| 4 local subscriptions of 100,000 entries | synced after 3.7 s. A small `get` of another peer waited 545 ms at the most. |

The part of the codec in the time of the hub for one `edit`, without sockets:

| Message | Whole | Read the request | Write the messages | Codec |
|---|---|---|---|---|
| small `edit` | 7.7 µs | 4.7 µs | 0.3 µs | 64% |
| small `edit`, 4 subscribers | 11.7 µs | 4.6 µs | 3.4 µs | 68% |
| `edit` of 31 KB | 4.0 ms | 1.7 ms | 0.001 ms | 44% |
| `edit` of 31 KB, 4 subscribers | 7.2 ms | 2.0 ms | 1.8 ms | 53% |

What the values show:

- A saved datastore does about 700 edits/s with each number of writers. One `fdatasync`
  for each `edit` is the limit.

### With `persist_thread`

Small writes of a saved datastore, measured one time on 2026-12-16 on the same machine:

| Load | Off | `Wait` | `NoWait` |
|---|---|---|---|
| 1 writer | 687 edits/s | 638 edits/s | 8,922 edits/s |
| 8 writers | 726 edits/s | 2,970 edits/s | 34,564 edits/s |
| 8 writers, 4 subscribers of all | 703 edits/s | 3,187 edits/s | 13,685 edits/s |
| 32 writers | 719 edits/s | 12,278 edits/s | 36,013 edits/s |

`NoWait` is as fast as a datastore that is not saved. With one writer, `Wait` cannot be faster: the writer sends its next `edit` after the reply,
so each `fdatasync` has one record.

- The codec is about one half to two thirds of the time of the state thread.
- A large content of now stops the other peers for a long time.

## Order of work

0. Done: the measurements of the hub with one thread.
1. Done: `persist_thread`.
2. Split the hub from the codec: the hub takes a message that is read, and gives messages
   that are not written. No thread, and no change that a peer can see.
3. `io_threads`: read the sockets and the YAML.
4. `io_threads`: write the YAML and the sockets, and split.
5. Measure again with each option, and decide the defaults.

## Remaining work

- Steps 2 to 5.
- `Wait` holds the messages of all datastores, not only those of the datastore with a
  record that waits. A hold for each datastore needs a rule for the order of the messages
  of one connection.
- `Wait`, a write that fails: the hub takes back an `edit`. It does not take back another
  change of the tree that came after it and is not saved by its own record, for example a
  write of state with `persist_content=config`. A `commit` whose write of the target
  fails gets the error, and the candidate is not put back.
- The hub makes the text of a snapshot on the state thread. Only the write of the file is
  on the persist thread.
- With the persist thread, the hub does not know that the write of a snapshot failed. It
  makes the next snapshot when the log is long again.
- A real disk error with the thread is not tested. The tests give the thread a file that
  cannot be written.
- A peer cannot ask for one `edit` to wait or not to wait. The option is for the whole
  hub.
- The measurements ran one time on one machine. The peers of the load tests are threads of
  the test process, so they use processor time of the same machine.
- The time that the state thread needs to copy the content of now from the tree is not
  measured apart. The I/O threads do not make it shorter.
- No measurement with TCP.
- `validate=full` on another thread ([ipc-design.md](ipc-design.md) has the single thread
  as a limit).
