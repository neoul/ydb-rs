//! `register` and `unregister`: what a peer does at a path (docs/register-design.md).
//!
//! A registration with the role `owner` makes one claim, and one with the role
//! `subscriber` makes one subscription. Both have the number of the registration.

use super::ownership::Held;
use super::*;
use crate::ipc::op::{Handle, LostMark, OnLost, Role as RegRole};

type Refusal = (Code, String);

fn bad(message: impl Into<String>) -> Refusal {
    (Code::BadValue, message.into())
}

impl Hub {
    /// Handle `op`, which is a `register`. The reply has the id `id`.
    pub(super) fn register(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        id: u64,
        op: Operation,
        now: Instant,
    ) {
        let Operation::Register {
            reg,
            datastore,
            path,
            roles,
            handles,
            priority,
            on_lost,
            preempt,
            restore,
            refresh_ms,
            initial,
            tags,
            schema,
        } = op
        else {
            return;
        };
        let owner = roles.contains(&RegRole::Owner);
        let subscriber = roles.contains(&RegRole::Subscriber);
        let checked = (|| {
            if self.subs.has(conn, reg) || self.claims.registered(peer, reg).is_some() {
                return Err(bad(format!("registration {reg} exists")));
            }
            self.known(&datastore)?;
            if !owner {
                let none = handles.is_empty() && on_lost.is_empty() && refresh_ms.is_none();
                if !none || priority != 0 || !preempt || restore {
                    let m = "`handles`, `priority`, `on_lost`, `preempt`, `restore` and \
                             `refresh_ms` are for the role `owner`";
                    return Err(bad(m));
                }
                return Ok(None);
            }
            self.owner_only(&datastore)?;
            if handles.contains(&Handle::Check) || handles.contains(&Handle::Apply) {
                return Err(bad("`check` and `apply` in `handles` are not built"));
            }
            if on_lost.contains(&LostMark::Refuse) {
                return Err(bad("`refuse` in `on_lost` is not built"));
            }
            let refreshes = handles.contains(&Handle::Refresh);
            if refresh_ms.is_some() && !refreshes {
                return Err(bad("`refresh_ms` needs `refresh` in `handles`"));
            }
            let p = path::parse_path(&path).map_err(bad)?;
            if self.claims.has(peer, &datastore, &p) {
                return Err(bad(format!(
                    "the peer owns `{path}` with another registration"
                )));
            }
            if subscriber {
                // the subscription must not fail after the claim is there
                let pattern = path::parse_pattern(&path).map_err(bad)?;
                self.in_schema(&datastore, &pattern)?;
            }
            let on_lost = match on_lost.first() {
                Some(LostMark::Remove) => OnLost::Remove,
                Some(LostMark::Keep) => OnLost::Keep,
                _ => OnLost::Stale,
            };
            // without `refresh_ms`, the shortest time of the hub is the interval
            let refresh_ms = refreshes.then(|| refresh_ms.unwrap_or(1));
            Ok(Some((p, on_lost, refresh_ms)))
        })();
        let claim = match checked {
            Ok(claim) => claim,
            Err(e) => return self.reply(out, conn, Some(id), Err(e), now),
        };
        if let Some((p, on_lost, refresh_ms)) = claim {
            // as for `claim` (docs/preempt-design.md)
            let grace = Duration::from_millis(self.cfg.preempt_grace_ms);
            let young = now.saturating_duration_since(self.started) < grace;
            let yields = restore && !preempt && !young;
            let r = self.claim(
                peer, &datastore, &path, priority, on_lost, refresh_ms, yields,
            );
            let told = match r {
                Ok(told) => told,
                Err(e) => return self.reply(out, conn, Some(id), Err(e), now),
            };
            if let Some(c) = self.claims.get_mut(peer, &datastore, &p) {
                c.reg = reg;
                c.calls = handles.contains(&Handle::Call);
            }
            // the state of the claim comes before the reply, as for `claim`
            self.tell_owners(out, told, now);
            if !subscriber {
                return self.reply(out, conn, Some(id), Ok::<_, Fault>(None), now);
            }
        }
        let options = read::SubOptions {
            initial,
            tags,
            schema,
        };
        self.subscribe(out, conn, id, reg, &datastore, &path, options, now);
    }

    /// End the registration `reg` of the connection: its claim and its subscription.
    pub(super) fn unregister(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        reg: u64,
        now: Instant,
    ) -> Result<Vec<Held>, Refusal> {
        let subscribed = self.subs.remove(conn, reg);
        let claim = self.claims.registered(peer, reg);
        let at = claim.map(|c| (c.datastore.clone(), path::to_string(&c.path)));
        match at {
            Some((datastore, path)) => self.unclaim(out, peer, &datastore, &path, now),
            None if subscribed => Ok(Vec::new()),
            None => Err(bad(format!("no registration {reg}"))),
        }
    }
}
