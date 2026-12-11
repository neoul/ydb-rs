# Layers and crates of ydb-rs

Status: analysis and plan (2026-12-12). No code moves yet, except one rename (section 4).

The workspace has one crate: `ydb` (library and commands). The crate `ydb-ffi` (C ABI) and the
C, C++, Python and TypeScript bindings were removed on 2026-12-12 (owner decision). We build
them again when we need them. This
document shows the layers inside the `ydb` crate, and the steps to split it into more crates.
The counts come from `use crate::` lines in the source. We did not read all the code.

## 1. The layers today

| Layer | Files | Lines | It uses |
|---|---|---|---|
| Data model | `node.rs`, `path.rs`, `error.rs`, `yaml.rs`, `de.rs`, `emit.rs`, `tree.rs`, `change.rs` | about 4000 | `yang.rs` |
| YANG tags | `yang.rs` | 691 | `node`, `path`, `error` |
| Datablock `Ydb` | `db.rs`, `mount.rs`, `query.rs` | about 2150 | data model, `schema`, old `ipc` |
| Schema | `schema/*`, `xpath/*` | about 8700 | data model, `yang` |
| Yangdb | `yangdb.rs` | 659 | `Ydb`, `schema` |
| Old IPC | `ipc/mod.rs`, `addr.rs`, `proto.rs` | about 900 | data model |
| Hub, peer, transport | the other files in `ipc/` | about 7000 | data model. Only `hub/store.rs` uses `Ydb`. |

## 2. What we found

1. `yang.rs` is not a schema module. It holds the `!yang!` tags that a node carries (list
   keys, leaf types). `node.rs`, `path.rs`, `tree.rs`, `de.rs`, `yaml.rs` and `emit.rs` use it
   on purpose. So the YANG tags are part of the data model. We must not move `yang.rs` under
   `schema/`. An earlier proposal to do so was wrong.
2. `schema/` does not use `Ydb`. The word `Ydb` appears there only in documentation comments.
   `SchemaSet` works on a `Node` tree alone. So the schema can become its own crate that
   depends only on the data model.
3. There is a cycle between `db.rs` and the old `ipc/mod.rs`. `Ydb` calls the old `Ipc`
   (`connect`, `serve`, `sync`, `whisper`), and the old `Ipc` carries `Ydb` data. This cycle
   blocks a split of `Ydb` and IPC.
4. The new hub uses `Ydb` in one place only: `ipc/hub/store.rs`. The hub with a schema will
   use `SchemaSet` and `Yangdb` there. So the hub depends on the schema through one file.
5. `db.rs` has 1572 lines. It holds the `Ydb` type, the schema link (96 lines) and the old
   IPC calls.
6. `Yangdb` (before: `Datastores`) is the yangdb of the design documents. It holds one `Ydb`
   for each of `running`, `candidate` and `startup`. The names did not match. Section 4 fixes
   this.
7. The hub setting `datastore` is a different thing from `Yangdb`. A hub datastore is a named
   store. `Yangdb` is one implementation of the `transactional` write mode (architecture.md,
   section 5).

## 3. Target crates

The arrows show "depends on".

| Crate | Content | Depends on |
|---|---|---|
| `ydb-core` | `Node`, `Path`, `Error`, YAML in and out, the `yang` tags, `tree`, `Change` | none |
| `ydb-schema` | `SchemaSet`, the YANG parser, `xpath`, validation | `ydb-core` |
| `ydb-ipc` | wire YAML, session, transport, hub, peer | `ydb-core`. `ydb-schema` when a hub datastore has a schema. |
| `ydb` | `Ydb`, `Yangdb`, the old `Ipc`, the `ydb` command. It re-exports the crates above, so the public paths stay the same. | all |
| `yhub`, `ypeer` | the hub and the peer commands | `ydb-ipc` |
| `netconfd`, `gnmid` | protocol daemons (design only) | `ydb-ipc`, `ydb-schema` |

## 4. Steps

Each step is one small commit. Each step keeps all tests green. Step 2 is on the branch `hub-store-trait`, built on `ipc-session` (PR #14). Steps 3 to 6
need their own pull requests.

1. Done: rename `Datastores` to `Yangdb` and `store.rs` to `yangdb.rs`.
2. Done: make the hub store a trait (`Backend`, with `ClaimedStore`). `ipc/hub/store.rs` holds one `Store` for each hub datastore.
   A `Store` has a `Ydb` tree and the set of stale paths. It has the operations `put`,
   `delete`, `get` and `mark_stale`. The hub calls it after the claim check. It is the only
   place in the hub that names `Ydb`. A trait lets two implementations use the same place:
   the schemaless `claimed` store (built) and a `Yangdb` store for `transactional`
   datastores (not built).
3. Done (decision A of the owner): delete the old IPC. `Ydb` has no network functions now.
   The text below is the plan before this decision. The old `Ipc` (`ipc/mod.rs`,
   `addr.rs`, `proto.rs`, about 880 lines) implements `Ydb::connect`, `serve`, `sync` and
   `whisper`. Only the `ydb` command and the tests of `ydb` use them now. The order is:
   Decisions of the owner (2026-12-12): a hub is always necessary. `sync` is deleted.
   `whisper_write` and `whisper_delete` are replaced by a request and a response. Step 3 is
   one pull request.
   1. Implement `Ydb::connect` and `Ydb::serve` on `Peer`. A hub is then always necessary.
      The old design had direct links between peers.
   2. Change the tests to the new behavior.
   3. Delete the old `Ipc`, `Msg` and `WhisperOp`. The cycle between `db.rs` and `ipc`
      disappears.
4. Make `ydb-core` a crate. Replace `pub(crate)` items that other layers use by `pub` items.
5. Make `ydb-schema` a crate.
6. Make `ydb-ipc` a crate, and `yhub` and `ypeer` its binaries.

## Remaining work

- O1: step 4 to step 6 are not done. Step 2 has no `transactional` backend yet.
- O7: `Ydb` cannot connect to a hub now. A later API can put a `Ydb` on a `Peer`: for example
  `sub` mirrors `**` into the tree and `pub=/path` claims a path and writes the local data
  there. The paths that a publisher claims and a file descriptor for an event loop are open.
- O8: leftovers of the old IPC in the data model: `Ydb::id`, `Ydb::set_id`, the origin of a
  node (`Node::origin`) and the origin of a `Change`. Nothing uses them to route data now.
  We must decide if they stay.
- O2: we did not count the `pub(crate)` items that cross the planned crate borders. The count
  decides the size of step 4.
- O4: we did not decide the crate names, and we did not decide if the crates share one
  version number. The workspace has one version today.
- O5: `SchemaSet` sharing: can several `Yangdb` stores or hub datastores share one `Arc<SchemaSet>`?
  `Yangdb::new` takes a `build` function and makes one `SchemaSet` for each store. `Ydb::attach`
  already takes an `Arc<SchemaSet>`.
- O6: the benefit of the split is not measured (compile time, dependency size).
