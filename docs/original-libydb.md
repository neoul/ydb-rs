# The original libydb: what its code does

Notes from reading the original C implementation, <https://github.com/neoul/libydb>
(`ydb/ydb.c`, `ydb/ydb.h`). **Add a section here every time the original is analyzed**, with
what was read, what it does and how it compares with ydb-rs. Say what was *not* read.

Source read: commit `d397277cde74f4e7e2f37efbe657d420e1ce78ff` (2022-04-15, the head of the
default branch on 2026-12-11). The files were downloaded into a scratch directory and are not
kept in this repository. Statements below come from reading the code; nothing was run.

Rules for entries:

- Name the functions and types read (so a reader can find them in `ydb.c`) and the lines or
  sections not read.
- Separate "the original does X" from "ydb-rs does Y" and from conclusions.
- Put decisions for ydb-rs in the design documents (`docs/*-design.md`), not here; link them.

## Contents

1. Delivery confirmation of IPC messages (2026-12-11)
2. Read hooks and sync before a read (2026-12-17)
3. The fd, `ydb_serve` and the write hooks (2026-12-17)
4. Which write hook runs for a change, and in which order (2026-12-24)

## 1. Delivery confirmation of IPC messages (2026-12-11)

Read: the message types (`ymsg_type`), `yconn_publish`, `yconn_request`, `yconn_response`,
`yconn_sync`, `yconn_init`, the receive switch (the `YMSG_*` cases), `waitevent_set_event`,
`waitevent_set_rootevent`, `waitevent_reset`, `waitevent_expire`, and the wait loop of
`ydb_sync`. Not read: when a silent connection is closed, how pending events are treated while a
connection is reopened (`yconn_reopen_or_close`), the whisper path (`yconn_whisper_process`).

### What the original does

- **Message types:** `request`, `resp(ok)`, `resp(failed)`, `resp(continued)`, `publish`,
  `whisper`.
- **`publish` is not confirmed.** `yconn_publish` sends to every matching connection and
  stops; a failed send closes that connection (`yconn_deferred_close`).
- **Requests are confirmed.** The operations `init`, `merge`, `delete` and `sync` are sent as
  `request`; the receiver answers with `yconn_response` (`resp(ok)` or `resp(failed)`).
- **Identity and waiting:** each connection has a `sendseq`; a request is identified by
  `(fd, seq)`. Sending a request registers a *wait event* with that id and a timer
  (`waitevent_set_event`). A response completes the event (`waitevent_complete`) and stops the
  timer.
- **Time out:** when the timer fires, `waitevent_expire` only removes the event; the waiting
  `ydb_sync` sees that its event is gone and returns `YDB_W_TIMEOUT`. No error response is
  made.
- **Several remotes:** `sync` sends a request to every connection that needs it. A *root
  event* (`waitevent_set_rootevent`) is the parent and each request is a child event
  (`cevents` counts the children). Each response decrements the count; at zero the parent
  completes. The parent is what the caller waits for.
- **Relay:** a server that forwards a request makes its event a child of the request it
  received. A response is passed back to the original requester with `yconn_response`
  (`waitevent_get_relay`), `done` being true only when the last child completed.
- **`resp(continued)`** is a non-final response; its data is merged like a final one and
  relayed with `done = false`.
- **Latency allowance:** a request's time out is reduced by `YDB_DELIVERY_LATENCY` (100 ms,
  `ydb.h`) before it is sent on.

### Compared with ydb-rs (`docs/ipc-design.md`)

| | original | ydb-rs design |
|---|---|---|
| publish | not confirmed | `ack` (`back2back`; `end2end` is the same today) |
| request id | `(fd, seq)` per connection | `(from, id)` |
| replies to one request | several (children counted), merged into one wait | one terminal reply per `id` |
| request to many remotes | `sync` does it | not planned yet (scatter-gather is open) |
| time out | the event disappears, the caller gets `YDB_W_TIMEOUT` | the hub makes a `timeout` response |
| a remote is lost | connection closed; pending events wait for their timer | the hub makes `owner_lost` |
| partial response | `resp(continued)`, carries data | none |
| time left for a relayed request | minus 100 ms | `timeout_ms` reduced to the time left |

`sync` is deleted. Scatter-gather is open ([ipc-design.md](ipc-design.md)).

## 2. Read hooks and sync before a read (2026-12-17)

Read (same commit): `ydb_read_hook_add`, `ydb_read_hook_delete`, `struct readhook`,
`ydb_update`, `ydb_update_sub`, `ydb_update_rhook_exec`, `ydb_sync`, `ydb_path_sync`, the start
of `yconn_sync`, the receive side of a sync request (the code that calls
`ydb_update(req_conn, ...)`), the use of `synccount` in the read functions, and the comments of
`ydb.h` for these functions. Not read: the rest of `yconn_sync` (how it picks the connections and
sends), `yconn_serve_blocking`, `ydb_fprintf_sub`, and the examples
`examples/ydb/ydb-ipc-read-hook.c` and `ydb-hook-example.c`.

