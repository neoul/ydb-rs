//! `commit`, `discard` and `validate` (docs/candidate-design.md, RFC 6241 §8.3 and §8.6).
//!
//! A `commit` is an edit of the other datastore that has only what is different. So the
//! checks, the saved data and the notifications are those of an edit.

use super::store::Entry;
use super::*;
use crate::ipc::message::Fault;
use crate::ipc::op::EditKind;
use crate::path::{Path, Seg};
use crate::schema::{Found, SKind, SchemaSet};

impl Hub {
    /// The `commit_to` of `datastore`.
    pub(super) fn target(&self, datastore: &str) -> Option<String> {
        let d = self.cfg.datastores.iter().find(|d| d.name == datastore)?;
        d.commit_to.clone()
    }

    /// The candidate of `datastore`.
    fn candidate_for(&self, datastore: &str) -> Option<String> {
        let mut all = self.cfg.datastores.iter();
        let d = all.find(|d| d.commit_to.as_deref() == Some(datastore))?;
        Some(d.name.clone())
    }

    fn need_target(&self, datastore: &str) -> Result<String, Fault> {
        self.known(datastore)?;
        self.target(datastore).ok_or_else(|| {
            let m = format!("`{datastore}` is not a candidate: it has no `commit_to`");
            (Code::BadValue, m).into()
        })
    }

    /// The entries that make the configuration of `to` the content of `from`, which has
    /// configuration only.
    pub(super) fn config_difference(&mut self, from: &str, to: &str) -> Vec<Entry> {
        let new = self.stores[from].content();
        let store = self.stores.get_mut(to).expect("known datastore");
        let old = store.config(&[]).unwrap_or(Value::Map(Vec::new()));
        let mut removed = Vec::new();
        let mut written = Vec::new();
        if let Some(schema) = store.schema() {
            diff(
                schema,
                &Path::root(),
                &old,
                &new,
                &mut removed,
                &mut written,
            );
        }
        removed.append(&mut written);
        removed
    }

    /// The entries that make the content of `to` that of `from`.
    fn difference(&mut self, from: &str, to: &str) -> Vec<Entry> {
        let new = self.stores[from].content();
        let store = &self.stores[to];
        let old = store.content();
        let mut removed = Vec::new();
        let mut written = Vec::new();
        if let Some(schema) = store.schema() {
            diff(
                schema,
                &Path::root(),
                &old,
                &new,
                &mut removed,
                &mut written,
            );
        }
        // what goes, goes first
        removed.append(&mut written);
        removed
    }

    pub(super) fn commit(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        candidate: &str,
        asks: txn::Client,
        now: Instant,
    ) -> Result<bool, Fault> {
        let target = self.need_target(candidate)?;
        self.unlocked_for(peer, candidate)?;
        self.unlocked_for(peer, &target)?;
        // the candidate and its target
        self.txn_free(candidate)?;
        self.validate(candidate)?;
        let list = self.difference(candidate, &target);
        if !list.is_empty() {
            self.loaded_for(peer, &target, &list)?;
            let then = txn::After::Commit {
                candidate: candidate.to_owned(),
            };
            let trial = match self.txn_start(out, asks, peer, &target, &list, then, now)? {
                txn::Started::Yes => return Ok(true),
                txn::Started::No(trial) => trial,
            };
            let applied = self.apply(out, &target, &list, None, false, trial, now)?;
            self.copy_follows(out, &target, applied.replay.as_ref(), now);
        }
        self.committed(out, candidate, now);
        Ok(false)
    }

    /// The target has the content of `candidate`.
    pub(super) fn committed(&mut self, out: &mut Vec<Out>, candidate: &str, now: Instant) {
        self.dirty.remove(candidate);
        // the checks of the target can remove data (RFC 7950 §8.2)
        self.drop_changes(out, candidate, now);
    }

    pub(super) fn discard(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        candidate: &str,
        now: Instant,
    ) -> Result<(), Fault> {
        self.need_target(candidate)?;
        self.unlocked_for(peer, candidate)?;
        // the candidate and its target
        self.txn_free(candidate)?;
        self.dirty.remove(candidate);
        self.drop_changes(out, candidate, now);
        Ok(())
    }

    pub(super) fn validate(&mut self, datastore: &str) -> Result<(), Fault> {
        self.known(datastore)?;
        let store = &self.stores[datastore];
        if store.schema().is_none() {
            let m = format!("`{datastore}` has no schema");
            return Err((Code::BadValue, m).into());
        }
        store.validate().map_err(write::refused)
    }

    /// Give a candidate the content of its `commit_to`. Another datastore stays as it is.
    pub(super) fn drop_changes(&mut self, out: &mut Vec<Out>, datastore: &str, now: Instant) {
        let Some(target) = self.target(datastore) else {
            return;
        };
        self.dirty.remove(datastore);
        let list = self.difference(&target, datastore);
        if list.is_empty() {
            return;
        }
        if let Err(f) = self.apply(out, datastore, &list, None, false, None, now) {
            log::error!(
                "ydb hub: `{datastore}` cannot follow `{target}`: {}",
                f.message
            );
        }
    }

