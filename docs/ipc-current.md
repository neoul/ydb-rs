# IPC as built (publish/subscribe between ydb instances)

This describes the IPC that exists today. The planned replacement is in
[ipc-design.md](ipc-design.md); this file stays until that is built.

Status: describes the code as of 2026-12-10 (`ydb/src/ipc/`, the IPC part of `ydb/src/db.rs`,
`ydb/tests/ipc.rs`). Written after reading that code, not from a plan.

## Layers

```
Ydb (db.rs)                 meaning: what to send, how to apply a message
 |  connect / serve / flush / sync / whisper_* / peers / fd
 v
Ipc (ipc/mod.rs)            connection lifetime, one mio::Poll, events for Ydb
 |  +- Bound     (publisher)  a transport Listener
 |  +- Conn      (per link)   outbound?, ConnectOptions, PeerInfo, a transport Channel
 |
ipc/transport.rs            Channel / Listener / Transport traits; StreamChannel adds the
 |                          6-byte header (u32 big-endian length, u16 flags), keeps the send queue and the read buffer;
 |                          Unix file, abstract Unix socket and TCP implementations
proto.rs                    one JSON document per message (no framing)
```

`Ipc` only moves messages. `Ydb::on_message` decides what they mean. Nothing here is
`async`: the caller drives it with `Ydb::serve(timeout)`, or watches `Ydb::fd()` (the epoll
fd) in its own event loop.

## Addresses and roles (`ipc/addr.rs`)

| Address | Meaning |
|---|---|
| `unix://path` (aliases `us://`, `uds://`) | Unix socket file |
| `unix-abstract://name` (alias `uss://`) | Linux abstract Unix socket (no file) |
| `tcp://host:port` | port defaults to 3677; empty host = `0.0.0.0` for a publisher, localhost for a subscriber |

Flags (`ConnectOptions`, parsed from libydb-style strings such as `"sub:w"`): `pub` listens;
`sub` connects; for a subscriber `w` sends local changes to the publisher, `u` receives no
data, `s` runs `sync` before every read. One instance may be publisher on one address and
subscriber on another, so chains are possible (a patch from a publisher's subscriber is
relayed to its own subscribers). A Unix socket path that has a live publisher is refused
(`AlreadyConnected`); a stale file is removed and bound again.

## Messages (`ipc/proto.rs`, JSON with a `type` field)

| Message | Direction | Use |
|---|---|---|
| `Hello {name, publisher, writable, subscribe}` | both, first on a link | peer info (`PeerInfo`). A publisher that gets a `Hello` with `subscribe` answers with a full snapshot as a `Patch`. |
| `Patch {origin, changes}` | both | node-level changes made by `origin` |
| `SyncRequest {id, paths}` | subscriber to publisher | run the read hooks of `paths`, send their content |
| `SyncResponse {id, changes}` | publisher to subscriber | the content asked for |
| `Whisper {target, from, op, path, yaml}` | routed | ask the instance that owns the data (its `origin`) to write or delete |

A change on the wire (`WireChange`) carries the operation (`c`, `r`, `d`), the path, the node
kind, value, tag and (in snapshots) the origin; a container travels as an empty shell and
its children come as separate changes.

## Flow

- **Local edit:** every modification builds one `Change` list (`Ydb::local`). That list runs the
  write/batch hooks (`dispatch`) and is sent (`publish`) to subscribers that asked for data and
  to the publisher a writable subscriber is connected to.
- **Remote change:** `apply_wire` annotates each change with the current schema
  (`prepared`: root schema and attached mounts), merges it, and skips with a warning what the
  schema rejects. A `Patch` from a read-only subscriber is ignored. After applying, hooks run
  and `relay` passes the patch to the other subscribers.
- **Origin (who last wrote a node), not ownership:** every node has an optional `origin`, the
  id (`name.pid`) of the instance that wrote it (`Node.origin`, ignored when nodes are
  compared). It is stamped on a whole subtree when the subtree is created (`Editor::create`),
  on a leaf whose value changes, and on a scalar turned into a container; it is not changed
  on a container when one of its children changes, nor when a value is written unchanged.
  Data read from YAML before any write has none. On the wire an incremental `Patch` carries
  one `origin` for all its changes; snapshots (the `Hello` answer, `SyncResponse`) carry each
  node's own; `relay` keeps the original, so it survives hops. `Ydb::owner_of` walks the
  existing nodes of a path and takes the deepest one that has an origin; `Whisper` is sent to
  that instance, directly if connected to it, otherwise to the publisher (`route`), and is
  applied locally when the origin is this instance or there is none. There is no permission
  check: the "owner" is only the last writer of that node.
