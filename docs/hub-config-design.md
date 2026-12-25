# The configuration file of `yhub`, and the end of the start

Status: step 1 is built (`--config`). The other steps are not built.

## Intent

The hub does not know which programs will connect. So it cannot tell when the start of the
system is complete, and today a timer guesses it ([owner-load-design.md](owner-load-design.md),
"The saved configuration"). An operator knows the programs. With a list of them in a file, the hub
tells the end of the start as a fact.

The file also holds the settings that are options of the command line today.

The hub reads the file and never writes it. The data of the datastores is not in it: see
[storage-peer-design.md](storage-peer-design.md).

## Approaches

| | Approach | Result |
|---|---|---|
| A | a timer after the last load, as today | A slow program comes after the end. A fast system waits for no reason. |
| B | the hub saves the list of the owners that it saw (`owners.yaml`, as today) | The first start has no list. A program that is gone stays in the list until someone removes it. |
| **C** | an operator writes the list in a file | The first start is as each later one. The operator changes the list with the programs of the system. |

The owner proposed C on 2026-12-25.

## The file

```yaml
# yhub --config /etc/ydb/yhub.yaml
listen: [unix:///run/ydb.sock]
yang_path: [/usr/share/yang]
schemas:
  device: [net.yang]
datastores:
  running: {schema: device}
owners:
  - {group: netd, datastore: running, paths: [/if, /vlan, /lag]}
  - {group: ospfd, datastore: running, paths: [/ospf]}
storage: {running: store}
ready_timeout: 30000
```

- Each option of `yhub` has a key: its long name with `_` for `-`. `--schema` has the key
  `schemas`, and `--datastore` has the key `datastores`. A datastore has the same keys as the option.
- `persist_thread` is `off`, `wait` or `nowait`, `daemon` is `true` or `false`, and `verbose` is a
  number.
- An option of the command line replaces the whole key of the file. Example: one `--listen`
  replaces the list `listen`.
- A relative path of a file starts at the directory of the configuration file.
- The hub does not start if the file has an unknown key, a value of a wrong type, a datastore
  in `owners` or `storage` that does not exist, or a path that is not valid.
- `HubOptions` gets the fields of the owners and of the storage peer. So a program that contains a hub has the same function
  without a file.
- The hub reads the file at its start only.

## The list of the owners

An entry has a `group`, a `datastore` and `paths`. It says that a program of this group
will register these paths as an owner.

- The paths are necessary. A program can make more than one registration. With the name of
  the group only, the hub cannot tell if `/if` is the last one.
- An entry is complete when each of its paths has a first load that the hub took, from the
  active peer of that group. The path of the registration is the same path or a path
  above it.
- From the start of the hub, each path of the list has the state of the path of a lost owner:
  a change of configuration at it fails with `owner_lost` until its load. So the list does
  the work of `owners.yaml`.
- The list gives no permission. An owner that is not in the list registers and loads as
  today. The hub does not wait for it.

## The end of the start (`ready`)

Each datastore becomes ready one time in a run of the hub. It is ready when

- each entry of `owners` for this datastore is complete, and
- the peer that `storage` names for this datastore has its registration with `loads`
  ([storage-peer-design.md](storage-peer-design.md)).

A datastore without an entry and without `storage` is ready at the start.

If this does not occur in `ready_timeout` after the start, the datastore is ready with a
list of what is missing. The hub writes the list to its log. The path of a missing owner stays
closed until that owner loads.

Until a datastore is ready:

- a `get` works, and an owner loads and writes its own data,
- each other change of configuration fails with the new error `not_ready`. It covers
  the paths without an owner too. Without this rule, a client can change `/ntp` before the
  storage peer connects, and the saved value then replaces the change.

After it is ready, the loss of an owner does not change that. The rule for a lost owner
applies ([owner-load-design.md](owner-load-design.md), "A lost owner").

## Example

```text
0.0 s  yhub starts. /if, /vlan, /lag and /ospf are closed.
0.4 s  store connects.
0.9 s  netd registers three paths and loads them. Its entry is complete.
1.1 s  a client changes /ntp            -> not_ready
1.6 s  ospfd registers /ospf and loads. Its entry is complete.
       running is ready                 -> notice `ready` to store
1.7 s  store puts in the saved configuration as one change.
```

If `ospfd` does not start, `running` is ready at 30 s with `missing: [ospfd /ospf]`. The
configuration of `netd` goes in, and `/ospf` stays closed.

## The steps

1. `--config`, with the keys of the options that exist.
2. `owners`, the closed paths from the start, `ready_timeout`, `ready` and `not_ready`.
3. `storage`, with the steps of [storage-peer-design.md](storage-peer-design.md).

## Tests

- each key, and an option that replaces a key. An unknown key, a wrong type and an unknown
  datastore stop the start
- a path of the list is closed before its owner connects, and open after its load
- one group with two registrations: the entry is complete after the second load
- a load of another group, a load that failed and a peer that waits do not complete an
  entry
- a change at a path without an owner: `not_ready`, and `ok` after the end of the start
- the timeout: ready with the missing entries, and the path of a missing owner stays closed
- no `owners` and no `storage`: ready at the start

## Remaining work

Steps 2 and 3 are open.

For the owner to decide:

- C1: `not_ready` for a change at a path without an owner. The proposal refuses it. The other
  choice is to accept it, and to lose it if the saved configuration has another value.
- C2: the value 30000 of `ready_timeout`.

Not in this design:

- to read the file again without a new start of the hub
- a request that asks if a datastore is ready, for a program such as `netconfd` that wants to
  accept sessions only then. `ready` goes only to a registration with `loads` now.
