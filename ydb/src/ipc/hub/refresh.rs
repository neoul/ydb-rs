//! Fresh data from an owner: the hub sends the owner a `get` and puts the answer into the
//! datastore. A `get` of a peer starts it for the owners whose registrations have
//! `refresh_ms`, and the hub reads the datastore after it (docs/pull-read-design.md). A push
//! that the hub did not take starts it for the paths of the push
//! (docs/owner-edit-design.md).

use std::collections::HashMap;

use super::*;

/// A refresh that an owner did not answer yet.
struct Flight {
    owner: String,
    owner_conn: u64,
    reg: u64,
    datastore: String,
    path: Vec<String>,
    deadline: Instant,
    /// The interval of the owner registration.
    interval: Duration,
    /// The owners got a change of the datastore after this request. The answer can be from
    /// before the change, or it can have a change that fails.
    overtaken: bool,
    /// The request is for the data of a push that the hub did not take. No `get` of a peer
    /// asks again for it, so the hub does.
    pushed: bool,
}

/// A `get` that waits for refreshes.
struct Waiting {
    conn: u64,
    id: u64,
    datastore: String,
    path: Vec<String>,
    wanted: read::Wanted,
    deadline: Instant,
    /// The refreshes that did not end yet.
    left: Vec<u64>,
    /// The paths whose refresh failed.
    failed: Vec<Vec<String>>,
}

/// What a refresh asked for: the owner, its registration, the datastore and the path.
type Place = (String, u64, String, Vec<String>);

/// The refreshes in flight, the `get`s that wait for them, and when each refresh ended.
#[derive(Default)]
pub(crate) struct Refreshes {
    flights: HashMap<u64, Flight>,
    waiting: Vec<Waiting>,
    /// When the last refresh of a place ended, and the interval of the registration.
    ended: HashMap<Place, (Instant, Duration)>,
}

/// The path that a failed refresh at `refreshed` leaves without fresh data, in a `get`
/// at `read`: the deeper of the two (one is above the other).
fn deeper(refreshed: &[String], read: &[String]) -> Vec<String> {
    if path::starts_with(read, refreshed) {
        read.to_vec()
    } else {
        refreshed.to_vec()
    }
}

/// An owner registration to ask: the owner, its connection, the path to refresh and the interval.
struct Target {
    owner: String,
    owner_conn: u64,
    reg: u64,
    path: Vec<String>,
    interval: Duration,
    /// The hub has the first data of the registration.
    loaded: bool,
    /// The request is for the data of a push that the hub did not take.
    pushed: bool,
}

impl Refreshes {
    /// The owners of `datastore` get a change: the answers to the refreshes in flight are of
    /// no use.
    pub(super) fn overtaken(&mut self, datastore: &str) {
        let of = |f: &&mut Flight| f.datastore == datastore;
        for f in self.flights.values_mut().filter(of) {
            f.overtaken = true;
        }
    }

    pub(crate) fn has(&self, id: u64) -> bool {
        self.flights.contains_key(&id)
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        let f = self.flights.values().map(|f| f.deadline);
        f.chain(self.waiting.iter().map(|w| w.deadline)).collect()
    }

    /// The refresh in flight of the registration `reg` of `owner` at `path` or above it.
    fn in_flight(&self, owner: &str, reg: u64, datastore: &str, path: &[String]) -> Option<u64> {
        self.flights
            .iter()
            .find(|(_, f)| {
                f.owner == owner
                    && f.reg == reg
                    && f.datastore == datastore
                    && path::starts_with(path, &f.path)
            })
            .map(|(id, _)| *id)
    }

    /// A refresh of the registration `(owner, reg)` at `path` or above it ended less than
    /// `interval` ago.
    fn fresh(
        &self,
        (owner, reg): (&str, u64),
        datastore: &str,
        path: &[String],
        interval: Duration,
        now: Instant,
    ) -> bool {
        self.ended.iter().any(|((o, r, d, p), (at, _))| {
            o == owner
                && *r == reg
                && d == datastore
                && path::starts_with(path, p)
                && now.saturating_duration_since(*at) < interval
        })
    }
}

