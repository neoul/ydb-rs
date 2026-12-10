# IPC design: a hub with providers and consumers

Status: design draft, 2026-12-10. Nothing here is built. The IPC that exists today is
described in [ipc-current.md](ipc-current.md). Items marked **open** are not decided; items
marked **my call** were proposed by the writer, not decided by the owner.

## Goal

One channel between processes that carries state (data that stays), events (data that does
not) and commands (requests with answers). A central **hub** holds the merged state. Peers
connect to it as **providers** (they own data), **consumers** (they read it) or both.

## Requirements

| # | Requirement |
|---|---|
| R1 | The hub holds the merged state of everything its providers publish. |
| R2 | A provider declares a path and owns the data there (a **claim**). A claim has an id, a message type and an ownership. |
| R3 | Claims may overlap and nest. |
| R4 | A consumer subscribes to a path; data below the path is selected by the hub. |
| R5 | Request/response with an acknowledgement, as a synchronous and an asynchronous API. |
| R6 | Stateless messaging (nothing is stored) is possible. |
| R7 | The same channel carries commands, status and other information. |
| R8 | The transport can be extended; the serialization is chosen later (JSON first). |
| R9 | The hub can be redundant (two or more processes). |
| R10 | The hub owns several `ydb` (datablock) and `yangdb` (store) instances. |

## Concepts

| Term | Meaning |
|---|---|
| **Hub** | The central process. Holds the merged state, routes messages, enforces ownership. (Other names considered: switch, bridge, broker, bus, router. Hub is neutral: it stores and routes.) |
| **Peer** | One connection to the hub, whatever its roles. |
| **Provider** | A peer role: declares claims and writes the data they cover. |
| **Consumer** | A peer role: subscribes, reads, sends requests. A peer may be provider and consumer at once. |
| **Instance** | A database the hub owns: kind `ydb` (a YAML data tree, `Ydb`) or `yangdb` (a YANG store, `Datastores`). Named. Messages address an instance and a path. |
| **Claim** | A provider's declaration `(instance, path, message type, strength)`. Replaces what the old protocol called *origin* for ownership purposes. |
| **Provider ID** | The id of the peer that made a claim. The old *origin* (last writer) becomes this for owned data. |
| **Strength** | DDS-style number that ranks claims on the same path. |
| **Merged state** | What the hub holds per instance: the union of all providers' data. |
| **Subscription** | A consumer's path (with wildcards) and options. |
| **Liveliness** | How the hub knows a peer is alive; see below. |

## Message types

