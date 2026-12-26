//! The lock of a datastore (docs/lock-design.md, RFC 6241 §7.5 and §7.6). It stops
//! the peers that write what each peer can write. It does not stop an owner that writes its
//! state (docs/write-rule-design.md).

use super::*;
use crate::error::ErrorDetail;
use crate::ipc::message::Fault;

impl Hub {
    /// The holder of the lock of `datastore`.
    fn holder(&mut self, datastore: &str) -> Result<&mut Option<String>, (Code, String)> {
        self.known(datastore)?;
        Ok(self.locks.entry(datastore.to_owned()).or_default())
    }

    /// The refusal that names the holder of a lock.
    fn held(&self, code: Code, holder: &str, datastore: &str) -> Fault {
        let name = self.dir.get(holder).map_or("?", |r| r.name.as_str());
        Fault {
            code,
            message: format!("`{name}` ({holder}) holds the lock of `{datastore}`"),
            // RFC 6241 Appendix A: `lock-denied` gives the session that holds the lock
            detail: Some(Box::new(ErrorDetail {
                // `in_use` has other causes. This tag tells that a lock is the cause.
                error_app_tag: (code == Code::InUse).then(|| "locked".to_owned()),
                error_info: vec![("session-id".into(), holder.into())],
                ..ErrorDetail::default()
            })),
        }
    }

    /// May `peer` change what each peer writes in the datastore? Not while another peer
    /// holds the lock.
    pub(super) fn unlocked_for(&mut self, peer: &str, datastore: &str) -> Result<(), Fault> {
        match self.holder(datastore)?.clone() {
            Some(h) if h != peer => Err(self.held(Code::InUse, &h, datastore)),
            _ => Ok(()),
        }
    }

    pub(super) fn lock(&mut self, peer: &str, datastore: &str) -> Result<(), Fault> {
        // The owners apply a change that the datastore gets when they answer. The holder
        // of a lock must not see that change (RFC 6241 §7.5).
        self.no_txn_for(datastore)?;
        // RFC 6241 §7.5: not a candidate with changes
        if self.candidate_base.contains_key(datastore) && self.holder(datastore)?.is_none() {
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
        for (name, holder) in &mut self.locks {
            if holder.as_deref() == Some(peer) {
                *holder = None;
                freed.push(name.clone());
            }
        }
        freed
    }
}
