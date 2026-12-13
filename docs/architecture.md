# Architecture: the ydb hub between management protocols and the device

Status: target structure from the owner (2026-12-13), with RESTCONF (owner, 2026-12-13). The hub and its datastores are built.
The protocol daemons, the configuration executor and the peer libraries for other languages
are not built.

The hub has datastores. A datastore has a name, a write
permission and an optional schema (section 5). Each program connects to the hub as a **peer**.
The IPC is in [ipc-design.md](ipc-design.md). A change of content is the operation `edit`.
A `call` asks the owner of a path to do something.

## 1. The picture

```text
NETCONF client ──XML──────▶ netconfd ──┐
gNMI client ────protobuf──▶ gnmid ─────┤
RESTCONF client ─HTTPS─────▶ restconfd ┤
CLI or shell user ─────────────────────┤
                                       │
                          ┌────────────▼────────────┐
                          │          yhub           │
                          │ datastores, YANG schema │
                          └──┬───────────────────┬──┘
                             │                   │
                             │                   ▼
                             │       configuration executor
                             │       (CLI and shell peer)
                             │                   │ commands
                             │                   ▼
                             │          system interfaces
                             │                   │
                             ▼                   ▼
                          ┌─────────────────────────┐
                          │     protocol daemons    │
                          └────────────┬────────────┘
                                       ▼
                                      HAL
```

- `netconfd`, `gnmid` and `restconfd` are peers of the hub. For redundancy, each of them can
  also be a hub itself (section 6).
- Each protocol daemon defines its state and its notifications, and sends them with a peer
  (`ypeer`, or a peer library) (owner, 2026-12-13).
- A protocol daemon gets its configuration in one of two ways. It reads it from the hub as a
  peer. Or the configuration executor makes CLI or shell commands from the data of the hub,
  runs them through the system interfaces and gets the result of each one.
- A user of the CLI or the shell is a peer too, for example `ypeer`.
- Peers never talk to each other directly.

## 2. Roles

A peer states its roles in its `hello` message. "Subscriber" is not a third role. A subscriber
is a consumer that holds a subscription.

| Role | What the peer does on the hub | Examples |
|---|---|---|
| provider | claims a path, writes it as the only writer, answers calls sent to it | protocol daemons (state, notifications), the executor (results) |
| consumer | reads, subscribes, writes an `any` datastore, sends calls | `netconfd`, `gnmid`, `restconfd`, `ypeer`, daemons and the executor (configuration) |

## 3. Components

| Component | Task | Status |
|---|---|---|
| hub (`yhub`, or the library in a daemon) | datastores, schema checks, claims, subscriptions, locks, `candidate` and `commit`, call routing, saved data | built. Redundancy is not built. |
| `netconfd` | NETCONF server (RFC 6241). Keeps the sessions, maps operations to hub operations (section 5.3) | not built |
| `gnmid` | gNMI server, maps `Get`, `Set` and `Subscribe` (section 5.3) | not built |
| `restconfd` | RESTCONF server (RFC 8040) over HTTPS, maps HTTP methods to hub operations (section 5.3) | not built |
| protocol daemons | apply their configuration, write state, send and receive notifications | not built |
| peer library for C and other languages | what a daemon uses to connect | the C library `libydbx`, a C++ header, and Python, Go and Node packages are built ([ffi-design.md](ffi-design.md)). |
| configuration executor | changes of configuration become commands (from an XPath or a ydb path), runs them, records each result | not built ([executor-design.md](executor-design.md)) |
| CLI and shell | a user reads, writes and calls | `ypeer` is built |

## 4. Data flows

### 4.1 Read

A peer reads configuration and state from datastores with `get` (once) or `subscribe` (the
content, `synced`, then each change). The datastore name selects what the peer reads. The hub
marks the data of a lost provider as stale or removes it, so a reader can tell fresh data from
dead data.

### 4.2 Apply

```text
client        management daemon     yhub          daemon / executor       system
  │  edit-config  │                  │                    │                  │
  │  Set or PATCH │                  │                    │                  │
  ├──────────────▶│  edit candidate, │                    │                  │
  │               │  commit          │                    │                  │
  │               ├─────────────────▶│                    │                  │
  │               │  ok or error     │                    │                  │
  │  ok or        │◀─────────────────┤                    │                  │
  │  rpc-error    │                  │  change of running │                  │
  │◀──────────────┤                  ├───────────────────▶│  apply,          │
  │               │                  │                    │  run commands    │
  │               │                  │                    ├─────────────────▶│
  │               │                  │                    │  result          │
  │               │                  │  write operational │◀─────────────────┤
  │               │                  │◀───────────────────┤                  │
```

