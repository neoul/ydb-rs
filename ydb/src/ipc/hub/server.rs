//! The hub's I/O loop: one `mio::Poll` over the listeners and the channels,
//! feeding [`Hub`] and carrying out what it returns.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mio::{Events, Interest, Poll, Token, Waker};

use super::persist::{write_batch, Job, Written};
use super::schemas::{SaveSpec, Schemas};
use super::{Hub, Out};
use crate::error::Result;
use crate::ipc::addr::Address;
use crate::ipc::session::HubConfig;
use crate::ipc::transport::{self, Channel, Limits, Listener, Queued};
use crate::schema::SchemaSet;

pub(crate) struct Server {
    poll: Poll,
    events: Events,
    hub: Hub,
    listeners: HashMap<Token, (String, Box<dyn Listener>)>,
    chans: HashMap<Token, (Box<dyn Channel>, bool)>,
    next: usize,
    limits: Limits,
    /// The thread that saves. It is after `hub`, which has the sender of its jobs: the
    /// thread ends when the sender is gone.
    saver: Option<Saver>,
}

/// The token of the waker of the thread that saves. The connections start at 1.
const SAVED: Token = Token(0);

/// The thread that writes the files of the saved datastores (docs/hub-threads-design.md).
struct Saver {
    written: Receiver<Vec<Written>>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    /// Start the thread. It does the jobs that wait as one batch, and wakes `waker` after
    /// each batch.
    fn start(jobs: Receiver<Job>, waker: Waker) -> io::Result<Saver> {
        let (results, written) = channel();
        let work = move || {
            let mut broken = HashSet::new();
            while let Ok(first) = jobs.recv() {
                let batch: Vec<Job> = std::iter::once(first).chain(jobs.try_iter()).collect();
                let done = write_batch(&mut broken, batch);
                if results.send(done).is_err() {
                    return;
                }
                let _ = waker.wake();
            }
        };
        let thread = std::thread::Builder::new()
            .name("ydb-hub-save".into())
            .spawn(work)?;
        Ok(Saver {
            written,
            thread: Some(thread),
        })
    }
}

