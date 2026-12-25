//! The hub (docs/ipc-design.md, "The hub and its datastores").
//!
//! [`Hub`] is the logic only: it is told what happened (a connection opened,
//! a message arrived, time passed) and returns what to do ([`Out`]). It does
//! no I/O, so every rule is tested without sockets; [`server`] connects it to
//! the transport.

mod away;
mod candidate;
mod canon;
mod config;
mod delivery;
mod hold;
mod io;
mod library;
pub(crate) mod load;
mod lock;
mod metadata;
mod nodes;
mod operation;
pub(crate) mod owner_regs;
mod ownership;
pub(crate) mod path;
mod persist;
#[cfg(test)]
mod persist_tests;
mod read;
mod ready;
pub(crate) mod tags;
mod txn;
pub(crate) use read::digest_of;
mod refresh;
mod register;
pub(crate) mod requests;
mod saved;
#[cfg(test)]
mod schema_tests;
pub(crate) mod schemas;
pub mod server;
pub(crate) mod split;
pub(crate) mod store;
pub(crate) mod subs;
mod times;
mod undo;
pub(crate) mod write;

use crate::ipc::message::{complete, Cause, Fault};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::SystemTime;
use std::time::{Duration, Instant};

use super::directory::Directory;
use super::handshake::{accept, Accepted};
use super::message::{Code, Message, Notice, Reply};
use super::op::{Nodes, OnLost, Operation};
use super::session::{Datastore, ErrorCode, Failure, HubConfig, Session, HANDSHAKE_MAX_FRAME};
use super::transport::Remote;
use super::wire::{Limits, Value};
use hold::Hold;
use owner_regs::OwnerRegs;
use persist::{Job, Later, Written};
use requests::{Pending, Refused, Requests, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS};
use schemas::Schemas;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::Sender;
use store::{Backend, EditError};
use subs::{Sub, Subs};

/// How long a connection may stay silent before its `hello`.
pub(crate) const HELLO_WAIT: Duration = Duration::from_secs(5);

/// What the caller must do after telling the hub something.
pub(crate) enum Out {
    /// Queue these bytes on the connection.
    Send(u64, Arc<[u8]>),
    /// Make the messages and queue them on the connection, in their order. A hub with
    /// threads for the sockets gives this, so that such a thread writes the YAML
    /// (docs/hub-threads-design.md).
    Make(u64, Make),
    /// The handshake of the connection is done. From now on, its largest message has this
    /// size. Only a hub with threads for the sockets gives this.
    Active(u64, usize),
    /// Close the connection after sending what is queued. The hub has
    /// already forgotten it.
    Close(u64),
}

/// Makes the bytes of some messages.
pub(crate) type Make = Box<dyn FnOnce() -> Vec<Arc<[u8]>> + Send>;

impl Out {
    /// The connection.
    pub(crate) fn conn(&self) -> u64 {
        match self {
            Out::Send(c, _) | Out::Make(c, _) | Out::Active(c, _) | Out::Close(c) => *c,
        }
    }
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Out::Send(c, b) => write!(f, "Send({c}, {} bytes)", b.len()),
            Out::Make(c, _) => write!(f, "Make({c})"),
            Out::Active(c, max) => write!(f, "Active({c}, {max})"),
            Out::Close(c) => write!(f, "Close({c})"),
        }
    }
}

/// A message that arrived, as the caller gives it to the hub.
pub(crate) enum Arrived {
    /// The bytes of the message.
    Bytes(Vec<u8>),
    /// A message after the handshake that [`read_message`] read.
    Read(Box<Result<Message, (ErrorCode, String)>>),
}

/// The send queue of a connection holds this number of messages of the `max_frame` of the
/// hub. A connection whose queue is full is closed.
pub(crate) const SEND_QUEUE_FRAMES: usize = 8;

