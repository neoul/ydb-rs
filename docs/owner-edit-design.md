# An owner writes the configuration at its own paths

Status: built in the hub, in the Rust library and in the commands. The owner chose the two
ways and the default on 2026-12-26. The C library and the packages do not give the warnings
("Remaining work").

## Intent

A program can get its configuration from a place that is not the hub: an operator at its CLI,
or a file of its own. Then the device has the value, and the hub does not. The program sends
the value to the hub with an `edit` at its own path. This document tells what the hub does
with that `edit`.

The hub now handles such an `edit` as the request of a client
([write-rule-design.md](write-rule-design.md), "The rule"). So a lock of another peer, the
full check, or another owner can refuse a value that the device already has. Then the hub
and the device differ, and no refusal can change the device back.

## How data comes to the hub and to a program

The owner listed these cases on 2026-12-26. Only case 1 changes.

| | Case | Who starts | Message | Design |
|---|---|---|---|---|
| 1 | a program got its configuration from its CLI and tells the hub | the program | `edit` | this document |
| 2 | a client writes configuration, and the programs apply it | a client | `edit` or `commit`, then `check` and `apply` | [transaction-design.md](transaction-design.md) |
| 3 | a program tells its state | the program | `edit` | [write-rule-design.md](write-rule-design.md) |
| 4 | a client reads data that changes often, with a limit for the rate | a client | `get`, then `get` of the hub with `refresh_ms` | [pull-read-design.md](pull-read-design.md) |
| 5 | a client calls a function of a program | a client | `call` | [call-event-design.md](call-event-design.md) |
| 6 | a program sends a notice that the hub does not keep | the program | `event` | [call-event-design.md](call-event-design.md) |

Case 1 and case 3 are the same act for a program: it tells what is true on its side. The
hub handles case 3 as a fact, and case 1 as a request.

## What the standards tell

| Topic | Rule | Source |
|---|---|---|
| a lock | the server MUST prevent each change by another session. SNMP and CLI requests to modify the resource MUST fail. | RFC 6241 §7.5 |
| `commit` and a lock | `commit` MUST fail with `in-use` if another session holds the lock of `running` or of the candidate | RFC 6241 §8.3.4.1 |
| an error for "the data changed since you read it" | NETCONF has none. `operation-failed` is for an error that no other tag covers. | RFC 6241 Appendix A |
| the same in RESTCONF | an `If-Match` or `If-Unmodified-Since` header makes the server refuse the edit with `412 Precondition Failed` | RFC 8040 §3.4.1 |
| more than one error | an `<rpc-reply>` MAY have more than one `<rpc-error>`. A server is not required to report more than one. | RFC 6241 §4.3 |
| a warning | an `<rpc-error>` with `<error-severity>` `warning`. No error of the standard uses it. It is for future use. | RFC 6241 §4.3 |

Read for this document: RFC 6241 §7.5 and §8.3.4.1 in full, §4.3 to the description of `error-path`, the entries `in-use` and
`operation-failed` of Appendix A, and RFC 8040 §3.4.1 with §3.4.1.1 and the first part of
§3.4.1.2. Not read: RFC 6241 §8.4 (confirmed commit), RFC 8040 §3.4.1.3 and §3.9 (the `errors` template), and RFC 8342 on the
origin of a value in `operational`.

No standard tells how a program inside a device tells the management system a change of its
own. That is between the hub and its peers.

## Approaches

| | Approach | Result |
|---|---|---|
| A | a new operation, or a field of `edit`, that says "this is a fact" | Each program must choose for each write. A client could mark a request as a fact. |
| B | the program tells only that its data changed, and the hub asks with `get` | The program needs no list of its changes. Each small change sends all data of the registration. |
| C | one owner for one path, so no other owner is there to ask | The hub must cut a change into the parts of each owner again ([write-rule-design.md](write-rule-design.md), "More than one owner of a node"). |
| **D (owner)** | the sender tells the kind: an `edit` of an owner at its own paths. A setting of the hub chooses if the other owners are asked. | No new message. One rule for configuration and state. |

## The rule

A push is an `edit` in which

- each entry is at a node that an active owner registration of the sender has, and
- one entry at least has configuration. A datastore without a schema has no kinds of nodes,
  so there each such `edit` is a push (owner, 2026-12-26).

An entry has configuration if its payload has a configuration leaf, or if it has no payload
and its path is not state only. A `replace` at such a path counts too, also with a payload
of state only: it takes away the configuration that the payload does not have.

