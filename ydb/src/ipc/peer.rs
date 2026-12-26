//! A peer of the hub (docs/ipc-design.md): connect, owner registration paths, write
//! state, subscribe, send requests and answer them.
//!
//! There are two ways to send a request. [`Peer::start`] sends it and returns at once,
//! and the reply arrives from [`Peer::poll`] as [`Incoming::Reply`]
//! (docs/nonblocking-design.md). The other functions (`register`, `get`, `call`, ...) start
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
use super::message::{Cause, Code, Message, Missing, NodeMetadata, Notice, Reply};
use super::op::{self, Ack, Change, EditKind, LostMark, Nodes, OnLost, Operation, OwnerState};
use super::session::{Hello, Range, Session};
use super::transport::{self, Channel, Limits, Queued};
use super::wire::{self, Value};
use crate::error::{Error, Result};
use crate::error::{ErrorDetail, ErrorEntry};
use crate::ipc::session::{check_max_frame, STANDARD_MAX_FRAME};
use crate::{Edit, EditOp};

/// How a peer introduces itself.
#[derive(Clone, Debug)]
pub struct PeerOptions {
    /// The name of the peer; several peers may share it.
    pub name: String,
    /// The lease the peer asks for; the hub may change it.
    pub lease_ms: Option<u64>,
    /// How long to wait for the hub's `welcome`.
    pub connect_timeout: Duration,
    /// Largest message of this peer: 16 MiB by default, at most 32 MiB. The connection uses
    /// the smaller of this value and the value of the hub.
    pub max_frame: usize,
    /// The peer connects again after the connection is lost, registers again and
    /// writes its data again (docs/reconnect-design.md). Without it, the peer ends with
    /// the connection.
    pub reconnect: bool,
    /// The most bytes that wait to go to the hub: 128 MiB by default, 1 or more. A request
    /// that does not fit is [`Error::QueueFull`].
    pub send_queue: usize,
}

impl PeerOptions {
    /// A peer called `name`.
    pub fn new(name: impl Into<String>) -> PeerOptions {
        PeerOptions {
            name: name.into(),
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
    /// `unix`, `unix-abstract` or `tcp`.
    pub transport: String,
    /// What the transport knows: `address`, and `pid`, `uid`, `gid` for Unix sockets.
    pub info: Vec<(String, String)>,
    /// What the peer does: its registrations, in the order of their numbers.
    pub registrations: Vec<RegistrationSummary>,
}

/// One registration of a peer, as [`Peer::list_peers`] gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationSummary {
    /// The number of the registration on the connection of its peer.
    pub reg: u64,
    /// The datastore of the registration.
    pub datastore: String,
    /// The path, or the paths of an owner with more than one.
    pub paths: Vec<String>,
    /// The registration has the role subscriber.
    pub subscriber: bool,
    /// The registration has the role owner.
    pub owner: bool,
    /// The requests that the owner answers.
    pub handles: Vec<Handle>,
    /// The priority of the owner. 0 without the role owner.
    pub priority: i64,
    /// The shortest time between two requests for fresh data ([`Registration::refresh`]).
    pub refresh: Option<Duration>,
}

/// The hub asks an owner for its data of now ([`Incoming::Get`]). Answer it with
/// [`Peer::respond_get`] or [`Peer::respond_get_error`] (docs/owner-load-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingGet {
    /// Who asks: the id of the hub.
    pub from: String,
    /// The id of the request.
    pub id: u64,
    /// The registration of the peer.
    pub reg: u64,
    /// The datastore of the registration.
    pub datastore: String,
    /// Where the hub wants the data. For the first request, the paths of the registration.
    pub paths: Vec<String>,
    /// Time left, as the hub counts it.
    pub timeout_ms: u64,
    /// The first request of the registration. Without it, another peer reads the path. For
    /// both, the hub takes the configuration and the state, and the data at the paths that
    /// the answer does not have goes away.
    pub initial: bool,
    /// The data that the peer held at the paths of the registration when it connected
    /// again, with the writes of the time without a connection: one tree from the root as
    /// YAML, with the tags of its lists. Only the first request after that has it, and only
    /// if a local subscription holds the paths (docs/reconnect-design.md). A program that
    /// has no other record of its data gives it back.
    pub held: Option<String>,
}

/// A request to answer with [`Peer::respond`] or [`Peer::respond_error`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingCall {
    /// The requester's peer id (set by the hub).
    pub from: String,
    /// The requester's id for the request.
    pub id: u64,
    /// The registration of the peer that owns the path (the number [`Peer::register`]
    /// returned).
    pub reg: u64,
    /// The datastore of the hub.
    pub datastore: String,
    /// The requested path.
    pub path: String,
    /// Time left, as the hub counts it.
    pub timeout_ms: u64,
    /// The payload as YAML.
    pub payload: Option<String>,
}

/// What happens to the node of a [`Delta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaOp {
    /// The node is new.
    Created,
    /// The node has another value.
    Modified,
    /// The node goes away.
    Deleted,
}

/// One entry of a change that an owner examines or applies: a leaf, an entry of a
/// leaf-list, an entry of a list or a presence container (docs/transaction-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delta {
    /// What happens to the node.
    pub op: DeltaOp,
    /// The path of the node.
    pub path: String,
    /// The value before as YAML. `None` for [`DeltaOp::Created`].
    pub old: Option<String>,
    /// The value after as YAML. `None` for [`DeltaOp::Deleted`].
    pub new: Option<String>,
}

/// A change that an owner examines ([`Incoming::Check`]) or applies ([`Incoming::Apply`]).
/// Answer `request` with [`Peer::respond`] or [`Peer::respond_error`]
/// (docs/transaction-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRequest {
    /// The request to answer. Its `path` is the first path of the registration.
    pub request: IncomingCall,
    /// The differences of the nodes that the paths of the registration match, which the hub
    /// computes: the entries that delete first, then the other entries.
    pub changes: Vec<Delta>,
    /// The request takes back a change that the owner applied: `changes` is the list of
    /// that change the other way.
    pub back: bool,
}

