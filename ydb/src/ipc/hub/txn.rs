//! The owners of a path examine and apply a change before the datastore has it
//! (docs/transaction-design.md).
//!
//! For a change of a datastore that each peer writes, the hub gives each owner the list of
//! differences at its paths. It sends `check` to the owners that examine,
//! then `apply` to the owners that apply. An owner that writes has its priority as the key
//! of the order, and an owner that only removes has the opposite of it. The highest key is
//! first (docs/write-rule-design.md). When each owner answered `ok`, the datastore gets the
//! change. After an error, the owners that applied get `apply` again, with the list the
//! other way, in the opposite order.

use std::collections::HashMap;

use super::path::Seg as Pat;
use super::requests::MAX_TIMEOUT_MS;
use super::store::Entry;
use super::tags::content;
use super::*;
use crate::ipc::delta::{deltas, plain_deltas, Delta, DeltaOp};
use crate::ipc::message::Fault;
use crate::ipc::op::{Difference, DifferenceOp};
use crate::node::Node;
use crate::path::Path;
use crate::schema::SchemaSet;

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
    /// The place of the owner in the order of `apply`: the highest key is first.
    key: i64,
    checks: bool,
    /// The nodes that the paths of the registration match and that change: the path of
    /// each in the one form of the hub, and its content before and after the change, with
    /// its tags.
    changes: Vec<Difference>,
    /// The owner got `apply`.
    asked: bool,
    /// The number of the step in which the owner got `apply`.
    step: usize,
    /// The owner got `apply` and did not refuse it. After a failure it takes the change
    /// back.
    applied: bool,
    /// The connection of the owner ended.
    gone: bool,
}

struct Txn {
    /// The datastore that gets the change.
    datastore: String,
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
    /// The number of steps of `apply` that started.
    steps: usize,
    /// The requests without a reply: the id of each, and its owner in `takers`.
    waiting: HashMap<u64, usize>,
    /// Why the transaction fails.
    error: Option<Fault>,
    /// The tree after the change, for the write (docs/transaction-design.md).
    trial: Option<store::Trial>,
}

/// What [`Hub::txn_start`] did.
pub(super) enum Started {
    /// The owners are asked. The answer for the client comes later.
    Yes,
    /// No owner takes part. With a tree, the store can take it for the write.
    No(Option<store::Trial>),
}

/// An owner registration that can take part in a change: its paths as patterns.
struct Candidate {
    peer: String,
    reg: u64,
    priority: i64,
    checks: bool,
    paths: Vec<Vec<Pat>>,
}

/// A push that the hub did not take, because the owners applied a change.
#[derive(PartialEq)]
struct KeptPush {
    /// The datastore of that change. The hub asks for the data when it ends.
    busy: String,
    /// The datastore of the push: `busy`, or a candidate that commits to it.
    datastore: String,
    peer: String,
    /// The path of one entry of the push.
    path: Vec<String>,
}

/// The transaction in flight of each datastore.
#[derive(Default)]
pub(super) struct Txns {
    flights: HashMap<String, Txn>,
    /// The pushes that came during the change of a datastore. The hub asks for their data
    /// when the change ends (docs/owner-edit-design.md).
    kept_pushes: Vec<KeptPush>,
}

