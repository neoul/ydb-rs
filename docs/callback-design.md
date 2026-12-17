# Callbacks: a peer calls a function of the program for each event

Today a C program gets the events of a peer as a list from `ydbx_poll`. It finds the kind
with a `switch`. It finds the subscription by the number `sub`, and the request by the `id`
of its reply ([event-loop.md](event-loop.md)). This is a lot of work for a daemon that has many
subscriptions and requests.

The original libydb called a function of the program for a change (a write hook,
[original-libydb.md](original-libydb.md), section 3). The thread library of GNU Zebra and of
the daemons that came from it (Quagga, FRR, ZebOS) also calls a function for each fd that is
ready. With this design, a program gives a function with each request. The peer calls that
function for each event of the request. The owner chose this on 2026-12-17.

## Approaches

| Approach | How the program finds its code | Result |
|---|---|---|
| A. A function for each request (chosen) | `ydbx_start` takes a function and an argument. The events of the request go to that function. | The program compares no numbers. |
| B. A table of functions, one for each kind of event | as the table of functions of a `zclient` of Zebra | The program still compares `sub` and `id` in each function. |
| C. A function for each path, as the write hook of libydb | a tree of paths in the peer | It is the same as A for a subscription. A needs no new tree, and A also gives the reply of a request. |