impl Hub {
    /// The owner registrations to ask for a `get` at `p`: each owner of `p`, and each owner
    /// with a path below it. Only an owner registration with `refresh_ms` that does not
    /// wait counts. An owner at or above `p` gets the path `p`. An owner below it gets the
    /// part of its path before the first pattern step.
    fn refresh_targets(&self, datastore: &str, p: &[String]) -> Vec<Target> {
        let min = self.cfg.refresh_min_ms;
        let mut owner_regs: Vec<(&owner_regs::OwnerReg, Vec<String>)> = Vec::new();
        for c in self.owner_regs.owners(datastore, p) {
            owner_regs.push((c, p.to_vec()));
        }
        for c in self.owner_regs.below(datastore, p) {
            for pattern in &c.paths {
                let prefix = path::literal_prefix(pattern);
                let at = match path::deeper(&prefix, p) {
                    true => prefix,
                    false if pattern.len() > p.len() && path::relevant(pattern, p) => p.to_vec(),
                    false => continue,
                };
                let known = |o: &(&owner_regs::OwnerReg, Vec<String>)| {
                    o.0.peer == c.peer && o.0.reg == c.reg && path::same_path(&o.1, &at)
                };
                if !owner_regs.iter().any(known) {
                    owner_regs.push((c, at));
                }
            }
        }
        owner_regs.retain(|(c, _)| !c.waits);
        owner_regs
            .into_iter()
            .filter_map(|(c, path)| {
                let ms = c.refresh_ms?;
                Some(Target {
                    owner: c.peer.clone(),
                    owner_conn: *self.by_peer.get(&c.peer)?,
                    reg: c.reg,
                    path,
                    interval: Duration::from_millis(ms.max(min)),
                    loaded: c.loaded_ms.is_some(),
                    pushed: false,
                })
            })
            .collect()
    }