impl Drop for Saver {
    /// Wait until the records that wait are on the disk.
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Server {
    /// With `persist`, another thread writes the files of the saved datastores.
    pub(crate) fn new(cfg: HubConfig, schemas: &Schemas, persist: PersistThread) -> Result<Server> {
        let limits = Limits {
            max_frame: cfg.max_frame,
            send_queue: cfg.max_frame.saturating_mul(8),
        };
        let mut hub = Hub::with_schemas(cfg, schemas).map_err(crate::Error::InvalidValue)?;
        let poll = Poll::new()?;
        let saver = match persist {
            PersistThread::Off => None,
            PersistThread::Wait | PersistThread::NoWait => {
                let (jobs, waiting) = channel();
                hub.save_later(jobs, persist == PersistThread::Wait);
                Some(Saver::start(waiting, Waker::new(poll.registry(), SAVED)?)?)
            }
        };
        Ok(Server {
            poll,
            events: Events::with_capacity(256),
            hub,
            listeners: HashMap::new(),
            chans: HashMap::new(),
            next: 1,
            limits,
            saver,
        })
    }

    pub(crate) fn hub(&self) -> &Hub {
        &self.hub
    }

    /// Start listening on `addr` (`unix:///run/ydb.sock`, `tcp://:3677`, ...).
    pub(crate) fn listen(&mut self, addr: &str) -> Result<()> {
        let a: Address = addr.parse()?;
        let mut l = transport::transport_for(&a).listen(&a, self.limits)?;
        let t = Token(self.next);
        self.next += 1;
        self.poll
            .registry()
            .register(l.source(), t, Interest::READABLE)?;
        self.listeners.insert(t, (addr.to_owned(), l));
        Ok(())
    }

    /// Serve until `stop` is set.
    pub(crate) fn run(&mut self, stop: &AtomicBool) -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            self.run_once(Some(Duration::from_millis(200)))?;
        }
        Ok(())
    }

    /// Wait up to `max` for activity, handle it and the timers.
    pub(crate) fn run_once(&mut self, max: Option<Duration>) -> Result<()> {
        let now = Instant::now();
        let wait = self.hub.next_tick(now);
        let wait = max.map_or(wait, |m| m.min(wait));
        match self.poll.poll(&mut self.events, Some(wait)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
        let ready: Vec<(Token, bool, bool)> = self
            .events
            .iter()
            .map(|e| {
                (
                    e.token(),
                    e.is_readable() || e.is_read_closed() || e.is_error(),
                    e.is_writable(),
                )
            })
            .collect();
        let mut outs: Vec<Out> = Vec::new();
        let mut dead: Vec<u64> = Vec::new();
        let now = Instant::now();
        // first the messages that waited for the disk: they are older than the new ones
        if let Some(saver) = &self.saver {
            for written in saver.written.try_iter() {
                outs.extend(self.hub.saved(&written, now));
            }
        }
        for (t, readable, writable) in ready {
            if self.listeners.contains_key(&t) {
                self.accept(t, now);
                continue;
            }
            if writable && !self.flush(t) {
                dead.push(t.0 as u64);
                continue;
            }
            if readable {
                self.read(t, now, &mut outs, &mut dead);
            }
        }
        outs.extend(self.hub.tick(now));
        self.finish(outs, dead, now);
        Ok(())
    }

    fn accept(&mut self, t: Token, now: Instant) {
        loop {
            let Some((addr, l)) = self.listeners.get_mut(&t) else {
                return;
            };
            match l.accept() {
                Ok(Some(mut chan)) => {
                    let ct = Token(self.next);
                    self.next += 1;
                    if let Err(e) =
                        self.poll
                            .registry()
                            .register(chan.source(), ct, Interest::READABLE)
                    {
                        log::warn!("ydb hub: registering a connection on {addr}: {e}");
                        continue;
                    }
                    self.hub.connected(ct.0 as u64, chan.remote().clone(), now);
                    self.chans.insert(ct, (chan, false));
                }
                Ok(None) => return,
                Err(e) => {
                    log::warn!("ydb hub: accept on {addr}: {e}");
                    return;
                }
            }
        }
    }

    /// Write what the OS takes; false when the channel failed.
    fn flush(&mut self, t: Token) -> bool {
        let Some((chan, want_write)) = self.chans.get_mut(&t) else {
            return true;
        };
        let Ok(done) = chan.flush() else {
            return false;
        };
        if !done != *want_write {
            let interest = if done {
                Interest::READABLE
            } else {
                Interest::READABLE | Interest::WRITABLE
            };
            if self
                .poll
                .registry()
                .reregister(chan.source(), t, interest)
                .is_err()
            {
                return false;
            }
            *want_write = !done;
        }
        true
    }

    fn read(&mut self, t: Token, now: Instant, outs: &mut Vec<Out>, dead: &mut Vec<u64>) {
        let Some((chan, _)) = self.chans.get_mut(&t) else {
            return;
        };
        let mut msgs = Vec::new();
        let open = match chan.receive(&mut msgs) {
            Ok(open) => open,
            Err(e) => {
                log::debug!("ydb hub: reading from connection {}: {e}", t.0);
                false
            }
        };
        for m in msgs {
            let conn = t.0 as u64;
            if m.len() > self.hub.frame_limit(conn) {
                log::warn!(
                    "ydb hub: connection {conn} sent {} bytes, more than allowed",
                    m.len()
                );
                dead.push(conn);
                return;
            }
            outs.extend(self.hub.message(conn, &m, now));
        }
        if !open {
            dead.push(t.0 as u64);
        }
    }

    /// Carry out the hub's orders; a connection that cannot take its data
    /// is closed, which can give more orders.
    fn finish(&mut self, mut outs: Vec<Out>, mut dead: Vec<u64>, now: Instant) {
        loop {
            for o in std::mem::take(&mut outs) {
                match o {
                    Out::Send(c, bytes) => {
                        let t = Token(c as usize);
                        let Some((chan, _)) = self.chans.get_mut(&t) else {
                            continue;
                        };
                        // A peer cannot read more than the `max_frame` of its connection.
                        let max = self.hub.frame_limit(c);
                        let sent = if bytes.len() > max {
                            Err(io::Error::other(format!(
                                "message of {} bytes is larger than {max}",
                                bytes.len()
                            )))
                        } else {
                            chan.send(bytes)
                        };
                        match sent {
                            Ok(Queued::Ok) => {
                                if !self.flush(t) {
                                    dead.push(c);
                                }
                            }
                            Ok(Queued::Full) => {
                                log::warn!("ydb hub: closing connection {c}: it does not read");
                                dead.push(c);
                            }
                            // A message that is dropped leaves the peer with wrong content.
                            Err(e) => {
                                log::warn!("ydb hub: closing connection {c}: {e}");
                                // Drop it now, so that no later message goes out.
                                self.drop_chan(t);
                                dead.push(c);
                            }
                        }
                    }
                    Out::Close(c) => self.drop_chan(Token(c as usize)),
                }
            }
            let Some(c) = dead.pop() else { break };
            self.drop_chan(Token(c as usize));
            outs.extend(self.hub.closed(c, now));
        }
    }

    fn drop_chan(&mut self, t: Token) {
        if let Some((mut chan, _)) = self.chans.remove(&t) {
            let _ = chan.flush();
            let _ = self.poll.registry().deregister(chan.source());
        }
    }
}

