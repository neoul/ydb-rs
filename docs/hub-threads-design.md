# Threads of the hub

State: in work. The two options are built and measured. They are off by default.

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

For a trial and for the tests, the environment sets an option that the program left off:
`YDB_HUB_IO_THREADS` (a number) and `YDB_HUB_PERSIST_THREAD` (`1` or `nowait`).
`HubServer::new` reads them. The hub starts its threads when it runs the first time, so a
program can make the hub, fork, and then run it.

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

- The state thread has the listeners. It gives a new connection to one I/O thread, which
  has the connection to its end. So the messages of one connection keep their order.
- After the handshake of a connection, its I/O thread reads the YAML of each message and
  gives the result to the state thread. The handshake itself is read on the state thread.
- The state thread gives a message that is not written yet for the common operations: a
  reply, a `change` and its parts, the reply of `get` and its size check. The I/O thread
  writes the YAML. The state thread writes the YAML itself where the size of the message
  changes its state: a `call` that goes to its owner and the answer of the owner. It also
  writes the subset of a schema itself.
- The I/O thread closes a connection that sends or gets a message that is too large, or
  that does not read, and tells the state thread.
- The time of a message for the lease is the time when the state thread takes it.
- An I/O thread does first what the hub sends, and then reads. At most 4096 messages
  that are read wait for the state thread. So a peer waits, as with one thread, when the
  hub has too much work.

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

## Jobs (`job_threads`)

This is a second structure, built to compare it with `io_threads` (the owner asked for
it on 2026-12-16). It is on the branch `hub-job-pool`.

`yhub --job-threads N` (`HubOptions::job_threads`, `YDB_HUB_JOB_THREADS`) starts N threads
that do jobs. No connection belongs to a thread: each thread takes the next job that
waits. A hub has `io_threads` or `job_threads`, not the two.

```text
state thread                                  job thread 1..N
read the socket    -- read this YAML -->      read the YAML
the hub            <-- the message --
the hub            -- write this YAML -->     write the YAML, split
write the socket   <-- the bytes --
the hub            -- write these records --> write the logs, fdatasync
```

- The state thread has the sockets and the state. It reads and writes the sockets itself.
- A job reads the YAML of one message, or writes the YAML of the messages of one step, or
  writes the records that wait for the disk (with `persist_thread`).
- The jobs do not end in their order. So each connection has a place for each result, for
  each direction, and the state thread takes the results in the order of the places.
- One job at a time writes records. The next job takes all records that came in that time.

Measured one time on 2026-12-16 on the same machine, each column in one run. The columns
with threads have `PersistThread::Wait`:

| Load | No thread | `io_threads` 4 | `job_threads` 4 | `job_threads` 2 |
|---|---|---|---|---|
| 1 writer, small writes | 10,632 edits/s | 6,644 | 4,391 | 4,446 |
| 1 writer, 4 subscribers of all | 6,313 edits/s | 5,141 | 3,584 | 3,489 |
| 8 writers | 37,827 edits/s | 38,360 | 28,299 | 28,269 |
| 8 writers, 4 subscribers of all | 13,555 edits/s | 31,640 | 12,716 | 11,510 |
| 1 writer, 200 subscribers of all | 388 edits/s | 893 | 368 | 373 |
| 1 writer, writes of 31 KB | 159 edits/s | 142 | 148 | 152 |
| 4 writers, writes of 31 KB | 237 edits/s | 276 | 263 | 267 |
| 4 writers, writes of 31 KB, 4 subscribers of all | 125 edits/s | 167 | 166 | 159 |
| 8 writers, saved datastore | 714 edits/s | 2,905 | 2,744 | 2,739 |
| 32 writers, saved datastore | 715 edits/s | 11,333 | 10,811 | 10,847 |
| 4 local subscriptions of 100,000 entries | synced after 3.1 s | 2.7 s | 2.7 s | 2.7 s |

What the values show:

- For small messages, the jobs are slower than no thread (0.4 to 0.9 times). Each message
  is one job to a thread and one result back, and this costs more than the YAML of a
  small message. The state thread also keeps each read and write of a socket.
- For large messages and for the saved data, the jobs are as good as `io_threads`.
- `io_threads` is better or equal in each row but one (1 writer, writes of 31 KB, where
  the difference is small).

