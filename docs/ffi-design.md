# libydbx design: a C ABI for other languages

Status: the C library (crate `ydbx`), the C++ header, and the Python, Go and Node packages
are built. The owner chose the name `libydbx`, to keep it apart from the original `libydb`.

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
| crate `ydbx` in the workspace (built) | `cdylib` and `staticlib`, on the `ydb` crate. All `unsafe` code of the binding is here. |
| `ydbx/include/ydbx.h` (built) | the header, written by hand. The C tests in `ydbx/tests/c/` compile against it. |
| `ydbx.hpp` | C++: a header with classes that free their objects, and exceptions |
| Python package `ydbx` | `ctypes` of the standard library, so there is nothing to compile |
| Go package | `cgo` |
| Node package | TypeScript types on `koffi`, which calls a C library without a compiler |

## The C ABI

All names start with `ydbx_` or `YDBX_`. The header has the full list. These are the main ones.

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

The other methods of `Peer` have a function of the same name. `event` is `ydbx_event_send`,
`peers` is `ydbx_list_peers` and `datastores` is `ydbx_get_datastores`, because a type has the
shorter name. `ydbx_respond` takes `from` and `id` of the call.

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
`error_tag`, `error_app_tag` and `error_path`. It is valid until the next function of the
thread that returns a status.

### Event loop

`ydbx_fd` and `ydbx_poll(peer, 0, &events)` are `Peer::fd` and `Peer::poll`
([ipc-design.md](ipc-design.md), "The API"). There are no callbacks. A wrapper can add them:

| Language | Event loop |
|---|---|
| Python | `loop.add_reader(peer.fd(), ...)` of `asyncio` |
| Node | a thread of the package waits for the fd with `poll(2)`. |
| Go | a goroutine that owns the peer and sends the events to a channel |
| C, C++ | `poll` or `epoll` |

### Rules of the library

- One thread uses a peer at a time. Different peers can be on different threads.
- No Rust panic goes across the boundary. Each function catches it and returns `YDBX_PANIC`.
- A child of `fork` must not use a peer of its parent. This is not tested.

## Signals

A Rust program changes the signals before `main`. A C program that loads a Rust library gets
none of these changes. Measured with `rustc` 1.100.1 on Linux, from `SigIgn` and `SigCgt` of
`/proc/self/status`:

| Signal | Rust program | C program | What it means for the library |
|---|---|---|---|
| `SIGPIPE` | ignored, the only one | default: it ends the program | the transport writes with `MSG_NOSIGNAL`, so no write raises it |
| `SIGSEGV`, `SIGBUS` | a handler that reports a stack overflow | default | a stack overflow in the library ends the program without that report |

The library does not change the signals of the program. A Rust program that wants the same as
a C program calls `libc::signal(libc::SIGPIPE, libc::SIG_DFL)`, as the test of the hub does.

## Build and use

`cargo build --release -p ydbx` makes `libydbx.so` and `libydbx.a`. A C program includes
`ydbx/include/ydbx.h`. With the static library it also links `-lpthread -ldl -lm`. The tests
need a C compiler (`cc`, or the one of `CC`).

Two examples are in `ydbx/examples/`: `provider.c` owns data and answers a call, with its
own event loop. `consumer.c` reads, subscribes and calls. The top comment of each file has
the commands to build and run it. `cargo test` runs them together.

## Memory check

`data.c` and `events.c` ran once with AddressSanitizer against a real `yhub` (2026-12-14): no
report. A copy without one `ydbx_content_free` gave a leak report. Build the C program with
`cc -fsanitize=address` and link `libydbx.so`. The Rust code of the library is not checked.
`cargo test` does not do this check.

## Steps

1. The C library (`ydbx`, `ydbx.h`, C tests and examples). Done.
2. Python. Done.
3. C++. Done.
4. Go. Done.
5. Node (TypeScript). Done.

Python is first: `ctypes` needs no compiler, so it shows fast where the ABI is not easy to
use. Each step is one branch and one pull request.

### Plan for the other languages

All steps of the plan are built.

Rules for each step:

- The wrapper finds the library with the environment variable `YDBX_LIBRARY`, then with the
  search of the system.
- The tests do the same things as the C tests: data, events and calls, refused arguments, and
  a hub that goes away. Each uses a real hub, without a mock.
- `provider` and `consumer` examples that work with the C examples too.
- A wrapper that declares the structs again (Python, Node) has a test that compares their
  sizes with the sizes of C.
