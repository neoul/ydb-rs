# Schema in a hub datastore

Status: proposed on 2026-12-13. The owner chose approach A. The code does not exist yet.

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
  `any`. A datastore without a schema refuses the key.
- All features are on.
- `yhub` does not start if a module does not load, or if a datastore names an unknown schema.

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
- An `any` datastore with a schema refuses `config false` nodes, because it holds
  configuration (my call).

An `edit` that fails a check gets `invalid` with the path and the reason. Nothing changes and
no subscriber hears of it. The subscribers also get the deletes that §8.2 causes.

## How it works

- The store keeps its `Ydb` tree. The hub gives it the shared `SchemaSet`.
- `syntax` uses the check of `Ydb` for each written value.
- `full` also runs the deletes of §8.2 (the code of `Yangdb`, moved to a shared place), then
  `Ydb::validate`.
- **Undo.** A schema stores a list as an ordered mapping. The undo log copies such a list as a
  whole today. It must note one entry and its position.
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

So `full` costs about the time of `validate` without `choice` and `when`, and more with them.
This is an estimate. Measure it after the build.

## Tests

Each row of the table "Checks" gets a test with success and failure, at both levels. Each
configuration error gets a test. The undo tests run also with a schema.

## Remaining work

Everything above is open. Not in this design:

- `candidate`, `commit`, `copy`, saved data
- `syntax`: two cases of one `choice` in one datastore
- `rpc`, `action` and `notification`: the hub does not check `call` and `event`
- defaults in the answer of `get` (RFC 6243 is not read)
- the `error-tag` and the path as fields of a `reply` (O12)
- the choice of features
