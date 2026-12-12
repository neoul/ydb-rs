//! Writing: the owner check and the change of the stored content.

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;
use crate::ipc::op::Change;

impl Hub {
    /// The owner check of an edit or an event.
    pub(super) fn may_write(
        &self,
        peer: &str,
        datastore: &str,
        path: &[String],
    ) -> Result<(), (Code, String)> {
        match self.claims.owner(datastore, path) {
            None => Err((Code::NotOwner, "no provider claims this path".into())),
            Some(o) if o.peer != peer => Err((
                Code::NotOwner,
                format!("`{}` is owned by another peer", path::to_string(path)),
            )),
            Some(_) if self.claims.foreign_below(peer, datastore, path) => Err((
                Code::NotOwner,
                "another peer owns data below this path".into(),
            )),
            Some(_) => Ok(()),
        }
    }

    /// Apply the entries of an `edit`: all of them, or none.
    pub(super) fn edit(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        edits: Vec<Change>,
        ignore: bool,
        now: Instant,
    ) -> Result<(), Fault> {
        self.known(datastore)?;
        let bad = |m: String| (Code::BadRequest, m);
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
                    return if ignore { Ok(()) } else { Err(e.into()) };
                }
            }
        }
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let done = s.edit(&list).map_err(|e| {
            let (code, detail) = match &e {
                EditError::Exists(p) => (
                    Code::Invalid,
                    Some(Box::new(ErrorDetail::new("data-exists", p))),
                ),
                EditError::Missing(p) => (
                    Code::Invalid,
                    Some(Box::new(ErrorDetail::new("data-missing", p))),
                ),
                EditError::Bad(_) => (Code::BadRequest, None),
                EditError::Invalid(_, d) => (Code::Invalid, d.clone()),
                EditError::Storage(_) => (Code::StorageFailed, None),
            };
            Fault {
                code,
                message: e.message(),
                detail,
            }
        })?;
        for d in done {
            self.notify(out, datastore, &d.path, d.delete, d.payload, now);
        }
        Ok(())
    }
}
