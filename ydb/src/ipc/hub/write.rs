//! Writing: the owner check and the change of the stored content.

use std::collections::BTreeSet;

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;
use crate::ipc::op::Change;
use crate::ipc::session::OwnerEdit;
use owner_regs::{Writer, Zone};
use path::starts_with;
use store::{Entry, Guard};

/// What [`Hub::edit`] or [`Hub::commit`] did.
pub(super) enum Edited {
    /// The owners examine and apply the change. The reply comes when they answered.
    Later,
    /// The edit is complete. The reply has these warnings.
    Done(Vec<Fault>),
}

impl Edited {
    pub(super) const DONE: Edited = Edited::Done(Vec::new());
}

impl Hub {
    /// The owner check of an edit or an event. With `below`, an owner registration of another peer
    /// below
    /// the path refuses too. An edit does not use it: the store keeps the data of other
    /// owners (docs/write-ownership-design.md).
    pub(super) fn may_write(
        &self,
        peer: &str,
        datastore: &str,
        path: &[String],
        below: bool,
    ) -> Result<(), Fault> {
        let refuse = |message: &str| not_owner(&path::to_string(path), message);
        // each owner of the path writes it (docs/write-rule-design.md)
        let owners = self.owner_regs.owners(datastore, path);
        let mine = owners.iter().find(|o| o.peer == peer);
        match mine {
            None if owners.is_empty() => Err(refuse("no owner has this path")),
            None => Err(refuse("owned by another peer")),
            Some(o) if o.waits => Err(refuse("the registration of this peer waits")),
            Some(_) if below && self.owner_regs.foreign_below(peer, datastore, path) => {
                Err(refuse("another peer owns data below this path"))
            }
            Some(_) => Ok(()),
        }
    }

    /// The node that only its owners write, of an entry at `path` with `payload`: its path
    /// and the peers that own it. Without a peer, the node has no owner registration. `None`
    /// for all: each peer writes at the path (docs/write-rule-design.md).
    ///
    /// With a schema, that node is a `config false` node: the path itself, or the first
    /// one in the payload. Without a schema, it is the path, if `peer` is one of its owners,
    /// or if each of its owners waits. A path of other owners is for all: its owners get the
    /// change as `apply` (docs/owner-load-design.md).
    fn owners_only_node(
        &self,
        peer: &str,
        datastore: &str,
        path: &[String],
        payload: Option<&Value>,
    ) -> Option<(String, Option<Vec<String>>)> {
        // An owner registration that waits is of no peer.
        let owners = |p: &[String]| {
            let all = self.owner_regs.owners(datastore, p);
            let active = all.iter().filter(|o| !o.waits);
            (!all.is_empty()).then(|| active.map(|o| o.peer.clone()).collect())
        };
        let Some(schema) = self.schema_for(datastore) else {
            // the owners take the changes of the other peers with `apply`
            let active: Vec<String> = owners(path)?;
            if !active.is_empty() && !active.iter().any(|o| o == peer) {
                return None;
            }
            return Some((path::to_string(path), Some(active)));
        };
        // a datastore for configuration only has no state: its store refuses such a node
        let only_config = |d: &Datastore| d.name == datastore && d.content == "config";
        if self.cfg.datastores.iter().any(only_config) {
            return None;
        }
        let at = config::state_in(schema, path, payload)?.to_slash();
        let levels = path::parse_path(&at).ok()?;
        Some((at, owners(&levels)))
    }

    /// The version of the known datastore `datastore`, as peers see it.
    pub(super) fn version(&self, datastore: &str) -> String {
        format!("{}-{}", self.run, self.stores[datastore].version())
    }

