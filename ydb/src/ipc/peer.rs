//! A peer of the hub (docs/ipc-design.md): connect, claim paths, write
//! state, subscribe, send requests and answer them.
//!
//! There are two ways to send a request. [`Peer::start`] sends it and returns at once,
//! and the reply arrives from [`Peer::poll`] as [`Incoming::Reply`]
//! (docs/nonblocking-design.md). The other functions (`claim`, `get`, `call`, ...) start
//! the request and wait for its reply. What arrives meanwhile is kept for
//! [`Peer::poll`]. A peer that has nothing to send must call [`Peer::poll`] at least every
//! `lease / 3` so that its `ping` is sent. The hub drops a peer that is silent for its
//! lease.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};

use super::addr::Address;
use super::hub::path;
use super::local::{Local, Refused};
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
    /// The peer connects again after the connection is lost, and claims, subscribes and
    /// writes its data again (docs/reconnect-design.md). Without it, the peer ends with
    /// the connection.
    pub reconnect: bool,
    /// The most bytes that wait to go to the hub: 128 MiB by default, 1 or more. A request
    /// that does not fit is [`Error::QueueFull`].
    pub send_queue: usize,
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
            reconnect: false,
            send_queue: transport::DEFAULT_SEND_QUEUE,
        }
    }
}

/// The YANG library of the hub (RFC 8525 §3, docs/yang-library-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    /// Changes when the library changes: 16 hexadecimal digits.
    pub content_id: String,
    /// The schemas, sorted by name.
    pub schemas: Vec<LibrarySchema>,
    /// The datastores of the hub.
    pub datastores: Vec<LibraryDatastore>,
}

/// A schema of the hub: a set of modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibrarySchema {
    /// The name that a datastore uses (`--schema NAME`).
    pub name: String,
    /// The modules that the schema implements (RFC 7950 §5.6.5), sorted by name.
    pub modules: Vec<LibraryModule>,
    /// The modules that the schema only imports, sorted by name.
    pub import_only: Vec<LibraryModule>,
}

/// A module of a schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryModule {
    /// The name.
    pub name: String,
    /// The newest revision, if the module has one.
    pub revision: Option<String>,
    /// The XML namespace.
    pub namespace: String,
    /// The submodules with their revisions.
    pub submodules: Vec<(String, Option<String>)>,
    /// The features that are on.
    pub features: Vec<String>,
    /// The modules that deviate this module.
    pub deviations: Vec<String>,
}

/// A datastore of the hub, with the name of its schema if it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryDatastore {
    /// The name.
    pub name: String,
    /// The schema of the datastore.
    pub schema: Option<String>,
}

/// The text of a module or a submodule, as the hub loaded it (RFC 6022 §3.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleText {
    /// The name.
    pub name: String,
    /// The newest revision, if it has one.
    pub revision: Option<String>,
    /// The text.
    pub text: String,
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
        /// The content is a part of a change that is too large for one message, and the
        /// next part comes after it. The change is complete with the first event that has
        /// `false` here.
        more: bool,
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
    /// The peer is, or is not, the owner of the path of one of its claims. The hub tells
    /// it when a claim is not the owner at the start, and at each change after that.
    /// Without this event, a claim is the owner of its path.
    Owner {
        /// The datastore of the claim.
        datastore: String,
        /// The path of the claim.
        path: String,
        /// True if the peer owns the path now.
        owner: bool,
    },
    /// A call to answer with [`Peer::respond`] or [`Peer::respond_error`].
    Call(IncomingCall),
    /// The hub asks for fresh data at `path`, because a peer reads it. Write the data, then
    /// answer with [`Peer::respond`] (no payload) or [`Peer::respond_error`]. Only a claim
    /// of [`Peer::claim_refresh`] gets it (docs/pull-read-design.md).
    Refresh(IncomingCall),
    /// The caller gave up (or is gone).
    Cancelled {
        /// The requester's peer id.
        from: String,
        /// The request id.
        id: u64,
    },
    /// The reply to a request of [`Peer::start`].
    Reply {
        /// The number that [`Peer::start`] returned.
        id: u64,
        /// The answer, or why there is none.
        result: std::result::Result<Answer, ReplyError>,
    },
    /// The connection is lost. The peer tries to connect again. Only a peer with
    /// [`PeerOptions::reconnect`] sends this.
    Lost,
    /// The connection is there again, and the hub answered each request that restores
    /// the claims, the data and the subscriptions.
    Connected,
    /// The hub refused or did not understand a message, or refused to restore a claim, its
    /// data or a subscription after the peer connected again.
    Error {
        /// The error code.
        code: String,
        /// The explanation for people.
        message: String,
    },
}

/// The options of [`Peer::subscribe`]. The default has the current content first, and
/// keeps no data in the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubOptions {
    /// The current content comes first, then `Synced`.
    pub initial: bool,
    /// The peer keeps the data, for [`Peer::read`]. The current content always comes
    /// first then.
    pub local: bool,
}

impl Default for SubOptions {
    fn default() -> Self {
        SubOptions {
            initial: true,
            local: false,
        }
    }
}

impl SubOptions {
    /// Only what changes from now on: no current content.
    pub fn no_initial() -> Self {
        SubOptions {
            initial: false,
            local: false,
        }
    }

    /// The peer keeps the data, for [`Peer::read`].
    pub fn local() -> Self {
        SubOptions {
            initial: true,
            local: true,
        }
    }
}

/// A request for [`Peer::start`]. Each variant does what the function of [`Peer`] with
/// the same name does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// [`Peer::claim`].
    Claim {
        /// The datastore of the hub.
        datastore: String,
        /// The top of the data.
        path: String,
        /// The higher priority owns the data.
        priority: i64,
        /// `remove`, `stale` or `keep`.
        on_lost: String,
        /// `false`: after the peer connected again, the claim does not take the path
        /// from an owner that is alive. A hub that started a short time ago follows the
        /// priority (docs/preempt-design.md).
        preempt: bool,
        /// A `get` asks the peer for fresh data, at most once in this time
        /// (docs/pull-read-design.md). `None`: the hub does not ask.
        refresh: Option<Duration>,
    },
    /// [`Peer::unclaim`].
    Unclaim {
        /// The datastore of the hub.
        datastore: String,
        /// The claimed path.
        path: String,
    },
    /// [`Peer::lock`].
    Lock {
        /// The datastore of the hub.
        datastore: String,
    },
    /// [`Peer::unlock`].
    Unlock {
        /// The datastore of the hub.
        datastore: String,
    },
    /// [`Peer::commit`].
    Commit {
        /// The candidate datastore.
        datastore: String,
    },
    /// [`Peer::discard`].
    Discard {
        /// The candidate datastore.
        datastore: String,
    },
    /// [`Peer::validate`].
    Validate {
        /// The datastore of the hub.
        datastore: String,
    },
    /// [`Peer::edit`], [`Peer::edit_if`] and [`Peer::edit_with`].
    Edit {
        /// The datastore of the hub.
        datastore: String,
        /// The changes. The hub applies all of them, or none.
        edits: Vec<Edit>,
        /// Drop the edit silently when this peer does not own one of the paths.
        ignore: bool,
        /// Apply only if the datastore has this version.
        if_version: Option<String>,
        /// Judge each change against the datastore before the edit (RFC 6241 §7.2,
        /// docs/ipc-design.md).
        before: bool,
    },
    /// [`Peer::event`].
    Event {
        /// The datastore of the hub.
        datastore: String,
        /// Where the event happened.
        path: String,
        /// The payload as YAML.
        yaml: String,
    },
    /// [`Peer::subscribe`]. The id of the request is the number of the subscription.
    Subscribe {
        /// The datastore of the hub.
        datastore: String,
        /// The paths to watch.
        pattern: String,
        /// Send the current content first, then `Synced`.
        initial: bool,
        /// Keep the data in the peer, for [`Peer::read`]. The current content always
        /// comes first then.
        local: bool,
    },
    /// [`Peer::unsubscribe`].
    Unsubscribe {
        /// The number of the subscription.
        sub: u64,
    },
    /// [`Peer::get`].
    Get {
        /// The datastore of the hub.
        datastore: String,
        /// The path to read.
        path: String,
        /// How long the hub waits for fresh data from the owners. `None`: 5 s.
        timeout: Option<Duration>,
    },
    /// [`Peer::call`]. Only this request can be cancelled.
    Call {
        /// The datastore of the hub.
        datastore: String,
        /// The path whose owner answers.
        path: String,
        /// The payload as YAML.
        yaml: Option<String>,
        /// The time for the owner to answer.
        timeout: Duration,
    },
    /// [`Peer::list_peers`].
    ListPeers {
        /// Only the peers with this name.
        name: Option<String>,
    },
    /// [`Peer::get_library`].
    GetLibrary,
    /// [`Peer::get_module`].
    GetModule {
        /// The name of the module or the submodule.
        name: String,
        /// The revision. Without it, the name must have one revision only.
        revision: Option<String>,
    },
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The hub did the request. This is the answer to every request not named below.
    Done,
    /// The answer to [`Request::Get`].
    Content(Content),
    /// The answer to [`Request::Call`]: the payload of the owner as YAML.
    Call(Option<String>),
    /// The answer to [`Request::ListPeers`].
    Peers(Vec<PeerSummary>),
    /// The answer to [`Request::GetLibrary`].
    Library(Library),
    /// The answer to [`Request::GetModule`].
    Module(ModuleText),
}