### What the original does

- **Read hook.** `ydb_read_hook_add(datablock, path, func, ...)` puts a function on a path, in
  a trie (`updater`). One path has one hook: a new hook replaces the old one.
- **When a hook runs.** `ydb_read` and the other read functions, `ydb_sync`, and a received
  sync request call `ydb_update` for the paths that they read. `ydb_update` runs each hook at or
  below a read path (`ytrie_search_range`), or else the hook of the nearest path above it
  (`ytrie_best_match`).
- **What a hook gives.** The hook writes YAML into a stream. `ydb_update_rhook_exec` parses it,
  merges it into the data block, and publishes the change to the other connections. The read
  then reads the merged data.
- **Sync before a read.** A connection that has the flag `sync-before-read` (`s`, `YCONN_SYNC`)
  counts in `synccount`. While `synccount > 0`, each read sends a sync request for its paths to
  those connections (`yconn_sync(..., forced = false, ...)`) and waits for the answer, up to
  `timeout` (`yconn_serve_blocking`). `ydb_sync` and `ydb_path_sync` send it to each
  connection (`forced = true`).
- **The other side of a sync.** The receiver runs its read hooks for the paths of the request
  (`ydb_update`), then answers with its data at those paths.
- **Time out.** `ydb_sync` returns `YDB_W_TIMEOUT`. The read functions go on with the data that
  they have.
- **No guard.** Each read runs the hooks and sends the sync again. Nothing keeps the time of
  the last update, and two reads at the same time do not share one update.

### Compared with ydb-rs

| | original | ydb-rs today |
|---|---|---|
| Who asks for fresh data | each reader, with `sync-before-read` | nobody: the provider pushes, and `get` reads the store of the hub |
| Who makes the data | a read hook in the provider | the provider writes when it wants |
| How the data comes back | the answer of the sync, merged and published | an `edit` |
| Repeated reads | each read runs the hooks again | not applicable |
| Waiting | the reader blocks up to `timeout` | not applicable |

The design for ydb-rs is in [pull-read-design.md](pull-read-design.md).

## 3. The fd, `ydb_serve` and the write hooks (2026-12-17)

Read (same commit): `ydb_fd`, `ydb_serve`, `yconn_serve`, `yconn_serve_blocking`,
`ydb_epoll_create`, `ydb_epoll_attach`, `ydb_epoll_timer`, `yconn_default_send` (the part
without `WRITEV_SEND`), the start of `yconn_reopen_or_close`, the cases of `yconn_recv` that call
`yconn_merge`, `yconn_merge`, the start of `ydb_write_hook_add`, `ydb_onchange_hook_add`, and in
`ynode.c` `yhook_func_exec`, `yhook_pre_run` and `yhook_post_run`. Also the example
`examples/ydb/ydb-ipc-select.c`. Not read: `ytimer_serve`, `yconn_accept`, the rest of
`yconn_recv`, the `WRITEV_SEND` path, the calls of the `onchange` hook, and the other examples.

### What the original does

- **One fd.** `ydb_fd` returns an `epoll` fd. It holds the fd of each connection and the fd of a
  timer (`ytimer`). A lost connection puts its own `timerfd` in it for the retry.
- **The loop.** The program watches the fd with `select` or another loop. When the fd is
  readable, the program calls `ydb_serve(datablock, 0)` (`ydb-ipc-select.c`). `ydb_serve`
  calls `epoll_wait` with the timeout. For each ready fd it runs the timer, accepts a
  connection, opens a lost connection again, or reads messages until no full message is left.
- **Callbacks, not a list.** `ydb_serve` gives no events to the program. It merges a received
  change into the local data block (`yconn_merge`). The merge runs the write hooks. Then the
  change goes to the other connections.
- **Write hook.** `ydb_write_hook_add(datablock, path, suppressed, func, num, ...)` puts one
  function on the node at `path`. The function gets up to four user pointers. If the node does
  not exist, the call makes it. For a change, `yhook_pre_run` runs the hook of the new node, or
  else the hook of the nearest node above it. A `suppressed` hook runs one time for each base
  node at the end of an edit. It gets the operation and the base node only (`yhook_post_run`).
- **Local and remote changes run the same hooks.** A write of the program and a change from a
  remote both run them.
- **Send.** `yconn_default_send` calls `write` on the socket. The socket has no `O_NONBLOCK`, so
  a send waits until the kernel takes the bytes. No fd is watched for write.
