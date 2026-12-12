# Protocol mapping: NETCONF messages and hub messages

Status: proposal (2026-12-11). Part of [architecture.md](architecture.md).

This document shows what `netconfd` receives from a NETCONF client, what it sends to the hub,
and what it returns. The NETCONF examples follow RFC 6241. The hub messages mix two kinds:

- Built: the messages `request`, `reply` and `notify`, the operations `subscribe` and `call`,
  and their fields ([ipc-design.md](ipc-design.md), "Structure").
- Proposed: the datastore `cmd`, the path `/cmd/set` and the payload of a `set` call. The field `datastore` exists, but only for `owner` datastores without a schema. These are marked `# proposed` in the samples.

The gNMI mapping has no samples yet (O3).

## 1. The data in the samples

The samples use the module `ietf-interfaces` (RFC 8343). An `interface` entry has the keys and
leaves that follow.

| Leaf | Kind | Note |
|---|---|---|
| `name` | config, key | |
| `type` | config | an identity, for example `ianaift:ethernetCsmacd` |
| `enabled` | config | |
| `oper-status` | state | |

RFC 8343 has no `mtu` leaf. The `mtu` leaf belongs to `ietf-ip` (RFC 8344). It is in the presence
container `ipv4` of the interface: `/interfaces/interface[name=eth0]/ietf-ip:ipv4/mtu` (`uint16`).
The leaves `enabled` and `oper-status` are direct children of `interface`. The model has no
`config` or `state` container. The modules are in `docs/standards/yang/`, and a test makes sure
that the samples of this document are valid data (`ydb/tests/standard_modules.rs`).

The datastores are `running`, `candidate`, `startup` and
`operational` ([architecture.md](architecture.md), section 5.4).

## 2. `<get-config>`: read the running configuration

NETCONF request. The filter selects one list entry. The leaf `<name>` is a content match node
(RFC 6241 §6.2.5). The reply contains the whole entry (RFC 6241 §6.4.5).

```xml
<rpc message-id="101" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">
  <get-config>
    <source><running/></source>
    <filter type="subtree">
      <interfaces xmlns="urn:ietf:params:xml:ns:yang:ietf-interfaces">
        <interface><name>eth0</name></interface>
      </interfaces>
    </filter>
  </get-config>
</rpc>
```

`netconfd` reads with the message `get` of the hub (`Peer::get`). The answer is the content at a
path, without a filter: `netconfd` applies the NETCONF filter itself. It also lists the stale
paths.

```yaml
type: request
id: 5
op: subscribe
datastore: running                         # proposed (any, schema)
path: /interfaces/interface[name=eth0]
```

The hub sends three messages. Each message travels in its own frame.

```yaml
type: reply
id: 5
status: ok
```
```yaml
type: notify
sub: 5
kind: change
datastore: running                         # proposed
path: /interfaces/interface[name=eth0]
payload:
  name: eth0
  type: iana-if-type:ethernetCsmacd
  enabled: "true"
```
```yaml
type: notify
sub: 5
kind: synced
```

`netconfd` writes the XML reply from the payload. Each scalar is text. The schema gives the type.

```xml
<rpc-reply message-id="101" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">
  <data>
    <interfaces xmlns="urn:ietf:params:xml:ns:yang:ietf-interfaces">
      <interface>
        <name>eth0</name>
        <type xmlns:ianaift="urn:ietf:params:xml:ns:yang:iana-if-type">ianaift:ethernetCsmacd</type>
        <enabled>true</enabled>
      </interface>
    </interfaces>
  </data>
</rpc-reply>
```

## 3. `<get>`: read configuration and state

RFC 6241 defines `<get>` as configuration plus state. `netconfd` makes two subscriptions for
the same path. Only the datastore differs. It merges the two payloads.

```yaml
type: request
id: 6
op: subscribe
datastore: running                         # proposed (any, schema)
path: /interfaces/interface[name=eth0]
```
```yaml
type: request
id: 7
op: subscribe
datastore: operational                     # proposed (schema)
path: /interfaces/interface[name=eth0]
```

The second subscription returns, for example, `oper-status: up`. A provider wrote it. If the
provider stopped, the hub sends a `stale` notification for the path. `netconfd` must decide what to
return then (O6).

## 4. `<edit-config>`: change the running configuration

NETCONF request. The default operation is `merge` (RFC 6241 §7.2).

```xml
<rpc message-id="102" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">
  <edit-config>
    <target><running/></target>
    <config>
      <interfaces xmlns="urn:ietf:params:xml:ns:yang:ietf-interfaces">
        <interface><name>eth0</name><enabled>false</enabled></interface>
      </interfaces>
    </config>
  </edit-config>
</rpc>
```

`netconfd` does not write the data. It sends a `call` to the command provider. The fields
`type`, `id`, `op`, `datastore`, `path`, `timeout_ms` and `payload` are built. The content of the
payload and the path `/cmd/set` are proposed (O1).

