# The YANG library of the hub: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The hub answers `get_library` (RFC 8525 §3 structure) and `get_module` (the text of a module), and a `Peer` can compile a `SchemaSet` from those texts.

**Architecture:** `SchemaSet` keeps the text of each source and can load modules from given texts. `ModuleInfo` gets `submodules`, `deviations` and `implemented`. The hub builds the library payload and the list of texts once in `Hub::with_schemas` and answers the two operations from memory. `Peer` gets two blocking functions and two `Request` kinds.

**Tech Stack:** Rust (crate `ydb`), the hub wire format of docs/ipc-design.md.

**Plan file:** `docs/yang-library-plan.md` (after Task 0).

**Spec:** `docs/yang-library-design.md` (approved by the owner 2026-12-19).

## Global Constraints

- Work on branch `yang-library` of ydb-rs. Branch `list-peers` (the `peers` → `list_peers` rename) is merged into it first (Task 0).
- Operation names: `get_library`, `get_module`. Rust: `Request::GetLibrary`, `Request::GetModule { name, revision }`, `Answer::Library(Library)`, `Answer::Module(ModuleText)`, `Peer::get_library()`, `Peer::get_module(name, revision)`.
- `content_id`: FNV-1a 64 bits, 16 hex digits. Reuse `digest_of` in `ydb/src/ipc/hub/read.rs`.
- Unknown name, unknown revision, or a name with two revisions and no `revision`: code `bad_value` (docs/errors.md, tag `invalid-value`, RFC 6022 §3.1).
- No change in `ydbx` or the bindings (spec O3).
- TDD (AGENTS.md "Write the test first"): each test fails first, for the missing behavior.
- English text: ASD-STE100 Plain (AGENTS.md). No "should", no em-dash, no semicolon.
- CHANGELOG "Unreleased" gets an entry in the same commit as each user-visible change.
- Commit messages end with the two attribution lines of the session.
- Before each commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets` clean.
- The last task runs `make test` (Rust and bindings) and `make check-docs`.

## Review Focus

1. A module without a `revision` statement: `get_module` with no `revision` finds it. With a `revision`, it gets `bad_value`. (Task 4 test `get_module_finds_a_module_without_a_revision`.)
2. The same module and revision in two schemas is one text, not two revisions. (Task 4 test `the_same_module_in_two_schemas_is_not_ambiguous`.)
3. `Schemas.sets` is a `HashMap`: the `content_id` must not depend on its order. (Task 4 test `the_content_id_does_not_depend_on_the_order_of_the_schemas`.)
4. A submodule text given before its module, and an `include` found in the given texts. (Task 2 test `a_schema_from_texts_compiles_as_from_files` gives the submodule first.)
5. A failed load after `add_text` changes nothing, and the given texts stay for the next load. (Task 2 test `a_failed_load_from_texts_changes_nothing`.)

---

### Task 0: Merge `list-peers` into `yang-library`, mark the design approved, commit this plan

**Files:**
- Create: `docs/yang-library-plan.md` (this plan; it is removed in Task 6, as `documents-plan.md` and `layout-plan.md` were)
- Modify: `docs/yang-library-design.md` (status line), `docs/README.md` (remove "(proposal)" from the row)

- [ ] **Step 1:** Push `yang-library` and `list-peers`. Open a pull request `list-peers` → `yang-library` (the description says that `list-peers` comes from `yang-library`) and merge it. AGENTS.md step 3 permits this merge without the owner.
- [ ] **Step 2:** `git switch yang-library && git pull --ff-only`.
- [ ] **Step 3:** Set the status line to `Status: approved (2026-12-19). Not built yet.` Remove "(proposal)" in the `docs/README.md` row. Move this plan to `docs/yang-library-plan.md` and add an index row: ``| [yang-library-plan.md](yang-library-plan.md) | the tasks that build yang-library-design.md (removed when they are done) |``.
- [ ] **Step 4:** Run `make check-docs`. Expected: all pass.
- [ ] **Step 5:** Commit "Mark the design of the YANG library approved, and add its plan".

### Task 1: Copy RFC 6022

**Files:**
- Create: `docs/standards/rfc6022.txt` (byte copy of `../ydb-netconf/docs/standards/rfc6022.txt`)
- Modify: `docs/standards/README.md` (one row, in RFC number order)

- [ ] **Step 1:** `cp ../ydb-netconf/docs/standards/rfc6022.txt docs/standards/` and `cmp` the two files. Expected: no output.
- [ ] **Step 2:** Add the row: ``| `rfc6022.txt` | YANG Module for NETCONF Monitoring | `get_module` gives the text that `<get-schema>` needs (`../yang-library-design.md`). Read: §2.1.3, §3.1. Not read: the other sections |``
- [ ] **Step 3:** Run `make check-docs` and, from ydb-stack, `make check-docs`. Expected: all pass (the copies are compared there).
- [ ] **Step 4:** Commit "Copy RFC 6022 for the operation get_module".

### Task 2: `SchemaSet` keeps texts and loads from given texts

**Files:**
- Modify: `ydb/src/schema/mod.rs` (`Source`, `SchemaSet`, `read`, `locate`)
- Create: `ydb/tests/schema_text.rs`
- Modify: `CHANGELOG.md` (Added)

**Interfaces:**
- Produces:
  - `pub fn add_text(&mut self, text: &str) -> Result<String>`: parses the text, returns the module or submodule name, keeps the text. It does not compile. Text without a `module` or `submodule` statement gives `Error::Schema` (the same message as `read` gives now).
  - `pub fn module_texts(&self) -> Vec<ModuleSource<'_>>`: one entry for each loaded module and submodule, sorted by name.
  - `pub struct ModuleSource<'a> { pub name: &'a str, pub revision: Option<&'a str>, pub submodule: bool, pub text: &'a str }`, public in `ydb::schema` next to `ModuleInfo`. `revision` is the newest `revision` of that source.

