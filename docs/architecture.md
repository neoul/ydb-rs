# Architecture: the ydb hub between management protocols and the device

Status: **proposal for discussion** (2026-12-11). Written to fix the whole picture before the
`yangdb` instance and the protocol daemons are built. What is already implemented is the
`ydb` instance, the hub, `Peer`, `ydb-hub` and `ydb peer` (branch `ipc-session`, PR #14;
details in [ipc-design.md](ipc-design.md)). Everything about `yangdb`, `netconfd`, `gnmid`
and the command provider below is design only.

## 1. The picture

```mermaid
flowchart TB
  subgraph clients["Management clients"]
    nc["NETCONF client"]
    gc["gNMI client"]
    cli["CLI user"]
  end

  subgraph protod["Protocol daemons (peers)"]
    netconfd["netconfd<br/>consumer + subscriber<br/>sends requests"]
    gnmid["gnmid<br/>consumer + subscriber<br/>sends requests"]
    clid["clid / command set<br/>provider of /cmd/**<br/>answers requests"]
  end

  subgraph hubs["ydb hub (active / standby)"]
    direction TB
    hubA["hub ACTIVE<br/>claims, subscriptions,<br/>requests, leases"]
    hubS["hub STANDBY<br/>follows the active hub"]
    subgraph inst["instances"]
      yangdb["yangdb instance cfg<br/>datastores: running, candidate, startup<br/>YANG validation, lock, commit"]
      ydbs["ydb instance oper<br/>applied config + state<br/>written by providers"]
      ydbc["ydb instance (other)<br/>schemaless trees"]
    end
    hubA --- inst
    hubA -. replicate .-> hubS
  end

  subgraph apps["Providers and consumers on the device"]
    prov["feature daemons<br/>provider: claim path, write state<br/>consumer: subscribe cfg running"]
    mon["monitors<br/>subscriber: watch state"]
    hal["HAL daemon<br/>provider: direct hardware interface"]
  end

  hw[("hardware / kernel")]

  nc -->|NETCONF| netconfd
  gc -->|gNMI| gnmid
  cli --> clid

  netconfd <-->|ydb channel| hubA
  gnmid <-->|ydb channel| hubA
  clid <-->|ydb channel| hubA
  prov <-->|ydb channel| hubA
  mon <-->|ydb channel| hubA
  hal <-->|ydb channel| hubA

  netconfd -. "read config / state: get, subscribe" .-> inst
  gnmid -. "read config / state: get, subscribe" .-> inst
  prov -. "apply: subscribe cfg running" .-> yangdb
  prov -->|"write state (claimed paths)"| ydbs

  netconfd == "set: request set" ==> clid
  gnmid == "set: request set" ==> clid
  clid == "write config" ==> yangdb
  clid == "request" ==> hal
  hal --> hw
  prov --> hw
```

Reading the picture:

- **Everything on the device talks to the hub over the ydb channel** (the transport and
  protocol of [ipc-design.md](ipc-design.md)). Protocol daemons never talk to each other
  directly.
- **Dotted lines are reads**: configuration and state are read from the instances, by `get`
  (snapshot) or `subscribe` (initial content, then changes).
- **Bold lines are writes**: a `set` is not a data write by the protocol daemon but a
  **request** to a command provider, which executes it (section 4.3).
- **The hub runs active/standby.** *Assumption:* the owner's sentence "netconfd, gnmid act as
  ydb hub, active/standby" is read as "the hub is a redundant pair and netconfd and gnmid are
  its peers". If the daemons are meant to *host* the hub themselves, section 6 changes.

## 2. Roles

A peer says in its `hello` which of the two roles it has; "subscriber" is a consumer that
holds a subscription, not a third role.

| Role | What it does on the hub | Examples |
|---|---|---|
| **provider** | claims a path and is its only writer; answers requests sent to that path | feature daemons (state), HAL daemon, command provider |
| **consumer** | reads (`get`/snapshot), subscribes, sends requests | `netconfd`, `gnmid`, monitors, `ydb peer` |
| **subscriber** | a consumer with a subscription (`*`, `**`, initial content, `synced`, stale) | `gnmid` Subscribe, a feature daemon applying config, a monitor |

A peer is often both: a feature daemon *consumes* `cfg/running` (its configuration) and
*provides* its state in `oper`.

## 3. Components

