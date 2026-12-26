# Errors

This document is the one source for errors in ydb-rs. Other documents link to it and do not
repeat its tables.

Sources: RFC 6241 §4.3 and Appendix A, RFC 7950 §7.5.4, §8.3.1 and §15
(`docs/standards/`). ydb-rs borrows the NETCONF names. It does not copy the NETCONF layers.
Not read: how gNMI maps these errors.

## Layers

A layer says which part refused.

| Layer | Meaning | Examples |
|---|---|---|
| `transport` | the connection and the form of a message | no connection, message that cannot be read, unknown `op` |
| `protocol` | who can do an operation, when, and with which values | owner, lock, `busy`, no answer in time, a value that does not fit |
| `data` | the content of the tree | exists, missing, path does not fit |
| `schema` | a YANG rule | type, `must`, unknown node |

## Fields

The library (`Error`) and the hub (`reply`) give the same fields.

| Field | Content | Always present | Rust |
|---|---|---|---|
| `layer` | one of the four layers | yes | `Error::layer` |
| `code` | the class for a program | yes | `Error::code` |
| `error_tag` | a tag of RFC 6241 Appendix A | yes | `Error::error_tag` |
| `error_app_tag` | the tag of the module or of the standard | no | `Error::error_app_tag` |
| `error_path` | the node | no | `Error::error_path` |
| `message` | the reason for people, without the path and without a prefix | yes | `Error::message` |
| `error_info` | name and value pairs | no | `Error::error_info` |

The library gives a path in the `.` form (`.ports.limit`). The hub gives it in the `/` form
(`/ports/limit`). Each uses its input form.

## Codes and tags

A program decides what to do from the `code`. It is more exact than the `error_tag`.

| Layer | `code` | Meaning | `error_tag` |
|---|---|---|---|
| transport | `bad_request` | the message or the YAML cannot be read | `malformed-message` |
| transport | `unknown_op` | the hub does not know the `op` | `operation-not-supported` |
| transport | `connection_lost` | there is no connection to the hub | `operation-failed` |
| transport | `queue_full` | the send queue of the peer is full. The connection is there. Try again after the peer serves the connection | `resource-denied` |
| transport | `io_error` | an I/O error of the operating system | `operation-failed` |
| transport | `bad_address` | an address or a connection option is not usable | `operation-failed` |
| protocol | `bad_value` | a value does not fit (`timeout_ms`, pattern, path, datastore name, an `id` or a `reg` in use, a field of `register` that its role does not have, a second owner registration of a peer at one path), or the datastore does not have the operation | `invalid-value` |
| protocol | `not_owner` | the peer does not own the node | `access-denied` |
| protocol | `denied` | the owner or the datastore does not permit it | `access-denied` |
| protocol | `busy` | the peer has 1024 pending requests. Nothing was forwarded. Try again later | `resource-denied` |
| protocol | `timeout` | no answer in `timeout_ms` | `operation-failed` |
| protocol | `no_owner` | nobody owns the path | `operation-failed` |
| protocol | `no_handler` | the owner has no callback for the call, the `get` of the hub, the check or the apply ([callback-design.md](callback-design.md)) | `operation-not-supported` |
| protocol | `not_ready` | the hub waits for owners or for the storage peer after its start ([hub-config-design.md](hub-config-design.md)) | `operation-failed` |
| protocol | `owner_lost` | the owner was lost while the request was pending, or while it applied a change. Also a change at the path of an owner that is lost or that did not give its data ([owner-load-design.md](owner-load-design.md)) | `operation-failed` |
| protocol | `lock_denied` | the lock is not free, the peer does not hold it, or the candidate has changes | `lock-denied` |
| protocol | `in_use` | another peer holds the lock, or the owners examine or apply another change of the datastore. As a warning of a `reply` with `ok`: the hub did not take the push of an owner, and asks for its data later ([owner-edit-design.md](owner-edit-design.md)). | `in-use`. The app tag `locked` only if a lock is the cause |
| protocol | `version_mismatch` | the datastore changed since the `if_version` of an `edit`, or the target of a `commit` changed after the first change of the candidate ([owner-edit-design.md](owner-edit-design.md)) | `operation-failed` |
| data | `exists` | a `create` found the data | `data-exists` |
| data | `missing` | the data that the request needs is not there | `data-missing` |
| data | `bad_path` | the path is not usable, or does not fit the data | `invalid-value` |
| data | `invalid` | another refusal about the content | `invalid-value`, `bad-attribute`, `unknown-attribute`, `bad-element` |
| schema | `invalid` | a YANG rule is broken | see "YANG failures" |
| schema | `bad_module` | a YANG module is not usable | `operation-failed` |

If a peer holds the lock, a lock refusal of the hub has the `session-id` of the holder in `error_info`. A `Yangdb` lock
refusal gives it with `Error::lock_owner`.

The `hello` exchange has its own codes: `unsupported_version`, `no_common_codec`, `bad_hello`,
`unauthorized`, `unknown_type` and `bad_request`. These errors also have a layer and a tag.

## YANG failures

