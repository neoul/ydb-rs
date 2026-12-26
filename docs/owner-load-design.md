# The owner gives its data (`get` of the hub)

Status: built. The owner decided the rules on 2026-12-24.

In this document a load is the first `get` of a registration (`initial: true`) and its
answer.

## Intent

An owner is the program that reads and writes the system behind a path. Example: `ifd` is
the owner of `/interfaces` and sets the MTU of a port. The datastore of the hub must show
what that program has now.

Three cases do not work today:

- An owner starts when the datastore has configuration. The owner gets no `apply` with
  that configuration.
- An owner answers `ok` to an `apply` and loses its connection. Another owner refuses the
  change. The first owner gets no request that takes the change back. The datastore and
  the system of that owner differ, and nothing finds the difference.
- An owner is lost. Another peer changes the configuration at its path. No program applies
  the change.

One rule answers the three cases: at each connection, the owner gives its data of now, and
the hub takes it. While an owner is away, no peer changes the configuration at its path.

## Approaches

| | Approach | Result |
|---|---|---|
| A | The hub is the source. At a connection, the hub compares the data of the owner with the datastore and sends the difference as `apply`. | The hub must know which side is correct after it lost its data. A change during the time without the owner needs a rule. |
| B | The hub remembers each request that takes a change back and that a lost owner did not get. It sends them at the next connection. | It does not help if the program started again and lost what it applied. |
| **C (owner)** | The owner is the source at a connection. It gives all its data at once. While it is away, the hub refuses each change of configuration at its path. | One way for the first connection and for each later one. A change that failed can show in the datastore later (see "A change that failed"). |

The owner chose C: a connection ends because the program or the system stopped, so the
data of the owner after the connection is the fact.

## The rules

1. If an owner loses its connection during a change, the change fails. The other owners
   take it back. The lost owner gives its data of now when it connects again.
2. Each owner registration handles `apply`. A registration with the role `owner` has no
   form without `apply`. A program that has nothing to apply gives a function that answers
   `ok`.
3. While an owner is lost, a `get` at its path works, and a change of configuration at its
   path fails with `owner_lost`. This ends when a peer with the same name or the same group
   registers the path again, or when the registration ends with `unregister`.
4. The peer does not write the data of its local tree again when it connects again. The
   hub asks the owner with `get` at the first registration and at each later connection, and
   it can ask at other times. The answer has the configuration and the state at the paths of
   the registration.
5. When a peer connects again, the data of the owner replaces the data of the hub at the
   paths of the registration.
6. Rule 5 applies with a schema and without one. After it, the owner tells each later
   change of its data with a write, and it gets the changes of other peers with `apply`.
7. An owner must answer `get` and `apply`.

## One connection of an owner

```text
owner                           hub
  register (owner, paths)  -->
                           <--  ok
                           <--  get (reg, paths, initial)
  the data of now          -->  replace at the paths, with the small check
                           <--  ok, and the warnings of the full check
                                other owners of these nodes get `apply`
```

- It is a request of the hub to a peer, as `call`, `check` and `apply` are
  ([register-design.md](register-design.md), "Requests of the hub to a peer"). It has an
  id and a time limit.
- Until the hub has the data of the first load, the registration does not take part in
  a change. A change of configuration at its path fails with `owner_lost`.
- The copy of the data that `Peer` keeps for `Peer::trees` gets the data of the load.
- The change that a load makes goes to the other owners of the same nodes as `apply`,
  without `check`. It is a fact. An error in the answer of such an owner changes nothing,
  and the hub writes a warning.

### The check of the data of a load

The hub checks the data of a load with the small check: the types and the unknown nodes
([peer-schema-design.md](peer-schema-design.md)). It does not check `must`, `when`,
`mandatory`, `unique` and `leafref`. During the start of a system, the data of one owner
can refer to the data of an owner that did not connect yet.

After the load of each owner, the hub runs the full check of the datastore and changes
nothing (owner, 2026-12-24). It gives each error as a warning to the owner of that load
and writes it to the log. So the warnings show which errors are left after each owner. A later change of the datastore runs the
full check as it does now. If the data is still wrong then, that change fails with the
error.

## A lost owner

