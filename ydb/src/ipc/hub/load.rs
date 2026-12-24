//! The data of an owner at a connection (docs/owner-load-design.md): the hub asks an owner
//! registration with `load` for all its data, and the answer replaces the data of the
//! datastore at the paths of the registration.

use std::collections::HashMap;

use super::store::Entry;
use super::*;
use crate::ipc::delta::inside;
use crate::ipc::op::EditKind;
use crate::path::Path;

/// A `load` that an owner did not answer yet.
struct Flight {
    conn: u64,
    peer: String,
    reg: u64,
    datastore: String,
    deadline: Instant,
}

/// The loads in flight, by the id of the request.
#[derive(Default)]
pub(crate) struct Loads {
    flights: HashMap<u64, Flight>,
    /// The `apply` requests that tell another owner the change of a load: the connection
    /// of each and the end of its time. The answer changes nothing.
    told: HashMap<u64, (u64, Instant)>,
}

impl Loads {
    pub(crate) fn has(&self, id: u64) -> bool {
        self.flights.contains_key(&id) || self.told.contains_key(&id)
    }

    /// If a load of `datastore` has no answer.
    pub(crate) fn waits_for(&self, datastore: &str) -> bool {
        self.flights.values().any(|f| f.datastore == datastore)
    }

    /// If the registration `reg` of the connection `conn` has a load without an answer.
    pub(crate) fn asked(&self, conn: u64, reg: u64) -> bool {
        self.flights
            .values()
            .any(|f| f.conn == conn && f.reg == reg)
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        let told = self.told.values().map(|t| t.1);
        self.flights
            .values()
            .map(|f| f.deadline)
            .chain(told)
            .collect()
    }
}

/// The entries that make `old` into `new`, the contents at `at` with their tags: what goes,
/// and what is written. An entry is the lowest node that differs. A leaf-list and a list
/// whose order is data are one node each.
fn differing(
    at: &Path,
    old: &Value,
    new: &Value,
    removed: &mut Vec<Entry>,
    written: &mut Vec<Entry>,
) {
    if old == new {
        return;
    }
    let place = |at: &Path| path::parse_path(&at.to_slash()).unwrap_or_default();
    let leaf = |v: &Value| matches!(v, Value::Scalar(_));
    let parts = |v| inside(v).filter(|_| !leaf_list(v));
    let Some((was, now)) = parts(old).zip(parts(new)) else {
        // the new value of a leaf is one change. Another node goes first.
        let kind = match leaf(old) && leaf(new) {
            true => EditKind::Merge,
            false => EditKind::Replace,
        };
        written.push((kind, place(at), Some(new.clone())));
        return;
    };
    // a list can have many entries, so the two are compared by a table of their places
    let mut before: HashMap<String, &Value> = HashMap::new();
    for (seg, value) in &was {
        before.insert(at.join(seg.clone()).to_slash(), value);
    }
    for (seg, value) in now {
        let at = at.join(seg);
        match before.remove(&at.to_slash()) {
            Some(had) => differing(&at, had, value, removed, written),
            None => written.push((EditKind::Merge, place(&at), Some(value.clone()))),
        }
    }
    for (seg, _) in was {
        let at = at.join(seg);
        if before.contains_key(&at.to_slash()) {
            removed.push((EditKind::Remove, place(&at), None));
        }
    }
}

/// If `value` has the tag of a leaf-list.
fn leaf_list(value: &Value) -> bool {
    matches!(value, Value::Tagged(tag, _) if tag.ends_with("leaf-list"))
}

impl Hub {
    /// Ask the owner registration `reg` of `peer` for its data of now.
    pub(super) fn ask_load(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        reg: u64,
        now: Instant,
    ) {
        let Some(owner_reg) = self.owner_regs.registered(peer, reg) else {
            return;
        };
        let datastore = owner_reg.datastore.clone();
        let paths = owner_reg.texts.clone();
        let id = self.refreshes.next_id();
        let timeout_ms = self.cfg.txn_timeout_ms;
        let m = Message::Request {
            id: Some(id),
            from: Some(self.cfg.hub_id.clone()),
            op: Operation::Load {
                reg: Some(reg),
                datastore: datastore.clone(),
                paths,
                timeout_ms,
            },
        };
        self.send(out, conn, &m, now);
        let flight = Flight {
            conn,
            peer: peer.to_owned(),
            reg,
            datastore,
            deadline: now + Duration::from_millis(timeout_ms),
        };
        self.loads.flights.insert(id, flight);
    }

