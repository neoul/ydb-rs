//! A peer of the hub (docs/ipc-design.md): connect, claim paths, write
//! state, subscribe, send requests and answer them.
//!
//! The calls that wait for the hub (`claim`, `write`, `request`, ...) serve
//! the connection while they wait; what arrives meanwhile (changes, requests
//! to answer) is kept and returned by [`Peer::poll`]. A peer that has nothing
//! to send must call [`Peer::poll`] at least every `lease / 3` so that its
//! `ping` is sent; the hub drops a peer that is silent for its lease.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use mio::{Events, Interest, Poll, Token};

use super::addr::Address;
use super::message::{Ack, Code, Message, OnLost, Op, Reply};
use super::session::{Hello, Range, Role, Session};
use super::transport::{self, Channel, Limits, Queued};
use super::wire::{self, Value};
use crate::error::{Error, Result};

/// How a peer introduces itself.
#[derive(Clone, Debug)]
pub struct PeerOptions {
    /// The name of the peer; several peers may share it.
    pub name: String,
    /// The peer owns data and answers requests.
    pub provider: bool,
    /// The peer reads state and sends requests.
    pub consumer: bool,
    /// The lease the peer asks for; the hub may change it.
    pub lease_ms: Option<u64>,
    /// How long to wait for the hub's `welcome`.
    pub connect_timeout: Duration,
}

impl PeerOptions {
    /// A provider and consumer called `name`.
    pub fn new(name: impl Into<String>) -> PeerOptions {
        PeerOptions {
            name: name.into(),
            provider: true,
            consumer: true,
            lease_ms: None,
            connect_timeout: Duration::from_secs(5),
        }
    }
}

/// A peer as the hub describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerSummary {
    /// The id the hub issued.
    pub id: String,
    /// The name the peer chose.
    pub name: String,
    /// `provider` and/or `consumer`.
    pub roles: Vec<String>,
    /// `unix`, `unix-abstract` or `tcp`.
    pub transport: String,
    /// What the transport knows: `address`, and `pid`, `uid`, `gid` for Unix sockets.
    pub info: Vec<(String, String)>,
}

/// A request to answer with [`Peer::respond`] or [`Peer::respond_error`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingRequest {
    /// The requester's peer id (set by the hub).
    pub from: String,
    /// The requester's id for the request.
    pub id: u64,
    /// The datastore of the hub.
    pub datastore: String,
    /// The requested path.
    pub path: String,
    /// Time left, as the hub counts it.
    pub timeout_ms: u64,
    /// The payload as YAML.
    pub payload: Option<String>,
}

/// What the hub sends that no call was waiting for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A change under a subscription.
    State {
        /// The subscription (the number [`Peer::subscribe`] returned).
        sub: u64,
        /// Where the change is.
        path: String,
        /// The new content as YAML; `None` for a delete.
        yaml: Option<String>,
    },
    /// An event under a subscription.
    Event {
        /// The subscription.
        sub: u64,
        /// Where the event happened.
        path: String,
        /// The payload as YAML.
        yaml: Option<String>,
    },
    /// The data at and below `path` belongs to a provider that is gone.
    Stale {
        /// The subscription.
        sub: u64,
        /// The top of the stale data.
        path: String,
    },
    /// The initial content of the subscription is complete.
    Synced {
        /// The subscription.
        sub: u64,
    },
    /// A request to answer with [`Peer::respond`] or [`Peer::respond_error`].
    Request(IncomingRequest),
    /// The requester gave up (or is gone).
    Cancelled {
        /// The requester's peer id.
        from: String,
        /// The request id.
        id: u64,
    },
    /// The hub refused or did not understand a message.
    Error {
        /// The error code.
        code: String,
        /// The explanation for people.
        message: String,
    },
}

