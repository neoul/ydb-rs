# IPC design: a hub with owners and subscribers

Status: the first hub is built. The "Structure" section is the core of the IPC and describes
the code. Parts of later sections are design only, and "Remaining work" says which. The design
started on 2026-12-10. Items marked **open** are not decided.
Items marked **my call** were proposed by the writer, not decided by the owner.

## Goal

One channel between processes that carries state (data that stays), events (data that does
not) and commands (requests with answers). A central **hub** holds the merged state. Peers
connect to it as **owners** (they own data), **subscribers** (they read it) or both.

## Requirements

| # | Requirement |
|---|---|
| R1 | The hub holds the merged state of everything its owners publish. |
| R2 | A peer registers as the owner of a path and owns the data there. The registration has a datastore, a path, a priority and an `on_lost` option. |
| R3 | The paths of owners may overlap and nest. |
| R4 | A peer registers as a subscriber of a path. The hub selects the data below the path. |
| R5 | Request/response with an acknowledgement, as a synchronous and an asynchronous API. |
| R6 | Stateless messaging (nothing is stored) is possible. |
| R7 | The same channel carries commands, status and other information. |
| R8 | The transport can be extended; the serialization is YAML to start with and can be replaced. |
| R9 | The hub can be redundant (two or more processes). |
| R10 | The hub owns several datastores. A datastore has a name and an optional schema. |

## Concepts