| Component | Responsibility | Status |
|---|---|---|
| **hub** | merged state per instance, claims and ownership (longest prefix, priority), subscriptions, request routing with deadlines, liveliness (leases), peer directory | implemented for `ydb` instances |
| **`ydb` instance** | schemaless YAML tree; written by the provider that claimed the path | implemented |
| **`yangdb` instance** | `Datastores`: `running`, `candidate`, `startup`; YANG validation of every write; session locks (RFC 5717), `commit`, `discard`, `copy`; persistence (snapshot + log) | `Datastores` exists as a library (see [yang-datastore-design.md](yang-datastore-design.md)); not in the hub yet |
| **`netconfd`** | NETCONF server (RFC 6241). Translates operations to hub operations (table in 5.3); keeps NETCONF sessions | design only |
| **`gnmid`** | gNMI server. Translates `Get`, `Set`, `Subscribe` (table in 5.3) | design only |
| **command provider** (`clid`) | provider of the command paths; executes `set` and CLI commands; may write `cfg` or drive HAL | design only |
| **feature daemons** | apply `cfg/running` to the system, publish applied configuration and state into `oper` | design only |
| **HAL daemon** | provider with a direct interface to the hardware; answers requests | design only |

## 4. Data flows

### 4.1 Read: configuration and state (the query side)

Configuration is read from `yangdb` (`cfg`), state from a `ydb` instance (`oper`).

- *Snapshot:* `get` of a path in an instance (`Peer::snapshot`).
- *Stream:* `subscribe` with a pattern; the hub sends the content, `synced`, then each change;
  a lost provider's data arrives marked `stale`.
- State is **owned by providers**: a feature daemon claims `/interfaces/interface[name=eth0]/state`
  (an example path) in `oper` and is the only one allowed to write below it. If it dies, its
  data is marked stale (default) or removed, so a reader can tell fresh from dead data. This is
  the ownership model that DDS has and a YANG datastore has not.

### 4.2 Apply: from configuration to the system

```mermaid
sequenceDiagram
  participant C as management client
  participant P as netconfd / gnmid
  participant K as command provider
  participant H as hub (cfg yangdb, oper ydb)
  participant F as feature daemon
  participant W as hardware
  C->>P: edit-config / Set
  P->>H: request "set" (to the owner of the command path)
  H->>K: request (from = P, id)
  K->>H: write cfg (validated; transaction)
  H-->>K: ack ok | error invalid
  H-->>F: change of cfg running (subscription)
  F->>W: apply (HAL, kernel)
  F->>H: write oper (applied config, state)
  K-->>H: response ok
  H-->>P: response
  P-->>C: ok / rpc-error
```

`cfg running` is the **intended** configuration; whether it is **applied** is visible only in
`oper` (RFC 8342 §5: `<intended>` is what the system tries to apply, `<operational>` holds
the applied configuration and the system state). The first version does not make `commit`
wait for the feature daemons (open question O3).

### 4.3 Write: three routes, chosen per case

1. **Command route (default for `set`):** the protocol daemon sends a **request** to a command
   path; the command provider executes it (validate, write `cfg`, call other providers) and
   answers once. One reply per request, a deadline, `no_owner` / `owner_lost` / `timeout`
   errors: the command set is the same for NETCONF, gNMI and CLI, so behavior does not depend
   on the protocol that asked.
2. **Direct data write:** a peer that is a *provider* of a path writes it (`state`). This is
   how state gets into `oper`. For `cfg`, direct writes are allowed only to peers that may
   claim it (authorization is open, O6).
3. **Direct hardware interface:** a HAL daemon is a provider answering requests (or owning a
   path) and talks to the hardware itself. A command can end there without touching `cfg`
   (for example "reset port 3": a request, no configuration change).

## 5. Naming an instance: two ways, and what the standards do

### 5.1 What gNMI and NETCONF do

gNMI (spec 0.10.0, `docs/standards/gnmi-specification.md`; read §2.2.2, §2.2.2.1, §2.4.2,
§2.6, §2.7, §3.3.1, §3.4 to §3.4.3; not read: §3.5 Subscribe, the extensions document,
the path-conventions and `union_replace` documents):

- **There is no datastore concept in gNMI.** The word does not occur in the specification,
  and `Get` has a `type` filter (`CONFIG`, `STATE`, `OPERATIONAL`) over one data tree
  (§3.3.1), and `Set` changes the target's configuration (§3.4). Candidate/commit are not in the
  base protocol (they would be an extension; not read).
- A `Path` is `origin`, a list of `elem`, and (in a prefix only) `target`.
  - `origin` names the **schema the path belongs to**; "the path is uniquely identified by
    the tuple `<origin, path>`" (§2.7). It is *outside* the element list. Special value:
    a CLI origin whose `Update` value is CLI text (§2.7.1). A `Set` that touches several
    origins is **one transaction** (§2.7.4).
  - `target` names the device/stream in a proxy situation, only in `prefix`, and is not
    persisted (§2.2.2.1). That is the hub's identity (or its standby pair), not an instance.
- Paths are absolute; the root is an empty element list; a read of a path includes
  everything below it, a write does not recurse (§2.4.2).

