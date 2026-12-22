# `check`, `apply` and `revert` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An `edit` or a `commit` of configuration asks the owners of the changed paths before
the datastore changes. Each owner gets the difference with the old and the new values. If one
owner refuses, the hub takes the change back from the others, and the client gets the error.

**Architecture:** The hub makes the new content in a scratch store and computes one change set
for each owner. A new part of the hub, the transaction, sends `check`, then `apply` in the order
of `priority`, and waits for the replies as it does for a `refresh`. It then changes the
datastore, or sends `revert`. `Peer` gives the program the events `Check` and `Apply`. A
`revert` comes as an `Apply` with old and new swapped.

**Tech Stack:** Rust (`ydb`, `ydbx`), C, C++, Python, Go, TypeScript.

**Spec:** [change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack, [register-design.md](register-design.md) and [transaction-design.md](transaction-design.md).
Delete this plan when the work is complete.

**Branch:** `apply`, made from `change-delivery`.

## Scope

In this plan:

- The change set: `created`, `modified` and `deleted` entries with `old` and `new`.
- `check` and `apply` in `handles`, in a datastore with `write_permission=any` and a schema.
- An owner registration in a datastore with `write_permission=any`. The rule "such a datastore
  has no owners" goes away.
- `timeout_ms` of an `edit` and of a `commit`.
- The transaction of one step for an `edit` and for a `commit` of a candidate: `check`, `apply`
  by `priority`, `revert`, the time limit, and a lost owner during the transaction.
- `Peer`, `ypeer`, `libydbx` and the four bindings.

Not in this plan:

- `begin` and a transaction that a client opens, and the candidate as a shared transaction
  ([transaction-design.md](transaction-design.md)).
- The mark `refuse` in `on_lost`. It stays `bad_value`.
- An owner with `initial` that gets all of the configuration as its first `apply`.
- One active owner among copies with the same name. Each owner registration is active.
- `moved` entries of `ordered-by user` lists.
- The stub tool, and the executor on the change set.
- The second registration for `config_from` by the library.

## Decisions of this plan

The design leaves these points open. This plan decides them. The owner confirmed P4, P8 and
P10 on 2026-12-22. The owner did not confirm the others.

| # | Point | Decision | Cost if wrong |
|---|---|---|---|
| P1 | level of an entry (E2 of the design) | a leaf, a leaf-list entry, a list entry and a presence container. A list entry or a container that is created or deleted is one entry with its whole value. | a change of the function that makes the entries |
| P2 | which entries an owner gets | the difference of the content at its path and below it. An owner with an empty difference takes no part. | the same |
| P3 | `txn` | a number that the hub counts up. It is not the version of the datastore: a transaction that fails must not share its number with the next one. | a change of one field |
| P4 | time limit | the client gives `timeout_ms` in the `edit` or the `commit` (1 to 60000). Without it, `txn_timeout_ms` of the hub applies (default 4000, `yhub --txn-timeout MS`). The time is for `check` and all `apply` requests together, and one more time for the `revert` requests. `Peer` waits two times the limit and 2 s for the reply. | a change of a default |
| P5 | the peer that sends the edit owns the path | the hub does not ask it. It knows its own change. | that peer needs a second connection |
| P6 | another change of the datastore during a transaction | `in_use`. The queue of [transaction-design.md](transaction-design.md) comes with `begin`. | a client tries again |
| P7 | the error for the client | the code, the message and the detail of the owner that refused. `timeout` if it did not answer. `owner_lost` if its connection ended. | a change of the codes |
| P8 | an owner in a datastore with `write_permission=any` | valid. The setting tells who can send an `edit`: only the owner, or each peer. In an `any` datastore the owner does not keep other peers from a write. It handles `check`, `apply` and `call`. The fields for state are `bad_value` there: `refresh` in `handles`, `refresh_ms`, `on_lost`, `preempt: false` and `restore`. It gets no notice `owner`. The setting keeps its name until the owner decides the combined datastore ([datastore-pair-design.md](datastore-pair-design.md)). | a change of the rules of `register` |
| P10 | a `check` or an `apply` that is larger than the `max_frame` of the owner | the edit fails with `bad_value`, as a `call` does. The hub does not cut the change set into parts. | a client makes smaller edits |
| P9 | `revert` in the library | `Peer` keeps the change set of the newest `txn` of each registration. A `revert` gives the program `Apply` with `revert: true`, the entries in the reverse order, and `old` and `new` swapped. | the program gets one more function |

## Global Constraints

- Test first (TDD): each new test fails before its code exists.
- Each rule gets a success and a failure test. The rules of the hub also get a test through a
  real hub.
- Before each commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets`,
  `make test-rust`. Tasks 5 and 6 also run `make test-bindings`.
- English text is ASD-STE100 Plain. A `.rs` comment names a project document by its path.
- A name of the form `x_of` is for a free function only.
- A change that a user can notice adds a line to `CHANGELOG.md` in the same commit.
- An edit that concerns no owner with `check` or `apply` works as now, with the same messages in
  the same order.
- The datastore does not change before each `apply` has its `ok`.

## Review Focus

- An owner that gets `apply` and loses its connection before the reply: the others get
  `revert`, the client gets `owner_lost`, and the datastore is as it was.
- A reply that comes after the time limit, or after the transaction ended: the hub ignores it.
- An edit that changes nothing (a merge of the same value): no `check`, no `apply`, and the
  reply is `ok` at once.
- A `delete` of a list entry above the path of an owner: the owner gets `deleted` entries for
  its own part only.
- A `revert` for an `apply` that the owner refused, or that it did not get: the hub does not
  send it.
- A `timeout_ms` longer than 10 s: the client waits for the reply, and does not stop first.
- A change set that is larger than the `max_frame` of one owner: no owner gets an `apply`.
- The client that sent the edit loses its connection during the transaction: the transaction
  ends as usual, and no reply goes out.

---

### Task 1: The change set

**Files:** new `ydb/src/ipc/hub/delta.rs` (tests in `ydb/src/ipc/hub/delta_tests.rs`),
`ydb/src/ipc/hub/mod.rs` (the `mod` lines), `ydb/src/ipc/hub/candidate.rs` (uses it).

**Produces:**

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeltaOp { Created, Modified, Deleted }

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Delta {
    pub op: DeltaOp,
    pub path: Vec<String>,      // the canonical path of the node
    pub old: Option<Value>,     // None for Created
    pub new: Option<Value>,     // None for Deleted
}

/// The entries that make `new` from `old`, which are the content at `at`.
pub(crate) fn deltas(schema: &SchemaSet, at: &Path, old: &Value, new: &Value) -> Vec<Delta>;
```

Order of the result (N4 of the design): each `Deleted` entry first, a lower node before an
upper node. Then `Created` and `Modified` in the order of the schema, an upper node before a
lower node.

- [ ] **Step 1: Write the failing tests** in `delta_tests.rs`, with a schema that has a
  container, a presence container, a list with a leaf-list, and a leaf with a default:
  - `a_changed_leaf_is_one_modified_entry_with_old_and_new`
  - `a_new_list_entry_is_one_created_entry_with_its_whole_value`
  - `a_deleted_list_entry_is_one_deleted_entry_with_its_whole_value`
  - `a_leaf_list_entry_is_created_and_deleted_alone`
  - `a_presence_container_is_created_and_deleted_as_one_entry`
  - `the_same_content_gives_no_entry`
  - `deletes_come_first_and_lower_nodes_first`
  - `a_changed_leaf_in_a_list_entry_that_stays_is_modified_at_the_leaf`
- [ ] **Step 2: Run** `cargo test -p ydb --lib hub::delta`. Expected: it does not build,
  because `deltas` is missing.
- [ ] **Step 3: Implement `deltas`.** Walk the two values with the schema, as `diff` in
  `candidate.rs` does.
- [ ] **Step 4: Run the tests.** Expected: PASS.
- [ ] **Step 5: Commit** "Make the change set of two contents".

### Task 2: The messages `check`, `apply` and `revert`

**Files:** `ydb/src/ipc/op.rs`, `ydb/src/ipc/message.rs`, `ydb/src/ipc/hub/register.rs`,
`ydb/src/ipc/hub/register_tests.rs`, `ydb/src/ipc/hub/config.rs`, `ydb/src/bin/yhub.rs`,
`ydb/src/ipc/hub/lock.rs`, `ydb/src/ipc/hub/delivery.rs`, `ydb/src/ipc/hub/tests.rs`.

**Consumes:** `Delta` of Task 1.

**Produces:**

```rust
Operation::Check  { reg: u64, txn: u64, datastore: String, timeout_ms: u64, changes: Vec<Delta> }
Operation::Apply  { reg: u64, txn: u64, datastore: String, timeout_ms: u64, changes: Vec<Delta> }
Operation::Revert { reg: u64, txn: u64, datastore: String, timeout_ms: u64 }
Operation::Edit   { .., timeout_ms: Option<u64> }
Operation::Commit { datastore: String, timeout_ms: Option<u64> }
HubConfig::txn_timeout_ms: u64   // default 4000
```

On the wire:

```yaml
op: apply
reg: 1
txn: 42
datastore: running
timeout_ms: 4000
changes:
  - {op: deleted, path: "/interfaces/interface[name=eth0]/mtu", old: 1500}
  - {op: modified, path: /interfaces/interface[name=eth1]/enabled, old: true, new: false}
```

Rules of `register` (P8):

- An owner registration is valid in a datastore with `write_permission=any`. `Hub::owner_only`
  and its message "has no owners" go away.
- `check` and `apply` in `handles` need a datastore with `write_permission=any` and a schema.
  In another datastore they are `bad_value`.
- In a datastore with `write_permission=any`, `refresh` in `handles`, `refresh_ms`, `on_lost`,
  `preempt: false` and `restore` are `bad_value`.
- A `call` at a path of such a datastore goes to the owner of the path with `call` in
  `handles`, as in an `owner` datastore.
- An `edit` of such a datastore needs no owner, as now. An owner does not refuse the write of
  another peer.

Rules of `timeout_ms` (P4): an `edit` and a `commit` take 1 to 60000. Another value is
`bad_value`. An `edit` of a datastore with `write_permission=owner` ignores it.

- [ ] **Step 1: Write the failing tests.** In `message.rs`: the three messages keep their
  content through bytes, and an `edit` and a `commit` keep `timeout_ms`. In `op.rs`: a `changes`
  entry without `op` or `path`, and an unknown `op`, are `bad_request`. In `register_tests.rs`:
  each rule above, one success and one failure. In `tests.rs`: a `call` reaches the owner of a
  path in an `any` datastore, an `edit` of another peer at that path succeeds, and
  `timeout_ms: 0` of an `edit` is `bad_value`. Change the tests that expect `bad_value` for an
  owner in an `any` datastore.
  Remove `check` and `apply` from the list "not built yet" of
  `a_registration_that_breaks_a_rule_is_refused_and_changes_nothing`.
- [ ] **Step 2: Run** `cargo test -p ydb --lib`. Expected: FAIL, the messages are unknown and
  the hub answers `bad_value` for `apply`.
- [ ] **Step 3: Implement** the three operations, their text form, the rules of `register` and
  the setting `--txn-timeout MS` (1 to 60000, else the hub does not start).
- [ ] **Step 4: Run** `make test-rust`. Expected: PASS.
- [ ] **Step 5: Commit** "Add the messages check, apply and revert".

### Task 3: The transaction of one step in the hub

**Files:** new `ydb/src/ipc/hub/txn.rs` (tests in `ydb/src/ipc/hub/txn_tests.rs`),
`ydb/src/ipc/hub/write.rs`, `ydb/src/ipc/hub/candidate.rs`, `ydb/src/ipc/hub/mod.rs`,
`ydb/src/ipc/hub/owner_regs.rs`.

**Consumes:** `deltas`, the three operations, `txn_timeout_ms`.

**Produces:**

```rust
/// The owners with `check` or `apply` at `path`, above it or below it.
impl OwnerRegs { pub(crate) fn takers(&self, datastore: &str, path: &[String]) -> Vec<&OwnerReg>; }
/// `OwnerReg` has `checks: bool` and `applies: bool`.

pub(super) struct Txns { /* the transaction in flight of each datastore, and the counter */ }
impl Txns {
    pub(crate) fn busy(&self, datastore: &str) -> bool;
    pub(crate) fn deadlines(&self) -> Vec<Instant>;
}
impl Hub {
    /// Start the transaction of `list`. `Ok(true)`: the owners are asked, and the reply of
    /// the request `id` of `conn` comes later. `Ok(false)`: no owner takes part.
    fn txn_start(&mut self, out: &mut Vec<Out>, conn: u64, id: Option<u64>, peer: &str,
                 datastore: &str, list: Vec<Entry>, then: After, timeout_ms: Option<u64>,
                 now: Instant) -> Result<bool, Fault>;
    /// The reply of an owner to a request of a transaction.
    fn txn_reply(&mut self, out: &mut Vec<Out>, conn: u64, id: u64,
                 result: Result<(), Fault>, now: Instant);
}
/// What the hub does after the datastore has the change: nothing for an `edit`, the end of a
/// `commit` for a candidate.
pub(super) enum After { Edit { before: bool }, Commit { candidate: String } }
```

The steps of one transaction:

1. The hub applies `list` to a scratch store (`TreeStore::checked`) with the content of the
   datastore. An error of the store is the error of the edit, as now.
2. For each owner of `takers` that is not the peer of the edit (P5), the hub makes `deltas` of
   the old and the new content at the path of the owner. An owner without entries is left out.
3. If no owner is left, the result is `Ok(false)`, and the caller changes the datastore as now.
4. The hub sends `check` to each owner with `checks`, all at the same time. An error ends the
   transaction: the client gets it (P7).
5. The hub sends `apply` to the owners with `applies` that have the highest `priority`. When
   all of them answered `ok`, the next lower `priority` follows.
6. After the last `ok`, the hub applies `list` to the datastore with `Hub::apply`, runs `After`,
   and answers the client `ok`. If the store refuses now, step 7 follows for all owners.
7. After an error, a lost connection or the time limit, the hub sends `revert` to each owner
   that got `apply` and did not answer with an error, the lowest `priority` first. It waits for
   the replies up to the time limit. Then the client gets the first error.

Other rules:

- While a datastore has a transaction, an `edit`, a `commit` and a `discard` of it, and an
  `edit` of its candidate, get `in_use` (P6).
- The id of each request to an owner comes from the counter of the refreshes, and `from` is the
  id of the hub.
- At the time limit, the hub sends `cancel` to each owner that did not answer.
- The time limit is `timeout_ms` of the request, or `txn_timeout_ms` (P4). Each request to an
  owner has the time that is left as its `timeout_ms`.
- Before the first request goes out, the hub makes the bytes of each `check` and each `apply`.
  If one is larger than the `max_frame` of its owner, the edit fails with `bad_value` (P10).

- [ ] **Step 1: Write the failing tests** in `txn_tests.rs` with the `Sim` of `tests.rs`:
  - `an_edit_without_an_owner_that_applies_works_as_before`
  - `an_owner_gets_apply_with_old_and_new_and_the_edit_waits_for_its_ok`
  - `the_datastore_and_the_subscribers_change_only_after_each_ok`
  - `appliers_get_apply_in_the_order_of_priority`
  - `appliers_with_the_same_priority_get_apply_at_the_same_time`
  - `an_error_of_an_applier_reverts_the_others_and_reaches_the_client`
  - `an_applier_that_refused_gets_no_revert`
  - `a_check_comes_before_each_apply_and_its_error_ends_the_edit_without_a_revert`
  - `an_owner_gets_only_the_entries_at_its_path`
  - `an_edit_that_changes_nothing_asks_no_owner`
  - `the_peer_of_the_edit_is_not_asked`
  - `another_edit_during_a_transaction_is_in_use`
  - `an_applier_that_does_not_answer_in_time_is_cancelled_and_the_edit_is_timeout`
  - `an_applier_whose_connection_ends_gives_owner_lost_and_the_others_revert`
  - `a_late_reply_is_ignored`
  - `the_time_limit_of_the_request_replaces_that_of_the_hub`
  - `a_change_set_larger_than_the_frame_of_an_owner_is_bad_value_and_asks_no_owner`
  - `the_client_that_leaves_does_not_stop_the_transaction`
  - `a_commit_of_a_candidate_asks_the_owners_of_the_target`
  - `a_commit_that_an_owner_refuses_keeps_the_candidate_and_the_target`
- [ ] **Step 2: Run** `cargo test -p ydb --lib hub::txn`. Expected: FAIL. The owner gets no
  `apply`, and the edit answers at once.
- [ ] **Step 3: Implement** `takers`, `Txns`, `txn_start` and `txn_reply`. In `Hub::edit` and
  `Hub::commit`, for a datastore with `write_permission=any`: refuse with `in_use` if `busy`,
  then call `txn_start`. The dispatch in `mod.rs` sends no reply when the result is `Ok(true)`.
  `closed_now` and `tick_now` tell the transactions of a lost connection and of the time.
- [ ] **Step 4: Run** `make test-rust`. Expected: PASS, also with the threads of the hub.
- [ ] **Step 5: Commit** "Ask the owners before an edit changes the datastore".

### Task 4: `Peer` and `ypeer`

**Files:** `ydb/src/ipc/peer.rs`, `ydb/src/ipc/peer_tests.rs`, `ydb/src/lib.rs`, new
`ydb/tests/ipc_apply.rs`, `ydb/src/bin/ypeer.rs`, `ydb/tests/ipc_cli.rs`.

**Produces:**

```rust
pub enum Handle { Call, Refresh, Check, Apply }
pub enum DeltaOp { Created, Modified, Deleted }
pub struct Delta { pub op: DeltaOp, pub path: String, pub old: Option<String>, pub new: Option<String> } // YAML
pub struct IncomingChange {
    pub request: IncomingCall,   // answer it with Peer::respond(&c.request, None) or respond_error
    pub txn: u64,
    pub changes: Vec<Delta>,
    pub revert: bool,            // only for Apply: take the change back
}
Incoming::Check(IncomingChange)
Incoming::Apply(IncomingChange)
```

- `Peer` keeps the changes of the newest `txn` of each registration. For a `revert` it gives
  `Incoming::Apply` with `revert: true`, the entries in the reverse order, and `old` and `new`
  swapped. `Created` becomes `Deleted`, and `Deleted` becomes `Created` (P9).
- A `revert` for a `txn` that the peer does not have gets the answer `ok` from `Peer`. The
  program gets no event.
- After a reconnection, `Peer` registers again with `check` and `apply` in `handles`.
- `EditOptions::timeout: Option<Duration>` of `Peer::edit_with`, and
  `Peer::commit_within(candidate, timeout)`, give `timeout_ms`. `Request::Edit` and
  `Request::Commit` have `timeout: Option<Duration>`. For an `edit` and a `commit`, `Peer` waits
  two times the limit and 2 s for the reply. Without a limit it waits 10 s, as now.
- `ypeer edit` and `ypeer commit` take `--timeout MS`.
- `ypeer apply PATH COMMAND [--check COMMAND] [--priority N]` registers as owner with `apply`.
  For each `Apply` it runs `COMMAND` with the changes as YAML on stdin, and the environment
  variable `YDB_REVERT=1` for a revert. Exit status 0 answers `ok`. Another status answers
  `invalid` with the first line of stderr.

- [ ] **Step 1: Write the failing tests.** In `ipc_apply.rs`, through a real hub:
  - `an_applier_gets_the_change_and_the_edit_returns_after_its_answer`
  - `an_error_of_an_applier_is_the_error_of_the_edit_and_the_data_stays`
  - `a_revert_comes_as_an_apply_with_old_and_new_swapped`
  - `a_checker_refuses_and_no_applier_is_asked`
  - `an_applier_is_there_again_after_a_reconnection`
  - `an_edit_with_a_long_limit_waits_for_a_slow_applier`
  - `an_edit_with_a_short_limit_is_timeout_and_the_data_stays`
  In `ipc_cli.rs`: `ypeer_apply_runs_its_command_for_a_change`, and
  `ypeer_apply_answers_the_error_of_a_command_that_fails`.
- [ ] **Step 2: Run** `cargo test -p ydb --test ipc_apply`. Expected: it does not build,
  because `Handle::Apply` is missing.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-rust`. Expected: PASS.
- [ ] **Step 5: Commit** "Give a program the changes to check and to apply".

### Task 5: `libydbx`, C and C++

**Files:** `ydbx/include/ydbx.h`, `ydbx/include/ydbx.hpp`, `ydbx/src/{abi,lib,owned,serve}.rs`,
new `ydbx/tests/c/apply.c`, `ydbx/tests/c_api.rs`, new `ydbx/cpp/tests/apply.cpp`,
`ydbx/cpp/run_tests.sh`.

**Produces (ABI 10):**

```c
#define YDBX_HANDLE_CHECK 4u
#define YDBX_HANDLE_APPLY 8u
typedef enum { YDBX_DELTA_CREATED = 0, YDBX_DELTA_MODIFIED, YDBX_DELTA_DELETED } ydbx_delta_op;
typedef struct { ydbx_delta_op op; const char *path; const char *old_yaml; const char *new_yaml; } ydbx_delta;
/* new event kinds, after YDBX_EVENT_REFRESH */
YDBX_EVENT_CHECK, YDBX_EVENT_APPLY
/* new members of ydbx_event, at its end */
uint64_t txn; const ydbx_delta *deltas; size_t delta_count; int revert;
```

- The events `CHECK` and `APPLY` have `reg`, `from`, `id`, `datastore`, `timeout_ms`, `txn` and
  the entries. The program answers with `ydbx_respond(peer, from, id, NULL)` or
  `ydbx_respond_error`.
- An event that no function gets is answered `no_handler`, as a call.
- They go to the callback of their registration, by `reg`.
- `ydbx_edit_within(peer, datastore, changes, count, if_version, flags, timeout_ms)` and
  `ydbx_commit_within(peer, candidate, timeout_ms)`. `timeout_ms` of `ydbx_request` is also for
  `YDBX_REQ_EDIT` and `YDBX_REQ_COMMIT`. 0 is the limit of the hub.
- C++: `Registration::handle_check`, `handle_apply`, `Kind::Check`, `Kind::Apply`,
  `struct Delta { DeltaOp op; std::string path; std::optional<std::string> old_yaml, new_yaml; }`,
  `Event::txn`, `Event::deltas`, `Event::revert`.

- [ ] **Step 1: Write the failing tests** `apply.c` and `apply.cpp`: an applier gets the
  entries and answers, an error reaches the edit, a revert has the mark and the swapped values,
  an event without a function gets `no_handler`, and `ydbx_abi_version() == 10`.
- [ ] **Step 2: Run** `cargo test -p ydbx` and `ydbx/cpp/run_tests.sh`. Expected: they do not
  build, because the names are missing.
- [ ] **Step 3: Implement.** Set `ABI_VERSION` to 10 in Python and Node too, so that they load.
- [ ] **Step 4: Run** `make test-rust` and `make test-bindings`. Expected: PASS.
- [ ] **Step 5: Commit** "Give the changes to check and to apply in libydbx, C and C++".

### Task 6: Python, Go and Node

**Files:** `ydbx/python/ydbx/{_abi,__init__}.py`, new `ydbx/python/tests/test_apply.py`,
`ydbx/go/ydbx.go`, new `ydbx/go/apply_test.go`, `ydbx/node/src/{abi,types,worker,index}.ts`, new
`ydbx/node/test/apply.test.ts`.

**Produces:**

- Python: `handles=["check", "apply"]`, event kinds `"check"` and `"apply"`, `Event.txn`,
  `Event.changes` (a list of `Delta(op, path, old, new)` with `op` as a name), `Event.revert`.
- Go: `HandleCheck`, `HandleApply`, the kinds `Checked` and `Applied`, `Event.Txn`,
  `Event.Changes []Delta`, `Event.Revert`.
- Node: `handles: ["check", "apply"]`, the kinds `"check"` and `"apply"`, `txn`, `changes`,
  `revert`.
- The time limit of an edit and of a commit: Python `edit(.., timeout=)` and
  `commit(.., timeout=)`, Go `EditWithin` and `CommitWithin`, Node `{timeoutMs}`. C++ has
  `edit(.., timeout)` and `commit(.., timeout)` in Task 5.

- [ ] **Step 1: Write the failing tests**, the same cases as `apply.c`, in each language.
- [ ] **Step 2: Run** `make test-bindings`. Expected: FAIL, `"apply"` is not a handle.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-bindings`. Expected: PASS.
- [ ] **Step 5: Commit** "Give the changes to check and to apply in Python, Go and Node".

### Task 7: The documents

**Files:** `docs/ipc-design.md`, `docs/register-design.md`, `docs/transaction-design.md`,
`docs/errors.md`, `docs/callback-design.md`, `docs/ffi-design.md`, `docs/any-datastore-design.md`,
`docs/datastore-pair-design.md`, `docs/README.md`, `README.md`,
`CHANGELOG.md`, and `docs/change-delivery-design.md` of ydb-stack on a branch `apply` there.
Delete `docs/apply-plan.md`.

- [ ] **Step 1:** `ipc-design.md`: the three operations, the change set, the order of one
  transaction, the rules of `register` for `check` and `apply`, `txn_timeout_ms`.
- [ ] **Step 2:** `register-design.md` and `transaction-design.md`: say what is built, and
  update "Remaining work". Add each item of "Not in this plan", and P1 to P9 as decisions that
  the owner did not confirm, unless the owner confirmed them.
- [ ] **Step 3:** `any-datastore-design.md`: the setting `write_permission` tells who can send
  an `edit`. An `any` datastore can have owners, and they examine and apply. The name of the
  setting stays until the owner decides the combined datastore. Write this in "Remaining work"
  of `datastore-pair-design.md` too.
- [ ] **Step 3b:** ydb-stack `change-delivery-design.md`: the status, E2 as built, and
  "Remaining work".
- [ ] **Step 4: Run** `make check-docs`. Expected: PASS.
- [ ] **Step 5: Commit** "Describe check, apply and revert, and remove the plan".