/// Why a request of [`Peer::start`] has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyError {
    /// The hub or the owner refused.
    Remote {
        /// The error code (docs/errors.md).
        code: String,
        /// The explanation for people.
        message: String,
        /// The error fields.
        detail: Option<Box<ErrorDetail>>,
    },
    /// No reply in time.
    Timeout,
    /// The connection is lost.
    NotConnected(String),
    /// The hub sent a reply that the peer does not understand.
    Protocol(String),
}

impl From<ReplyError> for Error {
    fn from(e: ReplyError) -> Error {
        match e {
            ReplyError::Remote {
                code,
                message,
                detail,
            } => Error::Remote {
                code,
                message,
                detail,
            },
            ReplyError::Timeout => Error::Timeout,
            ReplyError::NotConnected(m) => Error::NotConnected(m),
            ReplyError::Protocol(m) => Error::Protocol(m),
        }
    }
}

/// What the answer to a request holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Done,
    Content,
    Call,
    Peers,
    Library,
    Module,
}

/// A request without a reply yet.
struct Pending {
    kind: Kind,
    deadline: Instant,
    note: Note,
}

/// A claim that the peer makes again after it connects again.
#[derive(Clone)]
struct ClaimRecord {
    datastore: String,
    path: String,
    priority: i64,
    on_lost: OnLost,
    preempt: bool,
    refresh_ms: Option<u64>,
}

/// A subscription that the peer makes again, with the same number.
#[derive(Clone)]
struct SubRecord {
    id: u64,
    datastore: String,
    pattern: String,
    initial: bool,
    local: bool,
}

/// What the peer does when the hub accepts a request.
enum Note {
    None,
    /// Keep the record of the claim.
    Claim(ClaimRecord),
    /// Remove the record of the claim.
    Unclaim {
        datastore: String,
        path: String,
    },
    /// Keep the record of the subscription. The id is that of the request.
    Subscribe(SubRecord),
    /// A request that restores a part of the state. The program gets no reply for it.
    Restore(Restored),
}

/// A part of the state that a request restores.
enum Restored {
    Claim { datastore: String, path: String },
    Data { datastore: String, path: String },
    Sub(u64),
}

/// The state of the connection.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Up,
    /// No connection. The next try is due at this time.
    Lost(Instant),
    /// `hello` is sent. `welcome` must come before this time.
    Hello(Instant),
    /// The requests that restore the state wait for their replies.
    Restoring,
}

/// The wait before the first try to connect again. It doubles to `LONGEST_WAIT`.
const FIRST_WAIT: Duration = Duration::from_millis(100);
const LONGEST_WAIT: Duration = Duration::from_secs(5);

/// How long a request other than `call` waits for its reply.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// The hub answers `timeout` of a call itself. The peer waits this much longer.
const CALL_MARGIN: Duration = Duration::from_secs(2);
/// The longest wait of a dropped peer for the bytes that are not yet written.
const DROP_FLUSH: Duration = Duration::from_secs(10);

/// The options of [`Peer::edit_with`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditOptions {
    /// Drop the edit silently when this peer does not own one of the paths.
    pub ignore: bool,
    /// Apply only if the datastore has this version, as [`Peer::get`] gave it.
    pub if_version: Option<String>,
    /// Judge each change against the datastore before the edit, as RFC 6241 §7.2 does
    /// for `<edit-config>`. For example, a `delete` after a `replace` of its parent finds
    /// the node that was there (docs/ipc-design.md).
    pub before: bool,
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
    /// The paths whose owner did not give fresh data for this read: it refused, it did
    /// not answer in time, or it was lost (docs/pull-read-design.md).
    pub unrefreshed: Vec<String>,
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
    pending: HashMap<u64, Pending>,
    /// Bytes wait in the queue, so the socket is watched for write.
    want_write: bool,
    closed: bool,
    /// The data of the local subscriptions.
    local: Local,
    /// The `unsubscribe` requests that wait: the id of the request and its subscription.
    ending: HashMap<u64, u64>,
    addr: Address,
    opts: PeerOptions,
    link: Link,
    /// The wait before the next try, if the try that comes now fails.
    wait: Duration,
    /// What the peer makes again after it connects again.
    claims: Vec<ClaimRecord>,
    subs: Vec<SubRecord>,
    /// The calls that the program did not answer yet: the caller and its request id.
    calls: Vec<(String, u64)>,
}

/// The YAML for a program. It has no tags: the parsers of other languages refuse them.
fn yaml_of(v: &Option<Value>) -> Option<String> {
    v.as_ref().map(|v| wire::emit(&v.untagged()))
}

/// Read the YAML that a program gives. `send` checks the size of the message.
fn value_of(yaml: &str) -> Result<Value> {
    wire::parse(yaml, &wire::Limits::frame(usize::MAX)).map_err(|e| Error::Yaml(e.to_string()))
}

/// Read the YAML of an edit. It can have the tag of a list or of a leaf-list
/// (`!ydb!list:name`, `!ydb!leaf-list`), without a `%TAG` line.
fn edit_value_of(yaml: &str) -> Result<Value> {
    let limits = wire::Limits::frame(usize::MAX).with_tags();
    let declared;
    let text = if yaml.contains("!ydb!") && !yaml.starts_with('%') {
        declared = format!("%TAG !ydb! {}\n---\n{yaml}", crate::yaml::YDB_PREFIX);
        &declared
    } else {
        yaml
    };
    wire::parse(text, &limits).map_err(|e| Error::Yaml(e.to_string()))
}

/// The limits of the channel of a peer.
fn limits(opts: &PeerOptions) -> Limits {
    Limits {
        send_queue: opts.send_queue,
        ..Limits::default()
    }
}

