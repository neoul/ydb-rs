# `candidate`, `commit`, `discard` and `validate` in the hub

Status: approved and built on 2026-12-13 with approach A. The owner chose approach B on
2026-12-21. B is not built.

Sources: RFC 6241 §7.5 (`lock`), §7.6 (`unlock`), §8.3 (candidate), §8.6 (validate) and
RFC 8342 §5.1.

## Intent

A client prepares a configuration change in a place that the device does not use. Then it
applies all of the change at one time.

## When is a `commit` successful?

| | Approach | For | Against |
|---|---|---|---|
| **A** | When `running` has the new content | possible with the hub as it is | the client reads `operational` to see if the device applied it |
| B | When each program applied it. Else `running` goes back. | the client gets one answer | needs a reply from each program, a time limit and a way back |

The owner chose A on 2026-12-13, and it is built. On 2026-12-21 the owner chose B, for `commit`
and for `edit`. The programs apply the change before `running` changes, so `running` does not go
back. The design is in
[change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack.

## Settings

`commit_to=NAME` makes a datastore a candidate for the datastore `NAME`.

```sh
yhub --schema sys=sys.yang \
  -D running:write_permission=any,schema=sys,content=config \
  -D candidate:write_permission=any,schema=sys,content=config,commit_to=running \
  -D operational:schema=sys,config_from=running
```

The hub does not start in these cases:

- `NAME` does not exist, or is the datastore itself, or has a `commit_to`.
- The candidate or `NAME` does not have `write_permission=any` or `content=config`. The
  conventional datastores share one schema and hold configuration only (RFC 8342 §5.1).
- The two do not have the same schema.
- Two datastores have the same `commit_to`.
- The candidate has `persist` (RFC 8342 §5.1.2: it does not stay after a start).

A candidate accepts content that is not complete, so its default is `validate=syntax`.

A candidate has **changes** after an `edit` of it, until `commit` or `discard`. A candidate
without changes follows `NAME`: it gets the content of `NAME` at the start and after each
`edit` of `NAME`. So a `commit` does not remove a change that another peer made in `NAME`
before this peer started to work. A candidate with changes stays as it is, and its `commit`
replaces the whole content of `NAME`.

A hub with one datastore for configuration and state has no candidate. An `edit` applies at
once, as today ([datastore-pair-design.md](datastore-pair-design.md)).

## Operations

| `op` | Datastore in the request | What it does |
|---|---|---|
| `commit` | the candidate | check all of the candidate, then give `NAME` its content |
| `discard` | the candidate | give the candidate the content of `NAME` |
| `validate` | each datastore with a schema | check all of it. Nothing changes. |

- `commit` changes `NAME` completely or not at all. A subscriber of `NAME` gets only what is
  different. A change in an `ordered-by user` list or in a leaf-list sends the whole list. If `NAME` has `persist`, the change is on the disk before the reply.
- `commit` fails with `in_use` if another peer holds the lock of the candidate or of `NAME`
  (RFC 6241 §8.3.4.1).
- The hub refuses `lock` of a candidate that has changes which are not committed (§7.5).
- When the lock of a candidate ends, by `unlock` or a lost connection, the hub discards the
  changes (§8.3.5.2).
- A refusal of `commit` or `validate` has the error of the first constraint that is not met.
- `commit` and `discard` on a datastore without `commit_to`, and `validate` on a datastore
  without a schema, are `bad_value`.

The library gets `Peer::commit`, `Peer::discard` and `Peer::validate`. `ypeer` gets the
same three commands. `welcome` and `DatastoreInfo` get `commit_to`. `DatastoreSpec` has the field
`commit_to`.

## Tests

Each settings rule and each operation rule gets a success and a failure test through a real
hub.

## Remaining work

- The owner decided on 2026-12-22 that the candidate becomes a shared transaction
  ([transaction-design.md](transaction-design.md)). The settings and the operations of this
  document stay. Not built.
- **A `commit` does not wait for the device (RFC 6241 §8.3.4.1).** The section says:
  - `commit` tells the device to implement the configuration in the candidate.
  - If the device cannot commit all of the changes, `running` MUST stay as it was.
  - If the device succeeds, `running` MUST have the content of the candidate.
  - If another session locks `running` or the candidate, `commit` MUST fail with `in-use`.

  With approach A the hub keeps this for its own checks and its own storage. It does not
  keep it for a program that cannot apply the change later: `running` stays changed, and
  only `operational` shows the difference. `netconfd` must not claim more than this until
  approach B is built.
- Confirmed commit (RFC 6241 §8.4) is not read and not built.
- `copy` between configuration datastores (§7.3) is second in order. `startup` is not
  planned, because `persist` keeps `running`.
- `union_replace` comes with `gnmid` ([yangdb-apply-design.md](yangdb-apply-design.md)).
- The hub accepts `validate=full` for a candidate. If `NAME` then has content that the
  candidate refuses, the candidate does not follow `NAME`. `discard` answers ok and the hub
  only writes a log line.