/// The data of the paths of a registration before and after a change, each as one tree
/// from the root: the result of [`Peer::trees`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeTrees {
    /// The tree before the change, as YAML. `None` is no data.
    pub old: Option<String>,
    /// The tree after the change, as YAML. `None` is no data.
    pub new: Option<String>,
}

/// What a request gave: the answer, or the error of the reply.
type ReplyResult = std::result::Result<Answer, ReplyError>;

/// What the hub sends that no call was waiting for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// The hub asks the owner if a change is good. The owner changes nothing. A
    /// registration with [`Handle::Check`] gets it.
    Check(ChangeRequest),
    /// The hub asks the owner to apply a change. Each owner registration gets
    /// it. If the change fails at another owner, the hub sends a second one with `back` and
    /// the list the other way, which takes the change back.
    Apply(ChangeRequest),
    /// A change under a registration with the role `subscriber`.
    Change {
        /// The registration (the number [`Peer::register`] returned).
        reg: u64,
        /// Where the change is.
        path: String,
        /// The new content as YAML; `None` for a delete.
        yaml: Option<String>,
        /// The content is a part of a change that is too large for one message, and the
        /// next part comes after it. The change is complete with the first event that has
        /// `false` here.
        more: bool,
        /// Why the content changed. Without [`Registration::loads`], it is
        /// [`Cause::Request`].
        cause: Cause,
    },
    /// The first data of an owner is in the datastore. It comes after the changes of that
    /// load, and only with [`Registration::loads`] (docs/storage-peer-design.md).
    OwnerLoaded {
        /// The registration.
        reg: u64,
        /// The datastore of the registration.
        datastore: String,
        /// The paths of the owner.
        paths: Vec<String>,
        /// The clock of the hub at the load, in milliseconds since 1970-01-01 UTC.
        time_ms: u64,
    },
    /// The start of the datastore is complete. Only with [`Registration::loads`]
    /// (docs/hub-config-design.md).
    Ready {
        /// The registration.
        reg: u64,
        /// The datastore of the registration.
        datastore: String,
        /// A new value for each run of the hub.
        run: String,
        /// What did not come in the time.
        missing: Vec<Missing>,
    },
    /// An event under a registration with the role `subscriber`.
    Event {
        /// The registration.
        reg: u64,
        /// Where the event happened.
        path: String,
        /// The payload as YAML.
        yaml: Option<String>,
    },
    /// The data at and below `path` belongs to an owner that is gone.
    Stale {
        /// The registration.
        reg: u64,
        /// The top of the stale data.
        path: String,
    },
    /// The initial content of the registration is complete.
    Synced {
        /// The registration.
        reg: u64,
    },
    /// The state of the peer as the owner of the path of a registration. The hub tells it
    /// when the peer is not the first owner at the start, and at each change after that.
    /// Without this event, the peer is the first owner of its path.
    Owner {
        /// The registration.
        reg: u64,
        /// The datastore of the registration.
        datastore: String,
        /// The path of the registration.
        path: String,
        /// [`OwnerState::First`] if the peer owns the path now.
        state: OwnerState,
    },
    /// A call to answer with [`Peer::respond`] or [`Peer::respond_error`].
    Call(IncomingCall),
    /// The hub asks the owner for its data of now: after the registration, and with
    /// [`Registration::refresh`] when a peer reads. Answer with [`Peer::respond_get`] or
    /// [`Peer::respond_get_error`]. Each owner registration gets the first one, and its
    /// paths are closed for the other peers until the hub has the answer
    /// (docs/owner-load-design.md).
    Get(IncomingGet),
    /// What the hub did with the answer to the first [`Incoming::Get`] of a registration.
    /// For a later one, the owner gets it only if the hub refuses the data.
    LoadResult {
        /// The registration.
        reg: u64,
        /// The datastore of the registration.
        datastore: String,
        /// The error, if the hub did not take the data. After the first request, the paths
        /// of the registration then stay closed for a change of another peer.
        error: Option<ErrorEntry>,
        /// What the check of the whole datastore found after the change. The hub has the
        /// data.
        warnings: Vec<ErrorEntry>,
    },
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
        /// What the hub found and did not refuse (docs/owner-edit-design.md).
        warnings: Vec<ErrorEntry>,
    },
    /// The connection is lost. The peer tries to connect again. Only a peer with
    /// [`PeerOptions::reconnect`] sends this.
    Lost,
    /// The connection is there again, and the hub accepted each request that restores
    /// the owner registrations, the data and the subscriptions. The peer has its state of
    /// before the loss.
    Connected,
    /// The connection is there again, and one or more parts of the state of the peer are
    /// not restored. No [`Incoming::Connected`] comes. The connection works, and the
    /// program decides what to do (docs/reconnect-design.md).
    RestoreFailed {
        /// The parts that are not restored.
        failures: Vec<RestoreFailure>,
    },
    /// The hub refused or did not understand a message.
    Error {
        /// The error code.
        code: String,
        /// The explanation for people.
        message: String,
    },
}

/// A part of the state of a peer that is not restored after the peer connected again
/// (docs/reconnect-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreFailure {
    /// The number of the registration.
    pub reg: u64,
    /// The datastore of the registration.
    pub datastore: String,
    /// The path of the registration.
    pub path: String,
    /// The error code of the hub, or `timeout` if no reply came. The code of the peer if
    /// the peer did not send the request.
    pub code: String,
    /// The explanation for people.
    pub message: String,
}

/// A request that an owner answers (docs/register-design.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// A `call` at the path or below it: the peer gets [`Incoming::Call`].
    Call,
    /// A change at the path or below it, before the datastore has it: the peer gets
    /// [`Incoming::Check`] and says if the change is good (docs/transaction-design.md).
    Check,
}

