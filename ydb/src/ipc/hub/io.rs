//! The threads for the sockets of a hub (docs/hub-threads-design.md).
//!
//! Each thread has some connections from their start to their end. It reads their
//! sockets and the YAML of their messages, and it writes the YAML and the sockets. The
//! thread of the hub has the state: it gets the messages that are read, and it tells what
//! to send.

use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;

use mio::{Events, Interest, Poll, Token, Waker};

use super::{read_message, Arrived, Make};
use crate::ipc::session::HANDSHAKE_MAX_FRAME;
use crate::ipc::transport::{Channel, Queued};

/// What the thread of the hub tells a thread for the sockets.
pub(super) enum Cmd {
    /// A new connection.
    Add(u64, Box<dyn Channel>),
    /// The handshake is done: read the YAML of the next messages, with this limit.
    Active(u64, usize),
    /// Queue these bytes.
    Send(u64, Arc<[u8]>),
    /// Make the messages and queue them.
    Make(u64, Make),
    /// Send what is queued and close. The hub has already forgotten the connection.
    Close(u64),
}

/// What a thread for the sockets tells the thread of the hub.
pub(super) enum Event {
    /// A message arrived.
    Arrived(u64, Box<Arrived>),
    /// The connection is closed.
    Dead(u64),
}

/// The events that can wait for the thread of the hub. A thread for the sockets that has
/// more stops to read, so that the peers wait as with a hub of one thread.
const WAITING: usize = 4096;

/// The token of the waker of a thread. The connections start at 1.
const WAKE: Token = Token(0);

struct Thread {
    cmds: Option<Sender<Cmd>>,
    waker: Waker,
    /// A command waits and the thread is not told.
    told: Cell<bool>,
    thread: Option<JoinHandle<()>>,
}

pub(super) struct Io {
    threads: Vec<Thread>,
    events: Option<Receiver<Event>>,
}

impl Io {
    /// Start `count` threads. Each wakes `hub` after it gave events.
    pub(super) fn start(count: usize, hub: Arc<Waker>) -> io::Result<Io> {
        let (tell, events) = sync_channel(WAITING);
        let mut threads = Vec::new();
        for n in 0..count {
            let poll = Poll::new()?;
            let waker = Waker::new(poll.registry(), WAKE)?;
            let (cmds, todo) = channel();
            let worker = Worker {
                poll,
                chans: HashMap::new(),
                events: tell.clone(),
                hub: hub.clone(),
                gave: false,
            };
            let thread = std::thread::Builder::new()
                .name(format!("ydb-hub-io-{n}"))
                .spawn(move || worker.run(&todo))?;
            threads.push(Thread {
                cmds: Some(cmds),
                waker,
                told: Cell::new(false),
                thread: Some(thread),
            });
        }
        Ok(Io {
            threads,
            events: Some(events),
        })
    }

    /// Give `cmd` to the thread of the connection `conn`. [`Io::wake`] starts the work.
    pub(super) fn tell(&self, conn: u64, cmd: Cmd) {
        let t = &self.threads[conn as usize % self.threads.len()];
        if t.cmds.as_ref().is_some_and(|c| c.send(cmd).is_ok()) {
            t.told.set(true);
        }
    }

    /// Wake each thread that got a command.
    pub(super) fn wake(&self) {
        for t in &self.threads {
            if t.told.replace(false) {
                let _ = t.waker.wake();
            }
        }
    }

    /// The next event, if one waits.
    pub(super) fn event(&self) -> Option<Event> {
        self.events.as_ref()?.try_recv().ok()
    }
}

