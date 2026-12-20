# The edit tree: implementation plan

> For agentic workers: use superpowers:executing-plans (Native, owner 2026-12-20). The steps
> use checkboxes (`- [ ]`). Remove this file in the last task.

Goal: build [edit-tree-design.md](edit-tree-design.md): the hub entry `none`, the decoder
`SchemaSet::edit_tree_from_xml`, and `SchemaSet::edits_of`.

Architecture: the hub gets a sixth entry kind. The XML decoder gets an edit mode, in which it
knows the annotation `ietf-netconf:operation`. A new file walks the decoded tree with the schema
and gives the list of `Edit`.

Spec: [edit-tree-design.md](edit-tree-design.md). The spec is the authority. If this plan and
the spec do not agree, the spec wins.

## Global constraints

- TDD (AGENTS.md): write the test, run it, see it fail for the missing behavior, then write the
  code. At the end of each task run `cargo fmt --all`, `cargo clippy --workspace
  --all-targets` and `make test-rust`. Task 1 changes `Peer`, so it also runs
  `make test-bindings`.
- Each rule gets a success case and a failure case.
- English text: ASD-STE100 Plain (skill `simple-english`).
- `CHANGELOG.md` "Unreleased": one line for each change that a user can notice, with the RFC
  section.
- "Remaining work" of edit-tree-design.md changes in the same commit as the state.
- `make check-docs` passes before each commit that changes a document.
- Commit messages end with the two attribution lines of AGENTS.md.

## Review focus

1. A leaf with `operation` and with another annotation: only `ietf-netconf:operation` leaves
   the payload. The other annotation stays, and an empty `@name` is removed. Test in task 3.
2. A point inside a list entry inside another list: the path has both key predicates. Test in
   task 3.
3. A `delete` point on a leaf-list value: the path is `.../ll[.=v]`. Test in task 3.
4. The `operation` attribute through `SchemaSet::from_xml` and `Ydb::decode_xml`: still
   refused, so it never reaches stored data. Test in task 2.
5. `edit` of a hub `none` with a payload: refused as for `delete` with a payload. Test in task 1.

## Files

- Modify `ydb/src/ipc/op.rs`, `ydb/src/ipc/hub/store.rs`, `ydb/src/ipc/peer.rs` (task 1).
- Modify `ydb/src/schema/xml.rs` (task 2).
- Create `ydb/src/schema/edit_tree.rs`, modify `ydb/src/schema/mod.rs` (tasks 3 and 4).
- Create `ydb/tests/edit_tree.rs` (tasks 2 to 4).
- Modify `docs/ipc-design.md`, `docs/edit-tree-design.md`, `CHANGELOG.md`, `docs/README.md`.

---

### Task 1: the hub entry `none`

Interfaces:
- Produces: `EditKind::None` (`as_str` is `"none"`, `has_payload` is false). `Peer::edit`
  sends `EditOp::None`. The store gives `EditError::Missing` (code `missing`) if the node does
  not exist, and else changes nothing and tells nothing.

- [ ] Step 1: in `ydb/tests/ipc_hub.rs`, change the end of
  `a_peer_makes_several_changes_at_once_or_none`. Keep the `insert` refusal. Replace the `none`
  refusal with:
  - `p.edit("main", &[Edit::none("/a")], false)` is `Ok`, and `get("/a")` is the same as before.
  - `p.edit("main", &[Edit::merge("/a/z", "3"), Edit::none("/a/nothing")], false)` gives code
    `missing`, and `/a/z` does not exist after it.
- [ ] Step 2: in `ydb/src/ipc/hub/tests.rs`, add
  `a_none_entry_changes_nothing_and_needs_the_node`: a `none` entry on `/a/x` gives `ack_ok` and
  no change to the watcher (`s.none(ui)`). A `none` entry on `/a/none` gives `Code::Missing`. A
  `none` entry with a payload is refused like `delete` with a payload (see
  `an_edit_needs_entries_with_the_right_fields_and_one_owner_for_all_paths`).
