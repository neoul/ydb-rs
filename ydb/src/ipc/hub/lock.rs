//! The write permission of a datastore, and the lock of an `any` datastore
//! (docs/any-datastore-design.md, RFC 6241 §7.5 and §7.6).

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;

/// The write permission of a datastore.
pub(super) enum Permission {
    /// Only the owner of a path writes it.
    Owner,
    /// Each peer writes, unless another peer holds the lock.
    Any {
        /// The id of the peer that holds the lock.
        holder: Option<String>,
    },
}

impl Hub {
    /// The role `owner` of `register`, `event` and `call` are for `owner` datastores.
    pub(super) fn owner_only(&self, datastore: &str) -> Result<(), (Code, String)> {
        self.known(datastore)?;
        match self.permissions.get(datastore) {
            Some(Permission::Any { .. }) => Err((
                Code::BadValue,
                format!("`{datastore}` has no owners: its write permission is `any`"),
            )),
            _ => Ok(()),
        }
    }

    /// The holder of the lock of an `any` datastore.
    fn holder(&mut self, datastore: &str) -> Result<&mut Option<String>, (Code, String)> {
        self.known(datastore)?;
        match self.permissions.get_mut(datastore) {
            Some(Permission::Any { holder }) => Ok(holder),
            _ => Err((
                Code::BadValue,
                format!("`{datastore}` has no lock: its write permission is `owner`"),
            )),
        }
    }

    /// The refusal that names the holder of a lock.
    fn held(&self, code: Code, holder: &str, datastore: &str) -> Fault {
        let name = self.dir.get(holder).map_or("?", |r| r.name.as_str());
        Fault {
            code,
            message: format!("`{name}` ({holder}) holds the lock of `{datastore}`"),
            // RFC 6241 Appendix A: `lock-denied` gives the session that holds the lock
            detail: Some(Box::new(ErrorDetail {
                error_info: vec![("session-id".into(), holder.into())],
                ..ErrorDetail::default()
            })),
        }
    }

    /// May `peer` change the `any` datastore? Not while another peer holds the lock.
    pub(super) fn unlocked_for(&mut self, peer: &str, datastore: &str) -> Result<(), Fault> {
        match self.holder(datastore)?.clone() {
            Some(h) if h != peer => Err(self.held(Code::InUse, &h, datastore)),
            _ => Ok(()),
        }
    }

    pub(super) fn lock(&mut self, peer: &str, datastore: &str) -> Result<(), Fault> {
        // RFC 6241 §7.5: not a candidate with changes
        if self.dirty.contains(datastore) && self.holder(datastore)?.is_none() {
            let m = format!("`{datastore}` has changes that are not committed");
            return Err((Code::LockDenied, m).into());
        }
        let holder = self.holder(datastore)?;
        match holder.clone() {
            None => {
                *holder = Some(peer.to_owned());
                Ok(())
            }
            Some(h) => Err(self.held(Code::LockDenied, &h, datastore)),
        }
    }

    pub(super) fn unlock(&mut self, peer: &str, datastore: &str) -> Result<(), Fault> {
        let holder = self.holder(datastore)?;
        match holder.clone() {
            Some(h) if h == peer => {
                *holder = None;
                Ok(())
            }
            Some(h) => Err(self.held(Code::LockDenied, &h, datastore)),
            None => Err((Code::LockDenied, format!("`{datastore}` is not locked")).into()),
        }
    }

    /// Free the locks of a peer whose connection ended; the names of the datastores.
    pub(super) fn unlock_all(&mut self, peer: &str) -> Vec<String> {
        let mut freed = Vec::new();
        for (name, p) in &mut self.permissions {
            if let Permission::Any { holder } = p {
                if holder.as_deref() == Some(peer) {
                    *holder = None;
                    freed.push(name.clone());
                }
            }
        }
        freed
    }
}
