//! IPC transport: non-blocking sockets driven by one `mio::Poll`.
//!
//! This module only moves protocol messages; what they mean is handled in
//! `crate::db`.

/// Channel addresses and connection options.
pub mod addr;
pub(crate) mod proto;

use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::time::Duration;

use mio::event::Source;
use mio::{Events, Interest, Poll, Registry, Token};

use crate::error::{Error, Result};
use addr::{Address, ConnectOptions};
use proto::Msg;

enum Stream {
    Unix(mio::net::UnixStream),
    Tcp(mio::net::TcpStream),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => s.write(buf),
            Stream::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Source for Stream {
    fn register(&mut self, r: &Registry, t: Token, i: Interest) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.register(r, t, i),
            Stream::Tcp(s) => s.register(r, t, i),
        }
    }
    fn reregister(&mut self, r: &Registry, t: Token, i: Interest) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.reregister(r, t, i),
            Stream::Tcp(s) => s.reregister(r, t, i),
        }
    }
    fn deregister(&mut self, r: &Registry) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.deregister(r),
            Stream::Tcp(s) => s.deregister(r),
        }
    }
}

enum ListenerKind {
    Unix(mio::net::UnixListener),
    Tcp(mio::net::TcpListener),
}

struct Listener {
    addr: String,
    kind: ListenerKind,
    unlink: Option<PathBuf>,
}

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
    stream: Stream,
    rbuf: Vec<u8>,
    wbuf: Vec<u8>,
    want_write: bool,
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
    listeners: HashMap<Token, Listener>,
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

    pub fn listen(&mut self, addr_str: &str, addr: &Address) -> Result<()> {
        let (kind, unlink) = match addr {
            Address::Unix(path) => {
                if path.exists() {
                    // A live publisher answers; a stale socket file is removed.
                    if std::os::unix::net::UnixStream::connect(path).is_ok() {
                        return Err(Error::AlreadyConnected(format!("{addr_str} is in use")));
                    }
                    let _ = std::fs::remove_file(path);
                }
                let l = std::os::unix::net::UnixListener::bind(path)?;
                l.set_nonblocking(true)?;
                (
                    ListenerKind::Unix(mio::net::UnixListener::from_std(l)),
                    Some(path.clone()),
                )
            }
            Address::Abstract(name) => {
                let sa = abstract_addr(name)?;
                let l = std::os::unix::net::UnixListener::bind_addr(&sa)?;
                l.set_nonblocking(true)?;
                (
                    ListenerKind::Unix(mio::net::UnixListener::from_std(l)),
                    None,
                )
            }
            Address::Tcp { host, port } => {
                let host = if host.is_empty() { "0.0.0.0" } else { host };
                let l = std::net::TcpListener::bind((host, *port))?;
                l.set_nonblocking(true)?;
                (ListenerKind::Tcp(mio::net::TcpListener::from_std(l)), None)
            }
        };
        let t = self.token();
        let mut l = Listener {
            addr: addr_str.to_owned(),
            kind,
            unlink,
        };
        match &mut l.kind {
            ListenerKind::Unix(u) => self.poll.registry().register(u, t, Interest::READABLE)?,
            ListenerKind::Tcp(s) => self.poll.registry().register(s, t, Interest::READABLE)?,
        }
        self.listeners.insert(t, l);
        Ok(())
    }

    pub fn connect(
        &mut self,
        addr_str: &str,
        addr: &Address,
        opts: ConnectOptions,
    ) -> Result<Token> {
        let stream = match addr {
            Address::Unix(path) => {
                let s = std::os::unix::net::UnixStream::connect(path)?;
                s.set_nonblocking(true)?;
                Stream::Unix(mio::net::UnixStream::from_std(s))
            }
            Address::Abstract(name) => {
                let s = std::os::unix::net::UnixStream::connect_addr(&abstract_addr(name)?)?;
                s.set_nonblocking(true)?;
                Stream::Unix(mio::net::UnixStream::from_std(s))
            }
            Address::Tcp { host, port } => {
                let host = if host.is_empty() { "127.0.0.1" } else { host };
                let s = std::net::TcpStream::connect((host, *port))?;
                s.set_nodelay(true)?;
                s.set_nonblocking(true)?;
                Stream::Tcp(mio::net::TcpStream::from_std(s))
            }
        };
        Ok(self.add_conn(addr_str.to_owned(), stream, true, opts)?)
    }

    fn add_conn(
        &mut self,
        addr: String,
        mut stream: Stream,
        outbound: bool,
        opts: ConnectOptions,
    ) -> io::Result<Token> {
        let t = self.token();
        self.poll
            .registry()
            .register(&mut stream, t, Interest::READABLE)?;
        self.conns.insert(
            t,
            Conn {
                addr,
                outbound,
                opts,
                peer: None,
                stream,
                rbuf: Vec::new(),
                wbuf: Vec::new(),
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
                let _ = match &mut l.kind {
                    ListenerKind::Unix(u) => self.poll.registry().deregister(u),
                    ListenerKind::Tcp(s) => self.poll.registry().deregister(s),
                };
                if let Some(p) = &l.unlink {
                    let _ = std::fs::remove_file(p);
                }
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
        let _ = self.poll.registry().deregister(&mut c.stream);
        Some(c)
    }

    /// Queue `msg` on connection `t` and try to write it now.
    pub fn send(&mut self, t: Token, msg: &Msg) {
        let Some(c) = self.conns.get_mut(&t) else {
            return;
        };
        c.wbuf.extend_from_slice(&proto::encode(msg));
        if self.flush(t).is_err() {
            self.dead.push(t);
        }
    }

    /// True while any connection has unsent data.
    pub fn pending_output(&self) -> bool {
        self.conns.values().any(|c| !c.wbuf.is_empty())
    }

    fn flush(&mut self, t: Token) -> io::Result<()> {
        let Some(c) = self.conns.get_mut(&t) else {
            return Ok(());
        };
        while !c.wbuf.is_empty() {
            match c.stream.write(&c.wbuf) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    c.wbuf.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let want = !c.wbuf.is_empty();
        if want != c.want_write {
            let interest = if want {
                Interest::READABLE | Interest::WRITABLE
            } else {
                Interest::READABLE
            };
            self.poll
                .registry()
                .reregister(&mut c.stream, t, interest)?;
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
            let Some(l) = self.listeners.get(&t) else {
                return;
            };
            let addr = l.addr.clone();
            let res = match &l.kind {
                ListenerKind::Unix(u) => u.accept().map(|(s, _)| Stream::Unix(s)),
                ListenerKind::Tcp(s) => s.accept().map(|(s, _)| {
                    let _ = s.set_nodelay(true);
                    Stream::Tcp(s)
                }),
            };
            match res {
                Ok(stream) => match self.add_conn(addr, stream, false, ConnectOptions::publisher())
                {
                    Ok(ct) => out.push(IpcEvent::Accepted(ct)),
                    Err(e) => log::warn!("ydb: registering accepted connection failed: {e}"),
                },
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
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
        let mut buf = [0u8; 16 * 1024];
        let mut closed = false;
        loop {
            match c.stream.read(&mut buf) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => c.rbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        loop {
            match proto::decode(&mut c.rbuf) {
                Ok(Some(m)) => out.push(IpcEvent::Message(t, m)),
                Ok(None) => break,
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
        for l in self.listeners.values() {
            if let Some(p) = &l.unlink {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

fn abstract_addr(name: &str) -> io::Result<std::os::unix::net::SocketAddr> {
    use std::os::linux::net::SocketAddrExt;
    std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
}
