# Threads of the hub

State: in work. Only the measurements of the hub with one thread are done. No option of this
document is built.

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
| `yhub --persist-thread` (`HubOptions::persist_thread`) | off | one thread writes the log and the snapshot of each saved datastore. |

The names are a proposal.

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

- The state thread does the `edit` and gives its record to the persist thread. Then it
  does the next message.
- The hub holds each message that it sends for that datastore (replies, notifications, the
  reply of `get`) until the record is on the disk. So an `edit` with the reply "ok" is on
  the disk, as today ([persist-design.md](persist-design.md)), and no peer sees data that
  is not saved.
- The persist thread writes the records that wait with one `fdatasync`.
- If a write fails, each `edit` that waits gets the error. The hub puts the tree back to
  the state that is on the disk, and the datastore takes no more `edit`, as today.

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
- The codec is about one half to two thirds of the time of the state thread.
- A large content of now stops the other peers for a long time.

## Order of work

0. Done: the measurements of the hub with one thread.
1. Split the hub from the codec: the hub takes a message that is read, and gives messages
   that are not written. No thread, and no change that a peer can see.
2. `persist_thread`.
3. `io_threads`: read the sockets and the YAML.
4. `io_threads`: write the YAML and the sockets, and split.
5. Measure again with each option, and decide the defaults.

## Remaining work

- Steps 1 to 5.
- The measurements ran one time on one machine. The peers of the load tests are threads of
  the test process, so they use processor time of the same machine.
- The time that the state thread needs to copy the content of now from the tree is not
  measured apart. The I/O threads do not make it shorter.
- No measurement with TCP.
- `validate=full` on another thread ([ipc-design.md](ipc-design.md) has the single thread
  as a limit).
