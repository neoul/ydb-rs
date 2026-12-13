# Error details

The layers and the text form of an error are in
[error-model-design.md](error-model-design.md). It replaces the message texts of this document.

Status: approved by the owner on 2026-12-13 (approach A). Built on 2026-12-13. It closes item O12 of
[architecture.md](architecture.md).

## Intent

A refused write gave a code and a sentence. `netconfd` and `gnmid` must say which constraint
failed, and where (RFC 6241 §4.3, RFC 7950 §15). Now the validator keeps this as data, and the
`reply` of the hub carries it.

Read for this design: RFC 6241 §4.3 and the error list of Appendix A, RFC 7950 §7.5.4, §8.3.1
and §15. Not read: how gNMI maps these errors.

## Approaches

| | Content | For | Against |
|---|---|---|---|
| **A** | the validator returns tag, app tag, path and info; the `reply` carries them | as the standard says | changes the library API |
| B | add the fields to the `reply` only | small | cannot tell `must` from a wrong type |

The owner chose A.

## The values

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
| `leafref` without a target | `data-missing` | `instance-required` | §15.5 |
| mandatory `choice` without a case | `data-missing` | `missing-choice`, info `missing-choice` | §15.6 |
| mandatory leaf is missing | `data-missing` | | my call |
| a container, list or leaf of the wrong shape | `bad-element` | | my call |
| `create` of data that is there | `data-exists` | | RFC 6241 Appendix A |
| `delete` of data that is not there | `data-missing` | | Appendix A |

- An `error-message` of a `must`, `range`, `length` or `pattern` replaces the text of the
  library (§7.5.4.1).
- If a check finds more than one problem, the hub reports the first one. RFC 6241 §4.3 permits
  this.

## The library

- `Issue` gets `error_tag`, `error_app_tag` and `error_info`. It is now `non_exhaustive`.
- A write that the schema refuses gives the new error `Error::Constraint(Issue)`. Before, it
  gave `Error::Validation(text)`. The text of the error does not change.
- `Error::error_tag`, `error_app_tag`, `error_path` and `error_info` read all of these. They
  also read an error that the hub sent.

## The wire

A `reply` with `status: error` can have:

```yaml
code: invalid
message: ".ports.port[name=a].mtu: `must . <= /ports/limit` is false"
error_tag: operation-failed
error_app_tag: must-violation
error_path: /ports/port[name=a]/mtu
error_info:
  - {name: non-unique, value: /ports/port[name=b]/address}
```

- The keys are absent when the hub does not know the value.
- `error_path` is a path of the hub. `netconfd` changes it to the XPath form with namespaces.
- `code` does not change. A reply of an owner to a `call` goes to the caller with its fields.

## Remaining work

- the errors of JSON, XML and CBOR input have no tag
- a write inside a mounted schema gives a path relative to the mount point
- an error about a `when` or a `must` that cannot be evaluated is `operation-failed`
- the check of a `leafref` reads all instances of the target for each value. The cost on a
  large list is not measured.
- a peer cannot give these fields in its own refusal of a `call`
- `error-type` and `error-severity` are not sent. `netconfd` decides them.
- the errors of `Yangdb` keep their old form
- only the first problem of a check is reported
