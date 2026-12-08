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
| 3 | RFC 8342 NMDA, RFC 6241 NETCONF (datastore operations) | not downloaded |
| 3 | gNMI specification | not downloaded; it is not an RFC |

## Not part of this plan

The unfinished YANG 1.0/1.1 items are tracked in the README ("미완료 항목") and in
`yang-1.0-vs-1.1.md`: XPath, module revisions, namespace-aware leafref, features in the CLI
and bindings, `if-feature` in `refine`, `value` of restricted enums, leaf-list duplicates.

## Remaining work

Updated 2026-12-09. Nothing in the phases is implemented; only this plan exists.

- **Blocked on XPath:** phase 1 validation of a mounted subtree needs `when`/`must`
  (branch `yang-xpath`, steps 1 and 2 done, step 3 open; see `xpath-design.md` there).
- **Phase 1, 2, 3:** not started (table above).
- **Open decisions:** persistence (snapshot, change log, or both); transaction unit
  (whole store, subtree, any path); where encodings live (`ydb` crate or separate);
  module revisions and namespace-aware `leafref` together with the attach design.
- **Standards to download before phase 1:** RFC 8528 and RFC 8525 are in
  `docs/standards/`; the sections applying to attach-by-path (mount jail,
  `parent-reference`) are not yet read in full. Before phase 2: RFC 7951 (JSON), RFC 7950
  §9 canonical forms, and the XML and CBOR (RFC 9254) encodings; none are downloaded.
- **Policy:** the "remaining work is always written down" rule is in AGENTS.md on branch
  `yang-xpath` and reaches this branch through the merge of that pull request.
