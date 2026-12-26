# A change of configuration and its owners

Status: built. The owner decided on 2026-12-22 that an owner gets the old and the new content of
its path, and that a client does not open a transaction.
[ipc-design.md](ipc-design.md) ("A change that the owners apply") has the messages.

Sources: RFC 6241 §8.3 (candidate), as read for [candidate-design.md](candidate-design.md).

## Intent

A client changes configuration with one request. The hub examines the change. The owners of the
changed paths apply it to the device. Then the datastore gets it. If one owner cannot apply the
change, the device and the datastore stay as they were
([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack has the reasons).

The owner of a path needs more than the nodes that changed. The command for a changed `mtu`
also needs the `type` of the interface, which did not change. So an owner gets two trees, the
content of its path before and after the change, and it reads each of them as it needs.

## Approaches

### Who opens a transaction

| | Approach | For | Against |
|---|---|---|---|
| **A** | One request of a client is one change. The hub asks the owners and answers the request. A client sees no transaction. | no new message for a client. One `edit` has all entries of one change, so nothing more must be joined. | a client cannot prepare a change in more than one request without a candidate |
| B | A client opens a transaction, edits in it and commits it. | each client can prepare a change of its own | more rules: the life of a transaction, conflicts, reads. A NETCONF client has no such operation without a candidate. |

The owner chose A (2026-12-22). One `<edit-config>` of NETCONF is one `edit` request with all of
its entries. The design does not need a candidate. With a candidate, a `commit` is one request
that changes its target, as an `edit` does.

### What an owner gets

| | Approach | For | Against |
|---|---|---|---|
| 1 | a list of differences: `created`, `modified` or `deleted`, the path, the old and the new value | small messages | the owner does not have the new content. It must read the datastore and join the list to it. `revert` needs a message and a number of its own. |
| **2** | two trees: the content at the path of the registration before and after the change | the owner reads each value that it needs. To take a change back is the same request with the two trees the other way. | larger messages. A change of one leaf sends all of the content at the path two times. |

The owner chose 2 (2026-12-22).

### Who makes the new content

| | Approach | For | Against |
|---|---|---|---|
| **H** | The client sends the entries of the `edit`. The hub applies them and has the old and the new content. | one step in the hub, with the checks of the schema. No other change can come between. | none found |
| C | The client reads the content, applies the operations and sends the new content. | the hub does not know the operations | another client can change the content between the read and the write. Each client must have the code of the operations. |

The owner chose H (2026-12-22). The hub does this now (`Backend::trial`).

## Prior art

Read: the comments of `sr_set_item`, `sr_apply_changes`, `sr_discard_changes`, `sr_validate` and
`sr_has_changes` in `src/sysrepo.h`, commit `d7965f40f76422cd6cca25aa4b5a2e665d713281` of
<https://github.com/sysrepo/sysrepo>. `struct mgmt_msg_txn_req` in `lib/mgmt_msg_native.h`,
commit `48e4c1b614ae2388a51787ca0d758b73285f42eb` of <https://github.com/FRRouting/frr>.

- A sysrepo session keeps its changes until `sr_apply_changes`. `sr_discard_changes` drops them.
  Each session has its own changes. This is approach B.
- `mgmtd` of FRR creates a transaction at its backends with `TXN_REQ`, and each later message has
  its number.

## The messages for an owner

The messages and their fields are in [ipc-design.md](ipc-design.md) ("A change that the owners
apply"). The reasons for their form:

- `check` and `apply` have `changes`, the list of differences at the paths of the
  registration. The reasons are in "One tree for an owner".
- To take a change back, the hub sends `apply` again with the list the other way and with
  `back: true`. There is no request `revert`. The owner needs no memory of the change that it
  applied.
- There is no number `txn`. The `id` of the request joins a request, its reply and its `cancel`.
- An owner without a difference at its paths gets no request.
- The hub makes the list (`ydb/src/ipc/delta.rs`). The values have the tags of the schema. The
  tag `!ydb!presence` (owner, 2026-12-23) tells a container with presence from a container
  without it. `Peer` removes the tags from the values that the program gets.

## The paths of an owner

The paths of a registration are in [register-design.md](register-design.md) ("The paths of an
owner that examines or applies"). The reasons for the form of the message:

- An owner that names only its nodes gets only the differences of these nodes. A change of one
  leaf sends one entry.
- The limit of the size is for all entries together.
- One change is one request, also for a change of more than one node. So an owner can examine
  a rule between two nodes, and it can run one batch for one `commit` (owner, 2026-12-23). The
  other approach was one request for each node. With it, the owner does not know where the
  change ends.

## One tree for an owner

Built. The owner decided this on 2026-12-24, in three steps:

1. "An `apply` gets a part of the tree from the root, not a value for each path. Then the
   owner sees the data that it needs."
2. The tree has all nodes of the paths of the registration, also those that stay.
3. An owner keeps the data of its paths in its local tree by default
   ([local-data-design.md](local-data-design.md), "The copy of an owner"). So the hub sends
   only what changes, and the library makes the two trees.

An owner of `/a/c` and `/b/d` gets this for a change of `x`:

```yaml
# the message
op: apply
changes:
  - {op: modified, path: /a/c/x, old: 1, new: 2}

# what the library gives the program
old: {a: {c: {x: 1, y: 7}}, b: {d: 5}}
new: {a: {c: {x: 2, y: 7}}, b: {d: 5}}
```

| | What the owner gets | Good | Bad |
|---|---|---|---|
| T | one entry for each node that changes, with all its content | no copy in the peer | the owner puts the parts together by their paths. It does not see a node of its paths that stays. The hub copies and compares the content for each owner. |
| U | one tree with the nodes that change, in the message | one tree | the owner does not see a node of its paths that stays |
| V | one tree with all nodes of the paths, in the message | the owner sees all its data | an owner with a pattern gets each entry two times for a change of one entry |
| **X** | the differences in the message. The library makes the two trees of V from the copy of the owner. | the owner sees all its data. A small message. | the peer keeps a copy of the data of its paths |

The owner chose V for what the program sees, and then the copy, which gives X
(2026-12-24). T was the form before it.

Rules for the message (the fields are in [ipc-design.md](ipc-design.md), "A change that the
owners apply"):

- `check` and `apply` have `changes`: the list of differences of the nodes of the paths of
  the registration.
- The hub makes the list.
- An owner takes part if its list has one entry at least.
- To take a change back, the hub sends `apply` with the list the other way.
- The order of `apply` uses this list ([write-rule-design.md](write-rule-design.md)).
- The form is the same for an owner with a copy and for an owner without one. The hub does
  not know if a peer keeps a copy.

Rules for the library:

- The program gets the list of differences with each event.
- With a copy, `Peer::trees` gives `old` and `new`. Each is one tree from the root with all
  nodes of the paths of the registration. `old` is the copy. `new` is the copy with the
  list applied.
- The tree has the nodes above a node of a path: the containers, and the list entries with
  their keys. It has no other member of them.
- For an `apply` that takes a change back, `old` is the copy with the first list applied, and
  `new` is the copy.
- A tree without data is none. The names in a tree are those that a `get` gives, without the
  names of the modules.
- A container with presence without members is in a tree (owner, 2026-12-24: "the tag
  chooses what goes away"). The hub puts the tag `!ydb!presence` into the content of now
  and into each `change` of a subscription with tags, and into the values of the list of
  differences. The copy keeps the tag. A mapping without members and without the tag is the
  rest of a removal: it is not in a tree, as it is not in a `get`. A list and a leaf-list
  without entries are not in a tree.
- Without a schema, a mapping is a node (owner, 2026-12-24: "delete to the node of the
  path only"). One that comes or goes is one entry of the list
  ([ipc-design.md](ipc-design.md)). A mapping without members is data, and the hub keeps
  it after the removal of its last member. So it is in a tree if it is at a path of the registration or
  below one. A mapping above the paths that has no member in the tree is not in it.
- The copy does not change with a `check` or an `apply`. It changes with the `change` notice
  that the hub sends when the datastore has the change. So after a change that fails, the
  copy is correct without more work.
- Without a copy (`local: false`), the program gets the list only, and `Peer::trees` gives
  the error `invalid` ([local-data-design.md](local-data-design.md)).

My calls, for the owner to change:

- The message of an `apply` that takes a change back has `back: true`, and the event of the
  library has `back`. The library needs it to know which of the two trees is the copy. A
  program can use it to tell the two cases.
- The program asks for the trees with a function (`Peer::trees`, `ydbx_change_trees`). An
  event does not carry them. So a program that uses only the list pays nothing for the trees.
- The program must ask before it answers the event. After the answer, and after a `cancel` of
  the hub, the function gives the error `invalid`: the peer drops the list then.
- Without a schema, the hub puts the tags of its lists into the values. A peer needs them to
  apply an entry of a list to its copy.
- With a schema, the copy knows a container with presence only by its tag. So a subscriber
  that is not `Peer` and that asks for tags gets the tag `!ydb!presence` in each `change`.
- In libydbx, the event has no `contents`, and it has `back`.
  `ydbx_change_trees` gives the two trees as YAML text. The four packages have a function
  `trees` (`Trees` in Go).
- `Peer::request_trees(from, id)` gives the trees for a program that keeps only the two
  values of an event. libydbx uses it.

Tests: `ydb/tests/ipc_apply.rs` (the list and the two trees, only the data of the paths, no
trees without a copy, the tree after a change, a container with presence without members, a
mapping without members without a schema, no tag for a program), `ydb/src/ipc/hub/tags.rs`
(the tag of a container with presence), `ydb/src/ipc/hub/txn_tests.rs` (the list of
the hub, the list the other way, the tags), `ydb/src/ipc/delta_tests.rs` (without a schema, a
mapping that comes or goes and a mapping that stays), `ydb/src/ipc/peer_tests.rs` (no tags and no names of modules in the values),
`ydb/src/ipc/message.rs` (the fields and a bad list), `ydb/tests/ipc_cli.rs` (`ypeer own`),
`ydbx/tests/c/apply.c` and the `apply` tests of the four packages.

## What the hub does for one change

No message shows this to a client.

1. The hub applies the entries of the request to the store, takes the new tree and the paths
   that the change touched, and takes the change back (`Backend::trial`). The datastore
   does not change yet. "The differences from the two trees" tells how the hub makes the
   list of each owner.
2. The hub sends `check` to all owners that handle it, at the same time. If one refuses, the
   client gets its error.
3. The hub sends `apply` to the owners that handle it, in the order of `priority`. The owners
   that only remove nodes have the opposite order ([write-rule-design.md](write-rule-design.md),
   "More than one owner of a node").
4. If all of them reply `ok`, the hub changes the datastore and answers the client.
5. If one fails, the hub takes the change back from the owners that got an `apply`, in the
   opposite order of the `apply` requests. The client gets the first error.

| # | Point | Decision |
|---|---|---|
| P2 | which owners take part | each owner registration with `check` or `apply` whose content changes at its path or below it. This includes a node that a delete of RFC 7950 §8.2 removes, at a path that the request does not name. |
| P4 | the time limit | the client gives `timeout_ms`. Without it, the setting `txn_timeout_ms` of the hub applies. `Peer` waits two times the limit and 2 s for the reply, because the hub has the time once more to take a change back. |
| P5 | the peer that sends the change owns the path | the hub does not ask it. It knows its own change, and a peer that waits for a reply cannot answer an `apply`. If each entry is at its own paths, the setting `owner_edit` of the hub tells what the other owners get ([owner-edit-design.md](owner-edit-design.md)). |
| P6 | another change or a `lock` of the datastore during this | `in_use`. With `owner_edit: accept`, the push of an owner gets `ok` with the warning `in_use`, and the hub asks for its data when the change ends. |
| P7 | the error for the client | that of the owner that refused, `timeout`, or `owner_lost` |
| P8 | an owner of a configuration node | valid. Each peer can send an `edit` for the node. The owner does not write it. It handles `check`, `apply` and `call`. |
| P10 | a `check` or an `apply` that is larger than the largest message of an owner | the change fails with `bad_value` |

The owner confirmed P4, P8 and P10 in words. The other points are decisions of the plan of
2026-12-22.

## The cost of one change

Measured on 2026-12-24 with the test `the_time_of_a_change_of_a_large_datastore` of
`ydb/src/ipc/hub/txn_tests.rs`, in a release build: one datastore with a schema, one list,
20 owners with `apply`, and a change of one leaf. One owner has the pattern
`/ports/port[name=*]`. The time is that of the hub for one change, without a network.

| Entries of the list | Time for one change |
|---|---|
| 1 000 | 5.1 ms |
| 10 000 | 62 ms |

The parts of the time for 10 000 entries:

| Part | Time |
|---|---|
| the copy of the tree before the change | 4 to 6 ms |
| the entries of the request | less than 0.1 ms |
| the check of the whole tree with the schema, in `Backend::trial` | 50 to 60 ms |
| the list of differences of one owner | less than 0.5 ms |

- The list of differences does not grow with the datastore. It grows with the change.
- The check of the whole tree with the schema is the largest part. In this test it runs one
  time for one change. "The write of a change that the owners accepted" tells when it runs
  two times. With a second check in the write, the time for 10 000 entries was 115 ms.
- With a candidate that follows the datastore, the time for 10 000 entries is 66 ms
  ([candidate-design.md](candidate-design.md)).

## The differences from the two trees

The owner decided this on 2026-12-24: the hub compares the tree of the datastore before and
after the change, and it starts at the paths that the change touched. The tree has a list
as a map of its entries, so the hub finds an entry by its key.

The steps for one change:

1. The store keeps its tree, applies the entries and the deletes of RFC 7950 §8.2, and gives
   the new tree and the paths that it touched (`Backend::trial`). Then the store has its
   first tree again. A touched path is the path of an entry of the request, or the path of
   a node that §8.2 deleted.
2. The hub takes the owner registrations with `check` or `apply` that are at a touched
   path, above it or below it.
3. For each path of an owner and each touched path, the hub finds the nodes of the owner
   that are at the touched path, above it or below it (`nodes::near`). It follows the
   touched path with the maps of the tree. Below the end of the touched path, it looks at
   each member that the pattern matches. It does this in the two trees.
4. For each node that it found, the hub makes the value of the node before and after, with
   its tags, and makes the list of differences from the two values.

- A node of an owner that is not at a touched path, above one or below one does not change.
  The hub does not look at it.
- The nodes of one path of an owner come in the order of their paths.
- The tests of the hub make the list a second time, from all the content of the datastore
  as values of a message, and compare the two lists (`txn::former`). So each test of a
  change checks that no entry is lost.

My calls:

- The second way of the tests stays in the code of the tests as the reference.
- The value of a node of an owner is copied as a whole. An owner of a large container above
  the change (`/ports` for a change of one port) costs the size of that container for
  each change. An owner that names the entries (`/ports/port[name=*]`) costs one entry.
- If no owner is at a path of the request and `Backend::trial` fails, the edit runs without
  the owners and gives its error as it does without owners.

## The write of a change that the owners accepted

`Backend::trial` makes the tree after the change and checks it with the schema. When each
owner answered `ok`, the store takes that tree (`Backend::adopt`). Then it does not apply
the entries again and does not check the tree again. A `commit` always uses this way. An
`edit` uses it only if the store does not need the rule of the owners for the write (see
the last item of the list).

- `Backend::trial` gives the tree, the list of what changed, and the marks of the store
  after the change. It also gives the number of writes of the store at that time.
- `Backend::adopt` takes the tree only if the number of writes of the store is the same.
  Each write of the tree adds one to this number. If the numbers differ, the store applies
  the entries as an edit (`Backend::edit_owned`). An owner that goes away with
  `on_lost: remove` is such a write.
- The files, the version, the notices and the take back after a failed write of the files
  are those of an edit.
- An `edit` can have the data of another owner below a path of an entry. Then the store
  applies the entries as an edit, and the check with the schema runs a second time. An edit
  keeps that data ([write-rule-design.md](write-rule-design.md)), and `Backend::trial` does
  not. The hub takes this way in two cases. In the first case, another peer has an owner
  registration below a path of an entry. In the second case, the datastore has a schema and
  an entry is at a node that is not only configuration.

My call: the transaction keeps the tree while the owners answer. This is one more copy of
the datastore in memory for that time.

## Remaining work

- For an `edit` with an entry above an owner registration of another peer, or at a node with
  state, the check of the whole tree with the schema runs two times: in `Backend::trial` and
  in the write ("The write of a change that the owners accepted").
- The check with the schema covers the whole tree for each change, not only the part that
  changed ("The cost of one change").
- An owner of a container above a change gets the value of the whole container copied for
  each change ("The differences from the two trees").
- `Peer::trees` makes a copy of the data of the datastore that the peer keeps, for each call.
  The cost is not measured.
- With a schema, a `get` gives a container without presence that lost its last member as
  a mapping without members (`opt: {}`). The trees and the list of differences do not have
  it. Found on 2026-12-24 with `ydb/tests/ipc_apply.rs`, not corrected.
- A request that the hub cancelled has no trees. An owner that gets the `cancel` before it
  asks for the trees gets the error `invalid`.
- With a schema, the local tree keeps the name of the module at the first level. `Peer::trees`
  removes it. It is not checked that `Peer::read` of `/` gives the names of a `get`.
- The entries of one request must fit into the largest message of the owner. If they do
  not, the change fails with `bad_value`.
- The cost of a change for many registrations is not measured.
- Two registrations of one peer that match the same node each get a request.
- The list of differences goes into the members of an `anydata` node, and of each mapping that
  the schema does not know. No tag marks them as one entry.
- In a datastore with a schema, `Peer` removes the text before `:` from each member name of
  a value and of a tree. A member of an `anydata` node with `:` in its name loses that part.
  Two members of one node whose names differ only in that text keep it.
- An owner that registers while a change is on its way to the owners does not get that
  change. The hub does not refuse the registration: `Peer` drops a registration that the
  hub refuses when it connects again ([reconnect-design.md](reconnect-design.md)).
- An owner that ends its registration after it got a request stays in that transaction. The
  hub waits for its answer.
- An owner with `initial` does not get all of the configuration as its first `apply`. With two
  trees this is an `apply` without `old`. Not built.
- An owner that loses its connection after its `apply` gets no request that takes the change
  back. After it connects again, the library does not compare what the program applied with the
  datastore.
- The content does not tell the default that applies after a leaf is deleted. An owner that
  applies must know the defaults of its schema.
- `ypeer own` reads the errors of its commands in a thread. For `--get`, it waits for a
  process that the command left in the background. For `--check` and `--apply`, it does not.
- The reply to a request that takes a change back is not used. The client gets the first error,
  and the hub tells nobody that this request failed.
- `Peer` waits 10 s for the reply to a change without `timeout_ms`. With a `txn_timeout_ms` of
  the hub above 4000, a client gives `timeout_ms`, or its wait can end before the reply.
- No `change` notice marks the end of one change.
- `Peer` has no callbacks: a program gets `Incoming::Check` and `Incoming::Apply` from `poll`.
  The stub tool and the executor are not built
  ([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
  of ydb-stack).
- A change of more than one datastore in one request.
- Not read: the arguments that a write hook of the original libydb gets (the node of now and
  the new node). [original-libydb.md](original-libydb.md) has the hooks, not their arguments.
- Not read: the private candidate draft of the NETCONF working group, and the documents of Junos
  about `configure private`. They are about approach B.