/// The setting of one datastore of a hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatastoreSpec {
    /// The name that messages use to select the datastore.
    pub name: String,
    /// Who can change the content: `owner` (only the peer that owns a path by a claim)
    /// or `any` (each peer, unless another peer holds the lock).
    pub write_permission: String,
    /// The name of the YANG schema of the datastore ([`HubOptions::schemas`]). `None`
    /// means no schema.
    pub schema: Option<String>,
    /// What a datastore with a schema checks: `syntax` (names, types, keys) or `full`
    /// (every constraint). `None` means `syntax` for `owner` and `full` for `any`.
    pub validate: Option<String>,
    /// The directory where the datastore is saved. `None` means it is not saved.
    pub persist: Option<PathBuf>,
    /// What is saved: `all` (when `None`) or `config`, the `config true` nodes, which
    /// needs a schema.
    pub persist_content: Option<String>,
    /// With `stale`, all data that the hub loads is marked stale. `None` or `current`
    /// loads it as current.
    pub restore: Option<String>,
    /// `config`: the datastore refuses `config false` nodes. It needs a schema. `None` or
    /// `all` takes each node (docs/datastore-pair-design.md).
    pub content: Option<String>,
    /// The datastore that holds the configuration which this one shows in use.
    pub config_from: Option<String>,
    /// `add`: the hub adds the default values to the messages of `call` and `event`. It
    /// needs a schema. `None` or `keep` does not (docs/call-event-design.md).
    pub message_defaults: Option<String>,
    /// The datastore is a candidate for this datastore: `commit` gives it the content
    /// (docs/candidate-design.md).
    pub commit_to: Option<String>,
}

/// A schema that datastores of a hub can name: a set of YANG modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaSpec {
    /// The name that [`DatastoreSpec::schema`] uses.
    pub name: String,
    /// The module files. All their features are on.
    pub files: Vec<PathBuf>,
    /// Where to find the modules that they import.
    pub search: Vec<PathBuf>,
}

impl SchemaSpec {
    fn load(&self) -> Result<SchemaSet> {
        let mut set = SchemaSet::new();
        for d in &self.search {
            set.add_search_path(d);
        }
        for f in &self.files {
            set.load_file(f)?;
        }
        Ok(set)
    }
}

impl DatastoreSpec {
    /// A schemaless datastore with the write permission `any`.
    pub fn any(name: &str) -> DatastoreSpec {
        DatastoreSpec {
            write_permission: "any".into(),
            ..DatastoreSpec::owner(name)
        }
    }

    /// A schemaless datastore with the write permission `owner`.
    pub fn owner(name: &str) -> DatastoreSpec {
        DatastoreSpec {
            name: name.into(),
            write_permission: "owner".into(),
            schema: None,
            validate: None,
            persist: None,
            persist_content: None,
            restore: None,
            content: None,
            config_from: None,
            message_defaults: None,
            commit_to: None,
        }
    }
}

/// Settings of a hub.
#[derive(Clone, Debug)]
pub struct HubOptions {
    /// The datastores of the hub.
    pub datastores: Vec<DatastoreSpec>,
    /// The schemas that the datastores can name.
    pub schemas: Vec<SchemaSpec>,
    /// Id the hub gives itself (`hub.<pid>` when empty).
    pub id: String,
    /// Lease for a peer that does not ask for one.
    pub lease_default_ms: u64,
    /// The hub raises a shorter lease to this.
    pub lease_min_ms: u64,
    /// The hub lowers a longer lease to this.
    pub lease_max_ms: u64,
    /// The hub pings a peer it has sent nothing to for this long.
    pub heartbeat_ms: u64,
    /// For this time after its start, the hub follows the priority of each claim: a claim
    /// with `preempt: false` does not wait. 0: no such time.
    pub preempt_grace_ms: u64,
    /// Largest message after the handshake: 16 MiB by default, at most 32 MiB. A connection
    /// uses the smaller of this value and the value of the peer.
    pub max_frame: usize,
    /// If another thread writes the files of the saved datastores.
    pub persist_thread: PersistThread,
}

