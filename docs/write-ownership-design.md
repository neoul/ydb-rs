# A write changes only the data of its owner

Status: a proposal. Nothing is built.

## Purpose

Two providers can own data at different depths of one tree:

```text
/a            <- claim of P1
  x: 1           data of P1
  y: 2           data of P1
  b           <- claim of P2
    z: 9         data of P2
```

Today the hub looks only at the path of a write. It refuses each write of P1 at `/a`,
because a claim of another peer is below `/a` ([ipc-design.md](ipc-design.md)). P1 must
write at `/a/x` and at `/a/y`. A peer that [connects again](reconnect-design.md) cannot
restore its data with one write.

The new rule (owner): **a write changes only the data of its owner.** The data of another
owner below the path stays as it is. It is an error only if the write names that data.

## The rule

The **foreign parts** of a write at the path `P` by the peer `X` are the paths below `P`
that another peer owns. In the example, `/a/b` is the foreign part of a write of P1 at `/a`.

| Write of P1 | Today | New |
|---|---|---|
| `merge /a` with `{x: 5}` | `not_owner` | `x` changes |
| `replace /a` with `{x: 5}` | `not_owner` | `x` is 5, `y` is removed, `b` stays |
| `delete /a`, `remove /a` | `not_owner` | `x` and `y` are removed, `b` stays |
| `create /a` with `{x: 5}` | `not_owner` | as `merge`, with the check of today that `/a` has no data |
| `merge /a` with `{x: 5, b: {z: 0}}` | `not_owner` | `not_owner`: the payload names `/a/b` |
| `merge /a/b/z` with `0` | `not_owner` | `not_owner`, as today |

- The check is for each entry of an `edit`. One entry that is refused refuses the edit,
  as today.
- The error has the foreign path as its `error-path`.
- A node above a foreign part stays when the foreign part has data. So `/a` is there after
  `delete /a`, with only `b` in it.
- `delete` gives `missing` only if nothing is at the path, as today.
- A stale mark in a foreign part stays. A `replace` or a `delete` clears only the marks of
  the data that it changes.
- A foreign part can be an entry of a list (`/ifs/if[name=e0]`). The hub finds the entry
  in the payload by its key leaves.
- The rule is for a datastore with the write permission `owner`. An `any` datastore has
  no claims.
- The rule of an event does not change (my call): the owner of the path sends it, and a
  foreign claim below the path refuses it.

## `on_not_owner: ignore`

| | Today | New |
|---|---|---|
| The peer does not own the path | The hub drops the edit, without an error | The same |
| The payload names a foreign part | The hub drops the edit, without an error | The hub removes the foreign parts from the payload and applies the rest |

If nothing is left of an entry, the hub drops that entry. So a provider that waits behind
another one gets the same result as today. The reply is `ok` in each case, and it does not
say what the hub dropped.

## How the hub does it

For each entry of an edit in an `owner` datastore:

1. If another peer owns `P`: `not_owner`, or drop the edit with `ignore`. This is the
   check of today.
2. Find the foreign parts below `P` (`Claims::below` and `Claims::owner`).
3. For each foreign part, look in the payload at that path. If data is there:
   `not_owner`, or with `ignore` cut it out.
4. For `replace`, `delete` and `remove`: the hub puts the data that it holds at each
   foreign part into the payload. A `delete` or a `remove` with foreign data becomes a
   `replace` with only that data. So the store does one edit, as today, and the foreign
   data does not change.
5. The hub keeps the stale marks of the foreign parts and sets them again after the edit.

The subscribers get the `change` of the entry as today. For a `replace`, its payload has
the foreign data too, with the same values as before.

## Tests

Hub tests (`ydb/src/ipc/hub/tests.rs`), one for each row of the two tables, each with the
content of the store and the messages to a subscriber. More cases: a foreign entry of a
list, two foreign parts, a foreign part without data, a foreign part below a foreign part,
a stale mark in a foreign part, an edit with a good and a bad entry (nothing changes), a
datastore with a schema, and a hub that starts again from its saved data. One test with
real peers (`ydb/tests/ipc_hub.rs`).

## Order of work

1. `Claims`: the foreign parts of a write. Unit tests.
2. The payload: find and cut a path with key predicates in a `Value`. Unit tests.
3. `Hub::edit`: steps 1 to 5 of "How the hub does it", without `ignore`.
4. `on_not_owner: ignore` with the new meaning.
5. Documents: [ipc-design.md](ipc-design.md) (the `edit` operation and the ownership
   rules), `CHANGELOG.md`, and the comments of the flag in `libydbx` and the packages.
6. Measure the cost of the check for a datastore with many claims, with and without
   foreign parts below the path, and write the result here.

Each step starts with a test that fails.

## Remaining work

- All of "Order of work".
- With `ignore`, the reply does not say which parts the hub dropped.
- A subscriber sees a `replace` with the foreign data in its payload, and cannot tell
  that this data did not change.
- An event at a path with a foreign claim below it is refused, as today.
