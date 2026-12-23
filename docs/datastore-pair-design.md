# One datastore or two for configuration and state

Status: approved and built on 2026-12-13. The owner asked for an option and chose approach A.
One detail of approach A changed before the approval (see "What XPath reads"). "The combined
datastore" is a proposal and is not built.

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

```sh
# one datastore, as today
yhub --schema sys=sys.yang -D main:schema=sys

# two datastores
yhub --schema sys=sys.yang \
     -D running:schema=sys,content=config \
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

A datastore with a schema and `content=all` holds configuration and state. The kind of the
node says who writes it ([write-rule-design.md](write-rule-design.md), "The rule"). The owner
decided this on 2026-12-23.

| Arrangement | Settings | Configuration nodes | State nodes |
|---|---|---|---|
| combined | a schema, `content=all` | clients | owners |
| `running` | `content=config` | clients | none |
| `operational` | a schema, `config_from` | owners: the values in use | owners |

Limits of the combined datastore:

- A node has one value. A device that uses `mtu` 1500 while the configuration says 9000 cannot
  show both. The schema then needs a state node of its own for the value in use, as the `config`
  and `state` containers of OpenConfig.
- A list entry can exist because an owner wrote state below it. A reader cannot tell this entry
  from an entry that a client made.
- NMDA (`<get-data>`, RFC 8526) needs the two datastores.
- A candidate needs `content=config` in its `commit_to`. So a combined datastore has no
  candidate.

## Remaining work

- The combined datastore: see [write-rule-design.md](write-rule-design.md). Open points there
  and here: `create` and `delete` of a list entry that has only state, and a candidate for a
  datastore with state.
- The origin of an entry (RFC 8342 §5.3.4) in one datastore. With two datastores the
  configuration datastore has no entry that a state write made.
- `netconfd` must define which datastore `<get>` and `<get-config>` read.
- `operational` does not remove remnant configuration (§5.3.1). The program does.
- The default of `validate` is `full`, and `syntax` for a candidate
  ([schema-datastore-design.md](schema-datastore-design.md)). This option did not include a
  review of it.
- `content=config` checks the values that an `edit` writes and the saved data at the start. It
  has no check for a schema that changes while the hub runs, because a hub cannot change one.