- The hub keeps the list of the owner registrations: datastore, paths, name of the peer
  and group. The list ends with the hub. A hub that starts again closes the paths that its
  configuration file names in `owners` ([hub-config-design.md](hub-config-design.md)). Each
  other path is open until an owner registers.
- When the connection of an owner ends without `unregister`, its paths stay in the list.
  An `edit` or a `commit` that changes configuration at such a path, above it or below it
  fails with `owner_lost`. A `get` works. An owner of another registration writes its own
  state there.
- The owner is there again when a peer with the same name, or of the same group, registers
  one of the paths as an owner. The path opens after the first load of that registration.
- An entry leaves the list only with `unregister`. A program that is gone for good needs a
  request of an administrator that removes its entry. Without it, the path stays closed.
- If another peer of the group takes over, the path has an owner, and nothing fails
  ([write-rule-design.md](write-rule-design.md), "Groups").
- The marks `stale`, `remove` and `keep` of `on_lost` stay for the state. `on_lost` has no
  mark `refuse`: it is the rule.

## A datastore without a schema

Each owner handles `apply`, so the hub has one rule: a write of another peer at the path
of an owner goes to the owner as `check` and `apply`. An owner that accepts no change of
other peers answers `apply` with an error.

The hub has no schema that tells configuration from state, so it uses the writer
([write-rule-design.md](write-rule-design.md)):

| The path of the write | The result |
|---|---|
| no owner at it, above it or below it | each peer writes |
| the writer is an active owner of it | the data of that owner. The setting `owner_edit` of the hub tells what the other owners at the path and above it get ([owner-edit-design.md](owner-edit-design.md)). The part of another owner below it stays. |
| other active owners | the owners get `check` and `apply`, also for the part of the writer in the same edit |
| each owner of it waits in its group | `not_owner` |

A path `/if/eth[name=e0]` and a path `/if/eth/e0` name the same node. A list that came
with the tag of a list has its keys in the tree, so an owner of `/if/eth[name=e0]` gets
the write with each spelling.

The option `ignore` of an edit drops nothing in such a datastore: the owner gets the
write.

## A change that failed

`ifd` applies `mtu: 9000`, answers `ok` and loses its connection. `ospfd` refuses the
change. The client gets the error, and the datastore keeps `mtu: 1500`. If the program
`ifd` still runs and connects again, its load gives `mtu: 9000`, and the datastore gets
that value. So a part of a change that failed can show in the datastore later. The
datastore shows the system, and the owner accepted this.

## The saved configuration

The hub saves nothing. A peer saves the configuration and puts it back after a load as a
change, so the owners get `check` and `apply` ([storage-peer-design.md](storage-peer-design.md)).

`get` and `apply` are not entries of `handles`: each owner answers them (my call, for the owner
to change).

## The request

The hub has one request for the data of an owner: `get`, the operation that a peer sends to
the hub, in the other direction. The hub sends it at two times:

| | After `register` | When a peer reads |
|---|---|---|
| `initial` | `true` | not there |
| which registration gets it | each owner registration that is active | one with `refresh_ms` ([pull-read-design.md](pull-read-design.md)) |
| `paths` | the paths of the registration | one path |
| what the hub takes | configuration and state | the same, at that path |
| time limit | `txn_timeout_ms` of the hub | the time that is left of the `get` |
| until the answer | the paths are closed for the other peers | the reader waits |
| the notice `loaded` | always | only if the hub refuses the data or has a warning |

```yaml
# hub to owner, after the reply to `register`
type: request
id: 12
from: <id of the hub>
op: get
reg: 7
datastore: running
paths: [/ports/port[name=*]]
timeout_ms: 4000
initial: true

# owner to hub: the payload is one tree from the root
type: reply
to: <id of the hub>
id: 12
status: ok
payload: {ports: {port: [{name: e0, id: 1}]}}

# hub to owner: what the hub did
type: notify
reg: 7
kind: loaded
datastore: running
warnings:              # the errors of the check of the whole datastore
  - {code: invalid, layer: schema, error_tag: operation-failed,
     error_path: /ports/port[name=e0]/mtu, message: ...}
errors:                # only if the hub did not take the data
  - {code: invalid, layer: schema, error_tag: invalid-value,
     error_path: /ports/port[name=e0]/id, message: ...}
```