- **Functions that wait.** `ydb_sync` and a read with `sync-before-read` run their own
  `epoll_wait` loop on the same fd (`yconn_serve_blocking`) until the answer or the timeout.
  Hooks also run in that loop, inside the call of the program.
- **Lock.** `yconn_serve` holds the lock of the data block during all its work.

### Compared with ydb-rs

| | original | ydb-rs today |
|---|---|---|
| fd | one `epoll` fd for all connections and timers | one `epoll` fd for the socket and a `timerfd` ([event-loop.md](event-loop.md)) |
| Call when the fd is readable | `ydb_serve(db, 0)` | `ydbx_poll(peer, 0, &events)` |
| How a change reaches the program | a write hook runs during `ydb_serve` | an event in the list of `ydbx_poll` |
| Reply of a request | none, except the answer of `sync` | an event with the id of `ydbx_start` |
| Send | `write` that waits | a queue. The peer watches the socket for write inside its fd |
| Lost connection | a `timerfd` in the fd opens it again | the option `reconnect` |
| Functions that wait | run the hooks during the wait | keep the events for the next `poll` |

The design for callbacks in ydbx is in [callback-design.md](callback-design.md).

## 4. Which write hook runs for a change, and in which order (2026-12-24)

Read (same commit): in `ynode.c` `struct _yhook`, `yhook_register`, `yhook_func_exec`,
`yhook_push_for_pending`, `yhook_pre_run`, `yhook_pre_run_for_delete`, `yhook_post_run`,
`ynode_op_get` and `ynode_control`. In `ydb.c` `ydb_write_hook_add`. In `ydb.h` the types
`ydb_write_hook0` to `ydb_write_hook4`. Not read: `yhook_copy`, `yhook_delete`, the callers of
`ynode_control`, the `onchange` hook, and the read hooks. Nothing was run.

### What the original does

- **One hook for each node.** A node has one pointer `hook`. `yhook_register` on a node that
  has a hook replaces it.
- **The walk.** `ynode_control(cur, src, parent, ...)` handles one node of the tree that is
  written, then calls itself for each child of `src`. `ynode_op_get` gives the operation of
  the node: create (no node before), replace (a value that differs, or another type), delete
  (no source, or the tag `!ydb!delete`), or none.
- **Only the nearest hook runs.** For a create or a replace, `yhook_pre_run` uses the hook
  of the node itself. If the node has none, it goes up the parents and uses the first hook
  that it finds. Then it stops. A hook above that hook does not run.
- **One call for each node that changes.** The hook gets the operation, its base node, the
  old node and the new node. A hook of a container runs one time for each node below it that
  changes and has no nearer hook. A node with the operation none runs no hook.
- **The order for create and replace: the parent first.** The node is attached, its hook
  runs, and then the children follow.
- **The order for delete: the children first.** `yhook_pre_run_for_delete` goes through the
  children, and then runs the nearest hook for the node itself.
- **A suppressed hook runs later, one time.** It is not called for each node. The walk keeps
  it in a pool with its base node as the key (`yhook_push_for_pending`). `yhook_post_run`
  calls it when the walk leaves that base node, so after all nodes below it. At the end of
  the edit, the rest of the pool runs. So a suppressed hook of a lower node runs before a
  suppressed hook of an upper node. It gets the operation and the base node only.
- **A hook cannot refuse.** The functions return `void`. For a create and a replace the new
  node is in the tree before the hook runs.
- **Each process has its own hooks.** A hook is on a node of the data block of one process.
  A change from a remote goes into the local data block and runs the hooks there (section 3).
  So two processes with a hook at the same path each get the change (owner, 2026-12-24). The
  rule "only the nearest hook" is for the hooks of one process.

### Compared with ydb-rs

| | original | ydb-rs today |
|---|---|---|
| Who gets a change | in each process, the nearest hook: the node, or else the first node above with a hook | each owner with `check` or `apply` whose path has the node ([write-rule-design.md](write-rule-design.md)) |
| How many functions for one node | one in each process | one or more |
| Calls for one edit | one for each node that changes, or one at the end with `suppressed` | one request for each registration, with the old and the new content |
| Order between an upper and a lower hook | create and replace: upper first. Delete: lower first. Suppressed: lower first | the order of `priority` ([transaction-design.md](transaction-design.md)) |
| Refusal | not possible | `check`, and an error of `apply` takes the change back |

## Remaining work

- Read what was not read in section 2: the rest of `yconn_sync`, `yconn_serve_blocking`, and the
  read hook examples.
- Read what was not read in section 1: closing of a silent connection, `yconn_reopen_or_close`,
  `yconn_whisper_process`.
- Not yet analyzed: the wire format of the original (`YMSG_START_DELIMITER`,
  `YMSG_HEAD_DELIMITER`, how messages are delimited), the flags and connection states, write hooks,
  the Go binding (`go/ydb`), and the tests under `test/`.
