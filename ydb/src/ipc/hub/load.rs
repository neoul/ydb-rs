//! The data of an owner (docs/owner-load-design.md): the first `get` of an owner registration,
//! and what the hub does with the data of an answer, also when a peer reads (`refresh.rs`).
//!
//! In the code, a load is the first `get` of a registration and its answer.

use std::collections::HashMap;

use super::store::Entry;
use super::*;
use crate::ipc::delta::inside;
use crate::ipc::op::EditKind;
use crate::path::Path;
use crate::schema::SchemaSet;

/// The owner registration that gives data.
pub(super) struct Giver {
    pub conn: u64,
    pub peer: String,
    pub reg: u64,
    pub datastore: String,
}

/// A load that an owner did not answer yet.
struct Flight {
    from: Giver,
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
        self.flights.values().any(|f| f.from.datastore == datastore)
    }

    /// If the registration `reg` of the connection `conn` has a load without an answer.
    pub(crate) fn asked(&self, conn: u64, reg: u64) -> bool {
        self.flights
            .values()
            .any(|f| f.from.conn == conn && f.from.reg == reg)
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

/// The nodes to take from the answer to a read at `at`, for a registration with `paths`:
/// `at` itself if a path of the registration is at or above it, or else the paths below it.
fn read_patterns(paths: &[Vec<path::Seg>], at: &[String]) -> Vec<Vec<path::Seg>> {
    let above = |p: &&Vec<path::Seg>| p.len() <= at.len() && path::relevant(p, at);
    if paths.iter().any(|p| above(&p)) {
        return vec![at.iter().cloned().map(path::Seg::Lit).collect()];
    }
    let below = |p: &&Vec<path::Seg>| path::relevant(p, at);
    paths.iter().filter(below).cloned().collect()
}

/// The entries that give `store` the state of `given` at the `places`. The configuration
/// of the two is not used. The key of a list entry with state names the entry.
fn state_entries(
    schema: &SchemaSet,
    store: &mut dyn super::store::Backend,
    given: &mut dyn super::store::Backend,
    places: &[Vec<String>],
    list: &mut Vec<Entry>,
) {
    let view = |s: &mut dyn super::store::Backend, at: &[String]| {
        let value = s.get_nodes(at, Nodes::State)?;
        Some(unordered(s.tagged(at, &value)))
    };
    let mut written = Vec::new();
    for levels in places {
        let Ok(at) = Path::parse(&path::to_string(levels)) else {
            continue;
        };
        let mut gone = Vec::new();
        match (view(store, levels), view(given, levels)) {
            (Some(had), Some(value)) => {
                differing(&at, &had, &value, &mut gone, &mut written);
            }
            (None, Some(value)) => written.push((EditKind::Merge, levels.clone(), Some(value))),
            (Some(_), None) => gone.push((EditKind::Remove, levels.clone(), None)),
            (None, None) => {}
        }
        for (_, levels, _) in gone {
            let value = store
                .get_nodes(&levels, Nodes::State)
                .map(|v| store.tagged(&levels, &v));
            if let (Ok(at), Some(value)) = (Path::parse(&path::to_string(&levels)), value) {
                state_gone(schema, &at, &value, list);
            }
        }
    }
    list.append(&mut written);
}

/// The entries that remove the state in `value`, which is at `at`. The configuration stays.
fn state_gone(schema: &SchemaSet, at: &Path, value: &Value, list: &mut Vec<Entry>) {
    let levels = path::parse_path(&at.to_slash()).unwrap_or_default();
    match config::part(schema, &levels) {
        config::Part::State => list.push((EditKind::Remove, levels, None)),
        config::Part::Config => {}
        config::Part::Both => {
            for (seg, value) in inside(value).into_iter().flatten() {
                state_gone(schema, &at.join(seg), value, list);
            }
        }
    }
}

/// `value` without the order of its lists. `ordered-by` is ignored for state data
/// (RFC 7950 section 7.7.7), so a read compares the entries by their keys.
fn unordered(value: Value) -> Value {
    match value {
        Value::Map(m) => Value::Map(m.into_iter().map(|(k, v)| (k, unordered(v))).collect()),
        Value::List(l) => Value::List(l.into_iter().map(unordered).collect()),
        Value::Tagged(tag, v) => {
            let tag = tag.replace("!ydb!user-list:", "!ydb!list:");
            Value::Tagged(tag, Box::new(unordered(*v)))
        }
        leaf => leaf,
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
            op: Operation::OwnerGet {
                reg,
                datastore: datastore.clone(),
                paths,
                timeout_ms,
                initial: true,
            },
        };
        self.send(out, conn, &m, now);
        let flight = Flight {
            from: Giver {
                conn,
                peer: peer.to_owned(),
                reg,
                datastore,
            },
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
        if self.loads.flights[&reply.id].from.conn != conn {
            log::debug!("ydb hub: load {} answered by another peer", reply.id);
            return;
        }
        let f = self.loads.flights.remove(&reply.id).expect("checked").from;
        let result = reply
            .result
            .and_then(|data| self.take_load(out, &f, data, now));
        self.tell_loaded(out, &f, result, now);
    }

    /// Tell the owner what the hub did with its data.
    pub(super) fn tell_loaded(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        result: Result<Vec<String>, (Code, String)>,
        now: Instant,
    ) {
        let (error, warnings) = match result {
            Ok(warnings) => (None, warnings),
            Err(e) => (Some(e), Vec::new()),
        };
        for w in &warnings {
            log::warn!("ydb hub: data of {} in `{}`: {w}", f.peer, f.datastore);
        }
        if let Some((code, message)) = &error {
            let (peer, datastore) = (&f.peer, &f.datastore);
            log::warn!("ydb hub: data of {peer} in `{datastore}` failed: {code:?} {message}");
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
        f: &Giver,
        data: Option<Value>,
        now: Instant,
    ) -> Result<Vec<String>, (Code, String)> {
        self.take(out, f, None, data, now)?;
        let store = self.stores.get(&f.datastore).expect("known datastore");
        let warnings = match store.validate() {
            Ok(()) => Vec::new(),
            Err(e) => vec![write::refused(e).message],
        };
        self.owner_regs.set_loaded(&f.peer, f.reg);
        self.restore_later(&f.datastore, now);
        Ok(warnings)
    }

    /// As [`Hub::take_load`], for the answer to a `get` that the hub sent because a peer
    /// reads: only the data at `path`, and with a schema only the state
    /// (docs/pull-read-design.md).
    pub(super) fn take_read(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        path: &[String],
        data: Option<Value>,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        self.take(out, f, Some(path), data, now)
    }

    fn take(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        read: Option<&[String]>,
        data: Option<Value>,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        let gone = || (Code::BadValue, format!("no registration {}", f.reg));
        let owner_reg = self
            .owner_regs
            .registered(&f.peer, f.reg)
            .ok_or_else(gone)?;
        let patterns = match read {
            None => owner_reg.paths.clone(),
            Some(at) => read_patterns(&owner_reg.paths, at),
        };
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
            let asked = |l: &Vec<String>| read.is_none_or(|at| path::starts_with(l, at));
            levels.filter(asked).collect()
        };
        let new = found(given.tree());
        let old = found(store.tree());
        let mut list: Vec<Entry> = Vec::new();
        // with a schema, a read changes only the state
        if let (Some(schema), Some(_)) = (schema.as_deref(), read) {
            let mut places = new.clone();
            places.extend(old.iter().filter(|o| !new.contains(o)).cloned());
            state_entries(schema, store.as_mut(), given.as_mut(), &places, &mut list);
            return self.put_data(out, f, list, now);
        }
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
        self.put_data(out, f, list, now)
    }

    /// Change the datastore by `list`, the data of the owner `f`, and tell the subscribers
    /// and the other owners.
    fn put_data(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        mut list: Vec<Entry>,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        let store = self.stores.get_mut(&f.datastore).expect("known datastore");
        let schema = store.schema_shared();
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
        let applied = applied.map_err(|fault| (fault.code, fault.message))?;
        if applied.changed {
            self.candidate_follows(out, &f.datastore, applied.replay, now);
        }
        if let Some(old) = old.filter(|_| applied.changed) {
            let end = now + Duration::from_millis(self.cfg.txn_timeout_ms);
            for (id, conn) in self.tell_fact(out, &f.peer, &f.datastore, &old, &touched, now) {
                self.loads.told.insert(id, (conn, end));
            }
        }
        Ok(())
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
            self.send(out, f.from.conn, &c, now);
            let e = (Code::Timeout, "no answer to `get` in time".to_owned());
            self.tell_loaded(out, &f.from, Err(e), now);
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
        self.loads.flights.retain(|_, f| f.from.conn != conn);
        self.loads.told.retain(|_, t| t.0 != conn);
    }
}