An entry of `errors` or of `warnings` has the fields of an error ([errors.md](errors.md)).

- Only the hub sends a `get` with `reg`, `paths` or `initial`. The hub answers one of a peer
  with the session error `bad_request`.
- The data of the reply can have the tag of a list (`!ydb!list:key`, `!ydb!leaf-list`), as
  an edit can. No other reply has a tag.
- A program that does not tell the two times apart gives all its data at the paths. That is
  correct for both.
- `handles` of `register` names `call` and `check` only. Each owner answers `get` and
  `apply`, so another entry is unknown: the session error `bad_request`. `refresh_ms` alone
  makes the hub ask at a read.
- A write of another peer at the path of an owner goes to the owner as `apply`, with a
  schema and without one. An owner with `check` gets `check` first.
- The rule of a path that the hub cannot find in a content applies to each owner: an entry
  by its position, and an entry of a list inside `anydata`
  ([register-design.md](register-design.md)).

### What the hub does with a load

- The hub takes from the tree only the nodes that the paths of the registration match. It
  compares each of them with the datastore and changes only what differs. A subscriber gets
  one change for one leaf. A leaf-list, and a list whose order is data, changes as a whole.
- Without a schema, a node also changes as a whole if a list becomes a mapping or gets other
  keys.
- A node with a mark `stale` is written again as a whole, and the mark ends.
- What the datastore has at the paths and the tree does not have goes away. A reply without
  a payload removes all of it.
- If the data has a list without a tag, and the datastore without a schema has a list with a
  tag there, the list keeps its tag. Each entry must have its keys. So a program can read
  its data and give it back.
- The data of another registration below a path stays, also if the registration is of the
  same peer. The data of a lost owner stays too
  ([write-ownership-design.md](write-ownership-design.md)). This applies to the configuration
  too.
- A program can come back with other paths, for example `/if` in place of `/if/eth0`. If its
  data has nodes at the lost path, the hub takes them, and the path is no more lost. If not,
  the old data stays, because another registration of the program can still come.
- The hub checks the names, the types and the keys. If this check fails, the datastore
  does not change, and `loaded` has the error.
- After the change, the hub checks the whole datastore and gives the first error as a
  warning.
- The subscribers get the changes, and a candidate that follows the datastore gets them
  ([candidate-design.md](candidate-design.md)).
- Each other owner that has a node that changed gets one `apply` with the differences,
  after the datastore has the data. The peer of the load gets none. An error in the
  answer changes nothing, and the hub writes a warning. No owner gets a `check`.
- An error in the reply, or no reply in the time, changes nothing. `loaded` has the error
  of the owner, or `timeout` after a `cancel`.
- Until the hub has the data of the first load of a registration, a change of another
  peer at its path, above it or below it fails with `owner_lost`. This applies to `edit`
  and to `commit`. The owner itself writes. After a load that failed, the path stays
  closed until the registration ends.
- A registration of a group that waits gets no request. It gets the first one when it
  becomes active, after the notice `owner`.

### The libraries

| Library | The request | The result |
|---|---|---|
| Rust `Peer` | `Incoming::Get` | `Incoming::LoadResult` |
| C (libydbx) | `YDBX_EVENT_GET` | `YDBX_EVENT_LOAD_RESULT` |
| C++ | `Kind::Get` | `Kind::LoadResult` |
| Python | `"get"` | `"load_result"` |
| Go | `Get` | `LoadResult` |
| Node | `"get"` | `"load_result"` |

- The event has the paths, `initial`, and the data that the peer held (below).
- The program answers the request as a `call`: with one tree from the root as YAML,
  without a payload if it has no data, or with an error.
- The result has the error, if the hub did not take the data, and the warnings. In Rust
  each is an `ErrorEntry`: the code, the message and the detail of an error. The C library
  and the packages give the code and the message of the error, and the message of each
  warning ("Remaining work").
- The libraries give events, and the program answers them. So a library cannot know at
  `register` if the program answers. A program that does not answer the first `get` gets
  the result `timeout`, and its paths stay closed. A program that does not answer an
  `apply` makes that change fail with `timeout`.
