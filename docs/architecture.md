# Architecture: the ydb hub between management protocols and the device

Status: proposal for discussion (2026-12-11, revised the same day).

This document shows the whole system before we build the `session` datastores and the
protocol daemons. The hub, `Peer`, `yhub` and `ypeer` exist already (branch `ipc-session`,
PR #14, details in [ipc-design.md](ipc-design.md)). Only datastores with the write mode
`provider` and without a schema exist. `session` datastores, schemas, `netconfd`, `gnmid`
and the command provider are design only.

The word "instance" is not used. The hub has datastores. A datastore has a name, a write mode
and an optional schema (section 5).

The IPC has layers: transport, session, message, operation and content. The message and
operation layers are under redesign ([ipc-layers-design.md](ipc-layers-design.md)). The write
mode also becomes the write permission (`owner` or `any`). Until the code changes, this
document uses the names of today.

## 1. The picture

```mermaid
flowchart TB
  subgraph clients["Management clients"]
    nc["NETCONF client"]
    gc["gNMI client"]
    cli["CLI user"]
  end

  subgraph protod["Protocol daemons (peers)"]
    netconfd["netconfd<br/>reads, subscribes,<br/>sends requests"]
    gnmid["gnmid<br/>reads, subscribes,<br/>sends requests"]
    clid["command provider<br/>owns /cmd/**<br/>answers requests"]
  end

  subgraph hubs["ydb hub (active and standby)"]
    direction TB
    hubA["hub ACTIVE<br/>claims, subscriptions,<br/>requests, leases"]
    hubS["hub STANDBY<br/>follows the active hub"]
    subgraph inst["datastores"]
      cfgd["running, candidate, startup<br/>schema device, session<br/>validated, locked, saved"]
      opd["operational<br/>schema device, provider<br/>written by providers, not saved"]
      cmdd["cmd<br/>no schema, provider<br/>command paths"]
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

  netconfd == "set: request" ==> clid
  gnmid == "set: request" ==> clid
  clid == "write running" ==> cfgd
  clid == "request" ==> hal
  hal --> hw
  prov --> hw
```

How to read the picture:

- Every peer on the device talks to the hub over the ydb channel. The protocol of the channel
  is in [ipc-design.md](ipc-design.md). Peers never talk to each other directly.
- A dotted line is a read. A peer reads with `get` (once) or `subscribe` (the current
  content, then each change).
- A bold line is a write. A `set` is a request to the command provider. It is not a data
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
| provider | claims a path, writes it as the only writer, answers requests sent to it | feature daemons, HAL daemon, command provider |
| consumer | reads, subscribes, sends requests | `netconfd`, `gnmid`, monitors, `ypeer` |
| subscriber | a consumer with a subscription (`*`, `**`, initial content, `synced`, stale marks) | `gnmid` Subscribe, a feature daemon that applies configuration, a monitor |

Many peers have both roles. A feature daemon consumes `running` (its configuration). It
also provides its state in `operational`.

## 3. Components

| Component | Task | Status |
|---|---|---|
| hub | merged state per datastore, claims and ownership, subscriptions, request routing with deadlines, leases, peer directory | built for `provider` datastores without a schema |
| `provider` datastore | provider-written tree, for example `operational` and `cmd` | built (no schema yet) |
| `session` datastore | session-written tree with validation, locks and commit, for example `running`, `candidate`, `startup` (section 5.3) | `Yangdb` exists as a library ([yang-datastore-design.md](yang-datastore-design.md)), not in the hub |
| `netconfd` | NETCONF server (RFC 6241), keeps the NETCONF sessions, maps operations to hub operations (section 5.3) | design only |
| `gnmid` | gNMI server, maps `Get`, `Set` and `Subscribe` (section 5.3) | design only |
| command provider | provider of the command paths, runs `set` and CLI commands, writes `running` or drives the HAL | design only |
| feature daemons | apply `running` to the system, write the applied configuration and the state into `operational` | design only |
| HAL daemon | provider with a direct interface to the hardware, answers requests | design only |

## 4. Data flows

### 4.1 Read

A peer reads configuration and state from datastores. The datastore name selects what the peer
reads: `running`, `candidate`, `startup` or `operational`. They share one schema.

- Once: the message `get` for a path (`Peer::get`). The answer also lists the stale paths.
- Stream: `subscribe` with a pattern. The hub sends the content, then `synced`, then each
  change. A lost provider's data is marked with a `stale` message, also for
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
  P->>H: request "set" (sent to the owner of the command path)
  H->>K: request (from = P, id)
  K->>H: write running (validated, one transaction)
  H-->>K: ack ok, or error invalid
  H-->>F: change of running (subscription)
  F->>W: apply (HAL, kernel)
  F->>H: write operational (applied configuration, state)
  K-->>H: response ok
  H-->>P: response
  P-->>C: ok, or rpc-error
```

`running` holds the intended configuration. Only `operational` shows what the system applied.
RFC 8342 §5 describes the same split: `<intended>` is what the system tries to apply, and
`<operational>` holds the applied configuration and the system state. In the first version,
`commit` does not wait for the feature daemons (open item O3).

### 4.3 Write

A write has three routes.

1. Command route. This is the default for `set`. The protocol daemon sends a request to a
   command path. The command provider validates, writes `running`, and calls other providers.
   It answers once. The request has a deadline and the errors `no_owner`, `owner_lost` and
   `timeout`. NETCONF, gNMI and the CLI use the same command set, so the result does not
   depend on the protocol.
2. Direct data write. A provider writes the paths it owns. This is how state enters
   `operational`. A direct write to `running` is possible only for a peer that is allowed to
   claim it (authorization is open, O6).
3. Direct hardware interface. A HAL daemon answers requests or owns a path, and it talks to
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
type: state
datastore: operational
path: /interfaces/interface[name=eth0]/oper-status
payload: up
```

A datastore has three settings. The hub reads them at start.

| Setting | Values | Meaning |
|---|---|---|
| `schema` | a schema name, or none | The datastore checks data with this schema. Without a schema, the tree has no types. |
| `write_mode` | `provider` or `session` | How data enters the datastore (below). |
| `persist` | none or a file | The hub saves the data. Only for `session`. Not built. |

A schema is a named set of YANG modules, defined once in the hub configuration. Several
datastores can use the same schema. A `copy` or a `commit` between two datastores is allowed
only when both use the same schema (RFC 8342 §5.1). `operational` uses the same schema as the
configuration datastores (§5.3). The hub fixes the schemas at start.

Example configuration:

```
yhub --schema device=ietf-interfaces.yang,ietf-ip.yang --yang-path /usr/share/yang \
     -D running:schema=device,write_mode=session,persist=/var/ydb/running \
     -D candidate:schema=device,write_mode=session \
     -D startup:schema=device,write_mode=session,persist=/var/ydb/startup \
     -D operational:schema=device,write_mode=provider \
     -D cmd
```

The options `--schema`, `schema=`, `persist=` and `write_mode=session` are design only.
Today `yhub -D NAME` makes a `provider` datastore without a schema, and the hub refuses the
other settings at start. `intended` is not a datastore. Use `running`.

### Write modes

The names say who writes the data. In a `provider` datastore, providers write the data that they
make. In a `session` datastore, a user or a client writes in a session, for example a NETCONF
session. This session is not the IPC message `session` of the handshake
([ipc-design.md](ipc-design.md), "Session handshake").

| | `provider` | `session` |
|---|---|---|
| Who writes | the program that makes the data (a provider) | the user or the client that manages the device (a session) |
| Right to write | each path has one owner. Only the owner writes. | no owner. A permitted session writes. |
| Conflicts | claim and priority | lock |
| One write | one path | a transaction: all changes apply or none |
| Check | syntax only | full YANG validation |
| Writer lost | the data is marked stale or removed (`on_lost`) | nothing happens, the data stays |
| Clients | read only | read and write |
| Saved to disk | no | by setting `persist` |
| Standby copy | no. Providers write again after a switch. | yes, when saved |

A request goes to a datastore and a path. In a `provider` datastore, the hub sends the request
to the provider that claimed the path, with the deadline and the errors `no_owner`,
`owner_lost` and `timeout`. So `cmd` is a `provider` datastore. The command provider claims
`/cmd/set`. A request with no owner in a `session` datastore, for example `commit` or
`lock`, is answered by the hub itself.

Example. `operational` is `provider`. The interface daemon claims
`/interfaces/interface[name=eth0]/state` and writes `oper-status: up`. `netconfd` cannot write
there. If the daemon stops, the value is marked stale. `running` is `session`. A NETCONF
user writes `enabled: false` with `edit-config`. If user A holds the lock, user B cannot
write. If validation fails, nothing changes. The device keeps `running` after a restart, so it
is saved.

### 5.3 How the protocol operations map (proposal)

The datastore names are examples.

| Client operation | Hub operation |
|---|---|
| NETCONF `<get-config>` with source `running`, `candidate` or `startup` | `get` in that datastore. The subtree filter becomes paths. |
| NETCONF `<get>` (configuration and state, RFC 6241) | `get` in `running` and in `operational`. `netconfd` merges them. |
| NETCONF `<get-data>` with `operational` | `get` in `operational` (RFC 8526 is not read) |
| NETCONF `<edit-config>` with target `running` or `candidate` | request `set` (route 1) that writes the datastore. A validation error becomes an `rpc-error`. |
| NETCONF `<lock>`, `<unlock>`, partial lock | request to the datastore. The NETCONF session owns the lock (O5). |
| NETCONF `<commit>`, `<discard-changes>`, `<copy-config>` | request to the datastore (`op: commit` and so on) |
| gNMI `Get` with type `CONFIG` (§3.3.1) | `get` in `running` |
| gNMI `Get` with type `STATE` or `OPERATIONAL` | `get` in `operational` |
| gNMI `Get` without a type | both datastores. `gnmid` merges them. |
| gNMI `Set` (delete, replace, update, one transaction, §3.4.3) | request `set` with the whole `SetRequest`. The command provider applies it as one `Yangdb` transaction on `running`. gNMI has no candidate. |
| gNMI `Set` with a CLI origin (§2.7.1) | request to the command provider with the CLI text |
| gNMI `Subscribe` and NETCONF notifications | `subscribe` in the needed datastores |
| CLI command | request to the command provider |

The gNMI `origin` and the hub `datastore` are different things. The `origin` selects a schema
view, and `gnmid` handles it. The hub sees only the datastore and the YANG path.

### 5.4 One schema for configuration and state

Decision D2: the state lives in the datastore `operational`. It uses the same schema as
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

- Every `provider` datastore, for example `operational`, is soft state. Providers own the data. After a
  switch, they connect again, claim again and write again.
- The `session` datastores `running`, `candidate` and `startup` are hard state. No provider can refill them, so the hub
  saves them. The standby must have the saved data before it becomes active.
- A request in flight when the hub fails ends with `connection_lost`.

This section is not decided. The open items are in O8.

## 7. Decisions for the owner

| # | Question | Recommendation |
|---|---|---|
| D1 | How to name a store | the field `datastore`, plain YANG path. No "instance" concept (5.2) |
| D2 | Where the state lives | in the datastore `operational`, same schema as `running` (5.4) |
| D3 | The route for `set` | a request to the command provider (4.3, route 1), the same for NETCONF, gNMI and the CLI |
| D4 | The meaning of "netconfd and gnmid act as ydb hub, active and standby" | the hub is the pair, the daemons are peers (section 1) |

## Remaining work

Everything below is open.

- O1: datastore settings in the hub. The hub refuses `write_mode: session` and a
  schema today. We need the option `--schema`, validated writes (`invalid`), the datastore
  operations (`lock`, `commit`, `copy`) as requests, saved data (`persist`), and the check that
  `copy` and `commit` use datastores with the same schema.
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
  [protocol-mapping.md](protocol-mapping.md). The wire `response` lacks the fields for
  `error-app-tag` and `error-path`.
- O13: a message that lists the datastores with their settings (schema, write mode), like gNMI
  `Capabilities`. The `welcome` message has the list today. The owner chose to decide later.
