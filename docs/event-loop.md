# A peer in the event loop of an application

This document tells how an application connects a peer to its own event loop. With this, no
thread waits for the hub. Read it also before you move a peer to another language or
framework. The reasons for the design are in [nonblocking-design.md](nonblocking-design.md).

## The model

A peer has one file descriptor (fd). The application adds it to the loop that it has.

```
            event loop of the application
   ┌──────────────┬──────────────┬─────────────────┐
   │ its sockets  │ its timers   │ fd of the peer  │
   └──────────────┴──────────────┴────────┬────────┘
                                          │ readable
                                          ▼
                                       poll(0) ──► events: replies, changes, calls, ...

   start(request) ──► returns an id at once ──► later, a reply event with that id
```

Three functions are sufficient:

| Step | C | What it does |
|---|---|---|
| 1. Get the fd, one time | `ydbx_fd` | gives the fd to watch |
| 2. Send a request | `ydbx_start` | sends and returns the id of the request at once |
| 3. When the fd is readable | `ydbx_poll(peer, 0, &events)` | gives all that arrived, and does not wait |

## The rules

1. **Add the fd one time.** A peer has one fd, and it does not change while the peer is
   open. Do not add an fd for each request.
2. **Watch it for input only,** and level-triggered (the default of `poll` and `epoll`).
3. **When it is readable, call `poll` with the timeout 0.** Do not read the fd yourself.
   It is not the socket of the connection.
4. **Call `poll` each time.** The fd also becomes readable for work that gives no event:
   the heartbeat that keeps the lease, the limit of a request, and data that waits to go
   out. An empty list of events is normal.
5. **If the loop stops for longer than the lease, the hub drops the peer.** `ydbx_lease_ms`
   gives the lease.
6. **One thread uses a peer at a time.** Call all functions of one peer from the thread of
   the loop, or protect them with one lock.
7. **Find the reply by its id.** Replies can arrive in an order that is not the order of the
   requests.

## What waits and what does not

| Function | Waits for the hub |
|---|---|
| `ydbx_start`, `ydbx_cancel`, `ydbx_serve`, `ydbx_set_callback` | no |
| `ydbx_poll` with the timeout 0 | no |
| `ydbx_respond`, `ydbx_respond_error` | no |
| `ydbx_fd`, `ydbx_get_datastores` | no |
| `ydbx_connect` | yes, up to the connect timeout |
| `ydbx_close` | it writes what is not sent yet, up to 10 s |
| `ydbx_register`, `ydbx_get`, `ydbx_merge`, `ydbx_call` and the other request functions | yes |

A function that waits is safe in a loop, but it stops the loop until the reply arrives.
The events that arrive during that time are not lost: the fd becomes readable for them.
`ydbx.h` puts the blocking and the non-blocking functions in separate parts. A callback of
`ydbx_serve` cannot call a function that waits: it gets `YDBX_IN_CALLBACK`.

## Requests

`ydbx_start` takes a `ydbx_request`. Call `ydbx_request_init` first, then set the members
of the kind. `ydbx.h` lists the kinds and their members. `delete`, `remove` and `merge` are
changes of `YDBX_REQ_EDIT`.

The reply is an event of the kind `YDBX_EVENT_REPLY`:

| Member | Content |
|---|---|
| `id` | the id that `ydbx_start` gave |
| `reply->status` | `YDBX_OK`, or why there is no answer |
| `reply->error` | the detail of a failure ([errors.md](errors.md)) |
| `reply->content`, `reply->yaml`, `reply->peers` | the answer of `get`, `call` and `list_peers` |

The reply and its parts are valid until `ydbx_events_free`.

If the owner of a call does not answer in `timeout_ms`, the hub ends the call: the reply has
`YDBX_REMOTE` with the code `timeout`. A request that gets no reply from the hub gets
`YDBX_TIMEOUT`. To drop a call before that, use `ydbx_cancel`. A cancelled call gets no reply. Only a call can be
cancelled.

## Callbacks

Instead of `ydbx_poll`, a program can give a function with each request and call
`ydbx_serve` when the fd is readable. `ydbx_serve` calls the function of a request for each
event of the request ([callback-design.md](callback-design.md)):