/// Read a message after the handshake. `max_frame` is the limit of its connection.
pub(crate) fn read_message(bytes: &[u8], max_frame: usize) -> Result<Message, (ErrorCode, String)> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err((ErrorCode::BadRequest, "the message is not UTF-8".into()));
    };
    // only an edit can have the tag of a list
    let limits = Limits::frame(max_frame).with_tags();
    match Message::from_text(text, &limits) {
        Ok(m) if m.has_tag_outside_edit() => Err((
            ErrorCode::BadRequest,
            crate::ipc::wire::Rejected::Tag.to_string(),
        )),
        Ok(m) => Ok(m),
        Err(e) => Err((e.code, e.message)),
    }
}

enum State {
    /// Waiting for `hello`.
    Handshaking { since: Instant },
    Active {
        peer: String,
        lease: Duration,
        last_seen: Instant,
        last_sent: Instant,
        max_frame: usize,
    },
}

struct Conn {
    remote: Remote,
    state: State,
}

pub(crate) struct Hub {
    cfg: HubConfig,
    dir: Directory,
    conns: HashMap<u64, Conn>,
    by_peer: HashMap<String, u64>,
    owner_regs: OwnerRegs,
    subs: Subs,
    stores: HashMap<String, Box<dyn Backend>>,
    /// The peer that holds the lock of a datastore.
    locks: HashMap<String, Option<String>>,
    reqs: Requests,
    /// The candidates that have changes which are not committed.
    dirty: HashSet<String>,
    /// Makes the versions of this run different from those of each other run.
    run: String,
    /// The YANG library of the schemas (docs/yang-library-design.md).
    library: library::Library,
    /// The peers of each group, in the order in which they came. The first one is the
    /// active peer (docs/write-rule-design.md).
    groups: HashMap<String, Vec<String>>,
    /// The messages that wait for the disk, with a thread that saves.
    hold: Option<Hold>,
    /// The connection and the id of the request of this step.
    asked: Option<(u64, u64)>,
    /// Give [`Out::Make`] for the messages of the common operations, and not their bytes.
    lazy: bool,
    /// The refreshes in flight and the `get`s that wait for them (docs/pull-read-design.md).
    refreshes: refresh::Refreshes,
    /// The loads that an owner did not answer yet (docs/owner-load-design.md).
    loads: load::Loads,
    /// The paths of the owners that are lost (docs/owner-load-design.md).
    away: Vec<away::Away>,
    /// Datastore → its saved copy (docs/owner-load-design.md).
    copies: HashMap<String, String>,
    /// Datastore → when its saved configuration goes in.
    restore_due: HashMap<String, Instant>,
    /// No step of time came after the start.
    restore_first: bool,
    /// The changes that the owners examine and apply now (docs/transaction-design.md).
    txns: txn::Txns,
    /// The start of the datastores (docs/hub-config-design.md).
    start: ready::Start,
    /// Why the content changes in this step. A load and the loss of an owner set it for
    /// their time.
    cause: Cause,
}

/// The `content` and `config_from` of datastore `d` (docs/datastore-pair-design.md).
fn check_pair(d: &Datastore, all: &[Datastore]) -> Result<(), String> {
    let fail = |m: String| Err(format!("datastore `{}`: {m}", d.name));
    match d.content.as_str() {
        "all" => {}
        "config" if d.schema.is_some() => {}
        "config" => return fail("`content=config` needs a schema".into()),
        o => return fail(format!("`content` is `all` or `config`, not `{o}`")),
    }
    match d.message_defaults.as_str() {
        "keep" => {}
        "add" if d.schema.is_some() => {}
        "add" => return fail("`message_defaults=add` needs a schema".into()),
        o => return fail(format!("`message_defaults` is `keep` or `add`, not `{o}`")),
    }
    let Some(from) = &d.config_from else {
        return Ok(());
    };
    match all.iter().find(|c| c.name == *from) {
        _ if *from == d.name => fail("`config_from` names the datastore itself".into()),
        None => fail(format!("`config_from`: no datastore `{from}`")),
        Some(c) if c.content != "config" => fail(format!("`{from}` needs `content=config`")),
        Some(c) if c.schema != d.schema => fail(format!("`{from}` does not have the same schema")),
        Some(_) => Ok(()),
    }
}

