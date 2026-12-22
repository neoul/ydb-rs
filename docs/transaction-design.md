# A change of configuration and its owners

Status: the owner decided on 2026-12-22 that an owner gets the old and the new content of its
path, and that a client does not open a transaction. This replaces the decision of the same day
that a client opens and closes a transaction. The code has the form before this decision: the
hub sends a list of differences (the change set), the number `txn` and the request `revert`.
[ipc-design.md](ipc-design.md) ("A change that the owners apply") has the messages as they are
built. "The messages for an owner" below is decided and not built.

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

The owner chose 2 (2026-12-22). Approach 1 is the form in the code now.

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

Decided, not built.

```yaml
type: request
id: 31
op: apply                  # or check
datastore: running
reg: 1
timeout_ms: 4000
old: {mtu: 1500, type: ethernet}     # the content at the path of the registration before the change
new: {mtu: 9000, type: ethernet}     # the content there after the change
```

- `check` asks the owner to examine the change. `apply` asks it to apply the change to the
  device. The reply is `ok` or an error.
- `old` is missing if the path had no content before the change. `new` is missing if the path
  has no content after it.
- To take a change back, the hub sends `apply` again with `old` and `new` the other way. There is
  no request `revert`. The owner needs no memory of the change that it applied.
- There is no number `txn`. The `id` of the request joins a request, its reply and its `cancel`.
- An owner whose two trees are equal gets no request.
- The library gives the two trees to the program. A function of the library gives the list of
  differences of two trees, for a program that handles one node after the other. The code of
  `ydb/src/ipc/hub/delta.rs` moves into the library for this.

## What the hub does for one change

Built, but for the form of the messages. No message shows this to a client.

1. The hub applies the entries of the request to the store, reads the new content, and takes
   the change back (`Backend::trial`). The datastore does not change yet.
2. The hub sends `check` to all owners that handle it, at the same time. If one refuses, the
   client gets its error.
3. The hub sends `apply` to the owners that handle it, the highest `priority` first.
4. If all of them reply `ok`, the hub changes the datastore and answers the client.
5. If one fails, the hub takes the change back from the owners that got an `apply`. The client
   gets the first error.

| # | Point | Decision |
|---|---|---|
| P2 | which owners take part | each owner registration with `check` or `apply` whose content changes at its path or below it |
| P4 | the time limit | the client gives `timeout_ms`. Without it, the setting `txn_timeout_ms` of the hub applies. `Peer` waits two times the limit and 2 s for the reply, because the hub has the time once more to take a change back. |
| P5 | the peer that sends the change owns the path | the hub does not ask it. It knows its own change, and a peer that waits for a reply cannot answer an `apply`. |
| P6 | another change or a `lock` of the datastore during this | `in_use` |
| P7 | the error for the client | that of the owner that refused, `timeout`, or `owner_lost` |
| P8 | an owner in a datastore with `write_permission=any` | valid. The setting tells who can send an `edit`. The owner there does not write the data. It handles `check`, `apply` and `call`. |
| P10 | a `check` or an `apply` that is larger than the largest message of an owner | the change fails with `bad_value` |

The owner confirmed P4, P8 and P10 in words. The other points are decisions of the plan of
2026-12-22.

## Remaining work

- The messages of "The messages for an owner" are not built. The code sends `changes` and `txn`
  in `check` and `apply`, and it sends `revert`. This is so in the hub, `Peer`, `ypeer apply`,
  `libydbx` and the four bindings.
- When the messages change, these parts go away: the number `txn`, the request `revert`, and the
  entries that `Peer` keeps for a `revert`.
- A change of one leaf sends all of the content at the path of the registration two times. The
  cost is not measured. A form with only the changed list entries in each tree is not designed.
- `check` and `apply` are not sent in parts. The `change` notices are
  ([ipc-design.md](ipc-design.md), "Content in parts").
- If an owner must get a mark that an `apply` takes a change back is not decided. `ypeer apply`
  gives its command such a mark now.
- The mark `refuse` in `on_lost` is `bad_value` ([register-design.md](register-design.md)).
- An owner with `initial` does not get all of the configuration as its first `apply`. With two
  trees this is an `apply` without `old`. Not built.
- Among copies of one program (peers with the same name), each owner registration takes part.
  The design names one active copy ([register-design.md](register-design.md)).
- Only the owners at, above or below a path of the entries of the `edit` take part. A change
  that the hub makes at another path as a result, such as the removal of a node whose `when`
  becomes false, reaches no owner of that path.
- For each change with owners, the hub copies the content of the datastore two times (the old
  and the new content) and applies the entries two times. The cost for a large datastore is not
  measured.
- An owner that loses its connection after its `apply` gets no request that takes the change
  back. After it connects again, the library does not compare what the program applied with the
  datastore.
- The owners get the request that takes a change back at the same time. The design names the
  reverse order of `priority`.
- The content does not tell the default that applies after a leaf is deleted. An owner that
  applies must know the defaults of its schema.
- With `--persist-thread`, a write that fails after the last `apply` gives the client
  `storage_failed`, and the owners keep the change.
- `ypeer apply` and `ypeer provide` read the errors of their command in a thread. `ypeer provide`
  waits for a process that its command left in the background. `ypeer apply` does not wait.
- The reply to a request that takes a change back is not used. The client gets the first error,
  and the hub tells nobody that this request failed.
- `Peer` waits 10 s for the reply to a change without `timeout_ms`. With a `txn_timeout_ms` of
  the hub above 4000, a client gives `timeout_ms`, or its wait can end before the reply.
- No `change` notice marks the end of one change.
- `Peer` has no callbacks: a program gets `Incoming::Check` and `Incoming::Apply` from `poll`.
  The stub tool and the executor are not built
  ([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
  of ydb-stack).
- The Go package does not compare `YDBX_ABI_VERSION` with the library when it connects.
- A change of more than one datastore in one request.
- Confirmed commit (RFC 6241 §8.4) is not read.
- Not read: the arguments that a write hook of the original libydb gets (the node of now and
  the new node). [original-libydb.md](original-libydb.md) has the hooks, not their arguments.
- Not read: the private candidate draft of the NETCONF working group, and the documents of Junos
  about `configure private`. They are about approach B.
