# The edit tree: from the NETCONF `<config>` to a list of `Edit`

Status: built (2026-12-20). The open items are in "Remaining work".

`netconfd` gets `<edit-config>` with a `<config>` element. An element in `<config>` can have
the NETCONF attribute `operation`. The hub takes an `edit` with a list of entries
([ipc-design.md](ipc-design.md), "`edit`"). This document defines how ydb reads `<config>`
into a `Node` and how it makes the list of `Edit` from that node.

The protocol daemons use the same order of steps (owner, 2026-12-20):

```
protocol message -> ydb Node -> hub request -> ydb data -> ydb Node -> protocol message
```

`<get-config>` already follows it. This document adds the step from XML to the list of `Edit`.

## What the standards say

Read for this document: RFC 6241 §7.2, RFC 7952 §1, §3, §4 and §5. Not read: RFC 7950 §7.8.6
again (the `insert` attributes, see "Remaining work").

- An element in `<config>` can have the attribute `operation` in the NETCONF namespace. The
  attribute names the point of the operation. It can be on many elements (RFC 6241 §7.2).
- The values are `merge`, `replace`, `create`, `delete` and `remove`. Without the attribute, the
  operation of the element is the `default-operation` of the request: `merge`, `replace` or
  `none`. The default is `merge` (§7.2).
- With `none`, the data without an `operation` attribute does not change. If that data has no
  node in the datastore, the error is `data-missing` (§7.2).
- If two operations apply to the same node, the result is not defined (§7.2).
- RFC 7952 §1 gives the attributes of `<edit-config>` as an example of annotations in the form
  of XML attributes. RFC 7952 §4 says that a server can use an annotation that is a part of a
  protocol capability.

## Approaches

| | Approach | Result |
|---|---|---|
| A | `netconfd` finds the `operation` attributes with its own XML parser and calls `from_xml` for each point | No change of ydb. But `netconfd` must copy the namespace declarations of the ancestors to each point, and it must make the key values of the paths canonical itself. |
| B | A new function of ydb reads the attributes and gives the list of `Edit` in one step | One step. But the XML reader and the NETCONF rules are in one function. |
| **C (owner, 2026-12-20)** | The XML decoder of ydb reads `operation` as an annotation into the `Node` (`@`). A second function makes the list of `Edit` from that node. | The decoder already reads annotations, namespaces and keys. The node is the common form of the protocol daemons. `from_xml` has no user other than the tests, so the change breaks nothing. |

## Design

### The annotation `ietf-netconf:operation`

- The XML decoder of the edit tree knows the annotation `ietf-netconf:operation`. Its
  namespace is `urn:ietf:params:xml:ns:netconf:base:1.0`. Its values are those of the typedef
  `edit-operation-type` of `ietf-netconf`: `merge`, `replace`, `create`, `delete`, `remove`.
- The module `ietf-netconf` does not have to be loaded. No module declares this annotation
  with `md:annotation`, so the decoder knows it by itself.
- Only the decoder of the edit tree knows it. `SchemaSet::from_xml` and `Ydb::decode_xml`
  refuse it as now. So the attribute never goes into stored data.
- Another attribute in the NETCONF namespace gives `UnknownAttribute`. A value that is not one
  of the five gives `BadAttribute`.
- The attributes `insert`, `key` and `value` (namespace `urn:ietf:params:xml:ns:yang:1`,
  RFC 7950 §7.8.6) give `UnknownAttribute` with the message "`insert` is not supported".

### The functions

```rust
impl SchemaSet {
    /// Reads the children of `<config>`: the edit tree. An element with `operation` carries
    /// `ietf-netconf:operation` in its annotations (`@`).
    pub fn edit_tree_from_xml(&self, xml: &str) -> Result<Node>;

    /// The edits of an edit tree. `default` is the `default-operation`: `Merge`, `Replace`
    /// or `None`.
    pub fn edits_from_tree(&self, tree: &Node, default: EditOp) -> Result<Vec<Edit>>;
}
```

The code goes into `ydb/src/schema/`. So it moves with `SchemaSet` when the crate `ydb-schema`
is made ([crates-design.md](crates-design.md)).

### The rules of `edits_from_tree`

1. A node with the annotation is a point. Each point gives one `Edit` at its path, with the
   operation of the annotation.
2. The payload of `merge`, `replace` and `create` is the subtree of the point. The points
   below it are taken out of the subtree, and so is the annotation `ietf-netconf:operation`.
   Other annotations stay. The payload is YAML text, as the hub `edit` takes it. A point on a
   leaf or on a leaf-list value has a scalar payload, which cannot carry an annotation. So
   another annotation beside `operation` there gives `InvalidValue` (my call, O5).
3. `delete` and `remove` have no payload. A point below a `delete` or a `remove` point gives
   `InvalidValue`, because RFC 6241 §7.2 does not define the result. (My call.)
4. A point on a key leaf of a list gives `InvalidValue`, because the key names the entry.
   (My call.)
5. The rest of the tree follows `default`:
   - `Merge` or `Replace`: one `Edit` at `/` with the rest of the tree. `Replace` at `/`
     replaces the whole datastore ([yangdb-apply-design.md](yangdb-apply-design.md)). An empty
     rest with `Merge` gives no `Edit`.
   - `None`: the nodes of the rest must exist. Each node of the rest that has no child in the
     rest gives an `Edit` `None` at its path. The keys of a list entry do not count as its
     children. For example, the parent of a `delete` point gives a `None` edit. A container
     without `presence` gives no `None` edit, because it is not a stored node. It exists only
     through its children (RFC 7950 §7.5.1).
   - A container that is empty after its points are taken out is not sent. A presence
     container stays, also when it is empty, because it is data by itself.
