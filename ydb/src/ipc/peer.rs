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
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};

use super::addr::Address;
use super::message::{Code, Message, Notice, Reply};
use super::op::{Ack, Change, EditKind, OnLost, Operation};
use super::session::{Hello, Range, Role, Session};
use super::transport::{self, Channel, Limits, Queued};
use super::wire::{self, Value};
use crate::error::ErrorDetail;
use crate::error::{Error, Result};
use crate::ipc::session::{check_max_frame, STANDARD_MAX_FRAME};
use crate::{Edit, EditOp};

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
    /// Largest message of this peer: 16 MiB by default, at most 32 MiB. The connection uses
    /// the smaller of this value and the value of the hub.
    pub max_frame: usize,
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
            max_frame: STANDARD_MAX_FRAME,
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
pub struct IncomingCall {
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
    Change {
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
    /// A call to answer with [`Peer::respond`] or [`Peer::respond_error`].
    Call(IncomingCall),
    /// The caller gave up (or is gone).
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
    /// The version of the datastore. It changes when the configuration changes. Give it
    /// to [`Peer::edit_if`]. Compare it only for equality.
    pub version: String,
}

/// A datastore of the hub, as the hub lists it in its welcome message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatastoreInfo {
    /// The name that messages use to select the datastore.
    pub name: String,
    /// `owner` or `any`.
    pub write_permission: String,
    /// The name of the schema of the datastore, if it has one.
    pub schema: Option<String>,
    /// `all`, or `config`: it holds no `config false` node.
    pub content: String,
    /// The datastore that holds the configuration which this one shows in use.
    pub config_from: Option<String>,
    /// `add`: the hub adds default values to `call` and `event` messages. With `keep`, the
    /// program that gets a message adds them itself.
    pub message_defaults: String,
    /// The datastore that a `commit` of this candidate changes.
    pub commit_to: Option<String>,
}

/// A `timerfd` of one shot.
struct Timer(OwnedFd);

