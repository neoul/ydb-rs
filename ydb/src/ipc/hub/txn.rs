//! The owners of a path examine and apply a change before the datastore has it
//! (docs/transaction-design.md).
//!
//! For a change of a datastore that each peer writes, the hub gives each owner the content
//! of its path before and after the change. It sends `check` to the owners that examine,
//! then `apply` to the owners that apply, the highest priority first. When each owner
//! answered `ok`, the datastore gets the change. After an error, the owners that applied
//! get `apply` again, with the two contents the other way.

use std::collections::HashMap;

use super::path::Seg as Pat;
use super::requests::MAX_TIMEOUT_MS;
use super::store::Entry;
use super::tags::content;
use super::*;
use crate::ipc::delta::{remove_at, value_at};
use crate::ipc::message::Fault;
use crate::ipc::op::Content;
use crate::path::Path;

/// The request that a transaction answers.
#[derive(Clone, Copy)]
pub(super) struct Client {
    pub conn: u64,
    pub id: Option<u64>,
    /// The time that the request gives the owners.
    pub timeout_ms: Option<u64>,
}

/// What the hub does after the datastore has the change: nothing more for an `edit`, the
/// end of a `commit` for a candidate.
pub(super) enum After {
    Edit {
        before: bool,
        /// Drop a change of the data of another owner.
        ignore: bool,
    },
    Commit {
        candidate: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Check,
    Apply,
    Revert,
}

/// An owner that takes part in a transaction.
struct Taker {
    conn: u64,
    reg: u64,
    priority: i64,
    checks: bool,
    applies: bool,
    /// The nodes that the paths of the registration match and that change: the path of
    /// each in the one form of the hub, and its content before and after the change, with
    /// its tags.
    contents: Vec<Content>,
    /// The owner got `apply`.
    asked: bool,
    /// The owner got `apply` and did not refuse it. After a failure it takes the change
    /// back.
    applied: bool,
    /// The connection of the owner ended.
    gone: bool,
}

struct Txn {
    client: Client,
    /// The peer that asks for the change.
    peer: String,
    list: Vec<Entry>,
    after: After,
    /// The time for `check` and all `apply` requests, and once more to take a change back.
    limit: Duration,
    deadline: Instant,
    takers: Vec<Taker>,
    stage: Stage,
    /// The requests without a reply: the id of each, and its owner in `takers`.
    waiting: HashMap<u64, usize>,
    /// Why the transaction fails.
    error: Option<Fault>,
}

/// An owner registration with more than one path, or with a pattern
/// (docs/register-design.md). It is only for `check` and `apply`.
pub(super) struct PathsReg {
    pub peer: String,
    pub datastore: String,
    pub reg: u64,
    pub priority: i64,
    pub group: Option<String>,
    /// The peer is not the active peer of its group (docs/write-rule-design.md).
    pub waits: bool,
    pub calls: bool,
    pub checks: bool,
    pub applies: bool,
    pub paths: Vec<Vec<Pat>>,
    /// The paths as the owner wrote them.
    pub texts: Vec<String>,
}

/// How exact a path of a registration is, for a request at a path below it: a fixed step
/// comes before a pattern step, then the longer path (docs/register-design.md). The
/// greater value is the more exact one.
pub(super) type Exact = Vec<bool>;

/// How exact `pattern` is for `path`. `None` if the pattern does not match the path or a
/// path above it.
fn exact(pattern: &[Pat], path: &[String]) -> Option<Exact> {
    if pattern.len() > path.len() {
        return None;
    }
    let step = |(p, level): (&Pat, &String)| match p {
        Pat::Lit(l) => super::path::same(l, level).then_some(true),
        Pat::One => Some(false),
        Pat::Any => None,
    };
    pattern.iter().zip(path).map(step).collect()
}

/// An owner registration that can take part in a change: its paths as patterns.
struct Candidate {
    peer: String,
    group: Option<String>,
    reg: u64,
    priority: i64,
    checks: bool,
    applies: bool,
    paths: Vec<Vec<Pat>>,
}

/// The transaction in flight of each datastore, and the owner registrations with paths.
#[derive(Default)]
pub(super) struct Txns {
    flights: HashMap<String, Txn>,
    regs: Vec<PathsReg>,
}

impl Txns {
    /// If the owners examine or apply a change of `datastore` now.
    pub(crate) fn busy(&self, datastore: &str) -> bool {
        self.flights.contains_key(datastore)
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        self.flights.values().map(|t| t.deadline).collect()
    }