6. The parent comes before the points below it. The `Edit` at `/` or the `None` edits come
   first. The entries of a list and the values of a leaf-list keep the order of the document.
   The children of a container or an entry are in the order of their names, because `Node`
   keeps a mapping sorted (my call). The edits of two different nodes do not depend on their
   order.
7. A list entry without one of its keys gives `InvalidValue` (RFC 6241 Appendix A
   `missing-element`). The path of a list entry has the key values of the entry
   (`/interfaces/interface[name=eth0]`). The path of a leaf-list value is `[.=value]`. A
   value has the form that the decoder gives: the prefix of an identityref or an
   instance-identifier is the module name (O6).

Example. With `default` `Merge`:

```xml
<interfaces xmlns="urn:ietf:params:xml:ns:yang:ietf-interfaces">
  <interface>
    <name>eth0</name><enabled>false</enabled>
    <description nc:operation="delete"/>
  </interface>
  <interface nc:operation="replace"><name>eth1</name><mtu>9000</mtu></interface>
</interfaces>
```

| # | `op` | `path` | `yaml` |
|---|---|---|---|
| 1 | `Merge` | `/` | `interfaces/interface` with `eth0`: `name`, `enabled` |
| 2 | `Delete` | `/interfaces/interface[name=eth0]/description` | |
| 3 | `Replace` | `/interfaces/interface[name=eth1]` | `{name: eth1, mtu: 9000}` |

### The hub entry `none`

The hub `edit` gets the entry `none`. It has no payload. It changes nothing. If the node does
not exist, the error is `missing` (`data-missing`). `Peer::edit` sends `EditOp::None` as this
entry. `ydbx` and the bindings have it too (built). The table of entries is in
[ipc-design.md](ipc-design.md). In an `owner` datastore, the peer must own the path of a `none`
entry, as for the other entries.

### Points below `replace`

RFC 6241 §7.2 judges `create` and `delete` against the datastore before the request. A `merge`
merges with the data at the same level in the datastore. The list of `Edit` has a `replace`
before the points below it (rule 6). If the hub applies the entries one after the other, the
`replace` deletes the old data first. Then a `delete` point gives `missing`, a `create` point
does not give `exists`, and a `merge` point loses the old data below it. This occurs with
`default` `Replace` and below a `replace` point.

| | Approach | Result |
|---|---|---|
| 1 | `edits_from_tree` refuses a `delete`, `create` or `merge` point below `replace` | Little code, but a correct request fails. |
| 2 | `netconfd` reads the datastore with its version, makes the result, and writes one `replace` with `if_version` | The hub does not change. But `netconfd` reads the whole datastore, and it tries again after each change of another peer. |
| **3 (owner, 2026-12-21)** | The hub `edit` has the option `before`: the hub judges each entry against the datastore before the `edit` | No read and no retry. The hub does it in one message. The hub `edit` gets a new option. |

`netconfd` sends the edits of `edits_from_tree` with `before`. The rules of `before` are in
[ipc-design.md](ipc-design.md), "`before`". `Peer::edit_with` sends it.

## Tests

Each rule gets a success case and a failure case. The tests are in `ydb/tests/edit_tree.rs` and,
for the hub entry, next to the tests of the hub `edit`.

- The decoder: an `operation` on a container, a list entry, a leaf and a leaf-list value. A
  bad value, another NETCONF attribute, and `insert`. `from_xml` still refuses `operation`.
- `edits_from_tree`: the example above, `default` `Replace`, `default` `None`, a point below a
  `delete`, a point on a key, the canonical key of an `identityref` key.
- The hub `none`: an existing node gives no change. A missing node gives `missing`. The whole
  `edit` then changes nothing.
- The hub `before`: a `delete`, a `create`, a `none` and a `merge` below a `replace`, with and
  without `before`. A peer without a connection refuses `before`.

## Remaining work

- O1: the attributes `insert`, `key` and `value` (RFC 7950 §7.8.6) are refused. The hub `edit`
  has no place for them. O7 of [yangdb-apply-design.md](yangdb-apply-design.md) (the copy of
  the tree for each `insert`) comes first.
- O2: the errors have no `error-info` (`bad-attribute`, `bad-element`, RFC 6241 Appendix A).
- O3: the JSON form of the edit tree (RFC 7952 §5.2, for RESTCONF) is not built.
- O4: `ydbx` and the bindings have no option `before`.
- O5: a point on a leaf or on a leaf-list value cannot have another annotation (rule 2). The
  hub `edit` has no place for the annotations of a scalar payload.
- O6: a key value in a path is not made canonical beyond the prefixes. A number with a
  leading zero (`007`) stays as it is written (RFC 7950 §9.2.2).
- O7: `Yangdb::apply` has no `before`. It applies the edits one after the other. So the edits
  of a `replace` with points below it give the result of the standard only through the hub.
- O8: below a `replace`, an entry of an `ordered-by user` list or leaf-list that is a point
  goes to the end. For example, the entries 1, 2 and 3 with a `merge` point on 2 give 1, 3, 2.
  The order of the document is lost. O1 (`insert`) and the order of the `replace` payload come
  together.