/// The `commit_to` of datastore `d` (docs/candidate-design.md).
fn check_candidate(d: &Datastore, all: &[Datastore], schemas: &Schemas) -> Result<(), String> {
    let Some(to) = &d.commit_to else {
        return Ok(());
    };
    let fail = |m: String| Err(format!("datastore `{}`: {m}", d.name));
    let conventional = |c: &Datastore| c.content == "config";
    let Some(target) = all.iter().find(|c| c.name == *to) else {
        return fail(format!("`commit_to`: no datastore `{to}`"));
    };
    if target.name == d.name {
        fail("`commit_to` names the datastore itself".into())
    } else if target.commit_to.is_some() {
        fail(format!("`{to}` is a candidate itself"))
    } else if !conventional(d) || !conventional(target) {
        fail(format!(
            "`commit_to` needs `content=config` here and in `{to}`"
        ))
    } else if target.schema != d.schema {
        fail(format!("`{to}` does not have the same schema"))
    } else if all
        .iter()
        .filter(|c| c.commit_to.as_ref() == Some(to))
        .count()
        > 1
    {
        fail(format!("`{to}` has more than one candidate"))
    } else if schemas.save.get(&d.name).is_some_and(|s| s.dir.is_some()) {
        fail("a candidate has no `persist`".into())
    } else {
        Ok(())
    }
}

fn reply_to(id: u64, result: Result<Option<Value>, Fault>) -> Message {
    let mut detail = None;
    let result = result.map_err(|f| {
        detail = Some(complete(f.code, f.detail));
        (f.code, f.message)
    });
    Message::Reply {
        to: None,
        reply: Reply {
            id,
            result,
            stale: Vec::new(),
            version: None,
            detail,
            unrefreshed: Vec::new(),
            metadata: None,
        },
    }
}

/// What tells an owner that the caller of the call `target` gave up.
fn cancel_of(target: u64, from: &str) -> Message {
    Message::Request {
        id: None,
        from: Some(from.to_owned()),
        op: Operation::Cancel { target },
    }
}

impl Hub {
    /// A hub with the datastores of `cfg`, none of them with a schema.
    #[cfg(test)]
    pub(crate) fn new(cfg: HubConfig) -> Result<Hub, String> {
        Hub::with_schemas(cfg, &Schemas::default())
    }

    /// A hub with the datastores of `cfg`, which can name the schemas of `schemas`.
    pub(crate) fn with_schemas(cfg: HubConfig, schemas: &Schemas) -> Result<Hub, String> {
        let mut stores = HashMap::new();
        let mut copies = HashMap::new();
        let mut saved: Vec<(String, Box<dyn Backend>)> = Vec::new();
        for i in &cfg.datastores {
            if let Some(copy) = schemas.saved_copy(i)? {
                let name = saved::copy_name(&i.name);
                copies.insert(i.name.clone(), name.clone());
                saved.push((name, Box::new(copy)));
            }
            check_pair(i, &cfg.datastores)?;
            check_candidate(i, &cfg.datastores, schemas)?;
            let backend: Box<dyn Backend> = Box::new(schemas.store(i)?);
            if let Some(schema) = backend.schema() {
                read::subset_fits(&i.name, schema)?;
            }
            if stores.insert(i.name.clone(), backend).is_some() {
                return Err(format!("datastore `{}` is defined twice", i.name));
            }
        }
        for (name, copy) in saved {
            if stores.insert(name.clone(), copy).is_some() {
                return Err(format!("datastore `{name}` is the name of a saved copy"));
            }
        }
        let library = library::Library::build(&schemas.sets, &cfg.datastores);
        let mut hub = Hub {
            library,
            cfg,
            dir: Directory::new(),
            conns: HashMap::new(),
            by_peer: HashMap::new(),
            owner_regs: OwnerRegs::default(),
            subs: Subs::default(),
            stores,
            locks: HashMap::new(),
            reqs: Requests::default(),
            dirty: HashSet::new(),
            run: format!("{:x}", RandomState::new().hash_one(SystemTime::now())),
            groups: HashMap::new(),
            hold: None,
            asked: None,
            lazy: false,
            refreshes: refresh::Refreshes::default(),
            loads: load::Loads::default(),
            away: Vec::new(),
            copies,
            restore_due: HashMap::new(),
            restore_first: true,
            txns: txn::Txns::default(),
            start: ready::Start::default(),
            cause: Cause::Request,
        };
        hub.fill_candidates()?;
        hub.read_owners()?;
        hub.expect_owners()?;
        Ok(hub)
    }