    /// Ask the owners for fresh data for `get` `id`. False: nobody is asked, and the hub
    /// answers at once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ask_refresh(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        datastore: &str,
        (p, wanted): (&[String], read::Wanted),
        deadline: Instant,
        now: Instant,
    ) -> bool {
        let (mut left, mut failed) = (Vec::new(), Vec::new());
        // the peer that reads cannot answer while it waits for the reply
        let reader = self.peer_for(conn);
        let targets = self.refresh_targets(datastore, p);
        let busy = self.no_txn_for(datastore).is_err();
        for t in targets
            .into_iter()
            .filter(|t| Some(&t.owner) != reader.as_ref())
        {
            // The first `get` of the registration has no answer, or a bad one. Or the
            // owners apply a change, and it can fail: an owner can have a part of it now.
            if !t.loaded || busy {
                failed.push(deeper(&t.path, p));
                continue;
            }
            let r = &self.refreshes;
            let flight = match r.in_flight(&t.owner, t.reg, datastore, &t.path) {
                Some(f) => f,
                None if r.fresh((&t.owner, t.reg), datastore, &t.path, t.interval, now) => continue,
                None => self.start_refresh(out, t, datastore, deadline, now),
            };
            if !left.contains(&flight) {
                left.push(flight);
            }
        }
        if left.is_empty() && failed.is_empty() {
            return false;
        }
        let w = Waiting {
            conn,
            id,
            datastore: datastore.to_owned(),
            path: p.to_vec(),
            wanted,
            deadline,
            left,
            failed,
        };
        match w.left.is_empty() {
            true => self.answer_waiting(out, w, now),
            false => self.refreshes.waiting.push(w),
        }
        true
    }

    /// Ask `peer` for its data at `path` of `datastore`, where it made a push that the hub
    /// did not take. The answer goes into the datastore as that of a `get` at a read
    /// (docs/owner-edit-design.md).
    pub(super) fn refresh_pushed(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        peer: &str,
        path: Vec<String>,
        now: Instant,
    ) {
        let Some(&owner_conn) = self.by_peer.get(peer) else {
            return;
        };
        // the registration of the peer with the most exact path
        let active = |r: &&owner_regs::OwnerReg| r.datastore == datastore && !r.waits;
        let regs = self.owner_regs.of(peer).filter(active);
        let best = regs.filter_map(|r| Some((r.exact(&path)?, r.reg)));
        let Some((_, reg)) = best.max_by(|a, b| a.0.cmp(&b.0)) else {
            return;
        };
        let t = Target {
            owner: peer.to_owned(),
            owner_conn,
            reg,
            path,
            interval: Duration::ZERO,
            loaded: true,
            pushed: true,
        };
        let deadline = now + Duration::from_millis(self.cfg.txn_timeout_ms);
        self.start_refresh(out, t, datastore, deadline, now);
    }

    /// The answer for a push was of no use, because a new change came. Ask again: now, or
    /// when that change ends.
    fn push_again(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        peer: &str,
        path: Vec<String>,
        now: Instant,
    ) {
        match self.no_txn_for(datastore) {
            Ok(()) => self.refresh_pushed(out, datastore, peer, path, now),
            Err(_) => self.keep_push(datastore, peer, std::iter::once(path)),
        }
    }

    fn start_refresh(
        &mut self,
        out: &mut Vec<Out>,
        t: Target,
        datastore: &str,
        deadline: Instant,
        now: Instant,
    ) -> u64 {
        let id = self.next_request_id();
        let timeout_ms = deadline.saturating_duration_since(now).as_millis();
        let m = Message::Request {
            id: Some(id),
            from: Some(self.cfg.hub_id.clone()),
            op: Operation::OwnerGet {
                reg: t.reg,
                datastore: datastore.to_owned(),
                paths: vec![self.shown(datastore, &t.path)],
                timeout_ms: u64::try_from(timeout_ms).unwrap_or(u64::MAX),
                initial: false,
            },
        };
        self.send(out, t.owner_conn, &m, now);
        let flight = Flight {
            owner: t.owner,
            owner_conn: t.owner_conn,
            reg: t.reg,
            datastore: datastore.to_owned(),
            path: t.path,
            deadline,
            interval: t.interval,
            overtaken: false,
            pushed: t.pushed,
        };
        self.refreshes.flights.insert(id, flight);
        id
    }

    /// The owner answered the refresh `reply.id`: its data goes into the datastore.
    pub(super) fn refresh_answered(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        reply: Reply,
        now: Instant,
    ) {
        let f = &self.refreshes.flights[&reply.id];
        if f.owner_conn != conn {
            log::debug!("ydb hub: refresh {} answered by another peer", reply.id);
            return;
        }
        let from = load::Giver {
            conn,
            peer: f.owner.clone(),
            reg: f.reg,
            datastore: f.datastore.clone(),
        };
        let path = f.path.clone();
        let (overtaken, pushed) = (f.overtaken, f.pushed);
        let ok = match reply.result {
            // the next `get` asks again, without the interval
            Ok(_) if overtaken => {
                self.refresh_ended(out, reply.id, (false, None), now);
                if pushed {
                    self.push_again(out, &from.datastore, &from.peer, path, now);
                }
                return;
            }
            Ok(data) => match self.take_read(out, &from, &path, data, now) {
                Ok(warnings) => {
                    if !warnings.is_empty() {
                        self.tell_loaded(out, &from, Ok(warnings), now);
                    }
                    true
                }
                Err(e) => {
                    self.tell_loaded(out, &from, Err(e), now);
                    false
                }
            },
            Err((code, message)) => {
                log::info!("ydb hub: refresh {} failed: {code:?} {message}", reply.id);
                false
            }
        };
        self.refresh_ended(out, reply.id, (ok, Some(now)), now);
    }

    /// The refresh `id` ended. `ok`: the hub has the data. The interval starts at `from`.
    /// Answer each `get` that waited only for it.
    fn refresh_ended(
        &mut self,
        out: &mut Vec<Out>,
        id: u64,
        (ok, from): (bool, Option<Instant>),
        now: Instant,
    ) {
        let Some(f) = self.refreshes.flights.remove(&id) else {
            return;
        };
        // forget what its interval does not cover now
        self.refreshes
            .ended
            .retain(|_, (at, every)| now.saturating_duration_since(*at) < *every);
        if let Some(from) = from {
            let key = (f.owner.clone(), f.reg, f.datastore.clone(), f.path.clone());
            self.refreshes.ended.insert(key, (from, f.interval));
        }
        for w in &mut self.refreshes.waiting {
            if let Some(i) = w.left.iter().position(|l| *l == id) {
                w.left.remove(i);
                if !ok {
                    w.failed.push(deeper(&f.path, &w.path));
                }
            }
        }
        let (done, wait) = std::mem::take(&mut self.refreshes.waiting)
            .into_iter()
            .partition(|w| w.left.is_empty());
        self.refreshes.waiting = wait;
        for w in done {
            self.answer_waiting(out, w, now);
        }
    }

    fn answer_waiting(&mut self, out: &mut Vec<Out>, w: Waiting, now: Instant) {
        let mut paths: Vec<String> = w
            .failed
            .iter()
            .map(|p| self.shown(&w.datastore, p))
            .collect();
        paths.dedup();
        let at = (w.path.as_slice(), w.wanted);
        self.send_content(out, w.conn, w.id, &w.datastore, at, paths, now);
    }

    /// Time passed: end the refreshes and the `get`s whose time is over.
    pub(super) fn refresh_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        let late: Vec<u64> = self
            .refreshes
            .flights
            .iter()
            .filter(|(_, f)| f.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            let f = &self.refreshes.flights[&id];
            let c = cancel_of(id, &self.cfg.hub_id);
            let owner_conn = f.owner_conn;
            self.send(out, owner_conn, &c, now);
            self.refresh_ended(out, id, (false, Some(now)), now);
        }
        let (late, wait): (Vec<Waiting>, _) = std::mem::take(&mut self.refreshes.waiting)
            .into_iter()
            .partition(|w| w.deadline <= now);
        self.refreshes.waiting = wait;
        for mut w in late {
            for id in std::mem::take(&mut w.left) {
                if let Some(f) = self.refreshes.flights.get(&id) {
                    w.failed.push(deeper(&f.path, &w.path));
                }
            }
            self.answer_waiting(out, w, now);
        }
    }

    /// The connection `conn` of `peer` closed: its refreshes fail, and its `get`s wait no
    /// more.
    pub(super) fn refresh_peer_closed(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        now: Instant,
    ) {
        self.refreshes.waiting.retain(|w| w.conn != conn);
        self.refreshes.ended.retain(|(o, ..), _| o != peer);
        let gone: Vec<u64> = self
            .refreshes
            .flights
            .iter()
            .filter(|(_, f)| f.owner == peer)
            .map(|(id, _)| *id)
            .collect();
        for id in gone {
            self.refresh_ended(out, id, (false, Some(now)), now);
        }
    }
}