/// The answer of [`Peer::get`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    /// The content as YAML; `None` if there is nothing at the path.
    pub yaml: Option<String>,
    /// The paths whose data belongs to a provider that is gone, at, above or below the
    /// path that was read.
    pub stale: Vec<String>,
}

/// A datastore of the hub, as the hub lists it in its welcome message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatastoreInfo {
    /// The name that messages use to select the datastore.
    pub name: String,
    /// `provider` or `session`.
    pub write_mode: String,
    /// The name of the schema of the datastore, if it has one.
    pub schema: Option<String>,
}

/// A connection to the hub.
pub struct Peer {
    chan: Box<dyn Channel>,
    poll: Poll,
    events: Events,
    id: String,
    hub_id: String,
    datastores: Vec<DatastoreInfo>,
    lease: Duration,
    heartbeat: Duration,
    last_sent: Instant,
    last_heard: Instant,
    next_id: u64,
    inbox: VecDeque<Incoming>,
    closed: bool,
}

fn remote(code: Code, message: String) -> Error {
    Error::Remote {
        code: code.as_str().to_owned(),
        message,
    }
}

fn yaml_of(v: &Option<Value>) -> Option<String> {
    v.as_ref().map(wire::emit)
}

fn value_of(yaml: &str) -> Result<Value> {
    wire::parse(yaml, &wire::Limits::default()).map_err(|e| Error::Yaml(e.to_string()))
}