    pub(crate) fn add(&mut self, reg: PathsReg) {
        self.regs.push(reg);
    }

    /// The registration with paths that gets a `call` at `path`, and how exact its path is:
    /// the most exact one, then the highest `priority`, then the first one.
    pub(crate) fn caller(&self, datastore: &str, path: &[String]) -> Option<(Exact, &PathsReg)> {
        let mut best: Option<(Exact, &PathsReg)> = None;
        for r in self
            .regs
            .iter()
            .filter(|r| r.calls && !r.waits && r.datastore == datastore)
        {
            for e in r.paths.iter().filter_map(|p| exact(p, path)) {
                let better = best
                    .as_ref()
                    .is_none_or(|(b, old)| (&e, r.priority) > (b, old.priority));
                if better {
                    best = Some((e, r));
                }
            }
        }
        best
    }

    /// All registrations with paths.
    pub(crate) fn all(&self) -> impl Iterator<Item = &PathsReg> {
        self.regs.iter()
    }

    /// The registrations of `peer`.
    pub(crate) fn of_peer<'a>(&'a self, peer: &'a str) -> impl Iterator<Item = &'a PathsReg> {
        self.regs.iter().filter(move |r| r.peer == peer)
    }

    pub(crate) fn registered(&self, peer: &str, reg: u64) -> bool {
        self.regs.iter().any(|r| r.peer == peer && r.reg == reg)
    }

    /// End the registration `reg` of `peer`, and give it. `None` if there is none.
    pub(crate) fn unregister(&mut self, peer: &str, reg: u64) -> Option<PathsReg> {
        let i = self
            .regs
            .iter()
            .position(|r| r.peer == peer && r.reg == reg)?;
        Some(self.regs.remove(i))
    }

    /// End the registrations of `peer`, and give them.
    pub(crate) fn remove_peer(&mut self, peer: &str) -> Vec<PathsReg> {
        let (gone, kept) = std::mem::take(&mut self.regs)
            .into_iter()
            .partition(|r| r.peer == peer);
        self.regs = kept;
        gone
    }

    /// The registrations of `peer` with the group `group` do not wait from now on.
    pub(crate) fn start(&mut self, peer: &str, group: &str) {
        let of = |r: &&mut PathsReg| r.peer == peer && r.group.as_deref() == Some(group);
        for r in self.regs.iter_mut().filter(of) {
            r.waits = false;
        }
    }

    /// If `id` is a request of a transaction without a reply.
    pub(crate) fn has(&self, id: u64) -> bool {
        self.datastore_with(id).is_some()
    }

    fn datastore_with(&self, id: u64) -> Option<String> {
        let mut all = self.flights.iter();
        all.find(|(_, t)| t.waiting.contains_key(&id))
            .map(|(name, _)| name.clone())
    }
}

/// The request of `stage` to the owner `k`. To take a change back is an `apply` with the
/// two contents the other way.
fn request(
    id: u64,
    hub: &str,
    stage: Stage,
    k: &Taker,
    datastore: &str,
    timeout_ms: u64,
) -> Message {
    let (reg, datastore) = (k.reg, datastore.to_owned());
    let back = |c: &Content| Content {
        path: c.path.clone(),
        old: c.new.clone(),
        new: c.old.clone(),
    };
    let contents = match stage {
        Stage::Check | Stage::Apply => k.contents.clone(),
        Stage::Revert => k.contents.iter().map(back).collect(),
    };
    let op = match stage {
        Stage::Check => Operation::Check {
            reg,
            datastore,
            timeout_ms,
            contents,
        },
        Stage::Apply | Stage::Revert => Operation::Apply {
            reg,
            datastore,
            timeout_ms,
            contents,
        },
    };
    Message::Request {
        id: Some(id),
        from: Some(hub.to_owned()),
        op,
    }
}

impl Hub {
    /// The time that the owners have for a change: `timeout_ms` of the request, or the
    /// setting of the hub.
    pub(super) fn txn_time(&self, timeout_ms: Option<u64>) -> Result<Duration, Fault> {
        let ms = timeout_ms.unwrap_or(self.cfg.txn_timeout_ms);
        if !(1..=MAX_TIMEOUT_MS).contains(&ms) {
            let m = format!("`timeout_ms` must be 1..{MAX_TIMEOUT_MS}");
            return Err((Code::BadValue, m).into());
        }
        Ok(Duration::from_millis(ms))
    }