    /// The candidate of `datastore` that follows it now: it has no changes.
    pub(super) fn follower(&self, datastore: &str) -> Option<String> {
        let candidate = self.candidate_for(datastore)?;
        (!self.dirty.contains(&candidate)).then_some(candidate)
    }

    /// After an edit of `datastore`: a candidate with changes keeps them. A candidate
    /// without changes follows its `commit_to`. `replay` is what the edit changed, as
    /// [`Hub::apply`] gives it (docs/candidate-design.md).
    pub(super) fn changed(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        replay: Option<Vec<Entry>>,
        now: Instant,
    ) {
        self.copy_follows(out, datastore, replay.as_ref(), now);
        self.candidate_follows(out, datastore, replay, now);
    }

    /// The part of [`Hub::changed`] for the candidates. A load uses only this part: the
    /// saved copy does not follow a load (docs/owner-load-design.md).
    pub(super) fn candidate_follows(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        replay: Option<Vec<Entry>>,
        now: Instant,
    ) {
        if self.target(datastore).is_some() {
            self.dirty.insert(datastore.to_owned());
            return;
        }
        let Some(candidate) = self.follower(datastore) else {
            return;
        };
        // The candidate had the content of `datastore` before the edit. If it refuses what
        // the edit changed, compare all the content.
        let taken = replay.is_some_and(|list| {
            let applied = self.apply(out, &candidate, &list, None, false, None, now);
            applied.is_ok()
        });
        if !taken {
            self.drop_changes(out, &candidate, now);
        }
        #[cfg(test)]
        assert!(
            self.difference(datastore, &candidate).is_empty(),
            "`{candidate}` does not have the content of `{datastore}`"
        );
    }

    /// At the start each candidate gets the content of its `commit_to`.
    pub(super) fn fill_candidates(&mut self) -> Result<(), String> {
        let candidates: Vec<(String, String)> = self
            .cfg
            .datastores
            .iter()
            .filter_map(|d| Some((d.name.clone(), d.commit_to.clone()?)))
            .collect();
        for (candidate, target) in candidates {
            let list = self.difference(&target, &candidate);
            let store = self.stores.get_mut(&candidate).expect("known datastore");
            if !list.is_empty() {
                store.edit(&list).map_err(|e| {
                    format!(
                        "datastore `{candidate}`: cannot copy `{target}`: {}",
                        e.text()
                    )
                })?;
            }
        }
        Ok(())
    }
}

/// The hub path of `at`. [`diff`] goes only to nodes that a path can name.
fn hub_path(at: &Path) -> Vec<String> {
    path::levels_of(at).unwrap_or_default()
}

/// The keys of each entry, if `value` is a list of entries that all have them.
fn keyed<'v>(keys: &[String], value: &'v Value) -> Option<Vec<(Seg, &'v Value)>> {
    let Value::List(entries) = value else {
        return None;
    };
    entries
        .iter()
        .map(|e| {
            let kv = keys
                .iter()
                .map(|k| Some((k.clone(), e.get(k)?.as_str()?.to_owned())))
                .collect::<Option<Vec<_>>>()?;
            (!kv.is_empty()).then_some((Seg::Keys(kv), e))
        })
        .collect()
}

/// What to remove and what to write at `at` to make `old` into `new`.
/// The nodes below a node, each with its step in a path.
type Members<'v> = Vec<(Seg, &'v Value)>;

fn members(m: &[(String, Value)]) -> Members<'_> {
    m.iter().map(|(k, v)| (Seg::Key(k.clone()), v)).collect()
}

fn diff(
    schema: &SchemaSet,
    at: &Path,
    old: &Value,
    new: &Value,
    removed: &mut Vec<Entry>,
    written: &mut Vec<Entry>,
) {
    if old == new {
        return;
    }
    let children: Option<(Members, Members)> = match (old, new) {
        (Value::Map(a), Value::Map(b)) => Some((members(a), members(b))),
        // entries one at a time, but the order of a list of the user is data
        _ => match schema.find(at) {
            Some(Found::Node(n)) => match &n.kind {
                SKind::List {
                    keys,
                    user_ordered: false,
                    ..
                } => keyed(keys, old).zip(keyed(keys, new)),
                _ => None,
            },
            _ => None,
        },
    };
    // a list with an entry that no path can name is written as a whole
    let named = |(a, b): &(Members, Members)| a.iter().chain(b).all(|(s, _)| path::has_path(s));
    let Some((old, new)) = children.filter(named) else {
        let kind = EditKind::Replace;
        written.push((kind, hub_path(at), Some(new.clone())));
        return;
    };
    for (seg, _) in &old {
        if !new.iter().any(|(s, _)| s == seg) {
            removed.push((EditKind::Remove, hub_path(&at.join(seg.clone())), None));
        }
    }
    for (seg, value) in new {
        let at = at.join(seg.clone());
        match old.iter().find(|(s, _)| *s == seg) {
            Some((_, was)) => diff(schema, &at, was, value, removed, written),
            None => written.push((EditKind::Create, hub_path(&at), Some(value.clone()))),
        }
    }
}
