# ydb-rs as a store for YANG data

Status: built. `attach` (`ydb/src/mount.rs`), the JSON, XML and CBOR encodings
(`ydb/src/schema/`) and `Yangdb` (`ydb/src/yangdb.rs`). "Remaining work" lists the open items.

## Goal

Store and manage YANG-modeled data in ydb-rs. The data lives in one data tree, and a
schema can be attached at a path other than the root, at several paths if needed (for
example `/datastores/running` and `/datastores/candidate` with the same modules).

NETCONF or gNMI may be built on top later, or ydb-rs may only be the interface they use.
That is **open** and not a requirement now. What the design must not do is rule either out.

## Non-goals (for now)

- A NETCONF or gNMI server, or any protocol parsing.
- RFC 8528 in full (`/schema-mounts` and yang-library data, `parent-reference`). Its
  vocabulary and the "mount jail" rule (paths in the mounted schema are relative to the
  mount point, RFC 8528 §4) are used; the rest is not needed to store data.

## Phases

| # | Phase | Result |
|---|---|---|
| 1 | Schema at a path | Attach a loaded schema at one or more paths. Reading, writing, validation and path lookup below that path use the attached schema. The mounted schema sees only its own subtree (mount jail). |
| 2 | Encodings | Read and write a mounted subtree as YAML (exists), RFC 7951 JSON, XML, and CBOR. Module-qualified names are resolved against the mounted schema. |
| 3 | Datastore layer | Named stores such as running, candidate, startup: copy, replace, discard, diff, save to and load from a file, per-store lock. gNMI-style get/set/delete on a path. |

## Decisions

Made (2026-12-09, owner):
1. **Attach by path** (`attach(path, schema)`, wildcard for list entries), not by declaring a
   mount point in the parent module.
2. **One schema value shared** by all paths it is attached at. Per-path copies only if a
   store needs different features (then `set_features` on a copy).
3. **XPath** (`when`, `must`) is in [xpath-design.md](xpath-design.md).

The standards that were read are in [standards/README.md](standards/README.md). The open YANG
items are in [yang-1.0-vs-1.1.md](yang-1.0-vs-1.1.md) and in the README.

## Considerations

Design points that are not work items. Recorded 2026-12-09.

- **Stores are separate `Ydb`s, not paths in one tree.** The plan's goal was one data tree
  with the same schema attached at `/datastores/running` and `/datastores/candidate`.
  `Yangdb` (`ydb/src/yangdb.rs`) instead holds one `Ydb` per store, each with its own
  root schema (`set_schema`). This was my call during Phase 3, not an owner decision, and
  it was not put to the owner as a choice.
  - Why: transactions clone a store and restore it on failure, which is simple for a whole
    `Ydb`; `copy`/`commit`/`discard` replace one tree with another; validation of a store
    is one `Ydb::validate()`; snapshot and log files are per store.
  - Cost: `Yangdb` does not call `attach` or expose it, so schemas cannot be mounted
    below a store's root, and the Phase 1 mount feature is not used by Phase 3. Locks,
    transactions and `diff` work on paths and are unaffected by mounts; validation covers
    mounts only if the store's `Ydb` has them.
  - Options if this is revisited: (1) keep separate `Ydb`s and let `Yangdb` take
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
  `copy-config`, `candidate` only at `commit` or `validate`, which is what `Yangdb`
  does (RFC 7950 §8 was read for XPath, `xpath-design.md`).
- The conventional datastores share one schema so data can be copied between them
  (§5.1): matches one `build()` schema per store.
- `candidate` is not persistent and is reset to `running` at boot (§5.1.2); `startup` is
  loaded into `running` at boot (§5.1.1). Ours persists all three and does not reload.
- `intended` (§5.1.4, read-only, derived from `running` by templates or inactive nodes)
  and `operational` (§5.3) do not exist in `Yangdb`; the RFC says they may equal `running`
  in a simple implementation.
- XPath contexts and actions refer to operational state (§6.1, §6.2); ours evaluate on
  the store's own tree.
