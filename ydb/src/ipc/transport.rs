//! Transport layer (docs/ipc-design.md, "Transport trait"): reliable, ordered
//! channels that carry whole messages, driven by one `mio::Poll`.
//!
//! A [`Channel`] sends and receives byte strings; what they mean is the
//! business of the layers above. The stream transports (Unix socket file,
//! abstract Unix socket, TCP) put a `u32` big-endian length in front of every
//! message ([`StreamChannel`]). A transport never reconnects: the session
//! layer opens a new channel.

use std::collections::VecDeque;
use std::io::{self, IoSlice, Read};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;

use mio::event::Source;

use super::addr::Address;
use crate::error::{Error, Result};

/// Largest accepted message (the same value as the protocol had before the
/// transport layer existed).
pub(crate) const DEFAULT_MAX_FRAME: usize = 64 * 1024 * 1024;

/// Most bytes queued on one channel before the peer is considered too slow.
/// Interim value: it has to hold at least one `DEFAULT_MAX_FRAME` message.
pub(crate) const DEFAULT_SEND_QUEUE: usize = 128 * 1024 * 1024;

/// Size limits of a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Largest message, in bytes, that is sent or accepted.
    pub max_frame: usize,
    /// Most bytes that may wait in the send queue.
    pub send_queue: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_frame: DEFAULT_MAX_FRAME,
            send_queue: DEFAULT_SEND_QUEUE,
        }
    }
}

/// What a transport knows about the other end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Remote {
    /// The canonical scheme of the transport (`unix`, `unix-abstract`, `tcp`).
    pub transport: &'static str,
    /// A printable address of the peer (`127.0.0.1:5000`, or `unix`).
    pub address: String,
    /// The peer's process id, user id and group id as the kernel recorded
    /// them when the connection was made (`SO_PEERCRED`): Unix sockets only.
    /// The peer cannot choose these values.
    pub credentials: Option<Credentials>,
}

/// Who is at the other end of a Unix socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}

/// Read `SO_PEERCRED` of a connected Unix socket.
pub(crate) fn peer_credentials(fd: &impl AsRawFd) -> io::Result<Credentials> {
    let mut c: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `c` and `len` are valid for the call, and `len` is the size of `c`.
    let r = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut c as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Credentials {
        pid: c.pid as u32,
        uid: c.uid,
        gid: c.gid,
    })
}

impl Remote {
    /// What the transport knows about the peer, as `name`/`value` pairs. The
    /// pairs differ by transport: a Unix socket gives the process, a TCP
    /// connection only the address.
    pub(crate) fn info(&self) -> Vec<(&'static str, String)> {
        let mut v = vec![("address", self.address.clone())];
        if let Some(c) = &self.credentials {
            v.push(("pid", c.pid.to_string()));
            v.push(("uid", c.uid.to_string()));
            v.push(("gid", c.gid.to_string()));
        }
        v
    }
}

/// The `Remote` of a Unix socket: credentials are filled in when the kernel
/// can tell them.
fn unix_remote(s: &impl AsRawFd, transport: &'static str) -> Remote {
    Remote {
        transport,
        address: "unix".into(),
        credentials: peer_credentials(s).ok(),
    }
}

/// Result of queueing one message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Queued {
    /// The message is in the send queue.
    Ok,
    /// The send queue is over its limit; the message was not queued.
    Full,
}

