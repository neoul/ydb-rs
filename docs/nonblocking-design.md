# Requests that do not block

Status: the Rust part is built (steps 1 to 3). The C functions and the language packages are
not. This design answers item O16 of [architecture.md](architecture.md): can `ydb` and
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

- The C functions `ydbx_start_*` and `ydbx_cancel`, and an event kind for a reply.
- A reply of `get` has `stale` and `version`, and `ydbx_event` has no field for them. A change
  of the struct needs ABI version 2. An open decision, below.
- Python: `asyncio` can await a reply without a thread.
- Go: the goroutine that owns the peer does not stop in a call. So `CallContext` can cancel a
  call that was sent.
- Node: no C call waits for the hub. The package still needs a way to watch the fd
  ([ffi-design.md](ffi-design.md) says why it uses a thread now).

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
4. The C functions, then the packages.

The tests are in `ydb/tests/ipc_nonblocking.rs`, against a real hub.

## Open decisions

- The reply of `get` in C: ABI version 2, or a function that reads the last reply.
- A limit for the events that a program did not read.
- A `connect` that does not block. It is not in the steps.

## Remaining work

- Step 4. `ydbx` drops `Incoming::Reply`, which C programs cannot get today.
- A `Peer` that many threads share is not built.
