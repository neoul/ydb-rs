//! The hub's I/O loop: one `mio::Poll` over the listeners and the channels,
//! feeding [`Hub`] and carrying out what it returns.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mio::{Events, Interest, Poll, Token};

use super::{Hub, Out};
use crate::error::Result;
use crate::ipc::addr::Address;
use crate::ipc::session::HubConfig;
use crate::ipc::transport::{self, Channel, Limits, Listener, Queued};

pub(crate) struct Server {
    poll: Poll,
    events: Events,
    hub: Hub,
    listeners: HashMap<Token, (String, Box<dyn Listener>)>,
    chans: HashMap<Token, (Box<dyn Channel>, bool)>,
    next: usize,
    limits: Limits,
}

impl Server {
    pub(crate) fn new(cfg: HubConfig) -> Result<Server> {
        let limits = Limits {
            max_frame: cfg.max_frame,
            send_queue: cfg.max_frame.saturating_mul(8),
        };
        let hub = Hub::new(cfg).map_err(crate::Error::InvalidValue)?;
        Ok(Server {
            poll: Poll::new()?,
            events: Events::with_capacity(256),
            hub,
            listeners: HashMap::new(),
            chans: HashMap::new(),
            next: 1,
            limits,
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
                        match chan.send(bytes) {
                            Ok(Queued::Ok) => {
                                if !self.flush(t) {
                                    dead.push(c);
                                }
                            }
                            Ok(Queued::Full) => {
                                log::warn!("ydb hub: closing connection {c}: it does not read");
                                dead.push(c);
                            }
                            Err(e) => log::warn!("ydb hub: not sending on connection {c}: {e}"),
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
