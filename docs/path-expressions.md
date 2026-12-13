# Path expressions: NETCONF, RESTCONF, gNMI and ydb-rs

This document tells how each protocol names a node in a data tree. `netconfd`, `gnmid` and a
RESTCONF server must change these forms into hub paths. The last two sections compare them
with the paths of ydb-rs.

Read for this document: RFC 6241 §4.3, §6 and §8.9. RFC 7950 §6.4.1 and §9.13. RFC 7951 §6.11.
RFC 8040 §3.5.3, §3.6 and §4.8.4. The gNMI specification 0.10.0, §2.2.2 and §2.4, and the gNMI
path conventions 0.4.0. The files are in [standards/](standards/README.md). Not read: RFC 8072
(YANG Patch), RFC 8526 and RFC 8527 (NMDA for NETCONF and RESTCONF).

## 1. The same node in each form

The `mtu` of the interface `ge-0/0/1`:

| Form | Text |
|---|---|
| NETCONF XPath | `/if:interfaces/if:interface[if:name='ge-0/0/1']/ip:ipv4/ip:mtu` |
| instance-identifier in JSON | `/ietf-interfaces:interfaces/interface[name='ge-0/0/1']/ietf-ip:ipv4/mtu` |
| RESTCONF URI | `/restconf/data/ietf-interfaces:interfaces/interface=ge-0%2F0%2F1/ietf-ip:ipv4/mtu` |
| gNMI (text for people) | `/interfaces/interface[name=ge-0/0/1]/ipv4/mtu` |
| ydb path | `/interfaces/interface[name=ge-0/0/1]/ietf-ip:ipv4/mtu` |

## 2. NETCONF

NETCONF has no path for reading or writing data. A request holds XML elements.

| Use | Form |
|---|---|
| `<edit-config>` | a tree of XML elements. The attribute `operation` marks a node (RFC 6241 §7.2). |
| subtree filter of `<get>` and `<get-config>` | a tree of XML elements (§6). It is mandatory. |
| XPath filter (`:xpath`) | an XPath 1.0 expression in `select` (§8.9). It is optional. |
| `<error-path>` of `<rpc-error>` | an absolute XPath (§4.3) |
| a leaf of type `instance-identifier` | a subset of abbreviated XPath (RFC 7950 §9.13) |

**Subtree filter.** An empty element selects a subtree. An element with text selects the
entries that have that value (a content match). The content matches of one level must all be
true (§6.2.5). An element without a namespace matches each namespace (§6.2.1).

**XPath.** The prefixes come from the XML namespace declarations in scope on the element that
holds the expression. The context node is the root. The result of a filter must be a node set,
and the reply holds the ancestors and the list keys of each result (§8.9).

**instance-identifier.** Each name has a prefix. A predicate tests a key, the value of a
leaf-list entry (`[.='x']`) or the position in a list without keys (`[3]`). A list with two
keys has two predicates, and each key must have one. JSON uses the module name as the prefix,
and only where the module differs from the module of the parent (RFC 7951 §6.11).

## 3. RESTCONF

A data resource is a URI: `{+restconf}/data/` and a path (RFC 8040 §3.5.3).

| Item | Rule |
|---|---|
| node | `[module:]name`. The module name is there at the top level and where the module differs from the parent. |
| list entry | `name=value`. The name of the key is not written. |
| several keys | `name=v1,v2`, in the order of the `key` statement. All keys must be there. |
| leaf-list entry | `name=value` |
| reserved characters in a value | percent-encoded. `/` is `%2F` and `,` is `%2C`. |
| operation | `POST {+restconf}/operations/module:rpc`, or the path of the node and then the action (§3.6) |

XPath is used only in the `filter` parameter of an event stream (§4.8.4). There the prefix is
the YANG module name.

## 4. gNMI

A `Path` is a message, not a string (gNMI specification §2.2.2).

| Field | Content |
|---|---|
| `origin` | names the schema of the path |
| `elem` | the elements from the root. Each has a `name` and a map `key` of key name to value. |
| `target` | names the device. It is only in `prefix`. |

- Each value of a key is a string. The order of the keys has no meaning.
- The root is an empty list of elements.
- The path of a request is `prefix` and `path` together (§2.4).
- A read includes all nodes below the path.
- Wildcards: the name `*` is one level, and the name `...` is any number of levels. A key value
  `*` matches all entries. A list without its key also matches all entries.
- A text form such as `/a/b[name=x]` is for people. The path conventions give no rule to quote
  or escape it.
- gNMI does not use XPath. `...` has the meaning of `//` in XPath.

## 5. ydb-rs today

| | ydb path (the library) | hub path (`get`, `edit`, `claim`, `subscribe`) |
|---|---|---|
| form | `/a/b` or `.a.b` | `/a/b` |
| list entry | `[name=x]`, `[name='x']` | the same |
| several keys | `[a=1][b=2]` or `[a=1,b=2]` | the same (not tested) |
| leaf-list value | `[.=v]` | the same (not tested) |
| `/` in a key value | works in `[...]`, or as `\/` | **does not work** |
| wildcard | `[k=*]`, `.a[]`, `..` in a query | `*` and `**` in `subscribe` only |
| XPath | no. `SchemaSet::xpath` is a separate function. | no |

The hub splits a path at each `/` before the ydb path parser sees it, and it compares claims and
subscriptions by the text. [ipc-design.md](ipc-design.md) ("Remaining work") gives the results.

## 6. What the daemons need (proposal)

The daemons change the form of their protocol into one canonical hub path:

1. The module name is there at the top level and where the module changes (as RFC 7951 does).
2. A list entry is `[key=value]` for each key, in the order of the `key` statement.
3. A value that has `/`, `[`, `]`, `,` or a quote is quoted. `/` in a quoted value does not
   end a segment.

The hub makes the same form of each path that it receives, so two spellings of one node are
equal.

| From | To the canonical path |
|---|---|
| NETCONF XML tree or subtree filter | walk the elements. The key leaves give the predicates. The namespace gives the module. |
| XPath | `netconfd` evaluates it on the data, and each result has a canonical path |
| RESTCONF URI | decode the percent codes. The schema gives the key names. |
| gNMI `Path` | join `prefix` and `path`. Sort the keys into the schema order. Change `...` into `**`. |

## Open items

- The canonical form is not built. The owner has not approved it.
- A datastore without a schema has no key order and no module names.
- The gNMI wildcard in a key value has no hub form.
- A list without keys: only XPath has a form, a position.
- RESTCONF is not in [architecture.md](architecture.md). No RESTCONF server is planned.
