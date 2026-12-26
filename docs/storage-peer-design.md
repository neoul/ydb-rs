# A peer saves the configuration

Status: built.

## Intent

The data of the hub is not its own. At a connection, the owner is the source of its data. If the hub
saved that data, its files were a second source at each start, and the two sources met at the first
load.

The owner decided the direction on 2026-12-25: the hub does not save data. One peer saves the
configuration and puts it back as a client does. The owners stay the source, and they get
`check` and `apply`.

Goals:

- The hub has no files.
- One program saves, also with more than one protocol daemon.
- A value that a client set comes back after a restart of an owner, of the hub, of the storage
  peer, or of all of them.

Not a goal: to save the state of a datastore with a schema. Its owner gives it at each load.

## Approaches

| | Approach | Result |
|---|---|---|
| A | the hub saves | two sources for one node |
| B | each protocol daemon saves (`netconfd`, `gnmid`, `restconfd`) | more than one file for one configuration. RESTCONF must update the startup configuration of the NETCONF server (RFC 8040 §1.4), so they need one store. |
| **C** | one storage peer, `ypeer storage` | one file and one program. A protocol daemon can contain the same code later. |

Another form of C makes the storage peer a part of each change with `check` and `apply`, as an
owner. Then `ok` means "on the disk". It does not fit: an owner gives its data at a load,
and the storage peer then is a second source again.

## The rule

The storage peer keeps the wanted configuration `W`. The file is a copy of `W`. The hub has
the configuration `R`.

| What occurs | What the storage peer does |
|---|---|
| a client or an owner changes `R` with an `edit` or a `commit` | `W` takes the change, and the file follows |
| a load of an owner changes `R` | `W` does not change |
| an owner loaded, or the datastore became ready | if `W` and `R` differ, one `edit` makes `R` the same as `W` |

One rule covers the start of the system and the restart of one owner. No timer is necessary.

```text
netd  -> hub     load: mtu 1500
hub   -> store   change /if/e0/mtu 1500, load      W stays 9000
hub   -> store   loaded [/if, /vlan, /lag]
store -> hub     edit mtu 9000
hub   -> netd    apply 1500 -> 9000                ok
client -> hub    edit mtu 8000                     netd applies it
hub   -> store   change /if/e0/mtu 8000            W and the file: 8000
```

Before the datastore is ready ([hub-config-design.md](hub-config-design.md)), the storage peer
sends no `edit`. Then it puts in all the configuration as one change. So a `/vlan` that refers
to a port of `/if` finds it.

### An owner that the file does not know

A new program loads its default values, and `W` has nothing there. The rule above removes these
values. So the file has the list of the owner paths that it knows.

- When a path that is not in the list loads, `W` takes the configuration of the load. Where
  `W` has a value already, its value stays. Then the path goes into the list.
- This occurs at the notice `owner_loaded`, before any client can change the path. So `W` is complete
  from the first load.

### A change that comes at the same time

The storage peer reads `R` with `get` and gets its version. It sends the `edit` with
`if_version` ([ipc-design.md](ipc-design.md), "Versions"). If a client changed the datastore in
that time, the hub answers `version_mismatch`. The storage peer first handles the change of the
client, which goes into `W`, and compares again.

### A change that is refused

If the hub refuses the `edit`, nothing of it goes in. Then the storage peer sends one `edit` for
the paths of each owner, and one for the rest (owner, 2026-12-25). So one bad value of `ospfd`
does not keep `netd` from its configuration. A part that refers to a refused part is refused too.

For a part that is refused, the datastore keeps the data of the load. `W` and the file keep
their values, and the storage peer writes a warning. It tries again after the next load of an
owner. A later change of a client at these paths goes into `W` as each change does.

`W` and `R` can differ then, so a change goes into `W` by names and keys only. In two cases `W`
takes the whole node of the hub, and the other refused values stay:

- The node has another shape in the hub. Example: `W` has a sequence, and the hub has a mapping.
  A list in the order of its keys is another shape too, if the change brings the order of a user.
- The node is a sequence without keys. It has positions only, and position 2 of `W` can be
  another value than position 2 of `R`.