NETCONF with NMDA (RFC 6241, RFC 8342):

- The datastores are **named, and chosen as a parameter of the operation**, not as part
  of the data path: `<get-config>` `<source>`, `<edit-config>` `<target>`, `<copy-config>`,
  `<lock>`, `<commit>` work on `<running>`, `<candidate>`, `<startup>` (RFC 8342 §5.1).
  `<intended>` is read-only and follows `<running>` (§5.1.4); `<operational>` is read-only
  and holds config true + config false data (§5). All conventional datastores share one
  schema (§5.1) so data can be copied between them.
- A datastore is itself a whole tree: its path is the YANG data path, unchanged.

Both keep the schema path clean and put "which tree" next to it. **Neither puts the tree
name inside the path.** (RFC 8527 RESTCONF/NMDA and RFC 8526 `get-data` are not read.)

### 5.2 The two ways for the hub

**A. Instances as subtrees of one root.** The hub has one namespace; the first segment is the
instance, the second (for `yangdb`) the datastore:

```
/oper/interfaces/interface[name=eth0]/state/oper-status
/cfg/running/interfaces/interface[name=eth0]/config/mtu
/cfg/candidate/interfaces/...
```

**B. Instance as an addressing field.** Every message carries `instance` (as today) and, for
`yangdb`, `datastore`; the path is the pure YANG path:

```yaml
type: state
instance: cfg
datastore: running
path: /interfaces/interface[name=eth0]/config/mtu
```

| Question | A: subtree of a root | B: addressing field |
|---|---|---|
| Same as a standard | no: both gNMI (`origin`) and NMDA (datastore parameter) keep it out of the path | yes: the field plays the role of `origin` and of the NETCONF datastore parameter |
| Schema path seen by a daemon | prefixed by 1 to 2 segments; every daemon must add/strip them before using the YANG path, XPath or schema mount | unchanged: the path can go straight to `Ydb`, `SchemaSet`, XPath |
| One string everywhere (CLI, logs, patterns) | yes | needs a text form (below) |
| One subscription over several instances | yes: `/**` | no: one subscription per instance (a small loop for the daemons) |
| A write or delete at `/` | would span instances; must be forbidden by a rule | means the root of one instance, as in gNMI §2.2.2 |
| Claim | `/cfg/**` as a claim hides that `cfg` is a different kind (hub-owned, validated) | claims exist in `ydb` instances only; `yangdb` has no claims, so the kind is visible |
| Operations that are not data: `lock`, `commit`, `discard`, `copy`, `validate` | need a made-up path (`/cfg/candidate/!commit`) | are requests to the instance (`instance: cfg`, `op: commit`), as NETCONF operations are |
| Per-instance rules (kind, schema, limits, persistence) | the hub looks them up by the first segment, so the instance is there anyway, hidden in the path | explicit |
| Cost to the current code | the hub and `Peer` would change their path handling | already implemented as the `instance` field; add `datastore` |

The two are the same information in two encodings; the difference is whether the tuple is
parsed out of a string by every component or carried in fields.

**Recommendation: B for the protocol, A-like text only for people.**

- On the wire: `instance`, and for `yangdb` also `datastore`, next to a pure schema `path`.
  This is what both standards do, keeps the daemons' translation (gNMI `<origin, path>`,
  NETCONF `<source, filter>`) one-to-one, and keeps non-data operations out of the path.
- For people (CLI, logs, a future browse command) a text form `instance[/datastore]:path`
  is possible, for example `cfg/running:/interfaces/interface[name=eth0]`. The colon is only
  a display convention; YANG's `module:name` appears *inside* the path part, after the first `:/`.
  Not implemented; `ydb peer` keeps `-I instance` and would get `-D datastore`.
- A "directory" view of the hub (list the instances as the children of `/`, like a root with
  instance subtrees) can be offered as a read-only convenience without being the addressing
  rule.

### 5.3 How the protocol operations map (proposal)

Instances: `cfg` (`yangdb`: `running`, `candidate`, `startup`; `intended` equal to `running`
until transformations exist) and `oper` (`ydb`: applied configuration and state, written by
providers). Both names are examples.

