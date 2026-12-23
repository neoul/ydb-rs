# Pull on read: a provider makes data when a peer reads it

Some data, such as interface statistics, changes all the time. If a provider writes it to the
hub each time it changes, it sends many writes that nobody reads. The owner decided on
2026-12-17: the hub asks the provider for fresh data when a peer reads it, and a guard keeps
the hub from asking too often. When the guard stops a request, the hub answers from its
datastore.

The original libydb did a similar thing with read hooks and `sync-before-read`, without a
guard ([original-libydb.md](original-libydb.md), section 2).

## Approaches

| Approach | Advantage | Disadvantage |
|---|---|---|
| **The hub asks the provider at a `get`**, chosen | Consumers, NETCONF and gNMI do not change. The guard is in one place. | The hub must answer a `get` later, and ask more than one provider for one `get`. |
| A consumer calls the provider, then reads | It works today, without a change of the hub. | Each consumer must know the provider. Each consumer has its own guard. |
| The provider writes on a timer while a peer reads | Simple for the provider. | A `get` still reads data from some time before. |

## How it works

```
consumer ── get /if/eth0/statistics ──► hub
                                          │ the owner handles refresh, and the guard lets it
                                          ├── refresh (path, timeout) ──► provider
                                          │        provider: reads its counters, edit, answer
                                          │ ◄── edit (the store changes, subscribers are told)
                                          │ ◄── answer
consumer ◄── reply (the store after the edit) ─┘
```

1. **The registration.** A provider registers as owner of a path with `refresh` in `handles`
   (`Handle::Refresh` in the `Registration` of `Peer::register`). `refresh_ms`
   (`Registration::refresh`) is the shortest time between two refreshes. An owner with
   `refresh` must give it (`bad_value` if not). The hub uses at least its own shortest time. An owner without `refresh` in `handles` is not asked. A
   peer that connects again registers again with the same `handles` and `refresh_ms`.
2. **The `get`.** The hub finds the owners to ask: the owner of the path of the `get`, and
   each owner below the path that owns its own path. It asks only an owner that has `refresh`
   in `handles`. It does not ask the peer that sent the `get`, because that peer waits for the
   reply and cannot answer. If there is none to ask, the hub answers at once, as before.
3. **The request.** The hub sends `refresh` to each provider to ask, with a path and the time
   that is left. The path is the path of the `get` if the owner is at or above it, or else the
   path of the owner. The provider gets `Incoming::Refresh`.
4. **The answer.** The provider writes the data with an `edit`, then answers with
   `Peer::respond` or `Peer::respond_error`. A peer sends its messages in order, so the hub has
   applied the edit when the answer comes. The edit is a usual edit: the hub checks the owner
   and the schema, and tells the subscribers.
5. **The reply to the `get`.** When each provider answered, or at the time-out of the `get`,
   the hub reads its datastore and answers. `unrefreshed` (`Content::unrefreshed` in `Peer`)
   lists the paths whose refresh failed for this `get`: an error, no answer in time, or a lost
   provider. Of the path of the refresh and the path of the `get`, it names the deeper one.

The C API has `ydbx_register`, `ydbx_get_within`, the event `YDBX_EVENT_REFRESH` and
`unrefreshed` in `ydbx_content`. A `ydbx_registration` has `YDBX_HANDLE_REFRESH` in `handles`,
and `refresh_ms`. A request of `ydbx_start` has the
`ydbx_registration` for a `register` and `timeout_ms` for a `get` (0: none). Each binding has
the same: Python `register(.., handles=("refresh",), refresh=)` and `get(timeout=)`, C++
`Registration::handle_refresh`, `Registration::refresh` and `get(.., timeout)`, Go
`HandleRefresh`, `Registration.Refresh` and `GetWithin`, Node
`register(.., {handles: ["refresh"], refreshMs})` and `get(.., {timeoutMs})`. An owner
that handles `refresh` must give the refresh time. Without it, or with 0, the hub answers
`bad_value`. Each binding refuses a negative time with `invalid`. Go and Python make a time
below 1 ms 1 ms.

From the command line, `ypeer provide PATH COMMAND --refresh MS` is a provider that runs the
command for each refresh. The output is all the data of the path: it replaces the data, and
no output removes it. While the command runs, `ypeer` serves its connection, so it keeps its
lease. The command stops at the time-out of the refresh, at its cancel and at SIGTERM. `ypeer get` names the paths without fresh data
on stderr (`ypeer: unrefreshed: PATH`). `yhub --refresh-min MS` sets `refresh_min_ms`.

The wire fields and their limits are in [ipc-design.md](ipc-design.md) ("Reading once: `get`").
The code is in `ydb/src/ipc/hub/refresh.rs`.

## The guard

- **Interval.** The hub keeps the time when the last refresh of a path ended, for each
  provider. A `get` does not ask again before `refresh_ms` passed. A refresh of a path above
  covers the paths below it. The hub compares the nodes that the paths name, not their text
  ([ipc-design.md](ipc-design.md), "Paths"). A `refresh_ms` below the setting `refresh_min_ms`
  of the hub counts as `refresh_min_ms`.
- **Failures count too.** A refresh that failed also starts the interval. So a provider that
  does not answer is not asked again at each `get`.
- **One refresh at a time.** A `get` that needs a refresh which is in flight, for the same
  path or a path above, waits for it. It does not send a second request.
- **Time.** A refresh has the time-out of the `get` that started it. A `get` that waits for a
  refresh that another `get` started answers at its own time-out at the latest.
- **Loss.** A provider that is lost fails its refreshes. A `get` whose peer is lost is
  dropped, and its refreshes go on for the other `get`s.

## What it does not do

- **Subscriptions do not cause a refresh** (owner, 2026-12-17). A subscriber gets the change
  of a refresh that a `get` caused, as each other change.
- **The local data of a peer** (`Peer::read`) does not cause a refresh. Its reads do not go
  to the hub.
- A refresh is for the state nodes of an owner. The configuration nodes below its path get
  none ([write-rule-design.md](write-rule-design.md)).

## Remaining work

- The content of now at the start of a subscription does not cause a refresh. It could, as a
  `get` does.
- The hub forgets the times of the guard when it starts again.