- [ ] Step 3: run `cargo test -p ydb --test ipc_hub a_peer_makes` and
  `cargo test -p ydb --lib a_none_entry`. Expected: the first fails with `InvalidValue("the hub
  has no `none` edit")`. The second does not compile (no `EditKind::None`).
- [ ] Step 4: add `EditKind::None` to `op.rs` (`ALL`, `as_str`, and the message of
  `change_from`: "merge, replace, create, delete, remove or none"). In `store.rs` `apply`, add
  `EditKind::None if !there => Missing` and `EditKind::None => continue` before the undo note.
  Fix each `match` that the compiler names. In `peer.rs` `changes`, map `EditOp::None` to
  `EditKind::None`.
- [ ] Step 5: run the two tests, then the checks of the global constraints. Expected: all pass.
- [ ] Step 6: add the row `none` to the table of entries in `docs/ipc-design.md`: no payload,
  "change nothing. The node must exist", error `missing`. Add a CHANGELOG "Added" line: the hub
  `edit` entry `none` (RFC 6241 §7.2). Run `make check-docs`. Commit "Add the hub edit entry
  none".

### Task 2: the decoder of the edit tree

Interfaces:
- Produces: `pub fn edit_tree_from_xml(&self, xml: &str) -> Result<Node>` on `SchemaSet`. It
  reads top-level elements as `from_xml` at `/` does. An element with `operation` carries
  `ietf-netconf:operation: <value>` in its metadata: `@` of a container or list entry, `@name`
  beside a leaf, one item of the `@name` sequence for a leaf-list value.
- Errors: `Error::BadAttribute` for a bad value of `operation`. `Error::UnknownAttribute` for
  another attribute in `urn:ietf:params:xml:ns:netconf:base:1.0`, and for `insert`, `key` and
  `value` in `urn:ietf:params:xml:ns:yang:1` with the message "`insert` is not supported".

- [ ] Step 1: create `ydb/tests/edit_tree.rs` with a schema like the example of the spec
  (`interfaces/interface` with key `name`, leaves `enabled`, `description`, `mtu`, a leaf-list
  `alias`, and a nested list `address` with key `ip`) and the module `ann` of
  `tests/annotations.rs` for another annotation. Tests:
  - `operation_on_a_container_an_entry_a_leaf_and_a_leaf_list_value`: each place has
    `ietf-netconf:operation` in the metadata described above.
  - `a_bad_operation_value_is_a_bad_attribute`: `nc:operation="move"` gives `BadAttribute`.
  - `another_netconf_attribute_is_an_unknown_attribute`: `nc:foo="x"` gives
    `UnknownAttribute`.
  - `insert_is_not_supported`: `yang:insert="first"` gives `UnknownAttribute` and the message
    has "`insert` is not supported".
  - `from_xml_and_decode_xml_still_refuse_operation`: both give an error for
    `nc:operation="merge"`.
- [ ] Step 2: run `cargo test -p ydb --test edit_tree`. Expected: it does not compile
  (`edit_tree_from_xml` missing). The last test compiles alone if you comment the others, and
  passes. It is a guard, not new behavior.
- [ ] Step 3: in `xml.rs`, give the decoder an edit mode. Carry a flag from
  `edit_tree_from_xml` to `xd_meta` (for example a small context struct in place of the
  `mounts` argument). In edit mode, `xd_meta` handles the two namespaces above before the
  lookup of loaded modules. Change the header comment of `xml.rs`: `operation` is read only by
  `edit_tree_from_xml`.
- [ ] Step 4: run the tests, then the checks of the global constraints. Expected: all pass.
- [ ] Step 5: commit "Read the NETCONF operation attribute into the edit tree".

### Task 3: `edits_of` with `merge` and `replace`

Interfaces:
- Consumes: the tree of task 2.
- Produces: `pub fn edits_of(&self, tree: &Node, default: EditOp) -> Result<Vec<Edit>>` on
  `SchemaSet`, in `ydb/src/schema/edit_tree.rs`. `default` other than `Merge`, `Replace` and
  `None` gives `InvalidValue`.