| Step | C | C++ |
|---|---|---|
| 1. A function for the other events, one time (optional) | `ydbx_set_callback(peer, on_other, arg)` | `peer.set_callback(lambda)` |
| 2. Send a request with its function | `r.callback = on_reply; r.arg = arg; ydbx_start(peer, &r, NULL)` | `peer.start(request, lambda)` |
| 3. When the fd is readable | `ydbx_serve(peer, max, NULL)` | `peer.serve(max)` |

- The function of a registration also gets its change, event, stale, synced and owner
  events. The function of an owner also gets the call, get, check, apply and cancelled events at its
  path.
- `max` is the most events in one call (0: all). The fd stays readable for the rest.
- A call or another request of the hub that no function gets is answered with `no_handler`
  ([errors.md](errors.md)).
- A program uses `ydbx_serve` or `ydbx_poll`, not both.

[`ydbx/examples/thread_loop.c`](../ydbx/examples/thread_loop.c) serves two peers in a loop of
the kind of the thread library of GNU Zebra. A function on a read fd runs one time, so the
function adds itself again:

```c
static void on_readable(struct task *t) {
    ydbx_peer *peer = t->arg;
    check(ydbx_serve(peer, 16, NULL), "serve");
    loop_add_read(on_readable, peer, ydbx_fd(peer));   /* thread_add_read in Zebra */
}
```

## When the connection is lost

`YDBX_QUEUE_FULL` is not a lost connection. The send queue of the peer is full: serve the
peer, then send again.

1. Each request that waits gets a reply with `YDBX_NOT_CONNECTED`.
2. A later `ydbx_poll` fails with `YDBX_NOT_CONNECTED`.
3. Remove the fd from the loop and close the peer.

To continue, connect a new peer, add its fd, and register again.

## C: `epoll`

[`ydbx/examples/event_loop.c`](../ydbx/examples/event_loop.c) reads, subscribes, calls and
waits for a change in one `epoll` loop. Its core is:

```c
epoll_ctl(loop, EPOLL_CTL_ADD, ydbx_fd(app.peer), &watch);   /* one time */
app.get = start(&app, YDBX_REQ_GET, "/demo/level", NULL);    /* returns at once */
while (!app.replied || !app.changed) {
    int n = epoll_wait(loop, ready, 8, 10000);               /* all fds of the program */
    ...
    on_readable(ready[i].data.ptr);                          /* ydbx_poll(peer, 0, ...) */
}
```

Other loops take the same fd. These calls are not built or tested in this repository:

| Loop | Function that adds the fd |
|---|---|
| libuv | `uv_poll_init`, then `uv_poll_start` with `UV_READABLE` |
| libevent | `event_new` with `EV_READ \| EV_PERSIST` |
| GLib | `g_unix_fd_add` with `G_IO_IN` |
| Qt | `QSocketNotifier` with `QSocketNotifier::Read` |

## The other languages

| Language | What the application does |
|---|---|
| C++ | the same as C: `peer.fd()`, `peer.start(request)`, `peer.poll()`. A reply is an event of `Kind::Reply`. Or callbacks: `peer.start(request, lambda)` and `peer.serve()` (see "Callbacks") |
| Python | `loop.add_reader(peer.fileno(), ...)`, `peer.start(...)`, `peer.poll()`. An example that makes `await` from it is [`asyncio_subscriber.py`](../ydbx/python/examples/asyncio_subscriber.py) |
| Rust | `Peer::fd`, `Peer::start`, `Peer::poll` of the `ydb` crate. ydb-netconf tests the peer in a tokio loop with `AsyncFd` ([peer_tokio.rs](https://github.com/neoul/ydb-netconf/blob/main/server/tests/peer_tokio.rs)). `Peer` has no `AsFd`, so that test needs `unsafe` code. mio is not tested |
| Go | no fd. A goroutine of the package has the loop. `Start` gives a channel for the reply, and `Events` gives the rest. Use them in `select` |
| Node | no fd. A thread of the package has the loop. Each method gives a `Promise`, `events()` gives the rest, and an `AbortSignal` cancels a call |

## Moving a peer to another language

- **A language with a C interface** uses `libydbx` through `ydbx.h`. Watch the fd with the
  loop of that language. Check the layout of the structs against C in a test, as the Python
  and Node packages do.
- **A runtime that cannot watch an fd** gives the peer to one thread or task. That thread
  waits on the fd and on a queue of requests, as the Go and Node packages do.
- **Another system.** The fd is for Linux: the timer in it is a `timerfd`. Other systems
  are not built or tested.