- `ydbx_serve` gives a `get` and an `apply` to the function of the registration. Without
  a function, it answers `no_handler`, as it does for the other requests
  ([callback-design.md](callback-design.md)). Rule 7 says "an error of the library": this
  is that error, because a library knows the function only after `register`.
- No library answers a `get` or an `apply` itself.
- The copy that an owner keeps of its data comes from the hub, as each change does
  ([local-data-design.md](local-data-design.md)). So the copy has the data of an answer
  after the hub took it.
- When a peer connects again, it registers again, and the hub asks each owner registration
  for its data. The peer writes no data at the restore. While the connection is lost, a
  write still goes into the data that the peer holds
  ([reconnect-design.md](reconnect-design.md)). The first `get` of a registration after the
  peer connected again has that data: one tree from the root, with the tags of its
  lists. A program without another record of its data answers with it. The library adds it.
  It is not in the message of the hub.

My calls:

- The name `initial`. A subscription uses the same word for its first content.
- The notice keeps the name `loaded`.
- A lock of the datastore by another peer does not stop the data of an owner. The data is a
  fact.
- The rules of "A datastore without a schema": the writer decides, and `ignore` drops
  nothing.
- The data that the peer held is in the first `get` after the peer connected again.

### The command of an owner

`ypeer own PATH...` is one owner registration. Each option is one function of the owner:

| Option | What it does | Without it |
|---|---|---|
| `--get COMMAND` | runs for each `get` of the hub. Its output is one tree from the root. | the owner answers with the data that the hub has |
| `--refresh MS` | `refresh_ms` of the registration. It needs `--get`. | the hub asks only after `register` |
| `--check COMMAND` | runs for each `check`, with the differences on its input | no `check` in `handles` |
| `--apply COMMAND` | runs for each `apply`, with the differences on its input | the owner answers `ok` |
| `--reply YAML` | the answer to each `call` | no `call` in `handles` |

- The command of `--get` has the paths of the request in the variable `YDB_PATHS`, one for
  each line, and `YDB_INITIAL` is `1` for the first request.
- `ypeer merge`, `delete` and `remove` with `--owner`, and `ypeer event`, end their
  registration with `unregister`, so the path does not stay closed.

The names are my call.

## Tests

`ydb/src/ipc/hub/load_tests.rs`, `rule_tests.rs` and `txn_tests.rs` have the tests of the
hub. `ydb/tests/ipc_owner_load.rs`, `ipc_apply.rs`, `ipc_hub.rs` and `ipc_reconnect.rs` go
through a peer. `ydb/tests/support/mod.rs` has the owner of a test that answers `get`.
The cases:

- a first registration: the hub asks with `get`, and the datastore has the data,
- `apply`, `get`, or another name that is not `call` or `check` in `handles`: an error,
- a lost owner: `get` works, an edit of configuration at the path is `owner_lost`, and an
  edit at another path works,
- the owner connects again: its data replaces the data of the hub, and the edit works,
- `unregister`: the path is open again,
- a load with a wrong type: an error. A load that breaks a `must`: a warning, and the
  next edit fails,
- another owner of the same node gets `apply` for the change of a load,
- a datastore without a schema: a write of another peer goes to `apply`, and an error of
  the owner refuses it.

## Remaining work

- After a load that failed, the hub does not ask again. The owner must end the
  registration and register again.
- The hub gives only the first error of the check of the whole datastore as a warning.
- The C library and the packages do not give the layer, the tag and the path of the error
  and of a warning of a load.
- A write with `ignore` at the path of an owner that did not give its data fails with
  `owner_lost`. The option does not drop it.
- A request that removes the list entry of a program that is gone. Its form is not decided.
- The error `owner_lost` of a change at a closed path has no error path. Its message names
  the path.
- The load after a reconnect has the held data only if a registration with the role
  `subscriber` holds the paths. The copy that an owner keeps by default does not count
  ([reconnect-design.md](reconnect-design.md)).
- Not decided: what a load larger than the largest message does.
- Not decided: when the hub asks for all the data after the connection (rule 4 names "other times").
- Not measured: the cost of a load of a large owner at each connection.
