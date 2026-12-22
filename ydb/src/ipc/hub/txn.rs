//! The owners of a path examine and apply a change before the datastore has it
//! (docs/apply-plan.md).

use super::requests::MAX_TIMEOUT_MS;
use super::*;
use crate::ipc::message::Fault;

impl Hub {
    /// The time that the owners have for a change of `datastore`: `timeout_ms` of the
    /// request, or the setting of the hub. A datastore that only the owner writes has no
    /// such time.
    pub(super) fn txn_time(
        &self,
        datastore: &str,
        timeout_ms: Option<u64>,
    ) -> Result<Duration, Fault> {
        let ms = timeout_ms.unwrap_or(self.cfg.txn_timeout_ms);
        if self.each_peer_writes(datastore) && !(1..=MAX_TIMEOUT_MS).contains(&ms) {
            let m = format!("`timeout_ms` must be 1..{MAX_TIMEOUT_MS}");
            return Err((Code::BadValue, m).into());
        }
        Ok(Duration::from_millis(ms))
    }
}
