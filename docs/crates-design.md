# Layers and crates of ydb-rs

Status: the workspace has one product crate, `ydb` (library and commands), and the crate
`checks` for the repository. The split into more crates is not done.

The C ABI (`ydb-ffi`) and the C, C++, Python and TypeScript bindings were removed on 2026-12-12
(owner decision). We build them again when we need them. The layers below come from the
`use crate::` lines in the source. We did not read all the code.

## 1. The layers today

| Layer | Files | It uses |
|---|---|---|
| Data model | `node.rs`, `path.rs`, `error.rs`, `yaml.rs`, `de.rs`, `emit.rs`, `tree.rs`, `change.rs`, `names.rs` | `yang.rs`, and `error.rs` uses `schema::Issue` |
| YANG tags | `yang.rs` | `node`, `path`, `error` |
| Datablock `Ydb` | `db.rs`, `mount.rs`, `query.rs` | data model, `schema` |
| Schema | `schema/*`, `xpath/*`, `rpc_error.rs` | data model, `yang` |
| Yangdb | `yangdb.rs` | `Ydb`, `schema` |
| IPC | `ipc/*` | data model. `ipc/hub/store.rs` also uses `Ydb`, `SchemaSet` and `yangdb::settle`. |

## 2. What we found

1. `yang.rs` is not a schema module. It holds the `!yang!` tags that a node carries (list
   keys, leaf types). The data model uses it on purpose. So the YANG tags are part of the data
   model. We must not move `yang.rs` under `schema/`.
2. `schema/` does not use `Ydb`. `SchemaSet` works on a `Node` tree alone.
3. Two things block a split. `error.rs` holds `schema::Issue`, so the data model and the
   schema use each other. The hub calls the private function `yangdb::settle`.
4. The hub uses `Ydb` in one place only: `ipc/hub/store.rs`. It has the trait `Backend` and
   the type `TreeStore`, which serves both write permissions.
5. `Yangdb` holds one `Ydb` for each of `running`, `candidate` and `startup`. A hub datastore
   is a different thing: a named store of the hub. The hub does not use `Yangdb`.

## 3. Target crates

| Crate | Content | Depends on |
|---|---|---|
| `ydb-core` | `Node`, `Path`, `Error`, YAML in and out, the `yang` tags, `tree`, `Change` | none |
| `ydb-schema` | `SchemaSet`, the YANG parser, `xpath`, validation | `ydb-core` |
| `ydb-ipc` | wire YAML, session, transport, hub, peer | `ydb-core`, `ydb-schema` |
| `ydb` | `Ydb`, `Yangdb`, the `ydb` command. It re-exports the crates above, so the public paths stay the same. | all |
| `yhub`, `ypeer` | the hub and the peer commands | `ydb-ipc` |
| `netconfd`, `gnmid` | protocol daemons (design only) | `ydb-ipc`, `ydb-schema` |

## 4. Steps

Each step is one small commit and keeps all tests green.

1. Done: rename `Datastores` to `Yangdb`.
2. Done: the hub store is the trait `Backend`.
3. Done: delete the old IPC. `Ydb` has no network functions now (owner decision, 2026-12-12).
4. Make `ydb-core` a crate. Replace `pub(crate)` items that other layers use by `pub` items.
5. Make `ydb-schema` a crate.
6. Make `ydb-ipc` a crate, and `yhub` and `ypeer` its binaries.

## Remaining work

- O1: steps 4 to 6 are not done.
- O2: we did not count the `pub(crate)` items that cross the planned crate borders. The count
  decides the size of step 4.
- O4: we did not decide the crate names, and we did not decide if the crates share one
  version number. The workspace has one version today.
- O5: the hub shares one `Arc<SchemaSet>` between datastores. `Yangdb::new` takes a `build`
  function and makes one `SchemaSet` for each store.
- O6: the benefit of the split is not measured (compile time, dependency size).
- O7: `Ydb` cannot connect to a hub now. A later API can put a `Ydb` on a `Peer`: for example
  `sub` mirrors `**` into the tree and `pub=/path` claims a path and writes the local data
  there. The paths that a publisher claims and a file descriptor for an event loop are open.
