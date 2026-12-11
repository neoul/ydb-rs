//! IPC transport: non-blocking sockets driven by one `mio::Poll`.
//!
//! This module only moves protocol messages; what they mean is handled in
//! `crate::db`.

/// Channel addresses and connection options.
pub mod addr;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod directory;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod handshake;
#[allow(dead_code)] // used by ydb-hub, built in the next step
pub(crate) mod hub;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod message;
pub(crate) mod proto;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod session;
pub(crate) mod transport;
#[allow(dead_code)] // used by the session and the hub, built in the next steps
pub(crate) mod wire;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::Duration;

use mio::{Events, Interest, Poll, Token};

use crate::error::Result;
use addr::{Address, ConnectOptions};
use proto::Msg;
use transport::{Channel, Limits, Listener, Queued};

/// What we know about the other end of a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    /// The peer's instance id (`name.pid`).
    pub name: String,
    /// The peer is the publisher of the channel.
    pub publisher: bool,
    /// The peer may send changes.
    pub writable: bool,
    /// The peer wants to receive changes.
    pub subscribe: bool,
}

pub(crate) struct Conn {
    pub addr: String,
    /// True if we dialed this connection (we are the subscriber).
    pub outbound: bool,
    /// Our options on this channel (meaningful for outbound connections).
    pub opts: ConnectOptions,
    pub peer: Option<PeerInfo>,
    chan: Box<dyn Channel>,
    want_write: bool,
}

struct Bound {
    addr: String,
    listener: Box<dyn Listener>,
}

pub(crate) enum IpcEvent {
    Accepted(Token),
    Message(Token, Msg),
    Closed {
        addr: String,
        peer: Option<PeerInfo>,
    },
}

pub(crate) struct Ipc {
    poll: Poll,
    events: Events,
    next: usize,
    listeners: HashMap<Token, Bound>,
    limits: Limits,
    pub conns: BTreeMap<Token, Conn>,
    dead: Vec<Token>,
}

