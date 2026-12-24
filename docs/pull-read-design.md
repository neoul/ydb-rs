# Pull on read: an owner makes data when a peer reads it

Some data, such as interface statistics, changes all the time. If an owner writes it to the
hub each time it changes, it sends many writes that nobody reads. The owner of the project
decided on 2026-12-17: the hub asks the owner of the path for fresh data when a peer reads
it, and a guard keeps the hub from asking too often. When the guard stops a request, the hub
answers from its datastore.

Status: built.

The original libydb did a similar thing with read hooks and `sync-before-read`, without a
guard ([original-libydb.md](original-libydb.md), section 2).

## Approaches

| Approach | Advantage | Disadvantage |
|---|---|---|
| **The hub asks the owner at a `get`**, chosen | Readers, NETCONF and gNMI do not change. The guard is in one place. | The hub must answer a `get` later, and ask more than one owner for one `get`. |
| A reader calls the owner, then reads | It works without a change of the hub. | Each reader must know the owner. Each reader has its own guard. |
| The owner writes on a timer while a peer reads | Simple for the owner. | A `get` still reads data from some time before. |

How the owner gives the data:

| Approach | Advantage | Disadvantage |
|---|---|---|
| **The data is in the reply**, chosen (2026-12-24) | One request and one reply. It is the request that the hub sends after `register`, so a program has one function for its data. | The hub must compare the reply with its datastore. |
| The owner writes with `edit`, then sends an empty reply | The hub handles a usual edit. | Four messages. A reply without the edit before it looks like a success, and the reader gets old data. |

## How it works

```
reader ── get /if/eth0/statistics ──► hub
                                       │ the registration has refresh_ms, and the guard lets it
                                       ├── get (reg, paths, timeout) ──► owner
                                       │ ◄── reply with the data ───────┘
                                       │ the store changes, subscribers are told
reader ◄── reply (the store after it) ─┘
```

1. **The registration.** An owner registers a path with `refresh_ms`
   (`Registration::refresh` of `Peer::register`). That is the statement "ask me when a peer
   reads". It is also the shortest time between two requests. The hub uses at least its own
   shortest time. An owner without `refresh_ms` is not asked at a read. An owner with fast
   data at one part of its tree makes a second registration for that part, for example
   `/if/*/statistics`.
2. **The `get` of the reader.** The hub finds the registrations to ask: those of the owners
   of the path, and those with a path below it. It does not ask the peer that sent the
   `get`, because that peer waits for the reply and cannot answer. If there is none to ask,
   the hub answers at once.
3. **The request to the owner.** It is the operation `get` with the number of the
   registration and one path. The path is the path of the reader if the registration is at
   or above it, or else the path of the registration. The form is in
   [owner-load-design.md](owner-load-design.md), "The request".
4. **The reply of the owner.** It has the data of now at that path, as one tree from the
   root. The hub puts it into the datastore ("What the hub takes") and tells the
   subscribers.
5. **The reply to the reader.** When each owner answered, or at the time-out of the `get`,
   the hub reads its datastore and answers. `unrefreshed` (`Content::unrefreshed` in `Peer`)
   lists the paths without fresh data for this `get`. Of the path of the request and the
   path of the reader, it names the deeper one.

## What the hub takes

- The hub takes the configuration and the state of the reply, with a schema and without one
  (owner, 2026-12-24). It is the same as for the answer after `register`.
- Data at the path that the reply does not have goes away, also configuration. A reply
  without a payload removes all of it. So an owner that gives only its counters registers
  the path of the counters, for example `/if/*/statistics`.
- The data of another registration below the path stays, also if the registration is of the
  same peer. The data of a lost owner stays too.
- Data outside the path of the request, or outside the paths of the registration, is not
  used.
- Only the nodes that differ change, so a subscriber gets one change for one leaf.
- The hub checks the names, the types and the keys. If configuration changed, it also runs
  the check of the whole datastore. An error of that check is a warning in the notice
  `loaded`, and the data stays.
- Another owner of a node that changed gets an `apply` without `check`, as for a load.
- While the owners examine or apply a change of the datastore, the hub does not ask. It does
  not use a reply if such a change started after the request, also if the change ended. The
  data can be from before the change, or it can have a part of a change that fails. The
  next `get` asks the owner again.

A path is in `unrefreshed`, and the datastore keeps its data, in these cases:

| Case | What the owner gets |
|---|---|
| the owner answers with an error | nothing |
| the owner does not answer in the time of the `get` | `cancel` |
| the hub refuses the data of the reply | the notice `loaded` with the error |
| the connection of the owner ends | |
| the registration did not give its data after `register` yet | no request |
| the owners examine or apply a change of the datastore, or did so after the request | no request, or nothing after its reply |

## The commands and the libraries

The names in each library are in [owner-load-design.md](owner-load-design.md), "The
libraries". Each binding refuses a negative `refresh` time with `invalid`. Go and Python make
a time below 1 ms 1 ms. A `get` with a time-out is `ydbx_get_within` in C, and `get` with a
time-out in the packages.

`ypeer get` names the paths without fresh data on stderr (`ypeer: unrefreshed: PATH`).
`yhub --refresh-min MS` sets `refresh_min_ms`. [guides/commands.md](guides/commands.md) has an
example of an owner that runs a command.

The wire fields and their limits are in [ipc-design.md](ipc-design.md) ("Reading once: `get`").
The code is in `ydb/src/ipc/hub/refresh.rs`.

## The guard

- **Interval.** The hub keeps the time when the last request for a path ended, for each
  registration. A `get` does not ask again before `refresh_ms` passed. A request for a path
  above covers the paths below it. The hub compares the nodes that the paths name, not their
  text ([ipc-design.md](ipc-design.md), "Paths"). A `refresh_ms` below the setting
  `refresh_min_ms` of the hub counts as `refresh_min_ms`.
- **Failures count too.** A request that failed also starts the interval. A reply that the
  hub did not use because of a change does not start it. So an owner that
  does not answer is not asked again at each `get`.
- **One request at a time.** A `get` that needs a request which is in flight, for the same
  registration and the same path or a path above, waits for it. It does not send a second
  request.
- **Time.** A request has the time-out of the `get` that started it. A `get` that waits for a
  request that another `get` started answers at its own time-out at the latest.
- **Loss.** An owner that is lost fails its requests. A `get` whose peer is lost is
  dropped, and its requests go on for the other `get`s.

## What it does not do

- **Subscriptions do not cause a request** (owner, 2026-12-17). A subscriber gets the change
  that a `get` caused, as each other change.
- **The local data of a peer** (`Peer::read`) does not cause a request. Its reads do not go
  to the hub.

## Remaining work

- Owners of two groups can have the same path. Then the hub asks both, and the last answer
  wins.
- The content of now at the start of a subscription does not cause a request. It could, as a
  `get` does.
- The hub forgets the times of the guard when it starts again.
- The answer after `register` does not start the interval. So a `get` right after it asks
  the owner again.
