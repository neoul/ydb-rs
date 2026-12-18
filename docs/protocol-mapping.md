# Protocol mapping: NETCONF messages and hub messages

Status: proposal (2026-12-11). Part of [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack.

This document shows what `netconfd` receives from a NETCONF client, what it sends to the hub,
and what it returns. The NETCONF examples follow RFC 6241. The hub messages are those of [ipc-design.md](ipc-design.md) ("Structure"). The hub has the
operations and the datastores of the samples.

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
`config` or `state` container. The modules are in `docs/yang/`, and a test makes sure
that the samples of this document are valid data (`ydb/tests/standard_modules.rs`).

The samples use the datastores `running` and `operational`
([datastores.md](datastores.md), section 2).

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
op: get
datastore: running
path: /interfaces/interface[name=eth0]
```

```yaml
type: reply
id: 5
status: ok
payload:
  name: eth0
  type: iana-if-type:ethernetCsmacd
  enabled: "true"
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

RFC 6241 defines `<get>` as configuration plus state. `netconfd` sends two `get` requests for
the same path. Only the datastore differs. It merges the two payloads.

```yaml
type: request
id: 6
op: get
datastore: running
path: /interfaces/interface[name=eth0]
```
```yaml
type: request
id: 7
op: get
datastore: operational
path: /interfaces/interface[name=eth0]
```

The second reply has, for example, `oper-status: up`. A provider wrote it. If the provider
stopped, the reply lists the path in `stale`. `netconfd` must decide what to return then (O6).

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

`netconfd` writes the datastore with one `edit`. All entries apply, or none.

```yaml
type: request
id: 12
op: edit
datastore: running
edits:
  - edit: merge
    path: /interfaces/interface[name=eth0]
    payload: {enabled: "false"}
```

```yaml
type: reply
id: 12
status: ok
```

```xml
<rpc-reply message-id="102" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0"><ok/></rpc-reply>
```

`<ok/>` means that `running` has the new value. It does not mean that the system applied it
([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack, O2).

## 5. Errors

The hub reports an error with `status: error`. `netconfd` writes an `<rpc-error>`. The codes,
the tags and the table of YANG failures are in [errors.md](errors.md).

Example. The hub refuses a value that is outside the range of its type.

```yaml
type: reply
id: 12
status: error
code: invalid
layer: schema
error_tag: invalid-value
error_path: /interfaces/interface[name=eth0]/ietf-ip:ipv4/mtu
message: "`70000` is out of range for uint16"
```

`netconfd` writes the reply that follows. The element names come from RFC 6241 §4.3 and
Appendix A. The sample `error-path` follows the style of RFC 6241.

```xml
<rpc-reply message-id="102" xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">
  <rpc-error>
    <error-type>application</error-type>
    <error-tag>invalid-value</error-tag>
    <error-severity>error</error-severity>
    <error-path xmlns:if="urn:ietf:params:xml:ns:yang:ietf-interfaces"
                xmlns:ip="urn:ietf:params:xml:ns:yang:ietf-ip">
      /if:interfaces/if:interface[if:name="eth0"]/ip:ipv4/ip:mtu
    </error-path>
    <error-message xml:lang="en">`70000` is out of range for uint16</error-message>
  </rpc-error>
</rpc-reply>
```

The `error_path` of the hub has the `/` form. `netconfd` changes it to XPath with namespaces.

## 6. XPath filter (RFC 6241 §8.9)

The `:xpath` capability is optional (`urn:ietf:params:netconf:capability:xpath:1.0`). It lets
`<get>` and `<get-config>` take `<filter type="xpath" select="...">`.

| Rule of §8.9 | State in ydb-rs |
|---|---|
| The expression is XPath 1.0, with the core functions and those of the data model | The interpreter is built ([xpath-design.md](xpath-design.md)) |
| The root node can have several element children. The context node is the root. | `SchemaSet::xpath` takes `Path::root()` as the context |
| The namespace declarations on `<filter>` give the prefixes | Not built. `SchemaSet::xpath` takes the prefixes of one YANG module. |
| A result that is not a node set is an `invalid-value` error | The result tells its kind (`XValue`). `netconfd` makes the error. |
| The reply holds each selected subtree, its ancestors and the list keys, with no data twice | Not built. `SchemaSet::xpath` gives only the paths. |

`netconfd` can do the filter without a change of the hub. It reads the datastore with `get` and
evaluates the expression with its own schema. The whole datastore must then fit in one message
of at most 32 MiB. For `<get>`, it merges `running` and `operational` first (section 3).

## Remaining work

- `netconfd` must make the XPath form of `error_path` ([errors.md](errors.md)).
- O3: gNMI samples (`Get`, `Set`, `Subscribe`) are not written. The gNMI specification sections
  3.5 (Subscribe) and the extensions are not read.
- O4: `<lock>`, `<unlock>`, `<commit>`, `<discard-changes>`, `<validate>` and `<copy-config>`
  have no samples. The session id of the lock owner is open ([datastores.md](datastores.md),
  O3).
- O5: the subtree filter. The samples show a content match on a key. The other filter forms
  (selection nodes, several subtrees, RFC 6241 §6.2 to §6.4) are not mapped to paths.
- O6: `netconfd` must define what `<get>` returns for stale data.
- O8: RFC 6241 §8 is not read, except §8.3, §8.6 and §8.9.
- O9: `Yangdb::apply` has the operations `merge`, `replace`, `create`, `delete`, `remove` and `none`
  ([yangdb-apply-design.md](yangdb-apply-design.md)). The conversion of the NETCONF `<config>`
  tree and of the gNMI `SetRequest` into a list of `Edit` is not built, because `netconfd` and
  `gnmid` do not exist.
- The XML of the samples is not checked.
- XPath filter: the namespace prefixes and the reply tree of section 6. RFC 8526 `get-data`,
  which has its own XPath filter, is not read.