    /// Apply the entries of an `edit`: all of them, or none. [`Edited::Later`]: the owners
    /// of the paths examine and apply the change first, and the reply to `asks` comes later
    /// (docs/transaction-design.md).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn edit(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        edits: Vec<Change>,
        ignore: bool,
        if_version: Option<&str>,
        before: bool,
        asks: txn::Client,
        now: Instant,
    ) -> Result<Edited, Fault> {
        self.known(datastore)?;
        let bad = |m: String| (Code::BadValue, m);
        if edits.is_empty() {
            return Err(bad("`edits` is empty".into()).into());
        }
        let mut list = Vec::new();
        for e in edits {
            let p = path::parse_path(&e.path).map_err(bad)?;
            if e.kind.has_payload() != e.payload.is_some() {
                let what = if e.kind.has_payload() {
                    "needs a `payload`"
                } else {
                    "has no `payload`"
                };
                return Err(bad(format!("`{}` {what}", e.kind.as_str())).into());
            }
            list.push((e.kind, p, e.payload));
        }
        // The registrations and the kind of each node say who writes it
        // (docs/write-rule-design.md).
        let mut open = false;
        let schema = self.schema_for(datastore);
        for (_, p, payload) in &list {
            let refusal = match self.owners_only_node(peer, datastore, p, payload.as_ref()) {
                None => {
                    open = true;
                    continue;
                }
                Some((_, Some(o))) if o.iter().any(|o| o == peer) => {
                    // the state of the peer, and perhaps configuration with it
                    let config = |v| config::has_config(schema?, p, v).then_some(());
                    open |= payload.as_ref().and_then(config).is_some();
                    continue;
                }
                Some((at, Some(_))) => (at, "owned by another peer"),
                Some((at, None)) => (at, "no owner registered for this node"),
            };
            // with `ignore`, the hub drops the whole edit
            return if ignore {
                Ok(Edited::DONE)
            } else {
                Err(not_owner(&refusal.0, refusal.1))
            };
        }
        // An owner tells a change of the configuration at its own paths. A lock does not
        // stop it (docs/owner-edit-design.md).
        let push = self.is_push(peer, datastore, &list);
        if open && !push {
            self.unlocked_for(peer, datastore)?;
        }
        // the hub handles one message at a time, so no change comes between this and the edit
        if if_version.is_some_and(|v| v != self.version(datastore)) {
            let m = format!("`{datastore}` changed since the version of the edit");
            return Err((Code::VersionMismatch, m).into());
        }
        let writer = Writer {
            peer,
            reg: None,
            ignore,
            fact: false,
        };
        if push {
            match self.cfg.owner_edit {
                OwnerEdit::Accept => {
                    let writer = Some(Writer {
                        fact: true,
                        ..writer
                    });
                    let taken = self.accept_push(out, peer, datastore, &list, writer, before, now);
                    return taken.map(Edited::Done);
                }
                // the other owners examine and apply it, also without a schema
                OwnerEdit::Ask => open = true,
            }
        }
        let mut trial = None;
        if open {
            self.loaded_for(peer, datastore, &list)?;
            self.ready_for(peer, datastore, &list)?;
            self.no_txn_for(datastore)?;
            let then = txn::After::Edit { before, ignore };
            match self.txn_start(out, asks, peer, datastore, &list, then, now)? {
                txn::Started::Yes => return Ok(Edited::Later),
                txn::Started::No(tree) => trial = tree,
            }
        }
        let applied = self.apply(out, datastore, &list, Some(writer), before, trial, now)?;
        if applied.changed {
            self.changed(out, datastore, applied.replay, now);
        }
        Ok(Edited::DONE)
    }

    /// True if `list` of `peer` is a push: each entry is at a node that an active owner
    /// registration of the peer has, and with a schema one entry at least has
    /// configuration or can take configuration away. A more exact owner does not hide the node, with a schema and without
    /// one (docs/owner-edit-design.md).
    fn is_push(&self, peer: &str, datastore: &str, list: &[Entry]) -> bool {
        let schema = self.schema_for(datastore);
        let mine = |r: &&owner_regs::OwnerReg| r.datastore == datastore && !r.waits;
        let has = |p: &[String]| {
            let mut regs = self.owner_regs.of(peer).filter(mine);
            regs.any(|r| r.exact(p).is_some())
        };
        if !list.iter().all(|e| has(&e.1)) {
            return false;
        }
        let Some(schema) = schema else {
            return true;
        };
        // a `replace` also takes away the configuration that its payload does not have
        let config = |(kind, p, payload): &Entry| match payload {
            Some(v) if *kind != crate::ipc::op::EditKind::Replace => {
                config::has_config(schema, p, v)
            }
            _ => config::part(schema, p) != config::Part::State,
        };
        list.iter().any(config)
    }

    /// Take the push `list` of `peer` as a fact: the program applied it. The check is the
    /// small one. The result has the errors of the check of the whole datastore, as
    /// warnings. The other owners of the nodes get the change as an `apply`, and the hub
    /// does not wait for them (docs/owner-edit-design.md). While the owners apply another
    /// change, the hub does not take the push: it keeps the paths, and the result is the
    /// warning `in_use`.
    #[allow(clippy::too_many_arguments)]
    fn accept_push(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        list: &[Entry],
        writer: Option<Writer>,
        before: bool,
        now: Instant,
    ) -> Result<Vec<Fault>, Fault> {
        // The owners apply another change now, and the hub cannot tell which value the
        // program applied last. It asks the program when that change ends.
        if let Err(mut busy) = self.no_txn_for(datastore) {
            let paths = list.iter().map(|e| e.1.clone());
            self.keep_push(datastore, peer, paths);
            busy.message += ". The hub asks for the data when the change ends";
            return Ok(vec![busy]);
        }
        let touched: Vec<Vec<String>> = list.iter().map(|e| e.1.clone()).collect();
        let other = |c: &&owner_regs::OwnerReg| c.peer != peer;
        let takers = |p: &Vec<String>| self.owner_regs.takers(datastore, p);
        let others = touched.iter().any(|p| takers(p).iter().any(other));
        let store = self.stores.get_mut(datastore).expect("known datastore");
        let old = others.then(|| store.tree().clone());
        store.syntax_only(true);
        let applied = self.apply(out, datastore, list, writer, before, None, now);
        let store = self.stores.get_mut(datastore).expect("known datastore");
        store.syntax_only(false);
        let applied = applied?;
        if !applied.changed {
            return Ok(Vec::new());
        }
        self.changed(out, datastore, applied.replay, now);
        if let Some(old) = old {
            self.tell_fact(out, peer, datastore, &old, &touched, now);
        }
        Ok(self.whole_check(datastore))
    }

    /// Change the store, and tell the subscribers. True if something changed. `trial` is
    /// the result of [`Backend::trial`] with `list`, if the caller has it. The store takes its
    /// tree if no data of another owner is below a path of `list`
    /// (docs/transaction-design.md).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        list: &[Entry],
        owner: Option<Writer>,
        before_edit: bool,
        trial: Option<store::Trial>,
        now: Instant,
    ) -> Result<Applied, Fault> {
        // a candidate that follows this datastore gets what the edit changes
        let follows = self.follower(datastore).is_some();
        // the data of a lost owner is not of the owner that gives its data
        let gives = owner.is_some_and(|w| w.reg.is_some());
        let lost = match gives {
            true => self.away_paths(datastore),
            false => Vec::new(),
        };
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let owner_regs = &self.owner_regs;
        let schema = s.schema_shared();
        // Most edits have no data of another owner below their paths: no owner registration
        // of another peer, and with a schema no state.
        let owner = owner.filter(|w| {
            let state = schema.as_deref().is_some_and(|s| {
                let config = |e: &Entry| config::part(s, &e.1) == config::Part::Config;
                !list.iter().all(config)
            });
            state
                || w.reg.is_some()
                || owner_regs.others_below(w, datastore, list.iter().map(|e| &e.1))
        });
        let Some(writer) = owner else {
            // the tree of a trial of these entries is the result of this edit
            let done = match trial.and_then(|t| s.adopt(t, list)) {
                Some(done) => done,
                None => s.edit_owned(list, None, before_edit),
            };
            let done = done.map_err(refused)?;
            let applied = Applied::with(&done, follows);
            let stay = marks_of_lists(s.as_ref(), &done);
            self.notify(out, datastore, done, now);
            for m in stay {
                self.notify_stale(out, datastore, &m, now);
            }
            return Ok(applied);
        };
        // Without a schema, a path without an owner is of each peer. With a schema, the
        // configuration is of each peer, and the state is of its owner. Without a schema,
        // a write at the path of another owner comes here after that owner applied it.
        let own = |e: &Entry| {
            let all = owner_regs.owners(datastore, &e.1);
            all.iter().any(|o| !o.waits && o.peer == writer.peer)
        };
        let agreed = schema.is_none() && !writer.fact && !list.iter().all(own);
        // No owner examined a fact. It opens only its entries at the path of another owner:
        // an entry at a path of the writer does not change the data of that owner.
        let opened: Vec<&Vec<String>> = match writer.fact && schema.is_none() {
            true => list.iter().filter(|e| !own(e)).map(|e| &e.1).collect(),
            false => Vec::new(),
        };
        let zones = owner_regs.zones(&writer, datastore, schema.is_none(), agreed, &lost);
        let zone = |path: &[String]| match schema.as_deref().map(|s| config::part(s, path)) {
            None if opened.iter().any(|p| starts_with(path, p)) => Zone::Own,
            None | Some(config::Part::State) => zones.zone(path),
            // the owner that gives its data does not change that of another owner
            Some(_) if gives => zones.zone(path),
            Some(config::Part::Config) => Zone::Own,
            Some(config::Part::Both) => match zones.zone(path) {
                Zone::Own => Zone::Own,
                _ => Zone::Mixed,
            },
        };
        // the paths with the data of another owner below them
        let above: Vec<&Vec<String>> = list
            .iter()
            .map(|e| &e.1)
            .filter(|p| zone(p) == Zone::Mixed)
            .collect();
        let marked = |s: &mut Box<dyn Backend>| -> Vec<Vec<String>> {
            let marks = above.iter().flat_map(|p| s.stale_marks(p));
            marks
                .filter(|m| above.iter().any(|p| m.len() > p.len() && starts_with(m, p)))
                .collect()
        };
        let before = marked(s);
        let guard = Guard {
            zone: &zone,
            ignore: writer.ignore,
        };
        let done = s
            .edit_owned(list, Some(&guard), before_edit)
            .map_err(refused)?;
        // a subscriber clears its marks below a change, so it hears of the marks that stay
        let mut stay: Vec<Vec<String>> = marked(s)
            .into_iter()
            .filter(|m| before.contains(m))
            .collect();
        stay.extend(marks_of_lists(s.as_ref(), &done));
        let applied = Applied::with(&done, follows);
        self.notify(out, datastore, done, now);
        for m in stay {
            self.notify_stale(out, datastore, &m, now);
        }
        Ok(applied)
    }
}

