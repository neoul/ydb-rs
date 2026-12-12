# Architecture: the ydb hub between management protocols and the device

Status: proposal for discussion (2026-12-11, revised the same day).

This document shows the whole system before we build the `any` datastores and the
protocol daemons. The hub, `Peer`, `yhub` and `ypeer` exist already (branch `ipc-session`,
PR #14, details in [ipc-design.md](ipc-design.md)). Only datastores with the write permission
`owner` and without a schema exist. `any` datastores, schemas, `netconfd`, `gnmid`
and the command provider are design only.

The word "instance" is not used. The hub has datastores. A datastore has a name, a write permission
and an optional schema (section 5).

The IPC has layers: transport, session, message, operation and content
([ipc-design.md](ipc-design.md), "Structure"). A change of content is the operation `edit`.
A `call` asks the owner of a path to do something.

## 1. The picture

```mermaid
flowchart TB
  subgraph clients["Management clients"]
    nc["NETCONF client"]
    gc["gNMI client"]
    cli["CLI user"]
  end

  subgraph protod["Protocol daemons (peers)"]
    netconfd["netconfd<br/>reads, subscribes,<br/>sends calls"]
    gnmid["gnmid<br/>reads, subscribes,<br/>sends calls"]
    clid["command provider<br/>owns /cmd/**<br/>answers calls"]
  end

  subgraph hubs["ydb hub (active and standby)"]
    direction TB
    hubA["hub ACTIVE<br/>claims, subscriptions,<br/>requests, leases"]
    hubS["hub STANDBY<br/>follows the active hub"]
    subgraph inst["datastores"]
      cfgd["running, candidate, startup<br/>schema device, any<br/>validated, locked, saved"]
      opd["operational<br/>schema device, owner<br/>written by providers, not saved"]
      cmdd["cmd<br/>no schema, owner<br/>command paths"]
    end
    hubA --- inst
    hubA -. replicate saved data .-> hubS
  end

  subgraph apps["Peers on the device"]
    prov["feature daemons<br/>consumer of running<br/>provider of operational"]
    mon["monitors<br/>subscribers"]
    hal["HAL daemon<br/>provider with a direct<br/>hardware interface"]
  end

  hw[("hardware and kernel")]

  nc -->|NETCONF| netconfd
  gc -->|gNMI| gnmid
  cli --> clid

  netconfd <-->|ydb channel| hubA
  gnmid <-->|ydb channel| hubA
  clid <-->|ydb channel| hubA
  prov <-->|ydb channel| hubA
  mon <-->|ydb channel| hubA
  hal <-->|ydb channel| hubA

  netconfd -. "get, subscribe" .-> cfgd
  netconfd -. "get, subscribe" .-> opd
  gnmid -. "get, subscribe" .-> cfgd
  gnmid -. "get, subscribe" .-> opd
  prov -. "subscribe running" .-> cfgd
  prov -->|"write operational (claimed paths)"| opd

  netconfd == "set: call" ==> clid
  gnmid == "set: call" ==> clid
  clid == "write running" ==> cfgd
  clid == "call" ==> hal
  hal --> hw
  prov --> hw
```

How to read the picture:

- Every peer on the device talks to the hub over the ydb channel. The protocol of the channel
  is in [ipc-design.md](ipc-design.md). Peers never talk to each other directly.
- A dotted line is a read. A peer reads with `get` (once) or `subscribe` (the current
  content, then each change).
- A bold line is a write. A `set` is a `call` to the command provider. It is not a data
  write by the protocol daemon (section 4.3).
- The hub is a pair: one active and one standby. The owner's sentence "netconfd and gnmid act
  as ydb hub, active and standby" is read in this way: the hub is the redundant pair, and
  `netconfd` and `gnmid` are its peers. If the daemons must host the hub themselves, section 6
  changes.

## 2. Roles

A peer states its roles in its `hello` message. "Subscriber" is not a third role. A subscriber
is a consumer that holds a subscription.

| Role | What the peer does on the hub | Examples |
|---|---|---|
| provider | claims a path, writes it as the only writer, answers calls sent to it | feature daemons, HAL daemon, command provider |
| consumer | reads, subscribes, sends calls | `netconfd`, `gnmid`, monitors, `ypeer` |
| subscriber | a consumer with a subscription (`*`, `**`, initial content, `synced`, stale marks) | `gnmid` Subscribe, a feature daemon that applies configuration, a monitor |

Many peers have both roles. A feature daemon consumes `running` (its configuration). It
also provides its state in `operational`.

## 3. Components

| Component | Task | Status |
|---|---|---|
| hub | merged state per datastore, claims and ownership, subscriptions, call routing with deadlines, leases, peer directory | built for `owner` datastores without a schema |
| `owner` datastore | provider-written tree, for example `operational` and `cmd` | built (no schema yet) |
| `any` datastore | tree written by permitted peers, with validation, locks and commit, for example `running`, `candidate`, `startup` (section 5.3) | `Yangdb` exists as a library ([yang-datastore-design.md](yang-datastore-design.md)), not in the hub |
| `netconfd` | NETCONF server (RFC 6241), keeps the NETCONF sessions, maps operations to hub operations (section 5.3) | design only |
| `gnmid` | gNMI server, maps `Get`, `Set` and `Subscribe` (section 5.3) | design only |
| command provider | provider of the command paths, runs `set` and CLI commands, writes `running` or drives the HAL | design only |
| feature daemons | apply `running` to the system, write the applied configuration and the state into `operational` | design only |
| HAL daemon | provider with a direct interface to the hardware, answers calls | design only |

## 4. Data flows

### 4.1 Read

A peer reads configuration and state from datastores. The datastore name selects what the peer
reads: `running`, `candidate`, `startup` or `operational`. They share one schema.

- Once: the operation `get` for a path (`Peer::get`). The answer also lists the stale paths.
- Stream: `subscribe` with a pattern. The hub sends the content, then `synced`, then each
  change. A lost provider's data is marked with a `stale` notification, also for
  a new subscriber.
- Providers own the data in `operational`. A feature daemon claims
  `/interfaces/interface[name=eth0]/state` (an example path) and is the only writer below it.
  If the daemon stops, the hub marks its data stale (default) or removes it. A reader can then
  tell fresh data from dead data.

### 4.2 Apply

```mermaid
sequenceDiagram
  participant C as management client
  participant P as netconfd or gnmid
  participant K as command provider
  participant H as hub
  participant F as feature daemon
  participant W as hardware
  C->>P: edit-config or Set
  P->>H: call "set" (sent to the owner of the command path)
  H->>K: call (from = P, id)
  K->>H: write running (validated, one transaction)
  H-->>K: reply ok, or error invalid
  H-->>F: change of running (subscription)
  F->>W: apply (HAL, kernel)
  F->>H: write operational (applied configuration, state)
  K-->>H: reply ok
  H-->>P: reply
  P-->>C: ok, or rpc-error
```

`running` holds the intended configuration. Only `operational` shows what the system applied.
RFC 8342 §5 describes the same split: `<intended>` is what the system tries to apply, and
`<operational>` holds the applied configuration and the system state. In the first version,
`commit` does not wait for the feature daemons (open item O3).

### 4.3 Write

A write has three routes.

1. Command route. This is the default for `set`. The protocol daemon sends a `call` to a
   command path. The command provider validates, writes `running`, and calls other providers.
   It answers once. The `call` has a deadline and the errors `no_owner`, `owner_lost` and
   `timeout`. NETCONF, gNMI and the CLI use the same command set, so the result does not
   depend on the protocol.
2. Direct data write. A provider writes the paths it owns. This is how state enters
   `operational`. A direct write to `running` is possible only for a peer that is allowed to
   claim it (authorization is open, O6).
3. Direct hardware interface. A HAL daemon answers calls or owns a path, and it talks to
   the hardware itself. A command can end there and leave `running` unchanged. An example is
   "reset port 3".

## 5. Datastores

### 5.1 What gNMI and NETCONF do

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

Both standards keep "which tree" next to the schema path. Neither puts the name inside the
path. RFC 8526 and RFC 8527 are not read.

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

| Setting | Values | Meaning |
|---|---|---|
| `schema` | a schema name, or none | The datastore checks data with this schema. Without a schema, the tree has no types. |
| `write_permission` | `owner` or `any` | Who can change the content (below). |
| `validate` | `syntax` or `full` | Checks of names and types only, or all YANG constraints. Not built. |
| `persist` | none or a directory | The hub saves the data ([persist-design.md](persist-design.md)). |

A schema is a named set of YANG modules, defined once in the hub configuration. Several
datastores can use the same schema. A `copy` or a `commit` between two datastores is allowed
only when both use the same schema (RFC 8342 §5.1). `operational` uses the same schema as the
configuration datastores (§5.3). The hub fixes the schemas at start.

Example configuration:

```
yhub --schema device=ietf-interfaces.yang,ietf-ip.yang --yang-path /usr/share/yang \
     -D running:schema=device,write_permission=any,persist=/var/ydb/running \
     -D candidate:schema=device,write_permission=any \
     -D startup:schema=device,write_permission=any,persist=/var/ydb/startup \
     -D operational:schema=device,write_permission=owner \
     -D cmd
```

`persist=` saves a datastore ([persist-design.md](persist-design.md)). Today `yhub -D NAME` makes
an `owner` datastore and `-D NAME:write_permission=any` an `any` datastore. `--schema` and
`schema=` give a datastore a schema. The hub refuses the other settings at start. `intended` is not a datastore. Use `running`.

### Write permission

The write permission says who can change the content. In an `owner` datastore, only the peer
that owns a path writes it: the program that makes the data. In an `any` datastore, each
permitted peer writes: the user or the client that manages the device.

| | `owner` | `any` |
|---|---|---|
| Who writes | the owner of the path, by a claim | each permitted peer |
| Conflicts | claim and priority | lock |
| Change | `edit`: all changes apply or none | `edit`: all changes apply or none |
| Check | `syntax` | `full` YANG validation |
| Writer lost | the data is marked stale or removed (`on_lost`) | nothing happens, the data stays |
| Saved to disk | by setting `persist` | by setting `persist` |
| Standby copy | no. Providers write again after a switch. | yes, when saved |

A `call` goes to a datastore and a path. In an `owner` datastore, the hub sends it to the peer
that claimed the path, with the deadline and the errors `no_owner`, `owner_lost` and `timeout`.
So `cmd` is an `owner` datastore. The command provider claims `/cmd/set`. Operations such as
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
| NETCONF `<edit-config>` with target `running` or `candidate` | `call` of `set` (route 1) that writes the datastore. A validation error becomes an `rpc-error`. |
| NETCONF `<lock>`, `<unlock>`, partial lock | operation on the datastore. The NETCONF session owns the lock (O5). |
| NETCONF `<commit>`, `<discard-changes>`, `<copy-config>` | operation on the datastore (`op: commit` and so on) |
| gNMI `Get` with type `CONFIG` (§3.3.1) | `get` in `running` |
| gNMI `Get` with type `STATE` or `OPERATIONAL` | `get` in `operational` |
| gNMI `Get` without a type | both datastores. `gnmid` merges them. |
| gNMI `Set` (delete, replace, update, one transaction, §3.4.3) | `call` of `set` with the whole `SetRequest`. The command provider applies it as one `Yangdb` transaction on `running`. gNMI has no candidate. |
| gNMI `Set` with a CLI origin (§2.7.1) | `call` to the command provider with the CLI text |
| gNMI `Subscribe` and NETCONF notifications | `subscribe` in the needed datastores |
| CLI command | `call` to the command provider |

The gNMI `origin` and the hub `datastore` are different things. The `origin` selects a schema
view, and `gnmid` handles it. The hub sees only the datastore and the YANG path.

### 5.4 One schema for configuration and state

Decision D2 (a recommendation, not decided, see section 7): the state lives in the datastore `operational`. It uses the same schema as
`running`. A separate store with another schema is not needed.

- RFC 8342 §5.3 defines `<operational>` as one datastore. It holds the `config true` and the
  `config false` nodes. Its schema must contain the schemas of all configuration datastores.
- With one schema, the hub can check state writes with YANG types. `netconfd` and `gnmid` do
  not merge two trees that have two schemas.
- The same path in `running` and in `operational` shows if the system applied the
  configuration.
- A node in `operational` must follow the syntax rules of the schema (hierarchy, names,
  types). The semantic rules (`when`, `must`, `mandatory`, `unique`, `min-elements`,
  `max-elements`) can be broken (RFC 8342 §5.3). The hub must refuse a write that breaks a
  syntax rule, or must not return the node.

A datastore without a schema (for example `cmd`) stays for data that has no YANG model.

## 6. Redundancy

The hub is a pair. One hub is active and one is standby. A peer knows a list of hub
addresses. If the active hub fails, the peer connects to the other one.

- Every `owner` datastore, for example `operational`, is soft state. Providers own the data. After a
  switch, they connect again, claim again and write again.
- The `any` datastores `running`, `candidate` and `startup` are hard state. No provider can refill them, so the hub
  saves them. The standby must have the saved data before it becomes active.
- A request in flight when the hub fails ends with `connection_lost`.

This section is not decided. The open items are in O8.

## 7. Decisions for the owner

The table shows recommendations. **D2 is not decided** (owner, 2026-12-13): configuration and
state can be two datastores or one.

| # | Question | Recommendation |
|---|---|---|
| D1 | How to name a store | the field `datastore`, plain YANG path. No "instance" concept (5.2) |
| D2 | Where the state lives | in the datastore `operational`, same schema as `running` (5.4) |
| D3 | The route for `set` | a `call` to the command provider (4.3, route 1), the same for NETCONF, gNMI and the CLI |
| D4 | The meaning of "netconfd and gnmid act as ydb hub, active and standby" | the hub is the pair, the daemons are peers (section 1) |

## Remaining work

Everything below is open.

- O1: datastore settings in the hub. `write_permission: any` with `lock` and `unlock` is
  built ([any-datastore-design.md](any-datastore-design.md)), and `--schema` with validated writes
  ([schema-datastore-design.md](schema-datastore-design.md)). We need the datastore operations
  (`commit`, `copy`) as requests, and the check that `copy` and
  `commit` use datastores with the same schema.
- O2: command provider. The command names, paths and payloads are not defined. We must define
  how one request carries a `SetRequest` (the delete, replace and update lists). The HAL
  request interface is also not defined.
- O3: apply semantics. NETCONF `<commit>` and gNMI `Set` return when `running` has the new
  data. They do not wait for the feature daemons. Option 1: leave it, and show the result in
  `operational`. Option 2: add a prepare and apply phase with the daemons. Option 2 is much
  more work. We have not read confirmed commit (RFC 6241 §8.4) and must decide about it.
- O4: `operational` write path. It needs a light write path without transactions and without
  semantic checks. We did not measure the cost of the `Yangdb` transaction for frequent
  state writes. We must also decide how the hub refuses or hides a node that breaks a
  syntactic rule.
- O5: lock owner. A NETCONF session owns a lock, but a peer is a daemon with many sessions.
  The request must carry a session id. The hub must treat it as the lock owner and release the
  lock when the peer is lost.
- O6: authorization. We must decide who can claim which path, who can write `running`, and
  who can send which command. The error `unauthorized` exists, but nothing sends it.
- O7: a text form for a datastore and a path (for example `running:/interfaces`). `ypeer -D`
  selects the datastore today.
- O8: redundancy. The way to choose the active hub, the copy of saved data to the standby,
  and automatic claim and subscribe after a reconnect (`Peer` does not do this today).
- O9: standards not read: gNMI §3.5 (Subscribe), the gNMI extensions document, RFC 8526,
  RFC 8527, RFC 6241 except §7.5 and §8.3.1, RFC 8342 §5.3.4 and §7 (origin annotation).
- O10: `netconfd` and `gnmid` do not exist. The language, the protocol libraries and the
  session handling are not chosen.
- O11: the older files in `docs/` are not yet in Simplified Technical English (AGENTS.md
  rule). Convert each file when someone next edits it.
- O12: sample NETCONF messages and the NETCONF error mapping are in
  [protocol-mapping.md](protocol-mapping.md). The fields of the wire `reply` are built
  ([error-detail-design.md](error-detail-design.md)). `netconfd` must still map them.
- O13: a message that lists the datastores with their settings (schema, write permission), like gNMI
  `Capabilities`. The `welcome` message has the list today. The owner chose to decide later.
