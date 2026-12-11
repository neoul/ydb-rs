# Architecture: the ydb hub between management protocols and the device

Status: proposal for discussion (2026-12-11, revised the same day).

This document shows the whole system before we build the `yangdb` instance and the protocol
daemons. The hub, `Peer`, `ydb-hub` and `ydb peer` exist already (branch `ipc-session`,
PR #14, details in [ipc-design.md](ipc-design.md)). Only the `ydb` instance of the hub exists.
The `yangdb` instance, `netconfd`, `gnmid` and the command provider are design only.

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
    subgraph inst["instances"]
      yangdb["yangdb instance cfg<br/>running, candidate, startup: validated, locked, saved<br/>operational: written by providers, not saved"]
      ydbi["ydb instance<br/>schemaless trees"]
    end
    hubA --- inst
    hubA -. replicate saved data .-> hubS
  end

  subgraph apps["Peers on the device"]
    prov["feature daemons<br/>consumer of cfg running<br/>provider of cfg operational"]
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

  netconfd -. "get, subscribe" .-> yangdb
  gnmid -. "get, subscribe" .-> yangdb
  prov -. "subscribe running" .-> yangdb
  prov -->|"write operational (claimed paths)"| yangdb

  netconfd == "set: request" ==> clid
  gnmid == "set: request" ==> clid
  clid == "write running" ==> yangdb
  clid == "request" ==> hal
  hal --> hw
  prov --> hw
```

How to read the picture:

- Every peer on the device talks to the hub over the ydb channel. The protocol of the channel
  is in [ipc-design.md](ipc-design.md). Peers never talk to each other directly.
- A dotted line is a read. A peer reads with `get` (a snapshot) or `subscribe` (the current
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
| consumer | reads, subscribes, sends requests | `netconfd`, `gnmid`, monitors, `ydb peer` |
| subscriber | a consumer with a subscription (`*`, `**`, initial content, `synced`, stale marks) | `gnmid` Subscribe, a feature daemon that applies configuration, a monitor |

Many peers have both roles. A feature daemon consumes `cfg running` (its configuration). It
also provides its state in `cfg operational`.

## 3. Components

| Component | Task | Status |
|---|---|---|
| hub | merged state per instance, claims and ownership, subscriptions, request routing with deadlines, leases, peer directory | built for `ydb` instances |
| `ydb` instance | schemaless YAML tree, written by the provider that claimed the path | built |
| `yangdb` instance | one YANG schema and these datastores: `running`, `candidate`, `startup`, `operational` (section 5.4) | `Datastores` exists as a library ([yang-datastore-design.md](yang-datastore-design.md)), not in the hub |
| `netconfd` | NETCONF server (RFC 6241), keeps the NETCONF sessions, maps operations to hub operations (section 5.3) | design only |
| `gnmid` | gNMI server, maps `Get`, `Set` and `Subscribe` (section 5.3) | design only |
| command provider | provider of the command paths, runs `set` and CLI commands, writes `running` or drives the HAL | design only |
| feature daemons | apply `running` to the system, write the applied configuration and the state into `operational` | design only |
| HAL daemon | provider with a direct interface to the hardware, answers requests | design only |

## 4. Data flows

### 4.1 Read

A peer reads configuration and state from one `yangdb` instance. The datastore name selects
what the peer reads: `running`, `candidate`, `startup` or `operational`.

- Snapshot: `get` of a path (`Peer::snapshot`).
- Stream: `subscribe` with a pattern. The hub sends the content, then `synced`, then each
  change. A lost provider's data arrives marked `stale`.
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
  participant H as hub (cfg)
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

## 5. How to name an instance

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
  corresponds to the identity of the hub, not to an instance.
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

### 5.2 Two ways for the hub

Way A: instances are subtrees of one root. The first segment is the instance. The second is
the datastore.

```
/cfg/running/interfaces/interface[name=eth0]/config/mtu
/cfg/operational/interfaces/interface[name=eth0]/state/oper-status
```

Way B: instance and datastore are fields of the message. The path is the plain YANG path.

```yaml
type: state
instance: cfg
datastore: running
path: /interfaces/interface[name=eth0]/config/mtu
```

| Question | A: subtree of a root | B: fields |
|---|---|---|
| Same as the standards | no | yes: the fields play the role of `origin` and of the NETCONF datastore parameter |
| Path that a daemon sees | has 1 or 2 extra segments, so each daemon must add and remove them before it uses the YANG path, XPath or schema mount | unchanged, so it goes straight to `Ydb`, `SchemaSet` and XPath |
| One text for CLI and logs | yes | needs a text form (below) |
| One subscription over many instances | yes, with `/**` | no, one subscription for each instance |
| Write or delete at `/` | would cover all instances, so a rule must forbid it | the root of one instance, as in gNMI §2.2.2 |
| Operations that are not data: `lock`, `commit`, `discard`, `copy` | need an invented path such as `/cfg/candidate/!commit` | are requests to the instance, as NETCONF operations are |
| Rules for each instance (kind, schema, limits) | the hub reads them from the first segment, so the instance exists anyway but hides in the path | explicit |
| Change to the code | the hub and `Peer` change their path handling | the `instance` field exists, add `datastore` |

A and B carry the same information. The difference is where the hub parses it: from a string
in every component, or from fields.

Recommendation: use B on the wire and an A-like text only for people.

- On the wire, a message has `instance` and, for `yangdb`, `datastore`. The path is a plain
  schema path. This follows both standards. The mapping from gNMI `<origin, path>` and from
  NETCONF `<source, filter>` stays one to one. Operations that are not data stay out of the
  path.
- For people, a text form such as `cfg/running:/interfaces/interface[name=eth0]` is possible.
  The first `:/` separates the address from the path. The `module:name` of YANG appears only
  inside the path. This form is not built. `ydb peer` has `-I instance` today and gets
  `-D datastore`.
- The hub can show the instances as children of `/`, as a read-only view. This view is not an
  addressing rule.

### 5.3 How the protocol operations map (proposal)

The instance `cfg` is a `yangdb` instance. The names are examples.

| Client operation | Hub operation |
|---|---|
| NETCONF `<get-config>` with source `running`, `candidate` or `startup` | `get` in `cfg` with that datastore. The subtree filter becomes paths. |
| NETCONF `<get>` (configuration and state, RFC 6241) | `get` in `cfg running` and in `cfg operational`. `netconfd` merges them. |
| NETCONF `<get-data>` with `operational` | `get` in `cfg operational` (RFC 8526 is not read) |
| NETCONF `<edit-config>` with target `running` or `candidate` | request `set` (route 1) that writes `cfg`. A validation error becomes an `rpc-error`. |
| NETCONF `<lock>`, `<unlock>`, partial lock | request to `cfg`. The NETCONF session owns the lock (O5). |
| NETCONF `<commit>`, `<discard-changes>`, `<copy-config>` | request to `cfg` (`op: commit` and so on) |
| gNMI `Get` with type `CONFIG` (§3.3.1) | `get` in `cfg running` |
| gNMI `Get` with type `STATE` or `OPERATIONAL` | `get` in `cfg operational` |
| gNMI `Get` without a type | both datastores. `gnmid` merges them. |
| gNMI `Set` (delete, replace, update, one transaction, §3.4.3) | request `set` with the whole `SetRequest`. The command provider applies it as one `Datastores` transaction on `running`. gNMI has no candidate. |
| gNMI `Set` with a CLI origin (§2.7.1) | request to the command provider with the CLI text |
| gNMI `Subscribe` and NETCONF notifications | `subscribe` in `cfg` with the needed datastores |
| CLI command | request to the command provider |

The gNMI `origin` and the hub `instance` are different things. The `origin` selects a schema
view, and `gnmid` handles it. The hub sees only the instance, the datastore and the YANG path.

### 5.4 One `yangdb` instance for configuration and state

Decision proposal D2: the state lives in the same `yangdb` instance as the configuration, in
the datastore `operational`. A separate instance for state is not needed.

Reasons:

- RFC 8342 §5.3 defines `<operational>` as one datastore. It holds the `config true` and the
  `config false` nodes of the same schema. It must use a schema that contains the schemas of
  all configuration datastores.
- With one schema, a daemon validates state writes with YANG types. `netconfd` and `gnmid` do
  not need to merge two trees that use two schemas.
- The same path in `intended` (`running`) and in `operational` shows if the system applied
  the configuration.

The write rules depend on the datastore.

| | `running`, `candidate`, `startup` | `operational` |
|---|---|---|
| Who writes | any peer that is allowed to, through a request or a transaction | the provider that claimed the path |
| Check | full YANG validation on every write | syntax only: hierarchy, names and types. Semantic checks (`when`, `must`, `mandatory`, `unique`, `min-elements`, `max-elements`) are not made (RFC 8342 §5.3) |
| Lock and commit | yes, per session | no |
| Saved to disk | yes | no. RFC 8342 §5.3: it does not persist across reboots |
| Lost writer | not applicable | data is marked stale or removed (`on_lost`) |
| Clients | read and write | read only |
| Replicated to the standby | yes | no. The providers write it again after a switch |

A node in `operational` that breaks a syntactic rule must not be returned (RFC 8342 §5.3).
The hub must refuse such a write, or must not return the node.

The `ydb` instance stays for data that has no YANG model.

## 6. Redundancy

The hub is a pair. One hub is active and one is standby. A peer knows a list of hub
addresses. If the active hub fails, the peer connects to the other one.

- `operational` and every `ydb` instance are soft state. Providers own the data. After a
  switch, they connect again, claim again and write again.
- `running`, `candidate` and `startup` are hard state. No provider can refill them, so the hub
  saves them. The standby must have the saved data before it becomes active.
- A request in flight when the hub fails ends with `connection_lost`.

This section is not decided. The open items are in O8.

## 7. Decisions for the owner

| # | Question | Recommendation |
|---|---|---|
| D1 | How to name an instance | B: fields `instance` and `datastore`, plain YANG path (5.2) |
| D2 | Where the state lives | in `cfg`, datastore `operational`, with the write rules of 5.4 |
| D3 | The route for `set` | a request to the command provider (4.3, route 1), the same for NETCONF, gNMI and the CLI |
| D4 | The meaning of "netconfd and gnmid act as ydb hub, active and standby" | the hub is the pair, the daemons are peers (section 1) |

## Remaining work

Everything below is open.

- O1: `yangdb` instance in the hub. The hub refuses the kind `yangdb` today. We need the
  `datastore` field, validated writes (`invalid`), the datastore operations as requests,
  saved data, and a hub option that loads YANG modules into an instance.
- O2: command provider. The command names, paths and payloads are not defined. We must define
  how one request carries a `SetRequest` (the delete, replace and update lists). The HAL
  request interface is also not defined.
- O3: apply semantics. NETCONF `<commit>` and gNMI `Set` return when `running` has the new
  data. They do not wait for the feature daemons. Option 1: leave it, and show the result in
  `operational`. Option 2: add a prepare and apply phase with the daemons. Option 2 is much
  more work. We have not read confirmed commit (RFC 6241 §8.4) and must decide about it.
- O4: `operational` write path. It needs a light write path without transactions and without
  semantic checks. We did not measure the cost of the `Datastores` transaction for frequent
  state writes. We must also decide how the hub refuses or hides a node that breaks a
  syntactic rule.
- O5: lock owner. A NETCONF session owns a lock, but a peer is a daemon with many sessions.
  The request must carry a session id. The hub must treat it as the lock owner and release the
  lock when the peer is lost.
- O6: authorization. We must decide who can claim which path, who can write `running`, and
  who can send which command. The error `unauthorized` exists, but nothing sends it.
- O7: the text form of an address (`instance[/datastore]:path`) and the option `ydb peer -D`.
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