| Type | Stored in the merged state | Delivered to | Use |
|---|---|---|---|
| **State** | yes (put and delete at a path) | matching subscribers; a new subscriber first gets the current content | status, configuration |
| **Event** | no | matching subscribers that exist now | notifications, telemetry samples |
| **Request / Response** | no | the owner of the path, then the answer goes back | commands (today's `whisper` is one) |

## Ownership

- The owner of a node is decided by the claims that cover it. **Longest prefix wins**: if P1
  claims `/a` and P2 claims `/a/b`, then `/a/b/**` belongs to P2 and the rest of `/a` to P1.
  (Decided.)
- Several providers may claim the **same path**. The one with the highest strength among the
  alive ones owns it, as DDS `OWNERSHIP` `EXCLUSIVE` does; the owner changes when a stronger
  claim appears, when strengths change or when the owner is lost. (Decided; DDS behavior
  taken from vendor documentation, not from the OMG text.)
- Equal strengths: the claim made first keeps ownership. (My call.)
- A write by a peer that does not own the node: the writer chooses with an option
  `reject` (the write fails with an error) or `ignore` (it is dropped, as DDS does).
  Default `reject`, because a silent drop hides mistakes. (Decided that it is optional; the
  default is my call.)
- A consumer changes data by sending a request to the owner; it does not write the state
  directly. A peer that wants to write is a provider. (Decided.)

### Liveliness

Liveliness answers "is this provider still there?". The hub learns it in two ways:

1. **The connection:** a closed or broken socket means the peer is gone at once.
2. **A lease:** each peer sends a heartbeat (or any message) within a *lease duration* it
   declared; silence for longer means it is gone even if the socket looks open (a hung
   process, a cut cable on TCP). DDS has the same idea with automatic and manual kinds; the
   kinds are not taken over here.

When a peer is lost, each of its claims is **released**: the next-strongest claim on the same
path takes over, and if there is none the path has no owner. What happens to the data the
lost provider wrote is a per-claim option `on_lost`: `remove` (delete it, subscribers see
deletes), `stale` (keep it and mark it as stale) or `keep` (keep it, as today). Default
`stale`. (The default is my call; `open`: what a "stale" mark looks like to consumers.)
Zenoh does the equivalent with liveliness tokens that turn into a Delete when dropped.

## Subscriptions

- A consumer subscribes to `(instance, path pattern)`. The hub filters: only changes under
  the pattern are sent. (Decided.)
- On subscribing a consumer may ask for the current content first, followed by a marker that
  says the content is complete, then changes; or changes only. (Modeled on gNMI's
  `sync_response` and `updates_only`; gNMI was read from vendor documentation only.)
- Pattern syntax: **open**. A path of the existing path language with `*` and `**` as in
  Zenoh key expressions is the likely choice.

## Requests, answers and acknowledgements

- A request has an id, an instance and path, a payload and options. The hub routes it to the
  owner of the path and routes the response back. No owner: an error response.
- Both APIs exist: a blocking call that returns the response (or `Timeout`), and a
  non-blocking call that returns the id and delivers the response later (callback, or a
  poll with `serve`).
- The acknowledgement has a scope, set per message by an option:
  - `back2back`: the next hop confirms. A provider's write is confirmed by the hub once it is
    applied to the merged state (and validated, for a `yangdb` instance); a request is
    confirmed by the hub once it has found the owner and queued the request.
  - `end2end`: the final destination confirms. A request is confirmed by the owner's
    response; for a write, **open**: the hub's confirmation after delivery to the matching
    subscribers, or only the hub's? (My call: for State writes `end2end` means "applied and
    queued to every matching subscriber"; it does not wait for the subscribers.)
  - `none`: no acknowledgement (my call; needed for Events and for cheap telemetry).

## The hub and its instances

- The hub owns any number of instances. A `ydb` instance is a schemaless tree; a `yangdb`
  instance is a `Datastores` store (running, candidate, startup) with a schema, so writes to
  it are validated as `Ydb` and `Datastores` already do, with locks and transactions kept in
  the hub. This removes the "YANG features are not shared" gap of the current IPC.
- Claims, subscriptions and requests carry the instance name. **Open:** how a path names its
  instance (a field of the message, or a prefix of the path), and how a `yangdb` datastore
  (running, candidate) is addressed.

### Redundancy

The hub can run as two or more processes. **Open:** the design is not decided. What is known:

- Soft state: for `ydb` instances the providers own the data, so a new hub can be refilled
  when providers reconnect and publish their claims and state again.
- Hard state: a `yangdb` instance holds data no provider owns (configuration), which is
  persisted (snapshot and log) and must be copied to the standby.
- Candidate design (not chosen): active/standby. One hub is active; a standby follows it as a
  consumer of everything (`**`) over the same protocol; peers are given a list of hub
  addresses and reconnect to the next one; who is active is decided by a lock, for example a
  file lock or a lease. Consensus (Raft and similar) is not planned: it is needed only if
  there must be no data loss and no split brain across machines.

## Layers

```
hub semantics      claims, ownership, subscriptions, requests, ack, instances
session            Hello (version, codec, roles, lease), keep-alive, reconnect
codec              message <-> bytes. JSON first; chosen per connection in Hello
transport          message channel: send and receive one byte string at a time, pluggable
  (stream transports add framing inside: length-prefixed frames, shared helper)
```

- **Transport** is a trait over a *message channel*, not a byte stream: a listener that
  accepts channels, a connector that opens one, and on a channel "send one message" and
  "receive one message" (a message is a byte string). Requirement: reliable and ordered.
  Framing is a detail of the transport that needs it. Stream transports (Unix socket file,
  Linux abstract socket, TCP, TLS) use the shared length-prefix helper (u32 big endian, as
  today); transports that keep message boundaries (WebSocket, `SOCK_SEQPACKET`, QUIC
  datagrams, a shared-memory queue) pass messages through, so there is no double length
  prefix. The three existing transports become implementations; others can be added without
  touching the layers above.
- **Codec**: JSON for now. A new codec (MessagePack, CBOR, protobuf and so on) can be added
  later. How the codec is chosen is **open**: `Hello` is read before any codec is agreed, so
  either `Hello` is always JSON, or the frame header carries a one-byte codec tag.
- The session layer adds what the current protocol lacks: a protocol version, unknown
  message types that are answered with an error instead of dropping the connection, and
  reconnection.
- **Frame header** (stream transports): today it is only the length, so it cannot grow
  without breaking the format. **Open:** whether to reserve a version/flags/codec byte
  (flags for "fragment" and "compressed").
- **Size and fairness:** the frame limit (64 MiB today, held whole in memory) must be
  configurable on the hub, so that one peer cannot make it reserve a large buffer. A large
  snapshot on a connection delays heartbeats and acks behind it, which can expire a
  liveliness lease. **Open:** split large messages into fragments, give small messages
  priority on the connection, or leave it to a multiplexing transport (QUIC, HTTP/2).

## Prior art

Read only from web search results and vendor documentation, not from the primary
specifications (which are not in `docs/standards/`):

| System | Used here for |
|---|---|
| DDS `OWNERSHIP`, `OWNERSHIP_STRENGTH`, liveliness | claims on one path ranked by strength; losing ownership when liveliness is lost |
| Zenoh key expressions, queryables, liveliness tokens | `*`/`**` patterns; request/reply; "provider gone" as a Delete |
| gNMI Subscribe (`sync_response`, `updates_only`, ON_CHANGE) | initial content, completeness marker, changes only |
| MQTT retained messages | the State/Event split: the last value stays, the rest does not |
| OVSDB `monitor` (RFC 7047) | initial content plus update notifications with conditions |
| RFC 8641 YANG-Push | the standard form of a datastore subscription, if NETCONF or gNMI is built on this |

## Decisions

| Decision | Who |
|---|---|
| Hub holds merged state; providers claim paths; consumers subscribe to paths | owner |
| Longest-prefix claim wins | owner |
| Same-path claims allowed, ranked by strength (DDS style) | owner |
| Write by a non-owner is optional: `reject` or `ignore` | owner (default `reject`: my call) |
| `back2back` and `end2end` as an option on the acknowledgement | owner (`none` and the exact meaning for State writes: my call) |
| Consumers do not write; they send requests to the owner; one peer may be both roles | owner |
| Hub owns several `ydb` and `yangdb` instances | owner |
| Hub redundancy is a goal | owner (design open) |
| Transport is pluggable; JSON first | owner |
| Transport contract is a message channel; framing is inside stream transports | my call (proposed 2026-12-10, agreed) |
| Codec negotiated in `Hello` | my call |
| Message type means message kind: State, Event, Request/Response | owner |
| Term names (hub, peer, provider, consumer, claim, strength, liveliness) | owner, DDS style |

## Remaining work

Everything below is open; nothing is implemented.

- **Instance addressing:** how messages name an instance and a `yangdb` datastore.
- **Redundancy:** choose the design (active/standby as candidate); replication of `yangdb`
  state to the standby; how peers pick a hub; how the active hub is decided.
- **Framing and codec:** how `Hello` is read before the codec is agreed (always JSON, or a
  codec tag in the frame header); whether the stream frame header gets version and flags;
  the frame size limit as a hub setting; fragmentation or priority so that large messages do
  not delay heartbeats and acks. These are inferred from the structure, not tested or
  compared with other systems.
- **Pattern syntax** for subscriptions and claims; whether claims can use wildcards.
- **`on_lost` default and the "stale" mark;** lease duration defaults and the heartbeat
  interval.
- **`end2end` for State writes:** what exactly is confirmed.
- **Equal strengths:** the rule above (first claim wins) is a proposal.
- **Events:** delivery guarantee (at most once is assumed), ordering across subscribers, and
  whether an Event may carry an ack.
- **Backpressure:** queue limits per peer and what the hub does with a slow consumer (the
  current code has no limit).
- **Security:** authentication, authorization of claims (who may claim which path), TLS. The
  current TCP transport has none.
- **Migration:** what happens to the current `Ydb::connect`, `serve`, `sync`, `whisper_*`,
  the C ABI and the bindings; the old wire format is not kept.
- **Standards and prior art not read:** the OMG DDS specification, the Zenoh specification,
  the gNMI specification, RFC 7047, RFC 8641 and RFC 8639. Download and read them
  (`docs/standards/`) before the corresponding part is built.
- **Datastores in the hub:** how the `Datastores` locks of a session map to peers (a peer is
  a session) and whether commands such as `lock`, `commit` and `edit-config` become
  requests.