    /// The owner answered the load `reply.id`.
    pub(super) fn load_answered(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        reply: Reply,
        now: Instant,
    ) {
        if let Some(&(owner, _)) = self.loads.told.get(&reply.id) {
            if owner != conn {
                return;
            }
            self.loads.told.remove(&reply.id);
            // the change is a fact: an error of the owner changes nothing
            if let Err((code, message)) = &reply.result {
                log::warn!("ydb hub: an owner refused the change of a load: {code:?} {message}");
            }
            return;
        }
        if self.loads.flights[&reply.id].conn != conn {
            log::debug!("ydb hub: load {} answered by another peer", reply.id);
            return;
        }
        let f = self.loads.flights.remove(&reply.id).expect("checked");
        let result = reply
            .result
            .and_then(|data| self.take_load(out, &f, data, now));
        self.tell_loaded(out, &f, result, now);
    }

    /// Tell the owner what the hub did with its answer to a load.
    fn tell_loaded(
        &mut self,
        out: &mut Vec<Out>,
        f: &Flight,
        result: Result<Vec<String>, (Code, String)>,
        now: Instant,
    ) {
        let (error, warnings) = match result {
            Ok(warnings) => (None, warnings),
            Err(e) => (Some(e), Vec::new()),
        };
        for w in &warnings {
            log::warn!("ydb hub: load of {} in `{}`: {w}", f.peer, f.datastore);
        }
        if let Some((code, message)) = &error {
            let (peer, datastore) = (&f.peer, &f.datastore);
            log::warn!("ydb hub: load of {peer} in `{datastore}` failed: {code:?} {message}");
        }
        let notice = Notice::Loaded {
            datastore: f.datastore.clone(),
            error,
            warnings,
        };
        let reg = f.reg;
        self.send(out, f.conn, &Message::Notify { reg, notice }, now);
    }

