# The time and the owner of a node

Status: built on 2026-12-25. The owner decided the aim on the same day.

## Intent

A reader of a datastore can ask two questions about a node:

- When did it change?
- Which program is responsible for it?

The hub keeps the time in the node. It finds the owner from the registrations. Both are for a
reader only. They change no rule of a write, of a load or of `on_lost`.

## Approaches

The owner of a node:

| | Approach | Result |
|---|---|---|
| **A (owner)** | The hub finds it from the paths of the registrations. | No data in the node, and nothing to save. The answer is the owner of now, not the program that wrote the value. |
| B | Each node keeps the name of the owner that wrote it (`source`), and a load does not change the nodes of another source. | It is necessary only if programs share nodes that their paths cannot divide, for example the entries of one list of routes. It needs rules for the load, for `on_lost`, for the order of a list and for the saved data. |

The owner chose A, because one daemon is responsible for one resource. A daemon that is
responsible for a part registers a more exact path, for example `/if/if[name=*]/stats`. The
load of `/if/if[name=*]` keeps that part today
([owner-load-design.md](owner-load-design.md)). If two daemons must fill one list, B is the way
to look at again.

The time of a node:

| | Approach | Result |
|---|---|---|
| **1 (my call)** | a field of `Node` | The time goes with the node in a copy, in a trial and when a change is taken back. |
| 2 | a YANG annotation of the node (`Node::metadata`) | A map of texts for each node is larger and slower. A client can write annotations, and only the hub writes the time. |

## The time: `modified`

- The value is the wall clock time of the hub in milliseconds since 1970-01-01 UTC.
- It changes when the node is made, when its value changes, and when a member of it goes
  away. A write of the same value does not change it.
- A node that does not change keeps its time. This also applies to `replace`, which removes the
  node and writes it again. The hub compares the tree before and after the whole `edit`.
- State that goes away gives no new time to the configuration above it.
- A leaf-list is one node. Each other sequence is one node too, because its entries have no
  lasting name. A read at an entry gives the time of the sequence.
- If the user gives the order of a list, a new order changes the list, and not its entries.
- The time of a load is the time when the hub took the data. The hub does not know when the
  owner got the value.
- A refused change changes no time.
- Each datastore has its own times. A `commit` gives the nodes that it changes in the target
  the time of the `commit`.
- The hub does not use the time to find which of two values is correct, because a clock can
  change.
- The time is not saved. After a start of the hub, a node gets the time when its data came to the
  new hub: from its owner or from the storage peer.

A change of a time alone is not a change. No subscriber and no owner hears of it, and the
version of the datastore stays. The YANG annotations have the same rule
([yang-datastore-design.md](yang-datastore-design.md)).

RFC 8040 §3.5.1 says that the time of a resource changes when a configuration resource within it
changes, and that a change of state does not change it. A reader finds this time: it is the
latest time of the node and of the configuration nodes below it. The rule for a member that goes
away is for this.

## The owner

- The owner of a node is the registration with the most exact path at the node or above it
  ([register-design.md](register-design.md)). If two groups have that path, the node has two
  owners.
- A registration that waits in its group is not in the answer.
- A lost owner is in the answer with a mark, because the hub keeps its paths
  ([owner-load-design.md](owner-load-design.md)).
- A node at a path without a registration has no owner. This also applies after `unregister`.

## The read

A `get` with `metadata: true` gives two more fields in the reply. The data is the same as
without it.

```yaml
modified:
  - {path: "/if/if[name=eth0]", time: 1798156800000}
  - {path: "/if/if[name=eth0]/mtu", time: 1798157000000}
owners:
  - {path: "/if/if[name=*]", name: ifd}
  - {path: "/if/if[name=*]/stats", name: statd, lost: true}
```

- `modified` has the nodes at the path and below it. A node without an entry has the time of the
  node above it. One change gives one time to all its nodes, so the list is short.
- An entry without `time` is a node without a time below a node that has one. If the node at the
  path has no time, it has no entry.
- `content` applies to `modified` too: it has only the nodes of the answer. It does not apply to
  `owners`.
- `owners` has the owners of the path itself, and then the paths of the registrations below it.
  An entry has the `group` too, if there is one.
- If nothing is at the path, `modified` is empty, and `owners` still has the owners.
- The library has `Peer::get_metadata`, and `metadata` of `Request::Get`.
- `ypeer get --metadata` prints both as a second YAML document after the content, with the time
  as text.
- A `change` for a subscriber has neither.
- No message can write a time.

The names are my call.

## The place in the code

`TreeStore::settled` ends each `edit`, `commit` and load. It has the way back from the change: the
old tree, or a note for each place that the change could touch (`undo.rs`). It compares the old
nodes with the new ones and sets the times (`times.rs`). So no other code sets a time. The
removal of the data of a lost owner is no `edit`, and `TreeStore::remove_lost` does the same.

## Cost

Measured on 2026-12-25 (WSL2, release build) with `measure_load_cost` and `measure_edit_cost`,
before and after the change:

| | Before | After |
|---|---|---|
| one node | 112 bytes | 120 bytes |
| load of 10,000 ports, no schema | 113 ms | 111 ms |
| load of 10,000 ports, with a schema | 358 ms | 361 ms |
| `merge` of one leaf | 2.7 µs | 3.6 µs |
| `merge` of one leaf, at the path of a mapping with 10,000 entries | 16.9 ms | 16.5 ms |

An `edit` at a high path costs time for all the data below it, before the change and after it.

## Origin

The hub does not keep `origin` of RFC 8342. It tells the kind of the data (`intended`,
`system`, `learned`), and not the program. A protocol daemon that needs `origin` makes it.

## Tests

`ydb/src/ipc/hub/times_tests.rs` has the tests of the times, `metadata_tests.rs` those of `get`,
and `ydb/tests/ipc_cli.rs` those of `Peer` and `ypeer`.

- a new node, a new value, the same value, a member that goes away, and a `replace` with an equal
  part, with a schema and without one
- a change that an owner refuses, and an `edit` that fails half way: the times are as before
- a `commit` and a load: only what differs gets a new time
- a write that changes only state: the configuration beside it keeps its time
- the owners: the most exact path, two groups at one path, a peer that waits, a lost owner, no
  owner, and a registration below the path
- `get` without `metadata`: the reply has no new field
- the size of a node and the time of a load, before and after

## Remaining work

- `libydbx` and the four bindings have no `metadata`.
- The use in a protocol daemon is not designed: the YANG module with an annotation for the time
  (RFC 7952 §3), and `Last-Modified` of RESTCONF.