| Client operation | Hub operation |
|---|---|
| NETCONF `<get-config>` source `running` / `candidate` / `startup` | `get` in `cfg`, datastore as named; the subtree filter becomes paths |
| NETCONF `<get>` (RFC 6241: configuration and state) | `get` in `cfg/running` and `oper`, merged by `netconfd` (origin annotations, RFC 8342 §5.3, are not read) |
| NETCONF `<edit-config>` target `running` / `candidate` | request `set` (route 1) that writes `cfg`; validation errors map to `rpc-error` |
| NETCONF `<lock>`, `<unlock>`, partial lock | request to `cfg` with the NETCONF session as owner of the lock (a peer is one daemon, but a lock belongs to a session: O5) |
| NETCONF `<commit>`, `<discard-changes>`, `<copy-config>` | request to `cfg` (`op: commit` ...) |
| gNMI `Get` type `CONFIG` (§3.3.1) | `get` in `cfg/running` |
| gNMI `Get` type `STATE` / `OPERATIONAL` | `get` in `oper` |
| gNMI `Get` without type: all three | both instances, merged by `gnmid` |
| gNMI `Set` (delete, replace, update; one transaction, §3.4.3) | request `set` carrying the whole `SetRequest`; the command provider applies it as one `Datastores` transaction on `cfg/running` (gNMI has no candidate) |
| gNMI `Set` with a CLI origin (§2.7.1) | request to the command provider with the CLI text |
| gNMI / NETCONF `Subscribe` / notifications | `subscribe` in `cfg` and/or `oper` (one per instance) |
| CLI command | request to the command provider |

gNMI's `origin` (which schema) is **not** the same thing as the hub's `instance`: it selects
a schema view and is handled inside `gnmid`; the hub sees the instance and the YANG path.

## 6. Redundancy (restated, not decided)

The hub is a redundant pair, one active and one standby; peers have a list of hub addresses
and reconnect to the other. What differs by instance kind
([ipc-design.md](ipc-design.md), "Redundancy"):

- `ydb` instances are **soft state**: providers own the data, so after a switch they
  reconnect, claim again and publish again.
- `yangdb` instances are **hard state**: configuration has no provider that can refill it, so
  `cfg` is persisted and must reach the standby (log shipping or a shared store) before the
  standby may become active.
- Open: how the active hub is chosen (a lock, a lease), whether `Peer` re-claims and
  re-subscribes automatically after a reconnect (today it does not), and what a request in
  flight does at a switch (it is answered `connection_lost`).

## 7. Decisions asked of the owner

| # | Question | Recommendation |
|---|---|---|
| D1 | Instance addressing | **B**: fields `instance` + `datastore` on the wire, path stays the YANG path (5.2) |
| D2 | Where operational data lives | a separate `ydb` instance `oper`, written by providers (applied config and state); not computed by the hub |
| D3 | Route for `set` | request to a command provider (4.3 route 1), same for NETCONF, gNMI and CLI |
| D4 | The reading of "netconfd, gnmid as hub active/standby" | the hub is a pair, the daemons are peers (section 1) |

## Remaining work

Everything below is open; the section is the list for this document.

- **O1 `yangdb` instance in the hub:** kind `yangdb` is refused at start today. Needs the
  `datastore` field, writes validated by the schema (`invalid`), the datastore operations as
  requests, persistence, and a way to load YANG modules into an instance (hub option).
- **O2 Command provider:** the command set (names, paths, payloads), how `SetRequest` is carried
  (one request with the delete/replace/update lists), and the HAL request interface. No design yet.
- **O3 Apply semantics:** NETCONF `<commit>` and gNMI `Set` return when `cfg` is updated, not
  when feature daemons applied it. Options: leave as is and show the result in `oper`; or a
  prepare/apply phase with the daemons (more like a transaction, much more work). NETCONF
  confirmed commit (RFC 6241 §8.4) is not read and needs a decision.
- **O4 Operational view:** whether `netconfd`/`gnmid` merge `cfg/running` and `oper` for `<get>`
  and for gNMI `Get` without type, and the origin annotation (RFC 8342 §5.3, `ietf-origin`;
  only skimmed).
- **O5 Lock owner:** a lock belongs to a NETCONF session, a peer is a daemon with many
  sessions. The request must carry a session id that the hub treats as the lock owner and
  releases when the peer is lost.
- **O6 Authorization:** who may claim which paths, write `cfg`, send which commands; `unauthorized`
  exists in the handshake errors but nothing issues it.
- **O7 Text form of an address** (`instance[/datastore]:path`) and `ydb peer -D`.
- **O8 Redundancy:** section 6.
- **O9 Standards not read:** gNMI §3.5 (Subscribe), the gNMI extensions document (commit
  confirmed) and path conventions, `union_replace`; RFC 8526 (NETCONF NMDA), RFC 8527
  (RESTCONF NMDA), RFC 6241 beyond §7.5 and §8.3.1; RFC 8342 §5.3 only skimmed.
- **O10 Daemons:** `netconfd` and `gnmid` do not exist; their language, protocol libraries
  and session handling are not chosen.
- **O11 Language rule:** `docs/*.md` written before 2026-12-11 are not yet in Simplified
  Technical English (AGENTS.md rule). Convert each file when it is next edited.