    pub(crate) fn peers(&self) -> &Directory {
        &self.dir
    }

    pub(crate) fn owner_count(&self) -> usize {
        self.owner_regs.len()
    }

    #[cfg(test)]
    pub(crate) fn pending_requests(&self) -> usize {
        self.reqs.len()
    }

    /// A connection was accepted.
    pub(crate) fn connected(&mut self, conn: u64, remote: Remote, now: Instant) {
        self.conns.insert(
            conn,
            Conn {
                remote,
                state: State::Handshaking { since: now },
            },
        );
    }

    /// The most the hub reads on `conn` in one message: small before the
    /// handshake, the negotiated `max_frame` after it.
    pub(crate) fn frame_limit(&self, conn: u64) -> usize {
        match self.conns.get(&conn).map(|c| &c.state) {
            Some(State::Active { max_frame, .. }) => *max_frame,
            _ => HANDSHAKE_MAX_FRAME,
        }
    }

    /// From now on, the caller has threads that write the YAML: see [`Out::Make`].
    pub(crate) fn make_later(&mut self) {
        self.lazy = true;
    }

    fn send(&mut self, out: &mut Vec<Out>, conn: u64, msg: &Message, now: Instant) {
        if self.lazy {
            let msg = msg.clone();
            return self.send_made(out, conn, move || vec![msg.to_bytes()], now);
        }
        self.send_bytes(out, conn, msg.to_bytes(), now);
    }

    /// Send the messages that `make` gives. A hub with threads for the sockets does not
    /// call `make` itself.
    fn send_made(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        make: impl FnOnce() -> Vec<Arc<[u8]>> + Send + 'static,
        now: Instant,
    ) {
        if !self.lazy {
            for bytes in make() {
                self.send_bytes(out, conn, bytes, now);
            }
            return;
        }
        self.touch(conn, now);
        out.push(Out::Make(conn, Box::new(make)));
    }

    /// The hub sends something on `conn` now.
    fn touch(&mut self, conn: u64, now: Instant) {
        if let Some(Conn {
            state: State::Active { last_sent, .. },
            ..
        }) = self.conns.get_mut(&conn)
        {
            *last_sent = now;
        }
    }

    fn send_bytes(&mut self, out: &mut Vec<Out>, conn: u64, bytes: Arc<[u8]>, now: Instant) {
        self.touch(conn, now);
        out.push(Out::Send(conn, bytes));
    }

    fn peer_for(&self, conn: u64) -> Option<String> {
        match &self.conns.get(&conn)?.state {
            State::Active { peer, .. } => Some(peer.clone()),
            _ => None,
        }
    }

    /// From now on, the thread that reads `jobs` writes the files of the saved datastores
    /// (docs/hub-threads-design.md). The hub holds its messages until [`Hub::saved`] tells
    /// that the records before them are on the disk.
    ///
    /// Without `wait`, the hub holds nothing: a peer can get a message before its data is
    /// on the disk, and the hub does not take an edit back if its write fails.
    pub(crate) fn save_later(&mut self, jobs: Sender<Job>, wait: bool) {
        let tickets = Arc::new(AtomicU64::new(0));
        for (name, store) in &mut self.stores {
            store.save_later(Later {
                jobs: jobs.clone(),
                tickets: tickets.clone(),
                name: name.as_str().into(),
                wait,
            });
        }
        self.hold = wait.then(|| Hold::new(tickets));
    }