impl Peer {
    /// Connect to the hub at `addr` and say hello.
    pub fn connect(addr: &str, opts: PeerOptions) -> Result<Peer> {
        let a: Address = addr.parse()?;
        let mut roles = Vec::new();
        if opts.provider {
            roles.push(Role::Provider);
        }
        if opts.consumer {
            roles.push(Role::Consumer);
        }
        let mut chan = transport::transport_for(&a).connect(&a, Limits::default())?;
        let poll = Poll::new()?;
        poll.registry()
            .register(chan.source(), Token(0), Interest::READABLE)?;
        let now = Instant::now();
        let mut peer = Peer {
            chan,
            poll,
            events: Events::with_capacity(64),
            id: String::new(),
            hub_id: String::new(),
            datastores: Vec::new(),
            lease: Duration::from_secs(10),
            heartbeat: Duration::from_secs(3),
            last_sent: now,
            last_heard: now,
            next_id: 1,
            inbox: VecDeque::new(),
            closed: false,
        };
        let hello = Hello {
            proto: Range { min: 1, max: 1 },
            name: opts.name,
            roles,
            codecs: vec!["yaml".into()],
            lease_ms: opts.lease_ms,
            max_frame: 16 * 1024 * 1024,
            features: Vec::new(),
        };
        peer.send(&Message::Session(Session::Hello(hello)))?;
        let deadline = Instant::now() + opts.connect_timeout;
        loop {
            let mut msgs = peer.receive(deadline)?;
            if !msgs.is_empty() {
                return match msgs.remove(0) {
                    Message::Session(Session::Welcome(w)) => {
                        peer.id = w.peer_id;
                        peer.hub_id = w.hub_id;
                        peer.lease = Duration::from_millis(w.lease_ms);
                        peer.heartbeat = Duration::from_millis(w.heartbeat_ms.max(1));
                        peer.datastores = w
                            .datastores
                            .into_iter()
                            .map(|i| DatastoreInfo {
                                name: i.name,
                                write_mode: i.write_mode,
                                schema: i.schema,
                            })
                            .collect();
                        Ok(peer)
                    }
                    Message::Session(Session::Error(e)) => Err(Error::Remote {
                        code: e.code.as_str().to_owned(),
                        message: e.message,
                    }),
                    other => Err(Error::Protocol(format!(
                        "the hub answered hello with {other:?}"
                    ))),
                };
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
        }
    }

    /// The id the hub issued.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The id of the hub.
    pub fn hub_id(&self) -> &str {
        &self.hub_id
    }

    /// The datastores of the hub, in the order that the hub lists them.
    pub fn datastores(&self) -> &[DatastoreInfo] {
        &self.datastores
    }

    /// The lease the hub settled on.
    pub fn lease(&self) -> Duration {
        self.lease
    }

    fn send(&mut self, m: &Message) -> Result<()> {
        if self.closed {
            return Err(Error::NotConnected("the hub closed the connection".into()));
        }
        match self.chan.send(m.to_bytes())? {
            Queued::Ok => {}
            Queued::Full => return Err(Error::Io(io::Error::other("send queue is full"))),
        }
        self.last_sent = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.chan.flush()? {
            if Instant::now() > deadline {
                return Err(Error::Timeout);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    /// Wait up to `deadline` for messages from the hub; send a `ping` when
    /// idle and fail when the hub has been silent too long.
    fn receive(&mut self, deadline: Instant) -> Result<Vec<Message>> {
        let now = Instant::now();
        let ping_in = (self.lease / 3).saturating_sub(now.duration_since(self.last_sent));
        let wait = deadline
            .saturating_duration_since(now)
            .min(ping_in)
            .min(Duration::from_millis(200));
        match self.poll.poll(&mut self.events, Some(wait)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
        let mut raw = Vec::new();
        let open = self.chan.receive(&mut raw).unwrap_or(false);
        let mut out = Vec::new();
        for r in raw {
            self.last_heard = Instant::now();
            let text = std::str::from_utf8(&r)
                .map_err(|_| Error::Protocol("the hub sent text that is not UTF-8".into()))?;
            match Message::from_text(text, &wire::Limits::default()) {
                Ok(Message::Session(Session::Ping { .. })) => {}
                Ok(m) => out.push(m),
                Err(e) => return Err(Error::Protocol(e.message)),
            }
        }
        if !open {
            self.closed = true;
            if out.is_empty() {
                return Err(Error::NotConnected("the hub closed the connection".into()));
            }
        }
        let now = Instant::now();
        if now.duration_since(self.last_heard) > self.heartbeat * 3 {
            self.closed = true;
            return Err(Error::NotConnected(
                "the hub was silent for too long".into(),
            ));
        }
        if now.duration_since(self.last_sent) >= self.lease / 3 && !self.closed {
            self.send(&Message::Session(Session::Ping { mid: None }))?;
        }
        Ok(out)
    }

    fn keep(&mut self, m: Message) {
        let i = match m {
            Message::State {
                sub: Some(sub),
                path,
                op,
                payload,
                ..
            } => Incoming::State {
                sub,
                path,
                yaml: if op == Op::Delete {
                    None
                } else {
                    yaml_of(&payload)
                },
            },
            Message::Event {
                sub: Some(sub),
                path,
                payload,
                ..
            } => Incoming::Event {
                sub,
                path,
                yaml: yaml_of(&payload),
            },
            Message::Stale { sub, path, .. } => Incoming::Stale { sub, path },
            Message::Synced { sub } => Incoming::Synced { sub },
            Message::Request {
                id,
                from,
                datastore,
                path,
                timeout_ms,
                payload,
            } => Incoming::Request(IncomingRequest {
                from: from.unwrap_or_default(),
                id,
                datastore,
                path,
                timeout_ms: timeout_ms.unwrap_or(0),
                payload: yaml_of(&payload),
            }),
            Message::Cancel { id, from } => Incoming::Cancelled {
                from: from.unwrap_or_default(),
                id,
            },
            Message::Session(Session::Error(e)) => Incoming::Error {
                code: e.code.as_str().to_owned(),
                message: e.message,
            },
            other => {
                log::debug!("ypeer: ignoring {other:?}");
                return;
            }
        };
        self.inbox.push_back(i);
    }

    /// Wait for the reply to `id`, keeping everything else.
    fn wait_reply(&mut self, id: u64, timeout: Duration) -> Result<Reply> {
        self.wait_content(id, timeout).map(|(r, _)| r)
    }

    /// Like `wait_reply`, with the `stale` paths of a `response` to `get`.
    fn wait_content(&mut self, id: u64, timeout: Duration) -> Result<(Reply, Vec<String>)> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut found = None;
            // Messages that arrived with the reply are kept, not dropped.
            for m in self.receive(deadline)? {
                match m {
                    Message::Ack(r) if r.id == id && found.is_none() => {
                        found = Some((r, Vec::new()))
                    }
                    Message::Response { reply, stale, .. } if reply.id == id && found.is_none() => {
                        found = Some((reply, stale))
                    }
                    other => self.keep(other),
                }
            }
            if let Some((r, stale)) = found {
                return match r.result {
                    Ok(_) => Ok((r, stale)),
                    Err((c, msg)) => Err(remote(c, msg)),
                };
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
        }
    }

    fn call(&mut self, build: impl FnOnce(u64) -> Message) -> Result<Reply> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&build(id))?;
        self.wait_reply(id, Duration::from_secs(10))
    }

    /// Claim `path` (and everything below it) in `datastore`.
    pub fn claim(
        &mut self,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: &str,
    ) -> Result<()> {
        let on_lost = match on_lost {
            "remove" => OnLost::Remove,
            "stale" => OnLost::Stale,
            "keep" => OnLost::Keep,
            o => {
                return Err(Error::InvalidValue(format!(
                    "on_lost is remove, stale or keep, not `{o}`"
                )))
            }
        };
        self.call(|id| Message::Claim {
            id: Some(id),
            datastore: datastore.into(),
            path: path.into(),
            priority,
            on_lost,
        })
        .map(|_| ())
    }

    /// Give up a claim; what happens to the data is the claim's `on_lost`.
    pub fn unclaim(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.call(|id| Message::Unclaim {
            id: Some(id),
            datastore: datastore.into(),
            path: path.into(),
        })
        .map(|_| ())
    }

    /// Merge `yaml` at `path`. `ignore` drops the write silently when this
    /// peer does not own the path.
    pub fn write(&mut self, datastore: &str, path: &str, yaml: &str, ignore: bool) -> Result<()> {
        let payload = Some(value_of(yaml)?);
        self.call(|id| Message::State {
            id: Some(id),
            ack: Ack::Back2Back,
            datastore: datastore.into(),
            path: path.into(),
            op: Op::Merge,
            payload,
            sub: None,
            ignore,
        })
        .map(|_| ())
    }

    /// Delete the node at `path`.
    pub fn delete(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.call(|id| Message::State {
            id: Some(id),
            ack: Ack::Back2Back,
            datastore: datastore.into(),
            path: path.into(),
            op: Op::Delete,
            payload: None,
            sub: None,
            ignore: false,
        })
        .map(|_| ())
    }

    /// Send an event (not stored) under `path`.
    pub fn event(&mut self, datastore: &str, path: &str, yaml: &str) -> Result<()> {
        let payload = Some(value_of(yaml)?);
        self.call(|id| Message::Event {
            id: Some(id),
            datastore: datastore.into(),
            path: path.into(),
            payload,
            sub: None,
        })
        .map(|_| ())
    }

    /// Subscribe to `pattern`; the returned number tags what arrives for it.
    /// With `initial`, the current content comes first, then `Synced`.
    pub fn subscribe(&mut self, datastore: &str, pattern: &str, initial: bool) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Message::Subscribe {
            id,
            datastore: datastore.into(),
            path: pattern.into(),
            initial,
        })?;
        self.wait_reply(id, Duration::from_secs(10))?;
        Ok(id)
    }