/// What a peer does at a path: the argument of [`Peer::register`]
/// (docs/register-design.md). The default has no role. Start from
/// [`Registration::subscriber`] or [`Registration::owner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// The peer gets what changes at the path, which can be a pattern.
    pub subscriber: bool,
    /// The peer writes the data at the path and below it. The path has no wildcard.
    pub owner: bool,
    /// The requests that the owner answers.
    pub handles: Vec<Handle>,
    /// More paths of the registration. An owner can also have `[key=*]` and `*` in a path.
    /// It owns the nodes that its paths match, and for a change it gets only those that
    /// change (docs/register-design.md). A subscriber gets the changes of each path.
    pub more_paths: Vec<String>,
    /// The order of `apply` between the owners that one change goes to: the higher
    /// priority comes first.
    pub priority: i64,
    /// What the hub does with the data when the owner is lost.
    pub on_lost: OnLost,
    /// When a peer reads the path, the hub asks the owner for fresh data with
    /// [`Incoming::Get`], at most once in this time. The hub uses at least its own shortest
    /// time (100 ms). `None`: the hub asks only after the registration
    /// (docs/pull-read-design.md).
    pub refresh: Option<Duration>,
    /// The subscriber gets the current content first, then [`Incoming::Synced`].
    pub initial: bool,
    /// The peer keeps the data of the registration, for [`Peer::read`]
    /// (docs/local-data-design.md). [`Registration::subscriber`] and
    /// [`Registration::owner`] set it. The peer keeps only what the paths match. Without
    /// `initial`, the peer keeps nothing.
    pub local: bool,
    /// The peers with the same group are copies of one program. One of them is active
    /// (docs/write-rule-design.md).
    pub group: Option<String>,
    /// The subscriber gets [`Incoming::OwnerLoaded`], [`Incoming::Ready`] and the cause of
    /// each change.
    pub loads: bool,
    /// The subscriber gets the configuration, and no state. In a datastore without a schema,
    /// all data is configuration.
    pub config_only: bool,
    /// The YAML of a change has the `!ydb!` tags of its lists (docs/local-data-design.md).
    /// The parsers of other languages refuse them.
    pub tags: bool,
}

impl Default for Registration {
    fn default() -> Self {
        Registration {
            subscriber: false,
            owner: false,
            handles: Vec::new(),
            more_paths: Vec::new(),
            priority: 0,
            on_lost: OnLost::Stale,
            refresh: None,
            initial: true,
            local: false,
            group: None,
            loads: false,
            config_only: false,
            tags: false,
        }
    }
}

impl Registration {
    /// The peer gets the current content, then what changes. It keeps the data, for
    /// [`Peer::read`].
    pub fn subscriber() -> Self {
        Registration {
            subscriber: true,
            local: true,
            ..Registration::default()
        }
    }

    /// True if the peer keeps the data of the registration: one with `local` that gets
    /// the current content. A copy needs that content.
    pub(crate) fn keeps(&self) -> bool {
        self.local && (self.subscriber || self.owner) && self.initial
    }

    /// True if the registration is that of an owner that keeps its data and is not a
    /// subscriber. For the hub it is a subscriber too. The program gets no event of the
    /// copy.
    pub(crate) fn copies(&self) -> bool {
        self.owner && !self.subscriber && self.keeps()
    }

    /// The peer owns the path with `priority`. It answers no request: see
    /// [`Registration::handles`]. It keeps the data of the path, for [`Peer::read`].
    pub fn owner(priority: i64) -> Self {
        Registration {
            owner: true,
            priority,
            local: true,
            ..Registration::default()
        }
    }
}

/// A request for [`Peer::start`]. Each variant does what the function of [`Peer`] with
/// the same name does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// [`Peer::register`]. The id of the request is the number of the registration.
    Register {
        /// The datastore of the hub.
        datastore: String,
        /// The path of an owner, or the pattern of a subscriber.
        path: String,
        /// What the peer does there.
        registration: Registration,
    },
    /// [`Peer::unregister`].
    Unregister {
        /// The number of the registration.
        reg: u64,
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
        /// As `timeout` of [`EditOptions`].
        timeout: Option<Duration>,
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
        /// As `timeout` of [`EditOptions`].
        timeout: Option<Duration>,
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
    /// [`Peer::get`].
    Get {
        /// The datastore of the hub.
        datastore: String,
        /// The path to read.
        path: String,
        /// How long the hub waits for fresh data from the owners. `None`: 5 s.
        timeout: Option<Duration>,
        /// The kind of the nodes of the answer.
        content: Nodes,
        /// Fill [`Content::metadata`].
        metadata: bool,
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

/// A registration that the peer makes again after it connects again, with the same number.
#[derive(Clone)]
struct RegRecord {
    reg: u64,
    datastore: String,
    path: String,
    r: Registration,
}

impl RegRecord {
    /// The wire operation of the registration.
    fn operation(&self, schema: Option<String>) -> Operation {
        let r = &self.r;
        let mut roles = Vec::new();
        // the hub sends the content and the changes for the copy of an owner
        roles.extend((r.subscriber || r.copies()).then_some(op::Role::Subscriber));
        roles.extend(r.owner.then_some(op::Role::Owner));
        let handle = |h: &Handle| match h {
            Handle::Call => op::Handle::Call,
            Handle::Check => op::Handle::Check,
        };
        let on_lost = match r.on_lost {
            // the default of the wire
            OnLost::Stale => vec![],
            OnLost::Remove => vec![LostMark::Remove],
            OnLost::Keep => vec![LostMark::Keep],
        };
        Operation::Register {
            reg: self.reg,
            datastore: self.datastore.clone(),
            path: self.path.clone(),
            more_paths: r.more_paths.clone(),
            roles,
            handles: r.handles.iter().map(handle).collect(),
            priority: r.priority,
            on_lost,
            refresh_ms: r.refresh.map(millis),
            group: r.group.clone(),
            initial: r.initial,
            tags: true,
            schema,
            loads: r.loads,
            config_only: r.config_only,
        }
    }
}

/// A `check` or an `apply` that waits for its answer.
struct Asked {
    from: String,
    id: u64,
    reg: u64,
    datastore: String,
    changes: Vec<op::Difference>,
    back: bool,
}

/// What the peer does when the hub accepts a request.
enum Note {
    None,
    /// Keep the record of the registration.
    Register(RegRecord),
    /// A request that restores a part of the state. The program gets no reply for it.
    Restore(Restored),
}

/// A part of the state that a request restores.
#[derive(Clone)]
enum Restored {
    Reg(u64),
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
    /// The time that the owners of the paths have to examine and apply the change, 1 ms
    /// to 60 s (docs/transaction-design.md). `None`: the time of the hub.
    pub timeout: Option<Duration>,
}

/// The answer of [`Peer::get`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    /// The content as YAML; `None` if there is nothing at the path.
    pub yaml: Option<String>,
    /// The paths whose data belongs to an owner that is gone, at, above or below the
    /// path that was read.
    pub stale: Vec<String>,
    /// The version of the datastore. It changes when the configuration changes. Give it
    /// to [`Peer::edit_if`]. Compare it only for equality.
    pub version: String,
    /// The paths whose owner did not give fresh data for this read: it refused, it did
    /// not answer in time, or it was lost (docs/pull-read-design.md).
    pub unrefreshed: Vec<String>,
    /// The time and the owners of the nodes, for [`Peer::get_metadata`].
    pub metadata: Option<NodeMetadata>,
}

/// A datastore of the hub, as the hub lists it in its welcome message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatastoreInfo {
    /// The name that messages use to select the datastore.
    pub name: String,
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
    /// The warnings of the last reply that a function waited for.
    warnings: Vec<ErrorEntry>,
    pending: HashMap<u64, Pending>,
    /// Bytes wait in the queue, so the socket is watched for write.
    want_write: bool,
    closed: bool,
    /// The data of the local subscriptions.
    local: Local,
    /// The `unregister` requests that wait: the id of the request and its registration.
    ending: HashMap<u64, u64>,
    /// The `check` and `apply` requests without an answer, each with its differences as
    /// the hub sent them.
    asked: Vec<Asked>,
    /// The replies of the owner registrations whose copy is not complete, by registration.
    /// The program gets the reply with the copy (docs/local-data-design.md).
    copying: HashMap<u64, Incoming>,
    addr: Address,
    opts: PeerOptions,
    link: Link,
    /// The wait before the next try, if the try that comes now fails.
    wait: Duration,
    /// What the peer makes again after it connects again.
    regs: Vec<RegRecord>,
    /// The parts of the state that the restore did not restore, until the program gets
    /// them with [`Incoming::RestoreFailed`].
    failures: Vec<RestoreFailure>,
    /// The data that the peer held at the paths of an owner registration before it
    /// registered again, for the first `get` of that registration: its number and the data
    /// (docs/owner-load-design.md).
    held: Vec<(u64, String)>,
    /// The calls that the program did not answer yet: the caller and its request id.
    calls: Vec<(String, u64)>,
}