"Has" is as for `check` and `apply`: a path of the registration is the path of the node or
the first part of it. A more exact owner below does not hide the node. A registration that
waits in its group is not active.

The rule is the same with a schema and without one (owner, 2026-12-26). An owner above a
node makes a push at the node, also if a more exact owner has it. An owner below makes a
push at its own nodes. The other owners at the node, above it and below it get the change:
as an `apply` with `accept`, as `check` and `apply` with `ask`.

Without a schema, one guard of the store stays ([write-ownership-design.md](write-ownership-design.md)).
An entry at the path of the owner above with the data of a more exact owner in its payload
is refused with `not_owner`, or the hub drops that part with `on_not_owner: ignore`. A
program that sends all its data again after a new connection does not change the data of
the more exact owner in this way. An entry at the path of the more exact owner is a push.

The setting `owner_edit` of the hub chooses what the hub does with a push.

| | `accept` (the default) | `ask` |
|---|---|---|
| for a program that | applied the value before it tells the hub | applies the value after the `ok` of the hub |
| the sender | no `check`, no `apply` | the same |
| the other owners of the nodes | an `apply` as a fact, without `check`. An error in the answer changes nothing. The hub does not wait for the answers. | `check`, then `apply`, as for the request of a client |
| the lock of another peer | does not stop the push | does not stop the push |
| the checks of the hub, with a schema | the small check: the names, the types and the keys. An error refuses the push. The errors of the full check are warnings. | the full check. An error refuses the push. |
| a change of the datastore that the owners apply at that time | `ok` with the warning `in_use`. The hub does not take the data of the push. When that change ends, it asks the sender for its data. | the error `in_use` |
| the reply | `ok` when the datastore has the data. `warnings` has what the hub found. | `ok` when each owner answered `ok` and the datastore has the data |

With `accept`, a push is handled as the data of a load
([owner-load-design.md](owner-load-design.md), "One connection of an owner"), but it
changes only the nodes of its entries. So an owner gets each change of configuration at its
paths that it did not make itself in one place: its `apply`, with the old value and the new
one (owner, 2026-12-26). With `ask`, the hub does what it does now, but for
the lock.

Other rules:

- An `edit` with one entry outside the paths of the sender is no push. All of it is the
  request of a client, also the entries at the paths of the sender. An `edit` applies
  completely or not at all, so the hub does not cut it in two.
- An `edit` with state only is as now: its owner writes it at each time
  ([write-rule-design.md](write-rule-design.md)).
- A datastore without a schema follows the setting too (owner, 2026-12-26). Only the checks
  of the schema are not there. Such a datastore has no kinds of nodes, so each write of an
  owner at its node is a push, also a value that is state for the program. With `accept`,
  the hub takes it at once, and each other owner with a path at the node or above it gets
  the `apply` as a fact. With `ask`, these owners get `check` and `apply`. A program that
  has values that change often registers them at a path that no other owner has
  ([write-rule-design.md](write-rule-design.md), "The rule").
- With `accept`, the hub takes a push also while another owner at the path is lost or did
  not give its first data. The push is a fact, and that owner gives its data when it comes
  ([owner-load-design.md](owner-load-design.md)) (my call). With `ask`, the push gets
  `owner_lost`, as the request of a client.
- A load is as now with the two values of the setting.
- After a push with `accept`, the datastore can have content that breaks a `must` or a
  `leafref`. Then the next request of a client fails the full check until the content is
  correct. This is the same as after a load.
- The subscribers get the change of a push as each other change. The storage peer saves it
  ([storage-peer-design.md](storage-peer-design.md), "The rule").

### A push during a change that the owners apply

A client sets the MTU to 9000. The hub sends `apply` to the program. At the same time an
operator sets 1500 at the CLI of the program, and the program pushes 1500.

- The two messages can pass each other. The hub cannot tell which value the program applied
  last. Only the program knows.
- So the hub does not take the data of the push, and does not keep it for later.
- The hub answers at once. A program that waits for the reply to its `edit` cannot answer
  the `apply`, so a reply that waits for the end of the change stops the two.
- With `accept`, the reply is `ok` with the warning `in_use`. The push is a fact, so it is
  not an error, and the program has nothing to do. When the change ends, with success or
  with an error, the hub sends a `get` for the paths of the entries of the push. The answer
  of the program is the data of now, and the hub takes it as it takes the answer of a `get`
  at a read ([pull-read-design.md](pull-read-design.md), "What the hub takes"). This `get`
  corrects the hub. The reply does not.
  - If a new change starts before the answer comes, the hub does not use the answer. It
    asks again when that change ends.
  - A push to a candidate during a `commit` is asked for in the candidate.
  - `ypeer --owner merge` ends with an error after this warning: the command ends its
    registration and does not stay for the `get`.
