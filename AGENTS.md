# AGENTS.md

Instructions for AI coding agents working in this repository. Append new
instructions under "Instructions" as the owner gives them.

## Project

ydb-rs: Rust rewrite of libydb (YAML DataBlock). Cargo workspace: `ydb` (core
crate, CLI `ydb`, hub `yhub`, peer `ypeer`), `ydbx` (the C library, its tests need `cc`) and `checks` (checks of the repository itself). See `README.md` for details.

## Build and test

- Rust toolchain lives in `~/.cargo/bin`; add it to `PATH` if `cargo` is not found.
- `make test` runs all tests (`make test-rust` and `make test-bindings`). `make test-rust` runs
  the tests of `ydb` a second time with the threads of the hub (`docs/hub-threads-design.md`).
- A change of `ydbx` or of `Peer` runs `make test-bindings` too. These are the tests of the
  other languages (`ydbx/python/`, `ydbx/cpp/`, `ydbx/go/`, `ydbx/node/`).
- The tests in `ydb/` check the product. The tests in `checks/` check the repository itself.
  `make check-docs` runs the document checks only.
  Run `make hooks` once for each clone. Then `git push` runs the document checks first.
- Before finishing a change: `cargo fmt --all`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`.

## Instructions

- **Documents: one fact, one place.** `docs/README.md` is the index of the documents.
  - Each topic has one document. Make a new document only for a new topic, and add it to the
    index.
  - Write a fact in one document only. In other documents, link to it. Do not copy its
    tables. Errors are in `docs/errors.md`.
  - When you move or delete a document, correct each reference to it in the same commit.
  - Refer only to documents that git tracks.
  - In a code comment, name a project document by its path, without a section number. Section
    numbers of a standard stay (see "Standards" below).
  - A document tells how the system is now. Git keeps the history.
  - The documents about more than one repository are in ydb-stack. A submodule documents only
    its own part.
  - A link inside this repository is a relative link. A link to a different repository is a
    GitHub link of `main`: `https://github.com/neoul/<repository>/blob/main/<path>`.
  - A standard is in `docs/standards/` or `docs/yang/` of each repository that implements it
    (owner, 2026-12-18). Copies in two repositories are byte-for-byte the same, and the checks
    compare them. Each repository writes its own `README.md` there, with the sections that it
    read. A repository that does not implement a standard links to a copy.
  - `docs/introduction.ko.md` is the Korean introduction of the whole stack. ydb-stack, ydb-rs and
    ydb-netconf have the same copy (owner, 2026-12-18). It is an exception to "one place". Change
    the three copies together, in branches with the same name. The checks compare the copies.
  - When the purpose or the structure in ydb-stack `docs/architecture.md` changes, change the
    README of ydb-stack and the three copies of `docs/introduction.ko.md` in the same change.
  - The reasons and the checks are in [documents-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/documents-design.md) of ydb-stack.
  - If a program can check a rule, add the check to `checks/`. `checks/tests/doc_links.rs`
    checks the links, the index and the document paths in the source code. Inside ydb-stack,
    it also checks the GitHub links between the repositories and compares the three copies of
    `docs/introduction.ko.md`.

<!-- Add the owner's instructions below, one per bullet. -->

- **Tests are functional and per function or rule.** Every function and every rule
  (for example each YANG statement rule, each error, each warning kind) gets tests that
  call it as a user would, with at least one success case and at least one failure
  case. A change is not done until both exist and pass. Put them next to the
  existing tests of that area (`ydb/tests/` or `ydb/src/**` `#[cfg(test)]`).

- **Write the test first (TDD)** (owner, 2026-12-19). Use this order for each new function,
  each new rule and each bug fix:
  1. Write a test that calls the new behavior as a user would.
  2. Run the test. Make sure that it fails because the behavior is missing, not because of a
     typo or a setup error.
  3. Write the minimum code that makes the test pass.
  4. Run the test, then all tests of the repository. Make sure that all of them pass.
  5. Clean up the code. The tests must pass after each change.
  If a new test passes before the code exists, it does not test the new behavior. Correct the
  test. For a bug, the first test shows the bug. A change of the structure that keeps the
  behavior uses the tests that exist: run them before and after the change. Documents,
  configuration and a throwaway prototype that the owner accepted need no test first.

- **Nothing goes into `main` directly. `main` changes only when a pull request is merged.**
  Do not merge a pull request into `main` without the owner's say-so. Use this process (the
  owner defined steps 0 to 3; more steps can follow):
  0. Make the first branch of a feature from `main`.
  1. Put small tasks on the branch as separate commits. Push the branch.
  2. If new work is outside the common feature of the branch, make a new branch from the
     current work branch. Then make a pull request from the current work branch to the
     branch that it came from. Say in the description which branch the new work comes from.
  3. When the new work is complete, make a pull request from the new branch to the branch
     that it came from, and merge it. You can merge a pull request into a branch other than
     `main` without asking the owner.
  Do not open a pull request for a tiny change.

