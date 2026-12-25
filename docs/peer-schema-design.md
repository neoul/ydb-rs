# The part of a schema that the hub sends to a peer

Status: built. The owner chose the level (structure and types, 2026-12-15).

## Purpose

A peer keeps the data of a local subscription in a tree without a schema
([local-data-design.md](local-data-design.md)). While its connection is lost, a write goes
into that tree without a check, and the hub checks it when the peer
[connects again](reconnect-design.md). If the hub then refuses one value, all the writes of
that owner registration from the time without a connection are lost.

With the schema of the subscribed part, the peer refuses a wrong write when the program
makes it. The program gets the error at once, for that write only.

## Approaches

| | The peer gets | The peer can do | Result |
|---|---|---|---|
| YANG modules | the files of the hub | all checks | The owner did not accept it: each daemon would read YANG, and that is too heavy for IPC ([reconnect-design.md](reconnect-design.md)). |
| A | node kinds, list keys, `ordered-by` | merge lists by key | Small. The tags of a payload give this today. No check of a value. |
| **Chosen (owner)** B | A and the types | the `syntax` check of the hub | No XPath. The hub compiled the types, so the peer reads no YANG. |
| C | B and `must`, `when`, `leafref`, `unique` | the `full` check | Needs XPath in the peer and data outside the subscription. The result can differ from that of the hub. |

The hub has two levels of checks ([schema-datastore-design.md](schema-datastore-design.md)).
`syntax` examines these: unknown node, type, `range`, `length`,
`pattern`, and the keys of a list entry. Level B gives the peer all that `syntax` needs. So
for a datastore with `syntax`, the peer and the hub refuse the same writes.

## What the hub sends

The **schema subset** of a subscription is the part of the compiled schema that its pattern
can match. This document calls it the subset:

- the nodes from the root to the matched nodes, with name, module and kind only. A list on
  the way has its keys and its key leaves too, because a path with the keys of an entry
  needs their types.
- the matched nodes with all the nodes below them. A subscription gets the data below a
  node that it matches, with or without `**`.

A level of a pattern that is a name can also be the key of a list entry. So `/**/mtu`
matches each list entry with the key `mtu`, and the subset has those lists in full.

For each node of the subset:

| Kind | Fields |
|---|---|
| each | `name`, `module` (if not that of the parent), `kind`, `config`, `when` (a flag, no expression) |
| container | `presence` |
| list | `keys`, `ordered_by`, `min`, `max`, `unique` |
| leaf-list | `type`, `ordered_by`, `min`, `max`, and `repeats: true` if a value can be there more than one time |
| leaf | `type`, `mandatory` |
| choice, case | `mandatory` of a choice |

A type has its built-in base type and the restrictions of each level: `range`, `length`,
`pattern` (the text, with `invert-match`), `enum`, `bits`, `fraction-digits`, the members of
a `union`, and the `error-message` and `error-app-tag` texts. A field with its default value
is not in the subset (`config: true`, `ordered_by: system`, `min: 0`). Two types change:

- `identityref`: the hub sends each text that the leaf accepts (`identities`): the name
  alone, with its module, and with a prefix of its module. The peer gets no table of
  identities. So the message of its refusal is not that of the hub. The code, the tag and
  the path are the same.
- `leafref`: the hub sends the type of the leaf that the path points to (RFC 7950 §9.9: the
  value space is that of the leaf). The peer does not look for the instance.

Not sent: `must`, the expression of `when`, `default`, `description`, operations and
notifications. `mandatory`, `min`, `max` and `unique` are in the subset, but the peer does not
check them. They are for a later step ("Remaining work").

The format is YAML, as each other message. An example for the pattern `/ifs/**`:

```yaml
type: notify
reg: 2
kind: schema
digest: 5d41402abc4b2a76
nodes:
  - name: ifs
    module: example-if
    kind: container
    children:
      - name: if
        kind: list
        keys: [name]
        children:
          - {name: name, kind: leaf, type: {base: string, length: [[[1, 64]]]}}
          - {name: mtu, kind: leaf, type: {base: uint16, range: [[[68, 9000]]]}}
          - {name: mode, kind: leaf, type: {base: enumeration, enum: [access, trunk]}}
```

`range` and `length` are lists of levels, one for each `typedef` on the way to the built-in
type. A level is a list of pairs.

## When the hub sends it

- `register` has the field `schema`, for a subscriber. Its value is `true`, or the digest of
  the subset that the peer has. A local subscription of `Peer` sets it. The hub then sends a `notify` of the
  kind `schema` one time, after the reply and before the content of now.
- A datastore without a schema sends nothing. The tags of a payload stay as they are. They
  are the only source for such a datastore.
- `digest` is a hash of the text of the subset (FNV-1a, 64 bits, 16 hexadecimal digits). At a
  restore the peer sends the digest that it has. If the hub has the same one, its message
  has the digest and no `nodes`, and the peer keeps its subset.
- A subset that is larger than 1 MiB, or than `max_frame` of the connection, comes in parts.
  Each part is one `notify` of the kind `schema` with the digest of the whole subset. Each
  part but the last has the field `more: true`. The hub sends the parts one after the other,
  before the content of now. The parts go into the send queue of the connection in one step.
  If they are more than half of the queue (4 times `max_frame` of the hub), the hub sends no
  subset and the subscription works without one. So a large subset does not close the
  connection.
- The hub splits the subset between the children of a node. A part has each node above its
  children again, with the fields of that node. So each part is a subset that is right. A
  node without children is not split. If such a node is larger than `max_frame`, the hub
  sends no subset and the subscription works without one. A leaf with a large `enum` list
  or `identities` list can be such a node.