- With `ask`, the reply is the error `in_use`. The program did not apply the value yet. It
  sends the `edit` again or tells its operator.

Limits:

- Between the end of the change and the answer to the `get`, the hub can have 9000 while the
  device has 1500.
- If the program does not answer the `get` in the time limit, the hub keeps its data and
  writes a log line. The next push or the next load of the program corrects the hub.

### The setting

```yaml
# the configuration file of yhub
owner_edit: accept      # or ask
```

The option of the command line is `yhub --owner-edit accept`
([hub-config-design.md](hub-config-design.md)). `HubOptions` gets the same field. The hub
does not start with another value. The setting is for all datastores of the hub. In Rust,
the values are `OwnerEdit::Accept` and `OwnerEdit::Ask`.

### Messages

No request gets a new form. A push is the operation `edit` as it is
([ipc-design.md](ipc-design.md)). Its `reply` can have `warnings`. `Peer::edit` and the
functions of the packages do not change. In Rust, `Peer::warnings` gives the warnings of
the last request that waited for its reply, and `Incoming::Reply` has them for a request of
`Peer::start`. `ypeer` writes each warning as a line `ypeer: warning: ...`.

### One form for errors and warnings

Status: built in the hub and in the Rust library. The C library and the packages are in
"Remaining work".

The hub had three forms. The owner decided on 2026-12-26 to make them one, with a key
for the errors as `warnings` is a key for the warnings.

| Where | Form before |
|---|---|
| a `reply` with `status: error` | the fields `code`, `layer`, `error_tag`, `error_app_tag`, `error_path`, `message` and `error_info` beside `type` and `id` ([errors.md](errors.md)) |
| the error of the notice `loaded` | `code` and `message` beside the fields of the notice |
| `warnings` of the notice `loaded` | a list of texts. Each text is the message only. |

The one form: `errors` and `warnings` are lists, and an entry of each has the fields of an
error. A warning is an error that did not stop the request.

```yaml
# an edit that the hub refused
type: reply
id: 12
status: error
errors:
  - code: invalid
    layer: schema
    error_tag: operation-failed
    error_app_tag: must-violation
    error_path: /ports/port[name=a]/mtu
    message: "`must . <= /ports/limit` is false"

# a push that the hub took, with a value that breaks a `must`
type: reply
id: 12
status: ok
warnings:
  - code: invalid
    layer: schema
    error_tag: operation-failed
    error_app_tag: must-violation
    error_path: /ports/port[name=a]/mtu
    message: "`must . <= /ports/limit` is false"

# a push during a change that the owners apply
type: reply
id: 13
status: ok
warnings:
  - code: in_use
    layer: protocol
    message: "the owners apply a change of `running` now. The hub asks for the data when the change ends"

# a load that the hub refused
type: notify
reg: 7
kind: loaded
datastore: running
errors:
  - code: invalid
    layer: schema
    error_tag: invalid-value
    error_path: /ports/limit
    message: "`abc` is not a valid uint8"
```

- A `reply` with `status: error` has `errors` with one entry at least. A `reply` with
  `status: ok` has no `errors`. `warnings` is there only if it has an entry.
- A field of an entry that the hub does not know is absent, as now.
- The errors and the warnings are two lists (owner, 2026-12-26). NETCONF has one list with
  `error-severity` in each entry. With two lists, a program sees a failure without a look at
  each entry. `netconfd` makes one `<rpc-error>` from each entry, with the severity `error`
  for `errors` and `warning` for `warnings`.
- `errors` is a list because one request can have more than one error: an `<rpc-reply>` can
  have more than one `<rpc-error>` (RFC 6241 §4.3). The hub gives one error now.
- The reply of an owner to a `check`, an `apply`, a `get` or a `call` has the same form.
- In Rust, a warning and the error of `Incoming::LoadResult` are an `ErrorEntry`: the code, the
  message and the `ErrorDetail`. An error of the hub stays one `Error::Remote` with the
  first entry.
- The session message `error` stays as it is: the message itself is the error, and the hub
  closes the connection after it ([ipc-design.md](ipc-design.md)) (my call).

## A `commit` after its target changed

A lock does not stop a push. So `running` can change while a client prepares a candidate.

```text
running:  mtu 9000
client:   lock, then an edit of the description in the candidate
program:  pushes mtu 1500          running: mtu 1500
client:   commit                   the candidate has mtu 9000
```

