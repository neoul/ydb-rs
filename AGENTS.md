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

- **No direct commits or pushes to `main`.** Work on a branch, push the branch, and
  open a pull request. Merge only through the pull request, after it exists. Do not
  merge it without the owner's say-so.
