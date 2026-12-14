# Requests that do not block

Status: built in `ydb`, `libydbx` and the language packages (steps 1 to 4). How an
application uses it is in [event-loop.md](event-loop.md). This design answers item O16 of [architecture.md](architecture.md): can `ydb` and
`ydbx` support calls that do not block, and use by many threads?

## Goal

One thread with one event loop can do these things with one `Peer`:

- have many requests that wait for a reply at the same time
- get notifications while a `call` waits
- cancel a `call`
- `call` a path that the same peer serves

"Does not block" does not mean that a program asks again and again. The program watches the
fd of the peer (`Peer::fd`). The fd becomes readable when something arrives. The program then
takes it with `poll`.

## Before this design

Read in `ydb/src/ipc/` (`peer.rs`, `transport.rs`, `hub/`) on 2026-12-14.

| Part | Before |
|---|---|
| socket | does not block |
| events | do not block: `fd` and `poll(Duration::ZERO)` |
| a request of `Peer` | blocks until the reply. `wait_reply` keeps the other messages for `poll`. |
| `call` | blocks until the reply. The `Peer` waits 2 s longer than the timeout of the call. |
| `send` | waits until the queue is empty, at most 10 s. The `Peer` watches the socket only for read. |
| `connect` | blocks: the socket connect, then the wait for `welcome` |
| threads | each request takes `&mut self`, so one thread uses a peer at a time |

The protocol and the hub are ready for more than one request at a time:

- Each request has an `id`, and the pair `(from, id)` names it
  ([ipc-design.md](ipc-design.md), "Ids").
- The hub keeps at most 1024 pending calls of one peer. It answers `busy` to the next one.
- The hub does not refuse a `call` to a path of the requester.
- The hub handles `cancel`: it removes the pending call and tells the owner
  ([ipc-design.md](ipc-design.md), "Late replies, retries and cancel"). `Peer` has no
  function that sends it.

A blocking API stopped three things. A program could not run two calls at the same
time on one peer. It could not cancel a call. A peer that called its own path got `timeout`,
because it could not read the call while it waited.

## Approaches

| Approach | For | Against |
|---|---|---|
| A. `start` sends a request and returns its `id`. The reply comes from `poll`. | No new thread and no new dependency. Works through the C ABI. | The program keeps the `id` of each request. |
| B. `async fn` with a Rust runtime | Natural in async Rust. | Adds a runtime dependency. The C ABI cannot use it. |
| C. A `Peer` that many threads share, with one thread that reads | Blocking calls stay simple. | A lock and a thread in the crate. An event loop still blocks. |

Proposal: A. Then B and C can be built on A, outside the crate if necessary.

## Design

### `ydb`

```rust
// Send the request and return at once. The number is its id.
pub fn start(&mut self, request: Request) -> Result<u64>;
// Drop a call that waits. A reply that arrives later is ignored.
pub fn cancel(&mut self, id: u64) -> Result<()>;
// A new variant of `Incoming`
Incoming::Reply { id: u64, result: Result<Answer> }
```

- `Request` is an enum with one variant for each operation that has a reply.
- The blocking functions stay. Each one is `start`, then a wait for its `id`. So one code
  path serves both.
- A subscription has the `id` of its request. The program knows it from `start`.
- **Order.** The hub handles the messages of one connection in order, so edits apply in the
  order of `start`. The replies of calls can come in another order, because the owners answer.
- **Timeout.** A request without a reply ends with an `Incoming::Reply` that holds a timeout.
  The timer of `fd` must wake the program at the nearest deadline.
- **Cancel.** It is for `call` only. The hub applies an edit when it gets it, so a cancel
  cannot undo an edit.
- **A full socket.** A send does not wait. The `Peer` keeps the bytes in the queue, watches
  the socket for write, and `poll` writes the rest. A dropped `Peer` waits at most 10 s to
  write them.
- **Reply errors.** `ReplyError` has `Remote`, `Timeout`, `NotConnected` and `Protocol`. A
  request that cannot be made, for example with bad YAML, is an error of `start`.
- **Lease.** Nothing changes: the program calls `poll` when the fd is readable.

`Incoming` gets a variant. A program that matches all variants must add an arm.

### `ydbx` and the language packages

C has no enum with data, so there were two choices for the C functions:

| Choice | For | Against |
|---|---|---|
| One `ydbx_start` with a `ydbx_request` struct (chosen) | the same shape as `Peer::start` | each kind uses some of the members |
| One `ydbx_start_*` for each operation | the compiler checks the arguments | 14 more functions |

- `ydbx_start`, `ydbx_cancel` and the event kind `YDBX_EVENT_REPLY`.
- A reply has its own struct, `ydbx_reply`, and `ydbx_event` points at it. So the ABI
  version is 2. The other choice was a function that reads the last reply. It gives a second
  way to get results, and it cannot hold two replies of one `poll`.
- C++ and Python have `start`, `cancel` and a reply event.
- Go: `Start` gives a channel for the reply. `Call` and `CallContext` use it, so a cancel
  ends a call that was sent.
- Node: the thread of a peer sends each request with `ydbx_start`. The methods stay, because
  a `Promise` does not block.

## Many threads

This design does not make `Peer` shared. After it, one thread can own the peer and serve
many requests, and other threads can send it messages. That is enough for the cases that we
know. A shared `Peer` is a later decision.

`Peer` looks movable to another thread, because `Channel` requires `Send`. We did not check
it with the compiler.

## Steps

1. `start`, `Incoming::Reply` and the timeouts in `Peer`. The blocking functions use them.
   Done.
2. `cancel`. Done.
3. A send that does not wait. Done.
4. The C functions, then the packages. Done.

The tests are in `ydb/tests/ipc_nonblocking.rs`, `ydbx/tests/c/nonblocking.c` and the tests
of each package, against a real hub.

## Open decisions

- A limit for the events that a program did not read.
- A `connect` that does not block. It is not in the steps.

## Remaining work

- A `Peer` that many threads share is not built.
- `connect` blocks.
- The Python package has no `await` of its own. `asyncio_consumer.py` shows how to make one.
- A runtime of Rust (mio, tokio) and the loops of other libraries (libuv, libevent, GLib,
  Qt) are not tested with the fd of a peer.