A `commit` gives `running` the whole content of the candidate
([candidate-design.md](candidate-design.md)). Without a rule, the program gets an `apply`
with 9000. The device and the hub agree, but the value of the operator is gone and no one
got an error.

The rule (owner, 2026-12-26: a `commit` tells that its data is old):

- A candidate keeps the version of its target from the time when it got its first change.
  Before that, it follows the target.
- A `commit` fails with `version_mismatch` if the target does not have that version. Nothing
  changes. The message names the target.
- The client sends `discard`. The candidate then has the content of the target of now, and
  the client makes its changes again.
- The rule is for each change of the target, also for an `edit` of a client that does not
  use the candidate.
- A change of state does not change the version of a target, because a target has
  configuration only.

`netconfd` gives `version_mismatch` as `operation-failed` with the message of the hub
([errors.md](errors.md)). RESTCONF has `412 Precondition Failed` for it.

## Differences from RFC 6241

- §7.5 says that a CLI request MUST fail while a session holds the lock. The hub cannot stop
  the CLI of a program. With `accept`, the device has the value before the hub hears of it.
  The hub takes the fact, and the holder of the lock gets `version_mismatch` at its `commit`.
- With `ask`, the hub could obey §7.5 and refuse the push with `in_use`. The owner decided
  on 2026-12-26 that a lock does not stop an owner at its own paths.
- A program that wants to obey §7.5 must refuse the command at its CLI. It has no way to
  ask the hub for the lock now ("Remaining work").

## Tests

- `ydb/src/ipc/hub/push_tests.rs`: each row of the table of the rule for each value of the
  setting, each line of "Other rules", and the push during a change with its `get`.
- `ydb/tests/ipc_push.rs`: the same through a real hub with `Peer`: the warnings, the lock,
  the `apply` of another owner.
- `ydb/tests/ipc_cli.rs`: the option `--owner-edit`, the key `owner_edit` and the warning
  line of `ypeer`.
- `ydb/src/ipc/message.rs`: the form of `errors` and of `warnings` in the `reply` and in
  `loaded`.
- The rule for `commit`: `push_tests.rs` (a push and the edit of a client change the
  target, the candidate follows before its first change, `discard`) and `ipc_push.rs`.

## Remaining work

- `netconfd` does not have a test for `version_mismatch` of a `commit`
  (ydb-netconf, when it uses this version).
- The C library and the packages give the error and the warnings of a load as texts
  ([owner-load-design.md](owner-load-design.md)). They do not give the warnings of a
  `reply`.
- With `accept`, the hub copies the tree of the datastore for each push at a node that
  another owner has, to make the differences of the `apply`. A large datastore with pushes
  that come often pays for it.
- The hub writes no log line when a program does not answer the `get` after a push during
  a change.
- For the `apply` of a fact, `Peer::trees` gives a wrong tree of before. The hub changes the
  datastore and tells the subscribers first, so the copy of the program has the new data
  when the `apply` comes, and the library takes that copy as the tree of before. A load has
  the same result. The `apply` needs a field that tells "the datastore has this change".
  The program then also knows that it cannot refuse. This is a decision of the owner.
- An owner above pushes at the node of a more exact owner while the owners apply a change.
  The hub keeps the path and sends a `get` later. It does not take the part of the answer
  at the node of the more exact owner: the data of an answer to `get` is only for the nodes
  of the registration. Outside a change, the hub takes the same push.
- The form of an error changed (`errors`), and the protocol version stays 1. A program
  with the former library and a hub of now accept each other and cannot read the errors.
  Nothing is released, so no such program is there.
- A `merge` that makes a list entry with only its keys is not a push: its payload has no
  configuration leaf.
- The hub gives only the first error of the full check as a warning
  ([owner-load-design.md](owner-load-design.md), "Remaining work").
- A value that an operator set at the CLI while the program had no connection comes with the
  next load. The storage peer puts the saved value back over it, but with its setting
  `--no-restore` ([storage-peer-design.md](storage-peer-design.md), "Settings for the source
  and for the time of a save"). That setting is not built.
- The setting is for the whole hub. A hub with one program of each kind needs it for each
  registration, as a field of `register`.
- A `commit` fails after each change of its target, also at a node that the candidate did
  not change. The hub could compare the nodes that each side changed.
- A program cannot ask if a peer holds the lock of a datastore.
- Not read: RFC 6241 §8.4, RFC 8040 §3.4.1.3 and §3.9, and what RFC 8342 tells about the origin of a
  value that the system set.
