# One datastore or two for configuration and state

Status: proposal. No part of it is built. The owner asked for an option and chose approach A
on 2026-12-13. This document changes one detail of approach A (see "What XPath reads").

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

| `layer` | `code` | `error_tag` |
|---|---|---|
| `schema` | `invalid` | `unknown-element` |

The tag is a ydb-rs choice: the node is not in the schema of that datastore.

A `full` check does not require state nodes today, so it needs no change.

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

The `welcome` message gives each datastore with its settings. It gets two new fields,
`content` and `config_from`.

```yaml
datastores:
  - {name: running, write_permission: any, schema: sys, content: config}
  - {name: operational, write_permission: owner, schema: sys, content: all, config_from: running}
```

- A program reads its configuration from `config_from` of its datastore. If the field is
  absent, it reads from its datastore itself.
- It writes the values in use and its state to the datastore that it claims.

`Peer::config_datastore(name)` gives this name, so that a program has one code path for both
arrangements.

## What stays with the programs

The hub does not copy configuration into `operational`. Each program writes the values that
it applied.

## Changes

- `DatastoreSpec` gets `content` and `config_from`. `yhub -D` reads them.
- `welcome` and `DatastoreInfo` get the two fields.
- The hub checks each written value of a `content=config` datastore.
- `Peer::config_datastore`.

## Remaining work

- All of "Changes".
- Tests: each rule above with one success and one failure, and one test of the same program
  on both arrangements.
- The origin of an entry (RFC 8342 §5.3.4) in one datastore. With two datastores the
  configuration datastore has no entry that a state write made.
- `netconfd` must define which datastore `<get>` and `<get-config>` read.
- `operational` does not remove remnant configuration (§5.3.1). The program does.
