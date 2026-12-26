# Changelog

All notable changes to ydb-rs. The format follows [Keep a Changelog](https://keepachangelog.com/);
there are no releases yet (`Cargo.toml` is `0.1.0`), so everything is under "Unreleased".
Entries name the RFC section a change follows. Gaps and approximations are not listed here:
they are in "Remaining work" of `docs/*-design.md` and in the README
"미완료 항목".

## Unreleased

### Added

- The hub has the setting `owner_edit` for an `edit` of an owner at its own paths that has
  configuration: `yhub --owner-edit accept|ask`, the key `owner_edit` of the configuration
  file and `HubOptions::owner_edit`. With `accept` (the default), the hub takes the change at
  once with the check of the names, the types and the keys, and the other owners of the
  nodes get it as an `apply`. With `ask`, the other owners get `check` and `apply`, and the
  hub makes the full check (docs/owner-edit-design.md).
- A `reply` with `ok` can have the list `warnings`. With `accept`, it has what the full
  check found. `Peer::warnings` and the field `warnings` of `Incoming::Reply` give them, and
  `ypeer` writes each as a line `ypeer: warning: ...`.
- An owner above a node makes a push at the node, also if a more exact owner has it, with
  a schema and without one. Before, without a schema, the more exact owner examined such
  an `edit` and could refuse it.
- With `accept`, a push while the owners apply another change gets `ok` with the warning
  `in_use`. When that change ends, the hub sends the owner a `get` for the paths of the
  push.
- A `replace` of an owner at its own path is a push, also with a payload of state only or
  an empty payload: it takes configuration away.
- `ypeer --owner merge`, `delete` and `remove` end with an error if the hub answers with
  the warning `in_use`: the hub did not take the data.

### Changed

- Names that did not tell the task have new names. The former names are gone.
  - `ydb --delete` is `ydb --remove`: a path without a node is not an error, as in
    `ypeer remove`. `ydb -s, --summary` is `ydb -d, --dump`: it prints the whole tree.
  - `ypeer store FILE` is `ypeer storage FILE`, and `ypeer find` is `ypeer peers`.
  - The C type `ydbx_change` is `ydbx_edit_entry`. The fields `changes` and `change_count`
    of `ydbx_request` are `edits` and `edit_count`. The type `Change` of C++, Python, Go
    and Node is `Edit`, and the field or argument `changes` of a request is `edits`.
  - The event of the result of a load is `Incoming::LoadResult`, `YDBX_EVENT_LOAD_RESULT`,
    `Kind::LoadResult`, `"load_result"` or `LoadResult`. It was `Loaded`, also when the hub
    refused the data. The notice on the connection keeps the name `loaded`.
  - `IncomingChange`, the request of a `check` or an `apply`, is `ChangeRequest`.
    `Incoming::Change` is the notice to a subscriber.
- The lock of another peer does not stop an `edit` of an owner with each entry at its own
  paths. Before, it stopped the configuration of the owner. This differs from RFC 6241 §7.5
  (docs/lock-design.md).
- A `commit` fails with `version_mismatch` if its target changed after the first change of
  the candidate. Before, it put the values of the candidate over the change. The client sends
  `discard` and makes its changes again (docs/candidate-design.md).
- In a datastore without a schema, each other owner with a path at the node of a write of
  its owner, or above it, gets the change: an `apply` with `accept`, `check` and `apply`
  with `ask`. Before, the hub asked no owner.
- An error reply has its fields in the list `errors`, not beside `id`. The notice `loaded` has
  the lists `errors` and `warnings`, and an entry of each has the fields of an error (RFC 6241
  §4.3, docs/errors.md). `Incoming::LoadResult` gives each as an `ErrorEntry`, with the path of the
  node.
- A write cannot change a value of a leaf-list of the configuration (`/dns[1]` or `/dns[.=x]` with
  another value): the error is `invalid-value`. Remove the old value and add the new one
  (RFC 7950 §7.7.9, docs/leaf-list-design.md). A `replace` at a value keeps its place.
- A leaf-list of state in a YANG 1.1 module keeps a value that is there more than one time
  (RFC 7950 §7.7). Its tag is `!ydb!multi-leaf-list`. `Schema::LeafList` has the field
  `repeats`, and `SKind::LeafList` has `yang_1_1`.
- `validate()` tells a value that is two times in a leaf-list of the configuration.
- The hub refuses a member name that is empty, has a control character or has a space at its
  end, and a name of a list key that no path can have (docs/ipc-design.md, "Paths").
- The hub changes only what differs when an owner gives its data (docs/owner-load-design.md).
  A subscriber gets one change for one leaf. Before, it got a delete of the whole path and
  the new data.
- **One request `get` asks an owner for its data** (docs/owner-load-design.md,
  docs/pull-read-design.md), ABI 17. It replaces the requests `load` and `refresh` of the
  hub. The owner puts the data of now in the reply, as one tree from the root. With
  `initial: true`, the hub asks after `register`. Without it, another peer reads the path of
  an owner with `refresh_ms`. Both take the configuration and the state. `handles` has only
  `call` and `check`, and `refresh_ms: 0` is `bad_value`. An owner that wrote its fresh data
  with an edit and sent an empty reply now deletes that data: it must send the data.
  - Rust: `Incoming::Get` with `IncomingGet`, `Peer::respond_get` and
    `Peer::respond_get_error`. `RegistrationSummary` has `refresh`. Removed:
    `Incoming::Load`, `Incoming::Refresh`, `Handle::Refresh`.
  - C: `YDBX_EVENT_GET` in place of `YDBX_EVENT_LOAD` and `YDBX_EVENT_REFRESH`. `ydbx_event`
    has `initial`, `paths` and `path_count`, and `ydbx_registration_summary` has
    `refresh_ms`. `YDBX_HANDLE_REFRESH` is gone, and `YDBX_HANDLE_CHECK` is 2.
  - C++, Python, Go and Node: the kind `Get` or `"get"` in place of the two kinds, `initial`
    and `paths` of an event, and the refresh time in the list of the peers. The handle
    `refresh` is gone.
- **`ypeer own PATH...`** replaces `ypeer serve`, `ypeer provide` and `ypeer apply`. It owns
  each path. `--get`, `--check` and `--apply` give a command for each request, `--refresh MS`
  lets a read run the command of `--get`, and `--reply YAML` answers the calls. The commands
  get the paths in `YDB_PATHS`, and `YDB_INITIAL` is `1` for the first `get`. The output of
  `--get` is one tree from the root.
- `ypeer peers` prints `refresh_ms=N` for an owner that a read asks.
- The error of a write to a state node without an owner is now `no owner has this path`.
- The examples have the names `owner` and `subscriber`, not `provider` and `consumer`.
- **Each owner answers `load` and `apply`** (docs/owner-load-design.md), ABI 16. `handles`
  of `register` names only `call`, `refresh` and `check`. An entry `apply` or `load` is the
  session error `bad_request`. Each owner registration gets `load` after `register`, and
  its paths are closed for the other peers (`owner_lost`) until the hub has the answer.
  Each owner gets `apply` for a change of another peer at its paths, also an owner that
  names only `check`. An owner that ends without `unregister` keeps its paths closed.
  Removed: `Handle::Apply`, `Handle::Load`, `YDBX_HANDLE_APPLY`, `YDBX_HANDLE_LOAD`,
  `handle_apply`, `handle_load`, `HandleApply`, `HandleLoad`, and the entries `"apply"` and
  `"load"` of `handles` in Python and Node.
- **A datastore without a schema: the writer decides** (docs/owner-load-design.md). A write
  of an owner at its path is its data. A write of another peer at the path of an owner
  goes to the owner as `check` and `apply`. Before, such a write was `not_owner` if no
  owner of the path had `check` or `apply`. The option `ignore` of an edit drops nothing
  there now.
- **A peer that connects again writes no data** (docs/reconnect-design.md). The hub asks
  each owner registration with `load`. The `load` event after a reconnect has the data
  that the peer held at the paths (`IncomingCall::payload`, `yaml` of `YDBX_EVENT_LOAD`),
  and the program answers with it or with its own data. Removed: `RestorePart`, the member
  `part` of `RestoreFailure` and of `ydbx_restore_failure`, `ydbx_restore_part`. A restore
  failure is a registration that the hub refused.
- The reply to a `load` can have the tag of a list (`!ydb!list:key`, `!ydb!leaf-list`).
  A `load` with the data that the hub has changes nothing, and no subscriber gets a
  change.
- `ypeer serve`, `ypeer provide` and `ypeer apply` answer each `load`: with the output of
  `--load COMMAND`, and without the option with the data of the hub (`provide`: no data).
  `serve` and `provide` answer each `check` and `apply` with `ok`. `ypeer merge --owner`
  ends its registration with `unregister`.
- **A peer that connects again tells if its state is not restored** (docs/reconnect-design.md),
  ABI 14. `Incoming::Connected` comes only if each restore request has the reply `ok`. If
  the hub refuses a registration or the data of an owner registration, the program gets
  `Incoming::RestoreFailed` with the list of the failures (`RestoreFailure`: `part`, `reg`,
  `datastore`, `path`, `code`, `message`) and no `Connected`. The connection works then.
  Before, the program got `Connected` and an `Error` event for each refusal. C:
  `YDBX_EVENT_RESTORE_FAILED`, `ydbx_restore_failure`, and `failures` and `failure_count`
  of `ydbx_event`. C++: `Kind::RestoreFailed`, `Event::failures`. Python: `"restore_failed"`,
  `Event.failures`. Go: `RestoreFailed`, `Event.Failures`. Node: `"restore_failed"`,
  `failures`.
- **`check` and `apply` have `changes`, the list of differences** (docs/transaction-design.md),
  ABI 13. `changes` replaces `contents`. Each entry has `op`, `path`, `old` and `new` for one
  leaf, one value of a leaf-list, one list entry or one container with presence. The hub
  makes the list. An `apply` that takes a change back has `back: true` and the list the other
  way. `ChangeRequest` has `changes` and `back`, and no `contents`. `Peer::trees` gives the
  data of the paths of the registration before and after the change, as two trees from the
  root (`ChangeTrees`), from the data that the owner keeps. It is `invalid` without that
  data, and after the answer. In `libydbx`, `ydbx_event` has `back` and no `contents`, and
  `ydbx_change_trees` gives `ydbx_trees`. C++: `Event::back`, `Peer::trees`. Python:
  `Event.back`, `Peer.trees`. Go: `Event.Back`, `Peer.Trees`. Node: `back`, `trees`. The
  input of the command of `ypeer apply` is a YAML list with `op`, `path`, `old` and `new`.
- **A change is faster for an owner with a pattern** (docs/transaction-design.md). In the
  test with a list of 1 000 entries, 20 owners and one owner of each entry of the list, a
  change of one leaf takes 5 ms. Before, it took 772 ms. The hub compares the tree before
  and after the change at the paths that the change touched. A `commit` checks the change
  with the schema one time, and so does an `edit` without the data of another owner below
  its paths.
- **An edit of a datastore with a candidate is faster** (docs/candidate-design.md). A
  candidate without changes gets what the edit changed. Before, the hub compared all the
  content of the two datastores after each edit. With 10 000 entries of a list, one edit
  takes 66 ms. Before, it took more than 850 ms.
- **In a datastore without a schema, a mapping that comes or goes is one difference**
  (docs/transaction-design.md). The entry has the path of the mapping and its whole value,
  with or without members. Before, the entries were those of its leaves, and an owner got
  no request for a mapping without members.
- **A `change` has the tag `!ydb!presence`** (docs/local-data-design.md). The hub puts it on
  each container with presence in the content of now and in each `change` of a subscription
  with tags. `Peer` keeps it and gives a program no tag. So `Peer::trees` has a container
  with presence without members, and it does not have the rest of a removal.

- **An owner keeps the data of its paths** (docs/local-data-design.md). A registration with
  the role `owner` has `local` on by default: `Peer::read` and `ydbx_read` give the data of
  its paths, with what other peers wrote there. Before, only a subscriber kept data, and
  `local` with an owner was `invalid`. The reply to `register` comes when the data is in the
  peer. The list of peers shows such an owner as `subscriber,owner`. `local: false`,
  `YDBX_REG_NO_LOCAL` and `NoLocal` turn it off. `ypeer` keeps no data.

- **Each owner whose path has a node gets its change** (docs/write-rule-design.md). A change
  goes to each owner registration with `check` or `apply` whose path has a node that
  changes. Before, an owner above did not get the part of a more exact owner. Example: with
  an owner of `/sys` and an owner of `/sys/mtu`, a change of the MTU goes to the two, and
  the content for `/sys` has the MTU.
- **The order of `apply` is the opposite for a removal** (docs/write-rule-design.md). An
  owner that only removes nodes gets `apply` after the owners with a lower `priority`.
  Before, the higher `priority` was always first. A `priority` below 0 puts the owners that
  remove before the owners that write.
- **The hub takes a change back in the opposite order** (docs/transaction-design.md). The
  owners of the last step of `apply` get the request first, and the owners of the step
  before get it when these answered. Before, each owner got it at the same time.
- **Owners of more than one group have the same path** (docs/write-rule-design.md). Before,
  the second registration was `denied`. Each of them writes the state there, each one with
  `refresh` gets the request of a `get`, and `on_lost` is for the last one. With `call` in
  `handles`, the second registration of another group is `denied`: a `call` has one answer.
  In a datastore without a schema, the path is open for the other peers if one of its
  owners has `check` or `apply`.

### Added

- `ypeer storage FILE` and `Storage`: a peer that saves the configuration of a datastore, and puts it back
  after an owner loads its data and after the hub starts.
- `Registration::tags`: the YAML of a change has the tags of its lists.
- The configuration file of `yhub` names the owners that the hub waits for (`owners`), the peer that
  saves a datastore (`storage`), and the longest time of the start (`ready_timeout`). Until the start is
  complete, a change of configuration fails with the new error `not_ready`.
- `register` has `loads` and `content: config` for a subscriber: the cause of each change, the notices
  `owner_loaded` and `ready`, and no state.
- `yhub --config FILE` reads the settings from a YAML file. An option of the command line replaces
  the key of the file.
- `get` with `metadata: true` tells when each node changed and which peers own it
  (docs/node-metadata-design.md): `Peer::get_metadata`, `metadata` of `Request::Get` and of
  `Content`, and `ypeer get --metadata`. The times are for `Last-Modified` of a resource
  (RFC 8040 §3.5.1).
- **The hub asks an owner for its data with `load`** (docs/owner-load-design.md). An owner
  registration with `load` in `handles` gets the request `load` after the reply to
  `register`. The payload of its reply is one tree. It replaces the data of the datastore
  at the paths of the registration. The hub checks the names, the types and the keys, and
  it gives an error of the check of the whole datastore as a warning in the notice
  `loaded`. Each other owner with `apply` at a node that changed gets an `apply` with the
  differences.
- A change of configuration at the path of an owner with `load` fails with `owner_lost`
  before the first `load`, and after the connection of the owner ended without
  `unregister`. A peer of a group gets its `load` when
  it becomes active (`docs/owner-load-design.md`).
- `load` in `Peer`, libydbx and the four packages, ABI 15. An owner with the handle
  (`Handle::Load`, `YDBX_HANDLE_LOAD`, `handle_load`, `"load"`, `HandleLoad`) gets the
  request (`Incoming::Load`, `YDBX_EVENT_LOAD`, `Kind::Load`, `"load"`, `Load`) and answers
  with its data as one tree. The result comes as `Incoming::LoadResult`, `YDBX_EVENT_LOAD_RESULT`,
  `Kind::LoadResult`, `"load_result"` or `LoadResult`, with the error or the warnings. `ydbx_event` has
  the new members `warnings` and `warning_count` at its end. A peer that connects again
  does not write the data of an owner registration with `load`
  (`docs/owner-load-design.md`).
- `ypeer apply --load COMMAND`: the owner answers a `load` of the hub with the output of
  the command.
- **`check` and `apply` in a datastore without a schema** (docs/write-rule-design.md). An
  owner with `check` or `apply` in `handles` takes the changes of the other peers at its
  paths: each peer writes there, and the owner examines and applies the change. Before, the
  registration was `bad_value`, and only the owner wrote at its path. An owner without the
  two handles is the only writer of its paths, as before.

- **`get` gives the configuration or the state of a path** (docs/write-rule-design.md). It is for the
  `content` parameter of RFC 8040 §4.8.1 and for the `type` of a gNMI `Get` (§3.3.1). The request has the field `content`: `all`
  (default), `config` or `state`. `state` has the keys of the list entries too. `config` and
  `state` need a datastore with a schema, else `bad_value`. Rust: `Peer::get_nodes` and
  `Nodes`, and `content` in `Request::Get`. `ypeer get` has `--content`.

- **One path has the owners of one group only** (docs/write-rule-design.md). `register` takes
  `group`, a name. The peers with the same `group` are copies of one program. The hub answers
  `denied` to an owner registration at a path that a peer of another group owns. A peer
  without `group` is a group of its own. A longer or more exact path can have an owner of
  another group. `Registration::group` of `Peer` gives it. libydbx has `group` of
  `ydbx_registration`. C++ has `Registration::group`, Python `group=`, Go
  `Registration.Group` and Node `group`.

- **The list of peers has the registrations of each peer** (docs/ipc-design.md). `list_peers`
  gives `registrations` for each peer: `reg`, `datastore`, `paths`, `roles`, and for an owner
  `handles` and `priority`. `PeerSummary::registrations` of `Peer` has them as
  `RegistrationSummary`. libydbx has `ydbx_registration_summary`, and `registrations` and
  `registration_count` of `ydbx_peer_summary`. C++, Python, Go and Node have
  `RegistrationSummary` and `registrations` of a peer summary. `ypeer peers` prints one line
  for each registration below its peer.

- **An owner that examines or applies can name more than one path, and patterns**
  (docs/register-design.md). `register` takes `paths`, a list of paths, in place of `path`. A path
  of an owner with only `check` or `apply` in `handles` can have `*` and `[key=*]`. The hub
  sends such an owner only the nodes that its paths match and that change. With `call` in
  `handles`, it also gets a `call` at or below a node of its paths: the owner with the most
  exact path gets it. `**`, two paths that can match the same node, and a `refresh` handle
  are `bad_value`.
  `Registration::more_paths` of `Peer`, `more_paths` and `more_path_count` of
  `ydbx_registration`, `Registration::more_paths` in C++, `more_paths=` in Python,
  `Registration.MorePaths` in Go and `morePaths` in Node give the paths after the first one.
  `ypeer apply PATH... COMMAND` takes more than one path.

- **Python, Go and Node give the changes to examine and to apply** (docs/transaction-design.md).
  Python: `handles=["check", "apply"]`, the event kinds `"check"` and `"apply"`, `Event.old`,
  `Event.new`, `Event.changes` (a list of `Delta`), and `timeout=` of `Peer.edit` and
  `Peer.commit`. Go: `HandleCheck`, `HandleApply`, the kinds `Checked` and `Applied`, `Event.Old`,
  `Event.New`, `Event.HasOld`, `Event.HasNew`, `Event.Changes` (`[]Delta`), `Peer.EditWithin` and
  `Peer.CommitWithin`. Node: `handles: ["check", "apply"]`, the kinds `"check"` and `"apply"`,
  `old`, `new`, `changes`, and `timeoutMs` of `edit`, `merge` and `commit`.

- **`libydbx`, C and C++ give the changes to examine and to apply** (docs/transaction-design.md), ABI 11.
  C: `YDBX_HANDLE_CHECK` and `YDBX_HANDLE_APPLY` in `handles`, the events `YDBX_EVENT_CHECK` and
  `YDBX_EVENT_APPLY` with the members `old_yaml`, `new_yaml`, `deltas` and `delta_count` of
  `ydbx_event`, `ydbx_delta`, `ydbx_edit_within` and `ydbx_commit_within`. `timeout_ms` of a
  `ydbx_request` is also the time of the owners for `YDBX_REQ_EDIT` and `YDBX_REQ_COMMIT`.
  `ydbx_serve` answers a check or an apply that no function gets with `no_handler`. C++:
  `Registration::handle_check` and `handle_apply`, `Kind::Check` and `Kind::Apply`, `Delta`,
  `Event::old_yaml`, `Event::new_yaml`, `Event::deltas`, and a `timeout` of `Peer::edit` and
  `Peer::commit`.

- **`Peer` gives a program the changes to examine and to apply** (docs/transaction-design.md).
  `Handle::Check` and `Handle::Apply` in a `Registration` ask for them. The program gets
  `Incoming::Check` and `Incoming::Apply` with an `ChangeRequest`: the request to answer with
  `Peer::respond` or `Peer::respond_error`, the content at the path of the registration before
  and after the change (`old`, `new`), and the list of their differences (`changes`, with
  `Delta`: `op`, `path`, `old`, `new`). When the hub takes a change back, the program gets
  `Incoming::Apply` again, with `old` and `new` the other way. `EditOptions::timeout`,
  `Peer::commit_within`, and `timeout` of `Request::Edit` and `Request::Commit` give the time
  that the owners have.

- **`ypeer apply PATH COMMAND [--check COMMAND]`** (docs/transaction-design.md). It owns `PATH` and runs
  `COMMAND` for each change. The input of the command is YAML with `old` and `new`, the content
  at `PATH` before and after the change. Status 0 accepts the change. Another status refuses it
  with the first line of stderr. When the hub takes a change back, `COMMAND` runs again with the
  two contents the other way. `-T MS` of `ypeer merge`, `delete`, `remove` and `commit` is the
  time that the owners have.

- **The owners of a path examine and apply a change before the datastore has it**
  (docs/transaction-design.md). An owner registers with `check` or `apply` in
  `handles`. An `edit` with all its entries, or a `commit`
  into the datastore, is then one change. The hub sends `check` to each owner that examines,
  then `apply` to the owners that apply, the highest `priority` first. Each request has the
  content at the path of the owner before and after the change (`old`, `new`), with the tags of
  the schema. The tag `!ydb!presence` marks a container with presence. On the wire, a
  member of another module than the node above it has the name of its module. A program gets
  the names that a `get` gives. When each owner answered
  `ok`, the datastore changes and the client gets its reply. After an error, the owners that
  applied get `apply` with `old` and `new` the other way, and the client gets the error of the
  owner. An owner that does not answer in the time gives `timeout`, and an owner whose
  connection ends gives `owner_lost`. Another change of the datastore, and a `lock` of it,
  during the change is `in_use`. A `check` or an `apply` that is larger than the largest message
  of an owner is `bad_value`. The peer that sends the change is not asked.

- **`yhub --txn-timeout MS` and `timeout_ms` of an `edit` and a `commit`** (docs/transaction-design.md).
  The time that the owners of a path have to examine and apply a change: 4000 by default, 1 to
  60000. Another value is `bad_value`, and the hub does not start with one.

- **`register` and `unregister`** (docs/register-design.md). One operation of the hub says what a
  peer does at a path: the roles `subscriber` and `owner`, and the requests that an owner answers
  (`handles`: `call`, `refresh`). `Peer::register` takes a `Registration` and returns the number
  of the registration. `Peer::unregister` ends it. A peer that connects again has each
  registration again with the same number. `OnLost` reads its name with `str::parse`.

- **`ydbx_register` and `ydbx_unregister` in the C API** (docs/register-design.md).
  `ydbx_registration` has `roles` (`YDBX_ROLE_SUBSCRIBER`, `YDBX_ROLE_OWNER`), `handles`
  (`YDBX_HANDLE_CALL`, `YDBX_HANDLE_REFRESH`), `priority`, `on_lost` (a name), `flags`
  (`YDBX_REG_NO_LOCAL`, `YDBX_REG_NO_INITIAL`) and `refresh_ms`. The request
  kinds are `YDBX_REQ_REGISTER` and `YDBX_REQ_UNREGISTER`, and `ydbx_request` has `registration`
  and `reg`. The C++ header has `ydbx::Registration`, `Peer::register_`, `Peer::unregister`,
  `RequestKind::Register` and `RequestKind::Unregister`. The ABI version is 9.

- **`register` and `unregister` in the Python, Go and Node packages** (docs/register-design.md).
  Python: `Peer.register(datastore, path, subscriber=, owner=, handles=, priority=, on_lost=,
  refresh=, initial=, local=)` and `Peer.unregister(reg)`. Go: `Registration`,
  `Handle`, `OwnerState`, `Peer.Register`, `Peer.Unregister`, `ReqRegister` and `ReqUnregister`.
  Node: `Registration`, `Handle`, `OwnerState`, `peer.register` and `peer.unregister`. An event
  has `reg` and, for the kind `owner`, `state` (`first` or `waiting`).

- The hub `edit` has the option `before`. With it, the hub judges each entry against the datastore before the `edit`: `create` gives `exists` and `delete` or `none` gives `missing` by the data before the `edit`, and a `merge` below an earlier `replace` keeps the old data at its path. So the edits of `<edit-config>` with a `replace` and points below it give the result of RFC 6241 §7.2. `Peer::edit_with` sends it, with `EditOptions` (`ignore`, `if_version`, `before`). `Request::Edit` has the field `before`. A peer without a connection refuses `before` with `NotConnected` (docs/ipc-design.md).

- `SchemaSet::edit_tree_from_xml` reads the children of the NETCONF `<config>`. The attribute `operation` becomes the annotation `ietf-netconf:operation`. A bad value gives `BadAttribute`, and another NETCONF attribute or `insert` gives `UnknownAttribute`. `SchemaSet::edits_from_tree` makes the list of `Edit` of that tree for the `default-operation` `merge`, `replace` or `none`. A point below `delete` or `remove`, and a point on a key, give `InvalidValue` (RFC 6241 §7.2, RFC 7952 §1, docs/edit-tree-design.md).

- The hub `edit` has the entry `none`. It changes nothing, and the node at its path must exist, else the whole `edit` fails with `missing` (RFC 6241 §7.2). `Peer::edit` sends `EditOp::None` and no longer refuses it. `ydbx` has `YDBX_EDIT_NONE`, C++ `Op::None`, Python and Node `"none"`, and Go `OpNone` (docs/edit-tree-design.md).

- `Peer::get_library` and `Peer::get_module` give the YANG library of the hub and the text of a module, as `Library`, `LibrarySchema`, `LibraryModule`, `LibraryDatastore` and `ModuleText`. `Request::GetLibrary` and `Request::GetModule` do the same for `Peer::start`, with `Answer::Library` and `Answer::Module`. A peer can compile the schema of the hub from the texts with `SchemaSet::add_text` (docs/yang-library-design.md). `ydbx` and the bindings do not have them yet.

- The hub operations `get_library` and `get_module`. `get_library` gives the schemas of the hub with their modules, the modules that are only imported, the datastores and a `content_id` (RFC 8525 §3). `get_module` gives the text of a module or a submodule (RFC 6022 §3.1). An unknown name or revision gets `bad_value`, and so does a name with two revisions without `revision` (docs/yang-library-design.md).

- `ModuleInfo` has `submodules` (each included submodule with its newest revision), `deviations` (the other modules that deviate it, RFC 8525 §3) and `implemented` (`load_file` or `load_module` named it, not only an `import`, RFC 7950 §5.6.5).

- `SchemaSet::add_text` keeps the text of a module or a submodule. A later load finds it before the files: `load_module`, an `import` and an `include`. A peer can then compile the modules that it got from the hub. `SchemaSet::module_texts` gives the text of each loaded module and submodule, as `ydb::schema::ModuleSource` (docs/yang-library-design.md).

- **Callbacks in the C API** (docs/callback-design.md): `ydbx_request` has `callback` and
  `arg`, `ydbx_set_callback` sets the function of the peer, and `ydbx_serve` calls the
  functions for at most `max` events. A call or a refresh that no function gets is answered
  with `no_handler`. In a callback, a blocking function, `ydbx_serve` and `ydbx_poll` give
  the new status `YDBX_IN_CALLBACK`. `ydbx_start` accepts a NULL `id` for a request with a callback. The ABI
  version is 8.
- The error code `no_handler`: the owner has no handler for a call or a refresh. Its
  `error_tag` is `operation-not-supported` (RFC 6241 Appendix A). `Peer::respond_error`
  accepts it (docs/errors.md).
- **Callbacks in the C++ header** (docs/callback-design.md): `ydbx::Callback`,
  `Peer::start(request, callback)`, `Peer::set_callback` and `Peer::serve(max)`. The `Peer`
  keeps a callback while it can get events, and frees it after. An exception of a callback
  comes out of `serve()`. `Peer` has its own move constructor and move assignment now.
- The status `YDBX_QUEUE_FULL` and `send_queue` in `ydbx_options`: a request that does not
  fit in the send queue of the peer. The packages have it too: Python `QueueFull` and
  `send_queue=`, C++ `QueueFull` and `Options::send_queue`, Go `ErrQueueFull` and
  `Options.SendQueue`, Node `"queue_full"` and `sendQueue`. They also have a kind for
  `YDBX_IN_CALLBACK` (docs/ffi-design.md).
- `PeerOptions::send_queue` sets the most bytes that wait to go to the hub (128 MiB by
  default). A request that does not fit is the new `Error::QueueFull`, with the code
  `queue_full` and the `error_tag` `resource-denied` (RFC 6241 Appendix A). Before, it was
  `Error::Io` (docs/errors.md).
- `Peer::poll_max` returns at most a number of events. The rest stays in the peer, and its
  fd stays readable (docs/callback-design.md).

- **Fresh data on `get` in the C API and the bindings** (docs/pull-read-design.md):
  `ydbx_claim_refresh`, `ydbx_get_within`, the event `YDBX_EVENT_REFRESH`, `unrefreshed` in
  `ydbx_content`, and `refresh_ms` in `ydbx_request`. Python `claim_refresh` and
  `get(timeout=)`, C++ `claim_refresh` and `get(.., timeout)`, Go `ClaimOptions.Refresh`,
  `GetWithin` and the kind `Refresh`, Node `claim(.., {refreshMs})`, `get(.., {timeoutMs})`
  and the kind `"refresh"`. `Peer::claim_refresh_with` gives `preempt`. The ABI version is 7.

- **`ypeer provide PATH COMMAND`** (docs/pull-read-design.md): claims PATH with `--refresh MS`
  (default 1000). For each refresh, it runs the command with `sh -c` and writes its output
  at PATH. `ypeer get` uses `-T` as the time that the hub waits for fresh data, and prints
  `ypeer: unrefreshed: PATH` on stderr. `yhub --refresh-min MS` sets the shortest time
  between two refreshes (default 100).

- **Fresh data on `get`** (docs/pull-read-design.md): a claim with `refresh_ms`
  (`Peer::claim_refresh`) makes the hub ask its owner for fresh data before it answers a
  `get` at, above or below the path. The owner gets `Incoming::Refresh`, writes the data,
  and answers. The hub asks a path at most once in `refresh_ms` (at least 100 ms), and a
  `get` joins a refresh that is in flight. `get` has `timeout_ms` (`Peer::get_within`), and
  `Content::unrefreshed` names the paths that got no fresh data. `Request::Claim` has the
  new field `refresh`, and `Request::Get` the new field `timeout`.

- **The command `yyang`**: `yyang check PATH...` loads each YANG module alone and gives a
  line for each file, the totals and the kinds of warnings. `yyang tree FILE...` shows the
  modules as a tree, with `--features` to choose features. The exit code is 1 if a module
  does not load or has a warning that a strict load refuses. `make install` installs it.

- **YANG data structures** (RFC 8791 §2, §4, RFC 8040 §8): `sx:structure`,
  `sx:augment-structure` and `rc:yang-data` are compiled. `SchemaSet::structures()` lists
  them, and `SchemaSet::structure_schema()` gives a schema to check their data with.
  New warnings: `InvalidStructure` (Conformance) for a name that is in use and for a
  `rc:yang-data` that does not give exactly one container, `StructureMustNotEnforced`
  (NotEnforced) for a `must` of a `sx:structure` itself. Before, the compiler skipped
  these extensions.
- `docs/yang/` keeps `ietf-yang-structure-ext` and `ietf-restconf`.

- **Metadata annotations** (RFC 7952 §3, §5.2): `SchemaSet::annotations()` gives each
  `md:annotation` of the loaded modules. A write with a YANG schema reads the annotations
  of the JSON form (`@` in a container or list entry, `@name` beside a leaf or leaf-list),
  checks them, and keeps them in the node (`Node::metadata`, `Node::set_metadata`). They
  are not data: a change of an annotation alone gives no change. `Ydb::dump_with_metadata`
  and `Node::with_metadata_keys` output them.
- **Metadata annotations in JSON** (RFC 7952 §5.2): `Ydb::encode_json_with_metadata` gives
  the `@` members, and `Ydb::decode_json` reads them. Before, `decode_json` refused every
  `@` member.
- **Metadata annotations in XML** (RFC 7952 §5.1): `Ydb::encode_xml_with_metadata` gives
  them as attributes, and `Ydb::decode_xml` reads an attribute in a namespace as an
  annotation. Before, `decode_xml` refused every attribute other than `xmlns`.

- **`status` of a schema node** (RFC 7950 §7.21.2): `SNode::status` and the type `Status`.
  An obsolete node stays in the schema and accepts data. A definition that references a
  definition of the same module with a lower status (`type`, `uses`, `base`, `if-feature`)
  gives the new warning `StatusReference` (class `Conformance`).

- **`deviate add`, `replace` and `delete` are applied** (RFC 7950 §7.20.3.2) to `config`,
  `default`, `mandatory`, `min-elements`, `max-elements`, `must`, `type` and `unique`. A
  `type` and a `must` use the prefixes of the module with the deviation. A deviate that
  breaks a rule of §7.20.3.2 gives the new warning `InvalidDeviate` (class `Conformance`).
  `DeviationIgnored` is now only for an extension in a `deviate`.

- **`instance-identifier` is checked** (RFC 7950 §9.13, §9.9.3). A write refuses a value that
  is not of the form of rule `instance-identifier` (§14). If `require-instance` is true,
  `validate()` reports a value that names no node (`data-missing`, `instance-required`), and
  a prefix that is not a module name (`invalid-value`). Before, only a leading `/` was checked.

- **A warning for an import of another revision.** An `import` or `include` with a
  `revision-date` that is not the revision loaded gives the warning `RevisionNotLoaded`
  (class `Unsupported`, the load does not fail). A set has one revision of each module, so
  the loaded revision is used. Before, nothing told it (RFC 7950 §7.1.5, §5.6.5).
- **Threads for the sockets.** `yhub --io-threads N` (`HubOptions::io_threads`, 64 at the
  most) makes N threads read and write the sockets and the YAML of the messages. The state
  of the hub stays on one thread. The option is off by default. The environment variable
  `YDB_HUB_IO_THREADS` sets the option of a hub that left it off. See `docs/hub-threads-design.md`.
- **The subset of a schema.** `SchemaSet::subset(pattern)` gives the part of a schema that a
  subscription pattern can match, as a tree of plain values. `SchemaSet::from_subset` builds a
  schema from it that checks a value as the first one does (type, `range`, `length`,
  `pattern`, list keys, unknown node). An `identityref` has the texts that it accepts, and
  a `leafref` has the type of its target (RFC 7950 §9.9). `Type` has the new members
  `allowed` and `target`. See `docs/peer-schema-design.md`.
- **A peer checks a write while its connection is lost.** `subscribe` has the field
  `schema`, and the hub sends the subset of the schema in a `notify` of the kind `schema`
  before the content. A local subscription of `Peer` asks for it. A write without a
  connection that has an unknown node or a wrong value now fails at once with the code
  `invalid`, and with the tag and the path that the hub gives. Before, the hub refused it
  when the peer connected again, with all the writes of that claim. At a restore the peer
  sends the digest of its subset, and the hub does not send the same subset again.
- **The state of an owner registration.** The hub tells an owner the state of its
  registration with the `notify` kind `owner`: `waiting` when another peer of its group is
  active, and `first` when it starts (docs/write-rule-design.md). `Peer` has the event
  `Incoming::Owner`, and the packages have the event (C: `YDBX_EVENT_OWNER`).
- **A peer that connects again.** With `reconnect: true` in `PeerOptions`, a `Peer` does
  not end with its connection. It tells `Incoming::Lost`, tries to connect again (after
  100 ms, then with a wait that doubles to 5 s), claims and subscribes again, and writes
  the data of its claims again from its local data. Then it tells `Incoming::Connected`.
  `Peer::connected()` gives the state. A request that waited for its reply gets
  `NotConnected`. While the connection is lost, an edit of data that the peer holds (a
  claim with a local subscription) goes into the local data, and the hub gets and checks it
  when the peer connects again. `libydbx` has the member `reconnect` of `ydbx_options`,
  the events `YDBX_EVENT_LOST` and `YDBX_EVENT_CONNECTED`, and `ydbx_connected`. The
  packages have the option `reconnect`, the two events and `connected` (C++, Python, Go,
  Node). See `docs/reconnect-design.md`.
- **List tags in an edit.** The YAML of `Peer::edit`, `merge` and of an `edit` request can
  have the tag of a list or of a leaf-list (`if: !ydb!list:name [{name: e0}]`,
  `tag: !ydb!leaf-list [a]`). In a datastore without a schema, the sequence then is a list
  and its entries merge by their keys. Each other tag, and a tag in a `call` or an `event`,
  is an error as before. See `docs/ipc-design.md`.
- **Local data of a peer** (`ydb`): `Peer::subscribe` with the option `local` keeps the
  data of a subscription in the peer, and `Peer::read` reads it without a message to the hub.
  `Request::Subscribe` has the new field `local`, so a struct literal needs it
  (docs/local-data-design.md).
- **Local data** in `libydbx` and the packages: `subscribe` has the option `local`, and
  `read` reads the data. In C they are the flag `YDBX_LOCAL` of `ydbx_subscribe`, and
  `ydbx_read`.
- **Requests that do not block** (`ydb`): `Peer::start` sends a `Request` and returns its id.
  The reply arrives from `Peer::poll` as `Incoming::Reply`. `Peer::cancel` drops a call.
  `Incoming` has a new variant, so a program that matches all variants must add an arm.
- **Requests that do not block** in `libydbx` and the packages. C has `ydbx_start`,
  `ydbx_cancel` and `YDBX_EVENT_REPLY`, and the ABI version is 2. C++ and Python have
  `start` and `cancel`. Go has `Start` and `Cancel`. In Go and Node a call does not make the
  other calls of the peer wait, and a cancel ends a call that was sent
  (docs/event-loop.md).
- `Peer::respond` and `Peer::respond_error` no longer wait when the socket is full. `poll`
  writes the rest, and a dropped `Peer` writes it too.
- **Node package `ydbx`** (`ydbx/node/`): a peer of the hub in TypeScript, with `koffi` on
  `libydbx`.
- **Go package `ydbx`** (`ydbx/go/`): a peer of the hub with `cgo` on `libydbx`.
- **C++ header `ydbx.hpp`** (C++17): classes on `libydbx`, with exceptions.
- **Python package `ydbx`** (`ydbx/python/`): a peer of the hub with `ctypes` on `libydbx`.
- **`libydbx`:** a C library for a peer of the hub (crate `ydbx`, header
  `ydbx/include/ydbx.h`). It has the functions of the Rust `Peer`.
- **`Peer::fd`:** a file descriptor for the event loop of a program. When it is readable, call
  `Peer::poll` with `Duration::ZERO`. It also tells when a `ping` is due.
- **Versions of a hub datastore:** `Peer::get` gives the version of the datastore, and
  `Peer::edit_if` changes it only if it has that version (error `version_mismatch`). The
  version follows the changes of configuration, as the entity-tag of RFC 8040 §3.4.1.
  `Content` has a new field `version`.
- **Paths in a hub datastore with a schema:** `get`, `claim` and `subscribe` refuse a path that
  the modules do not have (`bad_value`). Notifications and calls hold the path in one form, with
  module names and keys as in RFC 7951 §6.11.
- `PeerOptions::max_frame` and `ypeer --max-frame`: the largest message of a peer. The default
  is 16 MiB.
- **A candidate datastore:** `yhub -D NAME:commit_to=OTHER`, with `commit`, `discard` and `validate` in `Peer` and `ypeer` (RFC 6241 §8.3, §8.6). A `commit` succeeds when `OTHER` has the content. It does not wait for a program to apply it.
- **Default values of `call` and `event`:** `yhub -D NAME:message_defaults=keep|add`. With `add`, the hub adds the default values to the input, the reply and the event (RFC 7950 §7.6.1, §7.14). The default is `keep`.
- **One datastore or two:** `yhub -D NAME:content=all|config,config_from=NAME`. A datastore with `content=config` refuses `config false` nodes. `config_from` tells a program where its configuration is (`Peer::config_datastore`), for the `running` and `operational` datastores of RFC 8342 §5.
- **Error layers:** each error has a layer (`transport`, `protocol`, `data`, `schema`) and an `error-tag` (RFC 6241 Appendix A): `Error::layer`, `Error::code`, `Error::message`, and `layer` on each error reply and `hello` error of the hub. A lock refusal of the hub has the `session-id` in `error_info`.
- **`Yangdb::rpc_error`** shows an error as the `rpc-error` of RFC 6241 §4.3, with `RpcError::to_xml`.
- **Error details:** a schema error has an `error-tag`, `error-app-tag`, path and info (RFC 7950 §15, RFC 6241 Appendix A). `Issue`, `Error` and the `reply` of the hub carry them (`error_tag`, `error_app_tag`, `error_path`, `error_info`). `ypeer` prints them.
- **Schema checks of `call` and `event` in the hub:** in a datastore with a schema, the hub checks the input and the output of a `call` and the content of an `event` (RFC 7950 §8.1). A refused message gets `invalid`. XPath reads only that datastore.
- **Schemas in the hub:** `yhub --schema NAME=FILE[,FILE] --yang-path DIR -D DS:schema=NAME[,validate=syntax|full]` (`SchemaSpec`, `HubOptions::schemas`, `DatastoreSpec::validate`). `syntax`, the default for `owner`, refuses unknown nodes, wrong types and list entries without keys (RFC 8342 §5.3). `full`, the default for `any`, also checks every constraint after an `edit`, and deletes what a change makes void (RFC 7950 §8.1, §8.2, §8.3.3). A refused `edit` gets `invalid` and changes nothing. A struct literal of `DatastoreSpec` or `HubOptions` needs the new field.
- **`lock` and `unlock`** (`Peer::lock`, `Peer::unlock`, `ypeer lock`): a lock of a datastore keeps the other peers from a change of it (RFC 6241 §7.5, §7.6). New error codes `lock_denied` and `in_use`.
- **`get`** (IPC message, `Peer::get`, `ypeer get`): read the content at a path once, without a subscription. The answer names the stale paths (`Content::stale`), and `ypeer get` prints them on standard error. It replaces `Peer::snapshot`.
- **`Yangdb::apply`** (`Edit`, `EditOp`): the edit operations of NETCONF `<edit-config>` (RFC 6241 §7.2: `merge`, `replace`, `create`, `delete`, `remove`, `none`) and of gNMI `Set` (§3.4) as one transaction. New errors `Error::DataExists` and `Error::DataMissing` (`error_tag()` gives `data-exists` and `data-missing`). `Insert` (`Edit::with_insert`) places an entry of an `ordered-by user` list or leaf-list (RFC 7950 §7.8.6, §7.7.9); new errors `Error::BadAttribute` and `Error::UnknownAttribute` (`bad-attribute`, `unknown-attribute`, RFC 7950 §15.7, §8.3.1). `Delete` and `Remove` accept a wildcard in the path, and a list entry with a subset of the keys (gNMI §3.4.6). `Ydb::remove` does the same. `Yangdb::union_replace` replaces a store by the union of updates and gives the new `Error::Conflict` when two updates set one leaf to two values (gNMI `union_replace` §5.3.3, §5.3.4). Design: docs/yangdb-apply-design.md.
- **IPC hub and peers (new structure, not yet used by `Ydb::connect`):** `yhub` (a command; `--daemon`, `--pid-file`, `--log-file`, several `--listen` addresses, `-D/--datastore NAME[:write_mode=...,schema=...]` (only `provider` without a schema works so far), lease and frame options), `HubServer`/`HubOptions` and `Peer`/`PeerOptions` in the crate, and the command `ypeer` (`info|find|get|put|delete|remove|event|watch|serve|request`). `ypeer` is a separate binary. The hub keeps a schemaless tree per datastore (`write_mode: provider`), provider claims with priority (longest prefix wins; equal priority: first claim keeps it), state with `ack`, events, subscriptions with `*` and `**` and initial content, requests with `(from, id)`, deadlines and `owner_lost`, a lease per peer, and peers found by name. Follows docs/ipc-design.md (no RFC governs it); the design's DDS comparison is from vendor documentation. New error `Error::Remote { code, message }` for the hub's error codes.
- **Wire YAML subset, session messages and handshake** (`hello`, `welcome`, `error`, `ping`) with version, codec, lease and frame-size negotiation; hub-issued peer ids (`name.xxxx`); names are not unique.
- **Peer credentials of Unix socket connections** are read from the kernel (`SO_PEERCRED`: pid, uid, gid) into the transport's `Remote`; nothing uses them yet (authorization is open).
- **Scheme names `unix://` and `unix-abstract://`** for the IPC addresses; `us://`, `uds://` and `uss://` stay as aliases.
- **Data operations (XPath conformance branch, PR #7):** `validate_input`, `validate_output`
  and `validate_notification` (`SchemaSet` and `Ydb`) check the parameters of `rpc`, `action`
  and `notification`, with `when` and `must` evaluated at the operation node (RFC 7950 §6.4.1,
  §7.5.3, §8.1). `SchemaSet::nodes_with_false_when` and `SchemaSet::case_conflicts`.
- **Datastores** (`Datastores`, `Store`, `LockInfo`): running, candidate, startup; transactions
  on a whole store or a subtree; whole-store and subtree locks per session with lock ids;
  `copy`, `commit`, `discard`, `diff`, `save`/`load`; snapshot plus change-log persistence
  (`open`, `checkpoint`). Lock errors follow RFC 5717: `LockDenied`, `InUse`, `InvalidValue`
  with `error_tag()` and `error_app_tag()`.
- **Encodings driven by the schema:** RFC 7951 JSON, RFC 7950 XML and RFC 9254 CBOR (names as
  keys) for whole trees and mount points (`encode_*`/`decode_*`).
- **Schema at a path** (`Ydb::attach`, `detach`, `attached`): one schema shared by several paths,
  mounted schema sees its subtree as root (RFC 8528 §4).
- **XPath 1.0** interpreter, the RFC 7950 §10 functions, and `when`/`must` evaluated by
  `validate()` (§7.5.3, §7.21.5, §8.1); `SchemaSet::xpath`.
- **YANG 1.0 and 1.1:** `yang-version`, version rules, lexical rules (RFC 7950 §6, §12),
  `if-feature` and `set_features`, enum/bits subtyping, union and key rules.
- **Standards:** RFCs and the standard YANG modules kept unmodified in `docs/standards/`
  (`docs/yang/` for modules), with `ydb/tests/standard_modules.rs` loading them.

### Changed

- **The state can break a constraint of the schema** (RFC 8342 §5.3,
  docs/write-rule-design.md). In a datastore with a schema and without the setting `validate`,
  the full check does not refuse a write for a problem at a `config false` node. The types
  and the names of the state are checked as before. With `validate=full`, each write gets the
  full check of all nodes, as before.

- **A subscriber registration can have more than one path** (docs/register-design.md,
  docs/ipc-design.md). The content of each path comes first, then one `synced`. Paths that
  have the same data get a change one time. `Peer` keeps the data of each path. A
  registration with the roles `owner` and `subscriber` can have more than one path, or a
  pattern. Before, these registrations were `bad_value`.

- **A subscriber keeps its data in the peer by default** (docs/local-data-design.md).
  `Registration::subscriber()` has `local: true`, so `Peer::read` works after `register`.
  A subscriber with `initial: false` keeps nothing. Before, `local` made the content of now
  come first also with `initial: false`. libydbx has the flag `YDBX_REG_NO_LOCAL` in place of
  `YDBX_REG_LOCAL`. C++, Python and Node have `local` with the default true. Go has `NoLocal`
  in place of `Local`. A default subscriber with a bad pattern gets `invalid` from the peer,
  not `bad_value` from the hub.

- **Two local subscriptions of one peer can have the same data** (docs/local-data-design.md).
  `Peer::register` with `local` does not refuse a pattern that can have the data of another
  local subscription of the datastore. The end of one of them keeps the data that the other
  one has.

- **An owner with a pattern or with more than one path has each handle and each field of an
  owner** (docs/register-design.md). It writes the state nodes that its paths match. `on_lost`
  is for each of these nodes. With `refresh` and `refresh_ms`, a `get` asks it for fresh data.
  It works in a datastore without a schema too. `handles` can be empty. The owner with the
  most exact path owns a node: a fixed step comes before a pattern step, then the longer
  path. A registration of a group that waits and that has a pattern gets the notice `owner`
  too.

- **One peer of a group is active** (docs/write-rule-design.md). The peer that makes the
  first registration with a `group` is active. The registrations of the other peers of the
  group wait at each path. When the active peer is lost or ends its last registration of the
  group, the peer that came next is active, and all its registrations of the group start.
  `on_lost` applies when no peer of the group is left. `priority` does not choose the owner
  of a path. It gives only the order of `apply`. A peer that comes back waits. Two programs
  that are not copies cannot examine and apply the same path: each owns a path of its own.

- **A change goes to the owner of the node that changes** (docs/write-rule-design.md). The
  content of `check` and `apply` for an owner does not have the parts below its node that a
  peer of another group owns. An owner whose own part stays gets no request. Before, each
  owner at, above or below the path of the change got the whole content of its node.

- **The registrations say who writes a node, not the datastore** (docs/write-rule-design.md).
  With a schema, only the owner of a `config false` node writes it, and each peer writes a
  `config true` node. Without a schema, only the owner writes a path that has an owner, and
  the other paths are open. A write at a path without an owner was `not_owner` in a datastore
  with `write_permission=owner`. Each datastore has a lock. The lock does not stop an owner that writes its state.
  An `event` is permitted in each datastore. A datastore with a schema and without
  `commit_to` has `validate: full` by default. The time limit `timeout_ms` of an `edit` is 1
  to 60000 in each datastore.

- **An owner without `call` hides no other owner from a `call`** (docs/ipc-design.md). A
  `call` goes to the owner with `call` in `handles` that has the most exact path at or above
  the path of the call. Before, an owner of `/a/b` without `call` made a call at `/a/b/x`
  `no_owner`, also when an owner of `/a` had `call`. In a datastore with the write permission
  `any`, each owner registration of a path takes part.

- **`check` and `apply` have `contents`, a list of nodes** (docs/transaction-design.md), ABI 12.
  Each entry has the `path` of one node and its `old` and `new` content. `contents` replaces
  `path`, `old` and `new` of the request. An owner with one path without a pattern gets one
  entry. `ChangeRequest::contents` (a list of `ChangeContent`) replaces `old` and `new`. In
  `libydbx`, `contents` and `content_count` of `ydbx_event` (`ydbx_change_content`) replace
  `old_yaml` and `new_yaml`. C++: `Event::contents`. Python: `Event.contents`. Go:
  `Event.Contents`. Node: `contents`. The input of the command of `ypeer apply` is a YAML list
  with `path`, `old` and `new`.

- **A request of `Peer.start` (Python) and `Peer.Start` (Go) for an edit or a commit has no time
  of 5 s.** Without a `timeout`, the owners have the time of the hub. In Python, the default
  `timeout` of `Peer.start` is `None`: a `"get"` and a `"call"` keep 5 s.

- **`ydbx_request_init` sets `timeout_ms` to 0 for `YDBX_REQ_EDIT` and `YDBX_REQ_COMMIT`**, which is
  the time of the hub. The other kinds keep 5000. In C++, `Request::timeout` is an optional
  value: none is 5 s for `Get` and `Call`, and the time of the hub for `Edit` and `Commit`.
  The ABI version of `libydbx` is 10: `ydbx_event` has more members at its end.

- A `call` at a path without an owner is `no_owner`, not `bad_value`.

- **A notice has the key `reg`** in place of `sub`. `Incoming::Change`, `Event`, `Stale` and
  `Synced` have the field `reg`. The notice `owner` has `state` (`first` or `waiting`) in place of
  `owner` (`true` or `false`), and `Incoming::Owner` has `reg` and `state: OwnerState`.
- **An owner gets a `call` only if it has `call` in `handles`.** Without it, the caller gets
  `no_owner` at once. An owner gets `refresh` only with `refresh` in `handles`. `ypeer serve`
  and `ypeer provide` set them. A program that uses `Peer`, `libydbx` or a package gives
  `handles` itself: an owner without `handles` gets no call and no refresh.
- **A call and a refresh name the registration of the owner.** The hub writes `reg` in the
  message. `IncomingCall` has the field `reg`, and the events `YDBX_EVENT_CALL` and
  `YDBX_EVENT_REFRESH` have `reg` in C and in each package. `libydbx` and the C++ header use it
  to find the callback of the registration, and not the path of the call.
- An event that is not of the kind owner has no owner state: `YDBX_OWNER_NONE` (0) in C,
  `OwnerState::None` in C++ and `OwnerNone` in Go. `YDBX_OWNER_WAITING` is now 1 and
  `YDBX_OWNER_FIRST` is 2.
- Node: `register` with `local` resolves when the local data is complete. Before, it resolved
  at the reply of the hub.
- **An owner with `refresh` in `handles` must give `refresh_ms`.** Without it the hub answers
  `bad_value`. In C, `refresh_ms` 0 is no time.
- **A peer registers as the owner of a path one time.** A second registration of the same peer
  at the same path gets `bad_value`. Before, a second `claim` changed the priority. To change
  the priority, `on_lost` or `refresh_ms`, end the registration and register again. The end
  follows `on_lost`: the hub marks the data stale or removes it, and another owner of the path
  can become the first.

- `SchemaSet::default_of` is now `SchemaSet::default_at`, and `Stmt::subs_of` is now `Stmt::subs_with`. A method name of the form `x_of` read as a property of `self` (AGENTS.md).

- A list that the system orders (`ordered-by system`) keeps its entries in the byte order of
  their keys, for example `eth10` before `eth2` (RFC 7950 §7.7.7.1). Before, the order was
  natural (`eth2` before `eth10`). `Node::kind` of such a list is now `Kind::Map`. A write of
  `n` entries now takes time in proportion to `n`. Before, it grew with the square of `n`:
  8,000 entries took 1.1 s, and now take 78 ms (release build).
- `ModuleInfo` is `#[non_exhaustive]`. Code outside the crate cannot make it with a struct expression. It reads the fields as before.

- The hub operation `peers` is `list_peers`. An operation is a verb. The old name gets `unknown_op`. `Peer::peers` is `Peer::list_peers` and `Request::Peers` is `Request::ListPeers`. In `ydbx`, `YDBX_REQ_PEERS` is `YDBX_REQ_LIST_PEERS`. The method is `list_peers` in Python and C++, `listPeers` in Node and `ListPeers` in Go. No RFC governs it (docs/ipc-design.md).

- **`if-feature` in `refine` is applied** (RFC 7950 §7.13.2). It adds to the `if-feature`
  of the target node. When it is false, the target node is not in the schema. Before, the
  node stayed and the load gave the warning `RefineIfFeatureIgnored`.
- **The `path` of a leafref is evaluated as XPath** (RFC 7950 §9.9.2, §6.4.1).
  `validate()` and the checks of the parameters of an operation find the instance with the
  predicates and `current()` of the path. Before, a value of any entry of the list was
  enough: `../../interface[name = current()/../ifname]/address/ip` accepted an address of
  another interface. A prefix of the path names a module through the imports of the module
  that the path is written in, also in a typedef. An unprefixed name is in the module of the
  leaf. Before, the prefixes were dropped, so a leaf of another module with the same name
  could be the target. This is so for the type of the target too (writes, JSON, XML, CBOR,
  the subset of a schema). Data that passed before can now be refused. A path that does not
  parse gives the warning `InvalidXPath`. `TypeEnv::leafref` gets the leafref `Type` in
  place of its path.
- **A large content comes in parts.** The hub sends the payload of a `change` that is larger
  than 1 MiB, or than `max_frame` of the connection, as more than one `change`. This is so
  for the content of now of a subscription and for a live change. Before, a `change` larger
  than `max_frame` closed the connection. A program gets one event for each part. A peer
  that merges the parts in their order has the data of the whole content. One value that is
  larger than `max_frame` closes the connection as before. See `docs/ipc-design.md`,
  "Content in parts".
- **A part of a change tells that more parts come.** A `notify` of the kind `change` has the
  new field `more`, and `Incoming::Change` has the new member `more`. It is true for each
  part but the last. A program that acts on a change waits for the event with `more` false.
  The packages have it too: `ydbx_event.more` (C), `Event::more` (C++), `Event.more`
  (Python), `Event.More` (Go) and `event.more` (Node). `ypeer watch` prints
  `change PATH (more)` for such a part.
- **`YDBX_ABI_VERSION` is 6.** `ydbx_event` has the new member `more` at its end.
- **A large subset of a schema comes in parts.** A `notify` of the kind `schema` has the new
  field `more`. The hub sends a subset that is larger than 1 MiB, or than `max_frame` of the
  connection, as more than one message, and `Peer` joins the parts and checks their digest.
  Before, the hub sent no subset in this case, and the peer did not check a write without a
  connection. See `docs/peer-schema-design.md`.
- `yhub` and `HubServer::new` do not start if the schema of a datastore nests deeper than
  28 containers, one in the other. The error names the datastore and the deepest node. The
  subset of such a schema is deeper than a peer can read.
- **`YDBX_ABI_VERSION` is 5.** `ydbx_claim` has the new last argument `flags`, and
  `ydbx_event` has the new last member `owner`. `Request::Claim` of the Rust library has
  the new member `preempt`.
- A provider whose claim is not the owner of its path now gets the event `Owner`. Before,
  it got no event.
- **`YDBX_ABI_VERSION` is 4.** `ydbx_options` has the new member `reconnect` at its end.
  Build a C program again with the new header. `ydbx_options_init` sets the member to 0.
- **A write changes only the data of its owner.** In an `owner` datastore, an `edit` at a
  path with the claim of another peer below it is not refused. `merge`, `replace`, `create`,
  `delete` and `remove` change the data of the peer, and the data of the other owner stays.
  An entry that changes the data of the other owner gets `not_owner`, with the path of that
  data as its `error-path`. With `on_not_owner: ignore` (`YDBX_IGNORE_NOT_OWNER`) the hub
  drops only that part of the entry and applies the rest. Before, the hub refused or dropped
  each such `edit`. See `docs/write-ownership-design.md`.
- **Options of `subscribe`.** `Peer::subscribe` takes a `SubOptions` in place of the
  `bool` `initial`: `SubOptions::default()` has the content of now first, and
  `SubOptions::no_initial()` does not. In C, `ydbx_subscribe` takes flags in place of
  `initial`: 0 has the content of now first, and `YDBX_NO_INITIAL` does not. A C call with
  `0` meant "no content" before. A `ydbx_request` has the same flags and no member
  `initial`. So the ABI version is 3. In Go and C++, `Subscribe` and `subscribe` take a
  `SubOptions`. Python has the new argument `local` after `initial`.
- **No `synced` without the initial content.** A subscription with `initial: false` gets
  no `synced` notification. Before, the hub sent one with no content before it.
- **One tag handle.** The tags of the node types have the handle `!ydb!`, as the delete
  marker has: `!ydb!list:name`, `!ydb!leaf-list`, `!ydb!uint16`. The prefix of the handle is
  `tag:github.com/neoul/ydb-rs/`. The handle `!yang!` and the prefix of libydb have no
  meaning now. This is not compatible: YAML text, the saved files of a hub and the IPC
  messages with `!yang!` are not read.
- **IPC messages:** the payload of a `change` has the `!ydb!` tag of each list and
  leaf-list. A `subscribe` with `tags: false` gets payloads without tags. The YAML that
  `Peer` gives to a program has no tags, as before.
- **IPC messages:** the field `edit` says how data changes. An entry of `edits` has `edit`
  in place of `op`. A `change` notification always has `edit`, also for a `merge`. A hub and
  a peer of different sorts do not work together (docs/ipc-design.md).
- The `max_frame` of a hub and of a peer is at most 32 MiB. The hub applies the `max_frame` of
  each connection to what it sends.
- `DatastoreSpec` and `DatastoreInfo` have the new fields `content`, `config_from`, `message_defaults` and `commit_to`. A struct literal needs them.
- **The text of an error** is `<layer> <error-tag> (<code>): <path>: <message>`. The hub gives the codes `exists` and `missing` where it gave `invalid`. It gives `bad_value` where it gave `bad_request` for a value that does not fit. Prefixes such as `validation error:` are not in the text. `Error::error_tag` returns `&str`. `Error::error_path` of a library error gives the `.` form of the path. A transaction and a commit of `Yangdb` give `Error::Constraint`.
- **Schema errors of a write** are `Error::Constraint(Issue)`, not `Error::Validation`. `Issue` is `non_exhaustive`, `Error::Remote` has a `detail` field, `Type::check` returns a `TypeError`, and `error_tag` and `error_app_tag` return `Option<&str>`.
- **`call` and `event` with a schema:** the `path` must name an `rpc`, `action` or `notification` of the schema (RFC 7950 §7.14 to §7.16). Before, any path under a claim passed.
- **Stale marks in the hub:** a write below a stale mark now takes the written part out of the mark, and the other children on the way keep a mark. Before, the mark stayed until a write at or above it.
- `Value::Map` and `Value::OMap` hold a `Names<..>` in place of the bare `BTreeMap` or `IndexMap`. It reads like the map. To make one from a map, use `.into()`. With it, a new key in a large mapping without `module:name` keys no longer costs a look at every key (20 ms to 4 µs with 100,000 keys).
- **IPC wire form (not compatible with the earlier form):** there are three message types, `request`, `reply` and `notify`, and a request names its operation in `op` (docs/ipc-design.md, "Structure"; the layers follow RFC 6241 §1.2). The operation `edit` replaces the message `state` and applies several changes, or none. Its entries are `merge`, `replace`, `create`, `delete` and `remove` (RFC 6241 §7.2). `call` replaces `request`, and `cancel` names its call in `target`. New error code `unknown_op`.
- **IPC names:** the write mode `provider` is now the write permission `owner`, and `session` is now `any` (`write_permission`, `DatastoreSpec::owner`). `Peer::write` is now `Peer::merge`, `Peer::request` is now `Peer::call`, `Incoming::State` is now `Incoming::Change`, `Incoming::Request` and `IncomingRequest` are now `Incoming::Call` and `IncomingCall`, and the commands `ypeer put` and `ypeer request` are now `ypeer merge` and `ypeer call`. New `Peer::edit`.
- **IPC delete and remove:** `Peer::delete` and `ypeer delete` of a node that does not exist are now an error (`invalid`), as RFC 6241 §7.2 `delete` is. The new `Peer::remove` and `ypeer remove` do not report this, as `remove` does not.
- **`ypeer` datastore and name:** without `-D`, `ypeer` uses the first datastore that the hub lists (it was always `main`). It refuses a datastore that the hub does not have and names the datastores that exist. `ypeer info` shows the schema of each datastore. The default name of the peer is `ypeer` (it was `ydb-cli`). `Peer::datastores` returns `DatastoreInfo` (name, write mode, schema).
- **`Datastores` is now `Yangdb`** (file `ydb/src/yangdb.rs`). The type is the YANG store of running, candidate and startup. The name now matches the design documents. `Store` and `LockInfo` keep their names.
- **IPC transport layer** (`docs/ipc-design.md`, "Transport trait"; **the frame header is now 6 bytes, a `u32` length and a `u16` flags field that must be 0, so this version cannot talk to the earlier one**): sockets sit behind `Channel`/`Listener`/`Transport` traits; a peer whose send queue passes 128 MiB is disconnected instead of growing the queue without limit; a `Patch` is encoded once for all subscribers; a frame length above the limit is refused as soon as its 4 length bytes arrive. An address may end in `#options`; no option is defined, so `tcp://h:1#x=1` is now `InvalidAddress` (a Unix socket path that contains `#` no longer works).
- `must` is also checked on nodes that exist only through a default (a leaf or leaf-list
  `default`, a non-presence container) (§7.5.3, §6.4.1).
- `when` expressions are evaluated in dependency order, a node under a false `when` is hidden
  from other expressions, and circular `when` is reported (§7.21.5).
- The `when` of `augment`, `uses`, `choice` and `case` is evaluated without the nodes that
  statement adds (§7.21.5).
- `Datastores` settles each modification: data written under a false `when` is refused, nodes the
  request made false are deleted, other cases of a choice are deleted (§8.2, §8.3.2).
- Whitespace is trimmed before escapes are substituted in YANG strings (§6.1.3).
- Errors and warnings of the YANG loader are structured (`Error::Schema`, warning kinds
  `Unresolved`, `Conformance`, ...).

### Removed

- **The hub does not save data** (docs/storage-peer-design.md). `ypeer storage` saves it. The keys
  `persist`, `persist_content` and `restore` of a datastore, the options `--restore-wait` and
  `--persist-thread` of `yhub`, the fields `persist`, `persist_content` and `restore` of
  `DatastoreSpec`, `restore_wait_ms` and `persist_thread` of `HubOptions`, `PersistThread`, the
  variable `YDB_HUB_PERSIST_THREAD` and the error `storage_failed` are gone. The hub does not
  read the files of before. The document `docs/persist-design.md` is gone.

- **The fields `preempt` and `restore` of `register`, and `yhub --preempt-grace`**
  (docs/write-rule-design.md). `Registration::preempt` of `Peer`,
  `HubOptions::preempt_grace_ms`, `YDBX_REG_NO_PREEMPT` of libydbx, `Registration::preempt`
  of C++, `preempt=` of Python, `Registration.NoPreempt` of Go and `preempt` of Node are
  gone. The document `docs/preempt-design.md` is gone.

- **The setting `write_permission` of a datastore** (docs/write-rule-design.md). `yhub -D`
  refuses the key. The message `welcome`, `DatastoreInfo` of `Peer`, `ydbx_datastore` of
  libydbx and `Datastore` of C++, Python, Go and Node do not have it. `DatastoreSpec::new`
  is in place of `DatastoreSpec::owner` and `DatastoreSpec::any`. `ypeer merge`, `delete` and
  `remove` register no owner. The new option `--owner` registers one first, for a state
  node. The new option `--group` of `ypeer` gives the group of an owner. `ypeer info` prints
  no permission.

- **The roles of the handshake** (docs/ipc-design.md). `hello` has no `roles`, and each peer can
  register as an owner. Before, an owner needed the role `provider`, and the answer was
  `denied` without it. Gone with it: `provider` and `consumer` of `PeerOptions` and of
  `ydbx_options`, `roles` of `PeerSummary` and `roles` and `role_count` of
  `ydbx_peer_summary`, the same fields in C++, Python, Go (`NoProvider`, `NoConsumer`,
  `Roles`) and Node, and the roles column of `ypeer peers`.

- **The operations `claim`, `unclaim`, `subscribe` and `unsubscribe`.** The hub answers
  `unknown_op`. `register` and `unregister` replace them. Also removed: `Peer::claim`,
  `claim_with`, `claim_refresh`, `claim_refresh_with`, `unclaim`, `subscribe`, `unsubscribe`,
  `SubOptions`, and `Request::Claim`, `Unclaim`, `Subscribe`, `Unsubscribe`.
- **The C functions `ydbx_claim`, `ydbx_claim_refresh`, `ydbx_unclaim`, `ydbx_subscribe` and
  `ydbx_unsubscribe`**, the enum `ydbx_on_lost`, the flags `YDBX_LOCAL`, `YDBX_NO_INITIAL` and
  `YDBX_NO_PREEMPT`, the four request kinds of them, and `priority`, `on_lost`, `sub` and
  `refresh_ms` of `ydbx_request`. `ydbx_event` has `reg` in place of `sub`, and `state`
  (`ydbx_owner_state`) in place of `owner`. The C++ header loses `claim`, `claim_refresh`,
  `unclaim`, `subscribe`, `unsubscribe` and `SubOptions`, and `Event` has `reg` and `state`.
- **The functions with `claim` or `subscribe` in the Python, Go and Node packages.** Python:
  `claim`, `claim_refresh`, `unclaim`, `subscribe`, `unsubscribe`, and `sub` and `owner` of
  `Event`. Go: `Claim`, `ClaimWith`, `ClaimOptions`, `Unclaim`, `Subscribe`, `SubOptions`,
  `Unsubscribe`, the four request kinds, and `Sub` and `Owner` of `Event`. Node: `claim`,
  `unclaim`, `subscribe`, `unsubscribe`, and `sub` and `owner` of an event.
- The examples `yangcheck` and `yangtree`. `yyang check` and `yyang tree` replace them.
- **`WarningKind::RefineIfFeatureIgnored`.** `if-feature` in `refine` is now applied, so the warning does not occur.
- **The origin of data:** `Ydb::id`, `Ydb::set_id`, `Node::origin`. A node does not record which instance wrote it. The hub knows the owner through claims.
- **The old IPC of `Ydb`:** `Ydb::connect`, `connect_with`, `disconnect`, `is_connected`, `peers`, `fd`, `serve`, `flush`, `sync`, `set_timeout`, `whisper_write`, `whisper_delete`, `DEFAULT_TIMEOUT`, `ConnectOptions`, `Role` and `PeerInfo`, and the options `-a`, `-r`, `-w`, `-u`, `-S` and `-d` of the `ydb` command. A peer now uses the hub (`yhub`, `Peer`, `ypeer`). `sync` and `whisper` have no replacement. A request to the owner of a path does the work of `whisper`.
- **The C ABI crate `ydb-ffi` and the C, C++, Python and TypeScript bindings** (`include/`, `examples/`, `bindings/`, `ydb.pc.in`, the Makefile targets `test-c`, `test-cpp`, `test-python`, `test-ts`). `libydb.so` and `libydb.a` are no longer built. We build them again when we need them. The old code is in the git history.

### Fixed

- `Peer::warnings` keeps the warnings of the last request that waited when the program drops
  the reply of another request with `Peer::cancel`.
- The error `in_use` has the app tag `locked` only if a lock is the cause. Before, the
  refusal of a change while the owners apply another change had the tag too.
- An `edit` that failed after a `replace` of a node with the other form of its name (`/d:sys` for
  `sys`) left the node there twice. Now the hub takes such a change back.
- The saved list of the owners has only the active peer of each group.
- A `check` or an `apply` for a member with the name `*` or `**` had the path of the root. It
  has `\*` or `\**` now (docs/ipc-design.md, "Paths").
- A `commit` that removed a list entry with a control character in its key (for example DEL)
  deleted all the data of the target. A path has the form `\u007f` for such a character now.
- `Peer::trees` in a datastore without a schema: a list without a tag that changes, and a node
  that becomes a list or a mapping, has its new value only. Before, the tree had the old
  entries too.
- A path can have a key name with a `.`, for example `/if[vlan.id=1]` (RFC 7950 §14). Before, a
  `commit` did not remove such an entry from the target.
- `Path::to_slash` writes the names `*`, `**` and `+` with a `\`, so `Path::parse` reads the same
  path. Two paths of the hub with and without a `\` that has no effect name the same node.
- `Peer::trees` in a datastore without a schema: a member name with `:` is whole in the
  tree of a change that makes its mapping (docs/transaction-design.md). Before, the tree
  had only the text after `:`.
- The hub: an owner gets `check` and `apply` for a node that a change removes at a path
  that the request does not name (RFC 7950 §8.2, a `when` that is false or another case of
  a `choice`). Before, the hub took the owners only from the paths of the request.
- Go and C++: `Connect` and the constructor of `Peer` refuse a libydbx whose ABI version is
  not that of the header (`ErrFailed`, `ydbx::Failed`). Before, only Python and Node made
  this check.
- The hub: an entry of an edit with configuration and with state of the peer obeys the rules
  of the configuration. Before, the state hid the configuration, so the lock of another peer
  and the owners with `check` or `apply` did not see the change (docs/write-rule-design.md).
- The hub: a registration with `group` that the hub refuses does not put its peer in the
  group. Before, the peer stayed there, and it could stop the group for all time.
- The hub: a registration that waits takes no part out of the content of another owner in
  `check` and `apply`. Before, no owner examined that part.
- The hub: with a schema, a more exact owner without `check` and `apply` takes no part out
  of the content of the owner above. Before, no owner examined that part
  (docs/write-rule-design.md).
- The hub: an owner with `check` or `apply` at one value of a leaf-list (`[.=value]`) gets the
  change of that value, and `*` below a leaf-list matches each value. Before, the owner got
  no request.
- The hub: `register` with `check` or `apply` is `bad_value` for a path with an entry by its
  position (`[0]`) and for an entry of a list inside `anydata`. Before, the hub accepted the
  registration and the owner got no request (docs/register-design.md).
- The hub: a peer whose registration waits gets `not_owner` for an `event` at its path.
- The hub: `group` with an empty name is `bad_value`. Before, each program that gave an empty
  name was in one group.
- `Peer`: the content of a `check` or an `apply` keeps the name of each member in a datastore
  without a schema. With a schema, two members whose names differ only in the module keep the
  module. Before, one of the two was lost.
- Python: `Peer.start("register", ...)` has `more_paths` and `group`.

- An empty array of libydbx is NULL. Before, it was a pointer that is not valid, and a Go
  program could stop with `invalid pointer found on stack`.

- Two submodules that import two modules with one prefix: the compiler used one prefix table
  for the module and all its submodules, so the last import won, and valid YANG failed with
  `UnknownType`. Each module and submodule now has its own prefixes (RFC 7950 §7.1.4), also in
  `when`, `must` and leafref paths.

- YANG version rules (docs/yang-1.0-vs-1.1.md):
  - `ReservedName` was missing for an `xml` name in `module`, `prefix`, `bit`, `argument`,
    `import`, `include` and `belongs-to` of a 1.0 module (RFC 6020 §12).
  - `Yang11InYang10` was missing for several `base` statements in an `identityref` of a 1.0
    module (RFC 6020 §9.10.2).
  - `ConditionOnKey` was missing for a key leaf from a grouping, and for `when` on its `uses`,
    in a 1.1 module (RFC 7950 §7.8.2, §7.20.2, §7.21.5).

- A negative refresh time made a claim without refresh in Go, and a very long refresh in C++.
  Python `start(refresh=0)` made a refresh of 1 ms. Now they are `invalid`
  (docs/pull-read-design.md).

- `ypeer provide` did not serve its connection while its command ran, so a command longer
  than the lease lost the connection, and SIGTERM did not stop it. Now it serves the
  connection, and stops the command at the time-out of the refresh, at its cancel and at
  SIGTERM (docs/pull-read-design.md).
- `ypeer provide` merged the output, so a value that the command no longer printed stayed as
  fresh data. The output now replaces the data at the path, and no output removes it.

- The refresh guard of the hub (docs/pull-read-design.md): the end of a refresh with a short
  interval made the hub forget the refreshes of the other claims with a longer interval, so it
  asked them again too early. Each refresh now keeps the interval of its claim.
- The refresh guard compared the text of paths, so `eth[name=e0]` and `eth/e0` were two paths,
  and a `get` sent a second refresh. It now compares the nodes, as the other rules of the hub
  do (docs/ipc-design.md).
- An unprefixed step of an `instance-identifier` value is in the module of its parent
  step (RFC 7951 §6.11), not in the module of the first step. A value such as
  `/a:root/b:child/grandchild` names the `grandchild` of module `b`.
- A `deviate` combination that the grammar does not give is `InvalidDeviate` and
  changes nothing (RFC 7950 §14): `replace` of `must` or `unique`, `delete` of
  `mandatory`, `min-elements`, `max-elements`, `config` or `type`, and `add` of `type`.
- `deviate replace { config true; }` gives the children their `config` back. A child
  with no `config` statement of its own follows its parent again, and a child with
  `config false` of its own stays state data (RFC 7950 §7.21.1). A `config true` below a
  node with `config false`, from a `refine` or a deviation, stays state data (§7.21.1).
- A leaf or leaf-list at the path of a call keeps its metadata annotations
  (RFC 7952 §5.1, §5.2): in JSON as the `@name` member beside it, in XML as
  attributes that `decode_xml` reads back, and in `dump_with_metadata` in a mapping
  that wraps it.
- `sx:augment-structure` of an `rc:yang-data` is `InvalidStructure` (RFC 8791 §4).
  It is not a structure, and the augment does not add nodes to it.

- The C library gave `YDBX_NOT_CONNECTED` when the send queue of the peer was full, so a
  program closed a peer that was connected. It is now `YDBX_QUEUE_FULL`.

- **The command `ydb` without `-y` refused all data** with "not defined in the loaded YANG
  modules". It made an empty schema, and a strict write then refused each node. Now it makes
  a schema only for the modules of `-y`.
- **A `refine` whose target an `if-feature` left out is not an error** (RFC 7950 §7.13.2: the
  target is a node of the grouping). Before, a module with such a refine failed to load after
  `set_features` with "refine target not found".
- A subset of a schema in parts that was larger than the send queue of the connection closed
  the connection, again at each restore. Now the hub sends no subset if its parts are more
  than half of the queue (4 times `max_frame` of the hub). The subscription works without
  it (docs/peer-schema-design.md).
- A `change` in parts with a value that is larger than `max_frame` after the first parts sent
  those parts, then the hub closed the connection. The peer merged a part of the content.
  Now the hub checks each part first and sends none of them (docs/ipc-design.md).
- A peer that lost its connection between two parts of the content of now (`more`) wrote
  that part back to the hub at the next restore, with `replace`. The hub then lost the rest
  of the data of the claim. Now the peer does not hold the data of a local subscription from
  its first new part until `synced` (docs/reconnect-design.md).
- A peer without a connection and without the subset of a schema gave `missing`, `exists` and
  the refusal of a wrong path without a tag and a path. It now gives what a hub without a
  schema gives.
- A `subscribe` with a wrong module name after `**` (`/**/wrong:host`) was accepted by a
  datastore with a schema, and the data came. It is now refused with `bad_value`, as a
  wrong module name before `**` is.
- A peer without a connection did not answer each write as the hub does. It accepted a
  path with an index for a list entry, refused a `delete` of an entry whose key has a wrong
  type, gave `bad_value` without a tag for a wrong key name, gave no tag and no path for
  `missing` and `exists`, and accepted the `delete` of a key leaf in the form
  `/ifs/if/e0/name`. The peer now does the write with the code of the hub.
- The subset of a schema was empty for a pattern with a module name that the schema does not
  have (`/x:ifs/**`), but the hub sends the data for it. The peer then refused each write
  without a connection. The subset now has the nodes.
- One value of a leaf-list that the hub sent alone became a leaf in the local data of a
  peer. The next value replaced it, and a restore after a new start of the hub lost a
  value. The hub now sends it with the tag of the leaf-list.
- A list that is written as a mapping (`if: {e0: {mtu: 1500}}`) did not get the check of
  the key leaf for the names of its entries (RFC 7950 §7.8.2). A name of the wrong type and
  a key leaf with another value than the name are now refused.
- A `leafref` with a relative path was not checked for a path in the form
  `/ifs/if/e0/peer` (RFC 7950 §9.9). Each value was accepted.
- A refused write through a path left the nodes that it made on the way, for example an
  empty list or an entry with its keys only.
- A `subscribe` that asks for the subset of a schema with a long run of `**` levels blocked the
  hub for seconds. A run of `**` is now one `**`, and a pattern has 64 levels at the most. A
  longer pattern is refused with `bad_value`.
- A local `subscribe` failed with "nesting is too deep" if the schema had more than 28
  containers, one in the other. A peer without `reconnect` does not ask for the subset now.
- A write while the connection is lost with a path that is below the claim but not in the
  data of a local subscription (`/wrong:ifs/host` for the pattern `/dev:ifs/**`) went into
  the local data without a check. At the restore the hub lost the data of the claim. The
  write is now refused (`NotConnected`).
- A module with a circular chain of leafrefs was loaded, and the check of a value ended
  the process with a stack overflow. The load now fails (RFC 7950 §9.9, new warning kind
  `CircularLeafref`, class `Conformance`). A lenient schema accepts each value of such a
  leaf.
- A local `subscribe` returned at the reply of the hub. A `read` directly after it had
  no data if the content of now came later. The function now returns when the content is
  in the peer.
- A write of a peer or the hub to a closed socket no longer raises `SIGPIPE`. The signal
  ended a program that did not ignore it, such as a C program.
- **Hub paths:** the hub compares claims, subscriptions and stale marks by the node, not by the
  text. Before, another spelling of a path (`eth[name=e0]`, `eth/e0`) passed the ownership
  check. A key value can hold `/`. A list entry is now a level of its own, so `eth/*` matches
  `eth[name=e0]`. `[name=*]` is permitted only in a subscription.
- IPC: a message larger than 1 MiB or with more than 100,000 nodes failed, although
  `max_frame` is 16 MiB by default. `max_frame` of the handshake is now the only size limit.
- IPC: a mapping with many keys took quadratic time to read. A large message stopped the hub
  long enough to lose peers.
- IPC: the hub dropped a notification larger than `max_frame` and then sent `synced`. It now
  closes the connection. `Peer` refuses a request larger than `max_frame` before it sends it.
- The hub checks the reply of an `action` below a container that has no data. It accepted each reply before (RFC 7950 §7.14.3).
- An edit of `Yangdb` or of the hub that writes data under a false `when` has the tag `unknown-element` (RFC 7950 §8.3.1). It had `invalid-value`.
- **Slow `must` and `when` paths through a large list:** a step by name no longer makes all the children of a node. A `must` on each entry that goes above the list cost N times N (4.2 s for one change at 4,000 entries, now 11 ms).
- **A name matched the wrong key (data loss):** a path found any mapping key with the same text after a `:`. For example, a write to `/peers/2001::1` changed the entry `fd00::1`. Now only `name` and `module:name` match (RFC 7951 §4). Both must be YANG identifiers (RFC 7950 §6.2), and the key of a list entry never matches in this way. `a:x` no longer finds `b:x`.
- A peer that subscribed after a provider was lost did not learn that the data was stale. The hub now sends `stale` after the initial content, before `synced` (docs/ipc-design.md, "Liveliness").
- YAML text that starts with a UTF-8 byte order mark is read without it; before, the mark became
  part of the first key (`"\u{feff}a"`) without an error (YAML 1.2.2 §5.2).
- The letters `!ydb!` inside a string value, a block text, a key or a comment are no
  longer replaced by a tag: only real tags are rewritten, so `a: see !ydb!x here` keeps its
  text.
