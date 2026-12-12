//! The hub (docs/ipc-design.md, "The hub and its datastores").
//!
//! [`Hub`] is the logic only: it is told what happened (a connection opened,
//! a message arrived, time passed) and returns what to do ([`Out`]). It does
//! no I/O, so every rule is tested without sockets; [`server`] connects it to
//! the transport.

pub(crate) mod claims;
mod delivery;
mod ownership;
pub(crate) mod path;
mod read;
pub(crate) mod requests;
pub mod server;
pub(crate) mod store;
pub(crate) mod subs;
mod write;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::directory::Directory;
use super::handshake::{accept, Accepted};
use super::message::{Ack, Code, Message, OnLost, Op, Reply};
use super::session::{ErrorCode, Failure, HubConfig, Role, Session, HANDSHAKE_MAX_FRAME};
use super::transport::Remote;
use super::wire::{Limits, Value};
use claims::Claims;
use requests::{Pending, Refused, Requests, DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS};
use store::{Backend, ProviderStore};
use subs::{Sub, Subs};

/// How long a connection may stay silent before its `hello`.
pub(crate) const HELLO_WAIT: Duration = Duration::from_secs(5);

/// What the caller must do after telling the hub something.
#[derive(Debug)]
pub(crate) enum Out {
    /// Queue these bytes on the connection.
    Send(u64, Arc<[u8]>),
    /// Close the connection after sending what is queued. The hub has
    /// already forgotten it.
    Close(u64),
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
    claims: Claims,
    subs: Subs,
    stores: HashMap<String, Box<dyn Backend>>,
    reqs: Requests,
    limits: Limits,
}

fn error_reply(id: u64, response: bool, code: Code, msg: impl Into<String>) -> Message {
    let reply = Reply {
        id,
        response,
        result: Err((code, msg.into())),
    };
    if response {
        Message::Response {
            to: None,
            reply,
            stale: Vec::new(),
        }
    } else {
        Message::Ack(reply)
    }
}

impl Hub {
    /// A hub with the datastores of `cfg`. Only schemaless `provider` datastores exist so far.
    pub(crate) fn new(cfg: HubConfig) -> Result<Hub, String> {
        let mut stores = HashMap::new();
        for i in &cfg.datastores {
            if i.write_mode != "provider" {
                return Err(format!(
                    "datastore `{}`: write mode `{}` is not supported yet (only `provider`)",
                    i.name, i.write_mode
                ));
            }
            if let Some(s) = &i.schema {
                return Err(format!(
                    "datastore `{}`: schema `{s}` is not supported yet (only schemaless)",
                    i.name
                ));
            }
            let backend: Box<dyn Backend> = Box::new(ProviderStore::new(&i.name));
            if stores.insert(i.name.clone(), backend).is_some() {
                return Err(format!("datastore `{}` is defined twice", i.name));
            }
        }
        Ok(Hub {
            cfg,
            dir: Directory::new(),
            conns: HashMap::new(),
            by_peer: HashMap::new(),
            claims: Claims::default(),
            subs: Subs::default(),
            stores,
            reqs: Requests::default(),
            limits: Limits::default(),
        })
    }

    pub(crate) fn peers(&self) -> &Directory {
        &self.dir
    }

