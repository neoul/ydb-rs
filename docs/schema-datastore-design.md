# Schema in a hub datastore

Status: built on 2026-12-13. The owner chose approach A and approved the design.

## Intent

A hub datastore with a schema refuses data that the YANG modules do not permit. It is the next
part of O1 in [architecture.md](architecture.md). `candidate`, `commit` and saved data come
later, on the same datastores.

## Approaches

| | Content | For | Against |
|---|---|---|---|
| **A** | the hub store gets a schema | keeps the undo log and the lock. Works for `operational`. | the hub must build `commit`, `copy` and saved data |
| B | the hub uses `Yangdb` | has commit and saved data | 68 ms for one leaf with 10,000 list entries. Three fixed names. Two lock systems. |
| C | A with type checks only | smallest | an `any` datastore keeps configuration that breaks the model |

The owner chose A on 2026-12-13.

## Configuration

```
yhub --yang-path /usr/share/yang \
     --schema device=ietf-interfaces.yang,ietf-ip.yang \
     -D running:schema=device,write_permission=any \
     -D operational:schema=device
```

- `--schema NAME=FILE[,FILE]` defines a schema. Datastores with the same name share it.
- `-D` gets the key `validate=syntax|full`. The default is `syntax` for `owner` and `full` for
  `any`. A candidate is an exception ([candidate-design.md](candidate-design.md)). A datastore
  without a schema refuses the key.
- All features are on.
- `yhub` does not start if a module does not load, or if a datastore names an unknown schema.
- `yhub` does not start if the schema of a datastore nests too deep: more than 28 containers,
  one in the other. A `choice` and a `case` count as a container. The reason is the subset of
  the schema for a peer ([peer-schema-design.md](peer-schema-design.md)).

The library gets `HubOptions::schemas` (a name, the files, the search directories) and
`DatastoreSpec::validate`.

## Checks

| | `syntax` | `full` |
|---|---|---|
| unknown node, wrong type, `range`, `length`, `pattern` | refused | refused |
| list entry without all keys | refused | refused |
| `when`, `must`, `mandatory`, `unique`, `min-elements`, `max-elements`, `leafref` | not checked | checked after all entries of the `edit` |
| data of two cases of one `choice` | not checked (see "Remaining work") | the server deletes the old case (RFC 7950 §8.2) |
| `when` becomes false | not checked | the server deletes the node (RFC 7950 §8.2) |
| cost of an `edit` | the size of the written value | the size of the datastore |

- `syntax` follows RFC 8342 §5.3: `<operational>` can break semantic constraints, but not
  syntax.
- `full` follows RFC 7950 §8.1 and §8.3.3: `running` is valid after each change.
- A key leaf cannot be deleted from its list entry.
- A list can be a mapping in a value: `if: {e0: {mtu: 1500}}`. The name of each entry is the
  value of the key, so it has the type of the key leaf. A key leaf in the entry has the same
  value as the name. This is for a list with one key.
- A `leafref` with a relative path is checked below an entry in each form of the path:
  `/ifs/if[name=e0]/peer` and `/ifs/if/e0/peer`.
- A refused write leaves no node that it made on the way to its path: no empty list and no
  entry with its keys only.

An `edit` that fails a check gets `invalid` with the path and the reason. Nothing changes and
no subscriber hears of it. The subscribers also get the deletes that §8.2 causes.

## How it works

- The store keeps its `Ydb` tree. The hub gives it the shared `SchemaSet`.
- `syntax` uses the check of `Ydb` for each written value.
- `full` also runs the deletes of §8.2 (the function `settle` of `yangdb.rs`), then
  `Ydb::validate`.
- **Undo.** A schema stores a list as an ordered mapping. For a change of one entry, the
  undo log notes that entry and its position.
- **Undo of `full`.** The deletes of §8.2 can change places that no entry names. So a `full`
  datastore whose schema has `choice` or `when` copies the tree before the `edit`. Other
  datastores use the undo log.

## Cost

Measured on 2026-12-13 with `Yangdb` (release build, one leaf changed, N list entries):

| N | `Yangdb` edit | of which `validate` |
|---|---|---|
| 100 | 0.56 ms | 0.14 ms |
| 1,000 | 5.4 ms | 1.4 ms |
| 10,000 | 68 ms | 16 ms |

Measured after the build with `cargo test --release -p ydb --lib measure_schema_cost --
--ignored --nocapture` (one leaf changed, mean of 10 runs):

| N | `syntax` | `full` | `full`, schema with `when` |
|---|---|---|---|
| 100 | 7 µs | 0.13 ms | 0.44 ms |
| 1,000 | 7 µs | 1.3 ms | 4.3 ms |
| 10,000 | 8 µs | 14 ms | 53 ms |

## Tests

Each row of the table "Checks" gets a test with success and failure, at both levels. Each
configuration error gets a test. The undo tests run also with a schema.

## Remaining work

**To check later (owner, 2026-12-13): a `full` check delays all other requests.** The hub
handles one message at a time, also across datastores (one loop in `ipc/hub/server.rs`). While
`running` is checked, a write to `operational`, a `get` and the notifications wait. The check
itself takes 14 ms to 53 ms with 10,000 list entries (see "Cost"). **The delay of the other
requests is not measured.** Measure it: the time of an `operational` write while `running`
gets changes. If it is too long, design a check on another thread.

Not built:

- `copy` ([candidate-design.md](candidate-design.md))
- `syntax`: two cases of one `choice` in one datastore
- a list with two or more keys as a mapping: the names of its entries are not checked
- a refused merge of a mapping into data that exists can leave the members that it merged
  before the refusal
- `full` in an `owner` datastore: the writes of `on_lost: remove` are not checked
- defaults in the answer of `get` (RFC 6243 is not read)
- the choice of features