    /// Refuse a change of `datastore` while the owners examine or apply a change of it, or
    /// of the datastore that it commits to.
    pub(super) fn txn_free(&self, datastore: &str) -> Result<(), Fault> {
        let target = self.target(datastore);
        let names = [Some(datastore), target.as_deref()];
        let busy = names.into_iter().flatten().find(|d| self.txns.busy(d));
        let refusal = busy.map(|d| format!("the owners apply a change of `{d}` now"));
        match refusal {
            Some(m) => Err((Code::InUse, m).into()),
            None => Ok(()),
        }
    }

    /// Start the transaction of `list`, which `peer` asks for. `Ok(true)`: the owners are
    /// asked, and the reply to `asks` comes later. `Ok(false)`: no owner takes part, and
    /// the caller changes the datastore.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn txn_start(
        &mut self,
        out: &mut Vec<Out>,
        asks: Client,
        peer: &str,
        datastore: &str,
        list: &[Entry],
        then: After,
        now: Instant,
    ) -> Result<bool, Fault> {
        // the owners at the paths of the entries, without the peer of the change
        let mut regs: Vec<Candidate> = Vec::new();
        for (_, p, _) in list {
            for c in self.owner_regs.takers(datastore, p) {
                let known = regs.iter().any(|r| r.peer == c.peer && r.reg == c.reg);
                if c.peer != peer && !known {
                    regs.push(Candidate {
                        peer: c.peer.clone(),
                        group: c.group.clone(),
                        reg: c.reg,
                        priority: c.priority,
                        checks: c.checks,
                        applies: c.applies,
                        paths: vec![c.path.iter().cloned().map(Pat::Lit).collect()],
                    });
                }
            }
        }
        for c in &self.txns.regs {
            let near = |p: &Vec<String>| c.paths.iter().any(|pat| path::relevant(pat, p));
            let takes = c.datastore == datastore && c.peer != peer && !c.waits;
            if takes && list.iter().any(|e| near(&e.1)) {
                regs.push(Candidate {
                    peer: c.peer.clone(),
                    group: c.group.clone(),
                    reg: c.reg,
                    priority: c.priority,
                    checks: c.checks,
                    applies: c.applies,
                    paths: c.paths.clone(),
                });
            }
        }
        if regs.is_empty() {
            return Ok(false);
        }
        let before = matches!(then, After::Edit { before: true, .. });
        let store = self.stores.get_mut(datastore).expect("known datastore");
        let old = store.content();
        let new = store.trial(list, before).map_err(write::refused)?;
        let Some(schema) = store.schema() else {
            return Ok(false);
        };
        // each owner registration of the datastore: a node below a node of another owner
        // is not a part of that owner (docs/write-rule-design.md)
        type Owned<'a> = (&'a str, Option<&'a str>, Vec<Vec<Pat>>);
        let lit = |p: &[String]| p.iter().cloned().map(Pat::Lit).collect::<Vec<_>>();
        let fixed = self.owner_regs.all().filter(|r| r.datastore == datastore);
        let fixed = fixed.map(|r| (r.peer.as_str(), r.group.as_deref(), vec![lit(&r.path)]));
        let with_paths = self.txns.all().filter(|r| r.datastore == datastore);
        let with_paths = with_paths.map(|r| (r.peer.as_str(), r.group.as_deref(), r.paths.clone()));
        let owned: Vec<Owned> = fixed.chain(with_paths).collect();
        let mut takers = Vec::new();
        for c in regs {
            let Some(&conn) = self.by_peer.get(&c.peer) else {
                continue;
            };
            // each node that a path matches before or after the change
            let mut nodes: Vec<Vec<String>> = Vec::new();
            for pattern in &c.paths {
                let found = nodes::matched(schema, &new, pattern);
                let was = nodes::matched(schema, &old, pattern);
                for node in found.into_iter().chain(was) {
                    if !nodes.iter().any(|n| path::same_path(n, &node)) {
                        nodes.push(node);
                    }
                }
            }
            // the content without the parts of the more exact owners
            let mine =
                |o: &&Owned| o.0 == c.peer || (c.group.is_some() && o.1 == c.group.as_deref());
            let mut parts: Vec<Vec<String>> = Vec::new();
            for (_, _, patterns) in owned.iter().filter(|o| !mine(o)) {
                for pattern in patterns {
                    let found = nodes::matched(schema, &new, pattern);
                    let was = nodes::matched(schema, &old, pattern);
                    for part in found.into_iter().chain(was) {
                        if nodes.iter().any(|n| path::deeper(&part, n)) {
                            parts.push(part);
                        }
                    }
                }
            }
            let without = |content: &Value| {
                let mut content = content.clone();
                for part in &parts {
                    let shown = canon::one_form(schema, part).unwrap_or_else(|| part.clone());
                    if let Ok(at) = Path::parse(&path::to_string(&shown)) {
                        remove_at(&mut content, &at);
                    }
                }
                content
            };
            let cut = (!parts.is_empty()).then(|| (without(&old), without(&new)));
            let (old, new) = match &cut {
                Some((old, new)) => (old, new),
                None => (&old, &new),
            };
            let mut contents = Vec::new();
            for node in nodes {
                let shown = canon::one_form(schema, &node).unwrap_or(node);
                let Ok(at) = Path::parse(&path::to_string(&shown)) else {
                    continue;
                };
                let tagged = |v: Option<&Value>| v.and_then(|v| content(schema, &at, v));
                let (was, now) = (tagged(value_at(old, &at)), tagged(value_at(new, &at)));
                if was != now {
                    contents.push(Content {
                        path: path::to_string(&shown),
                        old: was,
                        new: now,
                    });
                }
            }
            // an owner whose content stays takes no part
            if contents.is_empty() {
                continue;
            }
            takers.push(Taker {
                conn,
                reg: c.reg,
                priority: c.priority,
                checks: c.checks,
                applies: c.applies,
                contents,
                asked: false,
                applied: false,
                gone: false,
            });
        }
        if takers.is_empty() {
            return Ok(false);
        }
        let limit = self.txn_time(asks.timeout_ms)?;
        // An owner cannot read a message that is larger than the largest message of its
        // connection. The id and the time of the real request are not longer than these.
        for k in &takers {
            let max = self.frame_limit(k.conn);
            let stages = [(Stage::Check, k.checks), (Stage::Apply, k.applies)];
            for (stage, _) in stages.into_iter().filter(|(_, on)| *on) {
                let hub = &self.cfg.hub_id;
                let m = request(u64::MAX, hub, stage, k, datastore, MAX_TIMEOUT_MS);
                if m.to_bytes().len() > max {
                    let m = "the change is larger than the largest message of an owner";
                    return Err((Code::BadValue, m.to_owned()).into());
                }
            }
        }
        let mut t = Txn {
            client: asks,
            peer: peer.to_owned(),
            list: list.to_vec(),
            after: then,
            limit,
            deadline: now + limit,
            takers,
            stage: Stage::Check,
            waiting: HashMap::new(),
            error: None,
        };
        for i in 0..t.takers.len() {
            if t.takers[i].checks {
                self.txn_ask(out, &mut t, datastore, i, Stage::Check, now);
            }
        }
        self.txn_go(out, datastore, t, now);
        Ok(true)
    }