A saved node that the schema does not have any more is a refusal too, with the same warning.

### A new connection of the storage peer

| The run of the hub | What the storage peer does |
|---|---|
| another run than the run in the file | the hub lost its data. `W` stays, and the rule for `ready` applies. |
| the same run | `W` takes `R`, but `W` stays in three places: the paths of an owner that loaded after the last save, the paths of an owner that is away, and the paths in `differs`. |
| there is no file | `W` takes `R` |

The file has the time of the load that the hub had for each owner path (`loaded_ms`), and the paths
where the hub did not have the value of `W` (`differs`). So the storage peer compares the times of
the hub only with each other, and its own clock is not used.

It writes no file before `ready`, because only then it knows which side is right. When the
connection ends after `ready`, it writes the changes that came before the end. If that write
fails, it tries again without the hub.

If the hub does not answer the registration in time, the peer makes a new connection. A refusal
of the registration is final, and the peer stops.

## What the hub gets

`register` with the role `subscriber` has two fields. Without them, a subscriber gets the
changes only, and no `cause`.

| Field | Meaning |
|---|---|
| `loads: true` | a change has its `cause`, and the notices `owner_loaded` and `ready` come |
| `content: config` | only configuration comes. A new value of state wakes nobody. Without a schema, all data comes. |

| `cause` of a change | Meaning | `W` takes it |
|---|---|---|
| not there | a request of a peer, or the data of an owner at a read | yes |
| `load` | the first data of an owner after it registered | no |
| `lost` | the data went away with its owner (`on_lost: remove`) | no |

```yaml
type: notify
reg: 3
kind: owner_loaded
datastore: running
paths: [/if, /vlan, /lag]
time_ms: 1798194126000   # the clock of the hub at the load

type: notify
reg: 3
kind: ready
datastore: running
run: 7f3a91c2            # a new random value at each start of the hub
missing: [{name: ospfd, path: /ospf}]   # not there if nothing is missing
```

- A write of state can make a list entry. Its keys are configuration (RFC 7950 §7.8.2), so a
  subscriber with `content: config` gets the entry with its keys.
- With `content: config`, each name in a value has the form that the paths have: with its module
  at the first level and where the module changes (`/d:if`, RFC 7951 §4). So the subscriber can
  compare a value with a path without the schema.
- With `content: config`, a change in a list that a user orders comes at the path of the list. Its
  tag tells the order, and the subscriber knows it from the first entry.
- With `content: config`, no change has a position. A position has a meaning only in the list as it
  was at that time. So a change at a position (`/dns[0]`, `/a[-1]`) comes as a delete of the list
  and a merge of all of it, as it is after the change. A write that replaces a value of a
  leaf-list comes in the same way. If the hub still has a stale mark of the list, `stale` comes
  after the change. In a mapping, `[0]` is the name of a member, so that path stays.
- With `loads: true`, one `edit` is one change. Each `change` of the edit but the last has
  `more: true`, also a delete. The storage peer takes the change after the last one. So a hub
  that ends between the delete and the merge of a `replace` leaves no half of it in the file.
- `owner_loaded` comes after the changes of that load.
- A new registration gets the content first, then `owner_loaded` for each owner that loaded
  before, then `ready` if the datastore is ready.

## The command

```sh
ypeer storage -D running /var/ydb/running.yaml
```

- The name of the peer is `store`, or the value of `--name`. `storage` in the file of the hub has
  this name.
- The peer holds a lock on `running.yaml.lock`, so two storage peers cannot write one file.
- The peer writes `running.yaml.new`, calls `fsync`, renames it and calls `fsync` on the
  directory. Changes that come during a write go into the next write together. So no
  log is necessary.
- A new file has the mode 0600, because a configuration can have secrets. A file that was there
  keeps its owner and its mode. If the peer cannot keep the owner, the mode is 0600.
- If a write fails, the peer writes an error to stderr, keeps `W` and tries again after 500 ms.
- If the file is not valid, the peer stops with an error and does not touch the file.
- A datastore without a schema is saved too, with all its data (below).

### A datastore without a schema