impl Peer {
    /// Connect to the hub at `addr` and say hello.
    pub fn connect(addr: &str, opts: PeerOptions) -> Result<Peer> {
        let a: Address = addr.parse()?;
        check_max_frame(opts.max_frame)?;
        if opts.send_queue == 0 {
            return Err(Error::InvalidValue("`send_queue` must be 1 or more".into()));
        }
        let mut chan = transport::transport_for(&a).connect(&a, limits(&opts))?;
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
            pending: HashMap::new(),
            want_write: false,
            closed: false,
            local: Local::default(),
            ending: HashMap::new(),
            addr: a,
            opts,
            link: Link::Up,
            wait: FIRST_WAIT,
            claims: Vec::new(),
            subs: Vec::new(),
            calls: Vec::new(),
        };
        peer.hello()?;
        let deadline = Instant::now() + peer.opts.connect_timeout;
        loop {
            let mut msgs = peer.receive(deadline)?;
            if !msgs.is_empty() {
                peer.welcome(msgs.remove(0))?;
                return Ok(peer);
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
        }
    }

    fn hello(&mut self) -> Result<()> {
        let mut roles = Vec::new();
        if self.opts.provider {
            roles.push(Role::Provider);
        }
        if self.opts.consumer {
            roles.push(Role::Consumer);
        }
        let hello = Hello {
            proto: Range { min: 1, max: 1 },
            name: self.opts.name.clone(),
            roles,
            codecs: vec!["yaml".into()],
            lease_ms: self.opts.lease_ms,
            max_frame: self.opts.max_frame,
            features: Vec::new(),
        };
        self.send(&Message::Session(Session::Hello(hello)))
    }

    /// Take the answer of the hub to `hello`.
    fn welcome(&mut self, answer: Message) -> Result<()> {
        match answer {
            Message::Session(Session::Welcome(w)) => {
                self.id = w.peer_id;
                self.hub_id = w.hub_id;
                self.max_frame = w.max_frame;
                self.lease = Duration::from_millis(w.lease_ms);
                self.heartbeat = Duration::from_millis(w.heartbeat_ms.max(1));
                self.datastores = w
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
                self.arm();
                Ok(())
            }
            Message::Session(Session::Error(e)) => Err(Error::Remote {
                code: e.code.as_str().to_owned(),
                message: e.message,
                detail: None,
            }),
            other => Err(Error::Protocol(format!(
                "the hub answered hello with {other:?}"
            ))),
        }
    }

    /// True if the peer has a connection to the hub and the state of the peer is restored.
    /// With [`PeerOptions::reconnect`] it is `false` between the events
    /// [`Incoming::Lost`] and [`Incoming::Connected`].
    pub fn connected(&self) -> bool {
        self.link == Link::Up && !self.closed
    }

    /// True if no request can go to the hub now.
    fn offline(&self) -> bool {
        matches!(self.link, Link::Lost(_) | Link::Hello(_))
    }

    /// The connection is lost, and the peer connects again later.
    fn lose(&mut self) {
        let _ = self.poll.registry().deregister(self.chan.source());
        self.want_write = false;
        self.closed = false;
        let lost = "the connection is lost".to_owned();
        self.fail(|_| true, ReplyError::NotConnected(lost));
        for (from, id) in std::mem::take(&mut self.calls) {
            self.inbox.push_back(Incoming::Cancelled { from, id });
        }
        if self.link == Link::Up {
            self.wait = FIRST_WAIT;
            self.inbox.push_back(Incoming::Lost);
        }
        self.link = Link::Lost(Instant::now() + self.wait);
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
    }

    /// Connect and send `hello`. `welcome` comes later.
    fn retry(&mut self) {
        let made = transport::transport_for(&self.addr).connect(&self.addr, limits(&self.opts));
        let Ok(chan) = made else {
            return self.lose();
        };
        self.chan = chan;
        let now = Instant::now();
        (self.last_sent, self.last_heard) = (now, now);
        self.max_frame = self.opts.max_frame;
        self.link = Link::Hello(now + self.opts.connect_timeout);
        let registry = self.poll.registry();
        let watched = registry.register(self.chan.source(), Token(0), Interest::READABLE);
        if watched.is_err() || self.hello().is_err() {
            self.lose();
        }
    }

    /// Wait for `welcome`, then restore the state.
    fn greet(&mut self, deadline: Instant, limit: Instant) {
        match self.receive(deadline.min(limit)) {
            Ok(mut messages) if !messages.is_empty() => {
                // the hub can close at once after `welcome`
                if self.welcome(messages.remove(0)).is_err() || self.closed || !self.restore() {
                    return self.lose();
                }
                for m in messages {
                    self.keep(m);
                }
            }
            Ok(_) if Instant::now() < limit => {}
            _ => self.lose(),
        }
    }

    /// Claim again, write the data again, and subscribe again. The hub handles the
    /// requests in this order. False: the connection is lost again.
    fn restore(&mut self) -> bool {
        self.link = Link::Restoring;
        let mut sent = true;
        for c in self.claims.clone() {
            let op = Operation::Claim {
                datastore: c.datastore.clone(),
                path: c.path.clone(),
                priority: c.priority,
                on_lost: c.on_lost,
                preempt: c.preempt,
                restore: true,
                refresh_ms: c.refresh_ms,
            };
            let part = Restored::Claim {
                datastore: c.datastore,
                path: c.path,
            };
            sent &= self.restore_with(None, op, part);
        }
        for c in self.claims.clone() {
            // the peer does not hold the data of this claim
            let Some(data) = self.local.held(&c.datastore, &c.path) else {
                continue;
            };
            let change = Change {
                kind: if data.is_some() {
                    EditKind::Replace
                } else {
                    EditKind::Remove
                },
                path: c.path.clone(),
                payload: data,
            };
            let op = Operation::Edit {
                datastore: c.datastore.clone(),
                edits: vec![change],
                ack: Ack::Back2Back,
                // the local data can have the data of another provider below the path
                ignore: true,
                if_version: None,
                before: false,
            };
            let part = Restored::Data {
                datastore: c.datastore,
                path: c.path,
            };
            sent &= self.restore_with(None, op, part);
        }
        for s in self.subs.clone() {
            let op = Operation::Subscribe {
                datastore: s.datastore,
                path: s.pattern,
                initial: s.initial || s.local,
                tags: true,
                // the hub does not send a subset again that the peer has
                schema: s
                    .local
                    .then(|| self.local.digest(s.id).unwrap_or("true".into())),
            };
            self.local.again(s.id);
            sent &= self.restore_with(Some(s.id), op, Restored::Sub(s.id));
        }
        if sent {
            self.restored();
        }
        sent
    }

    /// Send a request of the restore. False: the connection is lost again.
    fn restore_with(&mut self, id: Option<u64>, op: Operation, part: Restored) -> bool {
        let note = Note::Restore(part);
        match self.begin(id, op, Kind::Done, REPLY_TIMEOUT, note) {
            Ok(_) => true,
            // the message is too large: the other parts can go
            Err(e) if matches!(&e, Error::Io(io) if io.kind() == io::ErrorKind::InvalidInput) => {
                self.inbox.push_back(Incoming::Error {
                    code: e.code().to_owned(),
                    message: format!("the peer did not restore a part of its state: {e}"),
                });
                true
            }
            Err(_) => false,
        }
    }