    /// Send the request of `stage` to the owner `i` of `t`.
    fn txn_ask(
        &mut self,
        out: &mut Vec<Out>,
        t: &mut Txn,
        datastore: &str,
        i: usize,
        stage: Stage,
        now: Instant,
    ) {
        let id = self.refreshes.next_id();
        let left = t.deadline.saturating_duration_since(now).as_millis();
        let left = u64::try_from(left).unwrap_or(u64::MAX).max(1);
        let k = &t.takers[i];
        let m = request(id, &self.cfg.hub_id, stage, k, datastore, left);
        self.send(out, k.conn, &m, now);
        t.waiting.insert(id, i);
    }

    /// Go on with `t` after a change of its state. If a request has no reply, `t` waits.
    fn txn_go(&mut self, out: &mut Vec<Out>, datastore: &str, mut t: Txn, now: Instant) {
        loop {
            if !t.waiting.is_empty() {
                self.txns.flights.insert(datastore.to_owned(), t);
                return;
            }
            match t.stage {
                Stage::Check => t.stage = Stage::Apply,
                Stage::Apply => {
                    let open = |k: &Taker| k.applies && !k.asked && !k.gone;
                    let next = t.takers.iter().filter(|k| open(k)).map(|k| k.priority);
                    let Some(priority) = next.max() else {
                        return self.txn_finish(out, datastore, t, now);
                    };
                    for i in 0..t.takers.len() {
                        let k = &mut t.takers[i];
                        if open(k) && k.priority == priority {
                            (k.asked, k.applied) = (true, true);
                            self.txn_ask(out, &mut t, datastore, i, Stage::Apply, now);
                        }
                    }
                }
                Stage::Revert => return self.txn_end(out, t, now),
            }
        }
    }