    /// End a subscription.
    pub fn unsubscribe(&mut self, sub: u64) -> Result<()> {
        self.call(|id| Message::Unsubscribe { id: Some(id), sub })
            .map(|_| ())
    }

    /// The content at `path` now, read once with the message `get`. The answer also
    /// names the stale paths that touch it.
    pub fn get(&mut self, datastore: &str, path: &str) -> Result<Content> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Message::Get {
            id,
            datastore: datastore.into(),
            path: path.into(),
        })?;
        let (reply, stale) = self.wait_content(id, Duration::from_secs(10))?;
        Ok(Content {
            yaml: yaml_of(&reply.result.ok().flatten()),
            stale,
        })
    }

    /// Send a request to the owner of `path` and wait for the answer (YAML).
    pub fn request(
        &mut self,
        datastore: &str,
        path: &str,
        yaml: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let payload = yaml.map(value_of).transpose()?;
        let id = self.next_id;
        self.next_id += 1;
        let ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        self.send(&Message::Request {
            id,
            from: None,
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: Some(ms),
            payload,
        })?;
        // The hub answers `timeout` itself; wait a little longer than it.
        let r = self.wait_reply(id, timeout + Duration::from_secs(2))?;
        Ok(r.result.ok().flatten().map(|v| wire::emit(&v)))
    }

    /// Answer a request.
    pub fn respond(&mut self, req: &IncomingRequest, yaml: Option<&str>) -> Result<()> {
        let payload = yaml.map(value_of).transpose()?;
        self.send(&Message::Response {
            to: Some(req.from.clone()),
            stale: Vec::new(),
            reply: Reply {
                id: req.id,
                response: true,
                result: Ok(payload),
            },
        })
    }

    /// Answer a request with an error (`denied`, `invalid`, ...).
    pub fn respond_error(
        &mut self,
        req: &IncomingRequest,
        code: &str,
        message: &str,
    ) -> Result<()> {
        let code = Code::parse(code)
            .ok_or_else(|| Error::InvalidValue(format!("unknown error code `{code}`")))?;
        self.send(&Message::Response {
            to: Some(req.from.clone()),
            stale: Vec::new(),
            reply: Reply {
                id: req.id,
                response: true,
                result: Err((code, message.to_owned())),
            },
        })
    }

    /// The peers the hub knows, all or those called `name`.
    pub fn peers(&mut self, name: Option<&str>) -> Result<Vec<PeerSummary>> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Message::Peers {
            id,
            name: name.map(str::to_owned),
        })?;
        let r = self.wait_reply(id, Duration::from_secs(10))?;
        let Some(Value::Map(m)) = r.result.ok().flatten() else {
            return Err(Error::Protocol("`peers` answered without a list".into()));
        };
        let list = m
            .iter()
            .find(|(k, _)| k == "peers")
            .and_then(|(_, v)| v.as_list())
            .ok_or_else(|| Error::Protocol("`peers` answered without a list".into()))?;
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        Ok(list
            .iter()
            .map(|p| PeerSummary {
                id: s(p, "id"),
                name: s(p, "name"),
                roles: p
                    .get("roles")
                    .and_then(Value::as_list)
                    .map(|l| {
                        l.iter()
                            .filter_map(|r| r.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                transport: s(p, "transport"),
                info: match p.get("info") {
                    Some(Value::Map(i)) => i
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                        .collect(),
                    _ => Vec::new(),
                },
            })
            .collect())
    }

    /// Serve the connection for up to `timeout` and return what arrived that
    /// no call was waiting for. Returns early when something arrived.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<Incoming>> {
        let deadline = Instant::now() + timeout;
        loop {
            if !self.inbox.is_empty() {
                return Ok(self.inbox.drain(..).collect());
            }
            match self.receive(deadline) {
                Ok(msgs) => {
                    for m in msgs {
                        self.keep(m);
                    }
                }
                Err(e) => {
                    return if self.inbox.is_empty() {
                        Err(e)
                    } else {
                        Ok(self.inbox.drain(..).collect())
                    }
                }
            }
            if Instant::now() >= deadline && self.inbox.is_empty() {
                return Ok(Vec::new());
            }
        }
    }
}
