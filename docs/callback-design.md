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
larger, so the ABI version is 8.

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
  gets an error answer with the code `denied`, so the caller does not wait for the time-out.
- After a reconnect, the subscriptions keep their numbers and the claims come back
  ([reconnect-design.md](reconnect-design.md)). So the callbacks stay.

## When a callback runs

- **Only in `ydbx_serve`.** A function that waits for the hub (for example `ydbx_get`) runs no
  callback. The events that arrive during the wait stay for the next `ydbx_serve`. So a
  callback never starts inside another function of ydbx. The original libydb ran hooks inside
  its functions that wait (`yconn_serve_blocking`). ydbx does not do that.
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
| `ydbx_start`, `ydbx_cancel`, `ydbx_respond`, `ydbx_respond_error`, `ydbx_set_callback` | yes |
| the functions that wait (`ydbx_get`, `ydbx_merge`, ...) | yes, but they stop the loop until the reply |
| `ydbx_serve`, `ydbx_poll` | no: `YDBX_INVALID` |
| `ydbx_close` | yes: the peer closes when `ydbx_serve` returns, and `ydbx_serve` calls no more callbacks |

One thread uses a peer at a time, as today.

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

## The sample and the tests

- `ydbx/examples/thread_loop.c` has a small loop of the same kind as the thread library of
  Zebra: functions for one time on a read fd, `fetch` and `call`. It contains no code of Zebra,
  Quagga or ZebOS. The top comment maps its functions to `thread_add_read`, `thread_fetch` and
  `thread_call`. It claims a path and answers a call, subscribes, and reads with `get`, all with
  callbacks. `ydbx/tests/c_api.rs` builds and runs it with a real `yhub`.
- `ydbx/tests/c/callbacks.c` tests each rule above, with a success case and a failure case.
- `docs/event-loop.md` gets a part about callbacks.

## Remaining work

- Not built yet: all of this design.
- The packages of the other languages get no callbacks. Go and Node already give the events of
  a request to its channel or `Promise`. Python and C++ can wrap `ydbx_serve` later.
- `ydbx_subscribe` and `ydbx_claim` take no callback. A program uses `ydbx_start` for this.
- The decision to answer a dropped `CALL` with `denied` is the proposal of this document. The
  owner has not confirmed it.