    /// Each owner answered `ok`: the datastore gets the change.
    fn txn_finish(&mut self, out: &mut Vec<Out>, datastore: &str, t: Txn, now: Instant) {
        let before = matches!(t.after, After::Edit { before: true, .. });
        // the state below a path of the change stays with its owner
        let writer = match t.after {
            After::Edit { ignore, .. } => Some((t.peer.as_str(), ignore)),
            After::Commit { .. } => None,
        };
        match self.apply(out, datastore, &t.list, writer, before, now) {
            Ok(changed) => {
                match &t.after {
                    After::Edit { .. } if changed => self.changed(out, datastore, now),
                    After::Edit { .. } => {}
                    After::Commit { candidate } => self.committed(out, candidate, now),
                }
                // If another thread saves and its write fails, the request of this step
                // gets `storage_failed`. The step is a reply of an owner or a tick, so
                // name the request of the client.
                if let Some(id) = t.client.id {
                    self.asked = Some((t.client.conn, id));
                }
                self.txn_answer(out, &t, Ok(()), now);
            }
            // the store refuses now: each owner takes its change back
            Err(f) => self.txn_fail(out, datastore, t, f, now),
        }
    }

    /// The transaction fails with `fault`. The owners that did not answer give up their
    /// requests. The owners that applied take the change back, the lowest priority first.
    fn txn_fail(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        mut t: Txn,
        fault: Fault,
        now: Instant,
    ) {
        t.error.get_or_insert(fault);
        self.txn_cancel(out, &mut t, now);
        t.stage = Stage::Revert;
        t.deadline = now + t.limit;
        let mut back: Vec<usize> = (0..t.takers.len())
            .filter(|i| t.takers[*i].applied && !t.takers[*i].gone)
            .collect();
        back.sort_by_key(|i| t.takers[*i].priority);
        for i in back {
            self.txn_ask(out, &mut t, datastore, i, Stage::Revert, now);
        }
        self.txn_go(out, datastore, t, now);
    }

