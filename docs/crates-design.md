# Layers and crates of ydb-rs

Status: analysis and plan (2026-12-12). No code moves yet, except one rename (section 4).

The workspace has two crates today: `ydb` (library and commands) and `ydb-ffi` (C ABI). This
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
| `ydb-ffi` | C ABI | `ydb` |
| `netconfd`, `gnmid` | protocol daemons (design only) | `ydb-ipc`, `ydb-schema` |

## 4. Steps

Each step is one small commit. Each step keeps all tests green. Steps 3 to 6 need their own
pull request after PR #14 is merged.

1. Done: rename `Datastores` to `Yangdb` and `store.rs` to `yangdb.rs`.
2. Make the hub store hold a trait, not `Ydb`: `ipc/hub/store.rs` is the only file that
   names `Ydb`. This lets `ydb-ipc` move without `Ydb`.
3. Break the cycle of finding 3: move the old `Ipc` (`ipc/mod.rs`, `addr.rs`, `proto.rs`) out
   of the `ydb` core, or migrate `Ydb::connect` to the new protocol (the plan in
   ipc-design.md). The migration removes the old code.
4. Make `ydb-core` a crate. Replace `pub(crate)` items that other layers use by `pub` items.
5. Make `ydb-schema` a crate.
6. Make `ydb-ipc` a crate, and `yhub` and `ypeer` its binaries.

## Remaining work

- O1: step 2 to step 6 are not done.
- O2: we did not count the `pub(crate)` items that cross the planned crate borders. The count
  decides the size of step 4.
- O3: we did not check if the `ydb-ffi` crate and the language bindings use any item that
  moves.
- O4: we did not decide the crate names, and we did not decide if the crates share one
  version number. The workspace has one version today.
- O5: `SchemaSet` sharing: can several `Yangdb` stores or hub datastores share one `Arc<SchemaSet>`?
  `Yangdb::new` takes a `build` function and makes one `SchemaSet` for each store. `Ydb::attach`
  already takes an `Arc<SchemaSet>`.
- O6: the benefit of the split is not measured (compile time, dependency size).
