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
| publish | not confirmed | optional `ack` (`back2back`, `end2end`, `none`) |
| request id | `(fd, seq)` per connection | `(from, id)` |
| replies to one request | several (children counted), merged into one wait | one terminal reply per `id` |
| request to many remotes | `sync` does it | not planned yet (scatter-gather is open) |
| time out | the event disappears, the caller gets `YDB_W_TIMEOUT` | the hub makes a `timeout` response |
| a remote is lost | connection closed; pending events wait for their timer | the hub makes `owner_lost` |
| partial response | `resp(continued)`, carries data | optional `accepted`, carries none |
| time left for a relayed request | minus 100 ms | `timeout_ms` reduced to the time left |

### Consequences to decide in ydb-rs

- `sync` needs one request to many owners. The design defers scatter-gather; moving `sync` to
  the new structure (Migration in `docs/ipc-design.md`) needs at least that case.
- Decide whether `accepted` may carry data, as `resp(continued)` does, or stays a signal.

## Remaining work

- Read what was not read in section 1: closing of a silent connection, `yconn_reopen_or_close`,
  `yconn_whisper_process`.
- Not yet analyzed: the wire format of the original (`YMSG_START_DELIMITER`,
  `YMSG_HEAD_DELIMITER`, how messages are delimited), the flags and connection states, hooks,
  the Go binding (`go/ydb`), and the tests under `test/`.