Rules:
- `Source` gets `text: String`. `read(file)` becomes `read_file` → `read_text(text, origin)`.
- `locate(name, rev)` looks in the given texts first, with the same rule as for files: the exact `revision-date` if one is asked for, else the newest revision. A text without a revision counts as the revision "" (as a file without `@`).
- A source from a text has `file` = `name.yang`, or `name@revision.yang` when it has a revision (ruling: no directory, because the text has no file).
- The given texts stay after a load, also after a failed load.

- [ ] **Step 1: Write the failing tests** in `ydb/tests/schema_text.rs`. The files of the test: module `a` (namespace `urn:a`, imports `b`, includes submodule `a-sub`, a container `top` with a leaf from `a-sub`), module `b` (a typedef), submodule `a-sub`. Write them to a temp dir for the file case.
  - `a_schema_from_texts_compiles_as_from_files`: set 1 loads `a.yang` from the dir. Set 2 calls `add_text` for `a-sub`, then `b`, then `a` (submodule first), then `load_module("a")`. Assert the same `modules()` names and namespaces, and `to_xml` of `top: {x: 1}` at `/` is the same string.
  - `a_missing_import_of_a_text_fails_as_a_missing_file`: `add_text(a)` and `add_text(a-sub)` only. `load_module("a")` gives `Error::ModuleNotFound { name, .. }` with `name == "b"`.
  - `add_text_refuses_a_text_without_a_module`: `add_text("leaf x { type string; }")` gives `Err(Error::Schema { .. })`. `add_text("module {")` gives a parse error.
  - `the_texts_of_the_loaded_modules_and_submodules_are_kept`: after `load_file(a.yang)`, `module_texts()` has three entries. The text of `a` and of `a-sub` is equal to the file text byte for byte. `a-sub` has `submodule: true`.
  - `a_given_text_wins_over_a_file_in_the_search_path`: the dir has a `b.yang` with namespace `urn:file`. A given `b` has namespace `urn:text`. After `add_search_path(dir)` and `load_module("a")` from texts, `b` has `urn:text`.
  - `the_newest_or_the_asked_revision_of_a_text_is_loaded`: two texts of `c` with revisions 2020-01-01 and 2021-01-01. `load_module("c")` gives revision 2021-01-01. A module `d` with `import c { revision-date 2020-01-01; }` loads `c` 2020-01-01.
  - `a_failed_load_from_texts_changes_nothing`: load `x` from a text. Then the case of the missing import fails. `modules()` is only `x`. Then `add_text(b)` and `load_module("a")` work.