/// How a hub writes the files of its saved datastores (`HubOptions::persist_thread`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PersistThread {
    /// The hub writes each record itself, before it does the next message.
    #[default]
    Off,
    /// Another thread writes the records. The hub does other work in this time, and it
    /// sends no message before the records before it are on the disk.
    Wait,
    /// Another thread writes the records, and the hub sends each message at once. A peer
    /// can get "ok" for an edit that is lost when the hub or the machine stops.
    NoWait,
}

impl Default for HubOptions {
    fn default() -> Self {
        let d = HubConfig::default();
        HubOptions {
            datastores: vec![DatastoreSpec::owner("main")],
            schemas: Vec::new(),
            id: String::new(),
            lease_default_ms: d.lease_default_ms,
            lease_min_ms: d.lease_min_ms,
            lease_max_ms: d.lease_max_ms,
            heartbeat_ms: d.heartbeat_ms,
            preempt_grace_ms: d.preempt_grace_ms,
            max_frame: d.max_frame,
            persist_thread: PersistThread::Off,
        }
    }
}

/// A hub that serves peers on the addresses it listens on.
pub struct HubServer {
    inner: Server,
}

impl HubServer {
    /// A hub with the given settings; it listens on nothing until [`HubServer::listen`].
    pub fn new(opts: HubOptions) -> Result<HubServer> {
        use crate::ipc::session::Datastore;
        if opts.lease_min_ms == 0 || opts.lease_min_ms > opts.lease_max_ms {
            return Err(crate::Error::InvalidValue(
                "lease_min_ms must be above 0 and not above lease_max_ms".into(),
            ));
        }
        if !(opts.lease_min_ms..=opts.lease_max_ms).contains(&opts.lease_default_ms) {
            return Err(crate::Error::InvalidValue(
                "lease_default_ms must be between lease_min_ms and lease_max_ms".into(),
            ));
        }
        if opts.heartbeat_ms == 0 {
            return Err(crate::Error::InvalidValue(
                "heartbeat_ms must be above 0".into(),
            ));
        }
        crate::ipc::session::check_max_frame(opts.max_frame)?;
        let mut schemas = Schemas::default();
        for s in &opts.schemas {
            if schemas
                .sets
                .insert(s.name.clone(), Arc::new(s.load()?))
                .is_some()
            {
                return Err(crate::Error::InvalidValue(format!(
                    "schema `{}` is defined twice",
                    s.name
                )));
            }
        }
        for d in &opts.datastores {
            if let Some(v) = &d.validate {
                schemas.validate.insert(d.name.clone(), v.clone());
            }
            if d.persist.is_some() || d.persist_content.is_some() || d.restore.is_some() {
                let spec = SaveSpec {
                    dir: d.persist.clone(),
                    content: d.persist_content.clone(),
                    restore: d.restore.clone(),
                };
                schemas.save.insert(d.name.clone(), spec);
            }
        }
        let cfg = HubConfig {
            hub_id: if opts.id.is_empty() {
                format!("hub.{}", std::process::id())
            } else {
                opts.id
            },
            lease_default_ms: opts.lease_default_ms,
            lease_min_ms: opts.lease_min_ms,
            lease_max_ms: opts.lease_max_ms,
            heartbeat_ms: opts.heartbeat_ms,
            preempt_grace_ms: opts.preempt_grace_ms,
            max_frame: opts.max_frame,
            datastores: opts
                .datastores
                .into_iter()
                .map(|d| Datastore {
                    name: d.name,
                    write_permission: d.write_permission,
                    schema: d.schema,
                    content: d.content.unwrap_or_else(|| "all".to_owned()),
                    config_from: d.config_from,
                    commit_to: d.commit_to,
                    message_defaults: d.message_defaults.unwrap_or_else(|| "keep".to_owned()),
                })
                .collect(),
            ..HubConfig::default()
        };
        Ok(HubServer {
            inner: Server::new(cfg, &schemas, opts.persist_thread)?,
        })
    }

    /// Listen on `addr` (`unix:///run/ydb.sock`, `unix-abstract://name`, `tcp://host:port`).
    pub fn listen(&mut self, addr: &str) -> Result<()> {
        self.inner.listen(addr)
    }

    /// Serve until `stop` is set.
    pub fn run(&mut self, stop: &AtomicBool) -> Result<()> {
        self.inner.run(stop)
    }

    /// Wait up to `max` for activity and handle it.
    pub fn run_once(&mut self, max: Option<Duration>) -> Result<()> {
        self.inner.run_once(max)
    }

    /// Connected peers that have said hello.
    pub fn peer_count(&self) -> usize {
        self.inner.hub().peers().len()
    }

    /// Claims held.
    pub fn claim_count(&self) -> usize {
        self.inner.hub().claim_count()
    }
}
