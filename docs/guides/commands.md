# Command guide

This guide shows the commands of ydb-rs with short examples. Each command prints all its
options with `--help`.

| Command | What it does |
|---|---|
| `ydb` | Reads, writes and checks one data tree in one process. No hub is necessary. |
| `yhub` | The hub. It keeps the datastores and connects the peers. |
| `ypeer` | A peer. It connects to a hub to read, write, watch and call. |
| `yangcheck` | An example program. It loads each YANG module of a directory and shows the errors and warnings. |

## Build

Run the commands from the root of the repository.

```sh
cargo build --release -p ydb --bins --example yangcheck
export PATH=$PWD/target/release:$PWD/target/release/examples:$PATH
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
ydb -f /tmp/sys.yaml --delete /system/ntp -s          # the tree after the delete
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
ypeer watch '/system/**' --no-initial -c 1 &          # prints the next change, then stops
sleep 0.5
ypeer merge /system '{hostname: r2}'
wait
kill "$(cat /tmp/demo-hub.pid)"
```

## Load test of the BBF modules

The Broadband Forum modules are in `docs/yang/bbf/`. They import IETF and IANA modules
from `docs/yang/`, so give both directories. The sources of the modules are in
[yang/README.md](../yang/README.md).

### Load each module

```sh
yangcheck docs/yang/bbf docs/yang
```

The last line gives `411 files: 410 ok (0 with warnings), 1 failed`.
`bbf-eth-oam-interfaces` fails because its import `itut-eth-oam` is not public.

### Check G-PON data with ydb

The set of modules for a G-PON channel termination:

```sh
XPON="-Y docs/yang -Y docs/yang/bbf
  -y docs/yang/iana-if-type@2026-10-23.yang
  -y docs/yang/ietf-interfaces@2018-02-20.yang
  -y docs/yang/bbf/bbf-xpon@2026-11-02.yang"
ydb $XPON -t | head -20                               # the tree of the modules
```

Valid data. The command prints the tree and exits with 0:

```sh
ydb $XPON -i -V -s <<'EOF'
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
