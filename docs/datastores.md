# Datastores of the hub

Status: the hub and its datastores are built. The map of the protocol operations (section 3) is a
proposal.

This document describes the datastores of the hub. The structure of the whole stack is in
[architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of
ydb-stack.

## 1. What gNMI, NETCONF and RESTCONF do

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

## 2. The datastore and its settings

The hub has one concept for a store of data: the datastore. A message selects it with the
field `datastore`. The path is the plain YANG path. This follows both standards: the field
plays the role of the NETCONF datastore parameter and, for gNMI, of the `origin` (section 1).

```yaml
type: request
op: edit
datastore: operational
edits:
  - {edit: merge, path: "/interfaces/interface[name=eth0]/oper-status", payload: up}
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

### 2.1 Write permission

The write permission says who can change the content. In an `owner` datastore, only the peer
that owns a path writes it: the program that makes the data. In an `any` datastore, each
permitted peer writes: the user or the client that manages the device.

| | `owner` | `any` |
|---|---|---|
| Who writes | the owner of the path, by an owner registration | each permitted peer |
| Conflicts | owner registration and priority | lock |
| Change | `edit`: all changes apply or none | `edit`: all changes apply or none |
| Check | `syntax` (the default) | `full` YANG validation (the default) |
| Writer lost | the data is marked stale or removed (`on_lost`) | nothing happens, the data stays |
| Saved to disk | by setting `persist` | by setting `persist` |
| Standby copy | no. Providers write again after a switch. | yes, when saved |

A `call` goes to a datastore and a path. In an `owner` datastore, the hub sends it to the peer
that owns the path, with the deadline and the errors `no_owner`, `owner_lost` and `timeout`.
Operations such as
`commit` or `lock` of an `any` datastore are answered by the hub itself.

Example. `operational` is `owner`. The interface daemon registers as owner of
`/interfaces/interface[name=eth0]/state` and writes `oper-status: up`. `netconfd` cannot write
there. If the daemon stops, the value is marked stale. `running` is `any`. A NETCONF user
writes `enabled: false` with `edit-config`. If user A holds the lock, user B cannot write. If
validation fails, nothing changes. The device keeps `running` after a restart, so it is saved.

## 3. How the protocol operations map (proposal)

The datastore names are examples.

| Client operation | Hub operation |
|---|---|
| NETCONF `<get-config>` with source `running`, `candidate` or `startup` | `get` in that datastore. The subtree filter becomes paths. |
| NETCONF `<get>` (configuration and state, RFC 6241) | `get` in `running` and in `operational`. `netconfd` merges them. |
| NETCONF `<get-data>` with `operational` | `get` in `operational` (RFC 8526 is not read) |
| NETCONF `<edit-config>` with target `running` or `candidate` | `edit` of that datastore. A validation error becomes an `rpc-error`. |
| NETCONF `<lock>`, `<unlock>` | `lock`, `unlock`. The NETCONF session owns the lock (O3). Partial lock is not built. |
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
| RESTCONF event stream (§6) | `register` as a subscriber. `restconfd` sends Server-Sent Events. |
| gNMI `Subscribe` and NETCONF notifications | `register` as a subscriber in the needed datastores |
| CLI command | `edit`, `get` or `call`, as above |

The gNMI `origin` and the hub `datastore` are different things. The `origin` selects a schema
view, and `gnmid` handles it. The hub sees only the datastore and the YANG path.

## 4. One schema for configuration and state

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

## Remaining work

Everything below is open.

- O1: datastore operations in the hub. `lock`, `unlock`, `commit`, `discard` and `validate`
  are built. `copy` and `union_replace` are not.
- O2: `operational` write path. It needs a light write path without transactions and without
  semantic checks. We did not measure the cost of frequent state writes.
- O3: lock owner. A NETCONF session owns a lock, but a peer is a daemon with many sessions.
  The request must carry a session id.
- O4: a text form for a datastore and a path (for example `running:/interfaces`).
- O5: standards not read: gNMI §3.5 (Subscribe), the gNMI extensions document, RFC 8526,
  RFC 8527, RFC 6241 except the sections that the design documents name, RFC 8342 §7 except
  the `origin` annotation.
- O6: a message that lists the datastores with their settings, like gNMI `Capabilities`.
  The `welcome` message has the list today. The owner chose to decide later.
- O7: RESTCONF. The entity-tag of the datastore (RFC 8040 §3.4.1.2) can use the version of
  the hub and the `if_version` of an `edit` ([ipc-design.md](ipc-design.md), "Versions").
  `restconfd` must add the encoding to the tag. A plain `PATCH` must not create its target
  (§4.6), and `merge` of the hub creates it. `restconfd` must also give the YANG library
  (§1.3). `restconfd` is a separate daemon here (proposal). Not read: §3.5 to §3.8 except
  §3.5.2 and §3.5.3, §5, §7 to §12, RFC 8072 (YANG Patch).
