# Error model: layers and the NETCONF form

Status: built on 2026-12-13. The owner gave the four layers and the application layer of
`Yangdb`. The owner accepted the tables and the field names.

Sources: RFC 6241 §4.3 and Appendix A (`docs/standards/rfc6241.txt`). This document borrows
their names. It does not copy the NETCONF layers.

## Problem before this change

- The library has the `Error` enum. A reply of the hub has a `code`. The `hello` exchange has a
  second set of codes. The three have different fields.
- A lock refusal of `Yangdb` has an `error-tag`. The same refusal of the hub has none.
- A message has two prefixes, for example `invalid: validation error: ...`.
- A transaction and a commit of `Yangdb` make `Error::Validation` from the text of an issue.
  The tag, the app tag and the path are lost.

## Layers

A layer says which part refused.

| Layer | Meaning | Examples |
|---|---|---|
| `transport` | the connection and the form of a message | no connection, malformed message, unknown `op` |
| `protocol` | the rules of an operation: who can do it, and when | owner, lock, `busy`, no answer in time |
| `data` | the content of the tree | exists, missing, path does not fit |
| `schema` | a YANG rule | type, `must`, unknown node |

## Fields of one error

The library (`Error`) and the hub (`reply`) give the same fields.

| Field | Content | Always present |
|---|---|---|
| `layer` | one of the four layers | yes |
| `code` | the class for a program, the same in the library and the hub | yes |
| `error_tag` | a tag of RFC 6241 Appendix A | yes |
| `error_app_tag` | the tag of the module or of the standard | no |
| `error_path` | the node | no |
| `message` | the reason for people, without the path and without a prefix | yes |
| `error_info` | name and value pairs | no |

The `code` is more exact than the tag. For example, `no_owner`, `owner_lost`, `timeout` and
`storage_failed` all have the tag `operation-failed`. `Error::code` gives it. The codes are
`bad_request`, `bad_value`, `unknown_op`, `connection_lost`, `bad_address`, `io_error`, `timeout`,
`no_owner`, `owner_lost`, `storage_failed`, `not_owner`, `denied`, `busy`, `lock_denied`,
`in_use`, `exists`, `missing`, `bad_path`, `invalid` and `bad_module`. The `hello` exchange
has its own codes.

The text form is `<layer> <error_tag> (<code>): <path>: <message>`:

```
schema invalid-value (invalid): /ports/limit: `abc` is not a valid uint8
protocol lock-denied (lock_denied): `fan` (fan.1) holds the lock of `running`
data data-exists (exists): .ports.limit: data exists
```

The hub shows a path in the `/` form and the library in the `.` form. Each uses its input form.

## Tags

| Condition | Layer | `error_tag` |
|---|---|---|
| malformed message, YAML that does not parse | transport | `malformed-message` |
| unknown `op` | transport | `operation-not-supported` |
| connection refused or closed, I/O error | transport | `operation-failed` |
| `not_owner`, `denied` | protocol | `access-denied` |
| `busy` | protocol | `resource-denied` |
| `no_owner`, `owner_lost`, `timeout`, `storage_failed` | protocol | `operation-failed` |
| `lock_denied` | protocol | `lock-denied` (`session-id` in `error_info`) |
| `in_use` | protocol | `in-use` |
| exists | data | `data-exists` |
| missing, not found | data | `data-missing` |
| bad path, path does not fit the data | data | `invalid-value` |
| type, range, length, pattern | schema | `invalid-value` |
| `must`, `unique`, list limits, other constraints | schema | `operation-failed` with its app tag |
| node that the schema does not have | schema | `unknown-element` (`bad-element` in `error_info`) |

## Application layer of `Yangdb`

`Yangdb` is the part that an application (later `netconfd`) uses. It gives each error as an
`rpc-error` (RFC 6241 §4.3). The `layer` of the error does not change.

```rust
let e: RpcError = db.rpc_error(&error);
let xml = e.to_xml();
```

| `rpc-error` element | Source |
|---|---|
| `error-type` | `application` for `data` and `schema`, `protocol` for the `protocol` layer and `operation-not-supported`, `rpc` for `malformed-message`, `transport` for the other transport errors |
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

## Remaining work

- `bad_value` also covers a missing datastore and an answer that is larger than the frame
  limit. RFC 6241 has `too-big` for the second case.
- A mounted schema: the path of an error is relative to the mount point.
- `rpc-error`: `session-id` is the session string, not a NETCONF number. The path in a
  `non-unique` element of `error-info` is in the `/` form, not an instance identifier with
  prefixes.
- `netconfd` does not exist. No reply is checked against a NETCONF client.
- Only the first problem is reported. RFC 6241 §4.3 permits this.
- The `error-type` of a lock refusal and the `error-info` elements are from Appendix A. The
  other sections of RFC 6241 were not read again for this document.
