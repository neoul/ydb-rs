# The source and the time of each node

Status: design, not built. The owner decided the aim and the main rules on 2026-12-25.

## Intent

Each node of a datastore gets two marks of the hub:

- `source`: the name of the owner that is responsible for the node.
- `modified`: the time of the last change of the node.

The first use is the load of an owner ([owner-load-design.md](owner-load-design.md)). Two
owners can have one path. Today the load of one owner removes the nodes that the other one
wrote, because the hub does not know who wrote them:

```text
the hub:           /if/eth0 {up: true, rx: 100}     ifd wrote up, statd wrote rx
the load of ifd:   /if/eth0 {up: true}
today:             rx goes away
with source:       rx stays, because its source is statd
```

The second use is the loss of an owner. The hub can mark the nodes of that owner `stale` also
if another owner has the same path.

## The concept

A client does not change the data of an owner. Its `edit` is a request for `apply`. The owner
applies the change, and the hub takes the new value after the `ok` of the owner. So a source is
always an owner, and never the client that sent the `edit`.

```text
ui:   edit mtu: 9000  ->  hub: apply to ifd  ->  ifd: ok  ->  hub: mtu 9000, source ifd
```

A node has no source if no owner is responsible for it, for example configuration at a path
without an owner.

## Approaches

How a write sets the source:

| | Approach | Result |
|---|---|---|
| A | A change below a node also sets the source of the nodes above it. | `statd` writes `rx` each second, so `eth0` has the source `statd`. The load of `ifd` cannot remove the `eth0` that `ifd` made. Each write changes all the nodes above it. |
| **B (owner)** | A node keeps its source until the node itself changes. | `eth0` stays of `ifd`. A write changes only its own nodes. |
| C | A node has a list of sources: each owner that answered `ok`. | It answers one more case ("Limits"), with more data and more rules. The owner refused it. |

Where the hub keeps the marks:

| | Approach | Result |
|---|---|---|
| **1 (my call)** | two fields of `Node` | The marks go with the node in a copy, in a trial and when a change is taken back. Each node is larger. |
| 2 | the YANG annotations of the node (`Node::metadata`) | They exist, but a map of texts for each node is larger and slower. A client can write annotations, and only the hub writes the marks. |
| 3 | a table from path to marks beside the tree | The node stays small. Each change of the tree must change the table too, and a mistake makes the two differ. |

## The marks

### `source`

- The value is the group of the registration, or else the name of the peer. The id of a peer
  is a new one at each connection, so it is not used. A group has one name for the active peer
  and its standby copies, so the peer that takes over is the source of the data that is there.
- Two programs with one name are one source.
- A source is valid if a registration of that program has a path at the node or above it. The
  registration of a lost owner counts, because the list of owners keeps it. A source that is
  not valid is the same as no source. So the data of a program that did `unregister` has no
  protection, and the next load can remove it.

### `modified`

- The value is the wall clock time of the hub in milliseconds.
- It changes when the node is made, when its value changes, and when a member of it goes
  away. A write of the same value does not change it.
- The hub does not compare two times to find which value is correct. A clock can change, and
  the hub does not know when an owner got the value that it gives. The time is for a reader.
- RFC 8040 §3.5.1 says that the time of a resource changes when a configuration resource
  within it changes. The hub computes this at a read: the latest time of the node and of the
  configuration nodes below it. The rule for a member that goes away is for this.

A change of a mark alone is not a change. No subscriber and no owner hears of it, and the
version of the datastore stays. The YANG annotations have the same rule
([yang-datastore-design.md](yang-datastore-design.md)).

## How each operation sets the source

| Operation | The source of a node that it makes or changes |
|---|---|
| a write of an owner at its own path | the writer |
| an `edit` or a `commit` of another peer: the node is there and its source is valid | it stays |
| the same, and the node is new or has no valid source | the responsible owner, or none |
| a load, or the answer to a `get` with `refresh_ms` | the owner that gives the data |
| a `call` | none. A `call` does not change the datastore. If the owner writes the result, the first row applies. |

- An owner writes at its own path if one of its registrations has the most exact path at the
  node. For each other node it is a client.
- The responsible owner of a node is the one with the most exact path, then with the highest
  `priority`, then the first one. `call` uses the same order.
