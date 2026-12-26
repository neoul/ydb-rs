# Documents of ydb-rs

This is the index. Each topic has one document. The rules for documents are in
[AGENTS.md](../AGENTS.md).

## Guides

| Document | Content |
|---|---|
| [guides/commands.md](guides/commands.md) | short examples of `ydb`, `yhub`, `ypeer` and `yyang`, with a load test of the BBF modules |

## The system

| Document | Content |
|---|---|
| [introduction.ko.md](introduction.ko.md) | the Korean introduction of the whole stack, the same in the three repositories |
| [datastores.md](datastores.md) | the datastores of the hub, their settings, and the map of the protocol operations |
| [crates-design.md](crates-design.md) | the layers inside the `ydb` crate and the steps to split it |
| [errors.md](errors.md) | **the one source for errors:** layers, fields, codes, tags, `rpc-error` |

## IPC and the hub

| Document | Content |
|---|---|
| [register-design.md](register-design.md) | `register`: why one operation with roles says what a peer does at a path, and the parts that are not built |
| [executor-design.md](executor-design.md) | the configuration executor: rules from data changes to CLI commands (proposal) |
| [yang-library-design.md](yang-library-design.md) | the operations `get_library` and `get_module`: the YANG modules of the hub for a protocol daemon |
| [ipc-design.md](ipc-design.md) | the hub, owners and subscribers, the wire messages, the settings of `yhub` |
| [ipc-layers-design.md](ipc-layers-design.md) | the split into messages and operations |
| [nonblocking-design.md](nonblocking-design.md) | requests of a peer that do not block, and use by many threads |
| [local-data-design.md](local-data-design.md) | the current values that a peer keeps and reads itself |
| [write-ownership-design.md](write-ownership-design.md) | a write that changes only the data of its owner, with another owner below its path |
| [write-rule-design.md](write-rule-design.md) | the registrations decide who writes a node: one group of owners for one path, in place of a setting of the datastore (step 1 built) |
| [leaf-list-design.md](leaf-list-design.md) | the values of a leaf-list: unique in configuration, more than one time in state, and a write at one value |
| [owner-load-design.md](owner-load-design.md) | the hub asks an owner for its data (`get`) at each connection, and a lost owner closes its path |
| [owner-edit-design.md](owner-edit-design.md) | an owner writes the configuration at its own paths: a setting of the hub chooses if the other owners are asked, and a `commit` fails after its target changed (the rule for `commit` is not built) |
| [node-metadata-design.md](node-metadata-design.md) | the time of the last change of a node, and the owner that is responsible for it (design) |
| [reconnect-design.md](reconnect-design.md) | a peer that connects again and restores its registrations and data |
| [pull-read-design.md](pull-read-design.md) | a `get` that asks the owner of the path for fresh data first, with a guard against repeated requests |
| [callback-design.md](callback-design.md) | a function of the program that a peer calls for each event of a request, for loops such as the thread library of Zebra |
| [hub-threads-design.md](hub-threads-design.md) | options that move the sockets, the YAML and the saving of the hub to other threads (in work), and the measurements of the hub |
| [peer-schema-design.md](peer-schema-design.md) | the part of a schema that the hub sends to a peer for its local data |
| [event-loop.md](event-loop.md) | how an application connects a peer to its event loop, with requests that do not block |
| [ffi-design.md](ffi-design.md) | `libydbx`: the C ABI of a peer, and the plan for C++, Python, Go and TypeScript |
| [lock-design.md](lock-design.md) | the lock of a datastore |
| [transaction-design.md](transaction-design.md) | a change of configuration and its owners: what the hub does for one `edit` or `commit`, and why `check` and `apply` have the old and the new content of the path |
| [candidate-design.md](candidate-design.md) | `candidate`, `commit`, `discard` and `validate` in the hub |
| [schema-datastore-design.md](schema-datastore-design.md) | the YANG schema of a hub datastore |
| [call-event-design.md](call-event-design.md) | the schema checks of `call` and `event` |
| [hub-config-design.md](hub-config-design.md) | the configuration file of `yhub`, the list of the owners that the hub waits for, and the end of the start (in work) |
| [storage-peer-design.md](storage-peer-design.md) | one peer saves the configuration and puts it back, in place of the files of the hub. The settings for the source and for the time of a save are a design. |
| [redundancy-design.md](redundancy-design.md) | an active hub and standby hubs in the protocol daemons, the failover, and a supervisor without systemd (proposal) |
| [datastore-pair-design.md](datastore-pair-design.md) | one datastore or two for configuration and state |

## Data and YANG

| Document | Content |
|---|---|
| [yang-datastore-design.md](yang-datastore-design.md) | the store for YANG data (`Yangdb`) |
| [yangdb-apply-design.md](yangdb-apply-design.md) | the edit operations for NETCONF and gNMI |
| [edit-tree-design.md](edit-tree-design.md) | the NETCONF `<config>` with `operation` attributes: the edit tree and its list of `Edit` |
| [xpath-design.md](xpath-design.md) | XPath for `when` and `must`, and its cost |
| [path-expressions.md](path-expressions.md) | how NETCONF, RESTCONF, gNMI and ydb-rs name a node |
| [protocol-mapping.md](https://github.com/neoul/ydb-netconf/blob/main/docs/protocol-mapping.md) (in ydb-netconf) | NETCONF messages and the hub messages for them |
| [yyang-design.md](yyang-design.md) | the command `yyang`: check YANG modules and show them as a tree |

## Background

| Document | Content |
|---|---|
| [yang-1.0-vs-1.1.md](yang-1.0-vs-1.1.md) | the changes of YANG 1.1 and what ydb-rs does |
| [yang-standards.md](yang-standards.md) | the list of YANG standards |
| [original-libydb.md](original-libydb.md) | what the code of the original libydb does |
| [standards/README.md](standards/README.md) | the copies of the RFCs and other standards |
| [yang/README.md](yang/README.md) | the copies of YANG modules |

The documents about the whole stack are in ydb-stack: see its
[index](https://github.com/neoul/ydb-stack/blob/main/docs/README.md).

## Remaining work

- O1: the older files in `docs/` are not yet in Simplified Technical English (AGENTS.md
  rule). Convert each file when someone next edits it.
- O2: `Peer` gives `fd` as a `RawFd` and does not implement `AsFd`. tokio needs `unsafe` code for
  it ([event-loop.md](event-loop.md)).