/// One connection that carries whole messages, reliably and in order.
pub(crate) trait Channel: Send {
    /// True for a byte stream (the transport adds length prefixes itself).
    #[allow(dead_code)] // part of the contract; the tests use it
    fn is_streamed(&self) -> bool;
    /// Largest message this channel sends or accepts.
    #[allow(dead_code)] // part of the contract; the tests use it
    fn max_message(&self) -> usize;
    /// The other end.
    fn remote(&self) -> &Remote;
    /// Queue one encoded message without blocking. The bytes are shared: the
    /// same `Arc` may sit in the queues of many channels. A message larger
    /// than [`Channel::max_message`] is an error.
    fn send(&mut self, msg: Arc<[u8]>) -> io::Result<Queued>;
    /// Bytes queued and not yet written.
    #[cfg_attr(not(test), allow(dead_code))]
    fn queued_bytes(&self) -> usize;
    /// Write as much of the queue as the OS takes; true when it is empty.
    fn flush(&mut self) -> io::Result<bool>;
    /// Read what is available and push every complete message into `out`.
    /// `Ok(false)` means the other side closed in order. Messages pushed
    /// before an error stay in `out`.
    fn receive(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<bool>;
    /// The handle to register with a `mio::Poll`.
    fn source(&mut self) -> &mut dyn Source;
}

/// A bound endpoint that accepts channels.
pub(crate) trait Listener: Send {
    /// The next waiting connection, or `None` when there is none.
    fn accept(&mut self) -> io::Result<Option<Box<dyn Channel>>>;
    /// The handle to register with a `mio::Poll`.
    fn source(&mut self) -> &mut dyn Source;
}

/// A way to open channels, chosen by the scheme of an address.
pub(crate) trait Transport: Sync {
    /// Canonical scheme name.
    #[allow(dead_code)] // part of the contract; the tests use it
    fn scheme(&self) -> &'static str;
    /// Start listening on `addr`.
    fn listen(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Listener>>;
    /// Open a channel to `addr`.
    fn connect(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Channel>>;
}

/// The transport that serves `addr`.
pub(crate) fn transport_for(addr: &Address) -> &'static dyn Transport {
    match addr {
        Address::Unix(_) => &UnixTransport {
            abstract_name: false,
        },
        Address::Abstract(_) => &UnixTransport {
            abstract_name: true,
        },
        Address::Tcp { .. } => &TcpTransport,
    }
}

/// Bytes in front of every message: a `u32` length and a `u16` flags field,
/// both big endian.
pub(crate) const HEADER_LEN: usize = 6;

/// Frame flags. None is defined yet: they are sent as 0 and a frame with any
/// bit set is refused (docs/ipc-design.md, "Transport trait").
pub(crate) const FLAGS_NONE: u16 = 0;

struct Item {
    header: [u8; HEADER_LEN],
    body: Arc<[u8]>,
    /// Bytes of `header` + `body` already written.
    written: usize,
}

impl Item {
    fn len(&self) -> usize {
        HEADER_LEN + self.body.len()
    }
}

/// A [`Channel`] over a byte stream: every message gets a header in front of
/// it: a `u32` big-endian length and a `u16` big-endian flags field.
pub(crate) struct StreamChannel<S> {
    stream: S,
    remote: Remote,
    limits: Limits,
    rbuf: Vec<u8>,
    queue: VecDeque<Item>,
    queued: usize,
}

/// The header of a message of `len` bytes.
fn header(len: usize) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..4].copy_from_slice(&(len as u32).to_be_bytes());
    h[4..].copy_from_slice(&FLAGS_NONE.to_be_bytes());
    h
}

/// Write the parts to a socket. A gone reader gives the error `EPIPE` and no `SIGPIPE`: a
/// C program that uses this library does not ignore the signal, as a Rust program does.
fn send_no_signal(socket: &impl AsRawFd, parts: [IoSlice<'_>; 2]) -> io::Result<usize> {
    // SAFETY: all zero is a valid `msghdr`.
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    // an `IoSlice` has the layout of an `iovec`; `sendmsg` only reads it
    m.msg_iov = parts.as_ptr() as *mut libc::iovec;
    m.msg_iovlen = parts.len() as _;
    // SAFETY: `m` and the slices that it names live for the call.
    let n = unsafe { libc::sendmsg(socket.as_raw_fd(), &m, libc::MSG_NOSIGNAL) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

impl<S> StreamChannel<S> {
    pub(crate) fn new(stream: S, remote: Remote, limits: Limits) -> Self {
        StreamChannel {
            stream,
            remote,
            limits,
            rbuf: Vec::new(),
            queue: VecDeque::new(),
            queued: 0,
        }
    }

    /// Cut the complete frames off the front of the read buffer.
    fn extract(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<()> {
        let mut pos = 0;
        let mut res = Ok(());
        loop {
            let rest = &self.rbuf[pos..];
            if rest.len() < 4 {
                break;
            }
            let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            // The length is checked as soon as it has arrived, before any body.
            if len > self.limits.max_frame {
                res = Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("frame of {len} bytes is too large"),
                ));
                break;
            }
            if rest.len() < HEADER_LEN {
                break;
            }
            let flags = u16::from_be_bytes([rest[4], rest[5]]);
            if flags != FLAGS_NONE {
                res = Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("frame with unknown flags {flags:#06x}"),
                ));
                break;
            }
            if rest.len() < HEADER_LEN + len {
                break;
            }
            out.push(rest[HEADER_LEN..HEADER_LEN + len].to_vec());
            pos += HEADER_LEN + len;
        }
        self.rbuf.drain(..pos);
        res
    }
}