- A node that does not change keeps its marks. This also applies to `replace`, which removes
  the node and writes it again. The hub compares the node before and after the change.
- The key of a list entry has the marks of the entry.
- A leaf-list is one node. A sequence without the tag of a list is one node.

## A load

These rules come after the rules of today. The part of a more exact registration stays as it
is ([write-ownership-design.md](write-ownership-design.md)). For each other node at the paths
of the registration:

| The node in the hub | The load has the node | The load does not have it |
|---|---|---|
| its source is the owner of the load | the hub takes the value | the node goes away |
| no valid source | the hub takes the value, and the owner is the source | the node goes away |
| the source is another owner | the node stays as it is | the node stays |

- The owner of a load often gives its last copy of the data back. That copy can have old
  values of another owner, so the hub does not take them.
- If a node goes away and a node below it has another source, the node stays with that part
  only. It then has no source. The next load without it removes it, if nothing is below it.
- The rule "the owner is the source at a connection" stays. A value that a client changed has
  the source `ifd`, so the load of `ifd` replaces it.
- If the value of a load differs from the value of another source, the hub writes a debug
  line in its log. `loaded` has no warning.

An owner that wants to take a node from another owner writes it with an `edit`.

## The loss of an owner

`on_lost` applies to the state nodes whose source is the lost owner. It does not wait for
the last registration with that path. The other conditions stay: a group with another peer
keeps the data, and configuration has no `on_lost`.

## Saved data

A datastore with `persist` saves the marks. Without them, the first load after a start of the
hub removes the nodes of the other owners.

- `snapshot.yaml` gets a second YAML document with the marks. A record of `log` gets the marks
  of the nodes that it changed ([persist-design.md](persist-design.md)).
- An entry has a path, a source and a time. A node without an entry has the marks of the node
  above it. One `edit` gives one time to all its nodes, so the list is short.
- Data that an older hub saved has no marks. It loads, and its nodes have no source.
- A load that changes only a source adds a record.
- The saved copy of `restore=after_load` has no marks. Its data goes into the datastore as a
  change, and that change sets them.

## A read of the marks

- A `get` with `marks: true` gives the field `marks` in the reply: the same list as in the
  saved data. The data does not change. Without the field, the reply is as today.
- `ypeer get --marks` shows the list.
- A `change` for a subscriber has no marks.
- No message can write a mark. An `edit` with a source is not possible.

## Origin

The hub does not keep `origin` of RFC 8342. `origin` tells the kind of the data (`intended`,
`system`, `learned`), and `source` tells the program. A protocol daemon that needs `origin`
makes it.

## Limits

Two owners have the same path, and a client makes a new node there. Both answer `ok`, because
each owner must answer `apply`. The hub cannot know which one applied the node. It takes the
owner with the highest `priority`, then the first one. If this is the wrong one, the load of
that owner removes the node. To prevent this, each program registers the nodes that it
handles, with a more exact path.

## Order of the work

1. The fields of `Node`, and the function that sets them from the node before and after a
   change. The hub sets the marks at each write.
2. The load and the answer to a `get` with `refresh_ms` use the source.
3. `on_lost` uses the source.
4. The marks in the saved data.
5. `get` with `marks`, `Peer` and `ypeer`.

Steps 2 and 4 go into `main` together: without step 4, the marks are lost at a start.

## Tests

- each row of the two tables above, with a schema and without one
- a write of the same value, and a `replace` with an equal part: the marks stay
- a change that an owner refuses: the marks are as before
- a group: the standby peer takes over, and its load removes a node of the peer before it
- `unregister` of the source: the load of another owner removes the node
- a lost owner: its nodes are `stale`, the nodes of the other owner of the path are not
- a start of the hub: a load removes no node of another owner. Data without marks loads.
- `get` with `marks`, and no marks without it
- the size of a node, the time of a load and the size of a snapshot, before and after

## Remaining work

- All steps. Nothing is built.
- An `ordered-by user` list with entries of two sources: the load of one owner has an order
  for its own entries only. The place of the other entries is not decided.
- The YANG module with the annotations for a protocol daemon (RFC 7952 §3), and the use in
  RESTCONF, are not designed.
- The cost is not measured. A node grows by about 24 bytes.
- `libydbx` and the four bindings have no `marks` in step 5.