    /// Tell the program when no request of the restore waits.
    fn restored(&mut self) {
        let waits = |p: &Pending| matches!(p.note, Note::Restore(_));
        if self.link == Link::Restoring && !self.pending.values().any(waits) {
            self.link = Link::Up;
            self.wait = FIRST_WAIT;
            self.inbox.push_back(Incoming::Connected);
        }
    }

    /// The reply of the hub to a request of the restore.
    fn restore_reply(&mut self, part: Restored, result: std::result::Result<(), (Code, String)>) {
        if let Err((code, message)) = result {
            let what = match part {
                Restored::Claim { datastore, path } => {
                    self.claims
                        .retain(|c| !(c.datastore == datastore && c.path == path));
                    format!("the claim of `{path}` in `{datastore}`")
                }
                Restored::Data { datastore, path } => {
                    format!("the data of `{path}` in `{datastore}`")
                }
                Restored::Sub(id) => {
                    let at = self.subs.iter().position(|s| s.id == id);
                    let gone = at.map(|at| self.subs.remove(at));
                    self.local.remove(id);
                    gone.map_or_else(String::new, |s| {
                        format!("the subscription `{}` in `{}`", s.pattern, s.datastore)
                    })
                }
            };
            self.inbox.push_back(Incoming::Error {
                code: code.as_str().to_owned(),
                message: format!("the hub did not restore {what}: {message}"),
            });
        }
        self.restored();
    }

    /// The hub accepted a request: keep or remove the record of a claim or a subscription.
    fn record(&mut self, id: u64, note: Note) {
        match note {
            Note::Claim(c) => {
                self.claims
                    .retain(|o| !(o.datastore == c.datastore && o.path == c.path));
                self.claims.push(c);
            }
            Note::Unclaim { datastore, path } => self
                .claims
                .retain(|c| !(c.datastore == datastore && c.path == path)),
            Note::Subscribe(s) => self.subs.push(SubRecord { id, ..s }),
            Note::None | Note::Restore(_) => {}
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
        let now = Instant::now();
        let wait = if self.closed || !self.inbox.is_empty() {
            Duration::ZERO
        } else if let Link::Lost(at) | Link::Hello(at) = self.link {
            at.saturating_duration_since(now)
        } else {
            let ping = (self.lease / 3).saturating_sub(self.last_sent.elapsed());
            self.next_deadline().map_or(ping, |d| {
                ping.min(d.saturating_duration_since(Instant::now()))
            })
        };
        self.timer.set(wait);
    }

    fn send(&mut self, m: &Message) -> Result<()> {
        if self.closed {
            return Err(Error::NotConnected("the hub closed the connection".into()));
        }
        if let Link::Lost(_) = self.link {
            return Err(Error::NotConnected("the connection is lost".into()));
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
            Queued::Full => {
                return Err(Error::QueueFull(format!(
                    "the send queue of {} bytes is full",
                    self.opts.send_queue
                )))
            }
        }
        self.last_sent = Instant::now();
        self.push()?;
        self.arm();
        Ok(())
    }

    /// Write what the socket takes now. If bytes remain, watch the socket for write.
    fn push(&mut self) -> Result<()> {
        let want = !self.chan.flush()?;
        if want != self.want_write {
            let interest = if want {
                Interest::READABLE | Interest::WRITABLE
            } else {
                Interest::READABLE
            };
            self.poll
                .registry()
                .reregister(self.chan.source(), Token(0), interest)?;
            self.want_write = want;
        }
        Ok(())
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|p| p.deadline).min()
    }

    /// Wait up to `deadline` for messages from the hub; send a `ping` when
    /// idle and fail when the hub has been silent too long.
    fn receive(&mut self, deadline: Instant) -> Result<Vec<Message>> {
        let now = Instant::now();
        let ping_in = (self.lease / 3).saturating_sub(now.duration_since(self.last_sent));
        let deadline = self.next_deadline().map_or(deadline, |d| deadline.min(d));
        let wait = deadline
            .saturating_duration_since(now)
            .min(ping_in)
            .min(Duration::from_millis(200));
        match self.poll.poll(&mut self.events, Some(wait)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
        if self.want_write && self.push().is_err() {
            self.closed = true;
        }
        let mut raw = Vec::new();
        let open = self.chan.receive(&mut raw).unwrap_or(false);
        let mut out = Vec::new();
        for r in raw {
            self.last_heard = Instant::now();
            let text = std::str::from_utf8(&r)
                .map_err(|_| Error::Protocol("the hub sent text that is not UTF-8".into()))?;
            match Message::from_text(text, &wire::Limits::frame(self.max_frame).with_tags()) {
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
                    datastore,
                    path,
                    delete,
                    payload,
                    more,
                } => {
                    self.local
                        .change(&datastore, sub, &path, delete, payload.as_ref());
                    Incoming::Change {
                        sub,
                        path,
                        yaml: if delete { None } else { yaml_of(&payload) },
                        more,
                    }
                }
                Notice::Event { path, payload, .. } => Incoming::Event {
                    sub,
                    path,
                    yaml: yaml_of(&payload),
                },
                Notice::Stale { datastore, path } => {
                    self.local.stale(&datastore, sub, &path);
                    Incoming::Stale { sub, path }
                }
                Notice::Synced => {
                    self.local.synced(sub);
                    Incoming::Synced { sub }
                }
                // the subset is for the library, not for the program
                Notice::Schema {
                    digest,
                    nodes,
                    more,
                } => {
                    return self.local.schema(sub, digest, nodes.as_ref(), more);
                }
                Notice::Owner {
                    datastore,
                    path,
                    owner,
                } => Incoming::Owner {
                    datastore,
                    path,
                    owner,
                },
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
                from: {
                    self.calls.push((from.clone().unwrap_or_default(), id));
                    from.unwrap_or_default()
                },
                id,
                datastore,
                path,
                timeout_ms: timeout_ms.unwrap_or(0),
                payload: yaml_of(&payload),
            }),
            Message::Request {
                id: Some(id),
                from,
                op:
                    Operation::Refresh {
                        datastore,
                        path,
                        timeout_ms,
                    },
            } => Incoming::Refresh(IncomingCall {
                from: {
                    self.calls.push((from.clone().unwrap_or_default(), id));
                    from.unwrap_or_default()
                },
                id,
                datastore,
                path,
                timeout_ms,
                payload: None,
            }),
            Message::Request {
                from,
                op: Operation::Cancel { target },
                ..
            } => {
                let from = from.unwrap_or_default();
                self.calls.retain(|c| !(c.0 == from && c.1 == target));
                Incoming::Cancelled { from, id: target }
            }
            // a reply to no pending request is late or cancelled
            Message::Reply { reply, .. } => match self.pending.remove(&reply.id) {
                Some(Pending {
                    note: Note::Restore(part),
                    ..
                }) => return self.restore_reply(part, reply.result.map(|_| ())),
                Some(p) => {
                    match (&reply.result, self.ending.remove(&reply.id)) {
                        // the hub ended the subscription
                        (Ok(_), Some(sub)) => {
                            self.local.remove(sub);
                            self.subs.retain(|s| s.id != sub);
                        }
                        // a local subscription that the hub refused
                        (Err(_), None) => self.local.remove(reply.id),
                        (Ok(_), None) => self.record(reply.id, p.note),
                        _ => {}
                    }
                    Incoming::Reply {
                        id: reply.id,
                        result: answer(p.kind, reply),
                    }
                }
                None => {
                    log::debug!("ypeer: a late reply to {}", reply.id);
                    return;
                }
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

    /// Take what arrives into the inbox, and end the requests that cannot get a reply.
    fn pump(&mut self, deadline: Instant) -> Result<()> {
        match self.link {
            Link::Lost(at) => {
                let now = Instant::now();
                if now >= at {
                    self.retry();
                } else {
                    let wait = deadline.min(at).saturating_duration_since(now);
                    let _ = self.poll.poll(&mut self.events, Some(wait));
                }
                return Ok(());
            }
            Link::Hello(limit) => {
                self.greet(deadline, limit);
                return Ok(());
            }
            Link::Up | Link::Restoring => {}
        }
        match self.receive(deadline) {
            Ok(messages) => {
                for m in messages {
                    self.keep(m);
                }
                let now = Instant::now();
                self.fail(|p| p.deadline <= now, ReplyError::Timeout);
                Ok(())
            }
            Err(_) if self.closed && self.opts.reconnect => {
                self.lose();
                Ok(())
            }
            Err(e) => {
                if self.closed {
                    let lost = "the hub closed the connection".to_owned();
                    self.fail(|_| true, ReplyError::NotConnected(lost));
                }
                Err(e)
            }
        }
    }

    /// Give the pending requests that `which` selects the reply `error`.
    fn fail(&mut self, which: impl Fn(&Pending) -> bool, error: ReplyError) {
        let mut ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| which(p))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            let gone = self.pending.remove(&id);
            self.ending.remove(&id);
            if let Some(Pending {
                note: Note::Restore(part),
                ..
            }) = gone
            {
                // a loss leaves the records for the next try
                if matches!(error, ReplyError::Timeout) {
                    let late = (Code::Timeout, "no reply".to_owned());
                    self.restore_reply(part, Err(late));
                }
                continue;
            }
            self.local.remove(id);
            self.inbox.push_back(Incoming::Reply {
                id,
                result: Err(error.clone()),
            });
        }
    }