- [ ] **Step 2:** Run `cargo test -p ydb --test schema_text`. Expected: compile error, `add_text` not found.
- [ ] **Step 3:** Implement the rules above in `ydb/src/schema/mod.rs`.
- [ ] **Step 4:** Run `cargo test -p ydb --test schema_text`, then `cargo test -p ydb`. Expected: PASS.
- [ ] **Step 5:** CHANGELOG Added: `SchemaSet::add_text` and `SchemaSet::module_texts`, with the source text kept for each module (docs/yang-library-design.md). Commit "Load the modules of a SchemaSet from texts".

### Task 3: `ModuleInfo` gets `submodules`, `deviations` and `implemented`

**Files:**
- Modify: `ydb/src/schema/mod.rs` (`ModuleInfo`, `SchemaSet` field `implemented: BTreeSet<String>`), `ydb/src/schema/compile.rs:1784` (the `ModuleInfo` literal)
- Test: `ydb/tests/schema_text.rs`
- Modify: `CHANGELOG.md` (Added)

**Interfaces:**
- Produces: `ModuleInfo { .., pub submodules: Vec<(String, Option<String>)>, pub deviations: Vec<String>, pub implemented: bool }`.

Rules:
- `submodules`: name and newest revision of each submodule that the module includes, sorted by name.
- `deviations` (RFC 8525 §3 `deviation`): the names of the other modules that have a `deviation` statement whose target starts with a node of this module. Find the target module from the prefix of the first node of the path, with the prefix scope of the source that holds the `deviation` (the `scopes` of `ModCtx`). Sorted, without duplicates. A module that deviates itself is not listed.
- `implemented` (RFC 7950 §5.6.5): true for a module named by `load_file` or `load_module`. False for a module loaded only for an `import`. A failed load does not mark a module.

- [ ] **Step 1: Write the failing tests:**
  - `module_info_lists_the_submodules`: with the files of Task 2, `a` has `submodules == [("a-sub", Some("2024-01-01"))]` (give `a-sub` that revision). `b` has none.
  - `module_info_lists_the_modules_that_deviate_it`: module `dev` imports `a` with the prefix `x` and has `deviation /x:top/x:x { deviate not-supported; }`. After `load_file(a)` and `load_file(dev)`, `a.deviations == ["dev"]`. `b.deviations` is empty. `dev.deviations` is empty.
  - `only_the_named_modules_are_implemented`: after `load_file(a)`, `a.implemented` is true and `b.implemented` is false. After `load_module("b")` it is true.
  - `a_failed_load_marks_no_module_implemented`: `load_module("nothing")` fails, and no module changes its `implemented`.
- [ ] **Step 2:** Run `cargo test -p ydb --test schema_text`. Expected: compile error, no field `submodules`.
- [ ] **Step 3:** Implement the rules.
- [ ] **Step 4:** Run `cargo test -p ydb`. Expected: PASS.
- [ ] **Step 5:** CHANGELOG Added: the three fields (RFC 8525 §3, RFC 7950 §5.6.5). Commit "Give the submodules, the deviations and the conformance of a module".

### Task 4: The hub answers `get_library` and `get_module`

**Files:**
- Modify: `ydb/src/ipc/op.rs` (variants, `name`, `needs_id`, parse, write)
- Create: `ydb/src/ipc/hub/library.rs`
- Modify: `ydb/src/ipc/hub/mod.rs` (field `library`, built in `with_schemas`, dispatch)
- Modify: `ydb/src/ipc/hub/read.rs:397` (correct the stale comment "Answer `peers`" to `list_peers`)
- Test: `ydb/src/ipc/message.rs` (tests), `ydb/src/ipc/hub/tests.rs`
- Modify: `CHANGELOG.md` (Added)

