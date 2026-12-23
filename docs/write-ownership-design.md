# A write changes only the data of its owner

Status: built, in the hub. The peers and the packages did not change.

## Purpose

Two providers can own data at different depths of one tree:

```text
/a            <- owner registration of P1
  x: 1           data of P1
  y: 2           data of P1
  b           <- owner registration of P2
    z: 9         data of P2
```

The rule (owner): **a write changes only the data of its owner.** The data of another owner
below the path stays as it is. It is an error only if the write changes that data. So P1
can write all its data with one `edit` at `/a`, and a peer that
[connects again](reconnect-design.md) can restore its data with one write.

## The rule

The owner of a node is the owner of its path ([ipc-design.md](ipc-design.md)). Data below
the path of an owner registration, with no owner registration of its own, is the data of that
owner. A **foreign part**
of a write by the peer `X` is a node below the path of the write that `X` does not own.
In the example, `/a/b` is the foreign part of a write of P1 at `/a`.

| Write of P1 | Result |
|---|---|
| `merge /a` with `{x: 5}` | `x` changes |
| `replace /a` with `{x: 5}` | `x` is 5, `y` is removed, `b` stays |
| `delete /a`, `remove /a` | `x` and `y` are removed, `b` stays |
| `create /a` with `{x: 5}` | `exists`: `/a` has data. Without data, as `merge` |
| `merge /a` with `{x: 5, b: {z: 0}}` | `not_owner`: `z` of P2 changes |
| `merge /a` with `{b: {w: 1}}` | `not_owner`: `b` of P2 gets a new node |
| `merge /a` with `{x: 5, b: {z: 9}}` | `x` changes. `z` has that value, so nothing of P2 changes (my call) |
| `merge /a/b/z` with `0` | `not_owner`: P1 does not own the path |

- The check is for each entry of an `edit`. One entry that is refused refuses the edit, and
  nothing changes.
- The error has the path of the foreign part as its `error-path`.
- A node above a foreign part stays when the foreign part has data. So `/a` is there after
  `delete /a`, with only `b` in it.
- `delete` gives `missing` only if nothing is at the path. `create` gives `exists` if
  something is at the path, also if all of it is foreign.
- A stale mark in a foreign part stays. The hub sends its `stale` message again after the
  edit, because a subscriber clears its marks below a change.
- A foreign part can be an entry of a list (`/ifs/if[name=e0]`).
- A path that `X` owns in a foreign part is the data of `X`: with P1 on `/a` and `/a/b/mine` and
  P2 on `/a/b`, `delete /a` of P1 removes `/a/b/mine` too.
- A sequence and a scalar have one owner as a whole. If another peer owns a path below
  such a node, the node is a foreign part.
- With a schema, the rule is for the state nodes. A configuration node is a part of the peer
  that writes it ([write-rule-design.md](write-rule-design.md)).
- The rule of an event did not change (my call): the owner of the path sends it, and an
  owner registration of another peer below the path refuses it.

## `on_not_owner: ignore`

| | Result |
|---|---|
| The peer does not own the path of an entry | The hub drops the edit, without an error |
| An entry changes a foreign part | The hub applies the entry, and the foreign part stays as it was |

The reply is `ok` in each case, and it does not say what the hub dropped.

## How the hub does it

`Hub::edit` (`ydb/src/ipc/hub/write.rs`) does the check of the path for each entry. Then
`Hub::apply` looks for an owner registration of another peer below a path of the edit
(`OwnerRegs::others_below`). Most edits have none, and then the store does the edit as before.

If there is one, the hub makes a tree of the owner registrations of the datastore for this edit
(`OwnerRegs::zones`). It tells for a path if the peer owns all at and below it (`Own`), none of
it (`Foreign`), or a part of it (`Mixed`). The store (`TreeStore::apply_owned`,
`ydb/src/ipc/hub/store.rs`) does this for an entry at a `Mixed` path:

1. It goes down the data from the path and notes the highest `Own` nodes, and the highest
   `Foreign` nodes with their content.
2. For `replace`, `delete` and `remove`, it deletes each `Own` node that it noted. It does
   not delete the path as a whole.
3. It merges the payload at the path.
4. It notes the `Foreign` nodes again and compares them with step 1. A node that is new,
   gone or different is a change of foreign data. Without `ignore` this is `not_owner`, and
   the edit is undone. With `ignore`, the store removes the node and puts the content of
   step 1 back.
5. It sets the stale marks of the foreign parts again.

The subscribers get a `change` for each step that changed the store: a delete for each node
of step 2, the payload of step 3, and with `ignore` the nodes that step 4 put back. The
saved data gets the same records.

## Cost

Measured with `measure_owner_check_cost` (`ydb/src/ipc/hub/tests.rs`, a release build, one
machine of the developer, 2026-12-15). P1 owns `/ports`. P2 has one owner registration for
each entry `/ports/pN`, each with three leaves. The time is for one `edit` with its reply.

| Owner registrations of P2 | `merge` below (`/ports/mine/rx`) | `merge` at `/ports` | `replace` at `/ports` |
|---|---|---|---|
| 10 | 0.02 ms | 0.07 ms | 0.07 ms |
| 100 | 0.02 ms | 0.5 ms | 0.5 ms |
| 1 000 | 0.05 ms | 5.9 ms | 5.4 ms |
| 10 000 | 0.6 ms | 128 ms | 91 ms |

- A write with no owner registration of another peer below it does not pay for the rule. Its
  cost with many owner registrations is the search for the owner of the path, which reads each
  owner registration. That search was there before.
- A write above foreign parts costs about 5 to 10 microseconds for each foreign part with
  data. The hub copies each foreign part two times and compares the copies.
- The first version read all the owner registrations for each node, and compared each foreign
  part with each other one. It needed 27 s for 10 000 owner registrations. The tree of the
  owner registrations and a map of the foreign parts removed that.

## Tests

- `ydb/src/ipc/hub/tests.rs`: the rows of the two tables, with the content of the store and
  the messages to a subscriber, an entry of a list, a path of the peer in a foreign part,
  an edit with a good and a bad entry, two foreign parts, and a stale mark in a foreign part.
- `ydb/tests/ipc_hub.rs`: real peers, without and with a schema. A subscriber with local
  data has the content of the hub after each write, and a hub that starts again from its
  saved data has it too.

## Remaining work

- With `ignore`, the reply does not say which parts the hub dropped.
- With `ignore`, a subscriber gets the `change` of the entry with the foreign data that the
  hub did not keep, and then the changes that put the old data back. For a short time its
  copy has data that the hub never had as the result of an edit.
- A subscriber gets a delete for each node that a `replace` or a `delete` removes, and not
  one delete of the path.
- An event at a path with an owner registration of another peer below it is refused.
- The cost for each foreign part can be lower: compare the nodes without a copy, and look
  only at the foreign parts that the payload names. Not started.
- The search for the owner of a path reads each owner registration. With 10 000 owner
  registrations a small write needs 0.6 ms. An index of them is not started.
- The kind of a node (`config true` or `config false`) as a border of a foreign part: a proposal
  is in [datastore-pair-design.md](datastore-pair-design.md) ("The combined datastore").
