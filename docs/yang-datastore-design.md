# Plan: ydb-rs as a store for YANG data

Status: plan, 2026-12-09. Nothing here is built yet. Decisions marked **open** are not made.

## Goal

Store and manage YANG-modeled data in ydb-rs. The data lives in one data tree, and a
schema can be attached at a path other than the root, at several paths if needed (for
example `/datastores/running` and `/datastores/candidate` with the same modules).

NETCONF or gNMI may be built on top later, or ydb-rs may only be the interface they use.
That is **open** and not a requirement now. What the design must not do is rule either out.

## Non-goals (for now)

- A NETCONF or gNMI server, or any protocol parsing.
- XPath (`when`, `must`); it stays an open item of the YANG work.
- RFC 8528 in full (`/schema-mounts` and yang-library data, `parent-reference`). Its
  vocabulary and the "mount jail" rule (paths in the mounted schema are relative to the
  mount point, RFC 8528 §4) are used; the rest is not needed to store data.

## Phases

| # | Phase | Result |
|---|---|---|
| 1 | Schema at a path | Attach a loaded schema at one or more paths. Reading, writing, validation and path lookup below that path use the attached schema. The mounted schema sees only its own subtree (mount jail). |
| 2 | Encodings | Read and write a mounted subtree as YAML (exists), RFC 7951 JSON, XML, and CBOR. Module-qualified names are resolved against the mounted schema. |
| 3 | Datastore layer | Named stores such as running, candidate, startup: copy, replace, discard, diff, save to and load from a file, per-store lock. gNMI-style get/set/delete on a path. |

Each phase is a feature branch and one pull request (AGENTS.md). Phase 1 comes first
because 2 and 3 need to know which schema applies to a path.

## Decisions

Made (2026-12-09, owner):
1. **Attach by path** (`attach(path, schema)`, wildcard for list entries), not by declaring a
   mount point in the parent module.
2. **One schema value shared** by all paths it is attached at. Per-path copies only if a
   store needs different features (then `set_features` on a copy).
3. **XPath** (`when`, `must`) is implemented first, on branch `yang-xpath`
   (`xpath-design.md` there).

Open:
- What "store" means for persistence: snapshot file, a log of `Change`s, or both.
- Transaction unit for commit and replace: a whole store, a subtree, or any path. (Asked.)
- Where encodings live: in the `ydb` crate or a separate crate.
- Module revisions and namespace-aware `leafref` (README) are decided together with the
  attach design, because both depend on how a module is identified at a path.

## Standards to download and read before each phase (AGENTS.md)

| Phase | Document | State |
|---|---|---|
| 1 | RFC 8528 YANG Schema Mount | in `standards/`; §3.1-3.3, §4, §5 read, §3.4, §9 and the appendices not read |
| 1 | RFC 8525 YANG Library | in `standards/`; not read in full |
| 2 | RFC 7951 JSON encoding | in `standards/`; not read in full |
| 2 | RFC 7950 XML encoding of data (§7 per statement) | in `standards/`; not read |
| 2 | A CBOR encoding for YANG data, and RFC 8949 (CBOR) | not downloaded; the RFC number of the YANG-CBOR document is to be verified |
| 3 | RFC 8342 NMDA, RFC 6241 NETCONF (datastore operations), RFC 5717 partial lock | in `standards/`; RFC 6241 §7.5, §8.3.1, RFC 5717 §2.1-2.2, §2.4-2.6, RFC 8342 §5-5.2, §6, §7 read; the rest not read |
| 3 | gNMI specification | not downloaded; it is not an RFC |

## Not part of this plan

The unfinished YANG 1.0/1.1 items are tracked in the README ("미완료 항목") and in
`yang-1.0-vs-1.1.md`: XPath, module revisions, namespace-aware leafref, features in the CLI
and bindings, `if-feature` in `refine`, `value` of restricted enums, leaf-list duplicates.

## Considerations

Design points that are not work items. Recorded 2026-12-09.