impl Txns {
    /// If the owners examine or apply a change of `datastore` now.
    pub(crate) fn busy(&self, datastore: &str) -> bool {
        self.flights.contains_key(datastore)
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        self.flights.values().map(|t| t.deadline).collect()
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

/// The entry of a message for one entry of the list of differences.
fn difference(d: Delta) -> Difference {
    Difference {
        op: match d.op {
            DeltaOp::Created => DifferenceOp::Created,
            DeltaOp::Modified => DifferenceOp::Modified,
            DeltaOp::Deleted => DifferenceOp::Deleted,
        },
        path: path::to_string(&d.path),
        old: d.old,
        new: d.new,
    }
}

/// The differences that take `changes` back, in the order of a list of differences: the
/// entries that delete first, a lower node before an upper node, then the other entries, an
/// upper node before a lower node.
fn taken_back(changes: &[Difference]) -> Vec<Difference> {
    let of = |op: DifferenceOp| changes.iter().filter(move |c| c.op == op);
    // The nodes that the change made go, the last one first. The nodes that the change
    // removed come again, the last one first: the change removed a lower node first.
    let mut back: Vec<Difference> = of(DifferenceOp::Created)
        .rev()
        .collect::<Vec<_>>()
        .into_iter()
        .chain(of(DifferenceOp::Deleted).rev())
        .chain(of(DifferenceOp::Modified))
        .map(Difference::back)
        .collect();
    let depth = |c: &Difference| path::parse_path(&c.path).map_or(0, |p| p.len());
    let last = back
        .iter()
        .take_while(|c| c.op == DifferenceOp::Deleted)
        .count();
    back[..last].sort_by_key(|c| std::cmp::Reverse(depth(c)));
    back
}

/// The request of `stage` to the owner `k`. To take a change back is an `apply` with the
/// differences the other way.
fn request(
    id: u64,
    hub: &str,
    stage: Stage,
    k: &Taker,
    datastore: &str,
    timeout_ms: u64,
) -> Message {
    let (reg, datastore) = (k.reg, datastore.to_owned());
    let changes = match stage {
        Stage::Check | Stage::Apply => k.changes.clone(),
        Stage::Revert => taken_back(&k.changes),
    };
    let op = match stage {
        Stage::Check => Operation::Check {
            reg,
            datastore,
            timeout_ms,
            changes,
        },
        Stage::Apply | Stage::Revert => Operation::Apply {
            reg,
            datastore,
            timeout_ms,
            changes,
            back: stage == Stage::Revert,
        },
    };
    Message::Request {
        id: Some(id),
        from: Some(hub.to_owned()),
        op,
    }
}

/// A node of an owner in the tree before a change and in the tree after it.
struct Pair<'n> {
    path: Vec<String>,
    old: Option<&'n Node>,
    new: Option<&'n Node>,
}

/// The differences from the tree `old` to the tree `new` at the nodes that `patterns`
/// match. Only a node at a path of `touched`, above one or below one can change
/// (docs/transaction-design.md). The entries of one pattern come in the order of the
/// paths of its nodes.
fn differences(
    schema: Option<&SchemaSet>,
    old: &Node,
    new: &Node,
    patterns: &[Vec<Pat>],
    touched: &[Path],
) -> Vec<Delta> {
    let mut found: Vec<Delta> = Vec::new();
    for pattern in patterns {
        // The nodes by the key of their levels. A pattern can match each entry of a large
        // list, so a node is compared only with the nodes of its key.
        let mut nodes: Vec<Pair> = Vec::new();
        let mut known: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
        for at in touched {
            let was = nodes::near(schema, old, pattern, at.segments());
            let now = nodes::near(schema, new, pattern, at.segments());
            let both = was
                .into_iter()
                .map(|n| (n, false))
                .chain(now.into_iter().map(|n| (n, true)));
            for ((levels, node), after) in both {
                let key = levels.iter().map(|level| path::bucket(level)).collect();
                let same = known.entry(key).or_default();
                let place = same
                    .iter()
                    .copied()
                    .find(|&n| path::same_path(&nodes[n].path, &levels));
                let n = place.unwrap_or_else(|| {
                    same.push(nodes.len());
                    nodes.push(Pair {
                        path: levels,
                        old: None,
                        new: None,
                    });
                    nodes.len() - 1
                });
                match after {
                    false => nodes[n].old = Some(node),
                    true => nodes[n].new = Some(node),
                }
            }
        }
        nodes.sort_by(|a, b| a.path.cmp(&b.path));
        for pair in nodes {
            let shown = schema.and_then(|s| canon::one_form(s, &pair.path));
            let shown = shown.unwrap_or(pair.path);
            let Ok(at) = Path::parse(&path::to_string(&shown)) else {
                continue;
            };
            // the value of a node with its tags: those of the schema, or those of the tree
            let value = |node: Option<&Node>| {
                let node = node?;
                let plain = super::config::value_of(node);
                match schema {
                    Some(s) => content(s, &at, &plain),
                    None => Some(store::with_tags(node, &plain)),
                }
            };
            let (was, now) = (value(pair.old), value(pair.new));
            if was == now {
                continue;
            }
            let list = match schema {
                Some(_) => deltas(&at, was.as_ref(), now.as_ref()),
                None => plain_deltas(&at, was.as_ref(), now.as_ref()),
            };
            // two paths of one registration can have the same node
            for d in list {
                if !found.iter().any(|f| f.path == d.path) {
                    found.push(d);
                }
            }
        }
    }
    found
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
    pub(super) fn no_txn_for(&self, datastore: &str) -> Result<(), Fault> {
        let target = self.target(datastore);
        let names = [Some(datastore), target.as_deref()];
        let busy = names.into_iter().flatten().find(|d| self.txns.busy(d));
        let refusal = busy.map(|d| format!("the owners apply a change of `{d}` now"));
        match refusal {
            Some(m) => Err((Code::InUse, m).into()),
            None => Ok(()),
        }
    }

    /// Tell the other owners at the paths `touched` a change of `peer` that the datastore
    /// has. `old` is the tree before the change. Each owner with a node that changed gets
    /// one `apply`. The answers change nothing (the module `facts`).
    pub(super) fn tell_fact(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        old: &Node,
        touched: &[Vec<String>],
        now: Instant,
    ) {
        let mut regs: Vec<&owner_regs::OwnerReg> = Vec::new();
        for p in touched {
            for c in self.owner_regs.takers(datastore, p) {
                let known = regs.iter().any(|r| r.peer == c.peer && r.reg == c.reg);
                if c.peer != peer && !known {
                    regs.push(c);
                }
            }
        }
        let store = self.stores.get(datastore).expect("known datastore");
        let (schema, new) = (store.schema(), store.tree());
        let at = |p: &Vec<String>| Path::parse(&path::to_string(p)).ok();
        let touched: Vec<Path> = touched.iter().filter_map(at).collect();
        let mut requests = Vec::new();
        for c in regs {
            let Some(&conn) = self.by_peer.get(&c.peer) else {
                continue;
            };
            let found = differences(schema, old, new, &c.paths, &touched);
            if found.is_empty() {
                continue;
            }
            let k = Taker {
                conn,
                reg: c.reg,
                key: 0,
                checks: false,
                changes: found.into_iter().map(difference).collect(),
                asked: true,
                step: 0,
                applied: true,
                gone: false,
            };
            requests.push(k);
        }
        let end = now + Duration::from_millis(self.cfg.txn_timeout_ms);
        for k in requests {
            let id = self.next_request_id();
            let (hub, ms) = (&self.cfg.hub_id, self.cfg.txn_timeout_ms);
            let m = request(id, hub, Stage::Apply, &k, datastore, ms);
            if m.to_bytes().len() > self.frame_limit(k.conn) {
                let reg = k.reg;
                log::warn!("ydb hub: a change is too large for registration {reg}");
                continue;
            }
            self.send(out, k.conn, &m, now);
            self.facts.add(id, k.conn, end);
        }
    }

    /// Start the transaction of `list`, which `peer` asks for. [`Started::Yes`]: the owners
    /// are asked, and the reply to `asks` comes later. [`Started::No`]: no owner takes part,
    /// and the caller changes the datastore.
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
    ) -> Result<Started, Fault> {
        // no owner of the datastore examines or applies: the store makes the change once
        let others = |c: &&owner_regs::OwnerReg| c.peer != peer;
        if !self.owner_regs.takers(datastore, &[]).iter().any(others) {
            return Ok(Started::No(None));
        }
        let named = |p: &[String]| self.owner_regs.takers(datastore, p).iter().any(others);
        let named = list.iter().any(|(_, p, _)| named(p));
        let before = matches!(then, After::Edit { before: true, .. });
        let store = self.stores.get_mut(datastore).expect("known datastore");
        let trial = match store.trial(list, before) {
            Ok(trial) => trial,
            // no owner is at a path of the request: the edit gives its error as always
            Err(_) if !named => return Ok(Started::No(None)),
            Err(e) => return Err(write::refused(e)),
        };
        // The owners at the paths that the change touched, without the peer of the change.
        // A delete of RFC 7950 §8.2 touches a path that no entry of the request names.
        let mut regs: Vec<Candidate> = Vec::new();
        for p in &trial.touched {
            for c in self.owner_regs.takers(datastore, p) {
                let known = regs.iter().any(|r| r.peer == c.peer && r.reg == c.reg);
                if c.peer != peer && !known {
                    regs.push(Candidate {
                        peer: c.peer.clone(),
                        reg: c.reg,
                        priority: c.priority,
                        checks: c.checks,
                        paths: c.paths.clone(),
                    });
                }
            }
        }
        if regs.is_empty() {
            return Ok(Started::No(Some(trial)));
        }
        let store = self.stores.get(datastore).expect("known datastore");
        // The store has the tree before the change, and `trial` has the tree after it.
        // Without a schema, a step of a path is a member of a mapping, and a path has one
        // form (docs/write-rule-design.md).
        let schema = store.schema();
        let (old, new) = (store.tree(), &trial.tree);
        let touched: Vec<Path> = trial
            .touched
            .iter()
            .filter_map(|p| Path::parse(&path::to_string(p)).ok())
            .collect();
        #[cfg(test)]
        let former = former::Contents::of(schema, old, new);
        let mut takers = Vec::new();
        for c in regs {
            let Some(&conn) = self.by_peer.get(&c.peer) else {
                continue;
            };
            let found = differences(schema, old, new, &c.paths, &touched);
            #[cfg(test)]
            former.same(&c.paths, &found);
            // an owner whose content stays takes no part
            if found.is_empty() {
                continue;
            }
            // the owner writes if a node of its paths is new or has another value
            let writes = found.iter().any(|d| d.op != DeltaOp::Deleted);
            // the entries that delete come first
            let mut found = found;
            found.sort_by_key(|d| d.op != DeltaOp::Deleted);
            let changes = found.into_iter().map(difference).collect();
            takers.push(Taker {
                conn,
                reg: c.reg,
                key: match writes {
                    true => c.priority,
                    false => c.priority.checked_neg().unwrap_or(i64::MAX),
                },
                checks: c.checks,
                changes,
                asked: false,
                step: 0,
                applied: false,
                gone: false,
            });
        }
        if takers.is_empty() {
            return Ok(Started::No(Some(trial)));
        }
        let limit = self.txn_time(asks.timeout_ms)?;
        // An owner cannot read a message that is larger than the largest message of its
        // connection. The id and the time of the real request are not longer than these.
        for k in &takers {
            let max = self.frame_limit(k.conn);
            let stages = [(Stage::Check, k.checks), (Stage::Apply, true)];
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
            datastore: datastore.to_owned(),
            client: asks,
            peer: peer.to_owned(),
            list: list.to_vec(),
            after: then,
            limit,
            deadline: now + limit,
            takers,
            stage: Stage::Check,
            steps: 0,
            waiting: HashMap::new(),
            error: None,
            trial: Some(trial),
        };
        for i in 0..t.takers.len() {
            if t.takers[i].checks {
                self.txn_ask(out, &mut t, datastore, i, Stage::Check, now);
            }
        }
        self.txn_go(out, datastore, t, now);
        Ok(Started::Yes)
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
        let id = self.next_request_id();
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
                self.refreshes.overtaken(datastore);
                self.txns.flights.insert(datastore.to_owned(), t);
                return;
            }
            match t.stage {
                Stage::Check => t.stage = Stage::Apply,
                Stage::Apply => {
                    let open = |k: &Taker| !k.asked && !k.gone;
                    let next = t.takers.iter().filter(|k| open(k)).map(|k| k.key);
                    let Some(key) = next.max() else {
                        return self.txn_write(out, datastore, t, now);
                    };
                    t.steps += 1;
                    for i in 0..t.takers.len() {
                        let k = &mut t.takers[i];
                        if open(k) && k.key == key {
                            (k.asked, k.applied, k.step) = (true, true, t.steps);
                            self.txn_ask(out, &mut t, datastore, i, Stage::Apply, now);
                        }
                    }
                }
                // the owners of the last step that is left take the change back
                Stage::Revert => {
                    let open = |k: &Taker| k.applied && !k.gone;
                    let next = t.takers.iter().filter(|k| open(k)).map(|k| k.step);
                    let Some(step) = next.max() else {
                        return self.txn_end_failed(out, t, now);
                    };
                    for i in 0..t.takers.len() {
                        let k = &mut t.takers[i];
                        if open(k) && k.step == step {
                            k.applied = false;
                            self.txn_ask(out, &mut t, datastore, i, Stage::Revert, now);
                        }
                    }
                }
            }
        }
    }

    /// Each owner answered `ok`: the datastore gets the change.
    fn txn_write(&mut self, out: &mut Vec<Out>, datastore: &str, mut t: Txn, now: Instant) {
        let before = matches!(t.after, After::Edit { before: true, .. });
        // the state below a path of the change stays with its owner
        let writer = match t.after {
            After::Edit { ignore, .. } => Some(owner_regs::Writer {
                peer: &t.peer,
                reg: None,
                ignore,
                fact: false,
            }),
            After::Commit { .. } => None,
        };
        let trial = t.trial.take();
        match self.apply(out, datastore, &t.list, writer, before, trial, now) {
            Ok(applied) => {
                match &t.after {
                    After::Edit { .. } if applied.changed => {
                        self.changed(out, datastore, applied.replay, now);
                    }
                    After::Edit { .. } => {}
                    After::Commit { candidate } => self.committed(out, candidate, now),
                }
                self.txn_close(out, &t, Ok(()), now);
            }
            // the store refuses now: each owner takes its change back
            Err(f) => self.txn_fail(out, datastore, t, f, now),
        }
    }

    /// The transaction fails with `fault`. The owners that did not answer give up their
    /// requests. The owners that applied take the change back, the last step first.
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
    fn txn_end_failed(&mut self, out: &mut Vec<Out>, mut t: Txn, now: Instant) {
        let lost = || (Code::Timeout, "an owner did not answer in time".to_owned()).into();
        let error: Fault = t.error.take().unwrap_or_else(lost);
        self.txn_close(out, &t, Err(error), now);
    }

    /// The transaction `t` ended: answer its client, and ask for the data of the pushes
    /// that came during it.
    fn txn_close(&mut self, out: &mut Vec<Out>, t: &Txn, r: Result<(), Fault>, now: Instant) {
        // the client can be gone: the transaction does not stop for that
        if self.conns.contains_key(&t.client.conn) {
            self.reply(out, t.client.conn, t.client.id, r.map(|_| None), now);
        }
        let all = std::mem::take(&mut self.txns.kept_pushes);
        let (ended, other) = all.into_iter().partition(|p| p.busy == t.datastore);
        self.txns.kept_pushes = other;
        for p in ended {
            self.refresh_pushed(out, &p.datastore, &p.peer, p.path, now);
        }
    }

    /// A push of `peer` at `paths` came while the owners apply a change that stops a
    /// change of `datastore`. Keep the paths for the end of that change.
    pub(super) fn keep_push(
        &mut self,
        datastore: &str,
        peer: &str,
        paths: impl Iterator<Item = Vec<String>>,
    ) {
        let target = self.target(datastore);
        let names = [Some(datastore), target.as_deref()];
        let busy = names.into_iter().flatten().find(|d| self.txns.busy(d));
        let Some(busy) = busy.map(str::to_owned) else {
            return;
        };
        for path in paths {
            let entry = KeptPush {
                busy: busy.clone(),
                datastore: datastore.to_owned(),
                peer: peer.to_owned(),
                path,
            };
            if !self.txns.kept_pushes.contains(&entry) {
                self.txns.kept_pushes.push(entry);
            }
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
                self.txn_end_failed(out, t, now);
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
                lost |= waited || !t.takers[i].asked;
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

/// The former way to make the differences: from all the content of the datastore as values
/// of a message. The tests of the hub compare its result with that of [`differences`], so
/// each test of a change checks that the two trees give the same entries.
#[cfg(test)]
pub(super) mod former {
    use super::*;
    use crate::ipc::delta::value_at;

    thread_local! {
        /// A test that measures the time of a change stops the comparison in its thread.
        pub(in crate::ipc::hub) static OFF: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    pub(super) struct Contents<'s> {
        schema: Option<&'s SchemaSet>,
        old: Value,
        new: Value,
    }

    impl<'s> Contents<'s> {
        pub(super) fn of(schema: Option<&'s SchemaSet>, old: &Node, new: &Node) -> Self {
            let all = |tree: &Node| {
                if OFF.with(std::cell::Cell::get) {
                    return Value::Map(Vec::new());
                }
                let plain = crate::ipc::hub::config::value_of(tree);
                match schema {
                    Some(_) => plain,
                    None => store::with_tags(tree, &plain),
                }
            };
            Contents {
                schema,
                old: all(old),
                new: all(new),
            }
        }

        fn differences(&self, patterns: &[Vec<Pat>]) -> Vec<Delta> {
            let schema = self.schema;
            let matched = |content: &Value, pattern: &[Pat]| match schema {
                Some(s) => nodes::matched(s, content, pattern),
                None => nodes::plain_matched(content, pattern),
            };
            let mut found: Vec<Delta> = Vec::new();
            for pattern in patterns {
                let mut nodes: Vec<Vec<String>> = Vec::new();
                let all = matched(&self.new, pattern);
                for node in all.into_iter().chain(matched(&self.old, pattern)) {
                    if !nodes.iter().any(|n| path::same_path(n, &node)) {
                        nodes.push(node);
                    }
                }
                for node in nodes {
                    let shown = schema.and_then(|s| canon::one_form(s, &node));
                    let shown = shown.unwrap_or(node);
                    let Ok(at) = Path::parse(&path::to_string(&shown)) else {
                        continue;
                    };
                    let tagged = |v: Option<&Value>| match schema {
                        Some(s) => v.and_then(|v| content(s, &at, v)),
                        None => v.cloned(),
                    };
                    let was = tagged(value_at(&self.old, &at));
                    let now = tagged(value_at(&self.new, &at));
                    if was == now {
                        continue;
                    }
                    let list = match schema {
                        Some(_) => deltas(&at, was.as_ref(), now.as_ref()),
                        None => plain_deltas(&at, was.as_ref(), now.as_ref()),
                    };
                    for d in list {
                        if !found.iter().any(|f| f.path == d.path) {
                            found.push(d);
                        }
                    }
                }
            }
            found
        }

        /// The entries of the two ways are the same. Their order can differ.
        pub(super) fn same(&self, patterns: &[Vec<Pat>], found: &[Delta]) {
            let sorted = |list: &[Delta]| {
                let mut all: Vec<String> = list.iter().map(|d| format!("{d:?}")).collect();
                all.sort();
                all
            };
            if OFF.with(std::cell::Cell::get) {
                return;
            }
            let want = self.differences(patterns);
            if self.schema.is_none() {
                // The former way does not find an entry of a list without a schema. The
                // tree has the keys of such a list in its tag.
                let found = sorted(found);
                let missing: Vec<String> = sorted(&want)
                    .into_iter()
                    .filter(|w| !found.contains(w))
                    .collect();
                assert!(missing.is_empty(), "the tree gives no {missing:?}");
                return;
            }
            assert_eq!(
                sorted(found),
                sorted(&want),
                "the two trees give other entries"
            );
        }
    }
}