/// The YAML for a program. It has no tags: the parsers of other languages refuse them.
fn yaml_of(v: &Option<Value>) -> Option<String> {
    v.as_ref().map(|v| wire::emit(&v.untagged()))
}

/// A content of a `check` or of an `apply` as the program gets it: without tags, and each
/// member with the name that a `get` gives. The hub writes the module of some members
/// (`module:name`), and the paths of the differences need it (docs/ipc-design.md).
///
/// `modules`: the datastore has a schema, so a name can have a module. Two members of a
/// node whose names differ only in the module keep the module.
fn content_yaml(v: &Option<Value>, modules: bool) -> Option<String> {
    if !modules {
        return v.as_ref().map(|v| wire::emit(&v.untagged()));
    }
    fn named(v: &Value) -> Value {
        match v {
            Value::Scalar(_) => v.clone(),
            Value::List(l) => Value::List(l.iter().map(named).collect()),
            Value::Tagged(_, inner) => named(inner),
            Value::Map(m) => {
                let bare = |k: &String| k.split_once(':').map_or(k.as_str(), |(_, n)| n).to_owned();
                let alone = |k: &String| m.iter().filter(|(o, _)| bare(o) == bare(k)).count() == 1;
                let name = |k: &String| if alone(k) { bare(k) } else { k.clone() };
                Value::Map(m.iter().map(|(k, v)| (name(k), named(v))).collect())
            }
        }
    }
    v.as_ref().map(|v| wire::emit(&named(v)))
}

/// Read the YAML that a program gives. `send` checks the size of the message.
fn value_of(yaml: &str) -> Result<Value> {
    wire::parse(yaml, &wire::Limits::frame(usize::MAX)).map_err(|e| Error::Yaml(e.to_string()))
}

