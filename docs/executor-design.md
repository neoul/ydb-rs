# The configuration executor

Status: proposal (2026-12-13). Not built. The owner chose a rule file apart from the YANG
modules (approach A). The other points are a proposal.

## Intent

Some protocol daemons take their configuration from a CLI or a shell only. The executor is a
peer that makes commands from the changes of `running`, runs them and records each result
([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack). The executor does configuration only. Each daemon sends
its own state and notifications (owner, 2026-12-13).

## Approaches for the rules

| | Approach | For | Against |
|---|---|---|---|
| **A** | A rule file apart from the YANG modules | a change of a CLI changes only the file | the file can disagree with the schema. The executor checks it at the start. |
| B | YANG extensions in the modules | rules and schema together | a standard module needs one more module for each CLI |
| C | A function for each path | can do all things | each new command needs a build |

The owner chose A on 2026-12-13.

## Rule file

```yaml
session:                       # around the commands of one batch
  enter: [configure terminal]
  leave: [end]
error: '^%'                    # output that tells a failure
rules:
  - path: /interfaces/interface[name=$name]
    mode: interface $name      # the commands below run in this mode
    leaves:
      enabled:     {"false": shutdown, "true": no shutdown}
      description: {set: "description $value", delete: no description}
  - path: /interfaces/interface[name=$name]/ietf-ip:ipv4/address[ip=$ip]
    needs: [prefix-length]
    set: ip address $ip ${prefix-length|netmask}
    delete: no ip address $ip ${prefix-length|netmask}
```

| Data change | Commands |
|---|---|
| `enabled` = `false` | `configure terminal`, `interface eth0`, `shutdown`, `end` |
| `description` deleted | `configure terminal`, `interface eth0`, `no description`, `end` |
| a new address `10.0.0.1`, `prefix-length` 24 | `configure terminal`, `interface eth0`, `ip address 10.0.0.1 255.255.255.0`, `end` |

- `$name` is a key of the path. `$value` is the value of the leaf.
- A rule below the path of another rule runs in the mode of that rule.
- `leaves` gives commands for one leaf. `set` and `delete` give commands for a list entry or a
  container with all of its `needs`. A command waits until all of them exist.
- `$x|netmask` is a conversion. The executor has a fixed set of conversions. The first one is
  `netmask`.
- The executor does not start if a path or a leaf of the file is not in the schema.

## Behavior

- **Old values.** The executor keeps the data that it applied last. A delete notice has no
  value, and `no ip address` needs the old values.
- **Order.** Deletes come first, lower nodes before upper nodes. Then the new and changed
  nodes follow, upper nodes first. Rules of the same depth run in the order of the file.
- **A changed value** of a `set` rule runs `delete` with the old values, then `set`.
- **Start.** The executor applies all of `running`. A command must be safe to run again. The
  executor does not remove what the device has and `running` does not have.
- **Failure.** When the output of a command matches `error`, the executor stops the batch. It
  records the failure. It does not undo the commands that ran, and `running` does not change
  ([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack, O2).

## Values in a command line

A client writes the values, and the executor puts them into command lines. So a value can try
to add a command.

- The executor refuses a value that has a control character (line end, tab, escape).
- For a CLI, it also refuses `?`. A rule that puts a value inside one argument gives a
  `pattern` that the value must match.
- For a shell, a command is a list of arguments. No shell reads the line.

## The program

`yexec` is a new program, like `ypeer`.

```sh
yexec --addr unix:///run/ydb.sock -D running --rules cisco.yaml --print     # show only
yexec --addr unix:///run/ydb.sock -D running --rules cisco.yaml --exec vtysh
```

`--exec` starts the CLI program and writes the lines of one batch to it.

## Results

The executor owns `/executor` in `operational`, with a YANG module of this project:

```yaml
executor:
  result:
  - path: /interfaces/interface[name=eth0]/enabled   # key
    status: ok            # or failed, refused
    command: shutdown
    output: ""
    time: 2026-12-13T10:00:00Z
```

A later success at the same path replaces the entry.

## A change in the hub

The hub sends one `notify` for each entry of an `edit`, with the value that was written. A
`replace` of data that exists sends a delete and then a write. A `commit` uses `replace` for a
changed value. Nothing tells where one `commit` ends. The executor needs that, to run one batch
for one `commit`, and to join a delete and a write into one change. So the hub sends a new
notice, `applied`, after the last change of each `edit` or `commit` to each subscriber that got
one.

## Proposals to confirm

The owner chose approach A only. Each row that follows is a proposal of the writer. Confirm or
change it before the work starts.

| # | Point | Proposal | Other choices |
|---|---|---|---|
| P1 | program | a new peer, `yexec`, with `--print` and `--exec` | a mode of `ypeer`, or a library that a daemon uses |
| P2 | delete | the executor keeps the data that it applied last | the hub sends the old value with a delete |
| P3 | order | deletes first, lower nodes first. Then changes, upper nodes first. | an order that each rule gives, from its dependencies |
| P4 | failure | stop the batch and record it. No undo. | undo commands in the rules, or continue with the next command |
| P5 | results | `/executor/result` in `operational` | a notification, or the reply of `commit` ([architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack, O2) |
| P6 | values | refuse control characters and `?`. No shell reads a line. | an allowed pattern for each value |
| P7 | end of a batch | the new notice `applied` from the hub | a quiet time after the last change |

## Tests

Each rule form, each conversion and each refusal gets a success and a failure test. The tests
use `--print` or a program that records its input, through a real hub.

## Remaining work

- A `call` with CLI text from `gnmid` ([datastores.md](datastores.md), section 3). This design does
  not say what the executor claims or how it answers.
- All of the design above.
- Undo of commands, and what the client gets when a command fails (O2 of [architecture.md](https://github.com/neoul/ydb-stack/blob/main/docs/architecture.md) of ydb-stack).
- A device that changes its configuration by itself. The executor does not read it back.
- The order between two lists that depend on each other, for example a VLAN before an
  interface that uses it. The order of the rules in the file is the only control.
- `ordered-by user` lists, leaf-lists and `choice` have no rule form.
- An interactive CLI (questions, pages, login). `--exec` writes lines only.
- The CLI of a real device was not tried. The sample commands follow the Cisco style and are
  not checked against a device.