- The peer adds the children of each part to the node of the part before, if the two nodes
  have the same `name`, `module` and `kind`. After the last part it makes the digest of all
  the nodes. If this is not the digest of the messages, the peer drops the subset.
  `ydb/src/ipc/hub/split.rs` has the code of the hub and of the peer.
- No subset nests deeper than the reader of a peer takes (64 levels). A node of the schema is
  two levels of its subset, so a schema can have 28 containers, one in the other. The hub does
  not start with a deeper schema, and its error names the deepest node
  ([schema-datastore-design.md](schema-datastore-design.md)).
- Only a peer with `reconnect` asks for the subset. Another peer does not write without a
  connection.
- If no message `schema` comes before the end of the content of now, the peer drops the subset
  that it has. This is the case for a new hub without a schema.

## What the peer does with it

- The peer builds a schema from the subset of each local subscription
  (`SchemaSet::from_subset`). The check code is that of the hub.
- A write while the connection is lost is checked against the subset of the subscription that
  holds its path: unknown node, type, `range`, `length`, `pattern`, the keys of a list
  entry. The peer does the write with the code of the hub for a datastore with a schema
  (`edit_as_the_hub` in `ydb/src/ipc/hub/store.rs`). So `merge`, `create`, `replace`,
  `delete` and `remove` get the code, the tag, the path and the app-tag that the hub gives
  for the same write ([errors.md](errors.md)). The write is all or none.
- A module name in a pattern does not count for the subset, as for the data that the hub
  sends. The hub refuses a `register` with a wrong module name before it makes the subset
  ([ipc-design.md](ipc-design.md)).
- A write with a connection goes to the hub. The peer does not check it.
- Without a subset (no schema, a subset with a node that is too large, a subset that is too
  large for the send queue, or a subset that the peer cannot read),
  the values of a write are not checked. The peer does the write with the code of the hub
  for a datastore without a schema. So `exists`, `missing` and a wrong path get the code,
  the tag and the path of such a hub.

The hub checks all again at the restore. For a datastore with `validate: full`, the hub can
still refuse there what the peer accepted (`must`, `when`, `mandatory`, `unique`,
`min-elements`, `max-elements`, `leafref`).

## C library and packages

No function and no type changes. A write while the connection is lost can fail with the
codes of the hub for a wrong value.

## Size and time

Measured one time with a test build without optimization
(`ydb/tests/standard_modules.rs`), for the pattern `/**`:

| Modules | Size of the subset | Time |
|---|---|---|
| `ietf-interfaces` | 13.6 KB | 0.3 ms |
| `ietf-yang-library` | 14.9 KB | 0.4 ms |
| `ietf-ip` with `ietf-interfaces` | 35.3 KB | 0.6 ms |
| `iana-if-type` with `ietf-interfaces` | 78.9 KB | 9.4 ms |

The subset of `iana-if-type` is large because the leaf `type` has the texts of each identity
that it accepts.

## Tests

- The subset (`ydb/tests/schema_subset.rs`): each node kind and each type restriction, the
  patterns (with `**`, with `*`, a list in a list, a pattern that matches nothing), and a
  subset that is not right.
- The hub (`ydb/src/ipc/hub/tests.rs`): the message before the content, the digest, no
  message without the field or without a schema, a subset in parts, and a subset with a node
  that is too large.
- The peer with a hub of the test (`ydb/src/ipc/peer_tests.rs`): the field `schema` of each
  `register`, the check, the kept subset, the dropped subset, a subset that the peer cannot
  read, and parts with and without the right digest.
- The peer with a real hub (`ydb/tests/ipc_reconnect.rs`): one test writes 22 right and
  wrong values to the hub and then to the peer without a connection, and compares the
  results one by one. One test does this for a peer with the smallest `max_frame`, which
  gets the subset in parts.
- The standard modules (`ydb/tests/standard_modules.rs`): the subset of each module goes to
  text and back without a difference.

## Remaining work

- The schema of a subset uses the check code of `ydb/src/schema/` as it is. A type has the two
  members `allowed` and `target` for this.
- The hub makes the subset again for each `register`. It does not keep subsets.
- A registration with more than one path gets no subset. The subset is for one pattern.
- A subset is a tree, so the hub refuses a deep schema. A flat list of nodes has no such
  limit.
- A hub with a schema and a peer without a subset (a node of the subset is too large): the
  hub gives `invalid` for a wrong path, and the peer gives `bad_value`.
- The field `more` is new. A peer of a version before it reads each part as a whole subset
  and keeps the last one. No handshake feature tells the hub that a peer reads parts (my
  call: there is no release, and each package uses the same `Peer`).
- The peer checks the digest only for a subset in parts.
- A write below the path of an owner that no local subscription holds is `NotConnected`. The hub gives
  its own answer for it, for example `invalid` for a module name that the schema does not
  have.
- Two local subscriptions of one peer get one subset each, also if the subsets have the same
  nodes.
- The packages of the other languages have no test of the check. They use the same `Peer`.
- The subset has `config`, but the peer does not refuse a `config false` node for a datastore
  with configuration only. The hub does.
- A `leafref` that points to a `leafref` is followed 8 times. After that the subset has no
  target and the peer accepts each value.
- Later steps, not planned in detail: the checks of `mandatory`, `min-elements`,
  `max-elements` and `unique` in the data that the peer holds, positions in an
  `ordered-by user` list (`insert`), and payloads without tags for a peer that has a subset.
- A node with `when`: the peer accepts a write there. The hub with `full` deletes the node
  if the condition is false.
- The data of two cases of one `choice`: the peer does not delete the old case.
- A schema that the hub changes while it runs. The hub does not do this today.
- The size and the time of a subset are measured one time, without optimization. A build with
  optimization is not measured.
