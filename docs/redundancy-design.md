# Redundancy: an active hub and standby hubs in the protocol daemons

Status: proposal. Nothing is built. This document is the one place for the design of hub
redundancy. [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack (section 5, O4) and [ipc-design.md](ipc-design.md) ("Redundancy")
link here.

## Purpose

- `netconfd` and `gnmid` (and `restconfd` if necessary) each contain a hub as a library. One
  of them is the **active hub**. The others are **standby**.
- In normal operation, a standby daemon is a **peer of the active hub**. It sends the
  requests of its protocol clients to the active hub.
- When the active daemon stops or hangs, one standby daemon **starts its hub** and becomes
  active.
- The scope is **processes on one host**. Two hosts (dual RP) are in "Two hosts" below.
- The target is an embedded device. **systemd is possibly not there.**

With this design, a standby daemon does not need a way to send the requests of its clients
to the active hub. It is a peer, so it uses the hub as each peer does. This was an open
question of [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack.

## Approaches

| Approach | Good | Bad |
|---|---|---|
| A. A hub in each protocol daemon, active and standby (this document) | no extra process. A standby daemon is a peer. The gap is the time to start a hub. | a fault or an overload of a protocol daemon also stops the hub, so failovers occur more often than with B |
| B. One `yhub` process that a supervisor starts again | simpler. The hub has its own process. | there is no hub while it starts again. We expect less than 1 second to load the saved data, but we did not measure it (R6). |
| C. Standby hubs that copy the data of the active hub with a `**` subscription | works across hosts | it is difficult to know which commit the copy holds completely |

The proposal is A. The split of the frontend and the hub (below) also makes B possible
with a change of the settings only. So the choice between A and B can wait.

## Structure

```text
   NETCONF client          gNMI client
         │                      │
┌────────▼─────────┐   ┌────────▼─────────┐
│ netconfd         │   │ gnmid            │
│  frontend ─Peer──┼─┐ │  frontend ─Peer──┼─┐
│  hub (active) ◄──┼─┤ │  hub (off)       │ │
└──────────────────┘ │ └──────────────────┘ │
         ▲           └──────────┬───────────┘
         │      one address     │
         └──────────────────────┘
         ▲
         │ other peers: HAL daemons, the executor, the CLI
```

### The frontend and the hub in one daemon

- The protocol frontend always connects to the hub with a `Peer`, also when the hub is in
  its own process. The frontend uses only the API of a peer.
- So to become active, a daemon only starts a hub in its process. For the frontend, this
  is the same as a lost connection and a new connection (this time to the hub of its own
  process).
- The frontend has one code path, not one for active and one for standby. This makes the
  tests smaller.
- A change to a separate `yhub` (approach B) is a change of the settings only.

### Notes for the build

- There is no transport in one process now. At first, the frontend connects to its own hub
  with a Unix socket. Later, the `Transport` trait (`ydb/src/ipc/transport.rs`) can get a
  channel in memory (R2).
- The hub runs on a **thread other than the thread of the frontend**. Many gNMI
  subscriptions must not block the event loop of the hub.
- All the daemons read **the same settings of the hub** (schemas, datastores, the
  directory of the saved data) from one file.

## The choice of the active hub and its address

| Item | Design | Reason |
|---|---|---|
| Choice of the active hub | a blocking `flock` on the lock file in the directory of the saved data | the kernel decides, so there is no split brain on one host. The lock is free at once when the process stops. |
| The wait | `flock` on its own thread. When it gets the lock, it wakes the event loop with a `Waker`. | the event loop does not block |
| Address of the hub | one fixed **abstract socket** name (`unix-abstract://name`) | the name is free at once when the process stops. No old socket file stays. |
| Address of a peer | that one name | the reconnect of `Peer` ([reconnect-design.md](reconnect-design.md)) works. It needs only a random delay (see "Failover"). No list of addresses. |
| Preempt | no | the old active daemon stays standby when it comes back. This prevents a change back and forth. |

- The lock of the directory of the saved data is the lock of the active hub. Now the hub
  takes it with `flock(LOCK_EX | LOCK_NB)` and fails when the directory is in use
  (`ydb/src/ipc/hub/persist.rs`). A standby waits for it without `LOCK_NB`.
- An abstract socket has no access control. So the hub must check the uid and the gid of
  each peer with `SO_PEERCRED`. This check is not built.
- With a Unix socket file, the hub removes the file at the path when no process answers on
  it (`ydb/src/ipc/transport.rs`). It does not check that the file is a socket. Correct
  this first. Under the lock, the removal of an old socket file is safe.

## The state after a failover

| State | Kind | After a failover |
|---|---|---|
| `owner` datastores (`operational` and others) | soft | the providers connect again, register as owner again and write again |
| `any` datastores (`running`) | hard | **the new hub reads the directory of the saved data** |
| registrations (owners and subscriptions) | soft | the reconnect of each peer makes them again |
| locks and `candidate` | state of a session | **dropped**. This is the same as the end of a NETCONF session. |
| requests in flight | none | they end with `connection_lost` |

- On one host, **the directory of the saved data is the source of truth**. The hub syncs
  the log for each change ([persist-design.md](persist-design.md)), so the new hub reads the snapshot and
  the log. No copy over the network is necessary.
- With `PersistThread::NoWait` ([hub-threads-design.md](hub-threads-design.md)), a peer can get "ok" for a
  change that is not on the disk. A failover can lose that change. Redundancy uses `Off`
  or `Wait`.
- A `**` subscription of a standby is only a warm cache that makes the start faster. A
  subscription alone does not tell which commit the copy holds completely.

## Failover

1. The active daemon stops. The kernel frees the `flock` and the abstract socket name.
2. One standby daemon that waits on the `flock` gets the lock.
3. It reads `running` from the directory of the saved data, makes a hub, **increments the
   epoch** and listens on the fixed address.
4. All peers, also its own frontend, connect again to the same address. The reconnect
   registers and writes `operational` again. A **random delay (jitter)** before
   each reconnect prevents all peers from connecting at the same time.
5. The supervisor starts the stopped daemon again. It joins as a standby (a peer).

### What a failover cannot keep

- The protocol client sessions (NETCONF, gNMI) of the stopped daemon end. Only the hub
  moves.
- A request in flight of a daemon that does not stop ends with `connection_lost`. Decide if
  the daemon gives it back to the client as an `rpc-error`, or sends it again (R1). To send
  it again, the hub must find a duplicate `mid` (not designed). The saved log must record the
  `mid` too.

## Without systemd

These three functions of systemd need another solution.

| systemd function | Other solution | Note |
|---|---|---|
| start again (`Restart=`) | `respawn` of the busybox `inittab`, OpenWrt procd, runit or s6, or a small supervisor in ydb | a start again does not keep the hub. It gives back the redundancy. The daemons run in the foreground. |
| hang detection (`WatchdogSec=`) | a heartbeat to the supervisor, and the hardware watchdog | **the largest gap**. See "Hang detection". |
| order of start (`After=`) | not necessary | the first daemon becomes active. The reconnect handles a time with no hub. |

### Hang detection

- The `flock` and the abstract socket are free only when the process **stops**. When the
  active hub is in a deadlock or a loop with no end, it keeps the lock. Then no standby
  becomes active.
- The thread of the hub sends a heartbeat to the supervisor on a pipe or an eventfd. When
  the heartbeats stop, the supervisor sends `SIGKILL`. Then the kernel frees the lock and the
  failover starts.
- The hub sends a heartbeat after it **completes a request**. This also finds a hub whose
  event loop turns but which does not answer.
- **Only the supervisor stops a process.** If each standby tries to stop the active daemon,
  they interfere.
- As the last step, the supervisor writes to `/dev/watchdog`. When the supervisor hangs,
  the device starts again.

### A supervisor in ydb

- fork and exec, `waitpid`, an exponential delay between starts, the heartbeat watchdog,
  and a limit on crash loops. We expect approximately 200 lines.
- This can be easier than settings of the init system for each platform (R3).

## Crashes in a chain

When the snapshot or the log holds data that makes the hub crash, each standby reads the
same files and crashes. Then redundancy stops the whole device.

- When the hub cannot read the saved data, it does not panic. It **refuses to be active**
  and writes a log line.
- The hub keeps **the last good snapshot** and can go back to it (R5).
- The supervisor stops the starts after N crashes in a short time.

## Two hosts

On two hosts, `flock` and a shared directory are not available.

- **Copy:** send the saved log, not a `**` subscription. Each record has a number already
  (`ydb/src/ipc/hub/persist.rs`). The standby asks for the records "from n". When the numbers
  have a gap, it gets the snapshot first.
- **Sync or async:** `PersistThread::Wait` holds a reply until the record is on the disk.
  When it also holds the reply until the standby has the record, the copy is synchronous.
  An asynchronous copy can lose the last commits.
- **Fencing:** the hub increments the epoch each time it becomes active, and sends it in
  `welcome`. A peer refuses a hub with a lower epoch.
- **Address of a peer:** a peer has a list of addresses. A standby answers `hello` with a
  refusal that gives the address of the active hub (a redirect).
- Consensus (Raft and similar) is still not necessary. It is necessary only when there must
  be no data loss and no split brain across machines.

## Remaining work

Nothing of this document is built. The open decisions:

| # | Item |
|---|---|
| R1 | a request in flight: an `rpc-error` to the client, or a second send with a check of a duplicate `mid` |
| R2 | when to make a transport in one process (at first, a Unix socket) |
| R3 | the supervisor: the init system of the platform, or one in ydb |
| R4 | the interval of the heartbeat, the time until a hang, and the use of the hardware watchdog |
| R5 | how many good snapshots the hub keeps, and how it decides that a snapshot is good |
| R6 | measure the time to start a hub again on one host, to compare with approach B |
| R7 | if and when two hosts are supported |

The steps to build, when the design is chosen:

- a blocking wait on the lock of the directory of the saved data, on its own thread
- the `SO_PEERCRED` check of each peer
- the check that a Unix socket file is a socket before its removal
- a random delay before a reconnect of `Peer`
- the epoch in `welcome`
- a hub that refuses to be active when it cannot read the saved data
- the heartbeat of the hub, and the supervisor (R3, R4)
