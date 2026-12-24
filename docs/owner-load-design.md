# The owner gives its data when it connects (`load`)

Status: the owner decided the rules on 2026-12-24. The hub, `Peer`, libydbx, the four
packages and `ypeer` have them. "Remaining work" has the list of what is open.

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
| **C (owner)** | The owner is the source at a connection. It gives all its data with `load`. While it is away, the hub refuses each change of configuration at its path. | One way for the first connection and for each later one. A change that failed can show in the datastore later (see "A change that failed"). |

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
   owner has a function `load`. The hub calls it at the first registration and at each
   later connection, and it can call it at other times. `load` gives the configuration and
   the state at the paths of the registration.
5. When a peer connects again, the data of the owner replaces the data of the hub at the
   paths of the registration.
6. Rule 5 applies with a schema and without one. After `load`, the owner tells each later
   change of its data with a write, and it gets the changes of other peers with `apply`.
7. The functions `load` and `apply` are necessary for an owner. A registration without
   them is an error of the library.

## One connection of an owner

```text
owner                           hub
  register (owner, paths)  -->
                           <--  ok
                           <--  load (reg, paths)
  the data of now          -->  replace at the paths, with the small check
                           <--  ok, and the warnings of the full check
                                other owners of these nodes get `apply`
                           <--  apply (the saved configuration, see below)
```

- `load` is a request of the hub to a peer, as `refresh`, `check` and `apply` are
  ([register-design.md](register-design.md), "Requests of the hub to a peer"). It has an
  id and a time limit.
- Until the hub has the data of the first `load`, the registration does not take part in
  a change. A change of configuration at its path fails with `owner_lost`.
- The copy of the data that `Peer` keeps for `Peer::trees` gets the data of `load`.
- The change that a `load` makes goes to the other owners of the same nodes as `apply`,
  without `check`. It is a fact. An error in the answer of such an owner changes nothing,
  and the hub writes a warning.

### The check of the data of `load`

The hub checks the data of a `load` with the small check: the types and the unknown nodes
([peer-schema-design.md](peer-schema-design.md)). It does not check `must`, `when`,
`mandatory`, `unique` and `leafref`. During the start of a system, the data of one owner
can refer to the data of an owner that did not connect yet.

After the `load` of each owner, the hub runs the full check of the datastore and changes
nothing (owner, 2026-12-24). It gives each error as a warning to the owner of that `load`
and writes it to the log. So the warnings show which errors are left after each owner. A later change of the datastore runs the
full check as it does now. If the data is still wrong then, that change fails with the
error.

## A lost owner

- The hub keeps the list of the owner registrations: datastore, paths, name of the peer
  and group. A datastore with `persist` saves the list with its data
  ([persist-design.md](persist-design.md)). A hub that starts again reads the list. A path
  of the list has no owner then, so a change of configuration at it fails with
  `owner_lost` until its owner registers again. The saved state is stale until the `load`.
- When the connection of an owner ends without `unregister`, its paths stay in the list.
  An `edit` or a `commit` that changes configuration at such a path, above it or below it
  fails with `owner_lost`. A `get` works. An owner of another registration writes its own
  state there.
- The owner is there again when a peer with the same name, or of the same group, registers
  one of the paths as an owner. The path opens after the first `load` of that registration.
- An entry leaves the list only with `unregister`. A program that is gone for good needs a
  request of an administrator that removes its entry. Without it, the path stays closed.
- A datastore without `persist` has no saved list. After a start of the hub, its paths are
  open until an owner registers.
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
| the writer is an active owner of it | the data of that owner. The hub asks no owner. The part of another owner below it stays. |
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
`ifd` still runs and connects again, its `load` gives `mtu: 9000`, and the datastore gets
that value. So a part of a change that failed can show in the datastore later. The
datastore shows the system, and the owner accepted this.

## The saved configuration

The data of a datastore with `persist` does not go into the datastore at the start. If it
did, the first `load` of an owner with its default values replaced it.

- The saved configuration goes into a second datastore, the saved copy. The datastore
  itself starts empty, and each `load` fills it.
- Then the hub puts the configuration of the saved copy into the datastore as a change.
  The owners get `check` and `apply` with the difference from the data of their `load`.
  Example: `ifd` loads `mtu: 1500`, the saved copy has `mtu: 9000`, and `ifd` gets an
  `apply` from 1500 to 9000.
- This is the way of a `commit` from one datastore to another
  ([candidate-design.md](candidate-design.md)): the hub has it.
- A setting of the datastore turns this on. Without it, the hub saves nothing, and each
  program saves its own configuration and gives it with `load`.
- After the change, the saved copy follows the configuration of the datastore. It does not
  save state.

The owner decided these two points on 2026-12-24:

- A timer decides when the saved configuration goes in. Each `load` starts the timer
  again. When no `load` came for the time of the timer, the hub puts in the saved
  configuration at the paths that have an owner now, as one change. So the owners that
  start together get one change, and the full check sees the data of all of them. An owner
  that comes later starts the timer again, and its part goes in when the timer ends.
