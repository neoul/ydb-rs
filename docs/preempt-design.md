# An owner registration that does not take the ownership back

Status: built, in the hub, in `Peer`, in `libydbx` and in the four packages. The owner
decided the field `preempt` and the mark `restore` (2026-12-15).

## Purpose

Two providers register as owner of one path. The one with the higher priority is the owner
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

With `preempt: false`, an owner registration that a peer makes again after a loss does not
take the ownership from a provider that is alive.

## Approaches

How the hub knows that an owner registration comes from a peer that connected again. The hub
gives a new `peer_id` to each connection and keeps nothing of a lost peer.

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | The peer puts the mark `restore` on the owner registrations that it makes again | No new state in the hub. The hub believes the peer, as it does for each other field. |
| B | The peer sends its last `peer_id` in `hello`, and the hub looks for it in a list of lost peers | The hub must remember lost peers for some time. A hub that started again has no list. |
| C | The hub keeps the owner registrations of a lost peer for some time | The most state in the hub. |

When the field applies:

| | Approach | Result |
|---|---|---|
| **Chosen (owner)** | Only for an owner registration with the mark `restore` | The first owner registration of a program takes the ownership by its priority. Only a peer that comes back gives way. |
| VRRP | For each owner registration, also the first one (RFC 9568 §6.1, `Preempt_Mode`: "a starting or restarting" router) | The order in which the programs start decides the owner. |

The name and the default are those of VRRP: `Preempt_Mode`, default true (RFC 9568 §6.1). The
rule here is narrower than VRRP, as the table shows. VRRP also has a router that always
preempts (priority 255, §8.3.2). This design has no such owner registration.

## The rule

`register` has two fields for this. They are for the role `owner`:

| Field | Values | Default | Meaning |
|---|---|---|---|
| `preempt` | `true`, `false` | `true` | `false`: with `restore`, the owner registration does not take the ownership from a provider that is alive |
| `restore` | `true`, `false` | `false` | the peer makes this owner registration again after a loss. Only the peer library sets it. |

- An owner registration **waits** if it has `restore: true` and `preempt: false`, and another
  peer owns the same path when the registration comes.
- Of the owner registrations on a path that do not wait, the one with the highest priority is
  the first. Its peer owns the path. For equal priorities it is the one that was made first.
  This is the rule of today.
- If each owner registration on the path waits, the one with the highest priority stops
  waiting and is the first.
- An owner registration that is the first one time does not wait again.
- The rule is for owner registrations on the same path only. An owner registration on a longer
  path owns its part as today (longest prefix).
- Without `restore`, `preempt` does nothing. So the first owner registration of a program
  follows its priority.
- For the time `preempt_grace_ms` after its start (default 10 s, `yhub --preempt-grace`),
  the hub lets no owner registration wait. See "A hub that starts again".

| Case | Owner |
|---|---|
| backup (5) owns. primary (10, `preempt: false`) comes with `restore` | backup. primary waits |
| then backup is lost | primary |
| then backup comes again (5, `restore`) | primary. backup has the lower priority |
| backup (5) owns. primary (10, `preempt: true`) comes with `restore` | primary, as today |
| backup (5) owns, primary (10) waits. A third provider (7) registers as owner for the first time | the third provider. primary waits as long as one owner registration that does not wait is alive |
| the hub started again and has no owner registration. backup (5, `preempt: false`) comes with `restore` | backup. No other peer owns the path |
| then primary (10, `preempt: false`) comes with `restore`, in the time `preempt_grace_ms` | primary. The hub follows the priority |
| the same, but primary comes after that time | backup. primary waits |

## A hub that starts again

The name `preempt` says less than the field does: it is only about an owner registration that
a peer makes again (owner, 2026-12-15: the name stays).

A hub that starts again has no owner registrations. Each peer connects again and sets
`restore`. The hub cannot know which peer was the owner before. Without one more rule, the peer that
connects first is the owner, and a primary that comes 0.1 s later waits until the backup is
lost.

So the hub follows the priority for the time `preempt_grace_ms` after its start. An owner
registration with `preempt: false` does not wait in that time. The owner can change in that
time, each time an owner registration with a higher priority comes. After that time, an owner
registration that comes with `restore` and `preempt: false` waits.

