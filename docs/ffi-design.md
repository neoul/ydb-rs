# libydbx design: a C ABI for other languages

Status: proposal. Nothing in this document is built. The owner chose the name `libydbx`, to
keep it apart from the original `libydb`.

## Goal

A program in C, C++, Python, Go or TypeScript (JavaScript) connects to the hub as a peer. It
does what a Rust program does with `Peer` ([ipc-design.md](ipc-design.md)).

Not in the first version:

- the data tree (`Ydb`), the store (`Yangdb`) and the schema functions,
- a hub inside the program (`HubServer`),
- a program in a web browser. It cannot open a Unix socket. It uses a server such as
  `restconfd` ([architecture.md](architecture.md)).

## Approaches

| Approach | Good | Bad |
|---|---|---|
| A. One C ABI on `Peer`, and a small wrapper for each language | One implementation of the protocol. The data tree can use the same way later. | Each program needs a native library. A cross build with Go is more work. |
| B. The wire protocol again in each language | Pure Python, Go and TypeScript packages | Several implementations. Each change of the protocol changes all of them. |
| C. A special binding for each language (PyO3, napi-rs) | Natural to use | One binding and one package to build for each language. It does not help C or Go. |

Proposal: A. Use B later for one language if its native library is a problem.

## Parts

| Part | Content |
|---|---|
| crate `ydbx` in the workspace | `cdylib` and `staticlib`, on the `ydb` crate. All `unsafe` code of the binding is here. |
| `ydbx.h` | the header, written by hand. A C test compiles against it. |
| `ydbx.hpp` | C++: a header with classes that free their objects, and exceptions |
| Python package `ydbx` | `ctypes` of the standard library, so there is nothing to compile |
| Go package | `cgo` |
| Node package | TypeScript types on `koffi`, which calls a C library without a compiler |

## The C ABI

All names start with `ydbx_` or `YDBX_`.

```c
typedef struct ydbx_peer ydbx_peer;          /* opaque */

ydbx_status ydbx_connect(const char *addr, const ydbx_options *opts, ydbx_peer **out);
void        ydbx_close(ydbx_peer *peer);

ydbx_status ydbx_claim(ydbx_peer *, const char *datastore, const char *path,
                       int64_t priority, ydbx_on_lost on_lost);
ydbx_status ydbx_merge(ydbx_peer *, const char *datastore, const char *path,
                       const char *yaml, unsigned flags);
ydbx_status ydbx_edit(ydbx_peer *, const char *datastore, const ydbx_change *changes,
                      size_t count, const char *if_version, unsigned flags);
ydbx_status ydbx_get(ydbx_peer *, const char *datastore, const char *path,
                     ydbx_content **out);
void        ydbx_content_free(ydbx_content *);

int         ydbx_fd(const ydbx_peer *);
ydbx_status ydbx_poll(ydbx_peer *, int timeout_ms, ydbx_events **out);
void        ydbx_events_free(ydbx_events *);
```

The other methods of `Peer` have a function of the same name: `unclaim`, `delete`, `remove`,
`event`, `subscribe`, `unsubscribe`, `call`, `respond`, `respond_error`, `lock`, `unlock`,
`commit`, `discard`, `validate` and `peers`.

### Data and memory

- Data goes in and out as YAML text, as in `Peer`. There are no node handles.
- Strings are UTF-8 and end with a zero byte.
- The library owns what it returns. The program frees each result with its `_free` function.
  The strings of a result are valid until then.
- A result is a plain C struct, so `ctypes`, `cgo` and `koffi` can read it.
- Until version 1.0 the ABI can change. `ydbx_abi_version()` lets a wrapper check it.

### Errors

A function returns a status:

| Status | Meaning |
|---|---|
| `YDBX_OK` | done |
| `YDBX_REMOTE` | the hub or a peer refused. The detail has the code of [errors.md](errors.md). |
| `YDBX_TIMEOUT` | no answer in time |
| `YDBX_NOT_CONNECTED` | the connection is lost |
| `YDBX_INVALID` | an argument is not usable: a null pointer, text that is not UTF-8, bad YAML |
| `YDBX_FAILED` | another failure |
| `YDBX_PANIC` | an error in the library. The peer is not usable after it. |

`ydbx_last_error()` gives the detail of the last failure of the thread: `code`, `message`,
`error_tag`, `error_app_tag`, `error_path` and `error_info`. It is valid until the next
`ydbx_` call of the thread.

### Event loop

`ydbx_fd` and `ydbx_poll(peer, 0, &events)` are `Peer::fd` and `Peer::poll`
([ipc-design.md](ipc-design.md), "The API"). There are no callbacks. A wrapper can add them:

| Language | Event loop |
|---|---|
| Python | `loop.add_reader(peer.fd(), ...)` of `asyncio` |
| Node | a watch of the fd. A blocking call stops the main thread, so see "Open questions". |
| Go | a goroutine that owns the peer and sends the events to a channel |
| C, C++ | `poll` or `epoll` |

### Rules of the library

- One thread uses a peer at a time. Different peers can be on different threads.
- No Rust panic goes across the boundary. Each function catches it and returns `YDBX_PANIC`.
- A child of `fork` must not use a peer of its parent.

## Steps

Each step has tests with success and failure cases.

1. Crate `ydbx`, `ydbx.h`, connect, close, errors, `claim`, `merge`, `get`. A C program runs
   against a real hub.
2. The other functions, `fd` and `poll`.
3. Python.
4. C++, Go and Node.

## Open questions

- Which language and which program come first?
- Node: `get`, `edit` and `call` block until the reply. A worker thread can hold the peer, or
  the library can get functions that send a request and give the reply in `poll`.
- How does a program get the library: a build from source, or binaries for some targets?

## Remaining work

- All of the steps. No code exists.
- **To check in step 1, `SIGPIPE`:** a Rust program ignores this signal, and a C program does
  not. The transport writes with `write_vectored`. A write to a closed socket can then stop
  the C program. This is not tested.
- **To check in step 1, zero bytes:** whether YAML text from the hub can hold a zero byte.
- Linux only, as `Peer::fd`.