    /// Send `cancel` for each request of `t` without a reply.
    fn txn_cancel(&mut self, out: &mut Vec<Out>, t: &mut Txn, now: Instant) {
        let mut late: Vec<(u64, usize)> = t.waiting.drain().collect();
        late.sort();
        for (id, i) in late {
            let c = cancel_of(id, &self.cfg.hub_id);
            self.send(out, t.takers[i].conn, &c, now);
        }
    }

    /// The end of a transaction that failed: the client gets the first error.
    fn txn_end(&mut self, out: &mut Vec<Out>, mut t: Txn, now: Instant) {
        let lost = || (Code::Timeout, "an owner did not answer in time".to_owned()).into();
        let error = t.error.take().unwrap_or_else(lost);
        self.txn_answer(out, &t, Err(error), now);
    }

    fn txn_answer(&mut self, out: &mut Vec<Out>, t: &Txn, r: Result<(), Fault>, now: Instant) {
        // the client can be gone: the transaction does not stop for that
        if self.conns.contains_key(&t.client.conn) {
            self.reply(out, t.client.conn, t.client.id, r.map(|_| None), now);
        }
    }

    /// The reply of an owner to the request `id` of a transaction.
    pub(super) fn txn_reply(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        result: Result<(), Fault>,
        now: Instant,
    ) {
        let Some(datastore) = self.txns.datastore_with(id) else {
            return;
        };
        let Some(mut t) = self.txns.flights.remove(&datastore) else {
            return;
        };
        let i = t.waiting[&id];
        if t.takers[i].conn != conn {
            log::debug!("ydb hub: request {id} of a transaction answered by another peer");
            self.txns.flights.insert(datastore, t);
            return;
        }
        t.waiting.remove(&id);
        match (t.stage, result) {
            (Stage::Revert, r) => {
                if let Err(f) = r {
                    let m = &f.message;
                    log::warn!("ydb hub: an owner did not take a change back: {m}");
                }
                self.txn_go(out, &datastore, t, now);
            }
            (_, Ok(())) => self.txn_go(out, &datastore, t, now),
            (stage, Err(f)) => {
                // an owner that refused an `apply` changed nothing
                if stage == Stage::Apply {
                    t.takers[i].applied = false;
                }
                self.txn_fail(out, &datastore, t, f, now);
            }
        }
    }

    /// Time passed: the transactions whose time is over fail with `timeout`.
    pub(super) fn txn_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        let flights = self.txns.flights.iter();
        let late = flights.filter(|(_, t)| t.deadline <= now);
        let late: Vec<String> = late.map(|(name, _)| name.clone()).collect();
        for datastore in late {
            let Some(mut t) = self.txns.flights.remove(&datastore) else {
                continue;
            };
            if t.stage == Stage::Revert {
                self.txn_cancel(out, &mut t, now);
                self.txn_end(out, t, now);
            } else {
                let m = "an owner did not answer in time".to_owned();
                self.txn_fail(out, &datastore, t, (Code::Timeout, m).into(), now);
            }
        }
    }

    /// The connection `conn` closed. A transaction that waits for it, or that has an
    /// `apply` for it, fails with `owner_lost`.
    pub(super) fn txn_peer_closed(&mut self, out: &mut Vec<Out>, conn: u64, now: Instant) {
        let names: Vec<String> = self.txns.flights.keys().cloned().collect();
        for datastore in names {
            let Some(mut t) = self.txns.flights.remove(&datastore) else {
                continue;
            };
            let mut lost = false;
            for i in 0..t.takers.len() {
                if t.takers[i].conn != conn || t.takers[i].gone {
                    continue;
                }
                t.takers[i].gone = true;
                let asked = t.waiting.len();
                t.waiting.retain(|_, taker| *taker != i);
                let waited = t.waiting.len() < asked;
                lost |= waited || (t.takers[i].applies && !t.takers[i].asked);
            }
            if lost && t.stage != Stage::Revert {
                let m = "an owner of the change was lost".to_owned();
                self.txn_fail(out, &datastore, t, (Code::OwnerLost, m).into(), now);
            } else {
                self.txn_go(out, &datastore, t, now);
            }
        }
    }
}