- **Stores are separate `Ydb`s, not paths in one tree.** The plan's goal was one data tree
  with the same schema attached at `/datastores/running` and `/datastores/candidate`.
  `Datastores` (`ydb/src/store.rs`) instead holds one `Ydb` per store, each with its own
  root schema (`set_schema`). This was my call during Phase 3, not an owner decision, and
  it was not put to the owner as a choice.
  - Why: transactions clone a store and restore it on failure, which is simple for a whole
    `Ydb`; `copy`/`commit`/`discard` replace one tree with another; validation of a store
    is one `Ydb::validate()`; snapshot and log files are per store.
  - Cost: `Datastores` does not call `attach` or expose it, so schemas cannot be mounted
    below a store's root, and the Phase 1 mount feature is not used by Phase 3. Locks,
    transactions and `diff` work on paths and are unaffected by mounts; validation covers
    mounts only if the store's `Ydb` has them.
  - Options if this is revisited: (1) keep separate `Ydb`s and let `Datastores` take
    per-store attach lists (small change); (2) one `Ydb` with the stores at
    `/datastores/<name>` and the schema attached at each (matches the plan; persistence,
    lock paths and `copy` as subtree copy would be reworked).

## Differences from RFC 5717 and RFC 8342

Found when reading both (2026-12-09).

RFC 5717 (partial lock). Decided by the owner on 2026-12-09, and done:
- A whole-store lock and a subtree lock refuse each other whoever asks, the holder's own
  session included (§2.4.1). Overlapping subtree locks of one session are allowed, each
  with its own id; the overlap stays protected until all are released.
- Every lock has a `lock-id` (`u32`), unique among held locks; the caller may pass one to
  `lock_subtree`, else one is generated. `unlock_id` removes that lock only and fails with
  `InvalidValue` if the session does not own it (§2.4.2).
- Errors follow §2.4.1.1 and §2.5: `Error::LockDenied` (`lock-denied`, with the owner's
  session id: `lock_owner()`) for a refused lock request, `Error::InUse` (`in-use`, app-tag
  `locked`) for a refused write, `Error::InvalidValue` (`invalid-value`); `error_tag()` and
  `error_app_tag()` give the NETCONF names.
- Reads are never refused (§2.4.1).

Kept different on purpose (owner, 2026-12-09):
- Subtree locks are allowed on every store, not only `running` (§2.1, §2.6.1, §2.6.3).
- A lock covers a path, not the node set the select expressions returned at lock time
  (§2.4.1): entries created later below the path are protected, a deleted node stays in
  the scope. The owner finds this more consistent with path-based transactions.

Not done: XPath or Instance Identifier `select` and several selects in one request
(§2.4.1.1; ours takes one path), `no-matches` (a path needs no existing node), denying a
lock during an outstanding confirmed commit (§2.6.2; no confirmed commit exists), locks
ending with the session by themselves (§2.1; the caller must `release`).

RFC 8342 (NMDA):
- `running` MUST always be valid (§5.1.3): matches our validation of `running` after every
  transaction. For `startup` and `candidate` RFC 8342 states no such rule, but RFC 7950
  §8.3.3 does: `running` and `startup` are validated at the end of `edit-config` and
  `copy-config`, `candidate` only at `commit` or `validate`, which is what `Datastores`
  does (RFC 7950 §8 was read for XPath, `xpath-design.md`).
- The conventional datastores share one schema so data can be copied between them
  (§5.1): matches one `build()` schema per store.
- `candidate` is not persistent and is reset to `running` at boot (§5.1.2); `startup` is
  loaded into `running` at boot (§5.1.1). Ours persists all three and does not reload.
- `intended` (§5.1.4, read-only, derived from `running` by templates or inactive nodes)
  and `operational` (§5.3) do not exist here; the RFC says they may equal `running`
  in a simple implementation.
- XPath contexts and actions refer to operational state (§6.1, §6.2); ours evaluate on
  the store's own tree.
