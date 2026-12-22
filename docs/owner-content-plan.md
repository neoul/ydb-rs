# Old and new content for an owner: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `check` and `apply` give an owner the old and the new content of its path. The number
`txn`, the request `revert` and the list `changes` leave the messages.

**Architecture:** The hub keeps its steps for one change (`ydb/src/ipc/hub/txn.rs`). It sends
the two trees with the tags of the lists. The peer library computes the list of differences
from the tags, without a schema. To take a change back, the hub sends `apply` with the two trees
the other way.

**Tech stack:** Rust (`ydb`, `ydbx`), C, C++, Python, Go, Node. No new dependency.

**Spec:** [transaction-design.md](transaction-design.md), "The messages for an owner". The
reasons are in
[change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack.

## Global constraints

- The rules of `AGENTS.md`: write the test first, a success and a failure test for each rule, a
  line in `CHANGELOG.md` in the commit of each change that a user can notice, English in
  Simplified Technical English.
- Before each commit: `cargo fmt --all`, `cargo clippy --workspace --all-targets`,
  `make test-rust`. After a change of `ydbx` or of `Peer`: `make test-bindings` too.
- The ABI version of `libydbx` becomes 11. `_abi.py`, `abi.ts` and the Go package change with
  `ydbx.h` in the same commit, so that each commit passes `make test-bindings`.
- No stage of compatibility: the old fields and `revert` go away in the commit that adds the new
  fields.
- The steps of the hub do not change: who takes part, the order, the time limits, `in_use`,
  `cancel`, the errors `timeout` and `owner_lost`.

## Decisions of this plan

| # | Point | Decision |
|---|---|---|
| D1 | the fields of `check` and `apply` | `reg`, `datastore`, `path`, `timeout_ms`, `old`, `new`. `path` is the path of the registration in the one form of the hub (`/t:sys`). The spec gets this field in Task 6. |
| D2 | the form of `old` and `new` | the content at `path`, with the `!ydb!` tags of the lists and the leaf-lists, as a `change` notice with `tags: true` has them. A missing field is "no content". |
| D3 | a change that the hub takes back | `apply` with a new `id`, and `old` and `new` the other way. No field marks it. |
| D4 | where the list of differences is made | in `Peer`, from the two tagged trees. `IncomingChange.changes` has it. The hub makes none. |
| D5 | the rules of the list without a schema | a tagged list of the system: one entry for each list entry. A tagged leaf-list of the system: one entry for each value. A list or a leaf-list with a `user-` tag: one `modified` entry with the whole value. A mapping with the tag `!ydb!presence` that is in one tree only: one entry with its whole value. A mapping without a tag that is in one tree only: the entries of its members. Other values: one entry. |
| D6 | the path of an entry | `path` of the request, then the names and the keys of the content. The order of the entries is as now. |
| D7 | what a program gets | `old` and `new` as YAML without tags, and `changes`. `txn` and `revert` go away. |
| D8 | `ypeer apply` | the command gets `old:` and `new:` on its input. A missing content has no line. `ypeer` prints `check` or `apply`. `YDB_REVERT` goes away. |
| D10 | a container with presence | the hub puts the tag `!ydb!presence` on its mapping in `old` and `new`. It reads the schema for this. Only `check` and `apply` have this tag. The tree of the hub and the `change` notices do not get it. A program gets YAML without it. |
| D9 | an owner whose two trees are equal | takes no part, as now for an empty change set |

With D10 the list of differences is the list that the hub makes now (owner, 2026-12-23: add the
tag).

## Review focus

1. An owner path that has no content before the change, or none after it: `old` or `new` is
   missing, and `changes` has only `created` or only `deleted` entries.
2. A change that the hub takes back: the owner that applied gets `apply` with exactly the two
   trees of its first `apply`, the other way.
3. A list key with `/`, `]`, a quote or a space: the path of the entry that `Peer` makes from
   the tags is the path that the hub made before.
4. Two trees that are larger than the largest message of an owner: `bad_value` before any
   request goes out.
5. An owner of a path next to the change: it gets no request.

## Task 1: the list of differences from two tagged trees

**Files:**
- Create: `ydb/src/ipc/delta.rs`, `ydb/src/ipc/delta_tests.rs`
- Modify: `ydb/src/ipc/mod.rs`

**Interfaces:**
- Produces: `pub(crate) fn deltas(at: &[String], old: Option<&Value>, new: Option<&Value>) -> Vec<Delta>`
  with `Value` of `ipc::wire`, and `Delta` and `DeltaOp` as in `ipc/hub/delta.rs` now. `at` is
  the path of the two trees in the form of the hub.
- `ipc/hub/delta.rs` stays until Task 2.

- [ ] **Step 1: write the tests.** Copy the cases of `ipc/hub/delta_tests.rs` to
  `ipc/delta_tests.rs`. Make each content with the store of the hub and its schema as now, and
  call the new `deltas` without the schema. The content gets the tag of D10 from a helper that Task 2
  moves into the hub. Each expected list is the list of the old function. Add
  `a_mapping_without_a_tag_in_one_tree_gives_the_entries_of_its_members`,
  `a_user_ordered_list_that_changes_is_one_modified_entry`,
  `a_list_without_a_tag_that_changes_is_one_modified_entry` (the failure case: no keys), and
  `a_key_with_special_characters_gives_the_path_of_the_hub` (keys `a/b`, `x]y`, `it's`, `a b`),
  which compares each path with that of the old function.
- [ ] **Step 2: run** `cargo test -p ydb --lib ipc::delta`. Expected: it does not build, because
  `ipc::delta::deltas` is missing.
- [ ] **Step 3: write `ipc/delta.rs`** with the rules of D5 and D6. Read the keys of a list from
  its tag (`!ydb!list:KEYS`). The order is that of the old function: the `deleted` entries
  first, a lower node before an upper node, then the other entries.
- [ ] **Step 4: run** `cargo test -p ydb --lib ipc::delta`. Expected: all pass.
- [ ] **Step 5: commit** "Make the list of differences from two tagged trees".

## Task 2: the hub sends the two trees

**Files:**
- Modify: `ydb/src/ipc/op.rs`, `ydb/src/ipc/message.rs`, `ydb/src/ipc/hub/txn.rs`,
  `ydb/src/ipc/hub/txn_tests.rs`, `ydb/src/ipc/hub/mod.rs`, `ydb/src/ipc/peer.rs`
- Delete: `ydb/src/ipc/hub/delta.rs`, `ydb/src/ipc/hub/delta_tests.rs` (move `value_at` and its
  test to `ipc/delta.rs`)

**Interfaces:**
- Consumes: `ipc::delta::deltas` and `ipc::delta::value_at`.
- Produces: `Operation::Check` and `Operation::Apply` with
  `{reg: u64, datastore: String, path: Vec<String>, timeout_ms: u64, old: Option<Value>, new: Option<Value>}`.
  `Operation::Revert` does not exist. `IncomingChange` is
  `{request: IncomingCall, old: Option<String>, new: Option<String>, changes: Vec<Delta>}`.

- [ ] **Step 1: write the tests of the message** in `message.rs`: a `check` and an `apply` with
  `path`, `old` and `new` go to bytes and back, one with `old` only and one with `new` only.
  Failure cases: `op: revert` is an unknown operation, a `check` without `path` is refused, and a
  `check` with `changes` and no `old` or `new` is refused.
- [ ] **Step 2: change the tests of the hub** in `txn_tests.rs`. The helper `asked` gives
  `old` and `new` of the request. Each test that read `changes` compares the two trees. Each
  test that expected `revert` expects `apply` with the two trees of the first `apply` the other
  way. Add `an_owner_path_without_content_before_gets_no_old`,
  `an_owner_path_without_content_after_gets_no_new`, and
  `an_owner_whose_content_stays_gets_no_request`. Keep
  `a_change_larger_than_the_largest_message_of_an_owner_is_bad_value` with two large trees.
- [ ] **Step 3: run** `cargo test -p ydb --lib hub::tests::txn`. Expected: it does not build.
- [ ] **Step 4: change `wire.rs`, `op.rs` and `txn.rs`.** The codec accepts and writes the tag
  `!ydb!presence` on a mapping, with a success and a failure test in `wire.rs` (the tag on a
  list is refused). `ipc/hub/txn.rs` puts the tag on the two trees of each owner (D10). A `Taker` keeps `path`, `old` and `new` and no
  `changes`. An owner takes part if its two values are not equal. Remove `Txns::next`,
  `Txn::number` and `Operation::Revert`. The stage that takes a change back sends
  `Operation::Apply` with `old` and `new` the other way. Read the content with its tags. The
  check of the size uses the larger of the two requests.
- [ ] **Step 5: change `Peer`.** `Incoming::Check` and `Incoming::Apply` give `old` and `new` as
  YAML without tags, and `changes` from `ipc::delta::deltas` with `path` of the request. Remove
  `Peer::applied`, `reverted`, and the members `txn` and `revert`. Change `ydb/tests/ipc_apply.rs`
  in the same way as the tests of the hub, with
  `an_owner_gets_the_old_and_the_new_content_and_the_list_of_differences` and
  `a_change_that_the_hub_takes_back_comes_as_an_apply_the_other_way`.
- [ ] **Step 6: make `ypeer` and `ydbx` build** with the least change: `ypeer` and `ydbx` read
  the new members, and their old output stays where it can. Task 3 and Task 4 give them their
  form.
- [ ] **Step 7: run** `make test-rust`. Expected: exit 0. Tests of `ypeer apply` and of `ydbx`
  that name `txn` or `revert` change in Task 3 and Task 4. If one fails here, move its change
  into this commit.
- [ ] **Step 8: commit** "Send the old and the new content to an owner", with the line of
  `CHANGELOG.md` (Changed).

## Task 3: `ypeer apply`

**Files:**
- Modify: `ydb/src/bin/ypeer.rs`, `ydb/tests/ipc_cli.rs`

- [ ] **Step 1: change the tests** `ypeer_apply_*` in `ipc_cli.rs`. The input of the command is
  `old:` and `new:` (D8). Rename
  `ypeer_apply_runs_its_command_with_ydb_revert_for_a_revert` to
  `ypeer_apply_runs_its_command_again_with_the_content_the_other_way`. Add
  `ypeer_apply_gives_no_old_for_content_that_is_new`. The output lines are `check` and `apply`.
- [ ] **Step 2: run** `cargo test -p ydb --test ipc_cli ypeer_apply`. Expected: the changed tests
  fail on the input of the command.
- [ ] **Step 3: change `ypeer.rs`**: write the two trees, each below its name. Remove
  `YDB_REVERT` and the number in the output. Correct the usage text.
- [ ] **Step 4: run** the same command, then `make test-rust`. Expected: all pass.
- [ ] **Step 5: commit** "Give the command of ypeer apply the old and the new content", with the
  line of `CHANGELOG.md`.

## Task 4: `libydbx`, C and C++

**Files:**
- Modify: `ydbx/include/ydbx.h`, `ydbx/include/ydbx.hpp`, `ydbx/src/abi.rs`, `ydbx/src/owned.rs`,
  `ydbx/src/lib.rs`, `ydbx/src/serve.rs`, `ydbx/tests/c/apply.c`, `ydbx/tests/c_api.rs`,
  `ydbx/cpp/tests/apply.cpp`, `ydbx/python/ydbx/_abi.py`, `ydbx/node/src/abi.ts`,
  `ydbx/go/ydbx.go`

**Interfaces:**
- Produces: `YDBX_ABI_VERSION 11`. `ydbx_event` has `const char *old_yaml` and
  `const char *new_yaml` (`NULL` for no content) in the place of `txn` and `revert`. `deltas`
  and `delta_count` stay. C++ `Event` has `std::optional<std::string> old_yaml()` and
  `new_yaml()`, and no `txn()` and `revert()`.

- [ ] **Step 1: change `apply.c` and `apply.cpp`**: an apply reads `old_yaml`, `new_yaml` and
  the deltas. A change that the hub takes back is a second `YDBX_EVENT_APPLY` with the two texts
  the other way. A created path has `old_yaml == NULL`.
- [ ] **Step 2: run** `cargo test -p ydbx --test c_api` and `ydbx/cpp/run_tests.sh`. Expected:
  they do not compile.
- [ ] **Step 3: change the header, the Rust code and the layouts** of Python, Node and Go. The
  packages only read the new layout here. Their own members change in Task 5.
- [ ] **Step 4: run** `make test-rust` and `make test-bindings`. Expected: exit 0.
- [ ] **Step 5: commit** "Give the old and the new content in libydbx, C and C++", with the line
  of `CHANGELOG.md`.

## Task 5: Python, Go and Node

**Files:**
- Modify: `ydbx/python/ydbx/__init__.py`, `ydbx/python/tests/test_apply.py`, `ydbx/go/ydbx.go`,
  `ydbx/go/apply_test.go`, `ydbx/node/src/{types,worker,index}.ts`,
  `ydbx/node/test/apply.test.ts`

**Interfaces:**
- Produces: Python `Event.old` and `Event.new` (`str` or `None`). Go `Event.Old`, `Event.New`,
  `Event.HasOld`, `Event.HasNew`. Node `old?: string` and `new?: string`. In each package
  `txn` and `revert` go away, and `changes` stays.

- [ ] **Step 1: change the tests** of each package as in Task 4, with one test for a missing
  `old`.
- [ ] **Step 2: run** `make test-bindings`. Expected: the three suites fail on the new members.
- [ ] **Step 3: change the packages.**
- [ ] **Step 4: run** `make test-bindings`. Expected: exit 0.
- [ ] **Step 5: commit** "Give the old and the new content in Python, Go and Node", with the
  line of `CHANGELOG.md`.

## Task 6: the documents

**Files:**
- Modify: `docs/ipc-design.md`, `docs/transaction-design.md`, `docs/register-design.md`,
  `docs/ffi-design.md`, `docs/callback-design.md`, `docs/errors.md`, `docs/README.md`,
  `README.md`
- Delete: `docs/owner-content-plan.md`
- In ydb-stack: `docs/change-delivery-design.md`, `docs/README.md`

- [ ] **Step 1:** `ipc-design.md`: the table of the operations, "A change that the owners
  apply" with the fields of D1 and the rules of D5, and no `revert` and no `txn`.
- [ ] **Step 2:** `transaction-design.md`: the status says "built". Add `path` to the message.
  "Remaining work" loses what is built.
- [ ] **Step 3:** the other documents and the two `README.md`: each place that names `txn`,
  `revert` or the change set in a message.
- [ ] **Step 4: run** `make check-docs`. Expected: all pass.
- [ ] **Step 5: commit** "Describe check and apply with the old and the new content, and remove
  the plan". Then commit the documents of ydb-stack with the new pointer of ydb-rs.

## Remaining work

- This plan is not started.
- After the plan: ydb-netconf moves its `ydb` revision. It does not use `check` or `apply`, so
  its code does not change.
- Not in this plan: a smaller form of the two trees, `check` and `apply` in parts, a mark for a
  change that the hub takes back, and the first `apply` of an owner that starts
  ([transaction-design.md](transaction-design.md), "Remaining work").