    pub(crate) fn claim_count(&self) -> usize {
        self.claims.len()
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

    fn send(&mut self, out: &mut Vec<Out>, conn: u64, msg: &Message, now: Instant) {
        self.send_bytes(out, conn, msg.to_bytes(), now);
    }

    fn send_bytes(&mut self, out: &mut Vec<Out>, conn: u64, bytes: Arc<[u8]>, now: Instant) {
        if let Some(Conn {
            state: State::Active { last_sent, .. },
            ..
        }) = self.conns.get_mut(&conn)
        {
            *last_sent = now;
        }
        out.push(Out::Send(conn, bytes));
    }

    fn peer_of(&self, conn: u64) -> Option<String> {
        match &self.conns.get(&conn)?.state {
            State::Active { peer, .. } => Some(peer.clone()),
            _ => None,
        }
    }

    /// One message arrived on `conn`.
    pub(crate) fn message(&mut self, conn: u64, bytes: &[u8], now: Instant) -> Vec<Out> {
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
                self.active_message(&mut out, conn, &peer, bytes, now);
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
        bytes: &[u8],
        now: Instant,
    ) {
        let Ok(text) = std::str::from_utf8(bytes) else {
            self.protocol_error(
                out,
                conn,
                ErrorCode::BadRequest,
                "the message is not UTF-8",
                now,
            );
            return;
        };
        let msg = match Message::from_text(text, &self.limits) {
            Ok(m) => m,
            Err(e) => {
                self.protocol_error(out, conn, e.code, &e.message, now);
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
            Message::Claim {
                id,
                datastore,
                path,
                priority,
                on_lost,
            } => {
                let r = self.claim(peer, &datastore, &path, priority, on_lost);
                self.ack(out, conn, id, r, now);
            }
            Message::Unclaim {
                id,
                datastore,
                path,
            } => {
                let r = self.unclaim(out, peer, &datastore, &path, now);
                self.ack(out, conn, id, r.map(|_| None), now);
            }
            Message::State {
                id,
                datastore,
                path,
                op,
                payload,
                ignore,
                ..
            } => {
                let r = self.write(out, peer, &datastore, &path, op, payload, ignore, now);
                self.ack(out, conn, id, r.map(|_| None), now);
            }
            Message::Event {
                id,
                datastore,
                path,
                payload,
                ..
            } => {
                let r = self.event(out, peer, &datastore, &path, payload, now);
                self.ack(out, conn, id, r.map(|_| None), now);
            }
            Message::Subscribe {
                id,
                datastore,
                path,
                initial,
            } => self.subscribe(out, conn, id, &datastore, &path, initial, now),
            Message::Unsubscribe { id, sub } => {
                let r = if self.subs.remove(conn, sub) {
                    Ok(None)
                } else {
                    Err((Code::BadRequest, format!("no subscription {sub}")))
                };
                self.ack(out, conn, id, r, now);
            }
            Message::Request {
                id,
                datastore,
                path,
                timeout_ms,
                payload,
                ..
            } => self.request(
                out, conn, peer, id, &datastore, &path, timeout_ms, payload, now,
            ),
            Message::Response { to, reply, .. } => self.response(out, conn, to, reply, now),
            Message::Get {
                id,
                datastore,
                path,
            } => self.get(out, conn, id, &datastore, &path, now),
            Message::Cancel { id, .. } => self.cancel(out, peer, id, now),
            Message::Peers { id, name } => self.list_peers(out, conn, id, name, now),
            Message::Stale { .. } | Message::Synced { .. } | Message::Ack(_) => self
                .protocol_error(
                    out,
                    conn,
                    ErrorCode::BadRequest,
                    "a message that only the hub sends",
                    now,
                ),
        }
    }

    /// Answer a message that had an `id`; one without an `id` gets nothing.
    fn ack(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: Option<u64>,
        r: Result<Option<Value>, (Code, String)>,
        now: Instant,
    ) {
        match (id, r) {
            (Some(id), r) => {
                let m = Message::Ack(Reply {
                    id,
                    response: false,
                    result: r,
                });
                self.send(out, conn, &m, now);
            }
            (None, Err((code, msg))) => {
                log::debug!(
                    "ydb hub: refusing a message without id: {} {msg}",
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
            Err((Code::BadRequest, format!("no datastore `{datastore}`")))
        }
    }

    /// A connection closed (or the transport failed).
    pub(crate) fn closed(&mut self, conn: u64, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(c) = self.conns.remove(&conn) else {
            return out;
        };
        let State::Active { peer, .. } = c.state else {
            return out;
        };
        self.by_peer.remove(&peer);
        self.dir.remove(&peer);
        self.subs.remove_conn(conn);
        // Requests it asked: the owner is told to stop.
        for p in self.reqs.remove_from(&peer) {
            let m = Message::Cancel {
                id: p.id,
                from: Some(peer.clone()),
            };
            self.send(&mut out, p.owner_conn, &m, now);
        }
        // Requests it owned: the requesters get `owner_lost`.
        for p in self.reqs.remove_owned_by(&peer) {
            let m = error_reply(p.id, true, Code::OwnerLost, "the owner was lost");
            self.send(&mut out, p.requester_conn, &m, now);
        }
        let claims = self.claims.remove_peer(&peer);
        self.released(&mut out, claims, now);
        out
    }

    /// Time passed: expire requests, silent peers and slow handshakes, and
    /// ping peers that have heard nothing for `heartbeat_ms`.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        for p in self.reqs.expired(now) {
            let m = error_reply(p.id, true, Code::Timeout, "no answer in time");
            self.send(&mut out, p.requester_conn, &m, now);
            let c = Message::Cancel {
                id: p.id,
                from: Some(p.from),
            };
            self.send(&mut out, p.owner_conn, &c, now);
        }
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
                self.peer_of(id)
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
        for p in self.reqs_deadlines() {
            wait = wait.min(p.saturating_duration_since(now));
        }
        wait.max(Duration::from_millis(1))
    }

    fn reqs_deadlines(&self) -> Vec<Instant> {
        self.reqs.deadlines()
    }

    #[cfg(test)]
    pub(crate) fn peer_id_of(&self, conn: u64) -> Option<String> {
        self.peer_of(conn)
    }
}

#[cfg(test)]
mod tests;