- §7 defines two YANG modules, no operations: `ietf-datastores` (identities `running`,
  `candidate`, `startup`, `intended`, `operational`, abstract `datastore`, `conventional`,
  `dynamic`, and `datastore-ref`, an identityref to name a store in a protocol request) and
  `ietf-origin` (the `origin` metadata annotation on configuration nodes of `operational`:
  `intended`, `dynamic`, `system`, `learned`, `default`, `unknown`; a node without one takes
  its parent's origin, top-level nodes must have one). Both modules, with
  `ietf-yang-metadata` (RFC 7952), are kept in `docs/standards/yang/` and load without
  warnings (`ydb/tests/standard_modules.rs`), so the parser accepts `md:annotation`. Not
  done: the `origin` annotation is not carried on data (metadata `@`, RFC 7951 §5.7, is
  rejected on JSON input, see Phase 2) and RFC 7952 is not read.

## Remaining work

Updated 2026-12-09.

- **Phase 1 (schema at a path): done for the core**, in `ydb/src/mount.rs` and `Ydb::attach`,
  `detach`, `attached` (`ydb/tests/attach.rs`, 14 tests): attach by pattern with `[key=*]`,
  one shared `Arc<SchemaSet>` at several paths, writes (documents, by path, remote
  changes), `get` defaults, `validate()` with root-relative issue paths, XPath inside the
  mount sees the subtree as its root. Not done:
  - the last segment cannot be a list entry (`/devices/device[name=*]` is rejected);
  - overlapping and nested attach points are rejected;
  - `delete`/`remove` through a mount are not checked against the attached schema;
  - `parent-reference` (RFC 8528: XPath inside the mount reading the parent tree), YANG
    library data (RFC 8525) describing the mounted schema, and `inline` schemas per
    instance are not implemented; RFC 8528 was read in the earlier analysis only for
    these concepts, not section by section;
  - attach points are not shared with IPC peers or saved; each process attaches itself;
  - not exposed in the CLI, C/C++ headers, Python or TypeScript bindings;
  - a mounted schema's features are whatever the `SchemaSet` had when attached;
  - a path with a list key given as the internal key (`/list/eth0`) matches a pattern
    only for single-key lists.
- **Phase 2 (encodings): JSON done, XML and CBOR not started.**
  - JSON (RFC 7951, §3 to §7 read in full): `SchemaSet::to_json`/`from_json` in
    `schema/json.rs`, `Ydb::encode_json`/`decode_json`, mount points included
    (`ydb/tests/json_encoding.rs`, 17 tests). Not done: `anyxml`, `@` metadata (§5.7,
    rejected on input), `anydata` is written as generic JSON, a JSON string for a
    `union` that has several string-like members takes the first member that accepts it,
    and without any schema for the path encoding fails (no schema-less fallback).
  - XML (RFC 7950 §7.5.7, §7.6.6, §7.7.8, §7.8.5, §7.10.2, §9.10.3, §9.13.2; those
    sections read): `SchemaSet::to_xml`/`from_xml` in `schema/xml.rs` with its own small
    reader (no dependency), `Ydb::encode_xml`/`decode_xml`, mount points included
    (`ydb/tests/xml_encoding.rs`, 14 tests). Not done: attributes other than `xmlns`
    (NETCONF `operation`, `insert`/`key`/`value`, §7.7.8, §7.8.5), `anyxml`, mixed
    content, DTDs; instance-identifier values keep ydb's module-name prefixes and
    names without a prefix are not qualified (§9.13.2 wants all names qualified);
    XML written has no whitespace and no `<?xml?>` declaration.
  - CBOR (RFC 9254; §3, §3.3, §4.1 to §4.3, §6, §9.3 read): `SchemaSet::to_cbor`/`from_cbor`
    in `schema/cbor.rs` with its own CBOR reader/writer (no dependency, indefinite lengths
    accepted), `Ydb::encode_cbor`/`decode_cbor`, names as keys only, mount points included
    (`ydb/tests/cbor_encoding.rs`, 19 tests). Types per §6: integers, decimal64 tag 4,
    empty null, binary bytes, enumeration integer, bits byte-string form, union tags
    43/44/45/46. Not done: SIDs as keys or values and tag 47 (need `.sid` files, RFC 9595,
    not downloaded; rejected with a message), `yang-data` (§5), anyxml tagging (§4.6),
    §4.4 to §4.6, §5, §6.13.1 and §7 not read; instance-identifier is text only; an
    enumeration or bits value outside a union that the schema cannot map is rejected.
    Bit positions are now kept in `Type.bit_positions` (§9.7.4.2 of RFC 7950).
  - SIDs (on hold, owner 2026-12-09): where `.sid` files come from, checked 2026-12-09.
    RFC 9595 (downloaded to `standards/`, not read beyond §2.4, §6.4.3, §6.4.4) says IANA
    publishes them in the "IETF YANG-SID Modules" registry
    (`https://www.iana.org/assignments/yang-sid`), not in RFCs. That registry lists only
    `ietf-voucher` and `ietf-voucher-request` and links no `.sid` file; ranges are assigned
    to `ietf-yang-types`, `ietf-inet-types`, `ietf-netconf-acm`, `ietf-interfaces`, `ietf-ip`,
    `ietf-system`, `iana-if-type` (§6.4.4) without published files that I found.
    `YangModels/yang` has no `.sid` files. A private repository (`vvilimek/yang-sid`, not
    verified, not an official source) holds some. SID support would need the `.sid` format
    (RFC 9595 §4, `ietf-sid-file`) and files supplied by the user.
  - Where encodings live: in the `ydb` crate for now (my call, owner may overrule).
- **Phase 3 (datastore layer): core done**, in `ydb/src/store.rs` (`Datastores`, `Store`,
  `LockInfo`; `ydb/tests/datastores.rs`, 18 tests). Owner decisions (2026-12-09): both
  snapshot and change log; transactions on the whole store and on subtrees. Done:
  running/candidate/startup; `transaction`/`edit`/`remove`; `copy`, `commit`, `discard`
  and their `_subtree` forms; `diff`; whole-store and subtree locks per session;
  `save`/`load`; `open` (snapshot + log replay) and `checkpoint`. Standards read: RFC 6241
  §7.5 and §8.3.1; RFC 5717 §2.1-2.2, §2.4-2.6 and RFC 8342 §5-5.2, §6 (read 2026-12-09,
  see "Differences from RFC 5717 and RFC 8342" below); the rest of RFC 6241 (confirmed
  commit §8.4, `kill-session`, `copy-config` rules, `validate`, error tags), RFC 8342
  §5.3 are not read. Not done / approximations:
  - validation: running and startup are validated after every transaction, candidate only
    at `validate`/`commit` (RFC 7950 §8.3.3); each modification is first settled as RFC 7950
    §8.2 and §8.3.2 say (data under a false `when` refused, nodes made false deleted,
    other cases of a choice deleted; `xpath-design.md`);
  - a lock refuses a write when another session's lock path contains or lies under the
    written path; `commit` and `copy` count as writes to the target store only; reading
    is never refused; see "Differences from RFC 5717 and RFC 8342" for the lock rules;
  - no confirmed commit, no timeout or `kill-session`; sessions must call `release`;
  - the log is one JSON line per transaction (diff of the store before and after; unkeyed
    sequences are logged whole); no log rotation besides `checkpoint`; a crash between
    snapshot and log truncation replays changes the snapshot already has (harmless);
  - one process only: stores are not shared through IPC, and hooks of the inner `Ydb`
    are not reachable;
  - a store's attached schemas (`attach`) are not configured through `Datastores`;
  - not exposed in the CLI, C/C++ headers, Python or TypeScript bindings;
  - gNMI-style get/set/delete is available only as `get`, `edit`, `remove`
    (no gNMI paths, no encodings argument; use `Ydb::encode_json` etc. on a store's `Ydb`,
    which `Datastores` does not hand out yet).
- **Open decisions (owner):** where encodings live (`ydb` crate or separate);
  module revisions and namespace-aware `leafref` together with the attach design.
- **XPath work that remains** is in `xpath-design.md` "Remaining work".
- **Policy:** "remaining work is always written down" is in AGENTS.md.