All the data of such a datastore is configuration for the hub
([ipc-design.md](ipc-design.md), "Versions"). So the storage peer saves all of it and puts all of
it back, with the same rule. `content: config` then gives all the data.

If an owner writes a counter there, the counter is saved as each other value. Example: `netd` writes
`rx: 100` and starts again with `rx: 0`. The storage peer sends `rx: 100`, and `netd` gets it in
`apply`. A program that does not want this keeps its state in another datastore, or the
datastore gets a schema.

### The file

The file has two YAML documents. The first is for the peer. The second is the configuration,
and an operator can read it. A list has its tag, so the peer knows its keys without the schema:

```yaml
datastore: running
run: 7f3a91c2
owners:
  - path: /if
    loaded_ms: 1798194126000
differs: []
...
%TAG !ydb! tag:github.com/neoul/ydb-rs/
---
d:if:
  port: !ydb!list:name
    - name: e0
      mtu: 9000
```

## Settings for the source and for the time of a save

Status: design (owner, 2026-12-26). Not built. The sections above tell the storage peer as it
is: the file is the source, and each change is saved.

Why: some programs get their configuration from their own CLI and keep it themselves. For
them the file is not the source. If the storage peer puts the saved value back after such a
program loaded, a value that an operator set at the CLI goes away
([owner-edit-design.md](owner-edit-design.md)). And a device usually saves its configuration
only when the operator asks for it.

```sh
ypeer storage -D running /var/ydb/running.yaml \
    --no-restore            # the file is not the source
    --save request          # auto (the default) or request
    --interval 5000         # with auto: one write of the file in 5 s at the most
    --journal               # with auto: each change goes to a log at once
    --journal-max 1048576   # the size of the log that starts a write of the file
```

The three settings do not depend on each other, but `--interval` and `--journal` are for
`--save auto` only. With `--save request` the peer refuses them at its start.

### The file is not the source (`--no-restore`)

The setting is for the whole storage peer (owner, 2026-12-26).

- The storage peer sends no `edit` to the hub.
- `W` takes each change of `R`, also the change of a load. So `W` is a copy of `R`, and the
  file is a record of it.
- The list of the owner paths and `differs` are not used.
- At a new connection, `W` takes `R`. The peer writes no file before `ready`, as now. So the
  empty content of a hub that started again does not replace the file before the programs
  loaded.

### A save at a request (`--save request`)

- `W` follows `R` by the rule, as now. The file changes only at a request.
- After the load of one program, the storage peer puts back `W`. This is the configuration
  of now, with the changes that are not saved. The hub did not stop, so `running` stays.
- After a start of the system, `W` comes from the file. So the changes that were not saved
  are gone. This is the startup configuration of RFC 6241 §8.7.
- The request is the new operation `save` of the hub. The hub keeps no data. It sends the
  request to the storage peer that `storage` names for the datastore
  ([hub-config-design.md](hub-config-design.md)), as it sends a `get` to an owner. The reply
  `ok` comes when the file is on the disk.

```yaml
type: request
id: 9
op: save
datastore: running
```

| Case | Result |
|---|---|
| the storage peer wrote the file | `ok` |
| `storage` names no peer for the datastore, or that peer is away | `no_owner` (my call) |
| the write fails | the error of the storage peer, with its message |
| the storage peer has `--save auto` | `ok` after it wrote what it has |

`Peer::save(datastore)`, the functions of the packages and `ypeer save` send it. `netconfd` can
then tell `:startup`, and `<copy-config>` from `running` to `startup` is a `save` (§8.7.1).

How the request comes to the storage peer:

| | Approach | Result |
|---|---|---|
| A | a `call` at a path of the storage peer | With a schema, the path of a `call` must be an `rpc` of the schema ([call-event-design.md](call-event-design.md)). So each schema needs a module of ydb. |
| B | a signal to the process | Only a program on the same host can ask. It gets no result. |
| **C (my call)** | an operation of the hub that goes to the storage peer | No schema is necessary. The hub knows the storage peer from `storage`. |

### One write in a time (`--interval MS`)

Now each change starts a write of the whole file. With `--interval`, the peer waits until
`MS` passed after the last write. The changes of that time go into one write.

