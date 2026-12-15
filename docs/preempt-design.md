# A claim that does not take the ownership back

Status: built, in the hub, in `Peer`, in `libydbx` and in the four packages. The owner
decided the field `preempt` and the mark `restore` (2026-12-15).

## Purpose

Two providers claim one path. The one with the higher priority is the owner
([ipc-design.md](ipc-design.md)). When it is lost, the other one is the owner. When the
first one [connects again](reconnect-design.md), it takes the ownership back at once,
because its priority is higher. The data then changes owner two times for one loss.

```text
primary (10) owns /svc       backup (5) waits
primary is lost              backup owns /svc
primary connects again       today: primary owns /svc again
                             with preempt false: backup stays the owner
backup is lost               primary owns /svc
```

With `preempt: false`, a claim that a peer makes again after a loss does not take the
ownership from a provider that is alive.

## Approaches

How the hub knows that a claim comes from a peer that connected again. The hub gives a new
`peer_id` to each connection and keeps nothing of a lost peer.

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | The peer puts the mark `restore` on the claims that it makes again | No new state in the hub. The hub believes the peer, as it does for each other field. |
| B | The peer sends its last `peer_id` in `hello`, and the hub looks for it in a list of lost peers | The hub must remember lost peers for some time. A hub that started again has no list. |
| C | The hub keeps the claims of a lost peer for some time | The most state in the hub. |

When the field applies:

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | Only for a claim with the mark `restore` | The first claim of a program takes the ownership by its priority. Only a peer that comes back gives way. |
| VRRP | For each claim, also the first one (RFC 9568 §6.1, `Preempt_Mode`: "a starting or restarting" router) | The order in which the programs start decides the owner. |

The name and the default are those of VRRP: `Preempt_Mode`, default true (RFC 9568 §6.1). The
rule here is narrower than VRRP, as the table shows. VRRP also has a router that always
preempts (priority 255, §8.3.2). This design has no such claim.

## The rule

`claim` gets two fields:

| Field | Values | Default | Meaning |
|---|---|---|---|
| `preempt` | `true`, `false` | `true` | `false`: with `restore`, the claim does not take the ownership from a provider that is alive |
| `restore` | `true`, `false` | `false` | the peer makes this claim again after a loss. Only the peer library sets it. |

- A claim **waits** if it has `restore: true` and `preempt: false`, and another peer owns
  the same path when the claim comes.
- The owner of a path is the claim with the highest priority of the claims on that path that
  do not wait. For equal priorities it is the claim that was made first. This is the rule of
  today.
- If each claim on the path waits, the one with the highest priority stops waiting and is
  the owner.
- A claim that is the owner one time does not wait again.
- The rule is for claims on the same path only. A claim on a longer path owns its part as
  today (longest prefix).
- Without `restore`, `preempt` does nothing. So the first claim of a program follows its
  priority.

| Case | Owner |
|---|---|
| backup (5) owns. primary (10, `preempt: false`) comes with `restore` | backup. primary waits |
| then backup is lost | primary |
| then backup comes again (5, `restore`) | primary. backup has the lower priority |
| backup (5) owns. primary (10, `preempt: true`) comes with `restore` | primary, as today |
| backup (5) owns, primary (10) waits. A third provider (7) claims for the first time | the third provider. primary waits as long as one claim that does not wait is alive |
| the hub started again and has no claim. primary (10, `preempt: false`) comes with `restore` | primary. No other peer owns the path |
| then backup (5, `preempt: false`) comes with `restore` | primary. backup has the lower priority |

After a hub started again, the peer that comes first owns the path until a claim with a
higher priority that does not wait comes.

## The provider learns its state

A claim that waits needs to know its state, because the program must write its data when
it becomes the owner.

- A provider is the owner of the path of its claim, if the hub does not tell it another
  thing. So one provider on a path gets no message.
- The hub sends a `notify` of the kind `owner` (`datastore`, `path`, `owner`) to a
  provider in these cases: its new claim is not the owner, its claim lost the path to
  another claim, and its claim that was behind another one is the owner now. The message
  belongs to no subscription, so its `sub` is 0.
- For a new claim that is not the owner, the message comes before the reply to `claim`.
  So a peer that connects again knows the state of each claim before `Connected`.
- The program gets the event `Owner` with the datastore, the path and the state. A claim
  with a lower priority also learns in this way that it took over.
- The state is for the same path only. A provider does not learn of a claim on a longer
  path that takes a part of its data.

## Data

- While a claim waits, the hub drops the data that the peer writes again at the restore
  (`on_not_owner: ignore`), and the local data of the peer becomes that of the hub
  ([reconnect-design.md](reconnect-design.md)). This is built.
- When the claim becomes the owner later, the data of the lost owner follows its `on_lost`.
  The peer does not write by itself then, because its local data is that of the lost owner.
  The program writes its data when it gets `Owner` with `owner: true`.

## The peer

- `Peer` keeps `preempt` in the record of a claim and sends it again with `restore: true`.
- `claim_with(datastore, path, priority, on_lost, preempt)` takes the option. `claim` stays
  and means `preempt: true`. `Request::Claim` has the member `preempt`.

## C library and packages

| | Claim | Event |
|---|---|---|
| C | `ydbx_claim` has `uint32_t flags` with `YDBX_NO_PREEMPT` | `YDBX_EVENT_OWNER`, member `owner` of `ydbx_event` |
| C++ | `claim(..., bool preempt = true)` | `Kind::Owner`, `Event::owner` |
| Python | `claim(..., preempt=True)` | `"owner"`, `Event.owner` |
| Go | `ClaimWith(..., ClaimOptions{NoPreempt})` | `Owner`, `Event.Owner` |
| Node | `claim(..., { preempt })` | `"owner"`, `event.owner` |

`ydbx_claim` and `ydbx_event` changed, so `YDBX_ABI_VERSION` is 5. A `ydbx_request` of the
kind `YDBX_REQ_CLAIM` takes the flag too.

## Tests

Each row of the table of cases has a test in the hub (`ydb/src/ipc/hub/tests.rs`). Failure
cases: a claim that waits writes data (`not_owner`), and a field with a wrong type. A test
with a real hub that stops and starts again shows the events `Owner` of two peers, with
`preempt` true and false (`ydb/tests/ipc_reconnect.rs`). C, C++ and Python have the same
test with two peers. Go and Node have a test of the event.

## Remaining work

- Go and Node have no test of `preempt: false` with a hub that starts again. Their peers
  connect again by themselves, so the test cannot choose which one comes first.
- A provider does not learn of a claim on a longer path that takes a part of its data.
- Not decided: if a provider can give the ownership away by itself, without `unclaim`.
- The CLI `ypeer` has no option for `preempt`.
- RFC 9568 was read only for `Preempt_Mode` (§3, §6.1, §6.4.2, §6.4.3, §8.3.2).
