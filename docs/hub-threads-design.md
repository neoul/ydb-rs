# Threads of the hub

State: built and measured. The option is off by default.

## Purpose

The hub does all its work on one thread: it reads the sockets, reads the YAML of each
message, changes the datastores, writes the YAML of each message and writes the sockets. So
one large message stops all peers for its time.

An option moves work to other threads. The owner decided to build it first and to measure it
then (2026-12-16).

## The option

| Option | Default | With the option |
|---|---|---|
| `yhub --io-threads N` (`HubOptions::io_threads`) | 0 | N threads read and write the sockets, read and write the YAML, and split a large content. |

For a trial and for the tests, the environment variable `YDB_HUB_IO_THREADS` (a number)
sets the option if the program left it off. `HubServer::new` reads it. The hub starts its threads when it runs the first time, so a
program can make the hub, fork, and then run it.

## What stays on one thread

One thread has the state of the hub: the connections, the registrations, the datastores, the
requests and the locks. It does each message from its start to its end. So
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

## Tokio

Not used (my call, 2026-12-16). The reasons:

- The work to move is processor work (YAML). A thread and a channel of the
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

The codec is about one half to two thirds of the time of the state thread. A large content of now
stops the other peers for a long time.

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

## Order of work

1. Done: the measurements of the hub with one thread.
2. Done: the hub takes a message that is read, and gives messages that are not written.
3. Done: `io_threads`.
4. Decide the default. The owner decides this.

## Remaining work

- Step 4.
- `make test-rust` runs the tests of `ydb` a second time with the option. The tests of
  the other languages run only without it.
- `io_threads`: the queue of the messages that the hub sends to an I/O thread has no limit
  of its own. The limit of the send queue of a connection holds when the I/O thread takes
  the message.
- `io_threads`: the hub copies a reply before it gives it to the I/O thread.
- The measurements ran one time on one machine. The peers of the load tests are threads of
  the test process, so they use processor time of the same machine.
- The time that the state thread needs to copy the content of now from the tree is not
  measured apart. The I/O threads do not make it shorter.
- No measurement with TCP.
- The cause of single replies of 33 to 41 ms is not known. The longest measurement is 40 s.
- `validate=full` on another thread ([ipc-design.md](ipc-design.md) has the single thread
  as a limit).