- `make test-bindings` runs these tests, and `make test` includes it. `cargo test` then does
  not need Python, Go or Node.
- A test of a language without its tool is skipped, and the output says so.
- A change of `ydbx` or of `Peer` runs `make test-bindings` too (`AGENTS.md`).

| Step | Where | Content | Needs |
|---|---|---|---|
| Python (built) | `ydbx/python/` | package `ydbx` on `ctypes`. `Peer` is a context manager with `fileno()`, so `select` and `asyncio` can watch it. A failure is an exception with `code`, `error_tag` and `error_path`. Data is YAML text. Tests with `unittest`, run by `ydbx/python/run_tests.py`. | Python 3.12 is tested. Older versions are not. |
| C++ (built) | `ydbx/include/ydbx.hpp`, tests and examples in `ydbx/cpp/` | C++17, one header. A `Peer` can move and cannot copy. Failures are exceptions with `code`, `error_tag` and `error_path`, and an absent value is `std::optional`. `erase` is `ydbx_delete`, because `delete` is a word of C++. | `g++` 13 is tested. Other compilers are not. |
| Go (built) | `ydbx/go/` | package `ydbx` on `cgo`. One goroutine owns the peer on one OS thread, because the error detail is of the thread. Goroutines share the `Peer`, and it runs their calls one at a time. What arrives without a call is on the `Events()` channel. A failure is an `*Error` with `Code`, `ErrorTag` and `ErrorPath`, and `errors.Is` tells its kind. `CallContext` takes a `context.Context`: its deadline is the timeout, and a cancel ends the wait for a turn. Tests with `go test -race`. | A program sets `CGO_LDFLAGS` to find `libydbx`. Go 1.27 is tested. |
| Node (built) | `ydbx/node/` | TypeScript on `koffi`. Each peer lives in a worker thread, so no function blocks the event loop, and each function returns a `Promise`. The thread waits in `poll(2)` on the fd and on a pipe that the main thread writes to. It does not use `koffi.node.poll`: with `koffi` 3.5.0, a thread that ends with such a watch open stops the process with a segmentation fault. Events come from `events()` or `nextEvent()`. An `AbortSignal` ends a call that waits for its turn. Tests with `node:test`. | `koffi` and TypeScript come from the npm registry. Node 24 on Linux with glibc is tested. |

## Open questions

- Must the library get functions that send a request and give the reply in `poll`? Then
  Node needs no thread for each peer, and a call can run while others wait
  ([architecture.md](architecture.md), O16).
- How does a program get the library: a build from source, or binaries for some targets?
  A package for PyPI or npm needs binaries.

## Remaining work

- Node: for now the package is a sample in this repository (owner). Another project cannot
  install it, because Node does not run TypeScript under `node_modules`. A build step to
  JavaScript is a choice for later. It loads `libc.so.6`, so it needs Linux with
  glibc. The thread of a peer wakes each 200 ms when nothing arrives. A long `call` makes
  the other calls of the same peer wait, and events that are not read stay in memory.
- To consider: a function that cancels a call.
  - Now: `ydbx_call` ends only with a reply or its timeout. A wrapper can cancel only a call
    that was not sent (Go `CallContext`).
  - Need: another thread ends the wait, although one thread uses a peer. So the function
    cannot take the `ydbx_peer`. A separate cancel handle is one way.
  - Need: `Peer` of the Rust crate can end its wait, and tells the hub. The owner of the
    path then gets `CANCELLED`, as after a timeout.
  - A cancel does not undo an edit that the hub applied already.
- Go: a long `Call` makes the other calls of the same `Peer` wait. Events that are not read
  stay in memory without a limit. Only `CallContext` takes a
  `context.Context`. Older Go versions are not tested.
- C++: no test with `clang`.
- Python: no `pyproject.toml`, so no install with `pip`. A program sets `PYTHONPATH` and
  `YDBX_LIBRARY`. `make install` does not install `libydbx`.
- No automatic memory check, and no check of the Rust code of `ydbx` with a sanitizer.
- `ydbx_error` has no `error-info`.
- No install step: no `pkg-config` file and no `soname` with a version.
- The C tests cover `ydbx_hub_id`, `ydbx_lease_ms` and the options in part. No test makes a
  panic through a C function. A unit test covers the guard.
- Linux only, as `Peer::fd`.
