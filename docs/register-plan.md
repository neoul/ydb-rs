# `register` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The operation `register` replaces `claim`, `unclaim`, `subscribe` and `unsubscribe` in the
hub, in `Peer`, in `ypeer`, in `libydbx` and in the four bindings. The behavior stays.

**Architecture:** The hub keeps `Claims` and `Subs`. A registration with the role `owner` makes
one claim, and one with the role `subscriber` makes one subscription. Both have the `reg` of the
registration. The wire and the public functions change.

**Tech Stack:** Rust (`ydb`, `ydbx`), C, C++, Python, Go, TypeScript.

**Spec:** [register-design.md](register-design.md). Delete this plan when the work is complete.

**Branch:** `register`, made from `change-delivery`.

## Scope

In this plan:

- `register` and `unregister`, the roles `subscriber` and `owner`, and the fields `reg`,
  `priority`, `initial`, `tags`, `schema`, `on_lost`, `preempt`, `restore`, `refresh_ms` and
  `handles`.
- `handles` accepts `call` and `refresh`.
- The notice `owner` with `reg` and a state: `first` or `waiting`.

Not in this plan. They come with the delivery of a change
([change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack):

- `check` and `apply` in `handles`, and the mark `refuse` in `on_lost`. The hub answers
  `bad_value` for them until then.
- More than one active owner of a path, the state `active`, and the second registration for
  `config_from`.

## Global Constraints

- Test first (TDD): each new test fails before its code exists.
- Each rule gets a success and a failure test through a real hub.
- Before each commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets`,
  `make test-rust`. Tasks 5 and 6 also run `make test-bindings`.
- English text is ASD-STE100 Plain. A `.rs` comment names a project document by its path.
- A name of the form `x_of` is for a free function only.
- A change that a user can notice adds a line to `CHANGELOG.md` in the same commit.
- No function with `claim` or `subscribe` in its name stays in a public interface (owner).

## Review Focus

- A second `register` with a `reg` that the connection has: `bad_value`, and the first
  registration stays as it was.
- `unregister` of a registration with both roles ends the claim and the subscription. The state
  of the owner follows `on_lost`, as `unclaim` does now.
- After a reconnection, each registration is there again with the same `reg`. The numbers that
  the program holds stay valid.
- A `call` to a path whose owner does not have `call` in `handles` gets `no_owner` at once. It
  does not wait for the time limit.
- The operations `claim`, `unclaim`, `subscribe` and `unsubscribe` get `unknown_op`.

---

### Task 1: The messages `register` and `unregister`

**Files:** `ydb/src/ipc/op.rs`, `ydb/src/ipc/message.rs` (tests in the same files).

**Produces:**

```rust
pub(crate) enum Role { Subscriber, Owner }
pub(crate) enum Handle { Call, Refresh, Check, Apply }
pub(crate) enum LostMark { Remove, Stale, Keep, Refuse }
Operation::Register {
    reg: u64, datastore: String, path: String, roles: Vec<Role>,
    handles: Vec<Handle>, priority: i64, on_lost: Vec<LostMark>,
    preempt: bool, restore: bool, refresh_ms: Option<u64>,
    initial: bool, tags: bool, schema: Option<String>,
}
Operation::Unregister { reg: u64 }
```

- [ ] Tests in `message.rs`, next to the round-trip tests: a `register` with each field and a
  `register` with only `reg`, `datastore`, `path` and `roles` give the same value after encode
  and decode. `on_lost` is a list on the wire. `roles: []`, an unknown role, an unknown handle
  and two of `remove`, `stale`, `keep` in `on_lost` give a decode error.
- [ ] Run them. They fail to compile: the variants are missing.
- [ ] Code: the two variants with encode and decode. The four old operations stay for now.
- [ ] `make test-rust`, commit.

### Task 2: The hub handles `register` and `unregister`

**Files:** `ydb/src/ipc/hub/` (`mod.rs`, `requests.rs`, `claims.rs`, `subs.rs`, `ownership.rs`,
`refresh.rs`, `delivery.rs`), tests in `hub/tests.rs` and a new `ydb/tests/ipc_register.rs`.

**Consumes:** Task 1. **Produces:** `Claim` and `Sub` have `reg: u64`. A `Notify` for a
registration has that `reg` as its number.

- [ ] Tests (hub): each rule of "The operation" of the spec that is in the scope.
  - `[subscriber]` gets the content, `synced` and each change, as `subscribe` does.
  - `[owner]` writes its path, and another peer gets `not_owner`.
  - `[subscriber, owner]` at a fixed path does both with one `reg`.
  - `unregister` ends both, and the state follows `on_lost`.
  - Refused with `bad_value`: a `reg` that exists, `owner` with a pattern, `owner` in an `any`
    datastore, a field of an owner without `owner`, `check` or `apply` in `handles`, `refuse`
    in `on_lost`, `refresh_ms` without `refresh` in `handles`.
  - A `call` goes to an owner with `call` in `handles`. Without it the answer is `no_owner`.
  - A `get` asks only an owner with `refresh` in `handles`.
  - Two owners of one path: the notice `owner` has `reg` and the state `first` or `waiting`.
- [ ] Run them. They fail: the hub answers `unknown_op`.
- [ ] Code: `Hub::register` and `Hub::unregister` call the functions that `claim`, `unclaim`,
  `subscribe` and `unsubscribe` use now. The old operations still work.
- [ ] `make test-rust`, commit.

### Task 3: `Peer::register`

**Files:** `ydb/src/ipc/peer.rs`, `ydb/src/ipc/local.rs`, `ydb/src/ipc/peer_tests.rs`,
`ydb/tests/ipc_*.rs`, `ydb/tests/hub_load.rs`, `ydb/src/bin/ypeer.rs`.

**Produces:**

```rust
pub struct Registration {            // Default: no role
    pub subscriber: bool,
    pub owner: bool,
    pub handles: Vec<Handle>,        // pub enum Handle { Call, Refresh }
    pub priority: i64,
    pub on_lost: OnLost,             // pub enum OnLost { Stale, Remove, Keep }
    pub preempt: bool,               // default true
    pub refresh: Option<Duration>,
    pub initial: bool,               // default true
    pub local: bool,
}
impl Registration {
    pub fn subscriber() -> Self;
    pub fn owner(priority: i64) -> Self;
}
impl Peer {
    pub fn register(&mut self, datastore: &str, path: &str, r: Registration) -> Result<u64>;
    pub fn unregister(&mut self, reg: u64) -> Result<()>;
}
pub enum OwnerState { First, Waiting }
Incoming::Owner { reg: u64, state: OwnerState }
Request::Register { .. }, Request::Unregister { reg }
```

`Incoming::Change`, `Event`, `Stale` and `Synced` have `reg` in place of `sub`. `Peer` has no
callbacks, so the program gives `handles`. The callbacks of `libydbx` fill it (Task 5).

- [ ] Tests in `ydb/tests/ipc_register.rs`: a subscriber and an owner through a real hub, a
  registration with both roles, `unregister`, a `register` with no role (`Err`), and a
  reconnection that gives each registration back with its `reg`.
- [ ] Run them. They fail to compile.
- [ ] Code: `register`, `unregister`, and one list of registrations for the reconnection in
  place of the list of claims and the list of subscriptions. Remove `claim`, `claim_with`,
  `claim_refresh`, `claim_refresh_with`, `unclaim`, `subscribe`, `unsubscribe`, `SubOptions`,
  `Request::Claim`, `Request::Unclaim`, `Request::Subscribe` and `Request::Unsubscribe`.
- [ ] Move each test and `ypeer` to `register`. The commands of `ypeer` keep their names.
- [ ] `make test-rust`, `CHANGELOG.md` (Changed), commit.

### Task 4: Remove the old operations

**Files:** `ydb/src/ipc/op.rs`, `ydb/src/ipc/message.rs`, `ydb/src/ipc/hub/`.

- [ ] Test (hub): each of `claim`, `unclaim`, `subscribe`, `unsubscribe` gets `unknown_op`. A
  `notify` has the key `reg` and no key `sub`.
- [ ] Run it. It fails: the hub accepts them.
- [ ] Code: remove the four variants and their handlers. Move the hub tests that use them to
  `register`. The wire key of `Notify` is `reg`.
- [ ] `make test-rust`, `CHANGELOG.md` (Removed), commit.

### Task 5: `libydbx`, C and C++

**Files:** `ydbx/src/` (`lib.rs`, `serve.rs`), `ydbx/include/ydbx.h`, `ydbx/include/ydbx.hpp`,
`ydbx/tests/`, `ydbx/cpp/tests/`, `ydbx/examples/`, `ydbx/cpp/examples/`.

**Produces:**

```c
typedef struct ydbx_registration {
    uint32_t roles;          /* YDBX_ROLE_SUBSCRIBER | YDBX_ROLE_OWNER */
    uint32_t handles;        /* YDBX_HANDLE_CALL | YDBX_HANDLE_REFRESH */
    int64_t priority;
    const char *on_lost;     /* "stale", "remove", "keep", or NULL for "stale" */
    uint32_t flags;          /* YDBX_REG_NO_INITIAL, YDBX_REG_LOCAL, YDBX_REG_NO_PREEMPT */
    uint64_t refresh_ms;     /* 0: none */
} ydbx_registration;
ydbx_status ydbx_register(ydbx_peer *peer, const char *datastore, const char *path,
                          const ydbx_registration *r, uint64_t *reg);
ydbx_status ydbx_unregister(ydbx_peer *peer, uint64_t reg);
```

`YDBX_REQ_REGISTER` and `YDBX_REQ_UNREGISTER` replace the four request kinds. A request of
`YDBX_REQ_REGISTER` with a callback gets each event of its registration: what the callbacks of
`YDBX_REQ_SUBSCRIBE` and `YDBX_REQ_CLAIM` get now. `ydbx_claim`, `ydbx_claim_refresh`,
`ydbx_unclaim`, `ydbx_subscribe` and `ydbx_unsubscribe` go away. The C++ class gets `register_`
and `unregister` with the same content.

- [ ] Tests in C and C++, next to the tests of the events and the callbacks: a subscriber, an
  owner that answers a `call`, both roles with one callback, `unregister`, and `roles` 0 gives
  `YDBX_INVALID`.
- [ ] Run them. They fail to compile.
- [ ] Code, then move each test and each example.
- [ ] `make test-rust`, `make test-bindings`, `CHANGELOG.md`, commit.

### Task 6: Python, Go and Node

**Files:** `ydbx/python/`, `ydbx/go/`, `ydbx/node/` (sources, tests, examples).

**Produces:** in each package, `register` with the fields of `ydbx_registration` in the form of
the language (keyword arguments, an options struct, an options object) and `unregister`. The
functions with `claim` or `subscribe` in their names go away.

- [ ] Tests in each package, as in Task 5. Run them. They fail.
- [ ] Code, then move each test and each example.
- [ ] `make test-bindings`, `CHANGELOG.md`, commit.

### Task 7: Documents

- [ ] `docs/ipc-design.md`: the terms, the table of the operations, the notices and the wire
  examples use `register`. Move the facts of [register-design.md](register-design.md) that are
  built into it, and keep in register-design.md the reasons and what is not built.
- [ ] Each other document of ydb-rs that names `claim` or `subscribe` as an operation or a
  function: `callback-design.md`, `preempt-design.md`, `reconnect-design.md`,
  `pull-read-design.md`, `write-ownership-design.md`, `any-datastore-design.md`,
  `local-data-design.md`, `peer-schema-design.md`, `ffi-design.md`, `datastores.md`,
  `docs/guides/`, `README.md` with "미완료 항목".
- [ ] `docs/introduction.ko.md`, if it names them: the three copies change together.
- [ ] ydb-stack `docs/architecture.md` and ydb-netconf, if they name them.
- [ ] `make check-docs` in each repository. Delete this plan and its index row. Commit.
