# Local data of a peer

Status: built, in the Rust `Peer`, the C library and the packages.

## Purpose

A program keeps the current values of a part of a datastore, and reads them without a
message to the hub. It registers a **local subscription** on a path. The hub sends the
content of now and then each change. The peer puts them into its local tree. A registration
with the role `subscriber` is a local subscription by default (owner, 2026-12-23). The
reason is in [write-rule-design.md](write-rule-design.md).

A provider that wants the data that it wrote registers as owner of the path and as a local
subscriber at the same path. One registration can have the two roles. The hub sends the
`change` of an edit before the reply of that edit. So the tree has the edit when the edit
function returns.

```text
register (subscriber, local) -> reply -> change ... -> synced -> change ...
                                          |
                                   local data tree <- local read

provider:  register (owner, subscriber, local);  edit -> change (own data) -> reply ok
```

The tree holds the current values. It is not a history, and it does not hold events
(`Peer::event`). It is not the [configuration executor](executor-design.md): it applies
nothing to a system.

## Approaches

The tree is inside `Peer` (owner). Each message goes through `Peer`, so a program cannot
miss one, and all languages get the same behavior.

How the peer learns the lists. A message holds a list as a sequence, and does not say
which leaf is the key. Without the keys the peer cannot merge an entry into the entry that
it has.

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | The hub sends the `!ydb!` tags of its tree in the payload | No new format. Right for a list in a list and for a datastore without a schema. The IPC codec must carry tags. |
| Reduced schema | The hub sends the structure of the registered nodes with the reply | A new format and code to read it. Not for a datastore without a schema. |
| Files | The program loads the YANG modules of the hub | Each program needs the right files and revisions. |

How the data of a provider gets into the tree:

| | Approach | Result |
|---|---|---|
| **Chosen** | Only from a local subscription | The tree has what the hub stored. One message comes back for each write. |
| Kept edit | The peer applies its own edit when the hub replies `ok` | No message comes back. But the tree misses what the hub removes for `when` or `choice` (RFC 7950 §8.2), a new owner of the path, and an edit whose reply timed out. |

A `local` notification for each change was also considered. The owner did not accept it,
because it does not fit the kinds of notification.

## Tags in the payload

The tree of the hub has a tag on each list and leaf-list (`ydb/src/yang.rs`). A datastore
with a schema gets them from the schema. A datastore without one gets them from the paths
of the writes. The merge code reads the tags, not the schema. Today the hub removes the
tags when it sends data, and the IPC codec refuses a message with a tag.

A `register` request with the role `subscriber` has the field `tags`, with the default `true`
(owner). Then the payload of each `change` of the subscription has the tags:

```yaml
type: notify
reg: 1
kind: change
edit: merge
datastore: main
path: /dev:ifs
payload:
  if: !ydb!list:name
    - name: e0
      addr: !ydb!list:ip
        - {ip: 10.0.0.1}
      tag: !ydb!leaf-list [a]
```

- The tags of a list and of a leaf-list go into a message. They are the tags that
  change how data merges.
- The tag `!ydb!presence` of a container with presence goes into a message too (owner,
  2026-12-24). It tells a container without members that is data from the rest of a
  removal. The two trees of an owner need it
  ([transaction-design.md](transaction-design.md), "One tree for an owner"). The peer
  does not send it: `held` data that the peer writes again has the tags of the lists only.
- A tag is allowed only below `payload`. All other parts of a message refuse it, as today.
- A change with a path and no list in its payload has no tag. The peer makes a missing
  list from the predicate of the path, for example `[name=e0]`, as the hub does.
- One value of a leaf-list that comes alone (`tag: a`) goes out as a leaf-list with that
  value. Without the tag the peer keeps it as a leaf, and the next value replaces it.
- With `tags: false` the payload is as it is today.
- The YAML that `Peer` gives to a program has no tags (my call). The parsers of other
  languages can fail on a tag that they do not know.

## Interface

In Rust:

| Item | Meaning |
|---|---|
| `Peer::register(datastore, pattern, Registration::subscriber())` | A subscription with the content of now, kept in the local tree |
| `local: bool` in the `Registration` of `Request::Register` | The same for `Peer::start`. `Registration::subscriber()` and `Registration::owner()` set it ("The copy of an owner"). |
| `local: false` or `initial: false` | The peer keeps nothing. A copy needs the content of now. |
| `Peer::read(datastore, path)` | Read the local tree. No message goes to the hub. |