- **Waiting calls:** `flush` serves until the write buffers are empty; `sync` serves until the
  answers arrive; both use the timeout of `set_timeout` and fail with `Timeout`.

## Exposed as

Rust: `connect`, `connect_with`, `disconnect`, `serve`, `flush`, `sync`, `whisper_write`,
`whisper_delete`, `peers`, `fd`, `is_connected`. C (`include/ydb.h`): `ydb_connect`,
`ydb_disconnect`, `ydb_serve`, `ydb_fd`, `ydb_flush`, `ydb_sync`, `ydb_whisper_write`,
`ydb_whisper_delete`; the C++, Python and TypeScript bindings wrap them.

## Tests

`ydb/tests/ipc.rs` runs one scenario over an abstract socket, a Unix socket file and TCP:
both subscribers receive the publisher's data with the right origin; a writable subscriber's
change reaches the publisher and the other subscriber; a read-only subscriber's change stays
local; `sync` runs the publisher's read hook; `whisper_write` reaches the data's owner;
deletes propagate; a `sync-before-read` subscriber sees fresh hook data on each read;
`disconnect`. A second test checks that a writable subscriber's own data is sent when it
connects and that the same address cannot be opened twice. The bindings test publish and
subscribe in one process. The framing is unit-tested in `transport.rs` and message encoding in `proto.rs`.

## Remaining work

Updated 2026-12-10. Everything below is a gap in the current code or an open question; none
of it is scheduled.

- **Reconnect:** a subscriber does not reconnect, and data from a publisher that went away
  stays (README "제한 사항"). `sync` fails with `NotConnected` when the publisher closes.
- **`sync` reach:** only the directly connected publisher's read hooks run; they are not
  forwarded to other subscribers' hooks (README).
- **Protocol:** no version in `Hello`; the `serde` enum has no unknown-message handling, so a
  new message type makes an older peer drop the connection (`decode` fails, the link closes);
  not compatible with the C libydb wire format. Frames are one JSON document each, up to
  64 MiB, and are held whole in memory. Since the transport layer (docs/ipc-design.md,
  "Transport trait") the send queue of a channel is limited (128 MiB, an interim value) and a
  peer that exceeds it is disconnected; a message is encoded once for all receivers of a
  `Patch`; an address may end in `#options` but no option exists, so any is an error.
- **Alias expansion (normal loader behavior; a problem only for untrusted input):** the YAML
  text of a `Whisper` (and any `Node::from_yaml` input) is parsed by a loader that copies the
  node at every alias, as loaders for owned trees usually do, so a small message can expand to
  a very large tree (244 bytes became 203,886 nodes in 157 ms; measured 2026-12-10 in a scratch test).
  A peer can send such a `Whisper` today, and the TCP transport has no authentication. The new
  design rejects aliases on the wire because the wire is untrusted input and needs no aliases.
- **Security:** TCP has no authentication, authorization or encryption, and an empty host
  listens on `0.0.0.0`. `writable` is trusted as the subscriber declares it in `Hello`.
- **YANG features are not shared:** schemas attached with `Ydb::attach` (`mount.rs`) are not
  sent to peers, and remote changes are checked only against what the receiver has set;
  `Datastores` (stores, locks, transactions, `store.rs`) and the operation validation
  (`validate_input` etc.) work inside one process; the modification settling of
  `Datastores` (RFC 7950 §8.2, §8.3.2) is not applied to remote `Patch`es; there is no remote
  call of an `rpc` or `action`. How a datastore would be shared (one owner and peers as
  clients, or each peer holding a copy) is undecided.
- **Origin as owner:** a container created by one instance keeps its origin when another
  instance writes below it, so a `whisper` at the container goes to the creator, not to the
  instance that wrote the leaves; after a restart an instance has a new id (`name.pid`), and a
  `whisper` to the old one finds no route (a warning). Not changed; whether origin should mean
  ownership is open.
- **Not read:** the scenario was read; the rest of `db.rs` outside the IPC part, the FFI code
  in `ydb-ffi` and the bindings' IPC tests were not read for this document.
