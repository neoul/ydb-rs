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
  `restconfd` ([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack).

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

ydbx_status ydbx_register(ydbx_peer *, const char *datastore, const char *path,
                          const ydbx_registration *registration, uint64_t *reg);
ydbx_status ydbx_merge(ydbx_peer *, const char *datastore, const char *path,
                       const char *yaml, unsigned flags);
ydbx_status ydbx_edit(ydbx_peer *, const char *datastore, const ydbx_edit_entry *changes,
                      size_t count, const char *if_version, unsigned flags);
ydbx_status ydbx_get(ydbx_peer *, const char *datastore, const char *path,
                     ydbx_content **out);
void        ydbx_content_free(ydbx_content *);

int         ydbx_fd(const ydbx_peer *);
ydbx_status ydbx_start(ydbx_peer *, const ydbx_request *request, uint64_t *id);
ydbx_status ydbx_cancel(ydbx_peer *, uint64_t id);
ydbx_status ydbx_poll(ydbx_peer *, uint32_t timeout_ms, ydbx_events **out);
void        ydbx_events_free(ydbx_events *);
```

The other methods of `Peer` have a function of the same name. `event` is `ydbx_event_send` and `datastores` is `ydbx_get_datastores`, because a type has the
shorter name. `ydbx_register` takes a `ydbx_registration` for the `Registration` of
`Peer::register`: bits for the roles and for `handles`, and `flags` for `local` and `initial`. `ydbx_respond` takes `from` and `id` of the call. Each owner gets `YDBX_EVENT_APPLY`, and an owner with `YDBX_HANDLE_CHECK` gets
`YDBX_EVENT_CHECK` before it, with the entries of a change
(`ydbx_delta`), and answers them with `ydbx_respond` too ([ipc-design.md](ipc-design.md), "A
change that the owners apply"). `ydbx_edit_within` and `ydbx_commit_within` give the owners a
time limit. `ydbx_start` takes one struct
for all requests, and the reply is an event ([nonblocking-design.md](nonblocking-design.md)).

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
| `YDBX_IN_CALLBACK` | a callback of `ydbx_serve` cannot call the function ([callback-design.md](callback-design.md)) |
| `YDBX_QUEUE_FULL` | the send queue of the peer is full (`send_queue` of `ydbx_options`). The connection is there: try again after the peer serves the connection. |

Each package has a kind of failure for each status: an exception class in Python and C++, an
`Err` value in Go, and a `kind` in Node. `code` is set only for `YDBX_REMOTE`.

`ydbx_last_error()` gives the detail of the last failure of the thread: `code`, `message`,
`error_tag`, `error_app_tag` and `error_path`. It is valid until the next function of the
thread that returns a status.

### Event loop

`ydbx_fd`, `ydbx_start` and `ydbx_poll(peer, 0, &events)` are `Peer::fd`, `Peer::start` and
`Peer::poll`. `ydbx_serve` calls a callback of the program for each event instead
([callback-design.md](callback-design.md)). [event-loop.md](event-loop.md) tells how a program in
each language uses them.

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

The examples are in `ydbx/examples/`: `owner.c` owns data and answers a call, with its
own event loop. `subscriber.c` reads, subscribes and calls. `event_loop.c` is the subscriber in an
`epoll` loop, and `thread_loop.c` serves two peers with callbacks
([callback-design.md](callback-design.md)). The top comment of each file has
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
- `owner` and `subscriber` examples that work with the C examples too.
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
| Go (built) | `ydbx/go/` | package `ydbx` on `cgo`. One goroutine owns the peer on one OS thread, because the error detail is of the thread. Goroutines share the `Peer`, and it sends their requests one at a time. `Call` and `CallContext` do not make the others wait for a reply, and `Start` gives a channel for the reply. What arrives without a request is on the `Events()` channel. A failure is an `*Error` with `Code`, `ErrorTag` and `ErrorPath`, and `errors.Is` tells its kind. `CallContext` takes a `context.Context`: its deadline is the timeout, and a cancel also cancels a call that was sent. Tests with `go test -race`. | A program sets `CGO_LDFLAGS` to find `libydbx`. Go 1.27 is tested. |
| Node (built) | `ydbx/node/` | TypeScript on `koffi`. Each peer lives in a worker thread, so no function blocks the event loop, and each function returns a `Promise`. The thread sends each request with `ydbx_start`, so the calls of one peer run at the same time. The thread waits in `poll(2)` on the fd and on a pipe that the main thread writes to. It does not use `koffi.node.poll`: with `koffi` 3.5.0, a thread that ends with such a watch open stops the process with a segmentation fault. Events come from `events()` or `nextEvent()`. An `AbortSignal` cancels a call. Tests with `node:test`. | `koffi` and TypeScript come from the npm registry. Node 24 on Linux with glibc is tested. |

## The content of a change for a program

Decided (owner, 2026-12-23), not built. Now a `check` or an `apply` gives a C program the
list of differences with values as text (`deltas`) and `back`. `ydbx_change_trees` gives the
data of the paths of the registration before and after the change, as two YAML texts
(`ydbx_trees`, freed with `ydbx_trees_free`). It gives `YDBX_INVALID` for a registration
with `YDBX_REG_NO_LOCAL`, and after the answer to the event
([transaction-design.md](transaction-design.md), "One tree for an owner").
`ydbx_registration` has `more_paths` for an owner with more than one path.
`YDBX_EVENT_RESTORE_FAILED` has the list of what a peer did not restore after it connected
again: `failures` and `failure_count` of `ydbx_event`
([reconnect-design.md](reconnect-design.md), "The result of the restore").
Each owner gets `YDBX_EVENT_GET` and answers with `ydbx_respond` and its data. `initial` of
the event is 1 for the first one after the registration. After the peer connected again,
that event has the data that the peer held as `yaml`.
`YDBX_EVENT_LOAD_RESULT` has the result: `code` and `message` of an error, and `warnings` with
`warning_count` ([owner-load-design.md](owner-load-design.md)). The ABI version is 17.
A C program must read YAML itself to get a value. The aim is the form of the original libydb:
a program writes with a format as `fprintf`, and reads values into its variables as `fscanf`.

Two levels:

1. In the ABI, without variable arguments: a handle of a tree for each content of an event, and
   functions that read a value at a path below it. Each language can use this level.
2. In each language, the form that fits the language.

| Language | Write | Read in `check` and `apply` |
|---|---|---|
| C | `ydbx_printf(peer, datastore, "sys: {mtu: %u}", mtu)` | `ydbx_scanf(tree, "mtu: %u", &mtu)` |
| C++ | the same format, or a value with its type at a path | `tree.get<std::uint32_t>("mtu")` |
| Python | a `dict` in place of YAML text | `event.new["mtu"]`: a `dict` |
| Go | a `struct` or a `map` | `event.New.Scan(&cfg)` with the tags of the `struct` |
| Node | an object | `event.new.mtu`: an object |

- The names in a tree are the names that a `get` gives, without modules. A path that reads a
  value accepts a name with or without its module.
- The functions of C with a format are C code, because stable Rust cannot define a function
  with variable arguments. They use the functions of level 1.
- A function for each operation of an edit in one call: `ydbx_replace` and `ydbx_create` are
  missing. `ydbx_merge`, `ydbx_delete` and `ydbx_remove` exist.
- The YAML of a write can have the tags of a list and of a leaf-list. The hub reads them in an
  `edit`. That the C functions pass them is not tested.

## Open questions

- The grammar of the format of `ydbx_printf` and `ydbx_scanf`: which conversions, how a list
  entry is named, and what a missing node gives.

- How does a program get the library: a build from source, or binaries for some targets?
  A package for PyPI or npm needs binaries.

## Remaining work

- "The content of a change for a program" is not built.
- Node: for now the package is a sample in this repository (owner). Another project cannot
  install it, because Node does not run TypeScript under `node_modules`. A build step to
  JavaScript is a choice for later. It loads `libc.so.6`, so it needs Linux with
  glibc. The thread of a peer wakes each 200 ms when nothing arrives. Events that are not
  read stay in memory.
- The blocking functions of the Python package and the C++ header stop the event loop of a
  program until the reply arrives ([event-loop.md](event-loop.md)).