- §7 defines two YANG modules, no operations: `ietf-datastores` (identities `running`,
  `candidate`, `startup`, `intended`, `operational`, abstract `datastore`, `conventional`,
  `dynamic`, and `datastore-ref`, an identityref to name a store in a protocol request) and
  `ietf-origin` (the `origin` metadata annotation on configuration nodes of `operational`:
  `intended`, `dynamic`, `system`, `learned`, `default`, `unknown`; a node without one takes
  its parent's origin, top-level nodes must have one). Both modules, with
  `ietf-yang-metadata` (RFC 7952), are kept in `docs/yang/` and load without
  warnings (`ydb/tests/standard_modules.rs`). The `origin` annotation can be carried on
  data (see "Metadata annotations" below). Nothing sets it on its own: `operational` has no
  origin from the system.

## Metadata annotations (RFC 7952)

- **Schema** (§3): each `md:annotation` of a loaded module gives an `Annotation` (module,
  name, type, status) in `SchemaSet::annotations()`. One whose `if-feature` is false is not
  there.
- **Data** (§5.2, owner's decisions 2026-12-16): an annotation is kept in the node it
  annotates (`Node::metadata`), not as a child. So validation, the subset of a schema and
  the changes do not see it. A write with a YANG schema takes the keys of the JSON encoding
  out of the data: `@` in a container or list entry, `@name` beside the leaf `name`, and
  `@name` as one metadata object or null per entry beside the leaf-list `name`. It checks
  that the schema defines each annotation (`module:name`) and that the value has its type.
  A later write adds annotations or gives them new values.
- **A change of an annotation alone is not a change** (owner, 2026-12-16): it gives no
  change record, so no hook and no notification.
- **Output only on request**: `dump` and the other reads give data without annotations.
  `Ydb::dump_with_metadata` and `Node::with_metadata_keys` give the keys back, and a write
  of that output gives the same annotations (`ydb/tests/annotations.rs`).
- **JSON** (§5.2): `Ydb::encode_json_with_metadata` gives the `@` members. Each value has
  the JSON type of its annotation (RFC 7951 §6), so a `uint8` is a number.
  `Ydb::decode_json` reads `@` members and checks them as a write does.
- **XML** (§5.1): `Ydb::encode_xml_with_metadata` gives each annotation as an attribute in
  the namespace of its module, with the prefix of that module. `Ydb::decode_xml` reads an
  attribute in a namespace as an annotation and checks it as a write does. A leaf or
  leaf-list at the path of the call carries its annotations as attributes, in JSON as
  the `@name` member beside it, and in a dump in a mapping that wraps it. It refuses an
  attribute that the result cannot carry: on a mount point, and on `anydata`.

## YANG data structures (RFC 8791, RFC 8040 §8)

- **Compiled beside the data**: `sx:structure` and `rc:yang-data` are top-level extension
  statements. The compiler knows them by the module of their prefix
  (`ietf-yang-structure-ext`, `ietf-restconf`), so an extension of the same name in
  another module is not a structure. Each gives a `Structure` in
  `SchemaSet::structures()`. Its nodes are not in `roots()`, so a write to the datastore
  does not take them.
- **The schema of a structure**: `SchemaSet::structure_schema(module, name)` gives a
  `SchemaSet` whose top-level nodes are the nodes of the structure, because the XPath
  document root is the extension statement. A `Ydb` with that schema (`set_schema`)
  checks data of the structure with every rule of a datastore: types, `must`, `when`,
  leafref, `mandatory`, `min-elements`, `unique`. For `sx:structure`, the data is the
  content of its top container. A protocol that sends the structure wraps it in a
  container of the name of the structure (RFC 8791 §2).
- **Differences** (RFC 8791 §4, RFC 8040 §8): `config` is ignored, and a list needs no
  key. In a `rc:yang-data`, `if-feature` is ignored, it gives exactly one container
  (`InvalidStructure`), and an identityref takes only the identities of the module and its
  imports.
- **Names** (RFC 8791 §2): the name of a structure is in the identifier namespace of the
  top-level nodes of its module (`InvalidStructure`).
- **`sx:augment-structure`**: the first step of the path names the structure, and the
  rest a node in it. A missing target is `AugmentTargetNotFound`. A target that is an
  `rc:yang-data` is `InvalidStructure`: it is not a structure.
- Tests: `ydb/tests/structures.rs`, and `ydb/tests/standard_modules.rs` for the
  `yang-data` templates of `ietf-restconf`.

## Remaining work

- **Limits of the YANG data structures** (RFC 8791, RFC 8040 §8): the `must` of a
  `sx:structure` itself is not checked (`StructureMustNotEnforced`), because no rule of a
  datastore checks a condition at the document root; an extension that is not a top-level
  statement is ignored without a warning; a `deviation` whose target is in a structure
  gives `DeviationTargetNotFound`; `SchemaSet::tree()` does not show structures; the encodings
  have no function that wraps the data in the container of a `sx:structure`.

- The hub does not use `Yangdb`. It shares only `settle` with it.

- **Limits of the metadata annotations** (RFC 7952): the CBOR encoding does not carry them
  yet; the hub and the peers do not carry them (the messages of the hub are
  YAML without annotations, and the subset of a schema has no annotations, so a peer
  refuses data with `@` keys); there is no way to remove one annotation; without a YANG
  schema, an `@` key is data; the `origin` of `operational` is not set by the system.

- **Who writes an annotation in the hub: not decided.** RFC 7952 does not name a writer. The
  definition of each annotation gives its semantics and use (§3). A client adds only an
  annotation that the server advertises (§4). An annotation has the same or stricter access
  control as the node that it annotates (§9, SHOULD). The `origin` of RFC 8342 §5.3.4 is set
  by the server when configuration goes into `operational`. Open decision: can only the owner
  of a path (docs/write-ownership-design.md) write the annotations of its nodes, or also
  another peer, for example for `origin`?

- **`status`** (RFC 7950 §7.21.2, `ydb/src/schema/status.rs`, `ydb/tests/schema_status.rs`).
  An obsolete node stays in the schema and accepts data. RFC 7950 says that it "SHOULD NOT
  be implemented". There is no option to leave obsolete nodes out. The rule on references
  checks `type`, `uses`, `base` and `if-feature` by name, in the module and its
  submodules. A name that the module defines two times with two statuses (in two scopes)
  is not checked. A definition without `status` has the status of the definition around
  it (RFC 7950 gives `current`). The subset of a schema does not carry the status.

- **Limits of `deviate add`, `replace` and `delete`** (RFC 7950 §7.20.3.2,
  `ydb/tests/deviations.rs`). The compiled schema does not record which properties a
  module wrote, so some rules are not checked: `add` of a `default` to a leaf (the default
  can come from the typedef), and `replace` of `mandatory`, `min-elements`,
  `max-elements` and `config` (an explicit `mandatory false` or `min-elements 0` looks
  like no value). A `replace` of `type` keeps the default that the old typedef gave.
  `units` is not kept, so a deviate of `units` changes nothing. A deviate of a property
  defined by an extension (§7.19) gives `DeviationIgnored`.

- **Phase 1 (schema at a path): done for the core**, in `ydb/src/mount.rs` and `Ydb::attach`,
  `detach`, `attached` (`ydb/tests/attach.rs`, 14 tests): attach by pattern with `[key=*]`,
  one shared `Arc<SchemaSet>` at several paths, writes (documents and by path), `get` defaults, `validate()` with root-relative issue paths, XPath inside the
  mount sees the subtree as its root. Not done:
  - the last segment cannot be a list entry (`/devices/device[name=*]` is rejected);
  - overlapping and nested attach points are rejected;
  - `delete`/`remove` through a mount are not checked against the attached schema;
  - `parent-reference` (RFC 8528: XPath inside the mount reading the parent tree), YANG
    library data (RFC 8525) describing the mounted schema, and `inline` schemas per
    instance are not implemented; RFC 8528 was read in the earlier analysis only for
    these concepts, not section by section;
  - attach points are not shared with IPC peers or saved; each process attaches itself;
  - not exposed in the CLI;
  - a mounted schema's features are whatever the `SchemaSet` had when attached;
  - a path with a list key given as the internal key (`/list/eth0`) matches a pattern
    only for single-key lists.
- **Phase 2 (encodings): JSON, XML and CBOR are done.**
  - JSON (RFC 7951, §3 to §7 read in full): `SchemaSet::to_json`/`from_json` in
    `schema/json.rs`, `Ydb::encode_json`/`decode_json`, mount points included
    (`ydb/tests/json_encoding.rs`, 17 tests). Not done: `anyxml`, `anydata` is written as generic JSON, a JSON string for a
    `union` that has several string-like members takes the first member that accepts it,
    and without any schema for the path encoding fails (no schema-less fallback).
  - XML (RFC 7950 §7.5.7, §7.6.6, §7.7.8, §7.8.5, §7.10.2, §9.10.3, §9.13.2; those
    sections read): `SchemaSet::to_xml`/`from_xml` in `schema/xml.rs` with its own small
    reader (no dependency), `Ydb::encode_xml`/`decode_xml`, mount points included
    (`ydb/tests/xml_encoding.rs`, 14 tests). Not done: attributes other than `xmlns`
    and the metadata annotations (NETCONF `operation`, `insert`/`key`/`value`, §7.7.8, §7.8.5), `anyxml`, mixed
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
- **Phase 3 (datastore layer): core done**, in `ydb/src/yangdb.rs` (`Yangdb`, `Store`,
  `LockInfo`; `ydb/tests/yangdb.rs`). Owner decisions (2026-12-09): both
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
  - a store's attached schemas (`attach`) are not configured through `Yangdb`;
  - not exposed in the CLI;
  - gNMI-style get/set/delete is available only as `get`, `edit`, `remove`
    (no gNMI paths, no encodings argument; use `Ydb::encode_json` etc. on a store's `Ydb`,
    which `Yangdb` does not hand out yet).
- **Open decisions (owner):** where encodings live (`ydb` crate or separate);
  imports of several revisions of a module, and `parent-reference` of RFC 8528 §4 (a
  leafref in a mounted schema to the data of the parent), together with the attach design.
  Namespace-aware `leafref` is done ([xpath-design.md](xpath-design.md)).
- **XPath work that remains** is in `xpath-design.md` "Remaining work".
- **Policy:** "remaining work is always written down" is in AGENTS.md.