**Interfaces:**
- Consumes: `SchemaSet::modules()`, `ModuleInfo` fields of Task 3, `SchemaSet::module_texts()` of Task 2, `Datastore` (`ydb/src/ipc/session.rs:118`), `digest_of`.
- Produces:
  - `Operation::GetLibrary` and `Operation::GetModule { name: String, revision: Option<String> }`, wire names `get_library` and `get_module`. Both need an `id`. A missing `name` gives `bad_request`, as other missing fields do.
  - `pub(crate) struct Library` in `library.rs` with `pub(crate) fn build(sets: &HashMap<String, Arc<SchemaSet>>, datastores: &[Datastore]) -> Library`, `fn payload(&self) -> &Value` and `fn module(&self, name: &str, revision: Option<&str>) -> Result<Value, (Code, String)>`.

Rules (the payload is in the spec, "The operation `get_library`"):
- `schemas` sorted by name. In each schema, `modules` are the modules with `implemented`, `import_only` the others, each sorted by name. Empty `submodules`, `features` and `deviations` are left out. `features`: the names of the features of that module with `enabled` true (`SchemaSet::features()`, `FeatureInfo`).
- `datastores` in the order of the configuration.
- `content_id` = `digest_of` of the emitted wire text of the map `{schemas, datastores}`. It is the first key of the payload.
- `get_module` searches all texts of all schemas. Entries with the same name, revision and text are one. With `revision`, it finds the exact revision (a module without a revision matches no `revision`). Without `revision`, there must be exactly one revision. Payload: `{name, revision (if any), text}`.
- Error messages: ``unknown module `NAME` ``, ``module `NAME` has no revision `REV` ``, ``module `NAME` has more than one revision: give `revision` ``.

- [ ] **Step 1: Write the failing tests.**
  - In `message.rs`: `the_library_operations_are_read_and_written`: `get_library` and `get_module` with and without `revision` round-trip through write and read. In `bad_fields_are_refused_with_bad_request`, add `get_module` without `name`, and `get_library` without `id`.
  - In `hub/tests.rs`, a helper `library_sim(schemas: &[(&str, &[(&str, &str)])], datastores)` that writes the files to a temp dir, loads one `SchemaSet` per schema with `load_file` for each file, and builds the hub with `Hub::with_schemas` (as `ops_with` does). Tests:
    - `get_library_lists_the_schemas_modules_and_datastores`: schema `device` with `a` (imports `b`, includes `a-sub`, a feature `f`) and `dev` (deviates `a`). A datastore `running` with `device` and a datastore `scratch` without a schema. Assert each field of the payload of the spec: `a` in `modules` with `submodules`, `features: [f]`, `deviations: [dev]`, `b` in `import_only`, `scratch` without `schema`, `content_id` 16 hex digits.
    - `the_content_id_does_not_depend_on_the_order_of_the_schemas`: two schemas inserted in both orders give the same `content_id`. A schema with another module gives another `content_id`.
    - `get_module_gives_the_text_of_a_module_and_of_a_submodule`: the texts are the file texts.
    - `get_module_refuses_an_unknown_name_or_revision`: both get `bad_value`.
    - `get_module_finds_a_module_without_a_revision`: works without `revision`. With `revision: 2020-01-01` it gets `bad_value`.
    - `the_same_module_in_two_schemas_is_not_ambiguous`: `b` 2020-01-01 in two schemas is found without `revision`.
    - `two_revisions_need_a_revision`: `c` 2020-01-01 in one schema and `c` 2021-01-01 in the other. Without `revision`: `bad_value`. With each revision: the right text.
- [ ] **Step 2:** Run `cargo test -p ydb --lib library`. Expected: compile error, no variant `GetLibrary`.
- [ ] **Step 3:** Implement `op.rs`, `library.rs` and the dispatch in `mod.rs`.
- [ ] **Step 4:** Run `cargo test -p ydb`. Expected: PASS.
- [ ] **Step 5:** CHANGELOG Added: the hub operations `get_library` (RFC 8525 §3) and `get_module` (RFC 6022 §3.1). Commit "Answer get_library and get_module in the hub".

