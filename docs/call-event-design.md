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

These apply to a datastore with a schema. A datastore without a schema does not change. The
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

- An error reply of the owner goes to the caller as it is.
- If an `action` removed its own node, the hub cannot check the output. It sends the reply as
  it is.
- The hub does not change a payload. It adds no default (see "Remaining work").
- The claims decide who gets a `call`, as before. An `rpc` needs a claim on its path.

## What XPath reads

RFC 7950 §6.4.1: the XPath of an input, an output or a notification reads the operation, all
state data of the server and the `running` configuration. The hub reads only the datastore that
the message names. If the configuration is in another datastore, a `must` or a `leafref` to it
refuses a correct message. The open decision about one datastore or two changes this
([schema-datastore-design.md](schema-datastore-design.md)).

## Cost

Measured on 2026-12-13 with `cargo test --release -p ydb --lib measure_call_check --
--ignored --nocapture` (N list entries in the datastore, mean of 20 calls, the whole step of
the hub):

| N | `rpc` | `rpc` with `must` | `action` on an entry | `action` with `must` |
|---|---|---|---|---|
| 100 | 19 µs | 51 µs | 57 µs | 0.10 ms |
| 10,000 | 16 µs | 2.8 ms | 5.2 ms | 8.1 ms |

The `must` in this table is `. <= /ports/limit`. The cause of the cost is in
[xpath-design.md](xpath-design.md), "Cost of a step on a large list". The hub handles one
message at a time, so other requests wait during a check.

## Tests

Each row of the table of messages has a success case and a failure case.

## Remaining work

- XPath reads one datastore only (see "What XPath reads")
- **open (the owner wants to think more, 2026-12-13): default values.** The hub does not add
  the defaults of an input, an output or a notification to the payload. A leaf that is not
  there stays away. RFC 7950 §7.14.2, §7.14.3 and §7.16 require that the receiver behaves as
  if the default is there. Either the program of the receiver does it, or the hub fills it in.
- an `action` or `notification` of a mounted schema is not checked here (the hub has no mounts)
- a `call` or `event` on a list entry, and a `must` that goes through a large list, are slow
  (see "Cost")
- `error-tag` and `error-app-tag` are not fields of the reply (O12)
