# The part of a schema that the hub sends to a peer

Status: step 1 of "Order of work" is built (`SchemaSet::cut`, `SchemaSet::from_cut`). The
hub does not send a cut yet. The owner chose the level (structure and types, 2026-12-15).

## Purpose

A peer keeps the data of a local subscription in a tree without a schema
([local-data-design.md](local-data-design.md)). While its connection is lost, a write goes
into that tree without a check, and the hub checks it when the peer
[connects again](reconnect-design.md). If the hub then refuses one value, all the writes of
that claim from the time without a connection are lost.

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
`syntax` is the default of an `owner` datastore: unknown node, type, `range`, `length`,
`pattern`, and the keys of a list entry. Level B gives the peer all that `syntax` needs. So
for a datastore with `syntax`, the peer and the hub refuse the same writes.

## What the hub sends

The **cut** of a subscription is the part of the compiled schema that its pattern can match:

- the nodes from the root to the matched nodes, with name, module and kind only. A list on
  the way has its keys and its key leaves too, because a path with the keys of an entry
  needs their types.
- the matched nodes with all the nodes below them. A subscription gets the data below a
  node that it matches, with or without `**`.

A level of a pattern that is a name can also be the key of a list entry. So `/**/mtu`
matches each list entry with the key `mtu`, and the cut has those lists in full.

For each node of the cut:

| Kind | Fields |
|---|---|
| each | `name`, `module` (if not that of the parent), `kind`, `config`, `when` (a flag, no expression) |
| container | `presence` |
| list | `keys`, `ordered_by`, `min`, `max`, `unique` |
| leaf-list | `type`, `ordered_by`, `min`, `max` |
| leaf | `type`, `mandatory` |
| choice, case | `mandatory` of a choice |

A type has its built-in base type and the restrictions of each level: `range`, `length`,
`pattern` (the text, with `invert-match`), `enum`, `bits`, `fraction-digits`, the members of
a `union`, and the `error-message` and `error-app-tag` texts. A field with its default value
is not in the cut (`config: true`, `ordered_by: system`, `min: 0`). Two types change:

- `identityref`: the hub sends each text that the leaf accepts (`identities`): the name
  alone, with its module, and with a prefix of its module. The peer gets no table of
  identities. So the message of its refusal is not that of the hub. The code, the tag and
  the path are the same.
- `leafref`: the hub sends the type of the leaf that the path points to (RFC 7950 §9.9: the
  value space is that of the leaf). The peer does not look for the instance.

Not sent: `must`, the expression of `when`, `default`, `description`, operations and
notifications. `mandatory`, `min`, `max` and `unique` are in the cut, but step 1 does not
check them. They are for a later step ("Remaining work").

The format is YAML, as each other message. An example for the pattern `/ifs/**`:

```yaml
type: notify
sub: 2
schema:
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

- `subscribe` gets the field `schema`. A local subscription of `Peer` sets it. The hub then
  sends the message `schema` one time, after the reply and before the content of now.
- A datastore without a schema sends nothing. The tags of a payload stay as they are. They
  are the only source for such a datastore.
- `digest` is a hash of the cut. At a restore the peer sends the digest that it has in the
  field `schema`. If the hub has the same one, it does not send the cut again.
- The cut must fit in one message (`max_frame`). If it does not, the hub sends no cut and
  the subscription works as today.

## What the peer does with it

- The peer builds a schema from the cuts of its local subscriptions, one for each datastore.
- A write while the connection is lost is checked against it: unknown node, type, `range`,
  `length`, `pattern`, the keys of a list entry. A refusal has the code and the path that
  the hub gives for the same write ([errors.md](errors.md)). The write is all or none, as
  today.
- A write with a connection goes to the hub as today. The peer does not check it.
- Without a cut (no schema, or a cut that is too large), a write is not checked, as today.

The hub checks all again at the restore. For a datastore with `validate: full`, the hub can
still refuse there what the peer accepted (`must`, `when`, `mandatory`, `unique`,
`min-elements`, `max-elements`, `leafref`).

## C library and packages

No function and no type changes. A write while the connection is lost can fail with the
codes of the hub for a wrong value.

## Tests

- The cut: for each node kind and each type restriction, the peer builds the same check as
  the hub. One test writes a set of right and wrong values to a hub and to a peer without a
  connection, and compares the results one by one.
- Patterns: with `**`, without it, with `*`, a list in a list, two subscriptions in one
  datastore, and a pattern that matches nothing.
- The digest: the same cut is not sent again at a restore, and a changed schema is.
- Failure cases: a cut that is larger than `max_frame`, a message `schema` that the peer
  cannot read, and a datastore without a schema.
- The standard modules of `docs/standards/yang/`: the cut of each top node goes to a peer
  and back without a difference.

## Order of work

1. The cut of a pattern in the hub, its YAML form, and the function that reads it back.
2. The field `schema` of `subscribe` and the message `schema`. Measure the size and the
   time of the cut for the standard modules.
3. `Peer`: keep the cuts, and check a write while the connection is lost.
4. The digest at a restore.

Each step starts with a test that fails.

## Remaining work

- Steps 2 to 4 of "Order of work".
- The schema of a cut uses the check code of `ydb/src/schema/` as it is. A type has the two
  members `allowed` and `target` for this.
- The cut has `config`, but the peer does not refuse a `config false` node for a datastore
  with configuration only. The hub does.
- A `leafref` that points to a `leafref` is followed 8 times. After that the cut has no
  target and the peer accepts each value.
- The standard modules of `docs/standards/yang/` have no test of their cuts yet.
- Later steps, not planned in detail: the checks of `mandatory`, `min-elements`,
  `max-elements` and `unique` in the data that the peer holds, positions in an
  `ordered-by user` list (`insert`), and payloads without tags for a peer that has a cut.
- A node with `when`: the peer accepts a write there. The hub with `full` deletes the node
  if the condition is false.
- The data of two cases of one `choice`: the peer does not delete the old case.
- A schema that the hub changes while it runs. The hub does not do this today.
- The cost of the cut for each subscription is not measured.
