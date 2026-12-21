# Transactions in the hub

Status: the owner decided on 2026-12-22 that a client can open and close a transaction. Nothing
is built. The details are a proposal.

Sources: RFC 6241 §8.3 (candidate), as read for [candidate-design.md](candidate-design.md). Not
read: the private candidate draft of the NETCONF working group, and the documents of Junos about
`configure private`.

## Intent

A change of configuration has steps: a client prepares it, the hub examines it, the owners of the
paths apply it to the device, and the datastore gets it. Until now these steps had no common
name. The candidate datastore did the first step. The requests `check`, `apply` and `revert`
pointed at each other with request numbers
([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack). A transaction is the one object for all steps.

## Approaches

| | Approach | For | Against |
|---|---|---|---|
| A | The hub makes a transaction for each `edit` and `commit`. A client does not see it. | no new message for a client | the candidate stays a second mechanism. Each client shares one candidate. |
| **B** | A client opens a transaction, edits in it and commits it. An `edit` without a transaction is a transaction of one step. | one mechanism. Each client can prepare a change of its own. The hub can see that two changes conflict. | the candidate is built again on it. More rules: the life of a transaction, conflicts, reads. |

The owner chose B. A is B with a transaction that the hub opens and commits at once.

## Prior art

Read: the comments of `sr_set_item`, `sr_apply_changes`, `sr_discard_changes`, `sr_validate` and
`sr_has_changes` in `src/sysrepo.h`, commit `d7965f40f76422cd6cca25aa4b5a2e665d713281` of
<https://github.com/sysrepo/sysrepo>. `struct mgmt_msg_txn_req` in `lib/mgmt_msg_native.h`,
commit `48e4c1b614ae2388a51787ca0d758b73285f42eb` of <https://github.com/FRRouting/frr>.

- A sysrepo session keeps its changes until `sr_apply_changes`. `sr_discard_changes` drops them.
  Each session has its own changes. This is approach B.
- `mgmtd` of FRR creates a transaction at its backends with `TXN_REQ`, and each later message has
  its number.

## The operations

```yaml
{op: begin, datastore: running}                 # the reply has txn: 42
{op: edit, txn: 42, edits: [...]}               # the datastore does not change
{op: get, txn: 42, path: /interfaces}           # the content with the edits of 42
{op: validate, txn: 42}
{op: commit, txn: 42}                           # or: {op: discard, txn: 42}
```

| `op` | What it does |
|---|---|
| `begin` | opens a transaction on a datastore with `write_permission=any` and a schema. The hub gives the number. |
| `edit` with `txn` | changes the content of the transaction. The checks are those of `validate=syntax`. |
| `get` with `txn` | reads the content of the transaction |
| `validate` with `txn` | examines all of the content, as a `commit` does. Nothing changes. |
| `commit` | examines the content, asks the owners (`check`, `apply`), then gives the datastore the content |
| `discard` | ends the transaction. Nothing changes. |

- An `edit` without `txn` is one transaction: the hub opens it, edits and commits. The reply of
  the `edit` is the reply of that commit.
- The transaction of a peer ends when its connection ends, as with `discard`.
- A transaction knows the version of the datastore at its `begin`.

## The states

```text
open ──commit──▶ checks ──▶ applies ──▶ done
  ▲                 │           │
  └── failed ◀──────┴─ reverts ◀┘
```

- `open`: the client edits. A datastore can have many open transactions.
- `checks`, `applies`, `reverts`: the hub waits for the owners. A datastore has one transaction
  at most in these states. A `commit` of another transaction waits in a queue, and the hub
  handles it when the first one ends. The hub does not refuse it. The second commit is then
  examined against the result of the first one.
- Two commits with different paths also go one after the other. A constraint of the schema can
  join two paths (a `leafref` to a VLAN that the other commit deletes), and one owner cannot
  apply and revert two changes at the same time.
- After a commit that failed, the transaction is `open` again with its content. The client can
  change it and commit again, or discard it (RFC 6241 §8.3.4.1: the candidate stays).
- The requests to the owners and the `change` notices of a commit have the `txn`. The last
  notice has a mark for the end.

## Two transactions that change the same datastore

The datastore can change between the `begin` and the `commit` of a transaction. Only a change of
the same node is a conflict (owner, 2026-12-22).

| Changes of the datastore after the `begin` | The commit |
|---|---|
| none | goes on |
| at paths that the transaction did not change | puts the changes of the transaction on the new content, then goes on |
| at a path that the transaction changed, or above or below it | fails with `version_mismatch`. The client reads again and decides. |

- Example: A opens a transaction and changes `mtu`. B commits a new NTP server. The commit of A
  keeps the NTP server of B and changes `mtu`.
- The hub examines the joined content as a whole. So two changes at different paths that break a
  constraint together are refused.
- For this, a transaction keeps what it changed, not a copy of the datastore. The hub keeps the
  paths of each commit until no open transaction is older than it.
- A `get` with `txn` gives the content of the datastore of now with the changes of the
  transaction.
- The shared candidate has the rule `overwrite`: the datastore gets the content of the
  candidate, and the other change is lost (RFC 6241 §8.3.4.1, and the hub now). `begin` takes
  the rule in the field `on_conflict`, with `merge` as the default.
- A transaction without an edit follows the datastore, as the candidate does now.

## The candidate is a shared transaction

The setting `commit_to` stays: `-D candidate:commit_to=running` gives the name `candidate` to a
transaction of `running` that the hub keeps, with `on_conflict: overwrite`. It does not end with
a connection. A message with `datastore: candidate` works in that transaction.

| Now | With transactions |
|---|---|
| `edit`, `get`, `subscribe` of `candidate` | the same messages, in the shared transaction |
| `commit` and `discard` of `candidate` | the commit and the discard of the shared transaction. After each of them the hub opens it again. |
| `lock` of `candidate` | as now |
| a candidate without changes follows `running` | a transaction without an edit follows the datastore |

So `netconfd` and the tests of the candidate do not change. The code of the candidate in the hub
goes away.

## Remaining work

- All of this document. Nothing is built.
- The owner chose approach B only. Each other point is a proposal.
- The form in which a transaction keeps its changes (the edits, or the changed nodes), and how
  the candidate with `overwrite` keeps its content. The cost is not measured.
- Two commits at the same time, for changes that have no relation. First the queue must be too
  slow in a measurement.
- An `edit` with `if_version` can use the same rule: refuse only when the paths of the edit
  changed ([ipc-design.md](ipc-design.md), "Versions").
- A limit for the open transactions of one peer, and a time limit for an open transaction.
- A transaction for more than one datastore.
- `subscribe` to the content of a transaction of one client.
- The number `txn` as the version of the datastore
  ([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
  of ydb-stack).
- Confirmed commit (RFC 6241 §8.4) is not read. A transaction with a time limit after `applies`
  can be its base.
- The functions of `Peer`, `ypeer` and the bindings.
- The order of the work: [register-plan.md](register-plan.md), then the transaction of one step
  with `check` and `apply`, then `begin`, then the candidate on it.