impl Timer {
    fn new() -> io::Result<Timer> {
        let flags = libc::TFD_NONBLOCK | libc::TFD_CLOEXEC;
        // SAFETY: the call takes no pointer.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the fd is new, and nothing else owns it.
        Ok(Timer(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Expire after `wait`. This clears an expiry that was not read.
    fn set(&self, wait: Duration) {
        // zero would disarm the timer
        let wait = wait.max(Duration::from_nanos(1));
        // SAFETY: all zero is a valid `itimerspec`.
        let mut t: libc::itimerspec = unsafe { std::mem::zeroed() };
        t.it_value.tv_sec = wait.as_secs() as libc::time_t;
        t.it_value.tv_nsec = wait.subsec_nanos() as libc::c_long;
        // SAFETY: the fd is a timerfd, and `t` is valid for the call.
        let r = unsafe { libc::timerfd_settime(self.0.as_raw_fd(), 0, &t, std::ptr::null_mut()) };
        debug_assert_eq!(r, 0, "{}", io::Error::last_os_error());
    }
}

/// A connection to the hub.
pub struct Peer {
    /// The `max_frame` of the handshake.
    max_frame: usize,
    chan: Box<dyn Channel>,
    poll: Poll,
    events: Events,
    /// Makes the fd of `poll` readable when there is work and the socket has nothing.
    timer: Timer,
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

fn remote(code: Code, message: String, detail: Option<Box<ErrorDetail>>) -> Error {
    Error::Remote {
        code: code.as_str().to_owned(),
        message,
        detail,
    }
}

fn yaml_of(v: &Option<Value>) -> Option<String> {
    v.as_ref().map(wire::emit)
}

/// Read the YAML that a program gives. `send` checks the size of the message.
fn value_of(yaml: &str) -> Result<Value> {
    wire::parse(yaml, &wire::Limits::frame(usize::MAX)).map_err(|e| Error::Yaml(e.to_string()))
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
        check_max_frame(opts.max_frame)?;
        let mut chan = transport::transport_for(&a).connect(&a, Limits::default())?;
        let poll = Poll::new()?;
        poll.registry()
            .register(chan.source(), Token(0), Interest::READABLE)?;
        let timer = Timer::new()?;
        poll.registry().register(
            &mut SourceFd(&timer.0.as_raw_fd()),
            Token(1),
            Interest::READABLE,
        )?;
        let now = Instant::now();
        let mut peer = Peer {
            chan,
            poll,
            events: Events::with_capacity(64),
            timer,
            id: String::new(),
            hub_id: String::new(),
            datastores: Vec::new(),
            lease: Duration::from_secs(10),
            heartbeat: Duration::from_secs(3),
            last_sent: now,
            last_heard: now,
            next_id: 1,
            max_frame: opts.max_frame,
            inbox: VecDeque::new(),
            closed: false,
        };
        let hello = Hello {
            proto: Range { min: 1, max: 1 },
            name: opts.name,
            roles,
            codecs: vec!["yaml".into()],
            lease_ms: opts.lease_ms,
            max_frame: opts.max_frame,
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
                        peer.max_frame = w.max_frame;
                        peer.lease = Duration::from_millis(w.lease_ms);
                        peer.heartbeat = Duration::from_millis(w.heartbeat_ms.max(1));
                        peer.datastores = w
                            .datastores
                            .into_iter()
                            .map(|i| DatastoreInfo {
                                name: i.name,
                                write_permission: i.write_permission,
                                schema: i.schema,
                                content: i.content,
                                config_from: i.config_from,
                                message_defaults: i.message_defaults,
                                commit_to: i.commit_to,
                            })
                            .collect();
                        // the lease is known now
                        peer.arm();
                        Ok(peer)
                    }
                    Message::Session(Session::Error(e)) => Err(Error::Remote {
                        code: e.code.as_str().to_owned(),
                        message: e.message,
                        detail: None,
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

    /// Where a program that works with `datastore` reads its configuration: the
    /// `config_from` of the datastore, or else the datastore itself. `None` if the hub has
    /// no such datastore.
    pub fn config_datastore(&self, datastore: &str) -> Option<&str> {
        let d = self.datastores.iter().find(|d| d.name == datastore)?;
        Some(d.config_from.as_deref().unwrap_or(&d.name))
    }

    /// The lease the hub settled on.
    pub fn lease(&self) -> Duration {
        self.lease
    }

    /// A file descriptor for the event loop of the program. When it is readable, call
    /// [`Peer::poll`] with `Duration::ZERO`. It becomes readable when a message arrives,
    /// when a message waits in the peer, and when a `ping` is due. It stays readable after
    /// the connection is lost. Only watch it: do not read, write or close it.
    pub fn fd(&self) -> RawFd {
        self.poll.as_raw_fd()
    }

    /// Set the timer for what [`Peer::fd`] must tell next.
    fn arm(&self) {
        let wait = if self.closed || !self.inbox.is_empty() {
            Duration::ZERO
        } else {
            (self.lease / 3).saturating_sub(self.last_sent.elapsed())
        };
        self.timer.set(wait);
    }

    fn send(&mut self, m: &Message) -> Result<()> {
        if self.closed {
            return Err(Error::NotConnected("the hub closed the connection".into()));
        }
        let bytes = m.to_bytes();
        if bytes.len() > self.max_frame {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "message of {} bytes is larger than {}",
                    bytes.len(),
                    self.max_frame
                ),
            )));
        }
        match self.chan.send(bytes)? {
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
        self.arm();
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
            match Message::from_text(text, &wire::Limits::frame(self.max_frame)) {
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
            Message::Notify { sub, notice } => match notice {
                Notice::Change {
                    path,
                    delete,
                    payload,
                    ..
                } => Incoming::Change {
                    sub,
                    path,
                    yaml: if delete { None } else { yaml_of(&payload) },
                },
                Notice::Event { path, payload, .. } => Incoming::Event {
                    sub,
                    path,
                    yaml: yaml_of(&payload),
                },
                Notice::Stale { path, .. } => Incoming::Stale { sub, path },
                Notice::Synced => Incoming::Synced { sub },
            },
            Message::Request {
                id: Some(id),
                from,
                op:
                    Operation::Call {
                        datastore,
                        path,
                        timeout_ms,
                        payload,
                    },
            } => Incoming::Call(IncomingCall {
                from: from.unwrap_or_default(),
                id,
                datastore,
                path,
                timeout_ms: timeout_ms.unwrap_or(0),
                payload: yaml_of(&payload),
            }),
            Message::Request {
                from,
                op: Operation::Cancel { target },
                ..
            } => Incoming::Cancelled {
                from: from.unwrap_or_default(),
                id: target,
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
        let deadline = Instant::now() + timeout;
        loop {
            let mut found = None;
            // Messages that arrived with the reply are kept, not dropped.
            for m in self.receive(deadline)? {
                match m {
                    Message::Reply { reply, .. } if reply.id == id && found.is_none() => {
                        found = Some(reply)
                    }
                    other => self.keep(other),
                }
            }
            if let Some(r) = found {
                return match r.result {
                    Ok(_) => Ok(r),
                    Err((c, msg)) => Err(remote(c, msg, r.detail)),
                };
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
        }
    }

    /// Send a request and wait for its reply; returns the id that was used.
    fn ask(&mut self, op: Operation, timeout: Duration) -> Result<(u64, Reply)> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Message::Request {
            id: Some(id),
            from: None,
            op,
        })?;
        let reply = self.wait_reply(id, timeout);
        self.arm();
        Ok((id, reply?))
    }

    /// Send a request whose reply carries nothing.
    fn run(&mut self, op: Operation) -> Result<()> {
        self.ask(op, Duration::from_secs(10)).map(|_| ())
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
        self.run(Operation::Claim {
            datastore: datastore.into(),
            path: path.into(),
            priority,
            on_lost,
        })
    }

    /// Give up a claim; what happens to the data is the claim's `on_lost`.
    pub fn unclaim(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.run(Operation::Unclaim {
            datastore: datastore.into(),
            path: path.into(),
        })
    }

    /// Keep the other peers from changing an `any` datastore. The lock ends with
    /// [`Peer::unlock`] or with the connection. The error is `lock_denied` if the lock is
    /// not free.
    pub fn lock(&mut self, datastore: &str) -> Result<()> {
        self.run(Operation::Lock {
            datastore: datastore.into(),
        })
    }

    /// Give up the lock. The error is `lock_denied` if this peer does not hold it.
    pub fn unlock(&mut self, datastore: &str) -> Result<()> {
        self.run(Operation::Unlock {
            datastore: datastore.into(),
        })
    }

    /// Give the `commit_to` datastore of `candidate` the content of the candidate
    /// (RFC 6241 §8.3.4.1). The hub checks all of the candidate first. Success means that
    /// the datastore has the content, not that a program applied it.
    pub fn commit(&mut self, candidate: &str) -> Result<()> {
        self.run(Operation::Commit {
            datastore: candidate.into(),
        })
    }

    /// Give `candidate` the content of its `commit_to` datastore again.
    pub fn discard(&mut self, candidate: &str) -> Result<()> {
        self.run(Operation::Discard {
            datastore: candidate.into(),
        })
    }

    /// Check all of `datastore` against its schema. Nothing changes.
    pub fn validate(&mut self, datastore: &str) -> Result<()> {
        self.run(Operation::Validate {
            datastore: datastore.into(),
        })
    }

    fn send_edit(
        &mut self,
        datastore: &str,
        edits: Vec<Change>,
        ignore: bool,
        if_version: Option<&str>,
    ) -> Result<()> {
        self.run(Operation::Edit {
            datastore: datastore.into(),
            edits,
            ack: Ack::Back2Back,
            ignore,
            if_version: if_version.map(str::to_owned),
        })
    }

    /// Merge `yaml` at `path`. `ignore` drops the edit silently when this
    /// peer does not own the path.
    pub fn merge(&mut self, datastore: &str, path: &str, yaml: &str, ignore: bool) -> Result<()> {
        let change = Change {
            kind: EditKind::Merge,
            path: path.into(),
            payload: Some(value_of(yaml)?),
        };
        self.send_edit(datastore, vec![change], ignore, None)
    }

    /// Delete the node at `path`. It is an error (`missing`) if there is none.
    pub fn delete(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.delete_as(EditKind::Delete, datastore, path)
    }

    /// Delete the node at `path` if it exists.
    pub fn remove(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.delete_as(EditKind::Remove, datastore, path)
    }

    fn delete_as(&mut self, kind: EditKind, datastore: &str, path: &str) -> Result<()> {
        let change = Change {
            kind,
            path: path.into(),
            payload: None,
        };
        self.send_edit(datastore, vec![change], false, None)
    }

    /// Make several changes at once: the hub applies all of them, or none. `ignore` drops
    /// the whole edit silently when this peer does not own one of the paths. A datastore
    /// without a schema has no `insert`.
    pub fn edit(&mut self, datastore: &str, edits: &[Edit], ignore: bool) -> Result<()> {
        self.edit_as(datastore, None, edits, ignore)
    }

    /// Like [`Peer::edit`], but only if the datastore has `version`, as [`Peer::get`] gave
    /// it. If it does not, the error is `version_mismatch` and nothing changes.
    pub fn edit_if(
        &mut self,
        datastore: &str,
        version: &str,
        edits: &[Edit],
        ignore: bool,
    ) -> Result<()> {
        self.edit_as(datastore, Some(version), edits, ignore)
    }

    fn edit_as(
        &mut self,
        datastore: &str,
        version: Option<&str>,
        edits: &[Edit],
        ignore: bool,
    ) -> Result<()> {
        let mut changes = Vec::new();
        for e in edits {
            let kind = match e.op {
                EditOp::Merge => EditKind::Merge,
                EditOp::Replace => EditKind::Replace,
                EditOp::Create => EditKind::Create,
                EditOp::Delete => EditKind::Delete,
                EditOp::Remove => EditKind::Remove,
                EditOp::None => {
                    return Err(Error::InvalidValue("the hub has no `none` edit".into()))
                }
            };
            if e.insert.is_some() {
                return Err(Error::InvalidValue(
                    "`insert` needs a datastore with a schema".into(),
                ));
            }
            changes.push(Change {
                kind,
                path: e.path.clone(),
                payload: e.yaml.as_deref().map(value_of).transpose()?,
            });
        }
        self.send_edit(datastore, changes, ignore, version)
    }

    /// Send an event (not stored) under `path`.
    pub fn event(&mut self, datastore: &str, path: &str, yaml: &str) -> Result<()> {
        let payload = Some(value_of(yaml)?);
        self.run(Operation::Event {
            datastore: datastore.into(),
            path: path.into(),
            payload,
        })
    }

    /// Subscribe to `pattern`; the returned number tags what arrives for it.
    /// With `initial`, the current content comes first, then `Synced`.
    pub fn subscribe(&mut self, datastore: &str, pattern: &str, initial: bool) -> Result<u64> {
        let op = Operation::Subscribe {
            datastore: datastore.into(),
            path: pattern.into(),
            initial,
        };
        self.ask(op, Duration::from_secs(10)).map(|(id, _)| id)
    }

    /// End a subscription.
    pub fn unsubscribe(&mut self, sub: u64) -> Result<()> {
        self.run(Operation::Unsubscribe { sub })
    }

    /// The content at `path` now, read once with the operation `get`. The answer also
    /// names the stale paths that touch it.
    pub fn get(&mut self, datastore: &str, path: &str) -> Result<Content> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
        };
        let (_, reply) = self.ask(op, Duration::from_secs(10))?;
        Ok(Content {
            yaml: yaml_of(&reply.result.ok().flatten()),
            stale: reply.stale,
            version: reply.version.unwrap_or_default(),
        })
    }

    /// Ask the owner of `path` to do something and wait for the answer (YAML).
    pub fn call(
        &mut self,
        datastore: &str,
        path: &str,
        yaml: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let payload = yaml.map(value_of).transpose()?;
        let ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        let op = Operation::Call {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: Some(ms),
            payload,
        };
        // The hub answers `timeout` itself; wait a little longer than it.
        let (_, r) = self.ask(op, timeout + Duration::from_secs(2))?;
        Ok(r.result.ok().flatten().map(|v| wire::emit(&v)))
    }

    fn answer_call(
        &mut self,
        call: &IncomingCall,
        result: std::result::Result<Option<Value>, (Code, String)>,
    ) -> Result<()> {
        self.send(&Message::Reply {
            to: Some(call.from.clone()),
            reply: Reply {
                version: None,
                id: call.id,
                result,
                stale: Vec::new(),
                detail: None,
            },
        })
    }

    /// Answer a call.
    pub fn respond(&mut self, call: &IncomingCall, yaml: Option<&str>) -> Result<()> {
        let payload = yaml.map(value_of).transpose()?;
        self.answer_call(call, Ok(payload))
    }

    /// Answer a call with an error (`denied`, `invalid`, ...).
    pub fn respond_error(&mut self, call: &IncomingCall, code: &str, message: &str) -> Result<()> {
        let code = Code::parse(code)
            .ok_or_else(|| Error::InvalidValue(format!("unknown error code `{code}`")))?;
        self.answer_call(call, Err((code, message.to_owned())))
    }

    /// The peers the hub knows, all or those called `name`.
    pub fn peers(&mut self, name: Option<&str>) -> Result<Vec<PeerSummary>> {
        let op = Operation::Peers {
            name: name.map(str::to_owned),
        };
        let (_, r) = self.ask(op, Duration::from_secs(10))?;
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
        let got = self.serve(timeout);
        self.arm();
        got
    }

    fn serve(&mut self, timeout: Duration) -> Result<Vec<Incoming>> {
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
