# A peer that connects again

Status: built, in `Peer`, in `libydbx` and in the four packages.

## Purpose

Without the option `reconnect`, a `Peer` ends when its connection ends. Each function then
gives `NotConnected`, and the program must make a new `Peer`, register again and write its
data again.

With the option `reconnect`, the `Peer` connects again by itself. It makes each registration
again. The hub then asks each owner registration for its data with its first `get`
([owner-load-design.md](owner-load-design.md)), and the program answers. While the
connection is lost, the provider can continue to write its own data. The writes go into the
[local tree](local-data-design.md). The event of that `get` has the data of the local tree, so the
program can give it back, and the hub checks it then.

```text
connected --(connection lost)--> lost --(a try is due)--> hello sent --(welcome)--> restoring
    ^                              ^                          |                        |
    |                              +------(the try failed)----+                        |
    +-----------------------(all restore requests have a reply)------------------------+

lost:       event Lost. The requests that wait fail with NotConnected.
restoring:  register as owner again -> register as subscriber again
connected:  event Connected. Each owner registration gets its first `get`.
```

The hub gives a new `peer_id` to the new connection and keeps nothing of the old one
([ipc-design.md](ipc-design.md)).

## Approaches

Who gives the data of a provider again:

| | Approach | Result |
|---|---|---|
| A | The program writes again when it gets `Connected` | Simple. Each provider program must handle the event. |
| B | The peer writes again from the local tree | The program does nothing. But the local tree is a copy, and the system of the owner has the facts. Removed (owner, 2026-12-24). |
| **Chosen (owner)** | The hub asks the owner with `get`, and the program answers | One way for the first connection and for each later one. The data of the owner replaces the data of the hub. |
| Schema in the peer | The peer gets the YANG modules of the hub and checks each write itself | The owner did not accept it: each daemon would load a schema, and that is too heavy for IPC. A smaller form is built: the hub sends the subset of the schema, and the peer checks the types with it ([peer-schema-design.md](peer-schema-design.md)). |

A request that waits for its reply is not sent again. The hub possibly applied it before
the connection ended. A second `create` or an edit with `if_version` then gives a different
result. So the program gets `NotConnected` and decides.

## What the peer remembers

The peer keeps a record of what it must restore:

| Record | Made by | Removed by |
|---|---|---|
| Registration: number (`reg`), datastore, path, and the `Registration` with the roles and the options | a `register` that the hub accepted | `unregister`, or a restore that the hub refused |

A lock, an open candidate and a call are not restored. They end with the connection, as
today.

## When the connection is lost

- Each request that waits for its reply fails with `NotConnected`.
- Each call that the program answers gets the event `Cancelled`.
- The program gets the event `Lost`.
- All data of the local tree is stale, as today. It means "the hub did not confirm this".
- The first try to connect comes after 100 ms. After each try that fails the wait doubles,
  to a maximum of 5 s (my call).
- A try runs when the program calls `poll` or another function of the peer. The peer has no
  thread of its own. `fd` becomes readable when a try is due. The fd of `Peer::fd` does not
  change when the peer connects again.
- A try does not make `poll` wait. The peer sends `hello` and reads `welcome` when it
  arrives. If no `welcome` arrives in `connect_timeout`, the try failed.
- The wait goes back to 100 ms only after `Connected`. So a connection that ends again
  during the restore does not make a fast loop.
- The request numbers continue. So a number of an old registration cannot be the number of
  a new request.

## Restore

After `welcome`, the peer sends these requests in this order, without a wait for the
replies. The hub handles the requests of one connection in order.

1. Each owner registration of the record, with the same `reg` and options. A registration
   with the two roles is in this step. If another peer of the group is active at the hub now,
   the registration waits ([write-rule-design.md](write-rule-design.md), "Groups").
2. Each registration of the record without the role `owner`, with the same `reg` and options.