impl<S: Read + AsRawFd + Source + Send> Channel for StreamChannel<S> {
    fn is_streamed(&self) -> bool {
        true
    }

    fn max_message(&self) -> usize {
        self.limits.max_frame
    }

    fn remote(&self) -> &Remote {
        &self.remote
    }

    fn send(&mut self, msg: Arc<[u8]>) -> io::Result<Queued> {
        if msg.len() > self.limits.max_frame {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "message of {} bytes is larger than {}",
                    msg.len(),
                    self.limits.max_frame
                ),
            ));
        }
        let n = HEADER_LEN + msg.len();
        if self.queued + n > self.limits.send_queue {
            return Ok(Queued::Full);
        }
        self.queue.push_back(Item {
            header: header(msg.len()),
            body: msg,
            written: 0,
        });
        self.queued += n;
        Ok(Queued::Ok)
    }

    fn queued_bytes(&self) -> usize {
        self.queued
    }

    fn flush(&mut self) -> io::Result<bool> {
        while let Some(item) = self.queue.front_mut() {
            let (a, b): (&[u8], &[u8]) = if item.written < HEADER_LEN {
                (&item.header[item.written..], &item.body[..])
            } else {
                (&item.body[item.written - HEADER_LEN..], &[])
            };
            match send_no_signal(&self.stream, [IoSlice::new(a), IoSlice::new(b)]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    item.written += n;
                    self.queued -= n;
                    if item.written >= item.len() {
                        self.queue.pop_front();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn receive(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<bool> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    self.rbuf.extend_from_slice(&chunk[..n]);
                    self.extract(out)?;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn source(&mut self) -> &mut dyn Source {
        &mut self.stream
    }
}

/// Unix sockets: a socket file (`unix`) or a Linux abstract name
/// (`unix-abstract`).
struct UnixTransport {
    abstract_name: bool,
}

struct UnixListener {
    scheme: &'static str,
    inner: mio::net::UnixListener,
    /// Socket file to remove when the listener goes away.
    unlink: Option<PathBuf>,
    limits: Limits,
}

impl Listener for UnixListener {
    fn accept(&mut self) -> io::Result<Option<Box<dyn Channel>>> {
        loop {
            match self.inner.accept() {
                Ok((s, _)) => {
                    let remote = unix_remote(&s, self.scheme);
                    return Ok(Some(Box::new(StreamChannel::new(s, remote, self.limits))));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn source(&mut self) -> &mut dyn Source {
        &mut self.inner
    }
}

impl Drop for UnixListener {
    fn drop(&mut self) {
        if let Some(p) = &self.unlink {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn abstract_addr(name: &str) -> io::Result<std::os::unix::net::SocketAddr> {
    use std::os::linux::net::SocketAddrExt;
    std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
}

impl Transport for UnixTransport {
    fn scheme(&self) -> &'static str {
        if self.abstract_name {
            "unix-abstract"
        } else {
            "unix"
        }
    }

    fn listen(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Listener>> {
        let (l, unlink) = match addr {
            Address::Unix(path) if !self.abstract_name => {
                if path.exists() {
                    // A live publisher answers; a stale socket file is removed.
                    if std::os::unix::net::UnixStream::connect(path).is_ok() {
                        return Err(Error::AlreadyConnected(format!(
                            "{} is in use",
                            path.display()
                        )));
                    }
                    let _ = std::fs::remove_file(path);
                }
                (
                    std::os::unix::net::UnixListener::bind(path)?,
                    Some(path.clone()),
                )
            }
            Address::Abstract(name) if self.abstract_name => (
                std::os::unix::net::UnixListener::bind_addr(&abstract_addr(name)?)?,
                None,
            ),
            _ => {
                return Err(Error::InvalidAddress(format!(
                    "{addr:?} for {}",
                    self.scheme()
                )))
            }
        };
        l.set_nonblocking(true)?;
        Ok(Box::new(UnixListener {
            scheme: self.scheme(),
            inner: mio::net::UnixListener::from_std(l),
            unlink,
            limits,
        }))
    }

    fn connect(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Channel>> {
        let s = match addr {
            Address::Unix(path) if !self.abstract_name => {
                std::os::unix::net::UnixStream::connect(path)?
            }
            Address::Abstract(name) if self.abstract_name => {
                std::os::unix::net::UnixStream::connect_addr(&abstract_addr(name)?)?
            }
            _ => {
                return Err(Error::InvalidAddress(format!(
                    "{addr:?} for {}",
                    self.scheme()
                )))
            }
        };
        s.set_nonblocking(true)?;
        let remote = unix_remote(&s, self.scheme());
        Ok(Box::new(StreamChannel::new(
            mio::net::UnixStream::from_std(s),
            remote,
            limits,
        )))
    }
}

/// TCP (`tcp://host:port`).
struct TcpTransport;

struct TcpListener {
    inner: mio::net::TcpListener,
    limits: Limits,
}

impl Listener for TcpListener {
    fn accept(&mut self) -> io::Result<Option<Box<dyn Channel>>> {
        loop {
            match self.inner.accept() {
                Ok((s, peer)) => {
                    let _ = s.set_nodelay(true);
                    let remote = Remote {
                        transport: "tcp",
                        address: peer.to_string(),
                        credentials: None,
                    };
                    return Ok(Some(Box::new(StreamChannel::new(s, remote, self.limits))));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn source(&mut self) -> &mut dyn Source {
        &mut self.inner
    }
}

impl Transport for TcpTransport {
    fn scheme(&self) -> &'static str {
        "tcp"
    }

    fn listen(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Listener>> {
        let Address::Tcp { host, port } = addr else {
            return Err(Error::InvalidAddress(format!("{addr:?} for tcp")));
        };
        let host = if host.is_empty() { "0.0.0.0" } else { host };
        let l = std::net::TcpListener::bind((host, *port))?;
        l.set_nonblocking(true)?;
        Ok(Box::new(TcpListener {
            inner: mio::net::TcpListener::from_std(l),
            limits,
        }))
    }

    fn connect(&self, addr: &Address, limits: Limits) -> Result<Box<dyn Channel>> {
        let Address::Tcp { host, port } = addr else {
            return Err(Error::InvalidAddress(format!("{addr:?} for tcp")));
        };
        let host = if host.is_empty() { "127.0.0.1" } else { host };
        let s = std::net::TcpStream::connect((host, *port))?;
        s.set_nodelay(true)?;
        s.set_nonblocking(true)?;
        let remote = Remote {
            transport: "tcp",
            address: s
                .peer_addr()
                .map(|a| a.to_string())
                .unwrap_or_else(|_| format!("{host}:{port}")),
            credentials: None,
        };
        Ok(Box::new(StreamChannel::new(
            mio::net::TcpStream::from_std(s),
            remote,
            limits,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mio::{Events, Interest, Poll, Token};
    use std::io::Write;
    use std::time::{Duration, Instant};

    fn pair(
        limits: Limits,
    ) -> (
        StreamChannel<mio::net::UnixStream>,
        StreamChannel<mio::net::UnixStream>,
    ) {
        let (a, b) = mio::net::UnixStream::pair().unwrap();
        let r = Remote::default();
        (
            StreamChannel::new(a, r.clone(), limits),
            StreamChannel::new(b, r, limits),
        )
    }

    fn receive_all(ch: &mut (impl Channel + ?Sized), want: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while out.len() < want {
            assert!(Instant::now() < deadline, "messages did not arrive");
            let _ = ch.receive(&mut out);
            std::thread::sleep(Duration::from_millis(1));
        }
        out
    }

    fn bytes(s: &str) -> Arc<[u8]> {
        s.as_bytes().into()
    }

    #[test]
    fn messages_arrive_whole_and_in_order() {
        let (mut a, mut b) = pair(Limits::default());
        assert!(a.is_streamed());
        for m in ["one", "two", "three"] {
            assert_eq!(a.send(bytes(m)).unwrap(), Queued::Ok);
        }
        assert_eq!(a.queued_bytes(), 3 * HEADER_LEN + 3 + 3 + 5);
        assert!(a.flush().unwrap());
        assert_eq!(a.queued_bytes(), 0);
        let got = receive_all(&mut b, 3);
        assert_eq!(
            got,
            vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        );
    }

    #[test]
    fn one_shared_message_can_sit_in_several_queues() {
        let (mut a, mut b) = pair(Limits::default());
        let (mut c, mut d) = pair(Limits::default());
        let m = bytes("shared");
        a.send(m.clone()).unwrap();
        c.send(m.clone()).unwrap();
        assert_eq!(Arc::strong_count(&m), 3);
        a.flush().unwrap();
        c.flush().unwrap();
        assert_eq!(receive_all(&mut b, 1), vec![b"shared".to_vec()]);
        assert_eq!(receive_all(&mut d, 1), vec![b"shared".to_vec()]);
    }

    #[test]
    fn a_message_larger_than_the_limit_is_an_error_and_is_not_queued() {
        let limits = Limits {
            max_frame: 8,
            send_queue: 1024,
        };
        let (mut a, _b) = pair(limits);
        assert_eq!(a.max_message(), 8);
        assert_eq!(a.send(bytes("12345678")).unwrap(), Queued::Ok);
        let e = a.send(bytes("123456789")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(a.queued_bytes(), 8 + HEADER_LEN);
    }

    #[test]
    fn a_full_send_queue_refuses_the_message_and_keeps_the_queue() {
        let limits = Limits {
            max_frame: 100,
            send_queue: 24,
        };
        let (mut a, _b) = pair(limits);
        assert_eq!(a.send(bytes("0123456789")).unwrap(), Queued::Ok); // 6 + 10 = 16 bytes
        assert_eq!(a.send(bytes("0123456789")).unwrap(), Queued::Full); // would be 32
        assert_eq!(a.queued_bytes(), 16);
        assert_eq!(a.send(bytes("01")).unwrap(), Queued::Ok); // 16 + 8 = 24, at the limit
        assert_eq!(a.send(bytes("0")).unwrap(), Queued::Full);
    }

    #[test]
    fn a_frame_longer_than_the_limit_is_refused_before_its_body_arrives() {
        let limits = Limits {
            max_frame: 16,
            send_queue: 1024,
        };
        let (mut raw, b) = mio::net::UnixStream::pair().unwrap();
        let mut b = StreamChannel::new(b, Remote::default(), limits);
        // Only the 4 length bytes arrive: 17 bytes announced.
        raw.write_all(&17u32.to_be_bytes()).unwrap();
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let e = loop {
            assert!(Instant::now() < deadline, "no error");
            match b.receive(&mut out) {
                Err(e) => break e,
                Ok(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(out.is_empty());
    }

    #[test]
    fn complete_frames_before_a_bad_one_are_delivered() {
        let limits = Limits {
            max_frame: 16,
            send_queue: 1024,
        };
        let (mut raw, b) = mio::net::UnixStream::pair().unwrap();
        let mut b = StreamChannel::new(b, Remote::default(), limits);
        raw.write_all(&header(2)).unwrap();
        raw.write_all(b"ok").unwrap();
        raw.write_all(&header(99)).unwrap();
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while b.receive(&mut out).is_ok() {
            assert!(Instant::now() < deadline, "no error");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(out, vec![b"ok".to_vec()]);
    }

    #[test]
    fn every_frame_starts_with_a_length_and_zero_flags() {
        let (a, mut raw) = mio::net::UnixStream::pair().unwrap();
        let mut ch = StreamChannel::new(a, Remote::default(), Limits::default());
        ch.send(bytes("abc")).unwrap();
        assert!(ch.flush().unwrap());
        let mut got = [0u8; HEADER_LEN + 3];
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut n = 0;
        while n < got.len() {
            assert!(Instant::now() < deadline, "frame did not arrive");
            match raw.read(&mut got[n..]) {
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(got, [0, 0, 0, 3, 0, 0, b'a', b'b', b'c']);
    }

    #[test]
    fn a_frame_with_flags_set_is_refused() {
        let (mut raw, b) = mio::net::UnixStream::pair().unwrap();
        let mut b = StreamChannel::new(b, Remote::default(), Limits::default());
        let mut h = header(2);
        h[4..].copy_from_slice(&1u16.to_be_bytes());
        raw.write_all(&h).unwrap();
        raw.write_all(b"ok").unwrap();
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let e = loop {
            assert!(Instant::now() < deadline, "no error");
            match b.receive(&mut out) {
                Err(e) => break e,
                Ok(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(
            out.is_empty(),
            "a frame with unknown flags is not delivered"
        );
    }

    #[test]
    fn a_closed_peer_is_reported_as_closed_after_the_last_message() {
        let (mut a, mut b) = pair(Limits::default());
        a.send(bytes("bye")).unwrap();
        a.flush().unwrap();
        drop(a);
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "close not seen");
            if !b.receive(&mut out).unwrap() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(out, vec![b"bye".to_vec()]);
    }

    #[test]
    fn a_slow_reader_makes_the_queue_wait_and_flush_resumes() {
        let (mut a, mut b) = pair(Limits::default());
        let big: Arc<[u8]> = vec![7u8; 4 * 1024 * 1024].into();
        a.send(big.clone()).unwrap();
        // The socket buffer cannot hold 4 MiB: flush stops with data left.
        assert!(!a.flush().unwrap());
        assert!(a.queued_bytes() > 0);
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while out.is_empty() {
            assert!(Instant::now() < deadline, "message did not arrive");
            let _ = b.receive(&mut out);
            let _ = a.flush().unwrap();
        }
        assert_eq!(out[0].len(), big.len());
        assert_eq!(a.queued_bytes(), 0);
    }

    fn temp_name(tag: &str) -> String {
        format!("ydb-test-{tag}-{}-{:?}", std::process::id(), Instant::now())
            .replace([' ', ':', '{', '}', '.'], "_")
    }

    /// Listen on `addr`, connect to it and accept: the client and server channels.
    fn connect_and_accept(addr: &Address) -> (Box<dyn Channel>, Box<dyn Channel>) {
        let t = transport_for(addr);
        let mut l = t.listen(addr, Limits::default()).unwrap();
        let client = t.connect(addr, Limits::default()).unwrap();
        let mut poll = Poll::new().unwrap();
        poll.registry()
            .register(l.source(), Token(1), Interest::READABLE)
            .unwrap();
        let mut events = Events::with_capacity(8);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "no connection accepted");
            poll.poll(&mut events, Some(Duration::from_millis(10)))
                .unwrap();
            if let Some(server) = l.accept().unwrap() {
                return (client, server);
            }
        }
    }

    /// Listen on `addr`, connect to it, send one message each way.
    fn round_trip(addr: &Address) {
        let (mut client, mut server) = connect_and_accept(addr);
        client.send(bytes("ping")).unwrap();
        client.flush().unwrap();
        assert_eq!(receive_all(&mut *server, 1), vec![b"ping".to_vec()]);
        server.send(bytes("pong")).unwrap();
        server.flush().unwrap();
        assert_eq!(receive_all(&mut *client, 1), vec![b"pong".to_vec()]);
    }

    fn me() -> Credentials {
        Credentials {
            pid: std::process::id(),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
        }
    }

    #[test]
    fn unix_channels_report_the_peer_process() {
        for addr in [
            Address::Unix(std::env::temp_dir().join(temp_name("cred"))),
            Address::Abstract(temp_name("cred-abs")),
        ] {
            let (client, server) = connect_and_accept(&addr);
            // Both ends are this process: the kernel's record is exact.
            assert_eq!(client.remote().credentials, Some(me()), "{addr:?}");
            assert_eq!(server.remote().credentials, Some(me()), "{addr:?}");
        }
    }

    #[test]
    fn credentials_name_another_process_that_connects() {
        let path = std::env::temp_dir().join(temp_name("cred-child"));
        let addr = Address::Unix(path.clone());
        let t = transport_for(&addr);
        let mut l = t.listen(&addr, Limits::default()).unwrap();
        let script = format!(
            "import socket,time;s=socket.socket(socket.AF_UNIX);s.connect({:?});time.sleep(2)",
            path.display().to_string()
        );
        let Ok(mut child) = std::process::Command::new("python3")
            .args(["-I", "-c", &script])
            .spawn()
        else {
            eprintln!("python3 is not available; skipping");
            return;
        };
        let mut poll = Poll::new().unwrap();
        poll.registry()
            .register(l.source(), Token(1), Interest::READABLE)
            .unwrap();
        let mut events = Events::with_capacity(8);
        let deadline = Instant::now() + Duration::from_secs(5);
        let server = loop {
            assert!(Instant::now() < deadline, "the child did not connect");
            poll.poll(&mut events, Some(Duration::from_millis(10)))
                .unwrap();
            if let Some(c) = l.accept().unwrap() {
                break c;
            }
        };
        let c = server.remote().credentials.expect("credentials");
        assert_eq!(c.pid, child.id());
        assert_ne!(c.pid, std::process::id());
        assert_eq!(c.uid, me().uid);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn what_the_transport_knows_differs_by_transport() {
        let unix = Address::Abstract(temp_name("info"));
        let (client, server) = connect_and_accept(&unix);
        assert_eq!(server.remote().transport, "unix-abstract");
        assert_eq!(client.remote().transport, "unix-abstract");
        let names: Vec<_> = server.remote().info().iter().map(|(k, _)| *k).collect();
        assert_eq!(names, ["address", "pid", "uid", "gid"]);
        let pid = server.remote().info()[1].1.clone();
        assert_eq!(pid, std::process::id().to_string());

        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let tcp = Address::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        let (_c, server) = connect_and_accept(&tcp);
        assert_eq!(server.remote().transport, "tcp");
        let names: Vec<_> = server.remote().info().iter().map(|(k, _)| *k).collect();
        assert_eq!(names, ["address"]);
    }

    #[test]
    fn tcp_channels_have_no_credentials() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let addr = Address::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        let (client, server) = connect_and_accept(&addr);
        assert_eq!(client.remote().credentials, None);
        assert_eq!(server.remote().credentials, None);
        assert!(!server.remote().address.is_empty());
    }

    #[test]
    fn peer_credentials_of_something_that_is_not_a_socket_is_an_error() {
        let f = std::fs::File::open("/dev/null").unwrap();
        let e = peer_credentials(&f).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOTSOCK));
        let (a, _b) = mio::net::UnixStream::pair().unwrap();
        assert_eq!(peer_credentials(&a).unwrap(), me());
    }

    #[test]
    fn unix_socket_file_transport_connects_and_removes_its_file() {
        let path = std::env::temp_dir().join(temp_name("file"));
        let addr = Address::Unix(path.clone());
        assert_eq!(transport_for(&addr).scheme(), "unix");
        round_trip(&addr);
        assert!(
            !path.exists(),
            "the socket file is removed with the listener"
        );
    }

    #[test]
    fn abstract_unix_socket_transport_connects() {
        let addr = Address::Abstract(temp_name("abs"));
        assert_eq!(transport_for(&addr).scheme(), "unix-abstract");
        round_trip(&addr);
    }

    #[test]
    fn tcp_transport_connects() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let addr = Address::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        assert_eq!(transport_for(&addr).scheme(), "tcp");
        round_trip(&addr);
    }

    #[test]
    fn a_socket_file_in_use_is_refused() {
        let path = std::env::temp_dir().join(temp_name("use"));
        let addr = Address::Unix(path);
        let t = transport_for(&addr);
        let _first = t.listen(&addr, Limits::default()).unwrap();
        assert!(matches!(
            t.listen(&addr, Limits::default()),
            Err(Error::AlreadyConnected(_))
        ));
    }

    #[test]
    fn a_stale_socket_file_is_replaced() {
        let path = std::env::temp_dir().join(temp_name("stale"));
        // Bind and drop a socket: the file stays, nobody listens.
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let addr = Address::Unix(path);
        assert!(transport_for(&addr)
            .listen(&addr, Limits::default())
            .is_ok());
    }

    #[test]
    fn connecting_to_nothing_and_a_mismatched_address_fail() {
        let none = Address::Abstract(temp_name("none"));
        assert!(transport_for(&none)
            .connect(&none, Limits::default())
            .is_err());
        // A port that was free a moment ago and has no listener now.
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let tcp = Address::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        assert!(transport_for(&tcp)
            .connect(&tcp, Limits::default())
            .is_err());
        // A transport refuses an address of another scheme.
        let unix = UnixTransport {
            abstract_name: false,
        };
        assert!(matches!(
            unix.listen(&none, Limits::default()),
            Err(Error::InvalidAddress(_))
        ));
        assert!(matches!(
            TcpTransport.connect(&none, Limits::default()),
            Err(Error::InvalidAddress(_))
        ));
    }

    #[test]
    fn listening_twice_on_one_tcp_port_fails() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let addr = Address::Tcp {
            host: "127.0.0.1".into(),
            port,
        };
        assert!(transport_for(&addr)
            .listen(&addr, Limits::default())
            .is_err());
    }
}