- The default is 0: each change, as now.
- When the peer stops or its connection ends, it writes what it has.
- If the power fails, the changes since the last write are lost.

### A log of the changes (`--journal`)

- The log is the file `running.yaml.log`. For each change of `W`, the peer adds one record
  and calls `fsync`. A record is one YAML document: its number, the kind (`merge` or
  `delete`), the path and the value with its tags. A change of the part for the peer (the
  owner paths, `differs`) is a record too.
- The peer writes the whole file, and then makes the log empty, when the log is larger than
  `--journal-max` (default 1 MiB) or when `--interval` passed.
- The first document of the file has the number of the last record that it includes. At
  its start, the peer reads the file and applies the records with a higher number, in their
  order. So a stop between the write of the file and the empty log changes nothing.
- A last record that is not complete is not used. The peer writes a warning.
- If the power fails, the change whose record was not on the disk is lost.

### The order of the work

1. `--no-restore`.
2. `--save request` with the operation `save`.
3. `--interval`.
4. `--journal`. First measure the cost of a write of a large file, to see what the log gives.

## Limits of this way

- `ok` for an `edit` means that the owners applied it. It does not mean that it is on the
  disk. If the power fails before the write ends, the last changes are lost.
- While the storage peer does not run, a client can change the configuration, and nothing saves
  it (owner, 2026-12-25). The peer saves it at its next connection if the hub still runs.

## NETCONF and RESTCONF

- If a server has the capability `:startup`, a change of the running configuration does not go to
  the startup configuration without `<copy-config>` (RFC 6241 §8.7.1). A storage peer that saves
  each change does not fit that. So with it a NETCONF server does not tell `:startup`.
- RFC 8040 §1.4 tells a RESTCONF server to update the startup configuration after each edit,
  if the NETCONF server has `:startup`. Then the RESTCONF server asks for a save.
- Both need a mode in which the storage peer saves only at a request. Its design is in
  "Settings for the source and for the time of a save". It is not built.

## Tests

- each row of the table in "The rule", with a real owner
- all programs start again: the client value comes back, and the owner gets one `apply`
- only the owner starts again, only the hub, only the storage peer
- a new owner keeps its default values. A client that changes `e0` right after the first load
  does not remove `e1`
- a list entry that a client removed does not come back after a restart of its owner
- a client changes a node during the restore: the value of the client stays
- an owner refuses the restore: the parts of the other owners go in, the file does not change,
  and the next load tries again
- with a schema, state is not in the file, and a change of state writes no file
- after many changes in random order, with each form of a path, a new hub gets the same content
- without a schema, all data comes back after a restart, with the tags of its lists
- a file that is not valid, a file in use, a write that fails

## Remaining work

Known limits:

- For each change at a position, the hub copies all of the list. In a long list, one edit with many
  positions is slow. The hub makes the copy also if no subscriber has `content: config`.
- An entry of a sequence without keys must fit in one message, because the hub cannot send it in
  parts. If it does not fit, the hub closes the connection, and the storage peer saves nothing
  more of that datastore.
- If an owner loads and a client changes the same path while the storage peer is away, the value
  of the file wins at that path, and the change of the client is lost.
- An owner that called `unregister` is away for the storage peer. A change of a client at its path is
  lost too, if the storage peer was away at that time.
- A difference that contains the paths of more than one owner goes into the part of no owner.
- The restore of one part is one `edit`, so it must fit in one message (`max_frame`, 16 MiB by
  default). The hub sends a larger content in parts, so the file has it, but a restore of it
  fails. The peer writes a warning when the file is larger than one message. More than one
  `edit` for one part is not a solution, because the first ones stay if a later one fails.
- One write has the whole file. The cost for a large datastore is not measured.
- Not built: the settings of "Settings for the source and for the time of a save".
- `--no-restore` is for the whole storage peer. A system with programs of the two kinds needs it
  for each path.
- With `--save request`, a client cannot read the saved configuration through the hub. NETCONF
  has `<get-config>` with the source `startup` for that.
- Not read for the settings: RFC 6241 §8.7 other than §8.7.1.
- Not designed: more than one saved version.