### Task 5: `Peer::get_library` and `Peer::get_module`

**Files:**
- Modify: `ydb/src/ipc/peer.rs` (`Request`, `Answer`, `Kind`, `operation`, `answer`, two functions, the types), `ydb/src/lib.rs:59` (exports)
- Test: `ydb/tests/ipc_hub.rs`, `ydb/tests/ipc_nonblocking.rs`
- Modify: `CHANGELOG.md` (Added)

**Interfaces:**
- Consumes: the wire operations of Task 4, `SchemaSet::add_text` of Task 2.
- Produces (exported from the crate root):
  - `pub struct Library { pub content_id: String, pub schemas: Vec<LibrarySchema>, pub datastores: Vec<LibraryDatastore> }`
  - `pub struct LibrarySchema { pub name: String, pub modules: Vec<LibraryModule>, pub import_only: Vec<LibraryModule> }`
  - `pub struct LibraryModule { pub name: String, pub revision: Option<String>, pub namespace: String, pub submodules: Vec<(String, Option<String>)>, pub features: Vec<String>, pub deviations: Vec<String> }`
  - `pub struct LibraryDatastore { pub name: String, pub schema: Option<String> }`
  - `pub struct ModuleText { pub name: String, pub revision: Option<String>, pub text: String }`
  - All `#[derive(Clone, Debug, PartialEq, Eq)]`.
  - `pub fn get_library(&mut self) -> Result<Library>` and `pub fn get_module(&mut self, name: &str, revision: Option<&str>) -> Result<ModuleText>`.
  - A payload without the needed fields gives `ReplyError::Protocol` ("`get_library` answered without ..."), as `summaries` does.

- [ ] **Step 1: Write the failing tests** in `ydb/tests/ipc_hub.rs` with a real hub (`Hub::start`, `SchemaSpec`), the module files of Task 4 in a temp dir:
  - `a_peer_gets_the_library_of_the_hub`: `get_library()` equals the expected `Library` value, field by field.
  - `a_peer_gets_the_text_of_a_module`: `get_module("a", None)` text equals the file. `get_module("a-sub", Some(rev))` works. `get_module("none", None)` gives an error with `code(e) == "bad_value"`.
  - `a_peer_compiles_the_schema_of_the_hub_from_the_texts`: for each module in `modules` and `import_only`, and each submodule, `get_module` and `add_text`. Then `load_module` for each name in `modules`. `to_xml` of the same data is the same as from a `SchemaSet` loaded from the files. The `content_id` of `get_library` is the same for two hubs with the same files.
  - In `ipc_nonblocking.rs`: `the_library_is_asked_without_blocking`: `p.start(Request::GetLibrary)` and `Request::GetModule { .. }` give `Answer::Library(_)` and `Answer::Module(_)`.
- [ ] **Step 2:** Run `cargo test -p ydb --test ipc_hub library`. Expected: compile error, no method `get_library`.
- [ ] **Step 3:** Implement in `peer.rs` and export in `lib.rs`.
- [ ] **Step 4:** Run `cargo test -p ydb`. Expected: PASS.
- [ ] **Step 5:** CHANGELOG Added: `Peer::get_library`, `Peer::get_module`, the types and the two `Request` kinds. Commit "Get the YANG library and the module texts from a peer".

### Task 6: Documents and the last checks

**Files:**
- Modify: `docs/ipc-design.md` (the operations table: rows `get_library` and `get_module`, with a link to `yang-library-design.md` for the payload. Do not copy the payload), `docs/yang-library-design.md` (status `built`, Remaining work: remove O1), `docs/README.md` (row text, and remove the row of the plan)
- Delete: `docs/yang-library-plan.md`

- [ ] **Step 1:** Make the document changes. Delete the plan and its index row.
- [ ] **Step 2:** Run `cargo fmt --all`, `cargo clippy --workspace --all-targets`, `make test`, `make check-docs`. Expected: no warnings, all pass, no binding is skipped.
- [ ] **Step 3:** Commit "Document the library operations as built".
- [ ] **Step 4:** Push `yang-library`. Open a pull request to `main`. Do not merge it: the owner decides.