The management daemon is `netconfd`, `gnmid` or `restconfd`. A daemon applies its own configuration and writes its state. The executor runs a command for a
program that cannot connect, and writes the result of each command. A client can also edit
`running` directly, without `candidate`.

`running` holds the intended configuration. Only `operational` shows what the system applied
(RFC 8342 §5). A `commit` or an `edit` of `running` succeeds when the hub has the new content.
It does not wait for a daemon or the executor. O3 is about this.

Example of what the executor does, with a Cisco-style CLI (a proposal, [executor-design.md](executor-design.md)):

```text
change of running:  /interfaces/interface[name=eth0]/enabled = false

configure terminal
 interface eth0
  shutdown
 end
```

`enabled = true` gives `no shutdown`.

### 4.3 Write

1. **Configuration.** `netconfd`, `gnmid`, `restconfd` and users write `candidate` or `running` with `edit`.
   The hub checks the schema, keeps the lock and tells the subscribers
   ([candidate-design.md](candidate-design.md)).
2. **State.** A provider writes the paths that it claimed in `operational`.
3. **Action.** A `call` asks the owner of a path to do something, for example "reset port 3".
   The content of `running` stays.
4. **Notification.** A provider sends an `event`, and the hub gives it to the subscribers.

### 4.4 Lifecycle of the information

```text
                        USER / NMS  (CLI, NETCONF, gNMI, RESTCONF)
                        │          ▲                  │          ▲
                 (1) SET│   (2) ok │           (7) GET│  (8) data│
                        ▼ or error │                  ▼          │
              ┌──────────────────────────────────────────────────────┐
              │                         yhub                         │
              │   running (intended)          operational (in use)   │
              └─────────┬────────────────────────────▲──────▲────────┘
                        │ (3) change                 │      │
                        │                (6) result  │      │ (6) state,
                        ├───────────▶ cmd executor ──┘      │     notification
                        │                  │                │
                        │                  │ (4) commands   │
                        │ (3) change       ▼                │
                        └───────────▶ protocol daemon ──────┘
                                           │    ▲
                              (5) configure│    │state
                                           ▼    │
                                          HAL / HW
```

| Step | What happens |
|---|---|
| 1, 2 | A client writes `running`, directly or through `candidate` and `commit`. The answer tells if the hub has the content. |
| 3 | The hub tells each subscriber about the change. |
| 4 | For a daemon that does not read its configuration from the hub, the executor runs commands. Else the daemon gets step 3 itself. |
| 5 | The daemon configures the HAL or the hardware. |
| 6 | The daemon writes its state into `operational`. The executor writes the result of each command. |
| 7, 8 | A client reads `operational`. The hub answers from the data that it holds. It does not ask the daemon at that time. |

A client can also subscribe, and then gets each change and notification without a new `GET`.

## 5. Datastores

### 5.1 What gNMI, NETCONF and RESTCONF do

gNMI 0.10.0 ([gnmi-specification.md](standards/gnmi-specification.md)). Read: §2.2.2,
§2.2.2.1, §2.4.2, §2.6, §2.7, §3.3.1 and §3.4 to §3.4.3. Not read: §3.5 Subscribe, the
extensions document, the path-conventions document and the `union_replace` document.

- gNMI has no datastore. The word does not occur in the specification. `Get` has a `type`
  filter (`CONFIG`, `STATE`, `OPERATIONAL`) over one data tree (§3.3.1). Candidate and commit
  are not in the base protocol.
- A `Path` has `origin`, a list of `elem`, and `target`. The `origin` names the schema of the
  path. The tuple `<origin, path>` identifies a node (§2.7). The `origin` is not part of the
  element list. A CLI origin carries CLI text as the value of an `Update` (§2.7.1).
- A `Set` that uses several origins is one transaction (§2.7.4).
- `target` names the device. It is only in `prefix` and is not stored (§2.2.2.1). It
  corresponds to the identity of the hub, not to a datastore.
- A path is absolute. The root is an empty element list. A read includes everything below the
  path. A write does not recurse (§2.4.2).

NETCONF with NMDA (RFC 6241 and RFC 8342).

