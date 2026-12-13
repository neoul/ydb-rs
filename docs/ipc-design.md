# IPC design: a hub with providers and consumers

Status: the first hub is built. The "Structure" section is the core of the IPC and describes
the code. Parts of later sections are design only, and "Remaining work" says which. The design
started on 2026-12-10. The IPC that existed before is described in `ipc-current.md` (deleted on
2026-12-12 with the old code; it is in the git history). Items marked **open** are not decided.
Items marked **my call** were proposed by the writer, not decided by the owner.

## Goal

One channel between processes that carries state (data that stays), events (data that does
not) and commands (requests with answers). A central **hub** holds the merged state. Peers
connect to it as **providers** (they own data), **consumers** (they read it) or both.

## Requirements

| # | Requirement |
|---|---|
| R1 | The hub holds the merged state of everything its providers publish. |
| R2 | A provider declares a path and owns the data there (a **claim**). A claim has an id, a message type and an ownership. |
| R3 | Claims may overlap and nest. |
| R4 | A consumer subscribes to a path; data below the path is selected by the hub. |
| R5 | Request/response with an acknowledgement, as a synchronous and an asynchronous API. |
| R6 | Stateless messaging (nothing is stored) is possible. |
| R7 | The same channel carries commands, status and other information. |
| R8 | The transport can be extended; the serialization is YAML to start with and can be replaced. |
| R9 | The hub can be redundant (two or more processes). |
| R10 | The hub owns several datastores. A datastore has a write permission and an optional schema. |

## Concepts

| Term | Meaning |
|---|---|
| **Hub** | The central process. Holds the merged state, routes messages, enforces ownership. (Other names considered: switch, bridge, broker, bus, router. Hub is neutral: it stores and routes.) |
| **Peer** | One connection to the hub, whatever its roles. |
| **Provider** | A peer role: declares claims and changes the data they cover. It is the **owner** of that data. |
| **Consumer** | A peer role: subscribes, reads, calls owners. A peer may be provider and consumer at once. |
| **Datastore** | A named store of data that the hub owns. It has a write permission (`owner` or `any`) and an optional schema. Requests address a datastore and a path. The term replaces "instance". See [architecture.md](architecture.md). |
| **Claim** | A provider's declaration `(datastore, path, message type, priority)`. Replaces what the old protocol called *origin* for ownership purposes. |
| **Provider ID** | The id of the peer that made a claim. The old *origin* (last writer) becomes this for owned data. |
| **Priority** | Number that ranks claims on the same path; higher wins. Called *strength* (`OWNERSHIP_STRENGTH`) in DDS; renamed by the owner 2026-12-11. |
| **Merged state** | What the hub holds per datastore: the union of all providers' data. |
| **Subscription** | A consumer's path (with wildcards) and options. |
| **Liveliness** | How the hub knows a peer is alive; see below. |

## Structure

