# Schema checks of `call` and `event`

Status: approved by the owner on 2026-12-13 (approach A). Built on 2026-12-13.

## Intent

A hub datastore with a schema checks its data. It did not check the messages of `call` and
`event`. Now the hub refuses a message that the YANG modules do not permit.

## Approaches

| | Checks | For | Against |
|---|---|---|---|
| **A** | types, unknown nodes, `mandatory`, choices, `when`, `must`, `leafref` | RFC 7950 §8.1 | reads one datastore only (see "What XPath reads") |
| B | types and structure only | refuses nothing by mistake | a `must` or `leafref` violation passes |

The owner chose A.

## The rules

These rules apply to an `owner` datastore with a schema. The
`validate` setting does not change these checks: it says when the data of a datastore can be
wrong, and a message is not data of a datastore.

- The `path` of a `call` names an `rpc` or an `action`. The `path` of an `event` names a
  `notification` (RFC 7950 §7.14 to §7.16). A list entry on the way has its keys, for example
  `/ports/port[name=a]/reset`.
- The node that an `action` or a `notification` belongs to is in the datastore (§7.15).
- The `payload` is the input, the output or the content. It is a mapping. No payload is the
  same as an empty mapping.

| Message | The hub checks | If the check fails |
|---|---|---|
| `call` | the input | `invalid` to the caller. The owner gets nothing. |
| `ok` reply to a `call` | the output | `invalid` to the caller. **The owner did the operation already.** |
| `event` | the content | `invalid` to the sender. No subscriber gets it. |

- If the node that a `call` belongs to is not in the datastore, the code is `missing`. The
  fields of each refusal are in [errors.md](errors.md).
- An error reply of the owner goes to the caller as it is.
- If an `action` removed its own node, the hub cannot check the output. It sends the reply as
  it is.
- The hub does not change a payload. It adds no default (see "Remaining work").
- The owner registrations decide who gets a `call`, as before. An `rpc` needs an owner with
  `call` in `handles` on its path.

## What XPath reads

The hub reads the datastore that the message names. For a server with NMDA this is what RFC
8342 §6.1 says: the XPath of an input, an output or a notification reads the operational
state. §6.1 updates RFC 7950 §6.4.1, which also names the `running` datastore. See
[datastore-pair-design.md](datastore-pair-design.md).

## Default values as an option

The owner decided on 2026-12-13 that this is an option. It is built.

**Setting of a datastore:** `message_defaults=keep|add`. The default is `keep`. The hub then
does not change a payload. `add` needs a schema.

```sh
yhub --schema sys=sys.yang -D main:schema=sys,message_defaults=add
```

```yaml
# the caller sends                     # the owner gets, with `add`
payload: {delay: 5}                    payload: {delay: 5, force: "false", at: {unit: s}}
```

With `add`, the hub adds the default values to the input of a `call`, to the output in its
reply and to the content of an `event`. It does this after the check of the message.

| Rule | Source (RFC 7950) |
|---|---|
| a `leaf` without a value gets the default of the leaf, or else of its type | §7.6.1, §7.14.2 |
| a `leaf-list` without a value gets its default values | §7.7.2 |
| a non-presence container is made if it holds a default | §7.5.1, §7.6.1 |
| in a `choice`, only the case that has data, or else the default case | §7.6.1 |
| no default below a `when` that is false, or for a disabled `if-feature` | §7.6.1 |
| no list entry and no presence container is made | §7.6.1 |

- A value that the sender gave stays as it is.
- A message without a payload gets a payload if there is a default.
- RFC 7950 asks the server to behave as if an input default is present (§7.14.2), and the
  client for an output default (§7.14.3). With `add`, the hub does this for the receiver.
  With `keep`, the program of the receiver does it.
- The `welcome` message gives `message_defaults`, so that a program knows if it must add
  the values itself.

## Cost

Measured on 2026-12-13 with `cargo test --release -p ydb --lib measure_call_check --
--ignored --nocapture` (N list entries in the datastore, mean of 20 calls, the whole step of
the hub):

| N | `rpc` | `rpc` with `must` | `action` on an entry | `action` with `must` |
|---|---|---|---|---|
| 100 | 15 µs | 16 µs | 14 µs | 20 µs |
| 10,000 | 15 µs | 16 µs | 15 µs | 46 µs |

The `must` in this table is `. <= /ports/limit`. The first build took up to 8.1 ms
([xpath-design.md](xpath-design.md), "Cost of a step on a large list").

## Tests

Each row of the table of messages has a success case and a failure case.

## Remaining work

- The hub accepts `message_defaults=add` for an `any` datastore. It has no effect there.
- **Default values:** with `keep`, the program that gets a message adds them itself. The
  crate has no function for this.
- an `action` or `notification` of a mounted schema is not checked here (the hub has no mounts)