- The default is 10 s. A peer waits 5 s at the most between two tries to connect again
  ([reconnect-design.md](reconnect-design.md)). So a peer that is alive comes in that time
  if the hub is away for a short time. The time is not measured with real programs.
- With 0, the hub has no such time. Then the peer that connects first is the owner.
- A peer that loses its connection in that time and comes back also takes the path by its
  priority.

## The provider learns its state

A provider needs to know the state of its owner registration that waits, because the program
must write its data when it becomes the owner.

- A provider is the owner of the path of its owner registration, if the hub does not tell it
  another thing. So one provider on a path gets no message.
- The hub sends a `notify` of the kind `owner` (`datastore`, `path`, `state`) to a
  provider in these cases: its new owner registration is not the first, its owner registration
  lost the path to another one, and its owner registration that was behind another one is the
  first now. The `state` is `first` or `waiting`. The message has the `reg` of the owner
  registration.
- For a new owner registration that is not the first, the message comes before the reply to
  `register`. So a peer that connects again knows the state of each owner registration before
  `Connected`.
- The program gets the event `Owner` with the number of the registration, the datastore, the
  path and the state. A provider with a lower priority also learns in this way that it took
  over.
- The state is for the same path only. A provider does not learn of an owner registration on a
  longer path that takes a part of its data.

## Data

- While an owner registration waits, the hub drops the data that the peer writes again at
  the restore (`on_not_owner: ignore`), and the local data of the peer becomes that of the hub
  ([reconnect-design.md](reconnect-design.md)). This is built.
- When the owner registration is the first later, the data of the lost owner follows its
  `on_lost`.
  The peer does not write by itself then, because its local data is that of the lost owner.
  The program writes its data when it gets `Owner` with `state: first`.

## The peer

- `Peer` keeps `preempt` in the record of a registration and sends it again with
  `restore: true`.
- `Registration` has the member `preempt`. `Registration::owner(priority)` sets it to `true`.
  `Peer::register` and `Request::Register` take the `Registration`.

## C library and packages

| | Registration | Event |
|---|---|---|
| C | `ydbx_registration` has `uint32_t flags` with `YDBX_REG_NO_PREEMPT` | `YDBX_EVENT_OWNER`, members `reg` and `state` of `ydbx_event` (`YDBX_OWNER_FIRST`, `YDBX_OWNER_WAITING`. `YDBX_OWNER_NONE`, which is 0, is for the other kinds of event) |
| C++ | `Registration::preempt` (default `true`) | `Kind::Owner`, `Event::reg`, `Event::state` (`OwnerState::First`, `OwnerState::Waiting`) |
| Python | `register(..., preempt=True)` | `"owner"`, `Event.reg`, `Event.state` (`"first"`, `"waiting"`) |
| Go | `Register(..., Registration{NoPreempt})` | `Owner`, `Event.Reg`, `Event.State` (`OwnerFirst`, `OwnerWaiting`) |
| Node | `register(..., { preempt })` | `"owner"`, `event.reg`, `event.state` (`"first"`, `"waiting"`) |

`ydbx_registration` and `ydbx_event` are part of the ABI, and the header has the value of
`YDBX_ABI_VERSION`. A `ydbx_request` of the kind `YDBX_REQ_REGISTER` takes the flag too, in
its member `registration`.

## Tests

Each row of the table of cases has a test in the hub (`ydb/src/ipc/hub/tests.rs`). Failure
cases: a provider that waits writes data (`not_owner`), and a field with a wrong type. A test
with a real hub that stops and starts again shows the events `Owner` of two peers, with
`preempt` true and false (`ydb/tests/ipc_reconnect.rs`). C, C++ and Python have the same
test with two peers. Go and Node have a test of the event.

## Remaining work

- A hub that started a short time ago follows the priority for each owner registration, also
  for a peer that lost only its own connection in that time.

- Go and Node have no test of `preempt: false` with a hub that starts again. Their peers
  connect again by themselves, so the test cannot choose which one comes first.
- A provider does not learn of an owner registration on a longer path that takes a part of its
  data.
- Not decided: if a provider can give the ownership away by itself, without `unregister`.
- The CLI `ypeer` has no option for `preempt`.
- RFC 9568 was read only for `Preempt_Mode` (§3, §6.1, §6.4.2, §6.4.3, §8.3.2).