    /// The output of one step: the part that can go now.
    fn pass(&mut self, out: Vec<Out>) -> Vec<Out> {
        let from = self.asked.take();
        match &mut self.hold {
            Some(hold) => hold.pass(out, from),
            None => out,
        }
    }

    /// The thread that saves did these writes. The result has the messages that waited for
    /// them. If a write failed, the edits of its datastore that are not on the disk are
    /// taken back, and each gets the error `storage_failed`.
    pub(crate) fn saved(&mut self, written: &[Written], now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        for w in written {
            let Some(store) = self.stores.get_mut(&*w.name) else {
                continue;
            };
            let Some(error) = &w.error else {
                store.saved_upto(w.ticket);
                if let Some(hold) = &mut self.hold {
                    out.extend(hold.release(w.ticket));
                }
                continue;
            };
            let tickets = store.save_failed();
            if !tickets.is_empty() {
                log::error!("ydb hub: cannot save the datastore `{}`: {error}", w.name);
            }
            let failed = match &mut self.hold {
                Some(hold) => hold.fail(&tickets),
                None => continue,
            };
            for (conn, id) in failed.requests {
                let fault = Fault::from((
                    Code::StorageFailed,
                    format!("cannot save the change: {error}"),
                ));
                self.send(&mut out, conn, &reply_to(id, Err(fault)), now);
            }
            // a connection that lost a message cannot go on
            for conn in failed.lost {
                let told = self.closed_now(conn, now);
                out.extend(self.pass(told));
                out.push(Out::Close(conn));
            }
            if let Some(hold) = &mut self.hold {
                out.extend(hold.release(w.ticket));
            }
        }
        out
    }

    /// One message arrived on `conn`.
    pub(crate) fn message(&mut self, conn: u64, bytes: &[u8], now: Instant) -> Vec<Out> {
        self.asked = None;
        let out = self.message_now(conn, bytes, None, now);
        self.pass(out)
    }

    /// One message arrived on `conn`. Another thread can read a message after the
    /// handshake with [`read_message`] and give the result.
    pub(crate) fn arrived(&mut self, conn: u64, message: Arrived, now: Instant) -> Vec<Out> {
        self.asked = None;
        let out = match message {
            Arrived::Bytes(bytes) => self.message_now(conn, &bytes, None, now),
            Arrived::Read(read) => self.message_now(conn, &[], Some(*read), now),
        };
        self.pass(out)
    }