- **Write English text in ASD-STE100 Simplified Technical English.** New and changed English
  prose follows the skill `simple-english` (`.claude/skills/simple-english/`, a copy of
  <https://github.com/AminBlg/SimpleEnglish>, MIT): short sentences (20 words for instructions,
  25 for descriptions), active voice, simple tenses, one word for one meaning, the condition
  before the command, no `should`, no em-dash, no semicolon. This covers `docs/`, `CHANGELOG.md`,
  `AGENTS.md`, commit messages, pull request texts, code comments and error messages. Use the
  Plain mode; use the Strict mode only when the owner asks for it. The skill is not an official
  ASD-STE100 tool and does not certify compliance. It does not apply to the Korean text of
  `README.md`, to the `.ko.md` documents, to chat replies, to quoted standards, or to code, identifiers and quoted errors.
  Existing text is converted when it is edited, not all at once (see "Remaining work" of
  `docs/README.md`).

- **Keep technical terms in English in Korean documents** (owner, 2026-12-13). The readers are
  engineers. Write `management client`, not `관리 client`. This applies to `README.md` and to
  the `.ko.md` documents. Convert existing text when you edit it.

- **Standards: download, read, and keep them in `docs/standards/`.** Before designing or
  implementing anything a standard (RFC, YANG module, ...) governs, download its
  primary text, read the sections that apply in full, and base the design on that
  text, not on memory or summaries. Put the unmodified file in `docs/standards/` (for
  RFCs, from the RFC Editor as `rfcNNNN.txt`), check that its first lines name the
  right document, and add a row to `docs/standards/README.md` saying why it is there.
  Cite section numbers in docs and code comments. When a section was not read, say so
  instead of guessing.

- **Standard YANG modules are kept too, in `docs/yang/`** (owner, 2026-12-16). When a standard
  defines or uses a YANG module (for example `ietf-datastores`, `ietf-yang-types`),
  download the unmodified module, not a copy written from memory. Prefer the RFC text
  when it contains the module; otherwise take it from `https://github.com/YangModels/yang`
  (`standard/ietf/RFC/`) at a recorded commit, as `module@revision.yang`. Check that the
  `module` statement and the newest `revision` match the file name, and add a row to the
  table in `docs/yang/README.md` with the source (repository and
  commit, or RFC and section) and why it is here. Modules that the first one imports go
  in too. `ydb/tests/standard_modules.rs` must load every file there; add a test when a
  module is added, and write what the parser cannot handle in "Remaining work".

- **CHANGELOG.md is kept up to date.** A change that a user of the crate or the commands
  can notice (a new function or behavior, a changed result, a new error or
  warning) adds a line under "Unreleased" in `CHANGELOG.md` in the same commit, in the
  Keep a Changelog groups (Added, Changed, Deprecated, Removed, Fixed, Security), and names
  the RFC section it follows. Gaps and approximations go to "Remaining work", not to the
  changelog. Docs-only, test-only and internal changes need no entry.

- **Remaining work is always written down.** Every plan or design document
  (`docs/*-design.md`) has a "Remaining work" section listing what
  is not done yet: open steps, known approximations, sections of a standard not read,
  and deferred decisions. Update it in the same commit that changes the state, so the
  document never claims more or less than the code does. When work is deferred or
  found missing, add it there first; also keep the README "미완료 항목" list in step
  for user-visible gaps.

- **A name of the form `x_of` is for a free function only** (owner, 2026-12-21). `node_of(value)`
  reads as "the node of `value`". A method has `self` before it, so `schema.edits_of(tree)` reads
  as "the edits of the schema". Name a method by its result and its source: `edits_from_tree`.
  `checks/tests/names.rs` checks it, also for a declaration on more than one line.

- **A name tells what the function does** (owner, 2026-12-26). A reader knows from the name
  if a function answers a question, examines a rule or changes something.
  - A function that answers yes or no has a name that reads as a question, for example
    `is_x` or `has_x`. It gives a `bool` and changes nothing. If the question can fail, it
    gives `Result<bool>`.
  - A function that examines a rule and gives `Result<()>` has a name `check_x` or
    `refuse_x`, or a name that ends in `_for` and tells the state that it needs:
    `no_txn_for`, `unlocked_for`. Do not name it as a question or as a property:
    `no_txn_for`, not `txn_free`. `x_free` reads as "release `x`".
  - A function that changes something has a verb in the base form: `join_group`, not `joins`.
    A past participle such as `synced` is not the name of an action.
  - A name does not hide a second task. If a function does two things, name the two or divide
    the function.
  - A name does not say the opposite of the result. Name a `bool` so that `true` is clear.
  `checks/tests/names.rs` examines the `is_x` and `has_x` names. Examine the other parts
  when you read or review code.

- **Analysis of the original libydb goes into `docs/original-libydb.md`.** Every time the
  original C code (<https://github.com/neoul/libydb>) is read to understand a behavior, add a
  numbered section there: the commit read, the functions read, what was not read, what the
  original does, how ydb-rs compares, and the open decisions (which live in the design
  documents). Keep its "Remaining work" in step.