The peer writes no data. The hub sends a `get` with `initial` for each owner registration that is active,
and the program answers it ([owner-load-design.md](owner-load-design.md)). Before the peer
registers again, it takes the data that it holds at the paths of each owner registration.
The event of that `get` has this data as the held data: one tree from the
root, with the tags of the lists of the local tree. So a datastore without a schema gets
its lists again. A program that has no other record of its data answers with the held
data. A program that reads its system gives what the system has. Without an
answer, the paths of the registration stay closed.

The copy that an owner registration keeps by default is not such a subscription
([local-data-design.md](local-data-design.md), "The copy of an owner"). Only a registration
that the program made with the role `subscriber` holds data for it. A `get` that the hub
sends when a peer reads has no held data.

The peer holds the data of an owner registration if one local subscription has the path of
the owner registration, or a path above it, with all that is below, and that subscription got
the content of now one time or more (`synced`). Before that, the local tree is empty or not
complete, and an answer from it would remove data of the peer in the hub. `/a/**` and `/a`
hold the owner registration `/a/b`. `/a/*/x`
does not. A write while the connection is lost also needs a subscription that has the path
of the write. `/wrong:a/x` is below the owner registration `/a`, but the pattern `/m:a/**`
does not have it. For an owner registration whose data the peer does not hold, the event
has no held data, and the program gives its data from its own record.