    /// Put `data`, one tree from the root, into the datastore at the paths of the
    /// registration of `f`. The data of the datastore at these paths that `data` does not
    /// have goes away. The check is the small one: the names, the types and the keys. The
    /// result has the errors of the check of the whole datastore after it, as warnings.
    fn take_load(
        &mut self,
        out: &mut Vec<Out>,
        f: &Flight,
        data: Option<Value>,
        now: Instant,
    ) -> Result<Vec<String>, (Code, String)> {
        let gone = || (Code::BadValue, format!("no registration {}", f.reg));
        let owner_reg = self
            .owner_regs
            .registered(&f.peer, f.reg)
            .ok_or_else(gone)?;
        let patterns = owner_reg.paths.clone();
        let store = self.stores.get_mut(&f.datastore).ok_or_else(gone)?;
        // A second store makes the tree of the data, and it checks the data as an edit.
        let mut given = store.empty();
        if let Some(data) = data {
            let all = [(EditKind::Merge, Vec::new(), Some(data))];
            let merged = given.edit_owned(&all, None, false);
            merged.map_err(|e| {
                let fault = write::refused(e);
                (fault.code, fault.message)
            })?;
        }
        let schema = store.schema_shared();
        let found = |tree: &crate::Node| -> Vec<Vec<String>> {
            let at = |p: &Vec<path::Seg>| nodes::near(schema.as_deref(), tree, p, &[]);
            let levels = patterns.iter().flat_map(at).map(|(levels, _)| levels);
            levels.collect()
        };
        let new = found(given.tree());
        let old = found(store.tree());
        let mut list: Vec<Entry> = Vec::new();
        for levels in old.into_iter().filter(|o| !new.contains(o)) {
            list.push((EditKind::Remove, levels, None));
        }
        let mut written: Vec<Entry> = Vec::new();
        for levels in new {
            // The two contents have the tags of the lists: they tell the entries, and a
            // subscriber that keeps the data makes its lists from them.
            let value = given.get(&levels).map(|v| given.tagged(&levels, &v));
            let had = store.get(&levels).map(|v| store.tagged(&levels, &v));
            match (had, value, Path::parse(&path::to_string(&levels))) {
                // a node with a mark `stale` is written again: that ends the mark
                (Some(had), Some(value), Ok(at)) if store.stale_marks(&levels).is_empty() => {
                    differing(&at, &had, &value, &mut list, &mut written);
                }
                (_, value, _) => written.push((EditKind::Replace, levels, value)),
            }
        }
        list.append(&mut written);
        // the data of another owner stays
        let open = schema.is_none();
        let zones = self.owner_regs.zones(&f.peer, &f.datastore, open, false);
        let config = |p: &[String]| {
            let part = schema.as_deref().map(|s| config::part(s, p));
            part == Some(config::Part::Config)
        };
        list.retain(|e| config(&e.1) || zones.zone(&e.1) != owner_regs::Zone::Foreign);
        // the tree before the change, if another owner applies a change at these paths
        let touched: Vec<Vec<String>> = list.iter().map(|e| e.1.clone()).collect();
        let applier = |c: &&owner_regs::OwnerReg| c.peer != f.peer;
        let takers = |p: &Vec<String>| self.owner_regs.takers(&f.datastore, p);
        let others = touched.iter().any(|p| takers(p).iter().any(applier));
        let old = others.then(|| store.tree().clone());
        store.syntax_only(true);
        let writer = Some((f.peer.as_str(), true));
        let applied = self.apply(out, &f.datastore, &list, writer, false, None, now);
        let store = self.stores.get_mut(&f.datastore).expect("known datastore");
        store.syntax_only(false);
        let warnings = match store.validate() {
            Ok(()) => Vec::new(),
            Err(e) => vec![write::refused(e).message],
        };
        let applied = applied.map_err(|fault| (fault.code, fault.message))?;
        self.owner_regs.set_loaded(&f.peer, f.reg);
        self.restore_later(&f.datastore, now);
        if applied.changed {
            self.candidate_follows(out, &f.datastore, applied.replay, now);
        }
        if let Some(old) = old.filter(|_| applied.changed) {
            let end = now + Duration::from_millis(self.cfg.txn_timeout_ms);
            for (id, conn) in self.tell_fact(out, &f.peer, &f.datastore, &old, &touched, now) {
                self.loads.told.insert(id, (conn, end));
            }
        }
        Ok(warnings)
    }

    /// Refuse a change of `list` by `peer` at the path of an owner registration that did
    /// not give its first load: the hub does not have the data of that owner.
    pub(super) fn loaded_for(
        &self,
        peer: &str,
        datastore: &str,
        list: &[Entry],
    ) -> Result<(), Fault> {
        for e in list {
            let at = || self.shown(datastore, &e.1);
            if let Some(name) = self.away_at(datastore, &e.1) {
                let m = format!("the owner `{name}` at `{}` is lost", at());
                return Err((Code::OwnerLost, m).into());
            }
            if self.owner_regs.not_loaded(peer, datastore, &e.1) {
                let m = format!("the owner at `{}` did not give its data", at());
                return Err((Code::OwnerLost, m).into());
            }
        }
        Ok(())
    }

    /// Time passed: end the loads whose time is over.
    pub(super) fn load_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        let late = |(id, f): (&u64, &Flight)| (f.deadline <= now).then_some(*id);
        let late: Vec<u64> = self.loads.flights.iter().filter_map(late).collect();
        for id in late {
            let f = self.loads.flights.remove(&id).expect("listed");
            let c = cancel_of(id, &self.cfg.hub_id);
            self.send(out, f.conn, &c, now);
            let e = (Code::Timeout, "no answer to `load` in time".to_owned());
            self.tell_loaded(out, &f, Err(e), now);
        }
        let late = |(id, t): (&u64, &(u64, Instant))| (t.1 <= now).then_some((*id, t.0));
        let late: Vec<(u64, u64)> = self.loads.told.iter().filter_map(late).collect();
        for (id, conn) in late {
            self.loads.told.remove(&id);
            let c = cancel_of(id, &self.cfg.hub_id);
            self.send(out, conn, &c, now);
        }
    }

    /// The connection `conn` closed: its loads end.
    pub(super) fn load_peer_closed(&mut self, conn: u64) {
        self.loads.flights.retain(|_, f| f.conn != conn);
        self.loads.told.retain(|_, t| t.0 != conn);
    }
}