| Term | Meaning |
|---|---|
| **Hub** | The central process. Holds the merged state, routes messages, enforces ownership. (Other names considered: switch, bridge, broker, bus, router. Hub is neutral: it stores and routes.) |
| **Peer** | One connection to the hub. |
| **Owner** | A peer that registers with the role `owner` at a path. |
| **Subscriber** | A peer that registers with the role `subscriber` at a path. A peer can be the two. A peer without a role can read, write and call. |
| **Datastore** | A named store of data that the hub owns. It has an optional schema. Requests address a datastore and a path. See [datastores.md](datastores.md). |
| **Registration** | What a peer does at a path: `(datastore, path, roles)` and options. The operation `register` makes it, and it has a number, `reg` ("Registrations"). |
| **Owner** | A registration with the role `owner`, and the peer that has it. The peer writes the data at the path and below it. |
| **Owner ID** | The id of the peer that owns a path. |
| **Priority** | Number that gives the order of `apply` between the owners that one change goes to. The higher value comes first. |
| **Merged state** | What the hub holds per datastore: the union of all owners' data. |
| **Subscription** | A registration with the role `subscriber`: a path (with wildcards) and options. Its peer is a **subscriber**. |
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
| `notify` | hub to peer only | `reg`, `kind` |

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
reg: 3                 # the number of the registration
kind: change
edit: delete           # merge or delete
datastore: operational
path: /sys/fan
```

### Datastore settings

The registrations of a datastore tell who can change a node, not a setting of the datastore
([write-rule-design.md](write-rule-design.md), "The rule").

| Setting | Values | Default | Rule |
|---|---|---|---|
| `schema` | a schema name | none | [schema-datastore-design.md](schema-datastore-design.md) |
| `validate` | `syntax`, `full` | `syntax` for a candidate. For the others `full`, but the state can break a constraint ([write-rule-design.md](write-rule-design.md)). | needs `schema`. A setting is for each write. |
| `persist` | a directory | none | not for a candidate ([persist-design.md](persist-design.md)) |
| `persist_content` | `all`, `config` | `all` | needs `persist`. `config` needs `schema`. |
| `restore` | `current`, `stale`, `after_load` | `current` | needs `persist`. `after_load` needs a schema ([owner-load-design.md](owner-load-design.md)) |
| `content` | `all`, `config` | `all` | `config` needs `schema` ([datastore-pair-design.md](datastore-pair-design.md)) |
| `config_from` | a datastore name | none | that datastore has `content=config` and the same schema |
| `message_defaults` | `keep`, `add` | `keep` | `add` needs `schema` ([call-event-design.md](call-event-design.md)) |
| `commit_to` | a datastore name | none | both `any` and `content=config`, same schema, one candidate for each target ([candidate-design.md](candidate-design.md)) |

A setting follows the datastore name of `yhub`, for example `-D NAME:schema=dev`. The other
options of `yhub` are `--listen` (default `unix-abstract://yhub`), `--datastore` (default
`main`), `--schema`, `--yang-path`, `--id`, `--max-frame`, `--io-threads` and `--persist-thread`
([hub-threads-design.md](hub-threads-design.md)), `--daemon`, `--pid-file`,
`--log-file`, `--verbose`, `--refresh-min`
([pull-read-design.md](pull-read-design.md)), `--txn-timeout` ("A change that the owners
apply"), `--restore-wait` ([owner-load-design.md](owner-load-design.md)) and the lease and heartbeat options. `yhub --help` shows all of them.

### Operations

A peer changes content with `edit`, `commit` and `discard`. The hub also changes content when
a lock or the registration of an owner ends.

| Group | `op` | What it does |
|---|---|---|
| read | `get`, `list_peers` | read content. The hub also sends `get` to an owner, to ask for its data ([owner-load-design.md](owner-load-design.md), "The request"). |
| write | `edit` | change the stored content |
| candidate | `commit`, `discard`, `validate` | apply or drop the candidate, or check a datastore |
| lock | `lock`, `unlock` | keep the other peers from changing a datastore (RFC 6241 §7.5, §7.6) |
| registration | `register`, `unregister` | tell what the peer does at a path: it owns the path, it watches the content, or both ("Registrations"). No content changes, but `unregister` of an owner follows `on_lost`. |
| change | `check`, `apply` | the hub asks the owners of a path to examine a change or to apply it, before the datastore has it ("A change that the owners apply"). Only the hub sends them. |
| library | `get_library`, `get_module` | give the YANG modules of the schemas of the hub, and their texts ([yang-library-design.md](yang-library-design.md)) |
| delivery | `event`, `call`, `cancel` | `event` tells the subscribers that something happened, and the hub does not store it. `call` asks the owner to do something and returns its result, as a YANG `rpc` or `action` does (RFC 7950 §7.14, §7.15). With a schema, the hub checks both ([call-event-design.md](call-event-design.md)). |

| `op` | Parameters | `id` | Answer from | Datastore |
|---|---|---|---|---|
| `get` | `datastore`, `path`, `timeout_ms`, `content` | needed | hub | both |
| `get` of the hub | `datastore`, `reg`, `paths`, `timeout_ms`, `initial` | needed | the owner, to the hub | both |
| `list_peers` | `name` | needed | hub | no datastore |
| `get_library` | none | needed | hub | no datastore |
| `get_module` | `name`, `revision` | needed | hub | no datastore |
| `edit` | `datastore`, `edits`, `ack`, `on_not_owner`, `if_version`, `before`, `timeout_ms` | optional | hub | both |
| `register` | `reg`, `datastore`, `path` or `paths`, `roles`, `handles`, `priority`, `on_lost`, `refresh_ms`, `group`, `initial`, `tags`, `schema`, `loads`, `content` | needed | hub | both. "Registrations" has the fields that are for one permission only. |
| `unregister` | `reg` | optional | hub | both |
| `event` | `datastore`, `path`, `payload` | optional | hub | both |
| `call` | `datastore`, `path`, `payload`, `timeout_ms`, `reg` | needed | owner of the path | both |
| `cancel` | `target` (the `id` of the call) | not used | none | both |
| `lock`, `unlock` | `datastore` | needed | hub | both |
| `check`, `apply` | `datastore`, `reg`, `timeout_ms`, `changes`, `back` | needed | owner of the path, to the hub | both |
| `commit` | `datastore`, `timeout_ms` | needed | hub | a candidate |
| `discard` | `datastore` | needed | hub | a candidate |
| `validate` | `datastore` | needed | hub | both, with a schema |

An `op` that the hub does not know gets the error code `unknown_op`.

#### `edit`

```yaml
type: request
id: 12                  # optional
op: edit
datastore: operational
edits:                  # all of them apply, or none
  - {edit: merge,  path: /system, payload: {hostname: r1}}
  - {edit: delete, path: /system/motd}
```

| `edit` of an entry | `payload` | Meaning | Error |
|---|---|---|---|
| `merge` | needed | merge the value at the path | |
| `replace` | needed | delete what is there, then write the value | |
| `create` | needed | as `merge`, but there must be nothing at the path | `exists` |
| `delete` | none | delete the node, which must exist | `missing` |
| `remove` | none | delete the node if it exists | |
| `none` | none | change nothing. The node must exist ([edit-tree-design.md](edit-tree-design.md)) | `missing` |

An entry at a node that only its owner writes needs that owner as the sender
([write-rule-design.md](write-rule-design.md), "The rule"). If one entry is refused, nothing
changes. `on_not_owner: ignore` then drops the whole `edit` without an error.
An entry changes only the data of its owner. The data that another peer owns below the path
stays ([write-ownership-design.md](write-ownership-design.md)).
The operations are those of `Yangdb::apply` ([yangdb-apply-design.md](yangdb-apply-design.md)).

#### `before`

With `before: true`, the hub judges each entry against the datastore before the `edit`, as
RFC 6241 §7.2 does for `<edit-config>`. The default is `false`: each entry sees the result of
the entries before it.

| `edit` of an entry | With `before: true` |
|---|---|
| `create` | the error is `exists` if the node was there before the `edit` |
| `delete` | the error is `missing` if the node was not there before the `edit`. If the node is there now, the hub deletes it. |
| `none` | the error is `missing` if the node was not there before the `edit` |
| `merge` | below an earlier `replace` entry of the same `edit`: the hub first writes back the data that was at the path before the `edit`, then it merges the payload. The data of another owner below the path stays as it is now. |
| `replace`, `remove` | no change |

For example, `/sys/l[k=1]` exists. The entries are `replace /sys` with `{}` and `delete
/sys/l[k=1]`. Without `before`, the `replace` deletes the entry, and the `delete` gives
`missing`. With `before`, the `delete` finds the entry in the datastore before the `edit`, and
the `edit` succeeds. The reason is in [edit-tree-design.md](edit-tree-design.md).

A peer without a connection does not write an `edit` with `before`. The conditions are in
[reconnect-design.md](reconnect-design.md).

#### All or none

An `edit` of one entry changes the tree once or not at all. The hub notes what each entry can
change if the edit has more than one entry or a `replace`. It does the same if the datastore
has `validate=full` or `persist`. If `validate=full` and the schema has `choice` or `when`, the
hub copies the whole tree. After a failure it puts the notes back, the latest first
(`ipc/hub/undo.rs`). A note holds a
place (the keys from the root) and what was there.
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
| `change` | `datastore`, `path`, `edit`, `payload`, `more` | the content changed, also the initial content. With `more: true`, the payload is a part ("Content in parts"). | yes, a new subscriber gets the current content |
| `event` | `datastore`, `path`, `payload` | the owner sent an event | no, only subscribers that exist now get it |
| `stale` | `datastore`, `path` | the data belongs to an owner that is gone | the mark stays until a write |
| `synced` | none | the initial content is complete. A subscription with `initial: false` gets none. | no |
| `schema` | `digest`, `nodes`, `more` | the subset of the schema for the pattern, or a part of it, for a `register` with `schema` ([peer-schema-design.md](peer-schema-design.md)). It comes before the content of now. | no |
| `owner` | `datastore`, `path`, `state` | the state of an owner registration at its path: `first` (the peer owns the data) or `waiting` (another peer of its group is active) ([write-rule-design.md](write-rule-design.md), "Groups") | no |

Each notification has `reg`, the number of its registration. The order for one
subscription: `reply`, `schema` (if the registration asks for it), `change`,
`stale`, `synced`, then live notifications. A large content comes as more than one `change`
("Content in parts").

### Content in parts

The payload of a `change` can be too large for one message. The hub then sends it as some
`change` messages, one after the other. This is so for the content of now of a subscription
and for a live change. `ydb/src/ipc/hub/split.rs` has the code.

- A message of a part is 1 MiB at the most, or `max_frame` of the connection if that is
  smaller. The value 1 MiB is not measured. A smaller content is one message, as before.
- Each part has the datastore and the path of the whole `change`. Its payload has the form of
  the whole payload and some of its content. So each part has the tags of the lists above its
  content. A peer does not ask for the parts.
- Each part but the last has the field `more: true`. The change is complete with the first
  `change` of the subscription without it. This is so for the content of now too: its last
  part has no `more`, and `synced` comes after it. A `change` that is one message has no
  `more`.
- A peer merges the parts in their order. After the last part it has the data of the whole
  payload. The local data of `Peer` does this as for each other `change`.
- The hub makes all parts in one step, and no other message of the subscription comes
  between them. The parts are the content of one moment.
- Where the hub splits:

  | Value | Split |
  |---|---|
  | mapping | between its members |
  | list with keys (`!ydb!list`, `!ydb!user-list`) | between its entries. A large entry is split between its members, and each part has the key leaves. |
  | leaf-list | between its values |
  | sequence without a tag | between its items, because a merge adds the items at the end |
  | scalar, one item of a sequence without a tag, an entry without its key leaves | not split |

- A program gets one event for each part, with `more` (`Incoming::Change`). A program that
  acts on a change waits for the event without `more`. The table shows the name in each
  package.

  | Package | `more` of a change event |
  |---|---|
  | Rust | `Incoming::Change { more, .. }` |
  | C | `ydbx_event.more` |
  | C++ | `Event::more` |
  | Python | `Event.more` |
  | Go | `Event.More` |
  | Node | `event.more` |
  | `ypeer watch` | the line `change PATH (more)` |

- The local data of a peer has each part when the event of the part comes. So `read` can
  give a part of a large change while its `more` is true.
- If a value that is not split is larger than `max_frame`, the hub closes the connection, as
  before.
- A subscription without tags (`tags: false`) gets a list as a sequence without a tag. Its
  entries are not split.

### Control messages: `ping`

`ping` is a session message, not one of the three message types above: it carries no data, is not
stored, not routed and gets no reply (my call, 2026-12-11). It exists to keep the lease (see
"Liveliness"); any other message does the same job, so a peer sends `ping` only when it has
nothing else to send.

```yaml
type: ping
mid: 12        # optional
```

- Peer to hub: every `lease_ms / 3` when idle. Hub to peer: every `heartbeat_ms` when idle.
- The receiver only notes the time; it does not answer. (A round-trip probe would need a
  `pong`; not planned.)
- It has no `id`, so the one-reply rule does not apply; it has no payload; a `ping` with other
  fields is `bad_request`.

## Registrations

A peer tells the hub what it does at a path with `register`. The reasons are in
[register-design.md](register-design.md).

```yaml
type: request
id: 7
op: register
reg: 7                 # chosen by the peer, unique on its connection
datastore: main
path: /interfaces
roles: [owner, subscriber]
handles: [call]
priority: 10
```

| Field | Values | For | Meaning |
|---|---|---|---|
| `reg` | a number | all | the number of the registration. Each notification of it has this number, and `unregister` takes it. |
| `path`, `paths` | a path, or a list of paths | all | `path` is the short form of `paths` with one path. A request has one of the two. A subscriber gets the content and the changes of each path. For an owner, see below. |
| `roles` | `subscriber`, `owner`, or the two | all | what the peer does at the path |
| `handles` | a list of `call`, `check` | `owner` | the requests that the owner answers if it names them. Each owner answers `get` and `apply` ([owner-load-design.md](owner-load-design.md)). |
| `priority` | a number, default 0 | `owner` | the order of `apply`: the higher value is first, and for an owner that only removes nodes the lower value is first ([write-rule-design.md](write-rule-design.md)). It does not choose the owner. |
| `on_lost` | a list with `stale` (default), `remove` or `keep` | `owner` | what the hub does with the data when the owner is lost |
| `refresh_ms` | 1 or more | `owner` | the hub asks the owner for fresh data at a `get` of a peer, at most once in this time ("Reading once: `get`") |
| `group` | a name that is not empty | `owner` | the peers with the same `group` are copies of one program ([write-rule-design.md](write-rule-design.md)) |
| `initial` | `true` (default), `false` | `subscriber` | send the content of now first |
| `tags` | `true`, `false` | `subscriber` | [local-data-design.md](local-data-design.md) |
| `loads`, `content` | `true`, `false`. `all`, `config` | `subscriber` | [storage-peer-design.md](storage-peer-design.md) |
| `schema` | a digest | `subscriber` | [peer-schema-design.md](peer-schema-design.md) |

- Each peer can register as an owner. With `owner`, a path names its node and all below it.
- An owner can have more than one path, and `*` and `[key=*]` in a path, with each handle and
  each field of an owner, with a schema or without one. Such a registration can have the
  role `subscriber` too. `**`, two paths that can match the same node, and a path that the schema
  does not have are `bad_value`. The owner owns the nodes that its paths match: it writes
  their state, `on_lost` is for each of them, and a `get` at them asks it for fresh data.
  For a change it gets only the nodes that its paths match and that change ("A change that
  the owners apply").
- The owner with the most exact path owns a node. A fixed step comes before a pattern step:
  `/ports/port[name=p1]` comes before `/ports/port[name=*]`. Then the longer path comes
  first.
- A `call` goes to one owner. Only an owner with `call` in `handles` takes part. An owner
  without `call` hides no other owner: with an owner of `/a/b` without `call`, a call at
  `/a/b/x` goes to the owner of `/a` that has `call`. If no owner at or above the path has
  `call`, the answer is `no_owner`.
- Of the owners that take part, the one with the most exact path gets the call. A fixed step
  comes before a pattern step: `/ports/port[name=p1]` comes before `/ports/port[name=*]`.
  Then the longer path comes first: `/ports/port[name=*]` comes before `/ports`. Then the
  higher `priority`.
- An owner registration that waits takes no part in a `call`.
- Each owner of a state node writes it. Each peer writes a configuration node, and its owner
  answers `check` and `apply` ([write-rule-design.md](write-rule-design.md), "The rule").
- Without `owner`, the path can be a pattern.
- A registration with the two roles owns the path and gets the changes at it.
- A `get` asks only an owner with `refresh_ms` for fresh data.
- In a `call` to an owner, the hub writes `reg`: the registration of that owner.
  The hub does not use a `reg` that a requester writes.
- `unregister` with `reg` ends the registration. For an owner, the hub follows `on_lost`.
- A peer can have more than one registration. It can own a path only once.

A `register` without a role, or with a field of the wrong type, is `bad_request`. The hub
answers `bad_value` to a `register` in these cases:

- The peer has a registration with this `reg`.
- The peer owns the path with another registration.
- `owner` with `**` in a path, with two paths that can match one node, or with a path that
  the schema does not have.
- A path of a subscriber that is not a pattern, or that the schema does not have.
- `handles`, `priority`, `on_lost` or `refresh_ms` without `owner`.
- `refresh_ms: 0`.
- `refuse` in `on_lost`. It is not built ([register-design.md](register-design.md)).

One path can have the owner registrations of more than one group. With `call` in `handles`,
it has those of one group only: the hub answers `denied` to an owner registration with `call`
at a path that a peer of another group has with `call`. A peer without `group` is a group of
its own. A longer or more exact path is a different path
([write-rule-design.md](write-rule-design.md)).

## A change that the owners apply

In a datastore with a schema, the owners of a path examine and
apply a change before the datastore has it. The reasons are in
[transaction-design.md](transaction-design.md) and in
[change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack. One `edit` with all its entries, or one `commit` of a candidate, is one change.

```yaml
%TAG !ydb! tag:github.com/neoul/ydb-rs/
---
type: request
id: 31
op: apply               # or check
from: yhub
datastore: running
reg: 1                  # the registration of the owner
timeout_ms: 4000
changes:                # the differences at the paths of the registration
  - op: modified
    path: "/if:interfaces/interface[name=eth0]/mtu"
    old: 1500
    new: 9000
  - op: created
    path: "/if:interfaces/interface[name=eth0]/enabled"
    new: true
  - op: deleted
    path: "/if:interfaces/interface[name=eth1]"
    old: {name: eth1, mtu: 1500}
```

An owner with the paths `/if:interfaces/interface[name=*]/mtu` and
`/if:interfaces/interface[name=*]/ospf` gets this for a change of two interfaces:

```yaml
changes:
  - op: modified
    path: "/if:interfaces/interface[name=eth0]/mtu"
    old: 1500
    new: 9000
  - op: created
    path: "/if:interfaces/interface[name=eth1]/ospf"
    new: !ydb!presence {area: 0}
```

| Field | Meaning |
|---|---|
| `changes` | the list of differences. A request has one entry at least. |
| `back` | `true` in an `apply` that takes a change back. Not in other requests. |

| Field of an entry of `changes` | Meaning |
|---|---|
| `op` | `created`, `modified` or `deleted` |
| `path` | the full path of the entry, without a pattern, in the form of a notice |
| `old` | the value before the change. Not in a `created` entry. |
| `new` | the value after the change. Not in a `deleted` entry. |

- The hub makes the list from the content of the datastore before and after the change. It
  has the entries at each node that a path of the registration matches, and below it.
- An entry is a leaf, an entry of a leaf-list, an entry of a list, or a container with presence.
  A list entry or a container with presence that is created or deleted is one entry with its
  whole value. A leaf that changes in a list entry that stays is one `modified` entry.
- A list or a leaf-list with `ordered-by user` that changes is one `modified` entry with the
  whole value.
- Without a schema, a mapping is a node (owner, 2026-12-24). A mapping that comes or goes
  is one entry at its path with its whole value, with or without members. A mapping that
  stays gives the entries of its members. So `deleted /a/b` removes the mapping `b`, and
  `deleted /a/b/c` leaves `b` there, also without members.
- Order: the `deleted` entries first. For one node of the registration, a lower entry that is
  deleted comes before an upper one, and each other entry comes with an upper entry before a
  lower one. The entries of one level come in the order of their names, not in the order of
  the schema.
- A path has one entry. Two paths of one registration that match the same node give its
  entries once.
- `*` matches each member of a container and each entry of a list. It does not match the values
  of a leaf-list: the leaf-list is the node.

- `check` asks the owner to examine the change. `apply` asks it to apply the change. An owner
  with `check` and `apply` gets the same entries in each of the two requests.
- To take a change back, the hub sends `apply` with a new `id`, with `back: true` and with the
  list the other way: `created` for `deleted`, and `old` for `new`. There is no other request.
  An owner needs no memory of a change.
- The values are those that the datastore has. A leaf with the value of its default is there
  only if the datastore holds it.
- A container without presence that has no members is no entry, and so is a list or a
  leaf-list without entries.
- A member of a value has the name of its module (`module:name`) if the node above it is of
  another module. The name of the module is a mark as a tag is: `Peer` removes it from the
  values that the program gets. So the values of a program have the names that a `get` gives.
- The hub puts the tags into the values ("YAML tags"): the tags of a list and of a leaf-list,
  and `!ydb!presence` on a container with presence. Without a schema, the hub puts the tags
  of the lists that it knows. In an `edit` the tag `!ydb!presence` is `bad_request`.
- A request with a bad list is `bad_request`: an `op` that is not known, or an `op` that
  does not agree with `old` and `new`.

Who takes part: each owner registration that has one node at least that has a difference. A registration with paths and a registration with
one path at the same node each take part. So do an owner above and an owner below: the hub
cuts no part out of the list of an owner ([write-rule-design.md](write-rule-design.md)). The
peer that sends the change takes no part. If no owner takes part, the `edit` works as it does
without owners, with the same messages.

The order of one change:

1. The hub does its own checks, and makes the new content. The datastore does not change.
2. The owners with `check` get `check` at the same time. If one answers with an error, the
   change fails. No owner got an `apply`, so the hub takes nothing back.
3. The owners get `apply` in steps. An owner that writes a node has its
   `priority` as its key. An owner that only removes nodes has the opposite of its `priority`
   as its key ([write-rule-design.md](write-rule-design.md)). The owners with the highest key
   get `apply` first, at the same time. When all of them answered `ok`, the next lower key
   follows.
4. When each owner answered `ok`, the datastore gets the change, the subscribers get the
   notices, and the client gets `ok`.
5. After an error, the hub sends `cancel` for each request without a reply. Each owner that got
   an `apply` and did not refuse it gets the `apply` the other way: the owners of the last
   step first, then those of the step before when these answered. The client gets the error
   after the replies to these. The datastore stays as it was.

| Case | Result for the client |
|---|---|
| an owner answers with an error | the code, the message and the other fields of that error |
| no answer in the time | `timeout` |
| the connection of an owner ends before its reply, or before it got its `apply` | `owner_lost` |
| the connection of an owner ends after its `ok` | none. The change goes on. After an error of another owner, this owner gets no `apply` the other way. |
| a `check` or an `apply` is larger than the largest message of an owner | `bad_value`. No owner gets a request. |
| the hub cannot save the change after the last `apply` | the error of the hub. Each owner gets the `apply` the other way. With `--persist-thread` the write comes later: the client gets `storage_failed`, and the owners get nothing more. |
| another `edit`, `commit`, `discard` or `lock` of the datastore, or of its candidate, during the change | that request gets `in_use` |

- The time is `timeout_ms` of the `edit` or of the `commit` (1 to 60000, else `bad_value`).
  Without it, the time is `txn_timeout_ms` of the hub (default 4000, `yhub --txn-timeout MS`).
  It is for `check` and all `apply` requests together. The requests that take a change back have
  the same time once more.
- The hub does not stop while it waits. A `get` reads the content before the change.
- The change does not stop when the connection of the client ends. No reply goes out.
- A reply that comes after the end of the change is dropped.

`Peer` gives a program `Incoming::Check` and `Incoming::Apply` with an `IncomingChange`:
`changes`, the list of differences as a list of `Delta` with values as YAML without tags, and
`back`. `Peer::trees` gives the data of the paths of the registration before and after the
change, as two trees from the root. `Peer` makes them from the data that the registration
keeps ([transaction-design.md](transaction-design.md), "One tree for an owner").
`Registration::more_paths` gives the paths after the first one. The program answers with
`Peer::respond` or `Peer::respond_error`.

`ypeer own PATH... [--check COMMAND] [--apply COMMAND]` runs a command for each request. The
input of the command is a YAML list with `op`, `path`, `old` and `new` for each difference,
without tags. With `--get COMMAND`, the owner answers a `get` of the hub with the output of
that command ([owner-load-design.md](owner-load-design.md)).

## Ownership

- The owner of a node is decided by the owner registrations that cover it. **Longest prefix
  wins**: if P1 owns `/a` and P2 owns `/a/b`, then `/a/b/**` belongs to P2 and the rest of `/a`
  to P1.
  (Decided.) With a pattern in a path, the most exact path wins ("Registrations").
- The peers of one group can register as owner of the **same path**. The peer of the group
  that came first is active and owns the path. The others wait, and the next one by arrival
  takes over when the active peer is lost. The priority does not choose the owner, and a peer
  that comes back waits ([write-rule-design.md](write-rule-design.md), "Groups"). A peer of
  another group at the same path is an owner too.
- A write by a peer that does not own the node: the writer chooses with an option
  `reject` (the write fails with an error) or `ignore` (it is dropped, as DDS does).
  Default `reject`, because a silent drop hides mistakes. (Decided that it is optional; the
  default is my call.)
- A peer that is not the owner of a state node does not change it. It asks the owner with
  `call`. (Decided.)

### Liveliness

Liveliness answers "is this owner still there?". The hub learns it in two ways:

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
heartbeat; a peer with nothing to send sends a `ping`). All subscribers therefore see
the same owner at the same time. (My call, after the comparison with DDS below: in DDS each
reader decides with the writer's `lease_duration`, the specification was ambiguous about it
(OMG issue DDS15-332), and readers can disagree for a moment.)

When a peer is lost, each of its owner registrations is **released**: the next peer of its
group takes over, and if there is none the path has no owner. What happens to the data the
lost owner wrote is the option `on_lost` of the registration: `remove` (delete it, subscribers see
deletes), `stale` (keep it and mark it as stale) or `keep` (keep it, as today). Default
`stale`. (The default is my call.) A subscriber learns of a mark in three ways: the message `stale` when
the owner is lost, the message `stale` after the initial content of a new subscription (before
`synced`), and the field `stale` in the reply to `get`.
Zenoh does the equivalent with liveliness tokens that turn into a Delete when dropped.

## Subscriptions

- A peer registers with the role `subscriber` at `(datastore, path pattern)`. The hub
  filters: only changes under
  the pattern are sent. (Decided.)
- With the registration a subscriber may ask for the current content first, followed by a marker that
  says the content is complete, then changes; or changes only. (Modeled on gNMI's
  `sync_response` and `updates_only`; gNMI was read from vendor documentation only.)
- Pattern syntax (my call, 2026-12-11): an absolute path whose segments may be `*` (exactly one
  segment) or `**` (zero or more segments), as in Zenoh key expressions; `/**` is everything.
  A predicate names one entry ("Paths"). No filter on a value and no XPath function: a subscriber
  who needs a filter registers with `**` and filters itself. A pattern that is not an absolute
  path is answered with `bad_value`. The hub matches by comparing segments only.
  A run of `**` segments is one `**`. A pattern has 64 levels at the most, because a message
  nests 64 levels at the most. A longer pattern is answered with `bad_value`.

## Paths

A path of the hub is `/` and the levels of the data tree. A list entry is `eth[name=e0]` or
`eth/e0`. A `/` in `[...]` does not end a level.

- The hub compares owners, subscriptions and stale marks by the node that a path names, not by
  its text. `[name=e0]`, `[name='e0']` and `e0` are one entry. A name without its module is the
  name with it (RFC 7951 §4). The order of the keys has no meaning.
- A predicate is a level of its own. So `*` matches a list entry in each spelling.
- A `\` before a character makes it a part of the name: `a\/b` is the member `a/b`, and `\*` is
  the member `*`. The hub writes the paths of such members in this way.
- In a key, a control character has the form `\u007f` in double quotes.
- A name is not empty, has no control character and has no space at its end. The name of a
  key of a list has only letters, digits, `_`, `-`, `:` and `.`, and does not start with `.`.
  The hub refuses another name in a path and in the data of an `edit` or of an owner. The
  error is `bad_value`, or `invalid` for data of a datastore with a schema. So a path can name
  each node of a datastore. The value of a key can have each character.
- `[name=*]` is `*`. It is allowed only in a subscription.
- A schemaless datastore accepts each path, and sends it in the spelling of the writer.
- A datastore with a schema refuses, with `bad_value`, a `get` or `register` of a
  path that the modules do not have. It sends each path in one form:
  [path-expressions.md](path-expressions.md), section 6.
- In a pattern, the levels before the first `**` are checked with their place in the
  schema, and a module name must be that of the node. After `**` the place is not known.
  There a level `m:name` is refused if a node has the name but not the module, or if `m` is
  a module without such a node. A text as `eth0:1` passes, because it can be the key of a
  list entry.
- The hub compares a pattern with the data by the names without the modules. So two nodes
  with one name from two modules at one place are not told apart.

## Reading once: `get`

(Owner's direction, 2026-12-12.) The operation `get` reads the content at one path without a
subscription. The hub answers from its datastore, and any peer may read. If an owner at, above
or below the path has `refresh_ms`, the hub first asks it for fresh data
([pull-read-design.md](pull-read-design.md)).

- The path has no wildcard (`bad_value`). An unknown datastore is `bad_value`.
- `timeout_ms` (default 5000, 1 to 60000, else `bad_value`) is the longest time that the hub
  waits for the owners.
- `unrefreshed` in the `reply` lists the paths whose owner did not give fresh data: it refused,
  it did not answer in time, or it was lost. The content at these paths is from before.
- `refresh_ms` of a `register` (1 or more, else `bad_value`) makes the hub ask the owner at a
  `get`. It is the shortest time between two requests. The hub uses at least its own setting
  `refresh_min_ms` (100, `yhub --refresh-min`).
- The hub sends a `get` to the owner with `reg`, `paths` and the time that is left. The owner
  answers with its data ([owner-load-design.md](owner-load-design.md), "The request"). A peer
  that sends a `get` with `reg`, `paths` or `initial` to the hub gets `bad_request`. The hub
  sends `cancel` when the time is over.
- The hub runs on one thread, so the answer is the content of one moment.
- The `reply` has no `payload` if there is nothing at the path (`status` is still `ok`).
- `stale` in the `reply` lists the stale marks at, below or above the path. A mark means the
  data at and below it belongs to an owner that is gone, or was loaded with
  `restore=stale`.
- With `metadata: true`, the `reply` also has the time of the last change and the owners of the
  nodes, in `modified` and `owners` ([node-metadata-design.md](node-metadata-design.md)).
- An answer that is larger than `max_frame` is `bad_value`. Read a smaller part.

## Versions

The hub keeps a version of each datastore. It is for an edit that must not overwrite a change
that the peer did not see, such as `If-Match` of RESTCONF (RFC 8040 §3.4.1).

- The `reply` of `get` has `version`. A peer compares it only for equality.
- An `edit` can have `if_version`. If the datastore has another version, the hub refuses the
  edit with `version_mismatch`, and nothing changes. The hub handles one message at a time, so
  no change comes between the check and the edit.
- The version changes when the configuration changes: an `edit`, a `commit`, a `discard`, or
  the removal of the data of a lost owner. A change of state alone does not change it (§3.4.1).
  A datastore without a schema has configuration only.
- A `merge` of the value that is there can change the version too.
- The version is in memory. It starts with a random part for each run of the hub, so no
  version of an earlier run matches.

## Requests, answers and acknowledgements

Rule: **every `request` that carries an `id` gets exactly one `reply`, and a `request` without
an `id` gets none.** A `request` that the
hub cannot decode is the exception: it gets the session message `error`. The hub guarantees it: the reply comes from the real destination or, when
that cannot answer, from the hub as an error. (Proposed 2026-12-11 after finding that the first
draft left several cases without a reply or with more than one. The rule is the owner's request,
the details are my calls unless marked.)

| `op` with an `id` | Who makes the `reply` | Notes |
|---|---|---|
| `call` | the owner, or the hub with an error | |
| `get`, `list_peers`, `get_library`, `get_module` | the hub | with the content |
| `edit`, `event`, `unregister` | the hub | `ok` after the hub applied it |
| `register` | the hub | the `reply` comes first, then the notifications with `reg: <reg>` |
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
     `bad_value`.
- The owner must treat the pair as the key: two requests with the same `id` from different
  `from` are different requests.

```yaml
# subscriber A -> hub          # hub -> owner P              # owner P -> hub        # hub -> subscriber A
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

A `status: error` reply has a `code`, a `layer`, an `error_tag` and a `message`. The list of
codes and the other fields are in [errors.md](errors.md).

### Message id

Only `ping` has `mid` now. The rest of this section is not built. An optional field `mid` on every message, separate from the request `id` (owner's request,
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
- If the **requester disconnects**, the hub removes its entries and sends the owner a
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
with `bad_value` (a value that is not a number gets `bad_request`) and the request is not forwarded: the hub does not clip the value, because
the requester would not know it was shortened. There is no "wait forever". Each peer may have
at most **1024** pending requests; the next one gets `busy` (a new error code, next to
`timeout`, `no_owner` and the others, see "Error codes"). `timeout` itself is made later by the hub, when a valid
request got no answer in time.

### The API

`Peer::call` blocks until the reply for its `id` arrives or its `timeout_ms` passes. The local
time-out is a little longer, so that the `timeout` of the hub arrives first. It fails with the
error codes above, and with `connection_lost` when the connection to the hub closes.

`Peer::fd` is for a program with its own event loop. When the fd is readable, the program calls
`poll` with `Duration::ZERO`. The fd is the `epoll` fd of the peer. It holds the socket and a
`timerfd`, so it is readable in three cases:

- a message arrived,
- a message waits in the peer, because another function read it,
- a `ping` is due, at one third of the lease after the last message of the peer.

After the connection is lost it stays readable, and `poll` gives the error. The other
functions of `Peer` still block. `timerfd` is Linux only.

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

- The hub owns any number of datastores. A datastore has a name and an
  optional schema. A schema is a named set of YANG modules. Several datastores can use one
  schema.
- The settings are in "Datastore settings".
- Requests carry the datastore name in the field `datastore`. The path is the plain path of
  the data. Decision D1 of [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack.

### Redundancy

The hub can run as two or more processes. The design is a proposal and is not built:
[redundancy-design.md](redundancy-design.md).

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
- **Scheme names** (owner approved 2026-12-11): the canonical names say what they are: `unix` (a Unix socket file),
  `unix-abstract` (a Linux abstract Unix socket, no file) and `tcp`. The names `us` and `uds`
  are aliases of `unix`. `uss` is an alias of `unix-abstract`. A transport reports its canonical
  name in `scheme()`.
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
- **Frame header** (stream transports, decided 2026-12-11 by the owner): 6 bytes, a `u32`
  big-endian length and a `u16` big-endian **flags** field. No flag is defined yet: a sender
  writes 0 and a receiver refuses a frame with any bit set (`InvalidData`), so an unknown
  flag is never ignored silently. Candidate uses: "fragment" (with a "last fragment" bit) and
  "compressed". Per-connection properties (codec, version, size limit) are negotiated in the
  handshake, not marked on every frame. The length is checked against the limit as soon as
  its 4 bytes have arrived. (An alternative was to use the unused top bits of the `u32`
  length; the owner chose a separate 2-byte field. This changes the wire format: peers of
  the earlier format with a 4-byte header cannot talk to this one.)
- **Size and fairness:** the hub sets the frame limit with `--max-frame`, and a peer with
  `PeerOptions::max_frame` (`ypeer --max-frame`). The default of both is 16 MiB, and the most
  is 32 MiB. A connection uses the smaller value, so both sides must raise it.
  `max_frame` of the handshake is the size limit of a message in both directions. It also
  bounds the number of nodes. The nesting limit is 64.
  A large `change` goes in parts ("Content in parts"). A large reply is one message, and it
  delays heartbeats and acks behind it, which can expire a liveliness lease. **Open:** give
  small messages priority on the connection, or leave it to a multiplexing transport (QUIC,
  HTTP/2).

### Transports

The traits `Channel`, `Listener` and `Transport` are in `ydb/src/ipc/transport.rs`. The three
transports are a Unix socket file, a Linux abstract Unix socket and TCP.

- The hub registers each listener and channel in one `mio::Poll`. No async runtime. With
  `io_threads`, each thread for the sockets has its own `mio::Poll`
  ([hub-threads-design.md](hub-threads-design.md)).
- A stream channel puts a 6-byte header before each message (see "Frame header").
- Each channel has a send queue of shared byte strings. The hub limits the queue to 8 times
  `max_frame`. If the queue is full, the hub closes the connection. The limit of a peer
  library is 128 MiB.
- After an error other than `WouldBlock` the channel ends, and the hub releases the registrations
  of the peer. A channel does not connect again.
- File form of a Unix socket: a live socket at the path is an error, a stale file is removed,
  and the file is removed when the listener closes. The mode of the file controls the access.
- Abstract form: there is no access control.
- For a Unix socket the channel reads the uid, gid and pid of the other side with
  `SO_PEERCRED`. The operation `list_peers` shows these values. TCP gives the remote address only.

## Wire YAML

The default codec writes every message as one YAML document in a fixed subset. The data is
YAML already (`Node::to_yaml`, `Node::from_yaml`, the `yaml-rust2` dependency), so envelope
and payload use one syntax. Rules (my call; checked against `yaml-rust2`, see below):

- one message is exactly one document; no `---` stream of several;
- block and flow style are both allowed. Flow style gives the empty list `[]` and the empty
  map `{}` and lets a plain JSON library produce a message (see "JSON as wire YAML");
- mapping keys are unique scalars and the message has no byte order mark: the parser accepts
  duplicate keys, so the wire check must reject them (YAML 1.2.2 §3.2.1.3 requires unique
  keys, JSON does not); a key that is a list or a map (`? [a, b]`) is rejected (my call;
  `Node` keys are strings);
- no anchors, aliases or merge keys (they allow a small input to expand without limit);
- no tags, with three exceptions. The tags are those of a list and of a leaf-list
  (`!ydb!list:name`, `!ydb!leaf-list`) and that of a container with presence
  (`!ydb!presence`). Such a message starts with one `%TAG` directive:
  - the payload of a `change` that the hub sends has the tag of each list, of each leaf-list
    and of each container with presence, if the subscription did not send `tags: false`.
    Only a peer reads these tags ([local-data-design.md](local-data-design.md));
  - the payload of an `edit` can have the tags of a list and of a leaf-list (owner,
    2026-12-15). In a datastore without a
    schema, a sequence with the tag of a list becomes a list: its entries merge by their
    keys. Without the tag it is a plain sequence, and a merge adds entries to it. The
    reply of an owner to a `get` of the hub can have these tags too ([owner-load-design.md](owner-load-design.md)).
    A subscription with `tags: false` gets the payload without them;
  - `old` and `new` of a `check` and of an `apply` have the three tags ("A change that the
    owners apply"). Only the hub sends the tag `!ydb!presence`, and only a peer reads it;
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

On the wire a BOM is rejected (owner, 2026-12-11). The loader removes one leading U+FEFF
before it parses.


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
  and fine for string keys); `!!str`; a verbatim tag `!<tag:github.com/neoul/ydb-rs/uint16>`;
  and the same tag declared with a `%TAG` directive.
- **Missing keys and values keep the pairs aligned.** The parser puts an empty scalar event
  where a key or value is missing, so keys and values always alternate: `a:` (empty value),
  `: v` (empty key), `? a` alone, `? a` followed by another key, `?` with a value, `{a, b: 1}`,
  `{a, b}`, `{a, a}` (duplicate found), `~: 1` twice (found), `[a: 1, a: 2]` (two one-pair
  mappings, correctly not a duplicate) and `{? a : 1, ? a : 2}` (found). The `""` key and the
  empty key count as the same key; `~` and `""` do not, because keys are compared as text.

Findings that changed the plan:

- **The wire reader of the hub refuses all tags but the list tags of an `edit`.**
  `yaml-rust2` has no way to declare the `!ydb!` handle in advance. A message with list tags
  declares it with `%TAG`. `Peer` adds the directive to the YAML of an edit.

### `%TAG` directives (YAML 1.2.2 §6.8.2, §9.1, §9.2; checked 2026-12-11)

Read: §6.8, §6.8.2 with its two sub-sections, §9.1 and §9.2 in full, the start of §6.9.1.

- A `%TAG` directive stands at the **start of a document** and a `---` line must end the list
  of directives (§9.1.2, §9.1.5). Inside a document a line that starts with `%` is content.
  A second document may have directives only after the first was ended with `...` (§9.2).
- It applies to **that document only**; documents are independent (§9.1, example 6.21).
- Several `%TAG` directives are allowed; only the same handle twice in one document is an
  error (§6.8.2). A named handle such as `!ydb!` must be declared before it is used (§6.8.2.1).
- Prepending `%TAG` lines and `---` to a text is therefore valid only for a text with one
  document, no directives of its own and not starting with `---`; otherwise the second `---`
  opens a new document that has no handles, or the user's `%` line becomes content. This is
  why the loader scans for real tags instead (see the table of costs in the pull request #9).
- The loader of `Ydb` always reads the handle `!ydb!` as the handle of ydb. It does not read
  a `%TAG !ydb!` directive of the text, so a text cannot give the handle another prefix.
  YAML §6.8.2 lets a text do that. A verbatim tag (`!<...>`) is read as it is written.
- `yaml-rust2` 0.13.2 differs from the specification in two ways (tried): it keeps only the
  **last** of several `%TAG` directives of a document, so two handles cannot both be
  declared (ydb has one handle, `!ydb!`); and it accepts the same handle declared twice. It does not read a directive that
  follows a byte order mark. One directive with bare text, a directive after `...`, and a
  directive per document all work.

## Session handshake

One round trip, in wire YAML, before any other message. The peer offers, the hub chooses
(as WebSocket subprotocols and gRPC `grpc-accept-encoding` do; Kafka `ApiVersions` uses
version ranges). **open** where marked.

```yaml
# peer -> hub
type: hello
proto:
  min: 1
  max: 1
name: fan-agent          # logical name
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
    content: all
    message_defaults: keep
  - name: running
    schema: device       # optional; the key is absent for a schemaless datastore
    content: config      # `all` or `config`
    message_defaults: keep # `keep` or `add`
  - name: candidate
    schema: device
    content: config
    message_defaults: keep
    commit_to: running   # optional: this datastore is a candidate
  - name: operational
    schema: device
    content: all
    message_defaults: keep
    config_from: running # optional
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

Error codes of the session messages ([errors.md](errors.md), implemented in
`ydb/src/ipc/session.rs`): `unsupported_version`,
`no_common_codec`, `bad_hello`, `unauthorized` (reserved, nothing makes it yet), and, usable
also after the handshake, `unknown_type` (a `type` the receiver does not know) and `bad_request`
(not wire YAML, a field missing or wrong, a `ping` with other fields).

Decisions for the first version (my call, 2026-12-11): the **hub issues the `peer_id`**
(the peer sends only its `name`); a reconnecting peer gets a new `peer_id`, there is no session
resume, and it sends its registrations again, so nothing of the old connection
stays in the hub. `auth` is reserved and ignored; security
is a later step. A version mismatch gets `error` with `unsupported_version` and the hub closes.

Rules (my call): `hello` must be the first message and arrive within 5 seconds, else the
hub closes; before `welcome` a small fixed frame limit applies (for example 64 KiB), after it
`max_frame`; unknown fields are ignored and a version only adds fields; after the handshake
an unknown message type is answered with an `error` and the connection stays open. A `hello` names no role:
the registrations of a peer say what it does.

### Peers: names, ids and peer information (owner's direction, 2026-12-11)

- Every participant joins with a **name** (chosen by it); the **id** (`peer_id`) is issued by
  the hub. A peer can be **found by name**: the hub keeps a directory of connected peers.
- The transport supplies **peer information** about each connection and the hub keeps it with
  the peer ("my peer information, given to the hub"). **It differs by transport**: for a Unix
  socket the kernel's `SO_PEERCRED` values (pid, uid, gid), for TCP the remote address, for
  other transports whatever they know. So it is a transport-specific record, not one fixed
  struct on the wire.
- **Decided (owner, 2026-12-11):**
  - Names are **not unique**: peers that provide the same function use the same name. The id
    is the unique key; a lookup by name returns every match; addressing a peer by name works
    only when exactly one matches, else the error `ambiguous` (the error name is my call).
  - A lookup returns the id, name, transport kind, address and the transport's peer
    information, and **every peer may see all of it** for now (local trust). Who may see
    credentials belongs to authorization, which is open.
  - A lookup also returns the registrations of each peer, in the order of their numbers. They
    say what the peer does. Each one has `reg`, `datastore`, `paths` and `roles`. A
    registration with the role `owner` also has `priority`, and `handles` if it has one.

    ```yaml
    peers:
      - id: fan-agent.7f3a
        name: fan-agent
        transport: unix
        info: {pid: "4211", uid: "1000"}
        registrations:
          - {reg: 1, datastore: operational, paths: [/fans], roles: [owner], handles: [call], priority: 0}
          - {reg: 2, datastore: running, paths: ["/fans/fan[name=*]/speed"], roles: [owner], priority: 0}
          - {reg: 3, datastore: running, paths: ["/system/**"], roles: [subscriber]}
    ```
- **Open:** how a peer addresses another by name or id (a `to` field on a request). The current
  requests address a path, whose owner is found by its registration.

## Prior art

Read only from web search results and vendor documentation, not from the primary
specifications (which are not in `docs/standards/`):

| System | Used here for |
|---|---|
| DDS `OWNERSHIP`, liveliness | one owner of a path at a time; losing ownership when liveliness is lost |
| Zenoh `LinkUnicast`, `EndPoint` (`locator[#config]`) | channel properties (`is_streamed`, MTU, locators) and the address form with options |
| NATS slow-consumer handling (`max_pending`, `write_deadline`) | a limit on a peer's send queue, the peer is disconnected when it is exceeded (see Backpressure) |
| the original libydb (`docs/original-libydb.md`, section 1) | confirmation of requests only, wait events with parent and child counting for `sync` to many remotes, a latency allowance on relayed time outs |
| DDS-RPC, vendor Requester/Replier | request identity and correlation; time outs on the requester (see "Comparison with DDS") |
| Zenoh key expressions, queryables, liveliness tokens | `*`/`**` patterns; request/reply; "owner gone" as a Delete |
| gNMI Subscribe (`sync_response`, `updates_only`, ON_CHANGE) | initial content, completeness marker, changes only |
| MQTT retained messages | the State/Event split: the last value stays, the rest does not |
| OVSDB `monitor` (RFC 7047) | initial content plus update notifications with conditions |
| RFC 8641 YANG-Push | the standard form of a datastore subscription, if NETCONF or gNMI is built on this |

## Decisions

| Decision | Who |
|---|---|
| Hub holds merged state; owners write paths; subscribers watch paths | owner |
| The owner with the longest prefix wins | owner |
| Owners of the same path allowed for the peers of one group. The first peer is active. | owner (2026-12-23) |
| Owners of more than one group at the same path. Each owner whose path has a node gets its change. | owner (2026-12-24) |
| Write by a non-owner is optional: `reject` or `ignore` | owner (default `reject`: my call) |
| `back2back` and `end2end` as an option on the acknowledgement | owner (`none` and the exact meaning for State writes: my call) |
| Subscribers do not write; they send requests to the owner; one peer may be both roles | owner |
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
| `max_frame` default 16 MiB, at most 32 MiB | owner, 2026-12-13. The values are not measured. |
| Handshake fields (`proto` range, `codecs`, `lease_ms`, `max_frame`, `features`) | my call |
| Hub issues `peer_id`; no session resume; `auth` reserved | my call |
| Participants have a name, the hub issues the id, peers can be found by name; the transport's peer information (e.g. `SO_PEERCRED`) goes to the hub and differs by transport | owner, 2026-12-11; names not unique, lookup shows everything to every peer; addressing by name open |
| Lease: any message is a heartbeat, `ping` every `lease_ms/3`, hub clamps `lease_ms` to 1000..60000 (default 10000); the peer closes after `3 * heartbeat_ms` of silence | my call |
| `timeout_ms` default 5000, limit 60000, out of range is `bad_request`, 1024 pending per peer then `busy` | my call |
| Subscription pattern: `*` one segment, `**` any number, no filter | my call |
| Equal priorities: the first owner keeps ownership, later ones queue | my call |
| Layers: transport, session, message (`request`, `reply`, `notify`), operation (`op`), content. No message kinds State, Event, Request/Response | owner, 2026-12-12 |
| Write permission `owner` or `any` | owner, 2026-12-12 |
| One operation `edit` changes content in all datastores | owner's question, 2026-12-12; the form is my call |
| Term names (hub, peer, owner, subscriber, priority, liveliness) | owner, DDS style |
| `register` with the roles `subscriber` and `owner` replaces `claim` and `subscribe` ([register-design.md](register-design.md)) | owner, 2026-12-22 |

## Remaining work

### The limits of the first hub

- **No fd for a hub in a daemon:** `HubServer` has `run` and `run_once`, and no fd. A daemon
  with its own event loop and a hub inside it cannot watch the hub.
- **TODO, one version for each datastore:** a change of any node changes the version. So a
  conditional `edit` can fail because of a change that has no relation to it. A version for
  each node can solve this (RFC 8040 §3.5.2 recommends an entity-tag for each resource).
- **The version of the other operations:** the reply of an `edit` has no version, and `commit`
  has no `if_version`. The `ypeer` command does not show or use the version.
- **A `full` check delays all requests (to check later):** the hub handles one message at a
  time. The delay is not measured. See
  [schema-datastore-design.md](schema-datastore-design.md), "Remaining work".
- **Datastores:** what a schema does not check yet
  is in [schema-datastore-design.md](schema-datastore-design.md), "Remaining work".
- **`edit`:** there is no `insert` (it needs a schema). `create` and `delete` fail with
  `exists` and `missing` ([errors.md](errors.md)). A `replace` tells the subscribers a
  delete and then a change.
- **Cost of a new key in a mapping with qualified names:** when a mapping has at least one
  `module:name` key, a missing identifier without a module is still compared with every key.
  An index of local names would remove this cost. Do it if such a mapping is large.
- **Undo of an edit:** a sequence, a root `edit` and a path that the walk cannot follow are
  noted as a whole. Review this when a schema gives lists an order (O1 of [datastores.md](datastores.md)).
- **Owners:** one concrete path (no wildcards). An edit at `P` is refused (`not_owner`) if `P` has no owner or
  another peer owns it. With `on_not_owner: ignore` it is dropped and acknowledged. Data
  that another peer owns below `P` stays, and an edit that changes it is refused
  ([write-ownership-design.md](write-ownership-design.md)). An event at `P` is refused
  also if another peer owns a path below `P`.
- **Subscriptions are not filtered inside a change:** a subscriber gets a change when it is
  above, on or below a node the pattern matches (`relevant`), and gets the whole change, not
  only the part that matches. The initial content is the whole subtree at the pattern's
  literal prefix (`/a/*/c` gives `/a`), also unfiltered. A subscription with the
  initial content ends that phase with `synced`. With `initial: false` there is no `synced`.
- **Stale:** the data of an owner that is lost or that unregisters is marked stale (kept in the store, a
  `stale` notification goes to concerned subscribers); a write at or above the marked path clears
  it. A write below it takes only the written part out of the mark: the other children on the
  way keep a mark ([persist-design.md](persist-design.md)). A new subscription with `initial` gets a `stale` message for
  each mark that concerns it, after the content and before `synced`. No message says that a
  mark is gone: the new `change` says it. `on_lost: remove` deletes the subtree and
  puts back what other owners own below it (subscribers see a delete, then those writes).
- **`ack: end2end`** behaves as `back2back`: the hub applies and queues in one step.
- **Calls:** as designed (`from` set by the hub, the checks, `busy` at 1024, default 5000
  ms, limit 60000 ms, `timeout`, `owner_lost`, `cancel` to the owner when the requester is
  lost or cancels). A requester that owns the path is not refused. `accepted` does not exist.
- **Lease:** any message renews it; the hub pings a peer it sent nothing to for
  `heartbeat_ms`; a peer pings every `lease / 3` **only while it is inside a `Peer` call or
  `Peer::poll`**: an application that does not call them is dropped after its lease. The peer
  side closes after `3 * heartbeat_ms` of silence.
- **Payloads** of a request are wire YAML values without tags (so no `!ydb!` list
  definitions). Only a `change` of the hub has list tags. Scalars are text; a stored `null` reads back as an empty string.
- **Frame limit:** the transport reads up to `max_frame` of the hub's settings (16 MiB by
  default) before the handshake too; the 64 KiB limit before the handshake is checked after the
  frame is read, so it does not yet bound memory.
- **Peers:** the operation `list_peers` lists every peer (or those with a name) with transport
  information and its registrations. A peer cannot subscribe to the list. There is no addressing of a peer by name or id (`to`) yet.
- **Daemon:** `--daemon` forks after the sockets are bound (address errors reach the
  terminal), `setsid`, stdio to `/dev/null`, `chdir /`; no second fork, no privilege drop, no
  `systemd` notification. The hub id (`hub.<pid>`) is made before the fork, so it shows the
  parent's pid unless `--id` is given. A stale socket file is not removed at start (the bind
  fails).
- **Single thread:** the hub serves all peers in one thread; a large `Patch`-like write blocks
  the others while it is applied. [hub-threads-design.md](hub-threads-design.md) has the
  measurements and the options in work.
- **Not done:** hub-to-hub, redundancy, authorization (`unauthorized` is never sent; every
  owner may own any path), a write deadline for slow readers, the call that does not block (R5).
- **Paths that are one node and compare as two:** a leaf-list value `[.=v]` and its position,
  an entry of a list with several keys and its internal key, and two texts of one typed value
  (`07` and `7`).
- **Paths in errors:** `error_path` holds the path as the peer sent it.
- **Large messages:** a message larger than `max_frame` of the connection is not sent. A large
  call or answer gets `bad_value`: the reply of `get`, an `edit`, a `call` and an `event` are
  not split. A `change` goes in parts ("Content in parts"). If one value of it is larger than
  `max_frame`, the hub closes the connection before it sends a part of that change. The memory that a message of many small nodes
  needs is not measured.
- **Content in parts:** the hub puts all parts into the send queue in one step. So a content
  larger than the send queue (8 times `max_frame` of the hub) closes the connection. The hub
  does not wait for the peer to read. The subset of a schema comes in parts in its own way
  ([peer-schema-design.md](peer-schema-design.md)). The size of a part (1 MiB) is not
  measured. If the connection ends between two parts, a local subscription has a part of the
  new content until the peer registers again. The peer does not write that part back to
  the hub at a restore ([reconnect-design.md](reconnect-design.md)). The hub makes the whole payload before it
  splits it, so its memory use is not smaller. A local subscription with a wildcard before
  its end cuts off the rest of its data after each part. The time for this is not measured.
- **Cost of the parts (to consider):** the hub writes a large `change` about three times as
  YAML. It writes the whole message one time, to see if it fits. Then `split::fit` writes
  each part one time to measure it, and `change_messages` writes it again as the message
  that goes. The check of the size of each part before the hub sends one only compares the
  lengths of the messages that exist. The second text of each part can go: `fit` can keep
  the message that it measured. The cost is not measured.

Everything else below is open.

- **Datastore settings:** the operations `copy` and `union_replace` of a datastore, and an operation that lists the datastores (like gNMI
  `Capabilities`) are not built.
- **Events:** no replay: a subscriber that comes later does
  not get an event. Decide this with `netconfd`, after RFC 5277 and RFC 8639 are read.
- **`mid` and `re`** belong to the message layer. Only `ping` has `mid`.
- **Redundancy:** not built. The open decisions are in "Remaining work" of
  [redundancy-design.md](redundancy-design.md).
- **Framing and codec:** the meaning of the frame flags (fragment, compressed; none defined);
  the frame size limit as a hub setting; priority so that large replies do not delay
  heartbeats and acks. These are inferred from the structure, not tested or
  compared with other systems.
- **Framing of NETCONF** (owner, 2026-12-18, deferred): later, consider the chunked framing of
  NETCONF for the stream transports, in place of the 6-byte frame header. The rules are in
  section 4.2 of [RFC 6242](https://github.com/neoul/ydb-netconf/blob/main/docs/standards/rfc6242.txt).
  ydb-netconf builds this framing in `ync-proto`. Not decided: one framing code for the two
  repositories, the place of the flags of the frame header, and the change of the wire format.
  Do this after `ync-proto` has its framing.
- **Wire YAML payloads:** the subset is implemented in `ydb/src/ipc/wire.rs` (`parse`, `emit`)
  with tests, and the session messages use it. The hub refuses **every tag** that it
  reads. A payload of a request with `!ydb!` types is not done. The scalar reading is
  by field, as designed; `emit` writes plain scalars where it can and double quotes otherwise.
- **Codec comparison:** speed and size of wire YAML compared with JSON and a binary codec
  (not measured); how `Node` tags map to the wire.
- **Handshake:** session resume (the first version has none); the form of `auth` (it needs
  TLS or a local socket, because `hello` is plain text); `features` names.
- **Pattern syntax:** predicates and functions; whether owners (not only subscriptions) can
  use wildcards (the first version: an owner names one concrete path).
- **`end2end` for `edit`:** what exactly is confirmed.
- **Equal priorities:** the rule above (the first owner wins) is my call; compare with DDS after reading its text.
- **Requests:** `mid` length limit and duplicate detection by `mid`;
  whether `accepted` exists;
  scatter-gather (one request to many owners, answers gathered) as its own message type.
  A `get` already asks many owners for fresh data, but it gathers no payload
  ([pull-read-design.md](pull-read-design.md));
  what an owner does with `cancel`; duplicate detection (none now); how `id` values are chosen
  and reused (unique per connection, wrap-around is not specified).
- **Events:** delivery guarantee (at most once is assumed), ordering across subscribers, and
  whether an Event may carry an ack.
- **Message size:** measure real tree sizes (`ydb` and `yangdb` content, a subscription snapshot) before fixing the `max_frame` default.
- **Transport:** a write deadline, a limit on the number of connections and transport
  options (`#key=value`) are not built.
- **Security:** authentication, authorization of owners (who may own which path), TLS. The
  current TCP transport has none.
- **Standards and prior art not read:** the OMG DDS specification and DDS-RPC (the comparison
  above is from vendor documentation; omg.org answered an automated download with HTTP 403,
  so the PDFs have to be supplied by hand or taken from another source; read §7.2.3
  "Request-Reply Correlation" of DDS-RPC and the OWNERSHIP and LIVELINESS parts of DDS), the
  Zenoh specification,
  the gNMI specification, RFC 7047, RFC 8641 and RFC 8639. Download and read them
  (`docs/standards/`) before the corresponding part is built.
- **Locks:** the holder is a peer, not a NETCONF session (O3 of
  [datastores.md](datastores.md)).
