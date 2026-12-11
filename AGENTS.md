# AGENTS.md

Instructions for AI coding agents working in this repository. Append new
instructions under "Instructions" as the owner gives them.

## Project

ydb-rs: Rust rewrite of libydb (YAML DataBlock). Cargo workspace: `ydb` (core
crate and CLI), `ydb-ffi` (C ABI, `libydb.so`/`libydb.a`). Interfaces: C
(`include/ydb.h`), C++ (`include/ydb.hpp`), Python (`bindings/python`),
TypeScript (`bindings/typescript`). See `README.md` for details.

## Build and test

- Rust toolchain lives in `~/.cargo/bin`; add it to `PATH` if `cargo` is not found.
- `make test` runs everything: Rust, C, C++, Python, TypeScript.
- Individual targets: `make test-rust`, `test-c`, `test-cpp`, `test-python`, `test-ts`.
- Before finishing a change: `cargo fmt --all`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`.

## Instructions

<!-- Add the owner's instructions below, one per bullet. -->

- **Tests are functional and per function or rule.** Every function and every rule
  (for example each YANG statement rule, each error, each warning kind) gets tests that
  call it as a user would, with at least one success case and at least one failure
  case. A change is not done until both exist and pass. Put them next to the
  existing tests of that area (`ydb/tests/`, `ydb/src/**` `#[cfg(test)]`, or the
  language bindings' tests for FFI behavior).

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
  `README.md`, to chat replies, to quoted standards, or to code, identifiers and quoted errors.
  Existing text is converted when it is edited, not all at once (see "Remaining work" of
  `docs/architecture.md`).

- **Standards: download, read, and keep them in `docs/standards/`.** Before designing or
  implementing anything a standard (RFC, YANG module, ...) governs, download its
  primary text, read the sections that apply in full, and base the design on that
  text, not on memory or summaries. Put the unmodified file in `docs/standards/` (for
  RFCs, from the RFC Editor as `rfcNNNN.txt`), check that its first lines name the
  right document, and add a row to `docs/standards/README.md` saying why it is there.
  Cite section numbers in docs and code comments. When a section was not read, say so
  instead of guessing.

- **Standard YANG modules are kept too, in `docs/standards/yang/`.** When a standard
  defines or uses a YANG module (for example `ietf-datastores`, `ietf-yang-types`),
  download the unmodified module, not a copy written from memory. Prefer the RFC text
  when it contains the module; otherwise take it from `https://github.com/YangModels/yang`
  (`standard/ietf/RFC/`) at a recorded commit, as `module@revision.yang`. Check that the
  `module` statement and the newest `revision` match the file name, and add a row to the
  "YANG modules" table in `docs/standards/README.md` with the source (repository and
  commit, or RFC and section) and why it is here. Modules that the first one imports go
  in too. `ydb/tests/standard_modules.rs` must load every file there; add a test when a
  module is added, and write what the parser cannot handle in "Remaining work".

- **CHANGELOG.md is kept up to date.** A change that a user of the crate, CLI, C/C++ headers
  or bindings can notice (a new function or behavior, a changed result, a new error or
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

- **Analysis of the original libydb goes into `docs/original-libydb.md`.** Every time the
  original C code (<https://github.com/neoul/libydb>) is read to understand a behavior, add a
  numbered section there: the commit read, the functions read, what was not read, what the
  original does, how ydb-rs compares, and the open decisions (which live in the design
  documents). Keep its "Remaining work" in step.