    /// `read` is the message of `bytes` after the handshake, if the caller read it.
    fn message_now(
        &mut self,
        conn: u64,
        bytes: &[u8],
        read: Option<Result<Message, (ErrorCode, String)>>,
        now: Instant,
    ) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(c) = self.conns.get_mut(&conn) else {
            return out;
        };
        match &mut c.state {
            State::Handshaking { .. } => {
                let remote = c.remote.clone();
                match accept(bytes, &self.cfg, &mut self.dir, remote) {
                    Accepted::Welcome { reply, welcome } => {
                        let c = self.conns.get_mut(&conn).expect("still there");
                        c.state = State::Active {
                            peer: welcome.peer_id.clone(),
                            lease: Duration::from_millis(welcome.lease_ms),
                            last_seen: now,
                            last_sent: now,
                            max_frame: welcome.max_frame,
                        };
                        self.by_peer.insert(welcome.peer_id, conn);
                        if self.lazy {
                            out.push(Out::Active(conn, welcome.max_frame));
                        }
                        out.push(Out::Send(conn, reply.into_bytes().into()));
                    }
                    Accepted::Refused { reply, .. } => {
                        self.conns.remove(&conn);
                        out.push(Out::Send(conn, reply.into_bytes().into()));
                        out.push(Out::Close(conn));
                    }
                }
            }
            State::Active {
                last_seen, peer, ..
            } => {
                *last_seen = now;
                let peer = peer.clone();
                let read = read.unwrap_or_else(|| read_message(bytes, self.frame_limit(conn)));
                self.active_message(&mut out, conn, &peer, read, now);
            }
        }
        out
    }

    fn protocol_error(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        code: ErrorCode,
        msg: &str,
        now: Instant,
    ) {
        let m = Message::Session(Session::Error(Failure::new(code, msg)));
        self.send(out, conn, &m, now);
    }

    fn active_message(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        read: Result<Message, (ErrorCode, String)>,
        now: Instant,
    ) {
        let msg = match read {
            Ok(m) => m,
            Err((code, message)) => {
                self.protocol_error(out, conn, code, &message, now);
                return;
            }
        };
        match msg {
            Message::Session(Session::Ping { .. }) => {}
            Message::Session(_) => self.protocol_error(
                out,
                conn,
                ErrorCode::BadRequest,
                "a session message after the handshake",
                now,
            ),
            // `from` is written by the hub only, so the one of a peer is ignored
            Message::Request { id, op, .. } => {
                self.asked = id.map(|id| (conn, id));
                self.operation(out, conn, peer, id, op, now)
            }
            Message::Reply {
                to: Some(to),
                reply,
            } => self.answer(out, conn, to, reply, now),
            Message::Reply { to: None, .. } | Message::Notify { .. } => self.protocol_error(
                out,
                conn,
                ErrorCode::BadRequest,
                "a message that only the hub sends",
                now,
            ),
        }
    }

    /// Do what a request asks.
    fn operation(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        id: Option<u64>,
        op: Operation,
        now: Instant,
    ) {
        // the codec refuses these four without an `id`
        let asked = id.unwrap_or_default();
        match op {
            Operation::Edit {
                datastore,
                edits,
                ignore,
                if_version,
                before,
                timeout_ms,
                ..
            } => {
                let want = if_version.as_deref();
                let asks = txn::Client {
                    conn,
                    id,
                    timeout_ms,
                };
                let r = self.txn_time(timeout_ms).and_then(|_| {
                    self.edit(
                        out, peer, &datastore, edits, ignore, want, before, asks, now,
                    )
                });
                // with `Ok(true)`, the reply comes when the owners answered
                if !matches!(r, Ok(true)) {
                    self.reply(out, conn, id, r.map(|_| None), now);
                }
            }
            Operation::Event {
                datastore,
                path,
                payload,
            } => {
                let r = self.event(out, peer, &datastore, &path, payload, now);
                self.reply(out, conn, id, r.map(|_| None), now);
            }
            Operation::Call {
                reg: _,
                datastore,
                path,
                timeout_ms,
                payload,
            } => self.call(
                out, conn, peer, asked, &datastore, &path, timeout_ms, payload, now,
            ),
            Operation::Get {
                datastore,
                path,
                timeout_ms,
                content,
                metadata,
            } => {
                let wanted = read::Wanted {
                    nodes: content,
                    metadata,
                };
                let read = (timeout_ms, wanted);
                self.get(out, conn, asked, &datastore, &path, read, now)
            }
            op @ (Operation::OwnerGet { .. }
            | Operation::Check { .. }
            | Operation::Apply { .. }) => {
                let m = match op {
                    Operation::OwnerGet { .. } => {
                        "only the hub sends `get` with `reg`, `paths` or `initial`".to_owned()
                    }
                    op => format!("only the hub sends `{}`", op.name()),
                };
                let e = (Code::BadRequest, m);
                self.reply(out, conn, id, Err(e), now);
            }
            Operation::Cancel { target } => self.cancel(out, peer, target, now),
            Operation::ListPeers { name } => self.list_peers(out, conn, asked, name, now),
            Operation::GetLibrary => {
                let payload = self.library.payload().clone();
                let r: Result<_, (Code, String)> = Ok(Some(payload));
                self.reply(out, conn, id, r, now);
            }
            Operation::GetModule { name, revision } => {
                let r = self.library.module(&name, revision.as_deref());
                self.reply(out, conn, id, r.map(Some), now);
            }
            Operation::Lock { datastore } => {
                let r = self.lock(peer, &datastore);
                self.reply(out, conn, id, r.map(|_| None), now);
            }
            Operation::Unlock { datastore } => {
                let r = self.unlock(peer, &datastore);
                if r.is_ok() {
                    // the changes go with the lock (RFC 6241 §8.3.5.2)
                    self.drop_changes(out, &datastore, now);
                }
                self.reply(out, conn, id, r.map(|_| None), now);
            }
            Operation::Commit {
                datastore,
                timeout_ms,
            } => {
                let asks = txn::Client {
                    conn,
                    id,
                    timeout_ms,
                };
                let r = self
                    .txn_time(timeout_ms)
                    .and_then(|_| self.commit(out, peer, &datastore, asks, now));
                if !matches!(r, Ok(true)) {
                    self.reply(out, conn, id, r.map(|_| None), now);
                }
            }
            Operation::Discard { datastore } => {
                let r = self.discard(out, peer, &datastore, now);
                self.reply(out, conn, id, r.map(|_| None), now);
            }
            Operation::Validate { datastore } => {
                let r = self.validate(&datastore);
                self.reply(out, conn, id, r.map(|_| None), now);
            }
            op @ Operation::Register { .. } => self.register(out, conn, peer, asked, op, now),
            Operation::Unregister { reg } => {
                let r = self.unregister(out, conn, peer, reg, now);
                self.reply(
                    out,
                    conn,
                    id,
                    r.as_ref().map(|_| None).map_err(Clone::clone),
                    now,
                );
                if let Ok(told) = r {
                    self.tell_owners(out, told, now);
                }
            }
            Operation::Unknown { name } => {
                let e = (Code::UnknownOp, format!("unknown operation `{name}`"));
                self.reply(out, conn, id, Err(e), now);
            }
        }
    }

    /// Answer a request that had an `id`; one without an `id` gets nothing.
    fn reply(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: Option<u64>,
        r: Result<Option<Value>, impl Into<Fault>>,
        now: Instant,
    ) {
        match (id, r.map_err(Into::into)) {
            (Some(id), r) => self.send(out, conn, &reply_to(id, r), now),
            (None, Err(Fault { code, message, .. })) => {
                log::debug!(
                    "ydb hub: refusing a request without id: {} {message}",
                    code.as_str()
                );
            }
            (None, Ok(_)) => {}
        }
    }

    fn known(&self, datastore: &str) -> Result<(), (Code, String)> {
        if self.stores.contains_key(datastore) {
            Ok(())
        } else {
            Err((Code::BadValue, format!("no datastore `{datastore}`")))
        }
    }

    /// A connection closed (or the transport failed).
    pub(crate) fn closed(&mut self, conn: u64, now: Instant) -> Vec<Out> {
        self.asked = None;
        let out = self.closed_now(conn, now);
        self.pass(out)
    }

    fn closed_now(&mut self, conn: u64, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(c) = self.conns.remove(&conn) else {
            return out;
        };
        let State::Active { peer, .. } = c.state else {
            return out;
        };
        self.by_peer.remove(&peer);
        let name = self.dir.remove(&peer).map(|r| r.name);
        self.subs.remove_conn(conn);
        for datastore in self.unlock_all(&peer) {
            self.drop_changes(&mut out, &datastore, now);
        }
        // Requests it asked: the owner is told to stop.
        for p in self.reqs.remove_from(&peer) {
            let m = cancel_of(p.id, &peer);
            self.send(&mut out, p.owner_conn, &m, now);
        }
        // Requests it owned: the requesters get `owner_lost`.
        for p in self.reqs.remove_owned_by(&peer) {
            let m = reply_to(
                p.id,
                Err((Code::OwnerLost, "the owner was lost".into()).into()),
            );
            self.send(&mut out, p.requester_conn, &m, now);
        }
        self.refresh_peer_closed(&mut out, conn, &peer, now);
        self.load_peer_closed(conn);
        self.txn_peer_closed(&mut out, conn, now);
        let owner_regs = self.owner_regs.remove_peer(&peer);
        let groups: Vec<String> = owner_regs.iter().filter_map(|c| c.group.clone()).collect();
        let started = self.leaves(&peer, groups.into_iter());
        self.went_away(name.as_deref().unwrap_or_default(), &owner_regs);
        self.released(&mut out, owner_regs, now);
        self.tell_owners(&mut out, started, now);
        out
    }

    /// Time passed: expire requests, silent peers and slow handshakes, and
    /// ping peers that have heard nothing for `heartbeat_ms`.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Out> {
        self.asked = None;
        let out = self.tick_now(now);
        self.pass(out)
    }

    fn tick_now(&mut self, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        for p in self.reqs.expired(now) {
            let m = reply_to(
                p.id,
                Err((Code::Timeout, "no answer in time".into()).into()),
            );
            self.send(&mut out, p.requester_conn, &m, now);
            let c = cancel_of(p.id, &p.from);
            self.send(&mut out, p.owner_conn, &c, now);
        }
        self.refresh_tick(&mut out, now);
        self.load_tick(&mut out, now);
        self.restore_tick(&mut out, now);
        self.ready_tick(&mut out, now);
        self.txn_tick(&mut out, now);
        let heartbeat = Duration::from_millis(self.cfg.heartbeat_ms);
        let mut slow = Vec::new();
        let mut silent = Vec::new();
        let mut idle = Vec::new();
        for (&id, c) in &self.conns {
            match &c.state {
                State::Handshaking { since } if now.duration_since(*since) >= HELLO_WAIT => {
                    slow.push(id)
                }
                State::Active {
                    lease,
                    last_seen,
                    last_sent,
                    ..
                } => {
                    if now.duration_since(*last_seen) > *lease {
                        silent.push(id);
                    } else if now.duration_since(*last_sent) >= heartbeat {
                        idle.push(id);
                    }
                }
                _ => {}
            }
        }
        for id in slow {
            self.conns.remove(&id);
            let e = Message::Session(Session::Error(Failure::new(
                ErrorCode::BadHello,
                "no hello within 5 seconds",
            )));
            out.push(Out::Send(id, e.to_bytes()));
            out.push(Out::Close(id));
        }
        for id in silent {
            log::info!(
                "ydb hub: peer {:?} was silent for its whole lease",
                self.peer_for(id)
            );
            let more = self.closed(id, now);
            out.extend(more);
            out.push(Out::Close(id));
        }
        let ping = Message::Session(Session::Ping { mid: None });
        for id in idle {
            self.send(&mut out, id, &ping, now);
        }
        out
    }

    /// How long the caller may sleep before the next [`Hub::tick`] matters.
    pub(crate) fn next_tick(&self, now: Instant) -> Duration {
        let mut wait = Duration::from_millis(500);
        for p in self
            .reqs_deadlines()
            .into_iter()
            .chain(self.refreshes.deadlines())
            .chain(self.loads.deadlines())
            .chain(self.restore_deadlines())
            .chain(self.start.deadline())
            .chain(self.txns.deadlines())
        {
            wait = wait.min(p.saturating_duration_since(now));
        }
        wait.max(Duration::from_millis(1))
    }

    fn reqs_deadlines(&self) -> Vec<Instant> {
        self.reqs.deadlines()
    }

    #[cfg(test)]
    pub(crate) fn peer_id_for(&self, conn: u64) -> Option<String> {
        self.peer_for(conn)
    }
}

#[cfg(test)]
mod tests;