```yaml
type: request
id: 12
op: call
datastore: cmd                             # owner, no schema
path: /cmd/set                             # proposed
timeout_ms: 5000
payload:                                   # proposed
  datastore: running
  operations:
    - op: merge
      path: /interfaces/interface[name=eth0]
      value: {enabled: "false"}
```

The hub adds `from` (the peer id of `netconfd`) and sends the call to the owner of
`/cmd/set`. The command provider validates the change and writes it to `running` in one
transaction. Then it answers.

```yaml
type: reply
to: netconfd.4f2a
id: 12
status: ok
```

```xml
<rpc-reply message-id="102" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0"><ok/></rpc-reply>
```

`<ok/>` means that `running` has the new value. It does not mean that the system applied it.
The result of the application appears in `operational` later (architecture.md, section 4.2).

## 5. Errors

The hub reports an error with `status: error`, a `code` and a `message`. `netconfd` writes an
`<rpc-error>`. The standards define the `error-tag` and the `error-app-tag` for the YANG
errors.

| Failure | `error-tag` | `error-app-tag` | Source |
|---|---|---|---|
| A leaf value breaks a type (`range`, `length`, `pattern`) | `invalid-value` | the tag of the constraint, if it has one | RFC 7950 §8, near the text "MUST reply with an invalid-value" |
| `unique` is broken | `operation-failed` | `data-not-unique` | RFC 7950 §15.1 |
| `max-elements` is broken | `operation-failed` | `too-many-elements` | RFC 7950 §15.2 |
| `min-elements` is broken | `operation-failed` | `too-few-elements` | RFC 7950 §15.3 |
| `must` is broken | `operation-failed` | `must-violation`, or the tag of the statement | RFC 7950 §15.4 |
| A `leafref` or `instance-identifier` points to a missing node | `data-missing` | `instance-required` | RFC 7950 §15.5 |
| Another session holds a lock | `lock-denied` | none | RFC 6241 §7.5 |
| The hub sends `timeout`, `owner_lost`, `no_owner` or `busy` | `operation-failed` | none | proposal, no standard defines it |

Example. The command provider refuses a value that is outside the range of its type.

```yaml
type: reply
to: netconfd.4f2a
id: 12
status: error
code: invalid
message: "value 70000 is not in the range 0..65535"
```

`netconfd` writes the reply that follows. The element names come from RFC 6241 §4.3 and
Appendix A. The sample `error-path` follows the style of RFC 6241.

```xml
<rpc-reply message-id="102" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">
  <rpc-error>
    <error-type>application</error-type>
    <error-tag>invalid-value</error-tag>
    <error-severity>error</error-severity>
    <error-path xmlns:if="urn:ietf:params:xml:ns:yang:ietf-interfaces">
      /if:interfaces/if:interface[if:name="eth0"]/if:enabled
    </error-path>
    <error-message xml:lang="en">value 70000 is not in the range 0..65535</error-message>
  </rpc-error>
</rpc-reply>
```

The wire `reply` has no place for `error-app-tag`, `error-path` and the `error-info` of
`unique`. The code `invalid` alone does not select between `invalid-value`, `operation-failed`
and `data-missing`. The message needs more fields (O2).

## Remaining work

- O1: the command provider. The path `/cmd/set`, the datastore `cmd` and the payload of a `set`
  call are not defined. The name of the datastore and the form of `operations` need a
  decision ([architecture.md](architecture.md), O2).
- O2: error fields on the wire. The `reply` needs `error-tag`, `error-app-tag`,
  `error-path` and `error-info`, or one code for each case. The hub has only the codes of
  [ipc-design.md](ipc-design.md).
- O3: gNMI samples (`Get`, `Set`, `Subscribe`) are not written. The gNMI specification sections
  3.5 (Subscribe) and the extensions are not read.
- O4: `<lock>`, `<unlock>`, `<commit>`, `<discard-changes>` and `<copy-config>` have no
  samples. The session id of the lock owner is open ([architecture.md](architecture.md), O5).
- O5: the subtree filter. The samples show a content match on a key. The other filter forms
  (selection nodes, several subtrees, RFC 6241 §6.2 to §6.4) are not mapped to paths. XPath
  filters (RFC 6241 §8.9.2) are not mapped.
- O6: `netconfd` must define what `<get>` returns for stale data.
- O7: done. The modules `ietf-interfaces`, `ietf-ip` and `iana-if-type` are in `docs/standards/yang/`. The
  tests load them and check the data of the samples. The XML of the samples is not checked.
- O8: the RFC 6241 sections not read: §7.2 is read now, §7.5 beyond what the
  lock tag needs, and all of §8.
- O9: `Yangdb::apply` has the operations `merge`, `replace`, `create`, `delete`, `remove` and `none`
  ([yangdb-apply-design.md](yangdb-apply-design.md)). The conversion of the NETCONF `<config>`
  tree and of the gNMI `SetRequest` into a list of `Edit` is not built, because `netconfd` and
  `gnmid` do not exist. The request `set` of section 4 is still a proposal.
