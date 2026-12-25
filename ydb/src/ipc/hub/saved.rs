//! The saved copy of a datastore with `restore=after_load`, and the change that puts the
//! saved configuration into the datastore (docs/owner-load-design.md).

use super::store::Entry;
use super::*;
use crate::ipc::op::EditKind;

/// The name of the saved copy of `datastore`.
pub(super) fn copy_name(datastore: &str) -> String {
    format!("{datastore}-saved")
}

impl Hub {
    /// If `name` is the saved copy of a datastore.
    pub(super) fn is_copy(&self, name: &str) -> bool {
        self.copies.values().any(|c| c == name)
    }

    /// An `edit`, a `commit` or a read changed `datastore`: its saved copy takes the configuration
    /// at each path of `replay`, which is what changed as [`Hub::apply`] gives it.
    pub(super) fn copy_follows(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        replay: Option<&Vec<Entry>>,
        now: Instant,
    ) {
        let (Some(copy), Some(replay)) = (self.copies.get(datastore).cloned(), replay) else {
            return;
        };
        let store = self.stores.get_mut(datastore).expect("known datastore");
        let mut list: Vec<Entry> = Vec::new();
        for (_, path, _) in replay {
            list.push(match store.config(path) {
                Some(v) => (EditKind::Replace, path.clone(), Some(v)),
                None => (EditKind::Remove, path.clone(), None),
            });
        }
        if let Err(f) = self.apply(out, &copy, &list, None, false, None, now) {
            log::error!(
                "ydb hub: `{copy}` cannot follow `{datastore}`: {}",
                f.message
            );
        }
    }

    /// A load gave data for `datastore`: the time for the saved configuration starts
    /// again.
    pub(super) fn restore_later(&mut self, datastore: &str, now: Instant) {
        if self.copies.contains_key(datastore) {
            let wait = Duration::from_millis(self.cfg.restore_wait_ms);
            self.restore_due.insert(datastore.to_owned(), now + wait);
        }
    }

    pub(super) fn restore_deadlines(&self) -> Vec<Instant> {
        self.restore_due.values().copied().collect()
    }

    /// Time passed: put the saved configuration in where the time is over.
    pub(super) fn restore_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        // the time also starts when the hub starts
        if std::mem::take(&mut self.restore_first) {
            let names: Vec<String> = self.copies.keys().cloned().collect();
            for name in names {
                if !self.restore_due.contains_key(&name) {
                    self.restore_later(&name, now);
                }
            }
        }
        let due = |(name, at): (&String, &Instant)| (*at <= now).then(|| name.clone());
        let due: Vec<String> = self.restore_due.iter().filter_map(due).collect();
        for datastore in due {
            self.restore_due.remove(&datastore);
            if !self.put_saved(out, &datastore, now) {
                self.restore_later(&datastore, now);
            }
        }
    }

    /// The saved copy takes the configuration of each new owner of `datastore` at the
    /// paths where the saved copy has nothing.
    fn adopt_new_owners(&mut self, out: &mut Vec<Out>, datastore: &str, copy: &str, now: Instant) {
        let fresh = |c: &&owner_regs::OwnerReg| {
            c.datastore == datastore && c.fresh && c.loaded_ms.is_some() && !c.waits
        };
        let regs: Vec<(String, u64, Vec<Vec<path::Seg>>)> = self
            .owner_regs
            .all()
            .filter(fresh)
            .map(|c| (c.peer.clone(), c.reg, c.paths.clone()))
            .collect();
        let mut list: Vec<Entry> = Vec::new();
        for (peer, reg, patterns) in regs {
            let store = &self.stores[datastore];
            let schema = store.schema_shared();
            let at = |p: &Vec<path::Seg>| nodes::near(schema.as_deref(), store.tree(), p, &[]);
            let found: Vec<Vec<String>> = patterns.iter().flat_map(at).map(|n| n.0).collect();
            for levels in found {
                let saved = self.stores.get_mut(copy).expect("known datastore");
                if saved.get(&levels).is_some() {
                    continue;
                }
                let store = self.stores.get_mut(datastore).expect("known datastore");
                if let Some(v) = store.config(&levels) {
                    list.push((EditKind::Replace, levels, Some(v)));
                }
            }
            self.owner_regs.set_fresh(&peer, reg, false);
        }
        if list.is_empty() {
            return;
        }
        if let Err(f) = self.apply(out, copy, &list, None, false, None, now) {
            let m = &f.message;
            log::error!("ydb hub: `{copy}` cannot take the data of a new owner: {m}");
        }
    }

    /// Put the saved configuration into `datastore` as one change. `false`: not now.
    fn put_saved(&mut self, out: &mut Vec<Out>, datastore: &str, now: Instant) -> bool {
        let copy = self.copies[datastore].clone();
        let busy = self.txn_free(datastore).is_err()
            || self.unlocked_for("", datastore).is_err()
            || self.loads.waits_for(datastore);
        if busy {
            return false;
        }
        self.adopt_new_owners(out, datastore, &copy, now);
        self.owner_regs.settle(datastore);
        let list = self.config_difference(&copy, datastore);
        // the part of an owner that is not there, or that did not give its data, stays out
        let closed = |e: &Entry| {
            self.away_at(datastore, &e.1).is_some()
                || self.owner_regs.not_loaded("", datastore, &e.1)
        };
        let list: Vec<Entry> = list.into_iter().filter(|e| !closed(e)).collect();
        if list.is_empty() {
            return true;
        }
        let nobody = txn::Client {
            conn: u64::MAX,
            id: None,
            timeout_ms: None,
        };
        let then = txn::After::Saved {
            datastore: datastore.to_owned(),
        };
        let started = self.txn_start(out, nobody, "", datastore, &list, then, now);
        let done = match started {
            Ok(txn::Started::Yes) => return true,
            Ok(txn::Started::No(trial)) => {
                self.apply(out, datastore, &list, None, false, trial, now)
            }
            Err(f) => Err(f),
        };
        match done {
            Ok(applied) if applied.changed => {
                self.candidate_follows(out, datastore, applied.replay, now);
            }
            Ok(_) => {}
            Err(f) => self.saved_refused(datastore, &f.message),
        }
        true
    }

    /// The saved configuration of `datastore` did not go in.
    pub(super) fn saved_refused(&self, datastore: &str, message: &str) {
        log::warn!("ydb hub: the saved configuration of `{datastore}` did not go in: {message}");
    }
}