- The operation chooses the datastore with a parameter. The datastore is not part of the data
  path. Examples are `<source>` of `<get-config>` and `<target>` of `<edit-config>`. The named
  datastores are `<running>`, `<candidate>`, `<startup>`, `<intended>` and `<operational>`
  (RFC 8342 §5).
- The conventional configuration datastores share one schema. Data can move between them
  (§5.1).
- `<operational>` is read-only. It contains the `config true` and the `config false` nodes
  (§5.3).

RESTCONF (RFC 8040). Read: §1.2 to §1.4, §2.1, §3.4, §4, §4.5 to §4.7, §4.8.1, §6 to §6.3.

- A client sees one conceptual datastore, `{+restconf}/data`, with configuration and state
  (§3.4). The `content` query parameter selects `config`, `nonconfig` or `all` (§4.8.1).
- An edit changes the running configuration and is active when it succeeds (§1.3, §1.4). If a
  NETCONF client holds a lock, the edit fails with `409 Conflict` and `in-use` (§1.4).
- The transport is HTTP over TLS. It MUST NOT be used without TLS (§2.1).

NETCONF and gNMI keep "which tree" next to the schema path. No standard here puts the name
inside the path. RFC 8526 and RFC 8527 (NMDA for NETCONF and RESTCONF) are not read.

### 5.2 The datastore and its settings

The hub has one concept for a store of data: the datastore. A message selects it with the
field `datastore`. The path is the plain YANG path. This follows both standards: the field
plays the role of the NETCONF datastore parameter and, for gNMI, of the `origin` (section 5.1).

```yaml
type: request
op: edit
datastore: operational
edits:
  - {op: merge, path: "/interfaces/interface[name=eth0]/oper-status", payload: up}
```

A datastore has these settings. The hub reads them at start.

The settings of a datastore are in [ipc-design.md](ipc-design.md) ("Datastore settings"):
`write_permission`, `schema`, `validate`, `persist`, `content`, `config_from`, `commit_to`
and `message_defaults`. A schema is a named set of YANG modules. `intended` is not a
datastore. Use `running`.

Example:

```
yhub --schema device=ietf-interfaces.yang,ietf-ip.yang --yang-path /usr/share/yang \
     -D running:schema=device,write_permission=any,content=config,persist=/var/ydb/running \
     -D candidate:schema=device,write_permission=any,content=config,commit_to=running \
     -D operational:schema=device,config_from=running
```

### Write permission

The write permission says who can change the content. In an `owner` datastore, only the peer
that owns a path writes it: the program that makes the data. In an `any` datastore, each
permitted peer writes: the user or the client that manages the device.

| | `owner` | `any` |
|---|---|---|
| Who writes | the owner of the path, by a claim | each permitted peer |
| Conflicts | claim and priority | lock |
| Change | `edit`: all changes apply or none | `edit`: all changes apply or none |
| Check | `syntax` (the default) | `full` YANG validation (the default) |
| Writer lost | the data is marked stale or removed (`on_lost`) | nothing happens, the data stays |
| Saved to disk | by setting `persist` | by setting `persist` |
| Standby copy | no. Providers write again after a switch. | yes, when saved |

A `call` goes to a datastore and a path. In an `owner` datastore, the hub sends it to the peer
that claimed the path, with the deadline and the errors `no_owner`, `owner_lost` and `timeout`.
Operations such as
`commit` or `lock` of an `any` datastore are answered by the hub itself.

Example. `operational` is `owner`. The interface daemon claims
`/interfaces/interface[name=eth0]/state` and writes `oper-status: up`. `netconfd` cannot write
there. If the daemon stops, the value is marked stale. `running` is `any`. A NETCONF user
writes `enabled: false` with `edit-config`. If user A holds the lock, user B cannot write. If
validation fails, nothing changes. The device keeps `running` after a restart, so it is saved.

### 5.3 How the protocol operations map (proposal)

The datastore names are examples.