This section is the core of the IPC (owner's direction, 2026-12-12). The reasons for it are in
[ipc-layers-design.md](ipc-layers-design.md).

### Layers

The split follows the four layers of NETCONF (RFC 6241 §1.2: Secure Transport, Messages,
Operations, Content). A session layer is added for the handshake and keep-alive.

| Layer | Task | On the wire | Code |
|---|---|---|---|
| transport | move one byte string | frames | `ipc/transport.rs`, `ipc/addr.rs` |
| session | open and keep a connection | `hello`, `welcome`, `error`, `ping` | `ipc/session.rs`, `ipc/handshake.rs` |
| message | who gets it, is there an answer | `request`, `reply`, `notify` | `ipc/message.rs` |
| operation | what to do | `op` and its parameters | `ipc/op.rs`, `ipc/hub/` |
| content | the data and its rules | `path`, `payload` | `ydb` core |

`ipc/wire.rs` is the codec. It turns a message into wire YAML and back.

Rules:

- A layer uses only the layer below it.
- A new function is a new `op` or a new parameter. It is not a new message type.
- One word has one meaning. `session` means only the layer of the handshake.

### Messages

| Type | Direction | Fields of the message layer |
|---|---|---|
| `request` | peer to hub. Hub to owner for `call` and `cancel`. | `op`, `id` (optional), `from` (only the hub writes it) |
| `reply` | the answer to a `request` | `id`, `to` (only owner to hub), `status`, `code`, `message`, `payload`, and `stale` for `get` |
| `notify` | hub to peer only | `sub`, `kind` |

- A `request` with an `id` gets exactly one `reply`. A `request` without an `id` gets none.
- A `notify` gets no answer.
- The `reply` does not repeat the `op`. The sender knows the `op` from the `id`.
- A message that the hub cannot read, and a `reply` or `notify` that only the hub may send,
  get the session message `error`.

```yaml
type: request          # peer -> hub
id: 11
op: get
datastore: operational
path: /sys

type: reply            # hub -> peer
id: 11
status: ok
payload: {fan: {speed: 10}}
stale: [/sys/fan]      # only if a stale mark touches the path

type: notify           # hub -> peer
sub: 3
kind: change
edit: delete           # no `edit` means merge
datastore: operational
path: /sys/fan
```

### Datastore settings

The **write permission** of a datastore tells who can change its content.

| `write_permission` | Who can write | Also used here | Built |
|---|---|---|---|
| `owner` | only the peer that owns the path by a claim | `claim`, `unclaim`, `event`, `call` | yes |
| `any` | each permitted peer. If there is a lock, only the holder of the lock. | `lock`, `unlock` | yes ([any-datastore-design.md](any-datastore-design.md)). `commit` and `discard` are not built. |

The other settings do not depend on the write permission: `schema`, `validate` (`syntax` or
`full`) and `persist` (a file). `schema` and `validate` are built
([schema-datastore-design.md](schema-datastore-design.md)). `persist` is built
([persist-design.md](persist-design.md)).

### Operations

Only `edit` changes content.

| Group | `op` | What it does |
|---|---|---|
| read | `get`, `subscribe`, `unsubscribe`, `peers` | read content, or watch it |
| write | `edit` | change the stored content |
| lock | `lock`, `unlock` | keep the other peers from changing an `any` datastore (RFC 6241 §7.5, §7.6) |
| ownership | `claim`, `unclaim` | tell who takes care of a path. No content changes, but `unclaim` follows `on_lost`. |
| delivery | `event`, `call`, `cancel` | `event` tells the subscribers that something happened, and the hub does not store it. `call` asks the owner to do something and returns its result, as a YANG `rpc` or `action` does (RFC 7950 §7.14, §7.15). With a schema, the hub checks both ([call-event-design.md](call-event-design.md)). |

| `op` | Parameters | `id` | Answer from | `write_permission` |
|---|---|---|---|---|
| `get` | `datastore`, `path` | needed | hub | both |
| `subscribe` | `datastore`, `path`, `initial` | needed, it becomes `sub` | hub | both |
| `unsubscribe` | `sub` | optional | hub | both |
| `peers` | `name` | needed | hub | no datastore |
| `edit` | `datastore`, `edits`, `ack`, `on_not_owner` | optional | hub | both |
| `claim` | `datastore`, `path`, `priority`, `on_lost` | optional | hub | `owner` |
| `unclaim` | `datastore`, `path` | optional | hub | `owner` |
| `event` | `datastore`, `path`, `payload` | optional | hub | `owner` |
| `call` | `datastore`, `path`, `payload`, `timeout_ms` | needed | owner of the path | `owner` |
| `cancel` | `target` (the `id` of the call) | not used | none | `owner` |
| `lock`, `unlock` | `datastore` | needed | hub | `any` |

An `op` that the hub does not know gets the error code `unknown_op`.

#### `edit`

```yaml
type: request
id: 12                  # optional
op: edit
datastore: operational
edits:                  # all of them apply, or none
  - {op: merge,  path: /system, payload: {hostname: r1}}
  - {op: delete, path: /system/motd}
```

| `op` of an entry | `payload` | Meaning | Error |
|---|---|---|---|
| `merge` | needed | merge the value at the path | |
| `replace` | needed | delete what is there, then write the value | |
| `create` | needed | as `merge`, but there must be nothing at the path | `invalid` |
| `delete` | none | delete the node, which must exist | `invalid` |
| `remove` | none | delete the node if it exists | |

In an `owner` datastore the peer must own every path of the `edit`. If it does not own one of
them, nothing changes. `on_not_owner: ignore` then drops the whole `edit` without an error.
The operations are those of `Yangdb::apply` ([yangdb-apply-design.md](yangdb-apply-design.md)).

#### All or none

An `edit` of one entry changes the tree once or not at all. For an edit with more entries, and
for a `replace`, the hub notes what each entry can change before it applies the entry
(`ipc/hub/undo.rs`). After a failure it puts the notes back, the latest first. A note holds a
place (the keys from the root) and what was there.

| The path of the entry | Noted |
|---|---|
| exists | the node at the path |
| is missing from some node on | that node, as "nothing there": to undo, remove it and the parents that the entry made |
| is an entry of a list | that entry |
| goes through a sequence, or is `/` | the whole sequence, or the whole tree |

A datastore without a schema keeps its mappings sorted by key, so a node that is put back is
where it was.

#### Cost of `edit`

Measured on 2026-12-13 with `cargo test --release -p ydb --lib measure_edit_cost --
--ignored --nocapture` (one machine, WSL2). The datastore has N entries of three leaves. Each
number is the mean of 50 runs. "Copy" is the first form, which copied the whole datastore.

| N | 1 merge | 2 merges, copy | 2 merges, undo | `replace`, copy | `replace`, undo |
|---|---|---|---|---|---|
| 100 | 2 µs | 44 µs | 5 µs | 38 µs | 4 µs |
| 1,000 | 2 µs | 431 µs | 5 µs | 389 µs | 4 µs |
| 10,000 | 2 µs | 9.9 ms | 4 µs | 9.6 ms | 4 µs |
| 100,000 | 2 µs | 110 ms | 5 µs | 108 ms | 4 µs |

To add one new entry and remove it again took 7 µs, 34 µs, 0.7 ms and 20 ms for the same N.
That cost was not from the undo: to find a `module:` form (RFC 7951 §4), the `ydb` core
compared a missing key with every key. A mapping now counts its `module:name` keys
(`Names`, `ydb/src/names.rs`), and does not search when the count is 0. The same four cases
then take 3 to 4 µs.

### Notifications

| `kind` | Fields | Meaning | Stored |
|---|---|---|---|
| `change` | `datastore`, `path`, `edit`, `payload` | the content changed, also the initial content | yes, a new subscriber gets the current content |
| `event` | `datastore`, `path`, `payload` | the owner sent an event | no, only subscribers that exist now get it |
| `stale` | `datastore`, `path` | the data belongs to an owner that is gone | the mark stays until a write |
| `synced` | none | the initial content is complete | no |

The order for one subscription: `reply`, `change`, `stale`, `synced`, then live notifications.

### Control messages: `ping`

`ping` is a session message, not one of the three message types above: it carries no data, is not
stored, not routed and gets no reply (my call, 2026-12-11). It exists to keep the lease (see
"Liveliness"); any other message does the same job, so a peer sends `ping` only when it has
nothing else to send.

```yaml
type: ping
mid: 12        # optional, like on every message
```

- Peer to hub: every `lease_ms / 3` when idle. Hub to peer: every `heartbeat_ms` when idle.
- The receiver only notes the time; it does not answer. (A round-trip probe would need a
  `pong`; not planned.)
- It has no `id`, so the one-reply rule does not apply; it has no payload; a `ping` with other
  fields is `bad_request`.

## Ownership

- The owner of a node is decided by the claims that cover it. **Longest prefix wins**: if P1
  claims `/a` and P2 claims `/a/b`, then `/a/b/**` belongs to P2 and the rest of `/a` to P1.
  (Decided.)
- Several providers may claim the **same path**. The one with the highest priority among the
  alive ones owns it, as DDS `OWNERSHIP` `EXCLUSIVE` does; the owner changes when a higher-priority
  claim appears, when priorities change or when the owner is lost. (Decided; DDS behavior
  taken from vendor documentation, not from the OMG text.)
- Equal priorities: the claim made first keeps ownership; later claims queue behind it in
  order and take over in that order when the owner is lost. (My call: the owner does not flap.
  DDS breaks ties differently, by writer GUID as far as I know; not read in the OMG text.)
- A write by a peer that does not own the node: the writer chooses with an option
  `reject` (the write fails with an error) or `ignore` (it is dropped, as DDS does).
  Default `reject`, because a silent drop hides mistakes. (Decided that it is optional; the
  default is my call.)
- In an `owner` datastore a consumer changes nothing. It asks the owner with `call`. A peer
  that wants to write there is a provider. (Decided.)

### Liveliness

Liveliness answers "is this provider still there?". The hub learns it in two ways:

1. **The connection:** a closed or broken socket means the peer is gone at once.
2. **A lease:** each peer sends a heartbeat (or any message) within a *lease duration* it
   declared; silence for longer means it is gone even if the socket looks open (a hung
   process, a cut cable on TCP). DDS has the same idea with automatic and manual kinds; the
   kinds are not taken over here.

Lease rules (my call, 2026-12-11):

- Any message from a peer counts as a heartbeat. A peer with nothing to send sends `ping`
  every `lease_ms / 3`.
- If the hub receives nothing for `lease_ms`, it treats the peer as lost and closes the
  connection. A normal close is handled at once, without waiting for the lease.
- The other direction: the hub sends `ping` every `heartbeat_ms` when it has nothing else to
  send; a peer that hears nothing from the hub for `3 * heartbeat_ms` closes the connection
  and reconnects.

**One clock.** Only the hub judges liveliness: a peer is alive while its connection is open
and the hub has received some message from it within the lease (any message counts as a
heartbeat; a peer with nothing to send sends a `ping`, name open). All consumers therefore see
the same owner at the same time. (My call, after the comparison with DDS below: in DDS each
reader decides with the writer's `lease_duration`, the specification was ambiguous about it
(OMG issue DDS15-332), and readers can disagree for a moment.)

When a peer is lost, each of its claims is **released**: the next-highest-priority claim on the same
path takes over, and if there is none the path has no owner. What happens to the data the
lost provider wrote is a per-claim option `on_lost`: `remove` (delete it, subscribers see
deletes), `stale` (keep it and mark it as stale) or `keep` (keep it, as today). Default
`stale`. (The default is my call.) A consumer learns of a mark in three ways: the message `stale` when
the owner is lost, the message `stale` after the initial content of a new subscription (before
`synced`), and the field `stale` in the reply to `get`.
Zenoh does the equivalent with liveliness tokens that turn into a Delete when dropped.

## Subscriptions

- A consumer subscribes to `(datastore, path pattern)`. The hub filters: only changes under
  the pattern are sent. (Decided.)
- On subscribing a consumer may ask for the current content first, followed by a marker that
  says the content is complete, then changes; or changes only. (Modeled on gNMI's
  `sync_response` and `updates_only`; gNMI was read from vendor documentation only.)
- Pattern syntax (my call, 2026-12-11): an absolute path whose segments may be `*` (exactly one
  segment) or `**` (zero or more segments), as in Zenoh key expressions; `/**` is everything.
  No predicates (`[name='eth0']`) and no XPath functions in the first version: a consumer who
  needs a filter subscribes with `**` and filters itself. A pattern that is not an absolute
  path is answered with `bad_request`. The hub matches by comparing segments only.

## Reading once: `get`

(Owner's direction, 2026-12-12.) The operation `get` reads the content at one path without a
subscription. The hub answers itself. It does not ask the owner, and any peer may read.

- The path has no wildcard (`bad_request`). An unknown datastore is `bad_request`.
- The hub runs on one thread, so the answer is the content of one moment.
- The `reply` has no `payload` if there is nothing at the path (`status` is still `ok`).
- `stale` in the `reply` lists the stale marks at, below or above the path. A mark means the
  data at and below it belongs to a provider that is gone, or was loaded with
  `restore=stale`.
- An answer that is larger than `max_frame` is `bad_request`. Read a smaller part.

## Requests, answers and acknowledgements

Rule: **every `request` that carries an `id` gets exactly one `reply`, and a `request` without
an `id` gets none.** The hub guarantees it: the reply comes from the real destination or, when
that cannot answer, from the hub as an error. (Proposed 2026-12-11 after finding that the first
draft left several cases without a reply or with more than one. The rule is the owner's request,
the details are my calls unless marked.)

| `op` with an `id` | Who makes the `reply` | Notes |
|---|---|---|
| `call` | the owner, or the hub with an error | |
| `get`, `peers` | the hub | with the content |
| `edit`, `event`, `claim`, `unclaim`, `unsubscribe` | the hub | `ok` after the hub applied it |
| `subscribe` | the hub | the `reply` comes first, then the notifications with `sub: <id>` |
| `cancel` | none | it tells the hub to drop a pending call (see below) |

`accepted` is an optional message that is not built. The hub could send it when it has queued
a `call`, before the `reply`. It would never replace the `reply`. (Open: whether to have it.)

### Ids

- An `id` is chosen by the requester and is unique **among its own pending requests on one
  connection**. The hub does **not** rewrite it.
- The identity of a request all the way is the pair **`(from, id)`**, as `SampleIdentity` is in
  DDS. `from` is the requester's peer id and **only the hub writes it**: a `from` sent by a
  peer is ignored. The hub forwards the request to the owner with `from` added; the owner
  copies `to: <from>` and `id` into its `reply`.
- The hub keeps a table of pending requests, `(from, id) -> (owner connection, deadline)`, for
  deadlines, `owner_lost` and the checks below. It is removed when the terminal reply is sent.
- Checks the hub makes (all three are needed, none is optional):
  1. `from` is set by the hub only.
  2. A `reply` is forwarded only if it comes from the owner connection recorded in the
     entry for `(to, id)`; otherwise it is dropped (a peer cannot answer for another).
  3. A request whose `id` is already pending for that requester is answered with
     `bad_request`.
- The owner must treat the pair as the key: two requests with the same `id` from different
  `from` are different requests.

```yaml
# consumer A -> hub          # hub -> owner P              # owner P -> hub        # hub -> consumer A
type: request                type: request                 type: reply             type: reply
id: 7                        id: 7                         to: A.4321              id: 7
op: call                     from: A.4321   # by the hub   id: 7                   status: ok
datastore: main              op: call                      status: ok              payload:
path: /system/fan            datastore: main               payload:                  state: reset
timeout_ms: 5000             path: /system/fan               state: reset
payload:                     timeout_ms: 5000
  action: reset              payload:
                               action: reset
```

In a datastore with a schema, the `path` of a `call` names the operation itself, for example
`/system/fan/reset`, and the `payload` holds its input
([call-event-design.md](call-event-design.md)).

### Error codes

Each refusal has a `layer` and an `error_tag`
([error-model-design.md](error-model-design.md)). A refusal can also say which constraint failed and where (`error_tag`, `error_app_tag`,
`error_path`, `error_info`, [error-detail-design.md](error-detail-design.md)).

Used in `status: error` replies (`code`, and a `message` for people). The hub makes all of
them except `denied` and `invalid` when the owner or the datastore says so (my call).

| Code | Meaning | Made by |
|---|---|---|
| `bad_request` | the message cannot be read | hub |
| `bad_value` | the message is readable, but a value does not fit (`timeout_ms`, pattern, path, datastore name, an `id` already pending) | hub |
| `no_owner` | nobody owns the path | hub |
| `owner_lost` | the owner was lost while the request was pending | hub |
| `timeout` | no answer within `timeout_ms` | hub |
| `connection_lost` | the connection to the hub closed while the call was pending | the local library |
| `not_owner` | an `edit` by a peer that does not own the node (option `reject`) | hub |
| `denied` | the owner or the datastore refuses (not allowed) | owner or hub |
| `invalid` | the value fails validation, or another rule of the edit does not permit it | hub or owner |
| `exists` | a `create` of an `edit` found the data | hub |
| `missing` | the data that a `delete`, `none` or `call` needs is not there | hub |
| `unknown_op` | the hub does not know the `op` | hub |
| `lock_denied` | the lock is not free, or the peer does not hold it | hub |
| `in_use` | another peer holds the lock of the datastore | hub |
| `busy` | the peer already has 1024 pending requests; try again later, nothing was forwarded | hub |

`busy` is a refusal because of load, not of the request: the same request may succeed later.
It is not used for a slow owner (that is `timeout`).

### Message id

An optional field `mid` on every message, separate from the request `id` (owner's request,
2026-12-11; the details are my call):

- **`mid`** (message id): chosen by the sender, unique per sender and connection (a counter).
  It names *this message* for logs, traces and duplicate detection. A reply carries
  `re: <mid>` of the message it answers. `id` stays the request/ack correlation key and a
  message may have both; a message with only `mid` gets no reply (the one-reply rule is about
  `id`).
- It counts as a scalar in the wire checks (length limit open, 64 bytes proposed).
- A message tag was considered and left out by the owner.

### Late replies, retries and cancel

- A reply for an entry that no longer exists (the requester gave up, disconnected, or the
  hub already sent a `timeout`) is dropped by the hub.
- If the **requester disconnects**, the hub removes its entries and may send the owner a
  `cancel` for each forwarded request (best effort; the owner may have done the work).
- A requester that sends `cancel` for its own `id` ends the entry; there is no reply to
  `cancel`, and the requester's call returns `cancelled` locally.
- Delivery is **at most once**: the hub never repeats a request, and a retry after a timeout
  is a new request with a new `id` that the owner may run a second time. No duplicate
  detection. (My call.)
- A reply is one message, at most `max_frame`; streaming replies are not planned.

### Time out

(My call, 2026-12-11.) `timeout_ms` is optional; the default is **5000** and the hub's limit
is **60000**. A value that is zero, negative, not a number or above the limit is answered
with `bad_request` and the request is not forwarded: the hub does not clip the value, because
the requester would not know it was shortened. There is no "wait forever". Each peer may have
at most **1024** pending requests; the next one gets `busy` (a new error code, next to
`timeout`, `no_owner` and the others, see "Error codes"). `timeout` itself is made later by the hub, when a valid
request got no answer in time.

### The API

Both forms use the same pending table of the library, keyed by `id`: the blocking call sends
the request and serves the connection until the reply for its `id` arrives or its
`timeout_ms` passes (the local time-out is slightly longer, so that the hub's `timeout` normally
arrives first); the non-blocking call returns the `id` at once and delivers the reply to a
callback, or to a poll of `serve`. Both fail the same way: the error codes above, and
`connection_lost` when the connection to the hub closes while the entry is pending.

### Acknowledgement scope (`edit`)

The parameter `ack` of `edit` says what the `reply` confirms.

- `back2back` (default): the hub applied the edit.
- `end2end`: the hub applied it and queued it to every matching subscriber. It does not wait
  for the subscribers. (My call. The owner left the exact meaning open.)

An `edit` without an `id` gets no confirmation. A `call` does not use `ack`: its end is the
`reply` of the owner.

### Comparison with DDS (from vendor documentation and the OMG issue tracker, not from the specification text)

| | DDS (DDS-RPC, Fast DDS and RTI Requester/Replier) | this design |
|---|---|---|
| request identity | `SampleIdentity` (writer GUID and sequence number) made by the middleware, unique everywhere; the replier copies it into `related_sample_identity` of the reply | `id` chosen by the requester; the pair `(from, id)` with `from` set by the hub is the identity, as in DDS |
| replies per request | zero, one or many (several repliers, or several replies of one replier) | exactly one terminal reply |
| time out | local to the requester; `wait_for_replies(min, max_wait)` may return fewer replies without an error | the hub measures the deadline and sends `timeout` |
| the replier disappears | no notice found | the hub sends `owner_lost` |
| who receives a request | every matching replier of the request topic; ownership is a property of data topics and is unrelated | the owner of the path; request routing and data ownership are one thing |
| a write by a non-owner | dropped without error | option `reject` (default) or `ignore` |
| who decides that an owner is lost | each reader, with the writer's lease | the hub, with one clock |

What the comparison changed: the "One clock" rule above. What it did not change: exactly one
reply per `id` is the owner's requirement, so DDS's many replies map to the later
scatter-gather type. The rule that a request already forwarded stays with the old owner when
the ownership changes has **no counterpart in DDS** (DDS ownership is about data samples, not
requests in flight); it is my call and not backed by DDS.

## The hub and its datastores

- The hub owns any number of datastores. A datastore has a name, a write permission and an
  optional schema. A schema is a named set of YANG modules. Several datastores can use one
  schema.
- Write permission `owner`: providers claim paths and write them. Other peers only read and
  call. The hub does not save the data. Write permission `any`: permitted peers write with
  validation, locks and commit. The hub can save the data. See
  [architecture.md](architecture.md), section 5.
- Requests carry the datastore name in the field `datastore`. The path is the plain path of
  the data. Decision D1 of architecture.md.

### Redundancy

The hub can run as two or more processes. **Open:** the design is not decided. What is known:

- Soft state: for `owner` datastores the providers own the data, so a new hub can be refilled
  when providers reconnect and publish their claims and state again.
- Hard state: an `any` datastore holds data no provider owns (configuration), which is
  persisted (snapshot and log) and must be copied to the standby.
- Candidate design (not chosen): active/standby. One hub is active; a standby follows it as a
  consumer of everything (`**`) over the same protocol; peers are given a list of hub
  addresses and reconnect to the next one; who is active is decided by a lock, for example a
  file lock or a lease. Consensus (Raft and similar) is not planned: it is needed only if
  there must be no data loss and no split brain across machines.

## Transport and codec

The layers are in "Structure". This section gives the lower layers.

- **Transport** is a trait over a *message channel*, not a byte stream: a listener that
  accepts channels, a connector that opens one, and on a channel "send one message" and
  "receive one message" (a message is a byte string). Requirement: reliable and ordered.
  Framing is a detail of the transport that needs it. Stream transports (Unix socket file,
  Linux abstract socket, TCP, TLS) use the shared length-prefix helper (u32 big endian, as
  today); transports that keep message boundaries (WebSocket, `SOCK_SEQPACKET`, QUIC
  datagrams, a shared-memory queue) pass messages through, so there is no double length
  prefix. The three existing transports become implementations; others can be added without
  touching the layers above.
- **`is_streamed`:** a channel states whether it is a byte stream (true: the shared helper
  adds and removes the length prefix) or keeps message boundaries (false: messages pass
  through). The code above the transport never needs it; the helper and the tests do. A
  channel also reports its largest message (`max_message`, from its own limit, for example
  a datagram size) and **peer information** (remote address; for a Unix socket the peer's
  uid and pid), which the hub may use for authentication later. (Proposed 2026-12-11 after
  comparing with Zenoh's `LinkUnicast`, which carries `is_streamed`, the MTU and both
  locators; the names here are my call.)
- **Scheme names** (owner approved 2026-12-11; the reason for the old `uss` is not recorded in
  the repository): the canonical names say what they are: `unix` (a Unix socket file),
  `unix-abstract` (a Linux abstract Unix socket, no file) and `tcp`. The names of the current
  protocol stay as **aliases** and must keep working, because the C header and the bindings
  use them: `us`, `uds` for `unix`, and `uss` for `unix-abstract`. New documentation and
  examples use the canonical names; a transport reports its canonical name in `scheme()`.
- **Address:** `scheme://location[#options]`. The part before `#` is what the scheme needs
  (`tcp://host:3677`, `unix:///run/ydb.sock`); the part after `#` carries settings of that
  transport as `key=value` pairs separated by `;` (for example `tcp://host:3677#nodelay=1`),
  so a setting can be added later without a new scheme. Unknown keys are an error
  (`InvalidAddress`), not ignored, so that a misspelled option is noticed. The existing
  addresses stay valid and have no options. (Taken from the Zenoh `EndPoint` form
  `locator[#config]`; the `;` and `=` syntax is my call. No option is defined yet.)
- **Codec**: YAML for now, in a fixed **wire subset** (see "Wire YAML"). A new codec
  (JSON, MessagePack, CBOR, protobuf and so on) can be added later and is named in `Hello`.
  `Hello` and `Welcome` are read before any codec is agreed, so they are always in the wire
  YAML, whatever codec is chosen afterwards (the same approach as NATS `INFO`/`CONNECT` and
  Kafka `ApiVersions`: the first messages have a fixed form).
- The session layer adds what the current protocol lacks: a protocol version, unknown
  message types that are answered with an error instead of dropping the connection, and
  reconnection.
- **Frame header** (stream transports, decided 2026-12-11 by the owner): 6 bytes, a `u32`
  big-endian length and a `u16` big-endian **flags** field. No flag is defined yet: a sender
  writes 0 and a receiver refuses a frame with any bit set (`InvalidData`), so an unknown
  flag is never ignored silently. Candidate uses: "fragment" (with a "last fragment" bit) and
  "compressed". Per-connection properties (codec, version, size limit) are negotiated in the
  handshake, not marked on every frame. The length is checked against the limit as soon as
  its 4 bytes have arrived. (An alternative was to use the unused top bits of the `u32`
  length; the owner chose a separate 2-byte field. This changes the wire format: peers of
  the earlier format with a 4-byte header cannot talk to this one.)
- **Size and fairness:** the frame limit (64 MiB today, held whole in memory) must be
  configurable on the hub, so that one peer cannot make it reserve a large buffer. A large
  snapshot on a connection delays heartbeats and acks behind it, which can expire a
  liveliness lease. **Open:** split large messages into fragments, give small messages
  priority on the connection, or leave it to a multiplexing transport (QUIC, HTTP/2).

### Transport trait (draft, 2026-12-11)

A sketch of the contract, event driven on `mio` as the current code is. It was **type-checked
once** in a scratch crate (`cargo check` with `mio` 1.2.5) and nothing implements it yet; the
names are my call. No async runtime: the hub (and a peer's `serve`) owns one `mio::Poll`, and
channels only expose a source to register.

```rust
/// What a transport knows about the other end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerInfo {
    pub address: String,
    pub uid: Option<u32>,
    pub pid: Option<u32>,
}

/// The result of queueing one message.
#[derive(Debug, PartialEq, Eq)]
pub enum Queued {
    Ok,
    /// The send queue is over its limit; the message was not queued.
    Full,
}

/// One connection that carries whole messages, reliably and in order.
pub trait Channel: Send {
    fn is_streamed(&self) -> bool;
    fn max_message(&self) -> usize;
    fn peer(&self) -> &PeerInfo;
    /// Queue one encoded message; never blocks. The bytes are shared: the same `Arc` may be
    /// queued on many channels, so a message is encoded once for all its receivers.
    fn send(&mut self, msg: Arc<[u8]>) -> io::Result<Queued>;
    /// Bytes queued and not yet written.
    fn queued_bytes(&self) -> usize;
    /// Write as much of the queue as the OS accepts; true when the queue is empty.
    fn flush(&mut self) -> io::Result<bool>;
    /// Read what is available; push each complete message into `out`.
    /// `Ok(false)` means the other side closed in order.
    fn receive(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<bool>;
    /// The handle to register with a `mio::Poll`.
    fn source(&mut self) -> &mut dyn Source;
}

pub trait Listener: Send {
    fn accept(&mut self) -> io::Result<Option<Box<dyn Channel>>>;
    fn source(&mut self) -> &mut dyn Source;
    fn local_address(&self) -> String;
}

pub trait Transport: Send + Sync {
    fn scheme(&self) -> &'static str;
    fn listen(&self, location: &str, options: &[(String, String)]) -> io::Result<Box<dyn Listener>>;
    fn connect(&self, location: &str, options: &[(String, String)]) -> io::Result<Box<dyn Channel>>;
}
```

How the pieces are used:

- The hub registers `Listener::source` and every `Channel::source` in its poll. A readable
  listener: call `accept` until `None`. A readable channel: `receive`; each message goes to
  the session layer (first `hello`, then the codec). A writable channel: `flush`; the hub asks
  for write interest only while `queued_bytes() > 0`.
- `send` appends to a queue owned by the channel. A stream channel writes the `u32`
  length prefix and the bytes into its queue; a message-keeping channel stores the message as
  is. Before queueing, `send` returns `Queued::Full` when `queued_bytes()` plus the message
  would pass the hub's byte limit (see Backpressure), and the hub disconnects that peer. A
  message larger than `max_message()` is an error, not a `Full`.
- `receive` on a stream channel reassembles frames and refuses a prefix above the hub's frame
  limit with `ErrorKind::InvalidData` before it allocates; the hub then closes the channel.
- Errors other than `WouldBlock` end the channel; the hub releases the peer's claims. The
  channel does not reconnect (the session layer opens a new one).
- `Transport` values are registered in a fixed table keyed by `scheme()`. `options` are the parsed `#key=value` pairs and an unknown key is an error.

Open in this draft: a write deadline next to the byte limit (NATS has both); whether a channel for a non-socket
transport (a shared-memory queue) can provide a `mio` source or needs a wakeup handle (not
tried); the exact `mio::Interest` handling (who calls `reregister`).

### First implementation and the Unix socket transport

Proposals of 2026-12-11 (my call, not decided by the owner unless stated, nothing implemented):

- **Scope of the first implementation:** the three transports that exist (Unix socket file,
  abstract Unix socket, TCP) become implementations of the trait. TLS, WebSocket, QUIC and
  shared memory are not built; the trait is only checked not to forbid them.
- **Registration:** a fixed table keyed by scheme in the code; no plug-in loading yet.
- **Frame header:** a 4-byte length and a 2-byte flags field, all flags zero for now (owner,
  2026-12-11; see the Layers section).
- **Reconnection** is not in the transport; the session layer opens a new channel and the
  handshake issues a new `peer_id`.
- **Lease ratio:** Zenoh requires a message every `lease / 4`; this design uses `lease / 3`.
  Neither is justified by a source I read; keep it a hub setting.

Unix socket transport (`unix` and `unix-abstract`):

```
UnixTransport                 scheme: unix (aliases us, uds), unix-abstract (alias uss)
  listen  -> UnixListener     mio::net::UnixListener, the socket path to remove on close (file form)
  connect -> UnixChannel      mio::net::UnixStream, read and send buffers, PeerInfo
```

- `is_streamed()` is true: the shared helper adds and removes the length prefix.
- `accept` calls the listener until `WouldBlock` and makes a `UnixChannel` for each.
- File form: if the path exists, connect to it; a live socket is `AlreadyConnected`, a stale
  file is removed, then bind (as the code does now); the file is removed when the listener
  closes. Access is controlled by the file's mode.
- Abstract form: bind only; the name disappears with the socket; there is no access control
  (any process in the network namespace may connect), so `PeerInfo` matters more here.
- `PeerInfo` for Unix sockets carries the peer's uid and pid from `SO_PEERCRED`, which the
  kernel records at connect time (the peer cannot lie about it). It is a place for a later
  authorization rule (for example "only these uids may claim"), not used now. TCP has no
  equivalent (its `getsockopt` call succeeds but returns pid 0 and uid 4294967295, which is
  not a credential, so the code does not ask) and reports the remote address only. Tried on
  2026-12-11: `libc::getsockopt(SO_PEERCRED)` on the file descriptor of a `mio` Unix stream
  works for socket files and abstract sockets, on both ends, and for another process that
  connects (the pid was that of the connecting process); `ydb` now depends on `libc` directly
  (already in the lockfile through `mio`). Implemented as `peer_credentials` and
  `Remote::credentials` in `ydb/src/ipc/transport.rs`.
- Option candidates, none decided: `mode=0660` (file form), `backlog=128`.

### Buffering

**As built (read from `ydb/src/ipc/mod.rs` and `db.rs`, not measured).** Each connection has
one read buffer and one write buffer (`Vec<u8>`), and **neither the write buffer nor the
number of connections is limited**. `send` appends the encoded message to the write buffer
and tries to write at once; what the socket does not take stays, and write interest is
registered only while something is left. A reader reads until `WouldBlock`, appends to the
read buffer and cuts complete frames; a length above `MAX_FRAME` (64 MiB) closes the
connection, but a peer that announces 64 MiB and sends slowly makes the hub hold up to that
much for as long as it likes. Consequences: a slow consumer makes its write buffer grow
without bound; draining the front of the buffer (`drain(..n)`) copies the rest each time;
`publish` and `relay` build one `Msg` but `Ipc::send` encodes it again for **every**
receiver and stores a private copy in each write buffer; one large message in front delays
small ones behind it (acks, `ping`), which can expire a lease.

**Proposed (my call, not implemented or measured).**

| What | Proposal |
|---|---|
| Send queue per channel | limited in bytes by a hub setting, proposed default **16 MiB**; over the limit `send` returns `Queued::Full` and the hub disconnects the peer |
| Slow writer | also a write deadline, proposed **10 s**: a channel with queued bytes and no progress for that long is disconnected (the NATS pair of limits) |
| Largest message | `max_frame` of the handshake (default **16 MiB**, hub limit 64 MiB, the smaller of the two values wins; 1 MiB was first written as a copy of the `hello` example and was too small for a snapshot; the number is a guess, to be set from measured tree sizes); a larger announced length is refused before any buffer is reserved |
| Read buffer | at most one frame (`max_frame`) per connection plus the 16 KiB read chunk; the number of connections is limited too (hub setting, value open) |
| Encoding | once per message: the hub encodes to an `Arc<[u8]>` and every receiver's queue holds the same `Arc`; peers that need a different byte string (different codec, or a filtered view of the change) get their own |
| Queue structure | a queue of `Arc<[u8]>` items with an offset into the first one, so removing what was written costs nothing; a stream channel puts the 6-byte header in front of each item and may write several items with one `write_vectored` call (not tried on `mio` streams) |
| Fairness | small messages (acks, `ping`) are not delayed behind a large one: open, see "Size and fairness"; the first version only limits sizes |
| Message count | not limited separately; the byte limit covers it |

The numbers are guesses to be replaced by measurements; NATS's defaults (64 MiB pending and
10 s write deadline, from third-party pages) are the only outside reference.

## Wire YAML

The default codec writes every message as one YAML document in a fixed subset. The data is
YAML already (`Node::to_yaml`, `Node::from_yaml`, the `yaml-rust2` dependency), so envelope
and payload use one syntax and need no conversion such as the old `kind`/`value`/`tag`
split. Rules (my call; checked against `yaml-rust2`, see below):

- one message is exactly one document; no `---` stream of several;
- block and flow style are both allowed. Flow style gives the empty list `[]` and the empty
  map `{}` and lets a plain JSON library produce a message (see "JSON as wire YAML");
- mapping keys are unique scalars and the message has no byte order mark: the parser accepts
  duplicate keys, so the wire check must reject them (YAML 1.2.2 §3.2.1.3 requires unique
  keys, JSON does not); a key that is a list or a map (`? [a, b]`) is rejected (my call;
  `Node` keys are strings);
- no anchors, aliases or merge keys (they allow a small input to expand without limit);
- tags only where the data model uses them (`!yang!` and the like, in payloads);
- all scalars are read as **strings** and converted by the field they are in (`proto.min` is
  an unsigned integer, `path` a path), never by YAML's implicit typing, so `no`, `0x64`
  and `1e3` mean what the field says; this is how `Node` already holds scalars;
- the size limit of the frame applies before parsing.

**Checked 2026-12-10** with `yaml-rust2` 0.13.2 in a scratch crate (outside the repository,
not kept), on the parser's event stream:

| Rule | Result |
|---|---|
| no anchors, aliases, merge keys | enforceable: anchors show as a non-zero anchor id and aliases as `Alias` events, so they can be rejected; the parser itself does not expand aliases |
| one document | enforceable: count `DocumentStart` events (0 and 2 are rejected; a leading `---` or a trailing `...` still counts one) |
| block style only | tried and **dropped as a rule** (see the decision table): it can be detected by looking at the character at the event's position (`[` or `{`), but it gave no safety or simplicity and made empty collections impossible to write |
| scalars are strings | yes: every scalar event carries its text and a style (plain, single, double quoted); `no`, `0x64`, `1e3`, `null`, `007` all arrive as plain text, and `'null'` is told apart from `null` by the style |
| unique scalar keys | enforceable on the event stream with one set of keys per mapping (checked 2026-12-11): duplicates are found in block, flow and JSON mappings, nested ones and after a nested mapping; `'a'` and `"a"`, and `1` and `"1"`, count as the same key because keys are compared as text; the same key in different mappings or list entries is accepted; `? [a, b]` and `? {a: 1}` are rejected as complex keys. 4,900 keys (9,800 nodes) took 22 ms including parsing in a debug build |
| byte order mark | enforceable: reject a text that starts with U+FEFF |
| depth, node count, size | enforceable by counting events; the size is checked before parsing; the parser stops nested flow collections at about 256 levels by itself (100000 `[` returned an error in under a millisecond, no stack overflow) |

### Byte order mark

A byte order mark (BOM) is the character U+FEFF at the start of a text. UTF-16 and UTF-32
need it to tell the byte order; UTF-8 does not, but some editors (mainly on Windows) write
it as the bytes `EF BB BF` to mark a file as UTF-8. YAML 1.2.2 §5.2 says a processor must
support UTF-8 and UTF-16, that a stream that begins with a BOM takes its encoding from it,
and that a BOM may appear at the start of any document.

State in this code base (checked 2026-12-11):

- `yaml-rust2` 0.13.2 handles a BOM only in its byte decoder (`YamlDecoder`), which builds a
  tree with its own loader (that expands aliases, so it cannot be used on the wire). The
  `&str` scanner that `ydb/src/yaml.rs` and the wire check use does not: `scanner.rs` has a
  `TODO(chenyh) BOM`, and a BOM is read as part of the first scalar.
- So `Node::from_yaml("\u{feff}a: 1\n")` returns no error and a map with the key
  `"\u{feff}a"`; `"\u{feff}{\"a\": 1}"` gives the key `"\u{feff}{\"a\""`. A file saved with a
  BOM loads with a silently wrong first key. This is a bug of the loader, independent of the
  wire.

Decisions:

- **On the wire a BOM is rejected** (owner, 2026-12-11): the wire is UTF-8 only and a peer
  that adds one has a configuration problem that should be reported, not hidden.
- **The loader accepts it (done, PR #9)**: it removes one leading U+FEFF before parsing (in
  `parse_documents`), as the specification allows. No change to `yaml-rust2` is needed
  (it would be the scanner's `TODO`; stripping in our own code is one line). A scratch test
  showed that after removing one leading BOM, block and JSON texts parse like the same
  texts without it; a second BOM stays in the data; a BOM inside a value is untouched; a
  UTF-16 text is not valid UTF-8 and fails before parsing. Not implemented (see Remaining
  work).

### JSON as wire YAML

YAML 1.2 was made to be a superset of JSON: the history in YAML 1.2.2 §1.2 says that "its
primary focus was making YAML a strict superset of JSON", and several rules exist only for
that purpose (§5.1 all non-C0 characters in quoted scalars, §6.6 no final line break needed,
§7.4.2 a value may follow a JSON-like key without a space, as in `{"a":1}`; the spec file is
`docs/standards/yaml-1.2.2.html`; the specification gives no one-line statement that every
JSON text is valid YAML, so this is read from those rules). One difference is stated in the
text: YAML mappings need unique keys (§3.2.1.3), JSON does not forbid duplicates.

`yaml-rust2` 0.13.2 was given 17 JSON texts (objects, arrays, nested and empty collections,
no spaces after colons, pretty printed, tab indentation, no final newline, top-level
scalars, `\u00e9`, a surrogate pair, `\u0000`, `\/`, raw Korean and emoji, numbers such as
`-0`, `1E+2` and `12345678901234567890`, an empty key, a 10,000-character string). All were
parsed with the same strings that a JSON parser gives, and numbers arrive as text, so large
integers are not rounded. Differences found:

- a **duplicate key** is accepted without an error (two `a` scalars in one mapping);
- a text that is not JSON, `{"a": 1,}` (trailing comma), is also accepted: the parser is
  more lenient than JSON, which does not matter for reading JSON, but a JSON peer's text is
  not validated as JSON;
- a **byte order mark** in a `&str` is not removed: `\u{feff}{"a": 1}` was read as one plain
  scalar. The wire rejects a message that starts with one.

Consequences and findings:

- **Flow style is allowed,** so an empty list is `[]`, an empty map `{}`, and a value that is
  absent is left out (the key is omitted; `~` also reads as null in `Node`). The first
  version of this subset forbade flow style so that every message had one shape; that
  bought nothing (the parser gives the same events, the limits already bound depth and size)
  and it left no way to write an empty collection.
- **The existing loader expands aliases.** `Node::from_yaml` (`parse_documents`, `ydb/src/yaml.rs`)
  copies the node at each alias: a 244-byte input with 8 levels of 4 references became
  203,886 nodes in 157 ms (debug build), and each level multiplies the size. The wire parser
  must reject aliases before building nodes, not use this loader as it is.
- Not measured: speed and size against JSON or a binary codec. Not tried: very long scalars,
  invalid input beyond the cases in this section.

### Tags and odd input (checked 2026-12-11)

Two doubts about the key check were tested on the event stream of `yaml-rust2` 0.13.2:

- **Tags do not disturb the key tracking.** A tag is an attribute of the scalar or collection
  event, not an event of its own. Tested: a tag on a flow list, a flow map, a block map and a
  scalar; a tagged key (`!t a: 1` twice is found as a duplicate: keys are compared as text,
  tags ignored, which is stricter than YAML §3.2.1.3 where the tag is part of node equality
  and fine for string keys); `!!str`; a verbatim tag `!<tag:github.com/neoul/ydb-rs/yang/uint16>`;
  and the same tag declared with a `%TAG` directive.
- **Missing keys and values keep the pairs aligned.** The parser puts an empty scalar event
  where a key or value is missing, so keys and values always alternate: `a:` (empty value),
  `: v` (empty key), `? a` alone, `? a` followed by another key, `?` with a value, `{a, b: 1}`,
  `{a, b}`, `{a, a}` (duplicate found), `~: 1` twice (found), `[a: 1, a: 2]` (two one-pair
  mappings, correctly not a duplicate) and `{? a : 1, ? a : 2}` (found). The `""` key and the
  empty key count as the same key; `~` and `""` do not, because keys are compared as text.

Findings that changed the plan:

- **The `!yang!` and `!ydb!` handles are not declared for the parser.** `a: !yang!uint16 5`
  fails with "the handle wasn't declared", because `yaml-rust2` has no way to declare a
  handle in advance (its tag table is private). The existing loader works around it with a
  textual rewrite (`rewrite_ydb_tags` in `ydb/src/yaml.rs`). On the wire a peer sends
  **verbatim tags** (`!<tag:github.com/neoul/ydb-rs/yang/uint16>`), which is what
  `Node::to_yaml` already writes and what the parser accepts without a directive. The wire
  parser must not call `rewrite_ydb_tags` or `parse_documents`.
- **That textual rewrite corrupted data in the loader (fixed in PR #9: it now rewrites only real tag tokens found by the scanner).** It replaced `!yang!` and
  `!ydb!` wherever they appear, also inside strings. `Node::from_yaml` turned the value
  `see !yang!x here` (plain or quoted), the block text `use !yang!list:name ...` and the key
  `"!yang!k"` into text with `!<tag:github.com/neoul/ydb-rs/yang/...>` in it, without an
  error. A value that merely mentions a handle is changed. This was a loader bug independent
  of the wire.

### `%TAG` directives (YAML 1.2.2 §6.8.2, §9.1, §9.2; checked 2026-12-11)

Read: §6.8, §6.8.2 with its two sub-sections, §9.1 and §9.2 in full, the start of §6.9.1.

- A `%TAG` directive stands at the **start of a document** and a `---` line must end the list
  of directives (§9.1.2, §9.1.5). Inside a document a line that starts with `%` is content.
  A second document may have directives only after the first was ended with `...` (§9.2).
- It applies to **that document only**; documents are independent (§9.1, example 6.21).
- Several `%TAG` directives are allowed; only the same handle twice in one document is an
  error (§6.8.2). A named handle such as `!yang!` must be declared before it is used (§6.8.2.1).
- Prepending `%TAG` lines and `---` to a text is therefore valid only for a text with one
  document, no directives of its own and not starting with `---`; otherwise the second `---`
  opens a new document that has no handles, or the user's `%` line becomes content. This is
  why the loader scans for real tags instead (see the table of costs in the pull request #9).
- `yaml-rust2` 0.13.2 differs from the specification in two ways (tried): it keeps only the
  **last** of several `%TAG` directives of a document, so `!yang!` and `!ydb!` cannot both be
  declared; and it accepts the same handle declared twice. It does not read a directive that
  follows a byte order mark. One directive with bare text, a directive after `...`, and a
  directive per document all work.

## Session handshake

One round trip, in wire YAML, before any other message. The peer offers, the hub chooses
(as WebSocket subprotocols and gRPC `grpc-accept-encoding` do; Kafka `ApiVersions` uses
version ranges). Everything on this page is a proposal; **open** where marked.

```yaml
# peer -> hub
type: hello
proto:
  min: 1
  max: 1
name: fan-agent          # logical name
roles:
  - provider
  - consumer
codecs:                  # in order of preference
  - yaml
lease_ms: 10000          # a message at least this often, else the peer is lost
max_frame: 16777216      # largest message this peer accepts (16 MiB)
features: []             # optional capabilities, e.g. fragment, compress
# auth:                  # reserved: the hub ignores it in the first version (local socket assumed)
```

```yaml
# hub -> peer
type: welcome
proto: 1                 # highest version in both ranges
codec: yaml              # first of the peer's codecs that the hub supports
peer_id: fan-agent.7f3a   # issued by the hub: name + random suffix; new at every connection
lease_ms: 10000          # the hub clamps the peer's value to 1000..60000 (default 10000)
heartbeat_ms: 3000
max_frame: 16777216      # the smaller of the two
features: []             # the intersection
hub:
  id: hub-a.17
  state: active          # or standby (redundancy, open)
datastores:
  - name: main
    write_permission: owner
  - name: running
    write_permission: any
    schema: device       # optional; the key is absent for a schemaless datastore
```

```yaml
# hub -> peer, then the hub closes the connection
type: error
code: unsupported_version
message: hub supports proto 2..3
supported:
  min: 2
  max: 3
```

Error codes of the session messages (implemented in `ydb/src/ipc/session.rs`): `unsupported_version`,
`no_common_codec`, `bad_hello`, `unauthorized` (reserved, nothing makes it yet), and, usable
also after the handshake, `unknown_type` (a `type` the receiver does not know) and `bad_request`
(not wire YAML, a field missing or wrong, a `ping` with other fields).

Decisions for the first version (my call, 2026-12-11): the **hub issues the `peer_id`**
(the peer sends only its `name`); a reconnecting peer gets a new `peer_id`, there is no session
resume, and it sends its claims and subscriptions again, so nothing of the old connection
stays in the hub (`duplicate_id` is no longer needed). `auth` is reserved and ignored; security
is a later step. A version mismatch gets `error` with `unsupported_version` and the hub closes.

Rules (my call): `hello` must be the first message and arrive within a few seconds, else the
hub closes; before `welcome` a small fixed frame limit applies (for example 64 KiB), after it
`max_frame`; unknown fields are ignored and a version only adds fields; after the handshake
an unknown message type is answered with an `error` and the connection stays open (the
current code drops it). The old `writable` flag has no counterpart: a consumer calls
the owner, and a peer that writes declares the `provider` role.

### Peers: names, ids and peer information (owner's direction, 2026-12-11)

- Every participant joins with a **name** (chosen by it); the **id** (`peer_id`) is issued by
  the hub. A peer can be **found by name**: the hub keeps a directory of connected peers.
- The transport supplies **peer information** about each connection and the hub keeps it with
  the peer ("my peer information, given to the hub"). **It differs by transport**: for a Unix
  socket the kernel's `SO_PEERCRED` values (pid, uid, gid), for TCP the remote address, for
  other transports whatever they know. So it is a transport-specific record, not one fixed
  struct on the wire. (The code has `Remote` with an address and optional credentials; it is
  not yet passed to the hub.)
- **Decided (owner, 2026-12-11):**
  - Names are **not unique**: peers that provide the same function use the same name. The id
    is the unique key; a lookup by name returns every match; addressing a peer by name works
    only when exactly one matches, else the error `ambiguous` (the error name is my call).
  - A lookup returns the id, name, roles, transport kind, address and the transport's peer
    information, and **every peer may see all of it** for now (local trust). Who may see
    credentials belongs to authorization, which is open.
- **Open:** how a peer addresses another by name or id (a `to` field on a request, as
  `whisper` does today); the current requests address a path, whose owner is found by its
  claim.

## Prior art

Read only from web search results and vendor documentation, not from the primary
specifications (which are not in `docs/standards/`):

| System | Used here for |
|---|---|
| DDS `OWNERSHIP`, `OWNERSHIP_STRENGTH`, liveliness | claims on one path ranked by priority (DDS: strength); losing ownership when liveliness is lost |
| Zenoh `LinkUnicast`, `EndPoint` (`locator[#config]`) | channel properties (`is_streamed`, MTU, locators) and the address form with options |
| NATS slow-consumer handling (`max_pending`, `write_deadline`) | a limit on a peer's send queue, the peer is disconnected when it is exceeded (see Backpressure) |
| the original libydb (`docs/original-libydb.md`, section 1) | confirmation of requests only, wait events with parent and child counting for `sync` to many remotes, a latency allowance on relayed time outs |
| DDS-RPC, vendor Requester/Replier | request identity and correlation; time outs on the requester (see "Comparison with DDS") |
| Zenoh key expressions, queryables, liveliness tokens | `*`/`**` patterns; request/reply; "provider gone" as a Delete |
| gNMI Subscribe (`sync_response`, `updates_only`, ON_CHANGE) | initial content, completeness marker, changes only |
| MQTT retained messages | the State/Event split: the last value stays, the rest does not |
| OVSDB `monitor` (RFC 7047) | initial content plus update notifications with conditions |
| RFC 8641 YANG-Push | the standard form of a datastore subscription, if NETCONF or gNMI is built on this |

## Decisions

| Decision | Who |
|---|---|
| Hub holds merged state; providers claim paths; consumers subscribe to paths | owner |
| Longest-prefix claim wins | owner |
| Same-path claims allowed, ranked by priority (DDS style, where it is called strength) | owner |
| Write by a non-owner is optional: `reject` or `ignore` | owner (default `reject`: my call) |
| `back2back` and `end2end` as an option on the acknowledgement | owner (`none` and the exact meaning for State writes: my call) |
| Consumers do not write; they send requests to the owner; one peer may be both roles | owner |
| Hub owns several datastores (write mode, optional schema) | owner |
| Hub redundancy is a goal | owner (design open) |
| Request/response matches 1:1: one terminal reply per `id`, guaranteed by the hub | owner (2026-12-11); the rules under "Requests, answers and acknowledgements" are my calls |
| Request identity is the pair `(from, id)`; the hub does not rewrite `id`; hub sets `from`, checks the responder, rejects duplicate pending ids | owner's choice (2026-12-11); the three checks are my call |
| Optional `mid` (message id) on every message; no message tag | owner's request; semantics my call |
| A request addresses one concrete path with one owner; others are errors | my call |
| At-most-once, no duplicate detection | my call |
| Transport is pluggable; serialization YAML first (wire subset), replaceable | owner (YAML default decided 2026-12-10) |
| Transport contract is a message channel; framing is inside stream transports | my call (proposed 2026-12-10, agreed) |
| Frame header: `u32` length and `u16` flags (all zero, unknown flags refused) | owner, 2026-12-11 (first proposed as one byte; the owner chose two) |
| First implementation limited to the three existing transports; fixed scheme table | my call, proposed 2026-12-11, owner has not decided |
| Channel reports `is_streamed`, `max_message` and peer information; address form `scheme://location[#key=value;...]` | owner approved 2026-12-11; names and syntax my call |
| Codec negotiated in `Hello`; `Hello`/`Welcome` always in wire YAML, also `Hello` is YAML | owner for YAML `Hello`; negotiation and wire subset rules: my call |
| Flow style is allowed on the wire (the first draft forbade it) | owner (2026-12-11), after the writer could not justify the rule |
| `max_frame` default 16 MiB, hub limit 64 MiB; the current code's limit is 64 MiB | my call, proposed 2026-12-11, value unmeasured |
| Handshake fields (`proto` range, `codecs`, `roles`, `lease_ms`, `max_frame`, `features`) | my call |
| Hub issues `peer_id`; no session resume; `auth` reserved | my call |
| Participants have a name, the hub issues the id, peers can be found by name; the transport's peer information (e.g. `SO_PEERCRED`) goes to the hub and differs by transport | owner, 2026-12-11; names not unique, lookup shows everything to every peer; addressing by name open |
| Lease: any message is a heartbeat, `ping` every `lease_ms/3`, hub clamps `lease_ms` to 1000..60000 (default 10000); the peer closes after `3 * heartbeat_ms` of silence | my call |
| `timeout_ms` default 5000, limit 60000, out of range is `bad_request`, 1024 pending per peer then `busy` | my call |
| Subscription pattern: `*` one segment, `**` any number, no predicates | my call |
| Equal priorities: first claim keeps ownership, later ones queue | my call |
| Layers: transport, session, message (`request`, `reply`, `notify`), operation (`op`), content. It replaces the message kinds State, Event, Request/Response | owner, 2026-12-12 |
| Write permission `owner` or `any` replaces the write modes `provider` and `session` | owner, 2026-12-12 |
| One operation `edit` changes content in all datastores | owner's question, 2026-12-12; the form is my call |
| Term names (hub, peer, provider, consumer, claim, priority, liveliness) | owner, DDS style |

## Remaining work

### Implemented (branch `ipc-session`): the first hub

`ydb/src/ipc/`: `wire.rs` (wire YAML), `session.rs`, `directory.rs`, `handshake.rs`,
`message.rs` (the three message types), `op.rs` (the operations), `hub/` (`mod.rs`: the logic
without I/O, tested with simulated connections in `tests.rs`; `read.rs`, `write.rs`,
`ownership.rs`, `delivery.rs`, `claims.rs`, `subs.rs`, `requests.rs`, `store.rs`, `path.rs`;
`server.rs`: the `mio` loop and the public `HubServer`), `peer.rs` (the public `Peer`).
Commands: `yhub` and `ypeer`. The old `Ipc` (`Ydb::connect`, `serve`, `sync`,
`whisper_*`) was removed. What the first hub does and where it
is only an approximation:

- **A `full` check delays all requests (to check later):** the hub handles one message at a
  time. The delay is not measured. See
  [schema-datastore-design.md](schema-datastore-design.md), "Remaining work".
- **Datastores:** no `candidate` and no `commit`. What a schema does not check yet
  is in [schema-datastore-design.md](schema-datastore-design.md), "Remaining work".
- **`edit`:** there is no `insert` (it needs a schema). `create` and `delete` fail with
  `invalid` and a message. The wire has no `error-tag` yet. A `replace` tells the subscribers a
  delete and then a change.
- **Cost of a new key in a mapping with qualified names:** when a mapping has at least one
  `module:name` key, a missing identifier without a module is still compared with every key.
  An index of local names would remove this cost. Do it if such a mapping is large.
- **Undo of an edit:** a sequence, a root `edit` and a path that the walk cannot follow are
  noted as a whole. Review this when a schema gives lists an order (O1).
- **Claims:** one concrete path (no wildcards), providers only (`denied` otherwise); a claim
  without an `id` gets no answer. An edit at `P` is refused (`not_owner`) if `P` has no owner,
  another peer owns it, or another peer owns data below `P` (a write cannot overwrite it);
  with `on_not_owner: ignore` it is dropped and acknowledged.
- **Subscriptions are not filtered inside a change:** a subscriber gets a change when it is
  above, on or below a node the pattern matches (`relevant`), and gets the whole change, not
  only the part that matches. The initial content is the whole subtree at the pattern's
  literal prefix (`/a/*/c` gives `/a`), also unfiltered. A subscription always ends the
  initial phase with `synced` (also with `initial: false`, then with no content before it).
- **Stale:** a lost or unclaiming provider's data is marked stale (kept in the store, a
  `stale` notification goes to concerned subscribers); a write at or above the marked path clears
  it. A write below it takes only the written part out of the mark: the other children on the
  way keep a mark ([persist-design.md](persist-design.md)). A new subscription with `initial` gets a `stale` message for
  each mark that concerns it, after the content and before `synced`. No message says that a
  mark is gone: the new `change` says it. `on_lost: remove` deletes the subtree and
  puts back what other providers own below it (subscribers see a delete, then those writes).
- **`ack: end2end`** behaves as `back2back`: the hub applies and queues in one step.
- **Calls:** as designed (`from` set by the hub, the checks, `busy` at 1024, default 5000
  ms, limit 60000 ms, `timeout`, `owner_lost`, `cancel` to the owner when the requester is
  lost or cancels). A requester that owns the path is not refused. `accepted` does not exist.
- **Lease:** any message renews it; the hub pings a peer it sent nothing to for
  `heartbeat_ms`; a peer pings every `lease / 3` **only while it is inside a `Peer` call or
  `Peer::poll`**: an application that does not call them is dropped after its lease. The peer
  side closes after `3 * heartbeat_ms` of silence.
- **Payloads** are wire YAML values without tags (so no `!yang!` list definitions); scalars
  are text; a stored `null` reads back as an empty string.
- **Frame limit:** the transport reads up to `max_frame` of the hub's settings (16 MiB by
  default) before the handshake too; the 64 KiB limit before the handshake is checked after the
  frame is read, so it does not yet bound memory.
- **Peers:** the operation `peers` lists every peer (or those with a name) with transport
  information; there is no addressing of a peer by name or id (`to`) yet.
- **Daemon:** `--daemon` forks after the sockets are bound (address errors reach the
  terminal), `setsid`, stdio to `/dev/null`, `chdir /`; no second fork, no privilege drop, no
  `systemd` notification. The hub id (`hub.<pid>`) is made before the fork, so it shows the
  parent's pid unless `--id` is given. A stale socket file is not removed at start (the bind
  fails).
- **Single thread:** the hub serves all peers in one thread; a large `Patch`-like write blocks
  the others while it is applied. Not measured.
- **Not done:** hub-to-hub, redundancy, authorization (`unauthorized` is never sent; every
  provider may claim any path), a write deadline for slow readers, `Peer` reconnect and
  re-claiming after the hub restarts, bindings for `Peer` (the C ABI and the bindings were removed), and
  moving `Ydb::connect/serve/sync/whisper` onto this protocol.

Everything else below is open.

- **Datastore settings:** the operations `commit`, `discard`, `copy`, `validate` and
  `union_replace` of an `any` datastore, and an operation that lists the datastores (like gNMI
  `Capabilities`) are not built.
- **Events in an `any` datastore:** not decided. No replay: a subscriber that comes later does
  not get an event. Decide this with `netconfd`, after RFC 5277 and RFC 8639 are read.
- **`mid` and `re`** belong to the message layer. Only `ping` has `mid`.
- **Redundancy:** choose the design (active/standby as candidate); replication of `yangdb`
  state to the standby; how peers pick a hub; how the active hub is decided.
- **Framing and codec:** the meaning of the frame flags (fragment, compressed; none defined);
  the frame size limit as a hub setting; fragmentation or priority so that large messages do
  not delay heartbeats and acks. These are inferred from the structure, not tested or
  compared with other systems.
- **Wire YAML payloads:** the subset is implemented in `ydb/src/ipc/wire.rs` (`parse`, `emit`)
  with tests, and the session messages use it. It refuses **every tag**, which is right for
  the session messages but not for payloads that carry `!yang!` types as verbatim tags: how a
  payload with tags is read (and the limit on its size) is not done. The scalar reading is
  by field, as designed; `emit` writes plain scalars where it can and double quotes otherwise.
- **Codec comparison:** speed and size of wire YAML compared with JSON and a binary codec
  (not measured); how `Node` tags map to the wire.
  (The two loader bugs found here, the byte order mark and the `!yang!` rewrite inside
  strings, are fixed on `main` by PR #9.)
- **Handshake:** session resume (the first version has none); the form of `auth` (it needs
  TLS or a local socket, because `hello` is plain text); `features` names; the time allowed
  for `hello`.
- **Pattern syntax:** predicates and functions; whether claims (not only subscriptions) can
  use wildcards (the first version: claims name one concrete path).
- **`on_lost` default and the "stale" mark.**
- **`end2end` for `edit`:** what exactly is confirmed.
- **Equal priorities:** the rule above (first claim wins) is my call; compare with DDS after reading its text.
- **Requests:** `mid` length limit and duplicate detection by `mid`;
  whether `accepted` exists;
  scatter-gather (one request to many owners, answers gathered) as its own message type;
  whether the hub should send `cancel` to the owner when the requester disconnects, and what
  an owner does with it; duplicate detection (none now); how `id` values are chosen and
  reused (unique per connection, wrap-around is not specified); how a `yangdb` command such
  as `lock` or `commit` maps to a request.
- **Events:** delivery guarantee (at most once is assumed), ordering across subscribers, and
  whether an Event may carry an ack.
- **Transport trait:** the draft above is not implemented or tested; the points it lists as open.
- **Snapshot splitting:** the initial content of a subscription is sent as several `change` notifications followed by `synced`; the rule that cuts it (for example at most N paths or about `max_frame / 4` bytes per message) is not written; a single value larger than `max_frame` is refused with `bad_request` and fragmentation of such values is open.
- **Message size:** measure real tree sizes (`ydb` and `yangdb` content, a subscription snapshot) before fixing the `max_frame` default.
- **Buffering:** the proposed limits and the shared encoding in "Buffering" are not implemented; the default values are guesses; measure the cost of encoding per receiver before and after.
- **Implemented (branch `ipc-transport`):** the `Channel`/`Listener`/`Transport` traits, `StreamChannel`, the three transports, `unix-abstract://`, `#options` rejected, a send queue limit, one encoding per `Patch`. The frame header has the 2-byte flags field (no flag defined). Not done: a write deadline, `max_message` negotiated in the handshake (the limits are 64 MiB and a 128 MiB queue, fixed in code, until the handshake exists), `SO_PEERCRED` is read into `Remote::credentials` (pid, uid, gid; Unix sockets only, `None` for TCP) but nothing uses it yet, transport options (`mode`, `backlog`), and encoding once for the other message kinds (`send` still encodes per call).
- **Transport options:** no `#key=value` option is defined yet; the first one (for example `nodelay`) decides the syntax in practice.
- **Backpressure:** NATS closes a connection whose queue exceeds a byte limit or whose write takes longer than a deadline (defaults 64 MiB and 10 s per third-party documentation, not verified); take both as hub settings. Queue limits per peer and what the hub does with a slow consumer (the
  current code has no limit).
- **Security:** authentication, authorization of claims (who may claim which path), TLS. The
  current TCP transport has none.
- **Migration:** what happens to the current `Ydb::connect`, `serve`, `sync`, `whisper_*`,
  the C ABI and the bindings; the old wire format is not kept.
- **Standards and prior art not read:** the OMG DDS specification and DDS-RPC (the comparison
  above is from vendor documentation; omg.org answered an automated download with HTTP 403,
  so the PDFs have to be supplied by hand or taken from another source; read §7.2.3
  "Request-Reply Correlation" of DDS-RPC and the OWNERSHIP and LIVELINESS parts of DDS), the
  Zenoh specification,
  the gNMI specification, RFC 7047, RFC 8641 and RFC 8639. Download and read them
  (`docs/standards/`) before the corresponding part is built.
- **Locks in the hub:** how the `Yangdb` lock sessions map to peers. A peer that is a
  protocol daemon has many NETCONF sessions.