impl Ipc {
    pub fn new() -> Result<Self> {
        Ok(Ipc {
            poll: Poll::new()?,
            events: Events::with_capacity(64),
            next: 1,
            listeners: HashMap::new(),
            limits: Limits::default(),
            conns: BTreeMap::new(),
            dead: Vec::new(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.poll.as_raw_fd()
    }

    fn token(&mut self) -> Token {
        let t = Token(self.next);
        self.next += 1;
        t
    }

    pub fn has_addr(&self, addr: &str) -> bool {
        self.listeners.values().any(|l| l.addr == addr)
            || self.conns.values().any(|c| c.outbound && c.addr == addr)
    }

    pub fn has_channels(&self) -> bool {
        !self.listeners.is_empty() || self.conns.values().any(|c| c.outbound)
    }

    /// Set the size limits of channels opened from now on.
    #[cfg(test)]
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn listen(&mut self, addr_str: &str, addr: &Address) -> Result<()> {
        let mut listener = transport::transport_for(addr).listen(addr, self.limits)?;
        let t = self.token();
        self.poll
            .registry()
            .register(listener.source(), t, Interest::READABLE)?;
        self.listeners.insert(
            t,
            Bound {
                addr: addr_str.to_owned(),
                listener,
            },
        );
        Ok(())
    }

    pub fn connect(
        &mut self,
        addr_str: &str,
        addr: &Address,
        opts: ConnectOptions,
    ) -> Result<Token> {
        let chan = transport::transport_for(addr).connect(addr, self.limits)?;
        Ok(self.add_conn(addr_str.to_owned(), chan, true, opts)?)
    }

    fn add_conn(
        &mut self,
        addr: String,
        mut chan: Box<dyn Channel>,
        outbound: bool,
        opts: ConnectOptions,
    ) -> io::Result<Token> {
        let t = self.token();
        self.poll
            .registry()
            .register(chan.source(), t, Interest::READABLE)?;
        self.conns.insert(
            t,
            Conn {
                addr,
                outbound,
                opts,
                peer: None,
                chan,
                want_write: false,
            },
        );
        Ok(t)
    }

    /// Close the listener or outbound connection for `addr`, and every
    /// connection accepted on it.
    pub fn close_addr(&mut self, addr: &str) -> bool {
        let mut found = false;
        let ls: Vec<Token> = self
            .listeners
            .iter()
            .filter(|(_, l)| l.addr == addr)
            .map(|(t, _)| *t)
            .collect();
        for t in ls {
            if let Some(mut l) = self.listeners.remove(&t) {
                let _ = self.poll.registry().deregister(l.listener.source());
                // Dropping the listener removes its socket file.
                found = true;
            }
        }
        let cs: Vec<Token> = self
            .conns
            .iter()
            .filter(|(_, c)| c.addr == addr)
            .map(|(t, _)| *t)
            .collect();
        for t in cs {
            let _ = self.flush(t);
            self.drop_conn(t);
            found = true;
        }
        found
    }

    fn drop_conn(&mut self, t: Token) -> Option<Conn> {
        let mut c = self.conns.remove(&t)?;
        let _ = self.poll.registry().deregister(c.chan.source());
        Some(c)
    }

    /// Encode `msg` once, to be sent to any number of connections with
    /// [`Ipc::send_bytes`].
    pub fn encode(msg: &Msg) -> Arc<[u8]> {
        proto::encode(msg)
    }

    /// Queue `msg` on connection `t` and try to write it now.
    pub fn send(&mut self, t: Token, msg: &Msg) {
        self.send_bytes(t, Ipc::encode(msg));
    }

    /// Queue an encoded message on connection `t` and try to write it now. A
    /// connection whose queue is over its limit is closed: its peer is too slow.
    pub fn send_bytes(&mut self, t: Token, msg: Arc<[u8]>) {
        let Some(c) = self.conns.get_mut(&t) else {
            return;
        };
        match c.chan.send(msg) {
            Ok(Queued::Ok) => {}
            Ok(Queued::Full) => {
                log::warn!(
                    "ydb: closing {}: {} bytes are waiting to be sent",
                    c.addr,
                    c.chan.queued_bytes()
                );
                self.dead.push(t);
                return;
            }
            Err(e) => {
                log::warn!("ydb: not sending on {}: {e}", c.addr);
                return;
            }
        }
        if self.flush(t).is_err() {
            self.dead.push(t);
        }
    }

    /// True while any connection has unsent data.
    pub fn pending_output(&self) -> bool {
        self.conns.values().any(|c| c.chan.queued_bytes() > 0)
    }

    fn flush(&mut self, t: Token) -> io::Result<()> {
        let Some(c) = self.conns.get_mut(&t) else {
            return Ok(());
        };
        let want = !c.chan.flush()?;
        if want != c.want_write {
            let interest = if want {
                Interest::READABLE | Interest::WRITABLE
            } else {
                Interest::READABLE
            };
            self.poll
                .registry()
                .reregister(c.chan.source(), t, interest)?;
            c.want_write = want;
        }
        Ok(())
    }

    /// Wait up to `timeout` for socket activity and return what happened.
    pub fn poll(&mut self, timeout: Option<Duration>) -> Result<Vec<IpcEvent>> {
        let mut out = Vec::new();
        self.reap(&mut out);
        if !out.is_empty() {
            return Ok(out);
        }
        match self.poll.poll(&mut self.events, timeout) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(out),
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
        for (t, readable, writable) in ready {
            if self.listeners.contains_key(&t) {
                self.accept(t, &mut out);
                continue;
            }
            if writable && self.flush(t).is_err() {
                self.dead.push(t);
                continue;
            }
            if readable {
                self.read(t, &mut out);
            }
        }
        self.reap(&mut out);
        Ok(out)
    }

    fn reap(&mut self, out: &mut Vec<IpcEvent>) {
        for t in std::mem::take(&mut self.dead) {
            if let Some(c) = self.drop_conn(t) {
                out.push(IpcEvent::Closed {
                    addr: c.addr,
                    peer: c.peer,
                });
            }
        }
    }

    fn accept(&mut self, t: Token, out: &mut Vec<IpcEvent>) {
        loop {
            let Some(l) = self.listeners.get_mut(&t) else {
                return;
            };
            let addr = l.addr.clone();
            match l.listener.accept() {
                Ok(Some(chan)) => {
                    log::debug!("ydb: accepted {} on {addr}", chan.remote().address);
                    match self.add_conn(addr, chan, false, ConnectOptions::publisher()) {
                        Ok(ct) => out.push(IpcEvent::Accepted(ct)),
                        Err(e) => log::warn!("ydb: registering accepted connection failed: {e}"),
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    log::warn!("ydb: accept failed: {e}");
                    return;
                }
            }
        }
    }

    fn read(&mut self, t: Token, out: &mut Vec<IpcEvent>) {
        let Some(c) = self.conns.get_mut(&t) else {
            return;
        };
        let mut raw = Vec::new();
        let mut closed = match c.chan.receive(&mut raw) {
            Ok(open) => !open,
            Err(e) => {
                if e.kind() == io::ErrorKind::InvalidData {
                    log::warn!("ydb: dropping connection on {}: {e}", c.addr);
                }
                true
            }
        };
        for bytes in raw {
            match proto::decode(&bytes) {
                Ok(m) => out.push(IpcEvent::Message(t, m)),
                Err(e) => {
                    log::warn!("ydb: dropping connection on {}: {e}", c.addr);
                    closed = true;
                    break;
                }
            }
        }
        if closed {
            self.dead.push(t);
        }
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        let tokens: Vec<Token> = self.conns.keys().copied().collect();
        for t in tokens {
            let _ = self.flush(t);
        }
        // Dropping the listeners removes their socket files.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Instant;

    fn abstract_name(tag: &str) -> String {
        format!("ydb-ipc-{tag}-{}-{}", std::process::id(), {
            use std::time::{SystemTime, UNIX_EPOCH};
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        })
    }

    /// A server `Ipc` with one accepted connection and the raw client socket.
    fn connected(limits: Limits) -> (Ipc, Token, std::os::unix::net::UnixStream) {
        use std::os::linux::net::SocketAddrExt;
        let name = abstract_name("q");
        let mut ipc = Ipc::new().unwrap();
        ipc.set_limits(limits);
        let uri = format!("unix-abstract://{name}");
        ipc.listen(&uri, &uri.parse().unwrap()).unwrap();
        let sa = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let client = std::os::unix::net::UnixStream::connect_addr(&sa).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "not accepted");
            for e in ipc.poll(Some(Duration::from_millis(10))).unwrap() {
                if let IpcEvent::Accepted(t) = e {
                    return (ipc, t, client);
                }
            }
        }
    }

    #[test]
    fn a_reader_that_keeps_up_is_not_closed_and_gets_every_byte() {
        let limits = Limits {
            max_frame: 1 << 20,
            send_queue: 1 << 20,
        };
        let (mut ipc, t, mut client) = connected(limits);
        let reader = std::thread::spawn(move || {
            let mut got = 0usize;
            let mut buf = [0u8; 65536];
            while got < 3 * (400_000 + transport::HEADER_LEN) {
                got += client.read(&mut buf).unwrap();
            }
            got
        });
        for _ in 0..3 {
            ipc.send_bytes(t, vec![1u8; 400_000].into());
            // Keep serving so that queued bytes are written as the reader drains.
            let deadline = Instant::now() + Duration::from_secs(5);
            while ipc.pending_output() {
                assert!(Instant::now() < deadline, "output not drained");
                for e in ipc.poll(Some(Duration::from_millis(5))).unwrap() {
                    assert!(!matches!(e, IpcEvent::Closed { .. }), "closed too early");
                }
            }
        }
        assert_eq!(
            reader.join().unwrap(),
            3 * (400_000 + transport::HEADER_LEN)
        );
        assert!(ipc.conns.contains_key(&t));
    }

    #[test]
    fn a_peer_that_does_not_read_is_closed_when_its_queue_is_full() {
        let limits = Limits {
            max_frame: 1 << 20,
            send_queue: 600 * 1024,
        };
        let (mut ipc, t, _client) = connected(limits);
        // The client never reads: the kernel buffer fills, then the queue.
        for _ in 0..100 {
            ipc.send_bytes(t, vec![1u8; 500 * 1024].into());
        }
        let events = ipc.poll(Some(Duration::from_millis(10))).unwrap();
        assert!(
            events.iter().any(|e| matches!(e, IpcEvent::Closed { .. })),
            "the slow peer was not closed"
        );
        assert!(!ipc.conns.contains_key(&t));
    }

    #[test]
    fn a_message_over_the_frame_limit_is_not_sent_and_does_not_close_the_connection() {
        let limits = Limits {
            max_frame: 1000,
            send_queue: 1 << 20,
        };
        let (mut ipc, t, _client) = connected(limits);
        ipc.send_bytes(t, vec![1u8; 1001].into());
        let events = ipc.poll(Some(Duration::from_millis(10))).unwrap();
        assert!(events.is_empty());
        assert!(ipc.conns.contains_key(&t));
        assert!(!ipc.pending_output());
    }
}