    /// Remove the reply to `id` from the inbox.
    fn take(&mut self, id: u64) -> Option<std::result::Result<Answer, ReplyError>> {
        let at = self
            .inbox
            .iter()
            .position(|i| matches!(i, Incoming::Reply { id: got, .. } if *got == id))?;
        match self.inbox.remove(at) {
            Some(Incoming::Reply { result, .. }) => Some(result),
            _ => None,
        }
    }

    /// Send a request. The reply comes later with the returned id.
    fn begin(
        &mut self,
        id: Option<u64>,
        op: Operation,
        kind: Kind,
        timeout: Duration,
        note: Note,
    ) -> Result<u64> {
        if self.offline() && !matches!(note, Note::Restore(_)) {
            return Err(Error::NotConnected("the connection is lost".into()));
        }
        let id = id.unwrap_or_else(|| {
            self.next_id += 1;
            self.next_id - 1
        });
        self.send(&Message::Request {
            id: Some(id),
            from: None,
            op,
        })?;
        // a day, so that a huge timeout does not overflow the clock
        let deadline = Instant::now() + timeout.min(Duration::from_secs(86_400));
        let waits = Pending {
            kind,
            deadline,
            note,
        };
        self.pending.insert(id, waits);
        self.arm();
        Ok(id)
    }

    /// Send a request and wait for its reply; returns the id that was used.
    fn ask(&mut self, request: Request) -> Result<(u64, Answer)> {
        let id = self.start(request)?;
        loop {
            if let Some(result) = self.take(id) {
                self.arm();
                return Ok((id, result?));
            }
            if let Err(e) = self.pump(Instant::now() + Duration::from_millis(200)) {
                // the error of this function tells it, so `poll` does not
                self.pending.remove(&id);
                self.take(id);
                self.arm();
                return Err(e);
            }
        }
    }

    /// Send a request whose reply carries nothing.
    fn run(&mut self, request: Request) -> Result<()> {
        self.ask(request).map(|_| ())
    }

    /// Send `request` and return at once. The number is the id of the request: the reply
    /// arrives from [`Peer::poll`] as [`Incoming::Reply`] with this id. A request that
    /// cannot be made, for example with YAML that does not parse, is an error at once.
    ///
    /// The hub applies the edits of one peer in the order of the calls. The replies of
    /// [`Request::Call`] can come in another order, because the owners answer them.
    pub fn start(&mut self, request: Request) -> Result<u64> {
        if let (true, Request::Edit { .. }) = (self.offline(), &request) {
            return self.write_local(request);
        }
        let kept = match &request {
            Request::Subscribe {
                datastore,
                pattern,
                local: true,
                ..
            } => Some((datastore.clone(), self.local.pattern(datastore, pattern)?)),
            _ => None,
        };
        let ends = match &request {
            Request::Unsubscribe { sub } => Some(*sub),
            _ => None,
        };
        let asked = match &request {
            Request::Subscribe { initial, local, .. } => (*initial, *local),
            _ => (false, false),
        };
        let (mut op, kind, timeout) = operation(request)?;
        if let (Operation::Subscribe { schema, .. }, false) = (&mut op, self.opts.reconnect) {
            // Only a peer that connects again writes without a connection. Another peer
            // does not use the subset of the schema, so it does not ask for it.
            *schema = None;
        }
        let note = match &op {
            Operation::Claim {
                datastore,
                path,
                priority,
                on_lost,
                preempt,
                refresh_ms,
                ..
            } => Note::Claim(ClaimRecord {
                datastore: datastore.clone(),
                path: path.clone(),
                priority: *priority,
                on_lost: *on_lost,
                preempt: *preempt,
                refresh_ms: *refresh_ms,
            }),
            Operation::Unclaim { datastore, path } => Note::Unclaim {
                datastore: datastore.clone(),
                path: path.clone(),
            },
            Operation::Subscribe {
                datastore, path, ..
            } => Note::Subscribe(SubRecord {
                id: 0,
                datastore: datastore.clone(),
                pattern: path.clone(),
                initial: asked.0,
                local: asked.1,
            }),
            _ => Note::None,
        };
        let id = self.begin(None, op, kind, timeout, note)?;
        if let Some((datastore, root)) = kept {
            self.local.add(&datastore, id, root);
        }
        if let Some(sub) = ends {
            self.ending.insert(id, sub);
        }
        Ok(id)
    }