- [ ] Step 1: add the tests to `ydb/tests/edit_tree.rs`. Each compares the whole `Vec<Edit>`.
  - `the_example_of_the_design`: the XML and the three edits of the table in the spec. The
    payload of edit 1 parses to `interfaces: {interface: [{name: eth0, enabled: false}]}`.
    Compare parsed YAML, not text.
  - `default_replace_gives_one_replace_at_the_root`, with and without points.
  - `an_empty_rest_with_merge_gives_no_root_edit`: only a `replace` point below `interfaces`.
  - `a_point_in_a_nested_list_has_both_keys`: path
    `/interfaces/interface[name=eth0]/address[ip=10.0.0.1]`.
  - `a_point_on_a_leaf_list_value`: `delete` on `alias` value `a` gives
    `/interfaces/interface[name=eth0]/alias[.=a]`.
  - `other_annotations_stay_in_the_payload`: a `merge` point on `description` with
    `ann:last-modified` keeps `@description: {ann:last-modified: ...}` and no
    `ietf-netconf:operation`. A leaf with only `operation` has no `@description`.
  - `an_identityref_key_has_the_module_name`: a key of type identityref written with a prefix
    gives the path with the module name.
  - `the_edits_apply_to_a_yangdb`: apply the edits of the example with `Yangdb::apply` (see
    `tests/yangdb_apply.rs`) and read the result.
  - `a_bad_default_is_an_invalid_value`: `EditOp::Delete` gives `InvalidValue`.
- [ ] Step 2: run `cargo test -p ydb --test edit_tree`. Expected: it does not compile
  (`edits_of` missing).
- [ ] Step 3: write `edit_tree.rs`. Walk the tree with the schema, depth first in document
  order. Keep the path with `Seg::Key` for a node, `Seg::Keys` with the key leaves for a list
  entry, and `Seg::Keys(vec![(".", v)])` for a leaf-list value. Take each point out of its
  parent, remove its operation annotation, and give its `Edit` with `Node::to_yaml` of the rest
  of its subtree. Remove maps and sequences that become empty. The root edit comes first.
- [ ] Step 4: run the tests, then the checks of the global constraints. Expected: all pass.
- [ ] Step 5: commit "Make the list of edits from an edit tree".

### Task 4: the rules of `none` and of the refused points

Interfaces:
- Consumes: `edits_of` of task 3.

- [ ] Step 1: add the tests:
  - `default_none_gives_a_none_edit_for_each_deepest_node`: the example with `None` gives
    `None` at `/interfaces/interface[name=eth0]/enabled`, then `Delete` and `Replace` as in
    the example. The keys do not count as children: an entry with only its key and a `delete`
    point gives `None` at the entry.
  - `a_point_below_delete_is_an_invalid_value` and the same for `remove`.
  - `a_point_on_a_key_leaf_is_an_invalid_value`.
  - `a_none_edit_of_a_missing_node_fails_in_the_hub`: `edits_of` with `None` for a node that
    is not in the datastore, then `Peer::edit` on a hub, gives code `missing`. If a hub
    datastore with a schema needs too much setup, use `Yangdb::apply`, which gives
    `DataMissing`.
- [ ] Step 2: run them. Expected: the `None` test fails (task 3 gives `InvalidValue` for it),
  and the two refusal tests fail (no error yet).
- [ ] Step 3: add the rules 3, 4 and 5 (`None`) of the spec to `edit_tree.rs`.
- [ ] Step 4: run the tests, then the checks of the global constraints. Expected: all pass.
- [ ] Step 5: in edit-tree-design.md, set the status to "built" and keep O1 to O3. Add a
  CHANGELOG "Added" line: `SchemaSet::edit_tree_from_xml` and `SchemaSet::edits_of` (RFC 6241
  §7.2, RFC 7952 §1). Run `make check-docs`. Commit "Add the rules of none and of the refused
  points".

### Task 5: the end

- [ ] Step 1: final review of the branch (executing-plans, "Final Review").
- [ ] Step 2: remove this file and its row in `docs/README.md`. Run `make check-docs`. Commit
  "Remove the plan of the edit tree". Push.
