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