/// The stale marks at the lists of `done` that the hub still has. A subscriber gets such a list
/// again as a whole, and clears its marks there.
fn marks_of_lists(s: &dyn Backend, done: &[store::Done]) -> BTreeSet<Vec<String>> {
    let lists = done
        .iter()
        .filter_map(|d| Some(&d.path[..d.list.as_ref()?.len]));
    let marks = lists.flat_map(|list| {
        let marks = s.stale_marks(list).into_iter();
        marks.filter(move |m| starts_with(m, list))
    });
    marks.collect()
}

/// What [`Hub::apply`] did.
pub(super) struct Applied {
    /// Something changed.
    pub changed: bool,
    /// What changed, as entries of an edit: a removal for each node that went, and a merge
    /// for each value that was written. Only if a candidate follows the datastore
    /// (docs/candidate-design.md).
    pub replay: Option<Vec<Entry>>,
}

impl Applied {
    fn with(done: &[store::Done], follows: bool) -> Applied {
        let entry = |d: &store::Done| match (d.delete, &d.payload) {
            (true, _) => Some((crate::ipc::op::EditKind::Remove, d.path.clone(), None)),
            (false, Some(v)) => Some((
                crate::ipc::op::EditKind::Merge,
                d.path.clone(),
                Some(v.clone()),
            )),
            (false, None) => None,
        };
        Applied {
            changed: !done.is_empty(),
            replay: follows.then(|| done.iter().filter_map(entry).collect()),
        }
    }
}

/// The refusal of a write at `path` by a peer that is not the owner.
fn not_owner(path: &str, message: &str) -> Fault {
    Fault {
        code: Code::NotOwner,
        message: message.into(),
        detail: Some(Box::new(ErrorDetail {
            error_path: Some(path.to_owned()),
            ..ErrorDetail::default()
        })),
    }
}

/// The answer for an edit that the store refused.
pub(crate) fn refused(e: EditError) -> Fault {
    let (code, detail) = match &e {
        EditError::Exists(p) => (
            Code::Exists,
            Some(Box::new(ErrorDetail::new("data-exists", p))),
        ),
        EditError::Missing(p) => (
            Code::Missing,
            Some(Box::new(ErrorDetail::new("data-missing", p))),
        ),
        EditError::Bad(_, d) => (Code::BadValue, d.clone()),
        EditError::Invalid(_, d) => (Code::Invalid, d.clone()),
        EditError::NotOwner(p) => (
            Code::NotOwner,
            Some(Box::new(ErrorDetail {
                error_path: Some(p.clone()),
                ..ErrorDetail::default()
            })),
        ),
    };
    Fault {
        code,
        message: e.message(),
        detail,
    }
}