| Client operation | Hub operation |
|---|---|
| NETCONF `<get-config>` with source `running`, `candidate` or `startup` | `get` in that datastore. The subtree filter becomes paths. |
| NETCONF `<get>` (configuration and state, RFC 6241) | `get` in `running` and in `operational`. `netconfd` merges them. |
| NETCONF `<get-data>` with `operational` | `get` in `operational` (RFC 8526 is not read) |
| NETCONF `<edit-config>` with target `running` or `candidate` | `edit` of that datastore. A validation error becomes an `rpc-error`. |
| NETCONF `<lock>`, `<unlock>` | `lock`, `unlock`. The NETCONF session owns the lock (O5). Partial lock is not built. |
| NETCONF `<commit>`, `<discard-changes>`, `<validate>` | `commit`, `discard`, `validate` |
| NETCONF `<copy-config>` | not built (O1) |
| gNMI `Get` with type `CONFIG` (§3.3.1) | `get` in `running` |
| gNMI `Get` with type `STATE` or `OPERATIONAL` | `get` in `operational` |
| gNMI `Get` without a type | both datastores. `gnmid` merges them. |
| gNMI `Set` (delete, replace, update, one transaction, §3.4.3) | one `edit` of `running` with all the entries. gNMI has no candidate. `union_replace` is not built (O1). |
| gNMI `Set` with a CLI origin (§2.7.1) | a `call` to the configuration executor with the CLI text |
| RESTCONF `GET`, `HEAD` of data (RFC 8040 §4) | `get` in `running` and, for state, in `operational`. `content=config` reads only `running`. |
| RESTCONF `POST` of data, `PUT`, `PATCH`, `DELETE` (§4.4 to §4.7) | one `edit` of `running`: `create`, `replace`, `merge`, `delete` |
| RESTCONF `PUT` of the datastore (§4.5) | not built, as `<copy-config>` (O1) |
| RESTCONF `POST` of an operation or an action (§3.6) | a `call` |
| RESTCONF event stream (§6) | `subscribe`. `restconfd` sends Server-Sent Events. |
| gNMI `Subscribe` and NETCONF notifications | `subscribe` in the needed datastores |
| CLI command | `edit`, `get` or `call`, as above |

The gNMI `origin` and the hub `datastore` are different things. The `origin` selects a schema
view, and `gnmid` handles it. The hub sees only the datastore and the YANG path.

### 5.4 One schema for configuration and state

In the arrangement with two datastores, the state lives in `operational`, with the same
schema as `running`. One datastore for both is the other arrangement
([datastore-pair-design.md](datastore-pair-design.md)).

- RFC 8342 §5.3 defines `<operational>` as one datastore. It holds the `config true` and the
  `config false` nodes. Its schema must contain the schemas of all configuration datastores.
- With one schema, the hub can check state writes with YANG types. The management daemons do
  not merge two trees that have two schemas.
- The same path in `running` and in `operational` shows if the system applied the
  configuration.
- A node in `operational` must follow the syntax rules of the schema (hierarchy, names,
  types). The semantic rules (`when`, `must`, `mandatory`, `unique`, `min-elements`,
  `max-elements`) can be broken (RFC 8342 §5.3). The hub must refuse a write that breaks a
  syntax rule, or must not return the node.

A datastore without a schema stays for data that has no YANG model.

## 6. Redundancy

The goal is one active hub and one or more standby hubs. A peer knows a list of hub
addresses. If the active hub fails, the peer connects to another one. The hub can run as
`yhub`, or inside `netconfd`, `gnmid` or `restconfd`, because it is a library. Which of these
a device uses is open.

- An `owner` datastore is soft state. Providers connect again, claim again and write again.
- `running` is hard state. No provider can write it again, so the standby needs a copy.
- A request in flight when the hub fails ends with `connection_lost`.

The open items are in O8.

One arrangement is that `netconfd`, `gnmid` and `restconfd` each contain a hub:

```text
      NETCONF client             gNMI client            RESTCONF client
             │                        │                        │
             ▼                        ▼                        ▼
   ┌───────────────────┐    ┌───────────────────┐    ┌───────────────────┐
   │     netconfd      │    │       gnmid       │    │     restconfd     │
   │ ┌───────────────┐ │    │ ┌───────────────┐ │    │ ┌───────────────┐ │
   │ │ yhub (active) │ │    │ │ yhub(standby) │ │    │ │ yhub(standby) │ │
   │ └──┬─────▲──────┘ │    │ └──▲─────▲──────┘ │    │ └──▲─────▲──────┘ │
   └────┼─────┼────────┘    └────┼─────┼────────┘    └────┼─────┼────────┘
        │     │                  │     ┆                  │     ┆
        └─────┼──────────────────┴─────┼──────────────────┘
              │     copy (running)     ┆                        ┆
              │ connected              ┆ after failover         ┆
        ┌─────┴────────────────────────┴────────────────────────┴───┐
        │ peers: protocol daemons, executor, CLI                    │
        └─────────────────────────────┬─────────────────────────────┘
                                      ▼
                                     HAL
```