The thread library of Zebra was read in Quagga, `lib/thread.c`, `lib/thread.h` and
`lib/zclient.c`, at commit `88d6516676cbcefb6ecdc1828cf59ba3a6e5fe7b`
(<https://github.com/Quagga/quagga>). The ZebOS code is not public and was not read.

## The functions

```c
typedef void (*ydbx_callback)(ydbx_peer *peer, const ydbx_event *event, void *arg);

typedef struct {
    ...                     /* the members of today */
    ydbx_callback callback; /* NULL: the events go to the callback of the peer */
    void *arg;              /* given to callback */
} ydbx_request;

/* The function for the events that belong to no request with a callback. NULL removes it. */
ydbx_status ydbx_set_callback(ydbx_peer *peer, ydbx_callback callback, void *arg);

/* Call the callbacks for at most `max` events (0: all that wait). It does not wait.
 * `*served` (if not NULL) is the number of events. */
ydbx_status ydbx_serve(ydbx_peer *peer, size_t max, size_t *served);
```

`ydbx_request_init` sets `callback` and `arg` to `NULL`. The struct `ydbx_request` becomes
larger, so the ABI version is 8. `ydbx_start` accepts a NULL `id` for a request with a
callback, because each event of the request has the id. Without a callback a NULL `id` is
`YDBX_INVALID`, as before.

## Which events go to which function

| Request | Events that go to its callback | Until |
|---|---|---|
| each request | `YDBX_EVENT_REPLY` of the request | the reply |
| `YDBX_REQ_SUBSCRIBE` | also `CHANGE`, `EVENT`, `STALE` and `SYNCED` of the subscription | the reply of a successful unsubscribe, or a failed reply of the subscribe |
| `YDBX_REQ_CLAIM` | also `OWNER`, `CALL` and `REFRESH` at the path of the claim or below it, and `CANCELLED` of a call that went to this callback | the reply of a successful unclaim, or a failed reply of the claim |

- If two claims of the peer contain the path of a call, the claim with the longer path gets it.
- Two subscriptions that match one change each get the change, because the hub sends it to each
  subscription. The original libydb runs only the nearest hook. ydbx does not do that.
- These events go to the callback of the peer: `LOST`, `CONNECTED`, `ERROR`, and the events of
  a request without a callback. A subscription or a claim of a function that waits
  (`ydbx_subscribe`, `ydbx_claim`) has no callback, so its events also go there.
- If no function gets an event, `ydbx_serve` drops it. A `CALL` or a `REFRESH` that is dropped
  gets an error answer with the code `no_handler` ([errors.md](errors.md)), so the caller
  does not wait for the time-out. The owner chose a new code on 2026-12-17, because `denied`
  tells of a permission. A claim without a callback is not an error. A provider that only
  writes its data gets no call, and a program with `ydbx_poll` gets the call in its list.
- After a reconnect, the subscriptions keep their numbers and the claims come back
  ([reconnect-design.md](reconnect-design.md)). So the callbacks stay.

## When a callback runs

- **Only in `ydbx_serve`.** A blocking function (see below) runs no callback. The events that
  arrive during its wait stay for the next `ydbx_serve`. So a callback never starts inside
  another function of ydbx. The original libydb ran hooks inside its functions that wait
  (`yconn_serve_blocking`). ydbx does not do that.
- **`ydbx_poll` stays as it is.** It gives all events as a list and calls no callback. A
  program uses one of the two. If it uses both, it gets each event from one of them only.
- **`max` keeps the loop fair.** When events stay after `ydbx_serve`, the fd stays readable. So
  a loop that runs one ready function at a time (as the thread library of Zebra) comes back
  later. `ydb` gets `Peer::poll` with a limit for this. The events that stay remain in the
  peer, and the timer of the fd makes it readable at once.
- **An event is valid until its callback returns.** To keep a value, copy it.

### What a callback can call

| Function | In a callback |
|---|---|
| the non-blocking functions (see below), for example `ydbx_start` and `ydbx_respond` | yes |
| the blocking functions, for example `ydbx_get` and `ydbx_merge` | no: `YDBX_IN_CALLBACK`, and nothing goes to the hub |
| `ydbx_serve`, `ydbx_poll` | no: `YDBX_IN_CALLBACK` |
| `ydbx_close` | yes: the peer closes when `ydbx_serve` returns, and `ydbx_serve` calls no more callbacks |

The status is `YDBX_IN_CALLBACK`, not `YDBX_INVALID`, because the arguments are good: the
place of the call is wrong. The owner chose this on 2026-12-17. `ydbx_serve` sets a mark in
the peer while it calls the callbacks. Each blocking function and
`ydbx_poll` look at the mark first. The message of the error names the function and tells the
program to use `ydbx_start`. The mark is for one peer: a callback of peer A that calls
`ydbx_get` of peer B is not refused. The mark cannot find a wait outside ydbx, for example
`sleep`, and a test finds a refused call only when the callback runs.

One thread uses a peer at a time, as today.

## Blocking and non-blocking functions

A function is **blocking** if it sends a message to the hub and waits for the reply. All
other functions are **non-blocking**. Blocking functions are for the start of a program and
for tools. In a loop, a program uses `ydbx_start` with a callback.

| Kind | Functions |
|---|---|
| connect and close | `ydbx_connect` waits up to the connect timeout. `ydbx_close` writes what is not sent yet, up to 10 s. |
| blocking | `ydbx_claim`, `ydbx_claim_refresh`, `ydbx_unclaim`, `ydbx_lock`, `ydbx_unlock`, `ydbx_commit`, `ydbx_discard`, `ydbx_validate`, `ydbx_merge`, `ydbx_delete`, `ydbx_remove`, `ydbx_edit`, `ydbx_get`, `ydbx_get_within`, `ydbx_event_send`, `ydbx_subscribe`, `ydbx_unsubscribe`, `ydbx_call`, `ydbx_list_peers` |
| non-blocking | `ydbx_start`, `ydbx_cancel`, `ydbx_serve`, `ydbx_set_callback`, `ydbx_poll` with the timeout 0, `ydbx_respond`, `ydbx_respond_error`, `ydbx_read`, `ydbx_fd`, `ydbx_connected`, `ydbx_id`, `ydbx_hub_id`, `ydbx_lease_ms`, `ydbx_get_datastores`, `ydbx_request_init`, `ydbx_options_init`, `ydbx_last_error`, and the `_free` functions |

The code keeps this split:

- `ydbx.h` has one part for each kind, with a title comment. Each blocking function is in the
  blocking part, and its comment says that it waits for the hub.
- In `ydbx/src/lib.rs`, each blocking function goes through one wrapper (`blocking`). The
  wrapper refuses the call in a callback. The non-blocking functions use the wrapper of today
  (`with`).
- `ydbx/tests/c/callbacks.c` calls each blocking function in a callback and expects
  `YDBX_IN_CALLBACK`. So a blocking function that does not use the wrapper fails the test.
- `docs/event-loop.md` keeps its table "What waits and what does not" in step with this list.

## In the loop of the thread library

```c
static int on_ydb(struct thread *t)
{
    ydbx_peer *peer = THREAD_ARG(t);
    if (ydbx_serve(peer, 32, NULL) != YDBX_OK)
        return lost(peer);
    thread_add_read(master, on_ydb, peer, ydbx_fd(peer)); /* add it again for each time */
    return 0;
}
```

The fd of the peer already contains the write to the socket and the timers, so the program
adds no write and no timer for the peer.

## C++

`ydbx.hpp` wraps the functions above. A `ydbx::Callback` is
`std::function<void(Peer &, const Event &)>`, so a lambda with its captured values takes the
place of `arg`:

```cpp
peer.start(request, [this](ydbx::Peer &peer, const ydbx::Event &e) { on_reply(e); });
peer.set_callback([](ydbx::Peer &, const ydbx::Event &e) { /* the other events */ });
peer.serve(32); // when peer.fd() is readable
```

- The `Peer` keeps a `Callback` while the C library can call it. Then it frees the
  `Callback` and the values that it captured. The `Peer` follows the routes of
  `ydbx/src/serve.rs` for this:
  - a request: until its reply;
  - a subscription: until a failed reply, or an `unsubscribe` that succeeds;
  - a claim: until a failed reply, an `unclaim` that succeeds, or a new claim of the same path;
  - a call to a claim: until the answer or the cancelled event;
  - the `Callback` of the peer: until `set_callback` replaces it.

  The owner chose this way on 2026-12-17. The C library tells no end of a route, and the ABI
  stays the same. A route that a `Callback` removes stays until `serve()` returns, because
  `ydbx_serve` finds the routes of all its events first. `poll()` also follows the routes.
- A request without a `Callback` of the kind `Unsubscribe` or `Unclaim` gets one that gives
  the events to the `Callback` of the peer. So the `Peer` sees the reply and drops the old
  route.
- The `Callback` gets the `Peer` that serves. After a move, it is the new `Peer`.
- No exception goes into the C library. `serve()` throws the first exception of a `Callback`
  again when `ydbx_serve` returns. The other events of that `serve()` get no `Callback`.
- A `Callback` can destroy its `Peer`. The peer closes when `ydbx_serve` returns, as with
  `ydbx_close`.
- In a `Callback`, a blocking function, `serve()` and `poll()` throw `ydbx::InCallback`.

## The sample and the tests

- `ydbx/examples/thread_loop.c` has a small loop of the same kind as the thread library of
  Zebra: functions for one time on a read fd, timers, `fetch` and `call`. It contains no code
  of Zebra, Quagga or ZebOS. The top comment maps its functions to `thread_add_read`,
  `thread_add_timer_msec`, `thread_fetch` and `thread_call`. Two peers are in the loop. One
  claims a path, answers a call and gives fresh data on a refresh. The other subscribes, calls
  and reads with `get`. All of it is done with callbacks. `ydbx/tests/c_api.rs` builds and
  runs it with a real `yhub`.
- `ydbx/tests/c/callbacks.c` tests each rule above, with a success case and a failure case.
  `ydbx/cpp/tests/callbacks.cpp` tests the same rules in C++. It also tests when a `Callback`
  goes, the exception, the move and the destroy in a `Callback`.
- `ydbx.h` has the parts of "Blocking and non-blocking functions".
- `docs/event-loop.md` has a part about callbacks.

## Remaining work

- The Python package gets no callbacks. Go and Node already give the events of a request to
  its channel or `Promise`. Python can wrap `ydbx_serve` later.
- `ydbx_subscribe` and `ydbx_claim` take no callback. A program uses `ydbx_start` for this.