impl Drop for Io {
    fn drop(&mut self) {
        // a thread that waits to give an event ends
        self.events = None;
        for t in &mut self.threads {
            t.cmds = None;
            let _ = t.waker.wake();
        }
        for t in &mut self.threads {
            if let Some(thread) = t.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

struct Chan {
    chan: Box<dyn Channel>,
    want_write: bool,
    /// The largest message of the connection, in both directions.
    limit: usize,
    /// The handshake is done.
    active: bool,
}

struct Worker {
    poll: Poll,
    chans: HashMap<u64, Chan>,
    events: SyncSender<Event>,
    hub: Arc<Waker>,
    /// An event waits and the hub is not told.
    gave: bool,
}

impl Worker {
    fn run(mut self, todo: &Receiver<Cmd>) {
        let mut events = Events::with_capacity(256);
        loop {
            match self.poll.poll(&mut events, None) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    log::error!("ydb hub: a thread for the sockets ends: {e}");
                    return;
                }
            }
            let ready: Vec<(Token, bool, bool)> = events
                .iter()
                .map(|e| {
                    (
                        e.token(),
                        e.is_readable() || e.is_read_closed() || e.is_error(),
                        e.is_writable(),
                    )
                })
                .collect();
            // first what the hub sends: a thread with much to write reads no new work
            loop {
                match todo.try_recv() {
                    Ok(cmd) => self.command(cmd),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            for (t, readable, writable) in ready {
                let conn = t.0 as u64;
                if t == WAKE {
                    continue;
                }
                if writable && !self.flush(conn) {
                    self.dead(conn);
                    continue;
                }
                if readable && !self.read(conn) {
                    return;
                }
            }
            if std::mem::take(&mut self.gave) {
                let _ = self.hub.wake();
            }
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Add(conn, mut chan) => {
                let token = Token(conn as usize);
                let added = self
                    .poll
                    .registry()
                    .register(chan.source(), token, Interest::READABLE);
                if let Err(e) = added {
                    log::warn!("ydb hub: registering the connection {conn}: {e}");
                    self.give(Event::Dead(conn));
                    return;
                }
                let chan = Chan {
                    chan,
                    want_write: false,
                    limit: HANDSHAKE_MAX_FRAME,
                    active: false,
                };
                self.chans.insert(conn, chan);
            }
            Cmd::Active(conn, limit) => {
                if let Some(c) = self.chans.get_mut(&conn) {
                    c.limit = limit;
                    c.active = true;
                }
            }
            Cmd::Send(conn, bytes) => self.send(conn, bytes),
            Cmd::Make(conn, make) => {
                // a connection that is gone needs no YAML
                if self.chans.contains_key(&conn) {
                    for bytes in make() {
                        self.send(conn, bytes);
                    }
                }
            }
            Cmd::Close(conn) => self.forget(conn),
        }
    }

    /// Give `event` to the hub. False: the hub is gone.
    fn give(&mut self, event: Event) -> bool {
        // the hub must hear of the events before this one, if this thread waits here
        if std::mem::take(&mut self.gave) {
            let _ = self.hub.wake();
        }
        self.gave = true;
        self.events.send(event).is_ok()
    }

    /// Close `conn`, and tell the hub.
    fn dead(&mut self, conn: u64) {
        if self.chans.contains_key(&conn) {
            self.forget(conn);
            self.give(Event::Dead(conn));
        }
    }

    fn forget(&mut self, conn: u64) {
        if let Some(mut c) = self.chans.remove(&conn) {
            let _ = c.chan.flush();
            let _ = self.poll.registry().deregister(c.chan.source());
        }
    }

    fn send(&mut self, conn: u64, bytes: Arc<[u8]>) {
        let Some(c) = self.chans.get_mut(&conn) else {
            return;
        };
        // A peer cannot read more than the `max_frame` of its connection.
        if bytes.len() > c.limit {
            let (len, max) = (bytes.len(), c.limit);
            log::warn!(
                "ydb hub: closing connection {conn}: message of {len} bytes is larger than {max}"
            );
            return self.dead(conn);
        }
        match c.chan.send(bytes) {
            Ok(Queued::Ok) => {
                if !self.flush(conn) {
                    self.dead(conn);
                }
            }
            Ok(Queued::Full) => {
                log::warn!("ydb hub: closing connection {conn}: it does not read");
                self.dead(conn);
            }
            // A message that is dropped leaves the peer with wrong content.
            Err(e) => {
                log::warn!("ydb hub: closing connection {conn}: {e}");
                self.dead(conn);
            }
        }
    }

    /// Write what the OS takes. False: the channel failed.
    fn flush(&mut self, conn: u64) -> bool {
        let Some(c) = self.chans.get_mut(&conn) else {
            return true;
        };
        let Ok(done) = c.chan.flush() else {
            return false;
        };
        if !done != c.want_write {
            let interest = match done {
                true => Interest::READABLE,
                false => Interest::READABLE | Interest::WRITABLE,
            };
            let token = Token(conn as usize);
            let set = self
                .poll
                .registry()
                .reregister(c.chan.source(), token, interest);
            if set.is_err() {
                return false;
            }
            c.want_write = !done;
        }
        true
    }

    /// Read the messages that wait on `conn`. False: the hub is gone.
    fn read(&mut self, conn: u64) -> bool {
        let Some(c) = self.chans.get_mut(&conn) else {
            return true;
        };
        let mut msgs = Vec::new();
        let open = match c.chan.receive(&mut msgs) {
            Ok(open) => open,
            Err(e) => {
                log::debug!("ydb hub: reading from connection {conn}: {e}");
                false
            }
        };
        let (limit, active) = (c.limit, c.active);
        for m in msgs {
            if m.len() > limit {
                let len = m.len();
                log::warn!("ydb hub: connection {conn} sent {len} bytes, more than allowed");
                self.dead(conn);
                return true;
            }
            let arrived = match active {
                true => Arrived::Read(Box::new(read_message(&m, limit))),
                false => Arrived::Bytes(m),
            };
            if !self.give(Event::Arrived(conn, Box::new(arrived))) {
                return false;
            }
        }
        if !open {
            self.dead(conn);
        }
        true
    }
}
