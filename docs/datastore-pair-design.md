# One datastore or two for configuration and state

Status: approved and built on 2026-12-13. The owner asked for an option and chose approach A.
One detail of approach A changed before the approval (see "What XPath reads"). "The combined
datastore" is a proposal of 2026-12-21 and is not built.

Sources: RFC 8342 §5 and §6, RFC 7950 §6.4.1 (`docs/standards/`). Not read for this
document: RFC 8342 §7, RFC 8526, RFC 8527.

## Intent

Some devices want one tree for configuration and state. Some want the two datastores of
NMDA: `running` for configuration and `operational` for the values in use. The hub permits
both. A program can find out which of the two it has.

## Approaches

| | Content | For | Against |
|---|---|---|---|
| **A** | two settings of a datastore: `content` and `config_from` | any arrangement, today's behavior is the default | two settings to learn |
| B | one switch of the hub, `--model single\|nmda` | easy to start | fixed names, and it needs the settings of A inside |

The owner chose A. B can be a short form of A later.

## Settings

| Setting | Values | Meaning |
|---|---|---|
| `content` | `all` (default), `config` | `config` refuses a `config false` node. It needs a schema. |
| `config_from` | a datastore name | this datastore shows the state in use for the configuration of that one |

Neither default depends on `write_permission`.

```sh
# one datastore, as today
yhub --schema sys=sys.yang -D main:schema=sys

# two datastores
yhub --schema sys=sys.yang \
     -D running:write_permission=any,schema=sys,content=config \
     -D operational:schema=sys,config_from=running
```

The hub does not start if:

- `content=config` has no schema
- `config_from` names no datastore, or names itself
- the named datastore does not have `content=config`
- the two datastores have different schemas (RFC 8342 §5.3 wants `operational` to be a
  superset. ydb-rs asks for the same schema, which is stricter.)

## A state node in a configuration datastore

An `edit` that writes a `config false` node into a datastore with `content=config` fails.
The whole `edit` fails.

[errors.md](errors.md) gives the layer, the code and the tag.

## What XPath reads

RFC 8342 §6.1 updates RFC 7950 §6.4.1 for a server with NMDA:

| Statement on | The XPath reads |
|---|---|
| configuration | the datastore of the node |
| state data, `notification`, `input`, `output` | the operational state |

An action is invoked in `operational` (§6.2). The hub already reads the datastore that the
message names. So the checks of `call` and `event` need no change. `config_from` does not
change what XPath reads.

The `operational` datastore holds the configuration in use (§5.3). A `must` of an `input`
that refers to configuration sees the value only after a program wrote it there. This is
what the standard says: the XPath reads the state in use.

## How a program uses it

The `welcome` message gives `content` and `config_from` of each datastore
([ipc-design.md](ipc-design.md)). The library has the same fields in `DatastoreSpec` and
`DatastoreInfo`.

- A program reads its configuration from `config_from` of its datastore. If the field is
  absent, it reads from its datastore itself.
- It writes the values in use and its state to the datastore where it owns its paths.

`Peer::config_datastore(name)` gives this name, so that a program has one code path for both
arrangements.

## What stays with the programs

The hub does not copy configuration into `operational`. Each program writes the values that
it applied.

## The combined datastore

Status: a proposal (2026-12-21). The owner asked for this text and did not confirm it. Not built.

Today a management daemon and a provider cannot write the same datastore. In an `owner`
datastore only the owner of a path writes, so `netconfd` cannot write the configuration. In an
`any` datastore an owner examines and applies the configuration, but it has no data of its own
([any-datastore-design.md](any-datastore-design.md)). So a daemon cannot own its state. The
arrangement with one datastore thus works only without a management daemon.

The proposal is one rule: **state always has an owner, and `write_permission` tells who writes
the configuration.** In a datastore with a schema, a rule follows the kind of the node. It does
not follow the datastore.

| Rule | `config true` node | `config false` node |
|---|---|---|
| who writes | `any`: each permitted peer. `owner`: the owner of the path. | the owner of the path |
| lock | yes | no. A lock of a client must not stop the state of a daemon. |
| checks | those of `validate` | syntax only (RFC 8342 §5.3) |
| `check` and `apply` of the consumers | yes | no |
| saved data and version | yes | as `persist_content` says. No change of the version. |
| the writer is lost | the data stays | `on_lost` of the owner |

`check` and `apply` are in
[change-delivery-design.md](https://github.com/neoul/ydb-stack/blob/main/docs/change-delivery-design.md)
of ydb-stack.

The three arrangements use the settings that exist:

| Arrangement | Settings | Configuration nodes | State nodes |
|---|---|---|---|
| combined (new) | `write_permission=any`, a schema, `content=all` | clients | providers |
| `running` | `write_permission=any`, `content=config` | clients | none |
| `operational` | `write_permission=owner` | providers: the values in use | providers |

- A datastore without a schema has no kinds of nodes. Its `write_permission` is for all nodes,
  as now.
- A combined datastore accepts `register` with the role `owner`, `event`, `call` and `refresh`.
  An owner registration gives its peer the state nodes below its path. Each peer writes the
  configuration nodes there, the owner too.
- An edit of a client that has a state node in its payload fails, as in a datastore with
  `content=config`.
- The rule of [write-ownership-design.md](write-ownership-design.md) gets one more border. For a
  client, the state nodes below its path are a foreign part: `replace` and `delete` of an
  interface keep the state of that interface. For a provider, the configuration nodes below its
  path are a foreign part.
- `get` gets a field `content` with `all`, `config` or `state`. NETCONF `<get-config>`, gNMI `Get`
  with a `type` and RESTCONF `content` use it ([datastores.md](datastores.md), section 3).
- `Peer::config_datastore` gives the datastore itself. So a program has one code path for the
  combined datastore and for the two datastores.

Limits of the combined datastore:

- A node has one value. A device that uses `mtu` 1500 while the configuration says 9000 cannot
  show both. The schema then needs a state node of its own for the value in use, as the `config`
  and `state` containers of OpenConfig.
- A list entry can exist because a provider wrote state below it. A reader cannot tell this entry
  from an entry that a client made. `<get-config>` shows it with its keys only.
- NMDA (`<get-data>`, RFC 8526) needs the two datastores.
- A candidate needs `content=config` in its `commit_to`. So a combined datastore has no candidate
  at first.

## Remaining work

- The name of the setting `write_permission`. An `any` datastore has owners now, so the name
  tells only who can send an `edit`. The owner decides the name with the combined datastore
  (2026-12-22).
- The combined datastore: all of it. Open points: `create` and `delete` of a list entry that has
  only state, the form of the owner registration of a path that has no state node, and a candidate
  for a combined datastore.
- The origin of an entry (RFC 8342 §5.3.4) in one datastore. With two datastores the
  configuration datastore has no entry that a state write made.
- `netconfd` must define which datastore `<get>` and `<get-config>` read.
- `operational` does not remove remnant configuration (§5.3.1). The program does.
- The default of `validate` follows the write permission, except for a candidate
  ([schema-datastore-design.md](schema-datastore-design.md)). This option did not include a
  review of it.
- `content=config` checks the values that an `edit` writes and the saved data at the start. It
  has no check for a schema that changes while the hub runs, because a hub cannot change one.