- If an owner refuses the saved configuration, the datastore keeps the data of the `load`,
  and the hub writes a warning. The saved copy keeps its values at the paths of that owner
  until a change at these paths succeeds. An operator can read the two datastores and
  compare them.

My calls, for the owner to change:

- The timer also starts when the hub starts. So configuration at a path without an owner
  goes in when the timer ends the first time, also if no owner connects.
- A path of the saved list whose owner is not there keeps its part in the saved copy. No
  time limit ends this wait.
- The time of the timer is a setting of the hub. Its default is not decided.
- The saved copy does not change at a path before the saved configuration of that path
  went in or was refused.
- The name of the function is `load`, and the entry of `handles` is not written: an owner
  always has `load` and `apply`.

### The parts of the saved copy

My calls, for the owner to change:

- The setting is `restore=after_load` of a datastore with `persist` and a schema. A
  datastore without a schema cannot tell configuration from state, so it cannot have it.
- The saved copy of the datastore `running` is the datastore `running-saved`. The hub
  makes it. A peer reads it with `get`. An `edit` of it by a peer fails with `bad_value`.
- The files of `persist` hold the saved copy, not the datastore
  ([persist-design.md](persist-design.md)).
- The saved copy follows each `edit` and each `commit` that changed the datastore: it takes
  the configuration at each path that changed. It does not follow a `load`. So after a
  `load` the difference of the two datastores is the configuration that the hub puts in.
- When the timer ends, the hub compares the configuration of the datastore with the saved
  copy. The entries that are different make one change. An entry at the path of a lost
  owner, above it or below it, or of an owner without its first `load`, stays out.
- The owners get `check` and `apply` for this change. No peer asked for it, so no peer
  gets a reply. If the change fails, the hub writes a warning.
- The saved configuration replaces the configuration of a `load`: a node that the saved
  copy does not have goes away. The exception is a new owner. An owner is new if the list
  of the owners did not have it before its registration. If the saved copy has no node at
  a path of a new owner, the saved copy takes the configuration of the `load` there.
  Example: a new program `ntpd` registers `/ntp` and loads `server: a`. The saved copy has
  no `/ntp`, so it takes `server: a`, and `ntpd` gets no `apply`.
- If a change of the datastore is in work, or a peer has the lock, or a `load` has no
  answer when the timer ends, the timer starts again.
- The time of the timer is `restore_wait_ms` of the hub, 3000 by default
  (`yhub --restore-wait MS`).

## The form of `load` and `apply`

- `handles` of `register` names `call`, `refresh` and `check` only. `apply` or `load` in
  `handles` is an unknown entry: the session error `bad_request`. Each registration with
  the role `owner` gets `load` and `apply`.
- A write of another peer at the path of an owner goes to the owner as `apply`, with a
  schema and without one. An owner with `check` gets `check` first.
- The rule of a path that the hub cannot find in a content applies to each owner: an entry
  by its position, and an entry of a list inside `anydata`
  ([register-design.md](register-design.md)).
- The libraries give events, and the program answers them. So a library cannot know at
  `register` if the program answers. A program that does not answer a `load` gets the
  result `timeout`, and its paths stay closed. A program that does not answer an `apply`
  makes that change fail with `timeout`.
- `ydbx_serve` gives a `load` and an `apply` to the function of the registration. Without
  a function, it answers `no_handler`, as it does for the other requests
  ([callback-design.md](callback-design.md)). Rule 7 says "an error of the library": this
  is that error, because a library knows the function only after `register`.
- No library answers a `load` or an `apply` itself.
- When a peer connects again, it registers again, and the hub asks each owner registration
  for its data. The peer writes no data at the restore. While the connection is lost, a
  write still goes into the data that the peer holds
  ([reconnect-design.md](reconnect-design.md)). The `load` of a registration after the
  peer connected again has that data: one tree from the root, with the tags of its
  lists. A program without another record of its data answers with it.
- The data of a `load` can have the tag of a list (`!ydb!list:key`, `!ydb!leaf-list`), as
  an edit can. No other reply has a tag.
- `ypeer serve` and `ypeer apply` answer a `load` with the output of `--load COMMAND`.
  Without the option, they give the data that the hub has. `ypeer provide` gives the
  output of `--load COMMAND`, or no data. `serve` and `provide` answer each `check` and
  each `apply` with `ok`.
- `ypeer merge`, `delete` and `remove` with `--owner`, and `ypeer event`, end their
  registration with `unregister`, so the path does not stay closed.

## What the hub has now

Each owner registration gets the request.

```yaml
# hub to owner, after the reply to `register`
type: request
id: 12
from: <id of the hub>
op: load
reg: 7
datastore: running
paths: [/ports/port[name=*]]
timeout_ms: 4000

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
warnings: [...]        # the errors of the check of the whole datastore
code: invalid          # only if the hub did not take the data
message: ...
```

- The hub takes from the tree only the nodes that the paths of the registration match. It
  replaces each of them. A node that the hub has with the same data stays, so no
  subscriber gets a change for it. A node with a mark `stale` is written again. A node of the datastore that a path matches and that the tree
  does not have goes away. A reply without a payload removes all of them.