`read` takes a path without a wildcard. It returns the content as YAML, or nothing if
there is no data, and the stale paths that touch the path. It has no version. If no local subscription touches
the path, it is an error. So a program can tell "no data" from "not kept".

When the hub accepts an `unregister`, the peer removes the data of that subscription.

A subscription without `local` only gives the events, such as that of a peer that passes the
changes on.

## Rules of the local tree

- There is one tree for each datastore. It has no schema. A local subscription keeps the
  subset of the schema that the hub sends, and the peer checks a write without a connection
  with it ([peer-schema-design.md](peer-schema-design.md)).
- A local pattern can have each wildcard of a subscription (owner). A local subscription
  with more than one path keeps the data of each path.
- The tree holds only what a local pattern matches. The hub can send more than the pattern,
  so the peer cuts off the rest. The key leaves of a list entry stay. A read of a path
  above the matched data gives only the kept part.
- A local subscription asks for tags. It is complete
  after `synced`. The function `register` returns then, so a read directly after it has
  the data. A `register` that does not block (`start`) has the data after the event
  `Synced`. The program gets the events as it does without `local`.
- A `change` merges its payload at its path, or deletes the path. A large content comes as
  more than one `change` ([ipc-design.md](ipc-design.md), "Content in parts").
- The peer changes the tree when it reads a message from the socket. This also happens
  while a function of `Peer` waits. So `read` can be newer than the last event that the
  program took.
- Two local subscriptions of one peer can have the same data in one datastore, such as
  `/a/**` and `/a/b`. The peer has one tree for a datastore. The hub sends a change one time
  for each subscription, and the second one changes nothing. When one of the two ends, the
  data that the other one has stays. After the peer connects again, the first content that
  comes removes the data of each subscription that waits for its content.
- If the hub refuses a local subscription, or its reply does not come, it keeps nothing.
- A `stale` notification marks the path. A change at or above the path removes the mark.
- When the connection is lost, the data stays and all of it is stale. A peer with the
  option `reconnect` connects again and gets the content of now again
  ([reconnect-design.md](reconnect-design.md)).

## The copy of an owner

The owner decided (2026-12-24): "a path that a peer subscribes to or owns is in its local
data." An owner registration keeps the data of its paths in the local tree by default.

Why: an owner without a copy does not know the values at its paths. With a copy, a `check`
or an `apply` has the differences only, and the library makes the two trees from the copy
([transaction-design.md](transaction-design.md), "One tree for an owner").

- A registration with the role `owner` has `local` on by default, as one with the role
  `subscriber` has.
- `local: false` turns it off. It is for a peer that only passes the changes on, such as
  `netconfd`, and for a program that keeps the configuration in a form of its own.
- The copy has the nodes of the paths of the registration and all below them: the
  configuration that clients write and the state that the owner writes.
- The hub sends the content of now after the reply to `register`, then `synced`, then each
  change, as for a subscription.
- The hub sends the reply, the content of now and `synced` in one step. It sends no `check`
  and no `apply` to the registration between them. So the copy is complete when the first
  request comes.
- The program gets the reply to `register` when the copy is complete, not when the hub
  accepts the registration. So a program that does not block knows when it can read. If the
  connection is lost before that, the program gets the reply then.
- A `check` or an `apply` comes before the `change` of the same change. The copy is the
  content before the change then.
- A peer of a group that waits keeps its copy too. So the copy is current when the peer
  becomes active.
- `Peer::read` reads the copy.
- Without a copy, the functions that need it are not for that registration (owner,
  2026-12-24). They give an error, as `Peer::read` does now for a path that the peer does
  not keep. The functions are `read` and `trees`, which gives the two trees of a `check` or
  of an `apply`. So a program sees that it asked for data that it turned off.

What this gives also:

- An owner that registers, or that becomes active, has the configuration of its paths. Now
  it gets no content before the first change.
- After the peer connects again, it gets the content of now again. The program can compare
  it with what it applied.

My calls, for the owner to change:

- The program gets no `Change`, `Synced` and `Stale` event for the copy of an owner
  registration. It gets them if the registration has the role `subscriber` too.
- The hub does not know the option. For the copy, the library adds the role `subscriber` to
  the `register` that it sends. So the hub sends the content and the changes as for a
  subscription, and the list of peers shows the registration with the two roles.
