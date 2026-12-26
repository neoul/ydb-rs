# Command guide

This guide shows the commands of ydb-rs with short examples. Each command prints all its
options with `--help`.

| Command | What it does |
|---|---|
| `ydb` | Reads, writes and checks one data tree in one process. No hub is necessary. |
| `yhub` | The hub. It keeps the datastores and connects the peers. |
| `ypeer` | A peer. It connects to a hub to read, write, watch and call. |
| `yyang` | Checks YANG modules and shows them as a tree. |

## Install

Run the commands from the root of the repository. This installs the four commands in
`~/.local/bin`, without `sudo`:

```sh
make install PREFIX=$HOME/.local
```

If `~/.local/bin` is not in `PATH`, add it. To use the commands without an install:

```sh
cargo build --release -p ydb --bins
export PATH=$PWD/target/release:$PATH
```

## ydb

Without `-y`, `ydb` keeps any YAML data.

```sh
cat > /tmp/sys.yaml <<'EOF'
system:
  hostname: r1
  ntp:
    server: [10.0.0.1, 10.0.0.2]
EOF
ydb -f /tmp/sys.yaml --read /system/hostname          # r1
ydb -f /tmp/sys.yaml -q '.system.ntp.server[]'        # each server
ydb -f /tmp/sys.yaml --write '.system.hostname = "r2"' --read /system/hostname
ydb -f /tmp/sys.yaml --remove /system/ntp -d          # the tree after the removal
ydb -f /tmp/sys.yaml -j /system                       # JSON
echo 'a: 1' | ydb -i -v                               # each change: c .a = 1
```

With `-y`, a write must agree with the modules. Data that the modules do not define is
refused. `--lenient` keeps that data. `-V` checks the whole tree and exits with 1 if it
finds issues. `-t` shows the modules as a tree.

The path forms (`/a/b`, `.a.b`, `[name=x]`) are in [path-expressions.md](../path-expressions.md).

## yhub and ypeer

Start a hub with one datastore, then use it from peers. The settings of `yhub` are in
[ipc-design.md](../ipc-design.md).

```sh
yhub -l unix-abstract://demo -d --pid-file /tmp/demo-hub.pid
export YDB_HUB=unix-abstract://demo
ypeer info
ypeer merge /system '{hostname: r1}'
ypeer get /system
ypeer get /system --metadata      # also when each node changed, and which peers own it
ypeer watch '/system/**' --no-initial -c 1 &          # prints the next change, then stops
sleep 0.5
ypeer merge /system '{hostname: r2}'
wait
kill "$(cat /tmp/demo-hub.pid)"
```

An owner can make its data when a peer reads it ([pull-read-design.md](../pull-read-design.md)).
`ypeer own` with `--get` and `--refresh` runs a command for a `get` of another peer, at most
once in `--refresh` milliseconds. The output of the command is the data, as one tree from the
root:

```sh
yhub -l unix-abstract://demo -d --pid-file /tmp/demo-hub.pid
export YDB_HUB=unix-abstract://demo
ypeer own /stats --get 'echo "stats: {uptime: $(cut -d. -f1 /proc/uptime)}"' --refresh 1000 &
sleep 0.5
ypeer get /stats                                      # the output of the command now
kill %1; wait
kill "$(cat /tmp/demo-hub.pid)"
```

## yyang

`yyang check` loads each module alone and gives one line for each file (`ok`, `warn` or
`FAIL`), then the totals and the number of each kind of warning. `-v` shows each
warning. `yyang tree` loads the modules together and shows them as a tree.

```sh
yyang check docs/yang                                 # each module of a directory
yyang check -v docs/yang/ietf-ip@2018-02-22.yang      # one file, with each warning
yyang tree docs/yang/ietf-interfaces@2018-02-20.yang
yyang tree docs/yang/ietf-interfaces@2018-02-20.yang --features ietf-interfaces:
                                                      # with all its features off
```

The exit code is 0 if each module loads and has no warning that makes a strict load fail
in `ydb` and `yhub`. It is 1 if not, and 2 for a wrong command line. The rules are in
[yyang-design.md](../yyang-design.md).

## Load test of the BBF modules

The Broadband Forum modules are in `docs/yang/bbf/`. They import IETF and IANA modules
from `docs/yang/`, so give both directories. The sources of the modules are in
[yang/README.md](../yang/README.md).

### Load each module

```sh
yyang check docs/yang/bbf -p docs/yang
```

The last line gives `411 files: 410 ok, 0 with warnings, 1 failed`, and the exit code is 1.
`bbf-eth-oam-interfaces` fails because its import `itut-eth-oam` is not public.

### Show the G-PON modules as a tree

```sh
yyang tree docs/yang/bbf/bbf-xpon@2026-11-02.yang -p docs/yang | head -20
```

### Check G-PON data with ydb

The set of modules for a G-PON channel termination:

```sh
XPON="-Y docs/yang -Y docs/yang/bbf
  -y docs/yang/iana-if-type@2026-10-23.yang
  -y docs/yang/ietf-interfaces@2018-02-20.yang
  -y docs/yang/bbf/bbf-xpon@2026-11-02.yang"
```

Valid data. The command prints the tree and exits with 0:

```sh
ydb $XPON -i -V -d <<'EOF'
interfaces:
  interface:
    - name: ct1
      type: bbf-xpon-if-type:channel-termination
      bbf-xpon:channel-termination:
        channel-termination-type: bbf-xpon-types:gpon
EOF
```

Data with errors. Each command exits with 1:

```sh
# The mandatory leaf channel-termination-type is missing.
ydb $XPON -i -V <<'EOF'
interfaces:
  interface:
    - name: ct1
      type: bbf-xpon-if-type:channel-termination
      bbf-xpon:channel-termination:
        meant-for-type-b-primary-role: true
EOF

# The interface is not a channel termination, so the `when` of the augment is false.
ydb $XPON -i -V <<'EOF'
interfaces:
  interface:
    - name: eth0
      type: iana-if-type:ethernetCsmacd
      bbf-xpon:channel-termination:
        channel-termination-type: bbf-xpon-types:gpon
EOF

# The write refuses an identity that does not exist.
ydb $XPON -i <<'EOF'
interfaces:
  interface:
    - name: ct1
      type: bbf-xpon-if-type:channel-termination
      bbf-xpon:channel-termination:
        channel-termination-type: nope
EOF
```

### Check G-PON data in a hub

A hub datastore with the same modules as its schema refuses the same errors.

```sh
yhub -l unix-abstract://xpon -d --pid-file /tmp/xpon-hub.pid \
  -D running:schema=xpon \
  --schema xpon=docs/yang/iana-if-type@2026-10-23.yang,docs/yang/ietf-interfaces@2018-02-20.yang,docs/yang/bbf/bbf-xpon@2026-11-02.yang \
  --yang-path docs/yang --yang-path docs/yang/bbf
export YDB_HUB=unix-abstract://xpon
ypeer info                                            # datastore: running (owner, schema xpon)
ypeer merge / '
interfaces:
  interface:
    - name: ct1
      type: bbf-xpon-if-type:channel-termination
      bbf-xpon:channel-termination:
        channel-termination-type: bbf-xpon-types:gpon'
ypeer get /interfaces
ypeer merge "/interfaces/interface[name=ct1]/bbf-xpon:channel-termination" \
  '{channel-termination-type: nope}'                  # refused: not a known identity
kill "$(cat /tmp/xpon-hub.pid)"
```