/// Read the YAML of an edit. It can have the tag of a list or of a leaf-list
/// (`!ydb!list:name`, `!ydb!leaf-list`), without a `%TAG` line.
pub(crate) fn edit_value_of(yaml: &str) -> Result<Value> {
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
            warnings: Vec::new(),
            pending: HashMap::new(),
            want_write: false,
            closed: false,
            local: Local::default(),
            ending: HashMap::new(),
            copying: HashMap::new(),
            asked: Vec::new(),
            addr: a,
            opts,
            link: Link::Up,
            wait: FIRST_WAIT,
            regs: Vec::new(),
            failures: Vec::new(),
            held: Vec::new(),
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
        let hello = Hello {
            proto: Range { min: 1, max: 1 },
            name: self.opts.name.clone(),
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

    /// The largest message of the connection.
    pub(crate) fn max_frame(&self) -> usize {
        self.max_frame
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
        self.asked.clear();
        // the hub accepted these registrations, and their copies come after the restore
        let mut held: Vec<_> = self.copying.drain().collect();
        held.sort_by_key(|(reg, _)| *reg);
        self.inbox.extend(held.into_iter().map(|(_, i)| i));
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

    /// Register as an owner again, and register as a subscriber again. The hub asks each
    /// owner registration for its data (docs/owner-load-design.md). The hub handles the requests in this order. False: the connection is lost
    /// again.
    fn restore(&mut self) -> bool {
        self.link = Link::Restoring;
        // A try that ended before its result keeps its failures. The peer does not try a
        // refused registration again.
        let mut sent = true;
        let regs = self.regs.clone();
        // The data that the peer holds, before a registration gets the content of the hub.
        // The program gets it with the first `get` of the registration.
        self.held.clear();
        for c in regs.iter().filter(|c| c.r.owner) {
            let mut paths = vec![c.path.as_str()];
            paths.extend(c.r.more_paths.iter().map(String::as_str));
            if let Some(data) = self.local.held_tree(&c.datastore, &paths) {
                self.held.push((c.reg, data));
            }
        }
        let (owners, others): (Vec<_>, Vec<_>) = regs.into_iter().partition(|c| c.r.owner);
        for c in owners {
            sent &= self.register_again(c);
        }
        for c in others {
            sent &= self.register_again(c);
        }
        if sent {
            self.finish_restore();
        }
        sent
    }

    /// Send the registration `c` again. False: the connection is lost again.
    fn register_again(&mut self, c: RegRecord) -> bool {
        // the hub does not send a subset again that the peer has
        let digest = || self.local.digest(c.reg).unwrap_or("true".into());
        let op = c.operation(c.r.keeps().then(digest));
        if c.r.subscriber || c.r.copies() {
            self.local.again(c.reg);
        }
        self.restore_with(Some(c.reg), op, Restored::Reg(c.reg))
    }

    /// Send a request of the restore. False: the connection is lost again.
    fn restore_with(&mut self, id: Option<u64>, op: Operation, part: Restored) -> bool {
        let not_sent = part.clone();
        let note = Note::Restore(part);
        match self.begin(id, op, Kind::Done, REPLY_TIMEOUT, note) {
            Ok(_) => true,
            // the message is too large: the other parts can go
            Err(e) if matches!(&e, Error::Io(io) if io.kind() == io::ErrorKind::InvalidInput) => {
                let message = format!("the peer did not send the request: {e}");
                self.restore_failed(not_sent, e.code().to_owned(), message);
                true
            }
            Err(_) => false,
        }
    }

    /// Note that `part` is not restored. A registration that is not restored goes out of
    /// the record, with the data that the peer holds for it.
    fn restore_failed(&mut self, part: Restored, code: String, message: String) {
        let Restored::Reg(reg) = part;
        let at = self.regs.iter().position(|c| c.reg == reg);
        let gone = at.map(|at| self.regs.remove(at));
        self.local.remove(reg);
        let (datastore, path) = gone.map(|c| (c.datastore, c.path)).unwrap_or_default();
        self.failures.push(RestoreFailure {
            reg,
            datastore,
            path,
            code,
            message,
        });
    }

    /// Tell the program when no request of the restore waits.
    fn finish_restore(&mut self) {
        let waits = |p: &Pending| matches!(p.note, Note::Restore(_));
        if self.link == Link::Restoring && !self.pending.values().any(waits) {
            self.link = Link::Up;
            self.wait = FIRST_WAIT;
            // the state of before the loss, or the list of what is missing
            let failures = std::mem::take(&mut self.failures);
            self.inbox.push_back(match failures.is_empty() {
                true => Incoming::Connected,
                false => Incoming::RestoreFailed { failures },
            });
        }
    }

    /// The reply of the hub to a request of the restore.
    fn restore_reply(&mut self, part: Restored, result: std::result::Result<(), (Code, String)>) {
        if let Err((code, message)) = result {
            self.restore_failed(part, code.as_str().to_owned(), message);
        }
        self.finish_restore();
    }

    /// The hub accepted a request: keep the record of a registration.
    fn record(&mut self, note: Note) {
        if let Note::Register(c) = note {
            self.regs.push(c);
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
            match Message::from_text(text, &wire::Limits::frame(self.max_frame).with_owner_tags()) {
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

    /// True if the registration `reg` is the copy of an owner that is not a subscriber.
    fn copy_only(&self, reg: u64) -> bool {
        self.regs.iter().any(|c| c.reg == reg && c.r.copies())
    }

    fn keep(&mut self, m: Message) {
        let i = match m {
            Message::Notify { reg, notice } => match notice {
                Notice::Change {
                    datastore,
                    path,
                    delete,
                    payload,
                    more,
                    cause,
                } => {
                    self.local
                        .change(&datastore, reg, &path, delete, payload.as_ref());
                    if self.copy_only(reg) {
                        return;
                    }
                    let tags = self.regs.iter().any(|c| c.reg == reg && c.r.tags);
                    let yaml = match (delete, tags) {
                        (true, _) => None,
                        (_, true) => payload.as_ref().map(wire::emit),
                        _ => yaml_of(&payload),
                    };
                    Incoming::Change {
                        reg,
                        path,
                        yaml,
                        more,
                        cause,
                    }
                }
                Notice::Event { path, payload, .. } => Incoming::Event {
                    reg,
                    path,
                    yaml: yaml_of(&payload),
                },
                Notice::Stale { datastore, path } => {
                    self.local.stale(&datastore, reg, &path);
                    if self.copy_only(reg) {
                        return;
                    }
                    Incoming::Stale { reg, path }
                }
                Notice::Synced => {
                    self.local.mark_synced(reg);
                    if self.copy_only(reg) {
                        // the copy is complete: the program gets the reply now
                        self.inbox.extend(self.copying.remove(&reg));
                        return;
                    }
                    Incoming::Synced { reg }
                }
                // the subset is for the library, not for the program
                Notice::Schema {
                    digest,
                    nodes,
                    more,
                } => {
                    return self.local.schema(reg, digest, nodes.as_ref(), more);
                }
                Notice::Owner {
                    datastore,
                    path,
                    state,
                } => Incoming::Owner {
                    reg,
                    datastore,
                    path,
                    state,
                },
                Notice::OwnerLoaded {
                    datastore,
                    paths,
                    time_ms,
                } => Incoming::OwnerLoaded {
                    reg,
                    datastore,
                    paths,
                    time_ms,
                },
                Notice::Ready {
                    datastore,
                    run,
                    missing,
                } => Incoming::Ready {
                    reg,
                    datastore,
                    run,
                    missing,
                },
                Notice::Loaded {
                    datastore,
                    error,
                    warnings,
                } => Incoming::LoadResult {
                    reg,
                    datastore,
                    error: error.map(ErrorEntry::from),
                    warnings: warnings.into_iter().map(ErrorEntry::from).collect(),
                },
            },
            Message::Request {
                id: Some(id),
                from,
                op:
                    Operation::Call {
                        reg,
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
                reg: reg.unwrap_or(0),
                datastore,
                path,
                timeout_ms: timeout_ms.unwrap_or(0),
                payload: yaml_of(&payload),
            }),
            Message::Request {
                id: Some(id),
                from,
                op:
                    Operation::OwnerGet {
                        reg,
                        datastore,
                        paths,
                        timeout_ms,
                        initial,
                    },
            } => {
                let from = from.unwrap_or_default();
                self.calls.push((from.clone(), id));
                let held = self.held.iter().position(|h| initial && h.0 == reg);
                Incoming::Get(IncomingGet {
                    from,
                    id,
                    reg,
                    datastore,
                    paths,
                    timeout_ms,
                    initial,
                    held: held.map(|at| self.held.remove(at).1),
                })
            }
            Message::Request {
                id: Some(id),
                from,
                op: op @ (Operation::Check { .. } | Operation::Apply { .. }),
            } => match self.change(from.unwrap_or_default(), id, op) {
                Some(i) => i,
                None => return,
            },
            Message::Request {
                from,
                op: Operation::Cancel { target },
                ..
            } => {
                let from = from.unwrap_or_default();
                self.calls.retain(|c| !(c.0 == from && c.1 == target));
                self.asked.retain(|a| !(a.from == from && a.id == target));
                Incoming::Cancelled { from, id: target }
            }
            // a reply to no pending request is late or cancelled
            Message::Reply { mut reply, .. } => match self.pending.remove(&reply.id) {
                Some(Pending {
                    note: Note::Restore(part),
                    ..
                }) => return self.restore_reply(part, reply.result.map(|_| ())),
                Some(p) => {
                    match (&reply.result, self.ending.remove(&reply.id)) {
                        // the hub ended the registration
                        (Ok(_), Some(reg)) => {
                            self.local.remove(reg);
                            self.regs.retain(|c| c.reg != reg);
                        }
                        // a local registration that the hub refused
                        (Err(_), None) => self.local.remove(reply.id),
                        (Ok(_), None) => self.record(p.note),
                        _ => {}
                    }
                    let id = reply.id;
                    let warnings = std::mem::take(&mut reply.warnings);
                    let i = Incoming::Reply {
                        id,
                        warnings: warnings.into_iter().map(ErrorEntry::from).collect(),
                        result: answer(p.kind, reply),
                    };
                    if self.copy_only(id) && !self.local.is_synced(id) {
                        self.copying.insert(id, i);
                        return;
                    }
                    i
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
                warnings: Vec::new(),
            });
        }
    }

    /// Remove the reply to `id` from the inbox: its result and its warnings.
    fn take_reply(&mut self, id: u64) -> Option<(ReplyResult, Vec<ErrorEntry>)> {
        let at = self
            .inbox
            .iter()
            .position(|i| matches!(i, Incoming::Reply { id: got, .. } if *got == id))?;
        match self.inbox.remove(at) {
            Some(Incoming::Reply {
                result, warnings, ..
            }) => Some((result, warnings)),
            _ => None,
        }
    }

    /// The warnings of the last request that waited for its reply, for example of
    /// [`Peer::edit`]: what the hub found and did not refuse. A push of an owner that
    /// breaks a constraint of the schema has them (docs/owner-edit-design.md). The reply of
    /// [`Peer::start`] has its warnings in [`Incoming::Reply`].
    pub fn warnings(&self) -> &[ErrorEntry] {
        &self.warnings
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
        // the warnings are those of this request from now on (`Peer::warnings`)
        self.warnings.clear();
        let id = self.start(request)?;
        loop {
            if let Some((result, warnings)) = self.take_reply(id) {
                self.warnings = warnings;
                self.arm();
                return Ok((id, result?));
            }
            if let Err(e) = self.pump(Instant::now() + Duration::from_millis(200)) {
                // the error of this function tells it, so `poll` does not
                self.pending.remove(&id);
                self.take_reply(id);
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
        let record = match &request {
            Request::Register {
                datastore,
                path,
                registration,
            } => {
                if !registration.subscriber && !registration.owner {
                    return Err(Error::InvalidValue(
                        "a registration needs the role subscriber or owner".into(),
                    ));
                }
                Some(RegRecord {
                    // the id of the request is the number of the registration
                    reg: self.next_id,
                    datastore: datastore.clone(),
                    path: path.clone(),
                    r: registration.clone(),
                })
            }
            _ => None,
        };
        if let Some(c) = record {
            let kept = match c.r.keeps() {
                true => {
                    let paths = std::iter::once(&c.path).chain(&c.r.more_paths);
                    match self.local.patterns(paths) {
                        Ok(patterns) => Some(patterns),
                        // the hub refuses the path of an owner with its own error
                        Err(_) if c.r.copies() => None,
                        Err(e) => return Err(e),
                    }
                }
                false => None,
            };
            // Only a peer that connects again writes without a connection. Another peer
            // does not use the subset of the schema, so it does not ask for it
            // (docs/peer-schema-design.md).
            let schema = (c.r.keeps() && self.opts.reconnect).then(|| "true".to_owned());
            let op = c.operation(schema);
            let (reg, datastore, copies) = (c.reg, c.datastore.clone(), c.r.copies());
            let id = self.begin(Some(reg), op, Kind::Done, REPLY_TIMEOUT, Note::Register(c))?;
            self.next_id += 1;
            if let Some(root) = kept {
                self.local.add(&datastore, id, root, copies);
            }
            return Ok(id);
        }
        let ends = match &request {
            Request::Unregister { reg } => Some(*reg),
            _ => None,
        };
        let (op, kind, timeout) = operation(request)?;
        let note = Note::None;
        let id = self.begin(None, op, kind, timeout, note)?;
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
            let held = self.regs.iter().filter(|k| k.r.owner).any(|k| {
                k.datastore == datastore
                    && path::below(&c.path, &k.path)
                    && self.local.held(&datastore, &k.path).is_some()
            });
            // A name without its module is the name with each module. So a path can be
            // below the owner registration and not in the data of a subscription: `/wrong:ifs`
            // for the owner registration `/ifs` and the pattern `/dev:ifs/**`.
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
        self.inbox.push_back(Incoming::Reply {
            id,
            result,
            warnings: Vec::new(),
        });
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
                self.take_reply(id);
                self.arm();
                Ok(())
            }
        }
    }

    /// Register at `path` in `datastore` (docs/register-design.md). The returned number
    /// tags what arrives for the registration, and [`Peer::unregister`] takes it.
    ///
    /// With the role `owner`, the peer writes the data at `path` and below it. If another
    /// peer is the owner of the path, [`Incoming::Owner`] tells it. With the role
    /// `subscriber`, the peer gets what changes at `path`, which can be a pattern. With
    /// `local`, the function returns when the content is in the peer. It also returns if
    /// the connection is lost before that, or after 10 s.
    pub fn register(&mut self, datastore: &str, path: &str, r: Registration) -> Result<u64> {
        let local = r.keeps();
        let request = Request::Register {
            datastore: datastore.into(),
            path: path.into(),
            registration: r,
        };
        let (reg, _) = self.ask(request)?;
        // the local data is complete when the function returns
        let end = Instant::now() + REPLY_TIMEOUT;
        while local && !self.local.is_synced(reg) && self.link == Link::Up {
            let now = Instant::now();
            if now >= end || self.pump(now + Duration::from_millis(200)).is_err() {
                break;
            }
        }
        Ok(reg)
    }

    /// End a registration. What happens to the data of an owner is its `on_lost`.
    pub fn unregister(&mut self, reg: u64) -> Result<()> {
        self.run(Request::Unregister { reg })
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
            timeout: None,
        })
    }

    /// Like [`Peer::commit`]. The owners of the paths have `timeout` to examine and apply
    /// the change, 1 ms to 60 s (docs/transaction-design.md).
    pub fn commit_within(&mut self, candidate: &str, timeout: Duration) -> Result<()> {
        self.run(Request::Commit {
            datastore: candidate.into(),
            timeout: Some(timeout),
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
            timeout: None,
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
            timeout: options.timeout,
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
            metadata: None,
        })
    }

    /// The content at `path` now, read once with the operation `get`. The answer also
    /// names the stale paths that touch it. If an owner wants it, the hub first asks it for
    /// fresh data and waits up to 5 s ([`Registration::refresh`]).
    pub fn get(&mut self, datastore: &str, path: &str) -> Result<Content> {
        self.get_request(datastore, path, None, Nodes::All, false)
    }

    /// [`Peer::get`] of the nodes of one kind: the configuration or the state of the
    /// schema (docs/write-rule-design.md). The datastore must have a schema. `timeout` is
    /// that of [`Peer::get_within`].
    pub fn get_nodes(
        &mut self,
        datastore: &str,
        path: &str,
        nodes: Nodes,
        timeout: Option<Duration>,
    ) -> Result<Content> {
        self.get_request(datastore, path, timeout, nodes, false)
    }

    /// [`Peer::get`] that waits up to `timeout` for fresh data from the owners (1 ms to
    /// 60 s). [`Content::unrefreshed`] names the paths that got none.
    pub fn get_within(
        &mut self,
        datastore: &str,
        path: &str,
        timeout: Duration,
    ) -> Result<Content> {
        self.get_request(datastore, path, Some(timeout), Nodes::All, false)
    }

    /// [`Peer::get_nodes`] that also fills [`Content::metadata`]: when each node changed,
    /// and which peers own it (docs/node-metadata-design.md).
    pub fn get_metadata(
        &mut self,
        datastore: &str,
        path: &str,
        nodes: Nodes,
        timeout: Option<Duration>,
    ) -> Result<Content> {
        self.get_request(datastore, path, timeout, nodes, true)
    }

    fn get_request(
        &mut self,
        datastore: &str,
        path: &str,
        timeout: Option<Duration>,
        content: Nodes,
        metadata: bool,
    ) -> Result<Content> {
        let request = Request::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout,
            content,
            metadata,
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

    /// The event for `op`, which is a `check` or an `apply` of the hub with the request id
    /// `id`.
    fn change(&mut self, from: String, id: u64, op: Operation) -> Option<Incoming> {
        let check = matches!(op, Operation::Check { .. });
        let (reg, datastore, timeout_ms, changes, back) = match op {
            Operation::Check {
                reg,
                datastore,
                timeout_ms,
                changes,
            } => (reg, datastore, timeout_ms, changes, false),
            Operation::Apply {
                reg,
                datastore,
                timeout_ms,
                changes,
                back,
            } => (reg, datastore, timeout_ms, changes, back),
            _ => return None,
        };
        let has_schema = |d: &DatastoreInfo| d.name == datastore && d.schema.is_some();
        let modules = self.datastores.iter().any(has_schema);
        let shown = |d: &op::Difference| Delta {
            op: match d.op {
                op::DifferenceOp::Created => DeltaOp::Created,
                op::DifferenceOp::Modified => DeltaOp::Modified,
                op::DifferenceOp::Deleted => DeltaOp::Deleted,
            },
            path: d.path.clone(),
            old: content_yaml(&d.old, modules),
            new: content_yaml(&d.new, modules),
        };
        let registered = self.regs.iter().find(|r| r.reg == reg);
        let request = IncomingCall {
            from,
            id,
            reg,
            datastore,
            path: registered.map(|r| r.path.clone()).unwrap_or_default(),
            timeout_ms,
            payload: None,
        };
        self.calls.push((request.from.clone(), id));
        let change = ChangeRequest {
            request,
            changes: changes.iter().map(shown).collect(),
            back,
        };
        // the trees of the change come from this list (`Peer::trees`)
        self.asked.push(Asked {
            from: change.request.from.clone(),
            id,
            reg,
            datastore: change.request.datastore.clone(),
            changes,
            back,
        });
        Some(match check {
            true => Incoming::Check(change),
            false => Incoming::Apply(change),
        })
    }

    fn answer_call(
        &mut self,
        from: &str,
        id: u64,
        result: std::result::Result<Option<Value>, (Code, String)>,
    ) -> Result<()> {
        if self.offline() {
            return Err(Error::NotConnected("the connection is lost".into()));
        }
        self.calls.retain(|c| !(c.0 == from && c.1 == id));
        self.asked.retain(|a| !(a.from == from && a.id == id));
        self.send(&Message::Reply {
            to: Some(from.to_owned()),
            reply: Reply {
                version: None,
                id,
                result,
                stale: Vec::new(),
                detail: None,
                unrefreshed: Vec::new(),
                warnings: Vec::new(),
                metadata: None,
            },
        })
    }

    /// The data of the paths of the registration before and after `change`, each as one
    /// tree from the root with all the nodes of the paths, also those that stay
    /// (docs/transaction-design.md). The peer makes them from the data that the
    /// registration keeps. It is an error if the registration keeps no data
    /// ([`Registration::local`]), or if the request has its answer.
    pub fn trees(&mut self, change: &ChangeRequest) -> Result<ChangeTrees> {
        self.request_trees(&change.request.from, change.request.id)
    }

    /// [`Peer::trees`] for the `check` or the `apply` with the request id `id` of `from`.
    pub fn request_trees(&mut self, from: &str, id: u64) -> Result<ChangeTrees> {
        let Some(asked) = self.asked.iter().find(|a| a.from == from && a.id == id) else {
            return Err(Error::InvalidValue(format!(
                "the request {id} of `{from}` has its answer, or it is no `check` and no `apply`"
            )));
        };
        let has_schema = |d: &DatastoreInfo| d.name == asked.datastore && d.schema.is_some();
        let modules = self.datastores.iter().any(has_schema);
        let (old, new) = self.local.trees(
            &asked.datastore,
            asked.reg,
            &asked.changes,
            asked.back,
            modules,
        )?;
        Ok(ChangeTrees { old, new })
    }

    /// Answer a call.
    pub fn respond(&mut self, call: &IncomingCall, yaml: Option<&str>) -> Result<()> {
        let payload = yaml.map(edit_value_of).transpose()?;
        self.answer_call(&call.from, call.id, Ok(payload))
    }

    /// Answer the `get` of the hub with the data of now at its paths: one tree from the
    /// root as YAML. `None` is no data. The tree can have the tags of its lists. What the
    /// tree does not have at the paths goes away in the datastore. An error keeps the data
    /// of the datastore ([`Peer::respond_get_error`]).
    pub fn respond_get(&mut self, get: &IncomingGet, data: Option<&str>) -> Result<()> {
        let payload = data.map(edit_value_of).transpose()?;
        self.answer_call(&get.from, get.id, Ok(payload))
    }

    /// Answer the `get` of the hub with an error (`denied`, `invalid`, ...).
    pub fn respond_get_error(
        &mut self,
        get: &IncomingGet,
        code: &str,
        message: &str,
    ) -> Result<()> {
        self.answer_call(
            &get.from,
            get.id,
            Err((error_code(code)?, message.to_owned())),
        )
    }

    /// Answer a call with an error (`denied`, `invalid`, ...).
    pub fn respond_error(&mut self, call: &IncomingCall, code: &str, message: &str) -> Result<()> {
        self.answer_call(
            &call.from,
            call.id,
            Err((error_code(code)?, message.to_owned())),
        )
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
        Request::Register { .. } => unreachable!("`start` makes it"),
        Request::Unregister { reg } => done(Operation::Unregister { reg }),
        Request::Lock { datastore } => done(Operation::Lock { datastore }),
        Request::Unlock { datastore } => done(Operation::Unlock { datastore }),
        Request::Commit { datastore, timeout } => {
            let op = Operation::Commit {
                datastore,
                timeout_ms: timeout.map(millis),
            };
            Ok((op, Kind::Done, change_wait(timeout)))
        }
        Request::Discard { datastore } => done(Operation::Discard { datastore }),
        Request::Validate { datastore } => done(Operation::Validate { datastore }),
        Request::Edit {
            datastore,
            edits,
            ignore,
            if_version,
            before,
            timeout,
        } => {
            let op = Operation::Edit {
                timeout_ms: timeout.map(millis),
                datastore,
                edits: changes(&edits)?,
                ack: Ack::Back2Back,
                ignore,
                if_version,
                before,
            };
            Ok((op, Kind::Done, change_wait(timeout)))
        }
        Request::Event {
            datastore,
            path,
            yaml,
        } => done(Operation::Event {
            datastore,
            path,
            payload: Some(value_of(&yaml)?),
        }),
        Request::Get {
            datastore,
            path,
            timeout,
            content,
            metadata,
        } => Ok((
            Operation::Get {
                datastore,
                path,
                timeout_ms: timeout.map(millis),
                content,
                metadata,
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
                reg: None,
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

/// How long the peer waits for the reply to a change with the limit `timeout` for the
/// owners. The hub uses the limit once for `check` and `apply`, and once more to take a change back.
fn change_wait(timeout: Option<Duration>) -> Duration {
    timeout.map_or(REPLY_TIMEOUT, |t| {
        t.saturating_mul(2).saturating_add(CALL_MARGIN)
    })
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
            metadata: r.metadata.map(|m| *m),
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
            transport: s(p, "transport"),
            info: match p.get("info") {
                Some(Value::Map(i)) => i
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                    .collect(),
                _ => Vec::new(),
            },
            registrations: match p.get("registrations") {
                Some(Value::List(l)) => l.iter().map(registration_summary).collect(),
                _ => Vec::new(),
            },
        })
        .collect())
}

/// The error code that a program gives as a text.
fn error_code(code: &str) -> Result<Code> {
    Code::parse(code).ok_or_else(|| Error::InvalidValue(format!("unknown error code `{code}`")))
}

fn registration_summary(v: &Value) -> RegistrationSummary {
    let texts = |k: &str| -> Vec<String> {
        let list = v.get(k).and_then(Value::as_list).unwrap_or(&[]);
        let text = |t: &Value| t.as_str().map(str::to_owned);
        list.iter().filter_map(text).collect()
    };
    let number = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
    let roles = texts("roles");
    let handle = |h: &String| match h.as_str() {
        "call" => Some(Handle::Call),
        "check" => Some(Handle::Check),
        _ => None,
    };
    RegistrationSummary {
        reg: number("reg").parse().unwrap_or(0),
        datastore: number("datastore").to_owned(),
        paths: texts("paths"),
        subscriber: roles.iter().any(|r| r == "subscriber"),
        owner: roles.iter().any(|r| r == "owner"),
        handles: texts("handles").iter().filter_map(handle).collect(),
        priority: number("priority").parse().unwrap_or(0),
        refresh: number("refresh_ms").parse().ok().map(Duration::from_millis),
    }
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