With `job_threads` 4, the loads of "Connections that stay" gave: at 750 edits/s a reply p50
of 0.45 to 0.59 ms and 20 to 24% processor time, and with a pause of 1 ms 5,340 to 5,400
edits/s, a reply p50 of 0.37 to 0.38 ms and 125% processor time. The memory was 4.3 to
5.5 MB.

Not tried: a job for many small messages at one time, and no job for a message below
some size. These can make the jobs faster for small messages.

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

### With `io_threads`

Measured one time on 2026-12-16 on the same machine, in one run for each value:

| Load | 0 | 2 | 4 |
|---|---|---|---|
| 1 writer, small writes | 10,425 edits/s | 6,625 | 6,454 |
| 1 writer, 4 subscribers of all | 6,228 edits/s | 5,346 | 4,731 |
| 8 writers | 36,793 edits/s | 46,452 | 37,409 |
| 8 writers, 4 subscribers of all | 13,493 edits/s | 24,470 | 30,065 |
| 1 writer, 200 subscribers of all | 381 edits/s | 562 | 862 |
| 1 writer, writes of 31 KB | 154 edits/s | 150 | 148 |
| 4 writers, writes of 31 KB | 220 edits/s | 262 | 263 |
| 4 writers, writes of 31 KB, 4 subscribers of all | 121 edits/s | 164 | 161 |
| 4 local subscriptions of 100,000 entries | synced after 3.1 s | 2.6 s | 2.7 s |
| a small `get` in that time waited at the most | 860 ms | 605 ms | 521 ms |

What the values show:

- The threads help when one change goes to many subscribers: 1.8 to 2.3 times the edits.
- One peer that asks and waits is slower (0.6 times): each message goes through two more
  threads.
- Large writes and a large content of now change little. The state thread still copies
  the content from the tree, and applies each write.
- The values of the first row for 0 differ by 7% from the table above. So a difference of
  this size between two columns is not a result.

### Connections that stay

`measure_kept_connections` runs `yhub` in its own process for 40 s in each case
(`YDB_LOAD_SECONDS=40`), with 8 writers that pause between their edits and 4 subscribers of
all. Measured one time on 2026-12-16 on the same machine. The values are those of the 4
parts of 10 s:

| Load | Value | No thread | `io_threads` 4 |
|---|---|---|---|
| 750 edits/s | reply p50 | 0.25 to 0.26 ms | 0.29 to 0.31 ms |
| | reply p99 | 0.50 to 0.76 ms | 0.50 to 0.57 ms |
| | processor time of the hub | 10 to 11% | 20 to 21% |
| 750 edits/s, 300 idle connections | reply p50 | 0.27 to 0.29 ms | 0.30 to 0.31 ms |
| | processor time of the hub | 12% | 20 to 22% |
| a pause of 1 ms, 300 idle connections | edits | 6,030 to 6,080/s | 5,510 to 5,560/s |
| | reply p50 | 0.20 ms | 0.32 to 0.33 ms |
| | processor time of the hub | 66 to 68% | 63 to 65% |
| all | memory of the hub | 4.1 to 4.6 MB | 4.9 to 5.4 MB |

No connection was lost, each subscriber got each change, and the memory did not grow. Some
replies took 33 to 41 ms, with and without threads. The cause is not known.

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
2. Done: the hub takes a message that is read, and gives messages that are not written.
3. Done: `io_threads`.
4. Decide the defaults. The owner decides this.

## Remaining work

- Step 4.
- `make test-rust` runs the tests of `ydb` a second time with the two options. The tests of
  the other languages run only without the options.
- `io_threads`: the queue of the messages that the hub sends to an I/O thread has no limit
  of its own. The limit of the send queue of a connection holds when the I/O thread takes
  the message.
- `io_threads`: the hub copies a reply before it gives it to the I/O thread.
- `job_threads` is a trial. Decide if it stays. It has no limit for the jobs that wait.
  If the hub ends while a job writes records, the hub waits for it and then writes the
  records that are left itself.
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
- The cause of single replies of 33 to 41 ms is not known. The longest measurement is 40 s.
- `validate=full` on another thread ([ipc-design.md](ipc-design.md) has the single thread
  as a limit).
