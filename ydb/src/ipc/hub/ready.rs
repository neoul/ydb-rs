//! The start of a datastore (docs/hub-config-design.md): the owners and the storage peer that
//! the configuration names, and what the hub does when all of them are there.

use super::away::{patterns, Away};
use super::load::Giver;
use super::store::Entry;
use super::*;
use crate::ipc::message::Missing;

/// A path that an owner must load.
struct Expected {
    datastore: String,
    /// The group of the owner, or the name of a peer without a group.
    group: String,
    text: String,
    path: Vec<path::Seg>,
}

impl Expected {
    /// If `reg`, whose program is `group`, has the path.
    fn covered_by(&self, reg: &owner_regs::OwnerReg, group: &str) -> bool {
        let covers = reg.paths.iter().any(|p| covers(p, &self.path));
        self.datastore == reg.datastore && self.group == group && covers
    }

    /// The path as one of a lost owner.
    fn away(&self) -> Away {
        Away {
            datastore: self.datastore.clone(),
            texts: vec![self.text.clone()],
            paths: vec![self.path.clone()],
            name: self.group.clone(),
            group: Some(self.group.clone()),
            expected: true,
        }
    }
}

/// What the hub waits for.
#[derive(Default)]
pub(super) struct Start {
    /// The paths that have no load yet.
    owners: Vec<Expected>,
    /// The datastores whose start is not complete.
    open: HashSet<String>,
    /// The end of the time.
    end: Option<Instant>,
    /// Datastore → what was missing at the end of the time.
    missing: HashMap<String, Vec<Missing>>,
}

impl Start {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.end.filter(|_| !self.open.is_empty())
    }
}

/// If `pattern` names `path` or a node above it.
fn covers(pattern: &[path::Seg], path: &[path::Seg]) -> bool {
    path.len() >= pattern.len() && path::same_pattern(pattern, &path[..pattern.len()])
}

impl Hub {
    /// Read the owners and the storage peers of the configuration. Each path of an owner is
    /// closed, as the path of a lost owner.
    pub(super) fn expect_owners(&mut self) -> Result<(), String> {
        for o in &self.cfg.owners {
            let at = format!("the owner `{}` of `{}`", o.group, o.datastore);
            if o.group.is_empty() || o.paths.is_empty() {
                return Err(format!("{at} needs a group and paths"));
            }
            if !self.stores.contains_key(&o.datastore) {
                return Err(format!("{at}: no such datastore"));
            }
            for text in &o.paths {
                let one = std::slice::from_ref(text);
                let paths = patterns(one).ok_or_else(|| format!("{at}: bad path `{text}`"))?;
                self.in_schema(&o.datastore, &paths[0])
                    .map_err(|(_, m)| format!("{at}: {m}"))?;
                let expected = Expected {
                    datastore: o.datastore.clone(),
                    group: o.group.clone(),
                    text: text.clone(),
                    path: paths[0].clone(),
                };
                self.away.push(expected.away());
                self.start.owners.push(expected);
            }
            self.start.open.insert(o.datastore.clone());
        }
        for (datastore, name) in &self.cfg.storage {
            if !self.stores.contains_key(datastore) || name.is_empty() {
                let m = "needs a datastore of the hub and the name of a peer";
                return Err(format!("`storage`: `{datastore}` {m}"));
            }
            self.start.open.insert(datastore.clone());
        }
        Ok(())
    }

    /// The group of `reg`, or the name of its peer.
    fn program_name(&self, peer: &str, reg: &owner_regs::OwnerReg) -> String {
        let name = self.dir.get(peer).map(|r| r.name.clone());
        reg.group.clone().or(name).unwrap_or_default()
    }

    /// The registration `ended` of `peer` ended. The paths of the list that never got a
    /// load are closed again, if no other registration of the group has them.
    pub(super) fn still_expected(&mut self, peer: &str, ended: &owner_regs::OwnerReg) {
        let group = self.program_name(peer, ended);
        let other = |e: &Expected| {
            let mut all = self.owner_regs.all();
            all.any(|r| e.covered_by(r, &self.program_name(&r.peer, r)))
        };
        let owners = self.start.owners.iter();
        let paths = owners.filter(|e| e.covered_by(ended, &group) && !other(e));
        let paths: Vec<Away> = paths.map(Expected::away).collect();
        self.away.extend(paths);
    }

    /// The hub took the first load of the registration of `f`.
    pub(super) fn owner_loaded(&mut self, out: &mut Vec<Out>, f: &Giver, now: Instant) {
        let Some(reg) = self.owner_regs.registered(&f.peer, f.reg).cloned() else {
            return;
        };
        let group = self.program_name(&f.peer, &reg);
        let given = |datastore: &str, of: &str, path: &[path::Seg]| {
            datastore == f.datastore && of == group && reg.paths.iter().any(|p| covers(p, path))
        };
        self.start
            .owners
            .retain(|e| !given(&e.datastore, &e.group, &e.path));
        // a registration above a path of the list opens it too
        self.away
            .retain(|a| !(a.expected && given(&a.datastore, &a.name, &a.paths[0])));
        let subs: Vec<(u64, u64)> = self
            .subs
            .loads(&f.datastore)
            .map(|s| (s.conn, s.id))
            .collect();
        for (conn, id) in subs {
            self.send(out, conn, &loaded_notice(id, &reg), now);
        }
        self.ready_now(out, &f.datastore, now);
    }