    /// An edit while the connection is lost: it goes into the local data, and the hub gets
    /// it when the peer connects again (docs/reconnect-design.md). The peer must hold the
    /// data of each path.
    fn write_local(&mut self, request: Request) -> Result<u64> {
        let lost = |why: String| Error::NotConnected(format!("the connection is lost, and {why}"));
        let Request::Edit {
            datastore,
            edits,
            if_version,
            before,
            ..
        } = request
        else {
            return Err(lost("only an edit can wait".into()));
        };
        if if_version.is_some() {
            return Err(lost("the peer does not know the version of the hub".into()));
        }
        if before {
            return Err(lost(
                "the peer does not know the datastore of the hub before the edit".into(),
            ));
        }
        let changes = changes(&edits)?;
        for c in &changes {
            let held = self.claims.iter().any(|k| {
                k.datastore == datastore
                    && path::below(&c.path, &k.path)
                    && self.local.held(&datastore, &k.path).is_some()
            });
            // A name without its module is the name with each module. So a path can be
            // below the claim and not in the data of a subscription: `/wrong:ifs` for the
            // claim `/ifs` and the pattern `/dev:ifs/**`.
            let held = held && self.local.holds(&datastore, &c.path);
            if !held {
                return Err(lost(format!(
                    "the peer does not hold the data of `{}` in `{datastore}`",
                    c.path
                )));
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let result = match self.local.write(&datastore, &changes) {
            Ok(()) => Ok(Answer::Done),
            Err(Refused {
                code,
                message,
                detail,
            }) => Err(ReplyError::Remote {
                code: code.as_str().to_owned(),
                message,
                detail,
            }),
        };
        self.inbox.push_back(Incoming::Reply { id, result });
        self.arm();
        Ok(id)
    }

    /// Drop a [`Request::Call`] that waits for its reply, and tell the hub. No
    /// [`Incoming::Reply`] arrives for it. An id that does not wait does nothing. An edit
    /// cannot be cancelled, because the hub applies it when it gets it.
    pub fn cancel(&mut self, id: u64) -> Result<()> {
        match self.pending.get(&id).map(|p| p.kind) {
            Some(Kind::Call) => {
                self.pending.remove(&id);
                self.send(&Message::Request {
                    id: None,
                    from: None,
                    op: Operation::Cancel { target: id },
                })
            }
            Some(_) => Err(Error::InvalidValue("only a call can be cancelled".into())),
            None => {
                self.take(id);
                self.arm();
                Ok(())
            }
        }
    }

    /// Claim `path` (and everything below it) in `datastore`. If another provider is the
    /// owner of the path, [`Incoming::Owner`] tells it.
    pub fn claim(
        &mut self,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: &str,
    ) -> Result<()> {
        self.claim_with(datastore, path, priority, on_lost, true)
    }

    /// [`Peer::claim`] with `preempt`. With `false`, the claim that the peer makes again
    /// after it lost its connection does not take the path from an owner that is alive.
    /// It waits until no other claim is the owner (docs/preempt-design.md). The first
    /// claim follows its priority.
    ///
    /// `preempt` is only about a claim that the peer makes again. After a hub starts again,
    /// each peer connects again. For the first 10 s (`preempt_grace_ms` of the hub), the hub
    /// then follows the priority, so the order of the connections does not decide the owner.
    pub fn claim_with(
        &mut self,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: &str,
        preempt: bool,
    ) -> Result<()> {
        self.run(Request::Claim {
            datastore: datastore.into(),
            path: path.into(),
            priority,
            on_lost: on_lost.into(),
            preempt,
            refresh: None,
        })
    }

    /// [`Peer::claim`], and a `get` of the data asks this peer for fresh data first, at
    /// most once in `every` (docs/pull-read-design.md). The peer gets
    /// [`Incoming::Refresh`]: it writes the data, then answers. The hub keeps a shortest
    /// time of its own (100 ms).
    pub fn claim_refresh(
        &mut self,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: &str,
        every: Duration,
    ) -> Result<()> {
        self.claim_refresh_with(datastore, path, priority, on_lost, true, every)
    }

    /// [`Peer::claim_refresh`] with `preempt`, as [`Peer::claim_with`] has it.
    pub fn claim_refresh_with(
        &mut self,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: &str,
        preempt: bool,
        every: Duration,
    ) -> Result<()> {
        self.run(Request::Claim {
            datastore: datastore.into(),
            path: path.into(),
            priority,
            on_lost: on_lost.into(),
            preempt,
            refresh: Some(every),
        })
    }

    /// Give up a claim; what happens to the data is the claim's `on_lost`.
    pub fn unclaim(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.run(Request::Unclaim {
            datastore: datastore.into(),
            path: path.into(),
        })
    }

    /// Keep the other peers from changing an `any` datastore. The lock ends with
    /// [`Peer::unlock`] or with the connection. The error is `lock_denied` if the lock is
    /// not free.
    pub fn lock(&mut self, datastore: &str) -> Result<()> {
        self.run(Request::Lock {
            datastore: datastore.into(),
        })
    }

    /// Give up the lock. The error is `lock_denied` if this peer does not hold it.
    pub fn unlock(&mut self, datastore: &str) -> Result<()> {
        self.run(Request::Unlock {
            datastore: datastore.into(),
        })
    }

    /// Give the `commit_to` datastore of `candidate` the content of the candidate
    /// (RFC 6241 §8.3.4.1). The hub checks all of the candidate first. Success means that
    /// the datastore has the content, not that a program applied it.
    pub fn commit(&mut self, candidate: &str) -> Result<()> {
        self.run(Request::Commit {
            datastore: candidate.into(),
        })
    }

    /// Give `candidate` the content of its `commit_to` datastore again.
    pub fn discard(&mut self, candidate: &str) -> Result<()> {
        self.run(Request::Discard {
            datastore: candidate.into(),
        })
    }

    /// Check all of `datastore` against its schema. Nothing changes.
    pub fn validate(&mut self, datastore: &str) -> Result<()> {
        self.run(Request::Validate {
            datastore: datastore.into(),
        })
    }

    fn send_edit(
        &mut self,
        datastore: &str,
        edits: Vec<Edit>,
        ignore: bool,
        if_version: Option<&str>,
    ) -> Result<()> {
        self.run(Request::Edit {
            datastore: datastore.into(),
            edits,
            ignore,
            if_version: if_version.map(str::to_owned),
            before: false,
        })
    }

    /// Merge `yaml` at `path`. `ignore` drops the edit silently when this
    /// peer does not own the path. Below the path, the data of another owner stays: a
    /// change of it is `not_owner`, or is dropped with `ignore`
    /// (docs/write-ownership-design.md).
    pub fn merge(&mut self, datastore: &str, path: &str, yaml: &str, ignore: bool) -> Result<()> {
        self.send_edit(datastore, vec![Edit::merge(path, yaml)], ignore, None)
    }

    /// Delete the node at `path`. It is an error (`missing`) if there is none.
    pub fn delete(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.delete_as(EditOp::Delete, datastore, path)
    }

    /// Delete the node at `path` if it exists.
    pub fn remove(&mut self, datastore: &str, path: &str) -> Result<()> {
        self.delete_as(EditOp::Remove, datastore, path)
    }

    fn delete_as(&mut self, op: EditOp, datastore: &str, path: &str) -> Result<()> {
        let edit = Edit {
            insert: None,
            op,
            path: path.into(),
            yaml: None,
        };
        self.send_edit(datastore, vec![edit], false, None)
    }

    /// Make several changes at once: the hub applies all of them, or none. `ignore` drops
    /// the whole edit silently when this peer does not own one of the paths. A datastore
    /// without a schema has no `insert`.
    pub fn edit(&mut self, datastore: &str, edits: &[Edit], ignore: bool) -> Result<()> {
        self.send_edit(datastore, edits.to_vec(), ignore, None)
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
        self.send_edit(datastore, edits.to_vec(), ignore, Some(version))
    }

    /// Like [`Peer::edit`], with all the options of an edit. A peer without a connection
    /// refuses `if_version` and `before` with `NotConnected`.
    pub fn edit_with(
        &mut self,
        datastore: &str,
        edits: &[Edit],
        options: &EditOptions,
    ) -> Result<()> {
        self.run(Request::Edit {
            datastore: datastore.into(),
            edits: edits.to_vec(),
            ignore: options.ignore,
            if_version: options.if_version.clone(),
            before: options.before,
        })
    }

    /// Send an event (not stored) under `path`.
    pub fn event(&mut self, datastore: &str, path: &str, yaml: &str) -> Result<()> {
        self.run(Request::Event {
            datastore: datastore.into(),
            path: path.into(),
            yaml: yaml.into(),
        })
    }

    /// Subscribe to `pattern`; the returned number tags what arrives for it.
    /// With `initial`, the current content comes first, then `Synced`. With `local`, the
    /// peer also keeps the data for [`Peer::read`] (docs/local-data-design.md): the
    /// current content always comes first then, the peer keeps only what the pattern
    /// matches, and two local subscriptions of one datastore must not be able to have the
    /// same data. With `local`, the function returns when the content is in the peer. It
    /// also returns if the connection is lost before that, or after 10 s.
    pub fn subscribe(
        &mut self,
        datastore: &str,
        pattern: &str,
        options: SubOptions,
    ) -> Result<u64> {
        let request = Request::Subscribe {
            datastore: datastore.into(),
            pattern: pattern.into(),
            initial: options.initial,
            local: options.local,
        };
        let (sub, _) = self.ask(request)?;
        // the local data is complete when the function returns
        let end = Instant::now() + REPLY_TIMEOUT;
        while options.local && !self.local.complete(sub) && self.link == Link::Up {
            let now = Instant::now();
            if now >= end || self.pump(now + Duration::from_millis(200)).is_err() {
                break;
            }
        }
        Ok(sub)
    }

    /// The data that the peer keeps at `path`, a path without a wildcard. No message goes
    /// to the hub. It is an error if no local subscription has the path. The data changes
    /// when a function of the peer reads the messages of the hub. After the connection is
    /// lost, the data stays and all of it is stale. The `version` is empty. The read does
    /// not ask the owners for fresh data (docs/pull-read-design.md).
    pub fn read(&mut self, datastore: &str, path: &str) -> Result<Content> {
        let found = self.local.read(datastore, path, !self.connected())?;
        Ok(Content {
            yaml: found.yaml,
            stale: found.stale,
            version: String::new(),
            unrefreshed: Vec::new(),
        })
    }

    /// End a subscription.
    pub fn unsubscribe(&mut self, sub: u64) -> Result<()> {
        self.run(Request::Unsubscribe { sub })
    }

    /// The content at `path` now, read once with the operation `get`. The answer also
    /// names the stale paths that touch it. If an owner wants it, the hub first asks it for
    /// fresh data and waits up to 5 s ([`Peer::claim_refresh`]).
    pub fn get(&mut self, datastore: &str, path: &str) -> Result<Content> {
        self.get_request(datastore, path, None)
    }

    /// [`Peer::get`] that waits up to `timeout` for fresh data from the owners (1 ms to
    /// 60 s). [`Content::unrefreshed`] names the paths that got none.
    pub fn get_within(
        &mut self,
        datastore: &str,
        path: &str,
        timeout: Duration,
    ) -> Result<Content> {
        self.get_request(datastore, path, Some(timeout))
    }

    fn get_request(
        &mut self,
        datastore: &str,
        path: &str,
        timeout: Option<Duration>,
    ) -> Result<Content> {
        let request = Request::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout,
        };
        match self.ask(request)?.1 {
            Answer::Content(content) => Ok(content),
            _ => Err(Error::Protocol("`get` answered without content".into())),
        }
    }

    /// Ask the owner of `path` to do something and wait for the answer (YAML).
    pub fn call(
        &mut self,
        datastore: &str,
        path: &str,
        yaml: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let request = Request::Call {
            datastore: datastore.into(),
            path: path.into(),
            yaml: yaml.map(str::to_owned),
            timeout,
        };
        match self.ask(request)?.1 {
            Answer::Call(reply) => Ok(reply),
            _ => Err(Error::Protocol("`call` answered without a reply".into())),
        }
    }

    fn answer_call(
        &mut self,
        call: &IncomingCall,
        result: std::result::Result<Option<Value>, (Code, String)>,
    ) -> Result<()> {
        if self.offline() {
            return Err(Error::NotConnected("the connection is lost".into()));
        }
        self.calls.retain(|c| !(c.0 == call.from && c.1 == call.id));
        self.send(&Message::Reply {
            to: Some(call.from.clone()),
            reply: Reply {
                version: None,
                id: call.id,
                result,
                stale: Vec::new(),
                detail: None,
                unrefreshed: Vec::new(),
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

    /// The YANG library of the hub: its schemas, their modules and its datastores
    /// (docs/yang-library-design.md).
    pub fn get_library(&mut self) -> Result<Library> {
        match self.ask(Request::GetLibrary)?.1 {
            Answer::Library(library) => Ok(library),
            _ => Err(Error::Protocol(
                "`get_library` answered without a library".into(),
            )),
        }
    }

    /// The text of the module or the submodule `name`, of the revision `revision` if it is
    /// given. Without `revision`, the name must have one revision only.
    pub fn get_module(&mut self, name: &str, revision: Option<&str>) -> Result<ModuleText> {
        let request = Request::GetModule {
            name: name.to_owned(),
            revision: revision.map(str::to_owned),
        };
        match self.ask(request)?.1 {
            Answer::Module(text) => Ok(text),
            _ => Err(Error::Protocol(
                "`get_module` answered without a text".into(),
            )),
        }
    }

    /// The peers the hub knows, all or those called `name`.
    pub fn list_peers(&mut self, name: Option<&str>) -> Result<Vec<PeerSummary>> {
        let request = Request::ListPeers {
            name: name.map(str::to_owned),
        };
        match self.ask(request)?.1 {
            Answer::Peers(peers) => Ok(peers),
            _ => Err(Error::Protocol(
                "`list_peers` answered without a list".into(),
            )),
        }
    }

    /// Serve the connection for up to `timeout` and return what arrived that
    /// no call was waiting for. Returns early when something arrived.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<Incoming>> {
        let got = self.serve(timeout, usize::MAX);
        self.arm();
        got
    }

    /// [`Peer::poll`] that returns at most `max` (1 or more) of what arrived. The rest stays
    /// in the peer, and [`Peer::fd`] stays readable for it. So an event loop that runs one
    /// ready function at a time can serve the other fds first.
    pub fn poll_max(&mut self, timeout: Duration, max: usize) -> Result<Vec<Incoming>> {
        if max == 0 {
            return Err(Error::InvalidValue("`max` must be 1 or more".into()));
        }
        let got = self.serve(timeout, max);
        self.arm();
        got
    }

    fn serve(&mut self, timeout: Duration, max: usize) -> Result<Vec<Incoming>> {
        let deadline = Instant::now() + timeout;
        loop {
            let n = self.inbox.len().min(max);
            if n > 0 {
                return Ok(self.inbox.drain(..n).collect());
            }
            if let Err(e) = self.pump(deadline) {
                let n = self.inbox.len().min(max);
                return if n == 0 {
                    Err(e)
                } else {
                    Ok(self.inbox.drain(..n).collect())
                };
            }
            if Instant::now() >= deadline && self.inbox.is_empty() {
                return Ok(Vec::new());
            }
        }
    }
}

impl Drop for Peer {
    /// Write what is still in the queue, for example the reply to a call.
    fn drop(&mut self) {
        let end = Instant::now() + DROP_FLUSH;
        let open = !self.closed && !matches!(self.link, Link::Lost(_));
        while open && matches!(self.chan.flush(), Ok(false)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The wire operation of `request`, what its answer holds and how long to wait for it.
fn operation(request: Request) -> Result<(Operation, Kind, Duration)> {
    let done = |op| Ok((op, Kind::Done, REPLY_TIMEOUT));
    match request {
        Request::Claim {
            datastore,
            path,
            priority,
            on_lost,
            preempt,
            refresh,
        } => {
            let on_lost = match on_lost.as_str() {
                "remove" => OnLost::Remove,
                "stale" => OnLost::Stale,
                "keep" => OnLost::Keep,
                o => {
                    return Err(Error::InvalidValue(format!(
                        "on_lost is remove, stale or keep, not `{o}`"
                    )))
                }
            };
            done(Operation::Claim {
                datastore,
                path,
                priority,
                on_lost,
                preempt,
                restore: false,
                refresh_ms: refresh.map(millis),
            })
        }
        Request::Unclaim { datastore, path } => done(Operation::Unclaim { datastore, path }),
        Request::Lock { datastore } => done(Operation::Lock { datastore }),
        Request::Unlock { datastore } => done(Operation::Unlock { datastore }),
        Request::Commit { datastore } => done(Operation::Commit { datastore }),
        Request::Discard { datastore } => done(Operation::Discard { datastore }),
        Request::Validate { datastore } => done(Operation::Validate { datastore }),
        Request::Edit {
            datastore,
            edits,
            ignore,
            if_version,
            before,
        } => done(Operation::Edit {
            datastore,
            edits: changes(&edits)?,
            ack: Ack::Back2Back,
            ignore,
            if_version,
            before,
        }),
        Request::Event {
            datastore,
            path,
            yaml,
        } => done(Operation::Event {
            datastore,
            path,
            payload: Some(value_of(&yaml)?),
        }),
        Request::Subscribe {
            datastore,
            pattern,
            initial,
            local,
        } => done(Operation::Subscribe {
            datastore,
            path: pattern,
            initial: initial || local,
            tags: true,
            // a local subscription gets the subset of the schema (docs/peer-schema-design.md)
            schema: local.then(|| "true".to_owned()),
        }),
        Request::Unsubscribe { sub } => done(Operation::Unsubscribe { sub }),
        Request::Get {
            datastore,
            path,
            timeout,
        } => Ok((
            Operation::Get {
                datastore,
                path,
                timeout_ms: timeout.map(millis),
            },
            Kind::Content,
            timeout.map_or(REPLY_TIMEOUT, |t| t.saturating_add(CALL_MARGIN)),
        )),
        Request::Call {
            datastore,
            path,
            yaml,
            timeout,
        } => {
            let op = Operation::Call {
                datastore,
                path,
                timeout_ms: Some(millis(timeout)),
                payload: yaml.as_deref().map(value_of).transpose()?,
            };
            Ok((op, Kind::Call, timeout.saturating_add(CALL_MARGIN)))
        }
        Request::ListPeers { name } => {
            Ok((Operation::ListPeers { name }, Kind::Peers, REPLY_TIMEOUT))
        }
        Request::GetLibrary => Ok((Operation::GetLibrary, Kind::Library, REPLY_TIMEOUT)),
        Request::GetModule { name, revision } => Ok((
            Operation::GetModule { name, revision },
            Kind::Module,
            REPLY_TIMEOUT,
        )),
    }
}

/// `d` in whole milliseconds, as the wire has it.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn changes(edits: &[Edit]) -> Result<Vec<Change>> {
    let mut out = Vec::new();
    for e in edits {
        let kind = match e.op {
            EditOp::Merge => EditKind::Merge,
            EditOp::Replace => EditKind::Replace,
            EditOp::Create => EditKind::Create,
            EditOp::Delete => EditKind::Delete,
            EditOp::Remove => EditKind::Remove,
            EditOp::None => EditKind::None,
        };
        if e.insert.is_some() {
            return Err(Error::InvalidValue(
                "`insert` needs a datastore with a schema".into(),
            ));
        }
        out.push(Change {
            kind,
            path: e.path.clone(),
            payload: e.yaml.as_deref().map(edit_value_of).transpose()?,
        });
    }
    Ok(out)
}

/// What a reply of the hub says about a request of `kind`.
fn answer(kind: Kind, r: Reply) -> std::result::Result<Answer, ReplyError> {
    let payload = match r.result {
        Ok(payload) => payload,
        Err((code, message)) => {
            return Err(ReplyError::Remote {
                code: code.as_str().to_owned(),
                message,
                detail: r.detail,
            })
        }
    };
    Ok(match kind {
        Kind::Done => Answer::Done,
        Kind::Content => Answer::Content(Content {
            yaml: yaml_of(&payload),
            stale: r.stale,
            version: r.version.unwrap_or_default(),
            unrefreshed: r.unrefreshed,
        }),
        Kind::Call => Answer::Call(payload.map(|v| wire::emit(&v))),
        Kind::Peers => Answer::Peers(summaries(payload)?),
        Kind::Library => Answer::Library(library(payload)?),
        Kind::Module => Answer::Module(module_text(payload)?),
    })
}

/// The text of the scalar `k` of `v`.
fn text_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// The list `k` of `v`. A missing list is empty if `optional`. A value that is not a list
/// is `None`.
fn list_of<'v>(v: &'v Value, k: &str, optional: bool) -> Option<&'v [Value]> {
    match v.get(k) {
        None if optional => Some(&[]),
        None => None,
        Some(l) => l.as_list(),
    }
}

/// The scalars of the list `k` of `v`. A missing list is empty. A value that is not a list
/// of scalars is `None`.
fn texts_of(v: &Value, k: &str) -> Option<Vec<String>> {
    list_of(v, k, true)?
        .iter()
        .map(|x| x.as_str().map(str::to_owned))
        .collect()
}

/// A module of the payload of `get_library`. The lists that are empty can be left out.
fn library_module(m: &Value) -> Option<LibraryModule> {
    Some(LibraryModule {
        name: text_of(m, "name")?,
        revision: text_of(m, "revision"),
        namespace: text_of(m, "namespace")?,
        submodules: list_of(m, "submodules", true)?
            .iter()
            .map(|s| Some((text_of(s, "name")?, text_of(s, "revision"))))
            .collect::<Option<_>>()?,
        features: texts_of(m, "features")?,
        deviations: texts_of(m, "deviations")?,
    })
}

/// The payload of `get_library`. Each field that the hub always sends must be there.
fn library(payload: Option<Value>) -> std::result::Result<Library, ReplyError> {
    let read = |p: &Value| -> Option<Library> {
        let modules = |s: &Value, k: &str| {
            list_of(s, k, false)?
                .iter()
                .map(library_module)
                .collect::<Option<Vec<_>>>()
        };
        let schemas = list_of(p, "schemas", false)?
            .iter()
            .map(|s| {
                Some(LibrarySchema {
                    name: text_of(s, "name")?,
                    modules: modules(s, "modules")?,
                    import_only: modules(s, "import_only")?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let datastores = list_of(p, "datastores", false)?
            .iter()
            .map(|d| {
                Some(LibraryDatastore {
                    name: text_of(d, "name")?,
                    schema: text_of(d, "schema"),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Library {
            content_id: text_of(p, "content_id")?,
            schemas,
            datastores,
        })
    };
    payload
        .as_ref()
        .and_then(read)
        .ok_or_else(|| ReplyError::Protocol("`get_library` answered without a library".into()))
}

fn module_text(payload: Option<Value>) -> std::result::Result<ModuleText, ReplyError> {
    let bad = || ReplyError::Protocol("`get_module` answered without a text".into());
    let p = payload.ok_or_else(bad)?;
    Ok(ModuleText {
        name: text_of(&p, "name").ok_or_else(bad)?,
        revision: text_of(&p, "revision"),
        text: text_of(&p, "text").ok_or_else(bad)?,
    })
}

fn summaries(payload: Option<Value>) -> std::result::Result<Vec<PeerSummary>, ReplyError> {
    let none = || ReplyError::Protocol("`list_peers` answered without a list".into());
    let Some(Value::Map(m)) = payload else {
        return Err(none());
    };
    let list = m
        .iter()
        .find(|(k, _)| k == "peers")
        .and_then(|(_, v)| v.as_list())
        .ok_or_else(none)?;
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

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
