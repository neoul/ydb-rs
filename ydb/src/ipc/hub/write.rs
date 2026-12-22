//! Writing: the owner check and the change of the stored content.

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;
use crate::ipc::op::Change;
use owner_regs::Zone;
use path::starts_with;
use store::{Entry, Guard};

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
        let refuse = |message: &str| Fault {
            code: Code::NotOwner,
            message: message.into(),
            detail: Some(Box::new(ErrorDetail {
                error_path: Some(path::to_string(path)),
                ..ErrorDetail::default()
            })),
        };
        match self.owner_regs.owner(datastore, path) {
            None => Err(refuse("no provider owns this path")),
            Some(o) if o.peer != peer => Err(refuse("owned by another peer")),
            Some(_) if below && self.owner_regs.foreign_below(peer, datastore, path) => {
                Err(refuse("another peer owns data below this path"))
            }
            Some(_) => Ok(()),
        }
    }

    /// The version of the known datastore `datastore`, as peers see it.
    pub(super) fn version(&self, datastore: &str) -> String {
        format!("{}-{}", self.run, self.stores[datastore].version())
    }

    /// Apply the entries of an `edit`: all of them, or none. `Ok(true)`: the owners of the
    /// paths examine and apply the change first, and the reply to `asks` comes later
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
    ) -> Result<bool, Fault> {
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
        let mut owner = None;
        if let Some(Permission::Any { .. }) = self.permissions.get(datastore) {
            self.unlocked_for(peer, datastore)?;
        } else {
            for (_, p, _) in &list {
                if let Err(e) = self.may_write(peer, datastore, p, false) {
                    return if ignore { Ok(false) } else { Err(e) };
                }
            }
            owner = Some((peer, ignore));
        }
        // the hub handles one message at a time, so no change comes between this and the edit
        if if_version.is_some_and(|v| v != self.version(datastore)) {
            let m = format!("`{datastore}` changed since the version of the edit");
            return Err((Code::VersionMismatch, m).into());
        }
        if owner.is_none() {
            self.txn_free(datastore)?;
            let then = txn::After::Edit { before };
            if self.txn_start(out, asks, peer, datastore, &list, then, now)? {
                return Ok(true);
            }
        }
        if self.apply(out, datastore, &list, owner, before, now)? {
            self.changed(out, datastore, now);
        }
        Ok(false)
    }

    /// Change the store, and tell the subscribers. True if something changed.
    pub(super) fn apply(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        list: &[Entry],
        owner: Option<(&str, bool)>,
        before_edit: bool,
        now: Instant,
    ) -> Result<bool, Fault> {
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let owner_regs = &self.owner_regs;
        // most edits have no owner registration of another peer below their paths
        let owner = owner.filter(|(peer, _)| {
            owner_regs.others_below(peer, datastore, list.iter().map(|e| &e.1))
        });
        let Some((peer, ignore)) = owner else {
            let done = s.edit_owned(list, None, before_edit).map_err(refused)?;
            let changed = !done.is_empty();
            for d in done {
                self.notify(out, datastore, &d.path, d.delete, d.payload, now);
            }
            return Ok(changed);
        };
        let zones = owner_regs.zones(peer, datastore);
        let zone = |path: &[String]| zones.zone(path);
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
            ignore,
        };
        let done = s
            .edit_owned(list, Some(&guard), before_edit)
            .map_err(refused)?;
        // a subscriber clears its marks below a change, so it hears of the marks that stay
        let stay: Vec<Vec<String>> = marked(s)
            .into_iter()
            .filter(|m| before.contains(m))
            .collect();
        let changed = !done.is_empty();
        for d in done {
            self.notify(out, datastore, &d.path, d.delete, d.payload, now);
        }
        for m in stay {
            self.notify_stale(out, datastore, &m, now);
        }
        Ok(changed)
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
        EditError::Storage(_) => (Code::StorageFailed, None),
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