If the peer cannot send a restore request because the connection ended again, the try
failed: no event comes, and the peer tries again later. When each restore request has a
reply, the program gets the event `Connected` or the event `RestoreFailed` ("The result of
the restore"). The content of now of a subscription can come before that event or after it.

- A request of the program after `welcome` goes to the hub, after the restore requests.
- If the hub refuses a registration, the peer removes its record, and the list of
  `RestoreFailed` has an entry for it. A restore request with no reply in 10 s is handled
  as a refusal.
- If the hub refuses the data of the answer, the event `Loaded` has the error, and the paths
  of the registration stay closed ([owner-load-design.md](owner-load-design.md)). A value
  that breaks a `must` is a warning in `Loaded`, and the hub takes the data.
- If another peer of the group is active now, the registration waits and gets no `get`.
  The local tree then shows the data of the hub.
- A local subscription gets the content of now again. Before the peer merges the first
  `change`, it removes the data that this subscription holds. A `synced` without a
  `change` removes it too. From then until `synced`, the subscription does not hold its
  data: the held data does not have it, and a write without a connection is refused. A
  connection that ends between two parts leaves only a part of the content. The data of other subscriptions stays. So the local tree is
  equal to the hub again, also after a refusal.
- A subscription with the content of now gives that content to the program again, then
  `Synced`. A subscription without it gives nothing. It missed the changes of the time
  without a connection.

## The result of the restore

Decided by the owner on 2026-12-24.

The event `Connected` tells the program that the peer has its state of before the loss
again. If one registration is not restored, the program cannot do its work: it is not the
owner, or it gets no changes. So `Connected` comes only
if each restore request has the reply `ok`.

| Result of the restore | Event |
|---|---|
| each restore request has the reply `ok` | `Connected` |
| one or more requests failed | `RestoreFailed`, with the list of the failures. No `Connected` comes. |
| the connection ended again during the restore | none. The peer tries again later. |

After `RestoreFailed` the connection works: `Peer::connected()` is `true`, and each request
goes to the hub. The program decides what to do. It can register again, or stop. A program that only waits for `Connected` does not continue, so it cannot
do its work with a part of its state.

One entry of the list is one registration that the hub refused:

| Member | Meaning |
|---|---|
| `reg` | the number of the registration |
| `datastore`, `path` | those of the registration |
| `code`, `message` | the error of the hub. `timeout` if no reply came in 10 s. The error of the peer if the request is larger than `max_frame`, and the peer did not send it. |

After a refused registration, the peer removes the record of the registration and the
data that it holds for it. A later loss does not restore it.

Not a failure:

- A registration of a group that waits because another peer of the group is active
  ([write-rule-design.md](write-rule-design.md), "Groups"). Its reply is `ok`. The program
  gets `Owner` with the state `waiting` before `Connected`.
- Data of the first `get` that the hub refuses. The result is the event `Loaded`. It
  comes after `Connected`, because the program answers the `get`.

My calls:

- The name of the event is `RestoreFailed`.
- No event `Error` comes for a failure of the restore. The list of `RestoreFailed` has the
  facts, and one failure has one place.
- If a try ends during the restore, the next try keeps the refused registrations of the
  first try in its list. The peer removed their records, so the next try does not ask for
  them again.
- The wait between two tries goes back to 100 ms after `RestoreFailed` too. The connection
  works.
- The content of now of a subscription can come before `RestoreFailed` or after it, as with
  `Connected`.
- In C, the event is `YDBX_EVENT_RESTORE_FAILED` with the number of the failures and an
  array of them ("C library and packages").

## Writes while the connection is lost

An `edit` (and `merge`, `delete`, `remove`) is applied to the local tree, and the function
returns `Ok`, if all of these are true:

- the option `reconnect` is on, and the connection is lost,
- each path of the edit is at or below the path of an owner registration whose data the peer
  holds,
- the edit has no `if_version` and no `before` ([ipc-design.md](ipc-design.md)).

If not, the function gives `NotConnected`, as do `get`, `call`, `send_event`, `register`
and each other request.

Rules of such a write:

- All changes of one edit apply, or none.
- `create` of data that exists and `delete` of data that does not exist are errors, with
  the codes of the hub (`exists`, `missing`).
- A delete of a key leaf of a list entry is an error (`invalid`), as in a hub with a schema.
- With the subset of the schema, the peer checks a type and a range
  ([peer-schema-design.md](peer-schema-design.md)). It does not check a `must`. The hub
  checks the data of the answer.
- The peer knows a list from its tag in the local tree or from a key in the path
  (`if[name=e0]`). A sequence in the YAML for a node that has no tag of a list or a
  leaf-list is an error (`bad_value`): the peer cannot know the keys. The program then
  writes with the key in the path, or gives the tag in the YAML (`!ydb!list:name`).
- `read` gives the guess of the peer until the hub has the data of the first `get`. The hub can remove data for a
  `when` or a `choice` (RFC 7950 §8.2). The local tree shows that after it.
- The program gets no `change` event for the write. `read` gives the new data at once.

## Interface

In Rust:

| Item | Meaning |
|---|---|
| `reconnect: bool` in `PeerOptions` | Default `false`: the peer works as today |
| `Incoming::Lost` | The connection is lost. The peer tries to connect again. |
| `Incoming::Connected` | The connection is there again, and each restore request has the reply `ok` |
| `Incoming::Get` | After the peer connected again, `held` of the first one has the data that the peer held at the paths of the registration |
| `Incoming::RestoreFailed` | The connection is there again, and a part of the state is not restored. `failures` is the list: each `RestoreFailure` has `reg`, `datastore`, `path`, `code` and `message`. |
| `Peer::connected()` | `true` between `Connected` or `RestoreFailed` (or the first connect) and `Lost` |

`Peer::id`, `Peer::hub_id` and `Peer::datastores` give the values of the new connection.

Without `reconnect`, nothing changes: no `Lost` event, and each function gives
`NotConnected` after the loss.

## C library and packages

| | Option | Events | State |
|---|---|---|---|
| C | member `reconnect` of `ydbx_options` | `YDBX_EVENT_LOST`, `YDBX_EVENT_CONNECTED`, `YDBX_EVENT_RESTORE_FAILED` | `ydbx_connected` |
| C++ | `reconnect` | `Kind::Lost`, `Kind::Connected`, `Kind::RestoreFailed` | `connected()` |
| Python | `reconnect` | `"lost"`, `"connected"`, `"restore_failed"` | `connected` |
| Go | field `Reconnect` of `Options` | `Lost`, `Connected`, `RestoreFailed` | `Connected()` |
| Node | option `reconnect` | `"lost"`, `"connected"`, `"restore_failed"` | `connected` |

The event of a failed restore has the list of the failures. In C, `ydbx_event` has
`failures` (an array of `ydbx_restore_failure`) and `failure_count`. In the packages, the
event has `failures` (`Failures` in Go) with `reg`, `datastore`, `path`, `code` and
`message`. The event of the first `get` has the data that the peer held as its YAML.
A callback of `ydbx_serve` for a registration that the list names as refused is forgotten.

`ydbx_options` has the member, so `YDBX_ABI_VERSION` changed (the header has its value). Without `reconnect`, Go closes
`Events` and Node ends `nextEvent` when the connection ends. With `reconnect` they stay
open. After `Connected` or `RestoreFailed`, the id of the peer is the new one in each language. In C, a
pointer from `ydbx_id` before the loss stays valid until `ydbx_close`.

## Tests

`ydb/tests/ipc_reconnect.rs` has the tests, with a real hub that stops and starts again.
The main tests compare `read` of the provider with `get` of the hub after a loss, writes
during the loss, and the restore. They run with a hub that kept its data and with a hub
that lost it. Failure cases: a write outside a held owner registration, a write with
`if_version` or `before`, a new list as a sequence, a value that breaks a `must` in the
first `get` (a warning), another owner at the restore, a datastore that is gone, and a peer without the option. `libydbx` and each
package have one test of a peer that connects again, one of a registration that is not
restored (the new hub does not have its datastore) and one of a peer without the option
(`ydbx/tests/c/reconnect.c`, `ydbx/cpp/tests/reconnect.cpp`,
`ydbx/python/tests/test_reconnect.py`, `ydbx/go/reconnect_test.go`,
`ydbx/node/test/reconnect.test.ts`).

`ydb/src/ipc/peer_tests.rs` has a hub that the test controls message by message. Its cases:
a loss before the first content of a local subscription, a hub that closes at once after
`welcome`, a hub that closes after it got the restore requests, a restore request without
a reply, and a hub on TCP that becomes silent. For the result of the restore: a refused
registration, two failures in one event, a registration of a group that waits, and a peer
that writes no data of an owner. One test of `ydb/tests/ipc_reconnect.rs` uses a real hub on TCP. Each
package has a test of the call that is cancelled at the loss.

## Remaining work

- Not tested: a real network. The TCP tests use the loopback address, where a try to
  connect fails at once. A loss while the peer reads the content of now again.
- The CLI `ypeer` has no option for it.
- One address only. On one host, the redundancy proposal keeps one address
  ([redundancy-design.md](redundancy-design.md)). It needs a random delay before each
  reconnect, which is not built.
- While the connection is lost, the peer checks a write with the subset of the schema
  ([peer-schema-design.md](peer-schema-design.md)): the types and the unknown nodes. It
  does not check `must`, `when`, `mandatory` and `unique`, and it does not add
  `ordered-by user` positions (`insert`). The hub checks the types at the first `get`, and gives
  the first error of the other rules as a warning.
- The content of now of a subscription comes in parts if it is large
  ([ipc-design.md](ipc-design.md), "Content in parts"). If one value of it is larger than
  `max_frame`, the hub closes the connection. The peer then tries again each 5 s without an
  end. A loss between two parts leaves a part of the new content in the local data, and all
  of it is stale.
- A TCP try to connect can block the function for as long as the operating system waits.
  A unix socket answers at once.
- The times of the tries (100 ms to 5 s) are fixed.
- If the hub refuses the data of the first `get`, the paths of the registration stay closed, also
  if only one value is wrong. The peer keeps the data in its local tree until the content
  of the hub comes.
- The held data comes only one time, with the first `get` after a reconnect. If the program does not
  answer it, the data of the time without a connection is in the local tree until the hub
  sends its content.
- A subscription without the content of now misses the changes of the time without a
  connection. This stays (owner, 2026-12-15): such a subscription never gets the content
  and never gets `synced`, also not at the restore. A program that needs the data of now
  reads it with `get` when it gets `Connected`. A `get` that is larger than `max_frame`
  is an error for that request only.
- A write while the connection is lost has no size limit and is not saved to disk.
- The other peers see the writes of the time without a connection as one `replace`.
- An event that a provider sends while the connection is lost is not kept.