| Failure | `error-tag` | `error-app-tag` | Source |
|---|---|---|---|
| wrong type, `range`, `length`, `pattern` | `invalid-value` | of the restriction, if it has one | RFC 7950 §8.3.1 |
| unknown node | `unknown-element` | | §8.3.1 |
| list entry without a key | `missing-element` | | §8.3.1 |
| data of two cases of one `choice` | `bad-element` | | §8.3.1 |
| `when` is false | `unknown-element` | | §8.3.1 |
| `must` | `operation-failed` | `must-violation`, or that of the `must` | §15.4 |
| `unique` | `operation-failed` | `data-not-unique`, info `non-unique` | §15.1 |
| `max-elements` | `operation-failed` | `too-many-elements` | §15.2 |
| `min-elements` | `operation-failed` | `too-few-elements` | §15.3 |
| `leafref` or `instance-identifier` without a target | `data-missing` | `instance-required` | §15.5 |
| `instance-identifier` with a prefix that is not a module name | `invalid-value` | | ydb-rs choice |
| mandatory `choice` without a case | `data-missing` | `missing-choice`, info `missing-choice` | §15.6 |
| mandatory leaf is missing | `data-missing` | | ydb-rs choice |
| a container, list or leaf of the wrong shape | `bad-element` | | ydb-rs choice |
| a `config false` node in a datastore with `content=config` | `unknown-element` | | ydb-rs choice |

- An `error-message` of a `must`, `range`, `length` or `pattern` replaces the text of the
  library (§7.5.4.1).
- `bad-element` and `unknown-element` name the node in `error_info` as `bad-element`.
- If a check finds more than one problem, the first one is reported. RFC 6241 §4.3 permits
  this.

## Text form

`<layer> <error_tag> (<code>): <path>: <message>`

```
schema invalid-value (invalid): /ports/limit: `abc` is not a valid uint8
protocol lock-denied (lock_denied): `fan` (fan.1) holds the lock of `running`
data data-exists (exists): .ports.limit: data exists
```

## Wire

A `reply` with `status: error`:

```yaml
type: reply
id: 1
status: error
errors:
  - code: invalid
    layer: schema
    error_tag: operation-failed
    error_app_tag: must-violation
    error_path: /ports/port[name=a]/mtu
    message: "`must . <= /ports/limit` is false"
    error_info:
      - {name: non-unique, value: /ports/port[name=b]/address}
```

- `errors` is a list with one entry at least. The hub gives one entry now. A library uses the
  first entry.
- `error_app_tag`, `error_path` and `error_info` are absent when the hub does not know them.
- A reply with `status: ok` has no `errors`.
- A warning is an error that did not stop the request. The list `warnings` has entries with
  the same fields. The notice `loaded` has `errors` and `warnings`
  ([owner-load-design.md](owner-load-design.md)).
- The reason for the two lists is in [owner-edit-design.md](owner-edit-design.md), "One form
  for errors and warnings".

 A
reply of an owner to a `call` goes to the caller. For the checks of `call` and `event`, see
[call-event-design.md](call-event-design.md).

## Library

`Error` is an enum with one variant for each cause. The fields above are methods.

- A write that the schema refuses gives `Error::Constraint(Issue)`.
- An error from the hub is `Error::Remote`. Its `detail` (`ErrorDetail`) holds the fields.

```rust
match e.code() {
    "no_owner" => wait_for_owner(),
    "invalid" => show(e.error_path(), e.message()),
    _ => return Err(e),
}
```

## `rpc-error` of `Yangdb`

`Yangdb` is the application layer. It gives each error as an `rpc-error` (RFC 6241 §4.3).

```rust
let e: RpcError = db.rpc_error(&error);
let xml = e.to_xml();
```

| `rpc-error` element | Source |
|---|---|
| `error-type` | `application` for `data` and `schema`. `protocol` for the `protocol` layer and `operation-not-supported`. `rpc` for `malformed-message`. `transport` for the other transport errors |
| `error-tag`, `error-app-tag`, `error-info`, `error-message` | the fields of the error |
| `error-severity` | `error` |
| `error-path` | the path as XPath with the module prefixes and their namespaces |

```xml
<rpc-error>
  <error-type>application</error-type>
  <error-tag>invalid-value</error-tag>
  <error-severity>error</error-severity>
  <error-path xmlns:p="urn:ports">/p:ports/p:limit</error-path>
  <error-message>`abc` is not a valid uint8</error-message>
</rpc-error>
```

## Decisions

- The validator returns the tag, app tag, path and info, and the `reply` carries them. To add
  the fields only to the `reply` cannot tell a `must` from a wrong type (owner, 2026-12-13).
- ydb-rs has its own four layers. The NETCONF `error-type` puts `data` and `schema` in one
  group (owner, 2026-12-13).

## Remaining work

- The errors of JSON, XML and CBOR input do not always have the tag of the table above.
- A write inside a mounted schema gives a path relative to the mount point.
- An error about a `when` or a `must` that cannot be evaluated is `operation-failed`.
- The check of a `leafref` reads all instances of the target for each value. The cost on a
  large list is not measured.
- **Later work (owner, 2026-12-13): an owner cannot give the error fields.**
  `Peer::respond_error` takes a `code` and a `message` only. The hub fills `layer` and
  `error_tag` from the `code`. `error_app_tag`, `error_path` and `error_info` stay empty. The
  wire has these keys and the hub passes them on. `Peer` needs a way to set them. Do this
  before `netconfd`, because a `call` to a daemon or to the configuration executor
  ([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack) can fail.
- `bad_value` also covers an answer that is larger than the frame limit. RFC 6241 has
  `too-big` for it.
- `rpc-error`: `session-id` is the session string, not a NETCONF number. The path in a
  `non-unique` element of `error-info` is in the `/` form, not an instance identifier with
  prefixes.
- `netconfd` does not exist. No reply is checked against a NETCONF client.
- Only the first problem is reported.
