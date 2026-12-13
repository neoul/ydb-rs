//! Writing: the owner check and the change of the stored content.

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;
use crate::ipc::op::Change;
use store::Entry;

impl Hub {
    /// The owner check of an edit or an event.
    pub(super) fn may_write(
        &self,
        peer: &str,
        datastore: &str,
        path: &[String],
    ) -> Result<(), Fault> {
        let refuse = |message: &str| Fault {
            code: Code::NotOwner,
            message: message.into(),
            detail: Some(Box::new(ErrorDetail {
                error_path: Some(path::to_string(path)),
                ..ErrorDetail::default()
            })),
        };
        match self.claims.owner(datastore, path) {
            None => Err(refuse("no provider claims this path")),
            Some(o) if o.peer != peer => Err(refuse("owned by another peer")),
            Some(_) if self.claims.foreign_below(peer, datastore, path) => {
                Err(refuse("another peer owns data below this path"))
            }
            Some(_) => Ok(()),
        }
    }

    /// The version of the known datastore `datastore`, as peers see it.
    pub(super) fn version(&self, datastore: &str) -> String {
        format!("{}-{}", self.run, self.stores[datastore].version())
    }

    /// Apply the entries of an `edit`: all of them, or none.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn edit(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        edits: Vec<Change>,
        ignore: bool,
        if_version: Option<&str>,
        now: Instant,
    ) -> Result<(), Fault> {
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
        if let Some(Permission::Any { .. }) = self.permissions.get(datastore) {
            self.unlocked_for(peer, datastore)?;
        } else {
            for (_, p, _) in &list {
                if let Err(e) = self.may_write(peer, datastore, p) {
                    return if ignore { Ok(()) } else { Err(e) };
                }
            }
        }
        // the hub handles one message at a time, so no change comes between this and the edit
        if if_version.is_some_and(|v| v != self.version(datastore)) {
            let m = format!("`{datastore}` changed since the version of the edit");
            return Err((Code::VersionMismatch, m).into());
        }
        if self.apply(out, datastore, &list, now)? {
            self.changed(out, datastore, now);
        }
        Ok(())
    }

    /// Change the store, and tell the subscribers. True if something changed.
    pub(super) fn apply(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        list: &[Entry],
        now: Instant,
    ) -> Result<bool, Fault> {
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let done = s.edit(list).map_err(refused)?;
        let changed = !done.is_empty();
        for d in done {
            self.notify(out, datastore, &d.path, d.delete, d.payload, now);
        }
        Ok(changed)
    }
}

/// The answer for an edit that the store refused.
pub(super) fn refused(e: EditError) -> Fault {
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
    };
    Fault {
        code,
        message: e.message(),
        detail,
    }
}
