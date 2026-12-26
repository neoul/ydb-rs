//! The data of an owner (docs/owner-load-design.md): the first `get` of an owner registration,
//! and what the hub does with the data of an answer, also when a peer reads (`refresh.rs`).
//!
//! In the code, a load is the first `get` of a registration and its answer.

use std::collections::{HashMap, HashSet};

use super::store::Entry;
use super::*;
use crate::ipc::delta::{inside, PRESENCE_TAG};
use crate::ipc::op::EditKind;
use crate::node::Node;
use crate::path::{Path, Seg};

/// The owner registration that gives data.
pub(super) struct Giver {
    pub conn: u64,
    pub peer: String,
    pub reg: u64,
    pub datastore: String,
}

impl Giver {
    fn writer(&self) -> owner_regs::Writer<'_> {
        owner_regs::Writer {
            peer: &self.peer,
            reg: Some(self.reg),
            ignore: true,
        }
    }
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

/// What the parts of `value` are: the tag of a list, or nothing for the members of a mapping.
fn kind_of(value: &Value) -> Option<&str> {
    match value {
        Value::Tagged(tag, _) if tag != PRESENCE_TAG => Some(tag),
        _ => None,
    }
}

/// `value` with the tags that the lists of `node` have, where `value` has none. A list gets
/// the tag only if each entry has its keys and no entry is there twice, but for a leaf-list
/// that can have a value more than one time. Without a schema, a
/// program that reads its data and gives it back has no other way to know the tags.
fn with_known_tags(node: &Node, value: Value) -> Value {
    use crate::yang::Schema;
    match value {
        Value::Map(m) => {
            let below = |(k, v): (String, Value)| {
                let v = match node.get(&k) {
                    Some(n) => with_known_tags(n, v),
                    None => v,
                };
                (k, v)
            };
            Value::Map(m.into_iter().map(below).collect())
        }
        Value::List(l) => {
            let steps: Option<Vec<Seg>> = match (node.schema(), crate::yang::list_keys(node)) {
                (Some(Schema::List { .. }), Some((_, keys, _))) => {
                    let step = |e| match tags::entry_step(&keys, e, 0) {
                        Seg::Index(_) => None,
                        step => Some(step),
                    };
                    l.iter().map(step).collect()
                }
                (Some(Schema::LeafList { .. }), _) => {
                    let step = |v: &Value| v.as_str().map(|text| Seg::Key(text.to_owned()));
                    l.iter().map(step).collect()
                }
                _ => None,
            };
            let repeats = matches!(node.schema(), Some(Schema::LeafList { repeats: true, .. }));
            let once = |s: &Vec<Seg>| {
                if repeats {
                    return true;
                }
                let mut seen = HashSet::new();
                s.iter().all(|step| seen.insert(format!("{step:?}")))
            };
            let Some(steps) = steps.filter(once) else {
                return Value::List(l);
            };
            let below = |(step, v): (Seg, Value)| match node.child(&step) {
                Some(n) => with_known_tags(n, v),
                None => v,
            };
            let entries = steps.into_iter().zip(l).map(below).collect();
            let tag = node.tag().unwrap_or_default().to_owned();
            Value::Tagged(tag, Box::new(Value::List(entries)))
        }
        other => other,
    }
}