    /// A subscriber with `loads` hears of the owners that gave their data, and of the end
    /// of the start.
    pub(super) fn tell_start(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        sub: u64,
        datastore: &str,
        now: Instant,
    ) {
        let loaded = |c: &&owner_regs::OwnerReg| c.datastore == datastore && !c.waits;
        let loaded = self.owner_regs.all().filter(loaded);
        let loaded: Vec<Message> = loaded
            .filter(|c| c.loaded_ms.is_some())
            .map(|c| loaded_notice(sub, c))
            .collect();
        for m in &loaded {
            self.send(out, conn, m, now);
        }
        match self.start.open.contains(datastore) {
            // this subscriber can be what the start waits for
            true => self.ready_now(out, datastore, now),
            false => {
                let m = self.ready_notice(datastore, sub);
                self.send(out, conn, &m, now);
            }
        }
    }

    fn ready_notice(&self, datastore: &str, reg: u64) -> Message {
        let missing = self.start.missing.get(datastore).cloned();
        let notice = Notice::Ready {
            datastore: datastore.to_owned(),
            run: self.run.clone(),
            missing: missing.unwrap_or_default(),
        };
        Message::Notify { reg, notice }
    }

    /// What `datastore` waits for.
    fn missing(&self, datastore: &str) -> Vec<Missing> {
        let owners = self.start.owners.iter();
        let owners = owners.filter(|e| e.datastore == datastore);
        let owners = owners.map(|e| Missing {
            name: e.group.clone(),
            path: Some(e.text.clone()),
        });
        let there = |name: &String| {
            let peer = |s: &Sub| self.peer_for(s.conn).and_then(|p| self.dir.get(&p));
            let mut subs = self.subs.loads(datastore);
            subs.any(|s| peer(s).is_some_and(|p| p.name == *name))
        };
        let storage = self.cfg.storage.get(datastore);
        let storage = storage.filter(|name| !there(name)).map(|name| Missing {
            name: name.clone(),
            path: None,
        });
        owners.chain(storage).collect()
    }

    /// The start of `datastore` is complete if nothing is missing.
    fn ready_now(&mut self, out: &mut Vec<Out>, datastore: &str, now: Instant) {
        if self.start.open.contains(datastore) && self.missing(datastore).is_empty() {
            self.ready(out, datastore, now);
        }
    }

    fn ready(&mut self, out: &mut Vec<Out>, datastore: &str, now: Instant) {
        self.start.open.remove(datastore);
        let subs: Vec<(u64, u64)> = self.subs.loads(datastore).map(|s| (s.conn, s.id)).collect();
        for (conn, id) in subs {
            let m = self.ready_notice(datastore, id);
            self.send(out, conn, &m, now);
        }
        log::info!("ydb hub: the start of `{datastore}` is complete");
    }

    /// Time passed: the start ends when its time is over. The time starts at the first step
    /// of time.
    pub(super) fn ready_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        if self.start.open.is_empty() {
            return;
        }
        let wait = Duration::from_millis(self.cfg.ready_timeout_ms);
        if *self.start.end.get_or_insert(now + wait) > now {
            return;
        }
        for datastore in self.start.open.clone() {
            let missing = self.missing(&datastore);
            for m in &missing {
                let at = m.path.as_deref().unwrap_or("the storage peer");
                log::warn!("ydb hub: `{datastore}` starts without `{}` ({at})", m.name);
            }
            self.start.missing.insert(datastore.clone(), missing);
            self.ready(out, &datastore, now);
        }
    }

    /// Refuse a change of `list` by `peer` until the start of `datastore` is complete. An
    /// owner writes its own data at each time.
    pub(super) fn ready_for(
        &self,
        peer: &str,
        datastore: &str,
        list: &[Entry],
    ) -> Result<(), Fault> {
        let own = |e: &Entry| {
            let owners = self.owner_regs.owners(datastore, &e.1);
            owners.iter().any(|o| o.peer == peer && !o.waits)
        };
        if !self.start.open.contains(datastore) || list.iter().all(own) {
            return Ok(());
        }
        let missing = self.missing(datastore);
        let names: Vec<String> = missing.iter().map(|m| format!("`{}`", m.name)).collect();
        let m = format!("`{datastore}` waits for {}", names.join(", "));
        Err((Code::NotReady, m).into())
    }
}

/// What tells the subscription `sub` the load of `reg`.
fn loaded_notice(sub: u64, reg: &owner_regs::OwnerReg) -> Message {
    let notice = Notice::OwnerLoaded {
        datastore: reg.datastore.clone(),
        paths: reg.texts.clone(),
        time_ms: reg.loaded_ms.unwrap_or_default(),
    };
    Message::Notify { reg: sub, notice }
}