- The data of another owner below a path stays
  ([write-ownership-design.md](write-ownership-design.md)).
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
- Until the hub has the data of the first `load` of a registration, a change of another
  peer at its path, above it or below it fails with `owner_lost`. This applies to `edit`
  and to `commit`. The owner itself writes. After a `load` that failed, the path stays
  closed until the registration ends.
- A registration of a group that waits gets no `load`. It gets the `load` when it becomes
  active, after the notice `owner`.

### The libraries

| Library | The request | The result |
|---|---|---|
| Rust `Peer` | `Incoming::Load` | `Incoming::Loaded` |
| C (libydbx) | `YDBX_EVENT_LOAD` | `YDBX_EVENT_LOADED` |
| C++ | `Kind::Load` | `Kind::Loaded` |
| Python | `"load"` | `"loaded"` |
| Go | `Load` | `Loaded` |
| Node | `"load"` | `"loaded"` |

- The program answers the request as a `call`: with one tree from the root as YAML,
  without a payload if it has no data, or with an error.
- The result has the code and the message of the error, if the hub did not take the data,
  and the warnings.
- The copy that an owner keeps of its data comes from the hub, as each change does
  ([local-data-design.md](local-data-design.md)). So the copy has the data of the `load`
  after the hub took it.
- A `Peer` that connects again does not write the data of an owner registration. The hub
  asks for it ([reconnect-design.md](reconnect-design.md)).

My calls:

- The time limit of a `load` is `txn_timeout_ms` of the hub.
- A lock of the datastore by another peer does not stop a `load`. The data is a fact.
- The rules of "A datastore without a schema": the writer decides, and `ignore` drops
  nothing.
- The data that the peer held is in the `load` after the peer connected again.
- `ypeer serve` and `ypeer apply` without `--load` give the data of the hub.

## Tests

`ydb/src/ipc/hub/load_tests.rs`, `rule_tests.rs` and `txn_tests.rs` have the tests of the
hub. `ydb/tests/ipc_owner_load.rs`, `ipc_apply.rs`, `ipc_hub.rs` and `ipc_reconnect.rs` go
through a peer. `ydb/tests/support/mod.rs` has the owner of a test that answers `load`.
The cases:

- a first registration: the hub asks for `load`, and the datastore has the data,
- `apply` or `load` in `handles`: an error,
- a lost owner: `get` works, an edit of configuration at the path is `owner_lost`, and an
  edit at another path works,
- the owner connects again: its data replaces the data of the hub, and the edit works,
- `unregister`: the path is open again,
- a `load` with a wrong type: an error. A `load` that breaks a `must`: a warning, and the
  next edit fails,
- another owner of the same node gets `apply` for the change of a `load`,
- a hub with `persist` that starts again: the path is closed until the owner registers.
  The saved configuration comes as `apply` when the timer ends, not before. A second
  `load` before that starts the timer again. A refusal keeps the saved copy,
- a datastore without a schema: a write of another peer goes to `apply`, and an error of
  the owner refuses it.

## Remaining work

The parts, in the order of the work:

- After a `load` that failed, the hub does not ask again. The owner must end the
  registration and register again.
- The hub gives only the first error of the check of the whole datastore as a warning.
- A node of a `load` that differs, or that has a mark `stale`, is replaced as a whole. A
  subscriber gets a delete and the new data, not only the leaves that changed.
- A write with `ignore` at the path of an owner that did not give its data fails with
  `owner_lost`. The option does not drop it.
- The hub writes the list of the owners in its own thread, without `fdatasync`, also with
  the option `persist_thread`. If the write fails, the hub writes a log line and goes on.
- The saved copy is not in the list of the datastores that the hub tells a peer, and not
  in the YANG library.
- The saved copy takes all the configuration at a path that an `edit` changed. If the
  `edit` merged a value into a node, the saved copy can take configuration of a `load`
  below that node with it.
- The time for the saved configuration starts at the first step of time of the hub, not
  at its start.
- A peer can register as an owner in the saved copy, and can lock it.
- A different entry of the saved configuration can be at a node above the path of a lost
  owner, for example when the datastore has nothing there. Then the whole entry stays out
  until that owner gave its data.
- A request that removes the list entry of a program that is gone. Its form is not decided.
- The error `owner_lost` of a change at a closed path has no error path. Its message names
  the path.
- The `load` after a reconnect has the held data only if a registration with the role
  `subscriber` holds the paths. The copy that an owner keeps by default does not count
  ([reconnect-design.md](reconnect-design.md)).
- ydb-netconf gives each error of the hub as an `rpc-error`, so `owner_lost` is
  `operation-failed` with the message of the hub. It has no test of this error: its `rev`
  of ydb-rs does not have `load` yet.
- Not decided: what a `load` larger than the largest message does.
- Not decided: when the hub calls `load` after the connection (rule 4 names "other times").
- Not measured: the cost of a `load` of a large owner at each connection.