/// The entries that make `old` into `new`, the contents at `at` with their tags: what goes,
/// and what is written. An entry is the lowest node that differs.
/// A leaf-list and a list whose order is data are one node each.
pub(crate) fn differing(
    at: &Path,
    levels: &[String],
    (old, new): (&Value, &Value),
    removed: &mut Vec<Entry>,
    written: &mut Vec<Entry>,
) {
    if old == new {
        return;
    }
    let leaf = |v: &Value| matches!(v, Value::Scalar(_));
    // the parts, each with its place. A list can have many entries, so the two are compared
    // by a table of their places.
    let parts = |v| -> Option<Vec<(Path, Vec<String>, &Value)>> {
        let parts = inside(v).filter(|_| !leaf_list(v))?;
        let place = |(seg, value)| {
            let at = at.join(seg);
            let levels = path::levels_of(&at);
            (at, levels, value)
        };
        Some(parts.into_iter().map(place).collect())
    };
    let both = match kind_of(old) == kind_of(new) {
        true => parts(old).zip(parts(new)),
        false => None,
    };
    let Some((was, now)) = both else {
        // the new value of a leaf is one change. Another node goes first.
        let kind = match leaf(old) && leaf(new) {
            true => EditKind::Merge,
            false => EditKind::Replace,
        };
        written.push((kind, levels.to_vec(), Some(new.clone())));
        return;
    };
    let mut before: HashMap<String, &Value> = HashMap::new();
    for (at, _, value) in &was {
        before.insert(at.to_slash(), value);
    }
    for (at, levels, value) in now {
        match before.remove(&at.to_slash()) {
            Some(had) => differing(&at, &levels, (had, value), removed, written),
            None => written.push((EditKind::Merge, levels, Some(value.clone()))),
        }
    }
    for (at, levels, _) in was {
        if before.contains_key(&at.to_slash()) {
            removed.push((EditKind::Remove, levels, None));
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
        // an error of the owner goes on with its detail
        let detail = reply.detail;
        let refused = |(code, message)| Fault {
            code,
            message,
            detail,
        };
        let result = reply
            .result
            .map_err(refused)
            .and_then(|data| self.take_load(out, &f, data, now));
        self.tell_loaded(out, &f, result, now);
    }

    /// Tell the owner what the hub did with its data.
    pub(super) fn tell_loaded(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        result: Result<Vec<Fault>, Fault>,
        now: Instant,
    ) {
        // each entry has its layer and its tag, as an error reply has (docs/errors.md)
        let whole = |f: Fault| Fault {
            detail: Some(complete(f.code, f.detail)),
            ..f
        };
        let (error, warnings) = match result {
            Ok(warnings) => (None, warnings.into_iter().map(whole).collect()),
            Err(e) => (Some(whole(e)), Vec::new()),
        };
        for w in &warnings {
            let (peer, datastore) = (&f.peer, &f.datastore);
            log::warn!("ydb hub: data of {peer} in `{datastore}`: {}", w.message);
        }
        if let Some(Fault { code, message, .. }) = &error {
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
    ) -> Result<Vec<Fault>, Fault> {
        self.cause = Cause::Load;
        let taken = self.take(out, f, None, data, now);
        self.cause = Cause::Request;
        taken?;
        let warnings = self.whole_check(&f.datastore);
        self.owner_regs.set_loaded(&f.peer, f.reg);
        self.owner_loaded(out, f, now);
        Ok(warnings)
    }

    /// As [`Hub::take_load`], for the answer to a `get` that the hub sent because a peer
    /// reads: only the data at `path` (docs/pull-read-design.md). The check of the whole
    /// datastore runs only if configuration changed. The result has its errors.
    pub(super) fn take_read(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        path: &[String],
        data: Option<Value>,
        now: Instant,
    ) -> Result<Vec<Fault>, Fault> {
        match self.take(out, f, Some(path), data, now)? {
            true => Ok(self.whole_check(&f.datastore)),
            false => Ok(Vec::new()),
        }
    }

    /// The errors of the check of the whole `datastore`.
    pub(super) fn whole_check(&self, datastore: &str) -> Vec<Fault> {
        let store = self.stores.get(datastore).expect("known datastore");
        match store.validate() {
            Ok(()) => Vec::new(),
            Err(e) => vec![write::refused(e)],
        }
    }

    /// Put `data` into the datastore. True: the configuration changed.
    fn take(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        read: Option<&[String]>,
        data: Option<Value>,
        now: Instant,
    ) -> Result<bool, Fault> {
        let gone = || Fault::from((Code::BadValue, format!("no registration {}", f.reg)));
        let owner_reg = self
            .owner_regs
            .registered(&f.peer, f.reg)
            .ok_or_else(gone)?;
        let patterns = match read {
            None => owner_reg.paths.clone(),
            Some(at) => read_patterns(&owner_reg.paths, at),
        };
        let store = self.stores.get(&f.datastore).ok_or_else(gone)?;
        let open = store.schema_shared().is_none();
        // A second store makes the tree of the data, and it checks the data as an edit.
        let mut given = store.empty();
        if let Some(mut data) = data {
            if open {
                data = with_known_tags(store.tree(), data);
            }
            let all = [(EditKind::Merge, Vec::new(), Some(data))];
            let merged = given.edit_owned(&all, None, false);
            merged.map_err(write::refused)?;
        }
        self.came_back_with_data(f, given.tree());
        // the data of another registration stays, also of a lost owner
        let lost = self.away_paths(&f.datastore);
        let zones = self
            .owner_regs
            .zones(&f.writer(), &f.datastore, open, false, &lost);
        let store = self.stores.get_mut(&f.datastore).ok_or_else(gone)?;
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
        for levels in old.into_iter().filter(|o| !new.contains(o)) {
            list.push((EditKind::Remove, levels, None));
        }
        let mut written: Vec<Entry> = Vec::new();
        let foreign = |m: &Vec<String>| zones.zone(m) == owner_regs::Zone::Foreign;
        let fresh = |marks: Vec<Vec<String>>| marks.iter().all(foreign);
        for levels in new {
            // The two contents have the tags of the lists: they tell the entries, and a
            // subscriber that keeps the data makes its lists from them.
            let value = given.get(&levels).map(|v| given.tagged(&levels, &v));
            let had = store.get(&levels).map(|v| store.tagged(&levels, &v));
            match (had, value, Path::parse(&path::to_string(&levels))) {
                // a node with a mark `stale` is written again: that ends the mark
                (Some(had), Some(value), Ok(at)) if fresh(store.stale_marks(&levels)) => {
                    differing(&at, &levels, (&had, &value), &mut list, &mut written);
                }
                (_, value, _) => written.push((EditKind::Replace, levels, value)),
            }
        }
        list.append(&mut written);
        self.put_data(out, f, list, &zones, now)
    }

    /// Change the datastore by `list`, the data of the owner `f`, and tell the subscribers
    /// and the other owners. True: the configuration changed.
    fn put_data(
        &mut self,
        out: &mut Vec<Out>,
        f: &Giver,
        mut list: Vec<Entry>,
        zones: &owner_regs::Zones,
        now: Instant,
    ) -> Result<bool, Fault> {
        let store = self.stores.get_mut(&f.datastore).expect("known datastore");
        let schema = store.schema_shared();
        let part = |p: &[String]| schema.as_deref().map(|s| config::part(s, p));
        list.retain(|e| zones.zone(&e.1) != owner_regs::Zone::Foreign);
        // the tree before the change, if another owner applies a change at these paths
        let touched: Vec<Vec<String>> = list.iter().map(|e| e.1.clone()).collect();
        let applier = |c: &&owner_regs::OwnerReg| c.peer != f.peer;
        let takers = |p: &Vec<String>| self.owner_regs.takers(&f.datastore, p);
        let others = touched.iter().any(|p| takers(p).iter().any(applier));
        let old = others.then(|| store.tree().clone());
        store.syntax_only(true);
        let has_config = list
            .iter()
            .any(|e| part(&e.1).is_some_and(|p| p != config::Part::State));
        let applied = self.apply(out, &f.datastore, &list, Some(f.writer()), false, None, now);
        let store = self.stores.get_mut(&f.datastore).expect("known datastore");
        store.syntax_only(false);
        let applied = applied?;
        if applied.changed {
            self.changed(out, &f.datastore, applied.replay, now);
        }
        if let Some(old) = old.filter(|_| applied.changed) {
            self.tell_change(out, &f.peer, &f.datastore, &old, &touched, now);
        }
        Ok(applied.changed && has_config)
    }

    /// Tell the other owners at the paths `touched` a change of `peer` that the datastore
    /// has: each gets an `apply` as a fact. `old` is the tree before the change. The hub
    /// keeps the requests until their answers come or their time is over.
    pub(super) fn tell_change(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        old: &Node,
        touched: &[Vec<String>],
        now: Instant,
    ) {
        let end = now + Duration::from_millis(self.cfg.txn_timeout_ms);
        for (id, conn) in self.tell_fact(out, peer, datastore, old, touched, now) {
            self.loads.told.insert(id, (conn, end));
        }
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
            self.tell_loaded(out, &f.from, Err(e.into()), now);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_that_comes_again_gets_the_tag_of_its_leaf_list() {
        let list = Value::List(["1", "2", "1"].map(|v| Value::Scalar(v.into())).to_vec());
        let data = Value::Map(vec![("use".into(), list.clone())]);
        for (tag, known) in [("!ydb!multi-leaf-list", true), ("!ydb!leaf-list", false)] {
            let mut db = crate::Ydb::new("t");
            db.write(&format!("use: {tag} [1, 2, 1]")).unwrap();
            let again = with_known_tags(db.root(), data.clone());
            let tagged = matches!(again.get("use"), Some(Value::Tagged(t, _)) if t == tag);
            assert_eq!(tagged, known, "{tag}: {again:?}");
        }
    }
}