- The peer does not write the copy again after it connects again, and the copy does not
  permit a write while the connection is lost ([reconnect-design.md](reconnect-design.md),
  "Restore"). The copy has the configuration that other peers wrote. If the peer wrote an
  old copy again, it would put old configuration over that of the hub. A program that
  wants the restore registers with the role `subscriber` too, as before.
- The copy of an owner has no subset of the schema. The subset is for a write while the
  connection is lost ([peer-schema-design.md](peer-schema-design.md)).
- An owner with a path that the peer cannot read as a pattern keeps no copy, and the hub
  gives the error of the path.
- `ypeer` keeps no copy. It passes each request on to a command.

## C library and packages

| | Local subscription | Local read |
|---|---|---|
| C | each subscriber and each owner. Not with the flag `YDBX_REG_NO_LOCAL` of a `ydbx_registration` | `ydbx_read` |
| C++ | member `local` of `Registration`, default `true` | `read` |
| Python | argument `local` of `register` and of `start`, default `True` | `read` |
| Go | each subscriber and each owner. Not with the field `NoLocal` of `Registration` | `Read` |
| Node | option `local` of `register`, default `true` | `read` |

In each language, a registration without the content of now keeps nothing. The default is
the same for a subscriber and for an owner ("The copy of an owner").

A `ydbx_registration` has `flags` and no member `initial`: 0 gives the content of now, and
`YDBX_REG_NO_INITIAL` does not. `ydbx_register` and a `ydbx_request` take the same
`ydbx_registration`. In Node the worker thread holds
the data, so `read` gives a `Promise`.

`get` reads the hub and waits for a reply. `read` reads the local tree and does not wait.
They stay two functions, because they fail in different ways and only `get` has a version.

## Tests

Each rule above gets a success case and a failure case against a real hub. The main test
compares `read` with `get` of the hub after a series of edits: merge at, above and below
the pattern, replace, delete, lists, a list in a list, leaf-lists, a provider that is
lost, and a datastore with and without a schema (`ydb/tests/ipc_local.rs`).

The copy of an owner: `an_owner_keeps_the_data_of_its_paths_and_reads_it`,
`an_owner_without_the_copy_reads_nothing` and
`an_owner_that_is_a_subscriber_too_gets_the_events` in `ydb/tests/ipc_local.rs`,
`the_copy_of_an_owner_is_not_written_again_after_the_peer_connects_again` in
`ydb/tests/ipc_reconnect.rs`, and
`the_reply_of_an_owner_registration_comes_when_its_copy_is_complete` in
`ydb/src/ipc/peer_tests.rs`.

## Order of work

1. Done: a tree without a schema merges tagged data as the hub tree does
   (`ydb/tests/tagged_merge.rs`).
2. Done: the IPC codec reads and writes the tags of a payload.
3. Done: the hub has the field `tags` of `register`, and sends payloads with tags.
4. Done: `Peer` has the tree, local subscriptions and `read` (`ydb/src/ipc/local.rs`).
5. Done: `libydbx` and the packages.

## Remaining work

- The memory of the copies of many owners was not measured.
- The copy of an owner and the data of a subscription for the restore
  ([reconnect-design.md](reconnect-design.md)) are two kinds of local subscription. An
  owner cannot restore only its state from its copy: the peer does not know which nodes of
  the copy are state.
- The tests of the packages (Python, C++, Go, Node) do not read the copy of an owner. The
  tests of Rust and of C do.
- A `check` or an `apply` that comes after a loss and before the new `synced` finds a copy
  that is not complete. The hub of now sends the three in one step, so this needs a hub
  that sends the content later.
- A sequence without keys above the matched data of a pattern. The peer cannot know the
  keys of its entries, so it cuts them off, and the content of now of two subscriptions
  adds its entries two times. A list that a schema or a path with a predicate made has keys.
- The hub adds the tags to a payload for each change, also for a program that keeps
  nothing. The cost was not measured.
- The order of a user-ordered list that a path makes first. The path does not say
  `ordered-by user`.
- A write below a stale mark leaves the whole mark in the peer. The hub splits it.
- No option that gives the tags to the program. The parsers of other languages refuse
  a tag that they do not know: PyYAML 6.0.1 `safe_load` fails on `!ydb!list:name`.
- A kept edit ("Approaches"), as a later way to save the message that comes back for each write.
- A default subscriber with a bad pattern gets the error from the peer (`invalid`), not from
  the hub (`bad_value`). A subscriber without `local` gets it from the hub.
- No limit on the size of the local tree.
- No save of the local tree to disk.
- Without the option `reconnect`, the data stays stale after a loss.