The active hub copies `running` to each standby hub. A provider writes `operational` again
after a failover. How a daemon with a standby hub sends the requests of its clients to the
active hub is not decided.

## 7. Decisions

**D2 is not decided by one answer:** configuration and state can be two datastores or one
([datastore-pair-design.md](datastore-pair-design.md)).

| # | Question | Answer |
|---|---|---|
| D1 | How to name a store | the field `datastore`, a plain YANG path. (5.2) |
| D2 | Where the state lives | an option: one datastore, or `running` and `operational` (5.4) |
| D3 | How a client changes the configuration | `netconfd`, `gnmid`, `restconfd` and users write the datastore. Daemons and the executor subscribe to it (owner, 2026-12-13). |
| D4 | Where the hub runs | `yhub`, or inside `netconfd`, `gnmid` or `restconfd` (6). Open. |

## Remaining work

Everything below is open.

- O1: datastore operations in the hub. `lock`, `unlock`, `commit`, `discard` and `validate`
  are built. `copy` and `union_replace` are not.
- O2: configuration executor. A proposal is in [executor-design.md](executor-design.md). It is
  not built. The interface to the HAL is not defined.
- O3: the result of apply. Today `commit` succeeds before a daemon or the executor applies the
  change. The owner did not decide what a client gets when a command fails: `ok` with the
  failure visible later, `rpc-error` with `running` restored, or `rpc-error` with `running`
  changed. Confirmed commit (RFC 6241 §8.4) is not read.
- O4: `operational` write path. It needs a light write path without transactions and without
  semantic checks. We did not measure the cost of frequent state writes.
- O5: lock owner. A NETCONF session owns a lock, but a peer is a daemon with many sessions.
  The request must carry a session id.
- O6: authorization. We must decide who can claim which path, who can write `running`, and
  who can send which call. The error `unauthorized` exists, but nothing sends it.
- O7: a text form for a datastore and a path (for example `running:/interfaces`).
- O8: redundancy. The way to choose the active hub, the copy of saved data to the standby,
  and automatic claim and subscribe after a reconnect (`Peer` does not do this today).
- O9: standards not read: gNMI §3.5 (Subscribe), the gNMI extensions document, RFC 8526,
  RFC 8527, RFC 6241 except the sections that the design documents name, RFC 8342 §5.3.4 and
  §7 (origin annotation).
- O10: `netconfd`, `gnmid` and `restconfd` do not exist. The language, the protocol libraries
  and the session handling are not chosen.
- O11: the older files in `docs/` are not yet in Simplified Technical English (AGENTS.md
  rule). Convert each file when someone next edits it.
- O12: sample NETCONF messages and the NETCONF error mapping are in
  [protocol-mapping.md](protocol-mapping.md). `netconfd` must still map them.
- O13: a message that lists the datastores with their settings, like gNMI `Capabilities`.
  The `welcome` message has the list today. The owner chose to decide later.
- O14: a peer library for other languages. C has `libydbx`, a C ABI on `Peer`. C++ has a
  header, and Python, Go and TypeScript (Node) have a package on it
  ([ffi-design.md](ffi-design.md)). No package is in a public registry.
- O15: RESTCONF. The entity-tag of the datastore (RFC 8040 §3.4.1.2) can use the version of
  the hub and the `if_version` of an `edit` ([ipc-design.md](ipc-design.md), "Versions").
  `restconfd` must add the encoding to the tag. A plain `PATCH` must not create its target
  (§4.6), and `merge` of the hub creates it. `restconfd` must also give the YANG library
  (§1.3). `restconfd` is a separate daemon here (proposal). Not read: §3.5 to §3.8 except
  §3.5.2 and §3.5.3, §5, §7 to §12, RFC 8072 (YANG Patch).
- O16: check if `ydb` and `ydbx` can support multithread use and calls that do not block.
  - Today both have a blocking API. Each request of `Peer` takes `&mut self` and waits for
    the reply. A `call` waits until the reply or its timeout. `Peer::fd()` and `poll` let a
    program wait for events only.
  - Today one thread uses a peer at a time (`ydbx.h`). The Go and Node packages add a thread
    to hide this. Their calls of one peer still run one at a time.
  - Check: a `Peer` that many threads share, a send of a request with the reply in `poll`,
    and the cancel of a call ([ffi-design.md](ffi-design.md)).
