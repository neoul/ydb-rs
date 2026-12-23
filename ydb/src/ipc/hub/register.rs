//! `register` and `unregister`: what a peer does at a path (docs/register-design.md).
//!
//! A registration with the role `owner` makes one owner registration, and one with the role
//! `subscriber` makes one subscription. Both have the number of the registration.

use super::owner_regs::OwnerReg;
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
            more_paths,
            roles,
            handles,
            priority,
            on_lost,
            preempt,
            restore,
            refresh_ms,
            group,
            initial,
            tags,
            schema,
        } = op
        else {
            return;
        };
        let owner = roles.contains(&RegRole::Owner);
        let subscriber = roles.contains(&RegRole::Subscriber);
        // An owner with more than one path, or with a pattern, only examines and applies.
        if owner && (!more_paths.is_empty() || path::parse_path(&path).is_err()) {
            let known = self.subs.has(conn, reg)
                || self.owner_regs.registered(peer, reg).is_some()
                || self.txns.registered(peer, reg);
            let checked = match known {
                true => Err(bad(format!("registration {reg} exists"))),
                false => {
                    let state = !on_lost.is_empty() || refresh_ms.is_some() || !preempt;
                    let all = std::iter::once(&path).chain(&more_paths);
                    let made = self.paths_reg(
                        peer, reg, &datastore, all, &roles, &handles, priority, state,
                    );
                    made.and_then(|mut r| {
                        self.one_group(peer, &datastore, &r.paths, group.as_deref())?;
                        r.group = group.clone();
                        Ok(r)
                    })
                }
            };
            let result = checked.map(|r| {
                self.txns.add(r);
                None
            });
            return self.reply(out, conn, Some(id), result, now);
        }
        let checked = (|| {
            let owned = self.owner_regs.registered(peer, reg).is_some();
            if self.subs.has(conn, reg) || owned || self.txns.registered(peer, reg) {
                return Err(bad(format!("registration {reg} exists")));
            }
            self.known(&datastore)?;
            // the subscription must not fail after the owner registration is there
            let sub = match subscriber {
                true => Some(self.checked_sub(conn, reg, &datastore, &path, tags)?),
                false => None,
            };
            if !owner {
                let none = handles.is_empty() && on_lost.is_empty() && refresh_ms.is_none();
                if !none || priority != 0 || !preempt || restore {
                    let m = "`handles`, `priority`, `on_lost`, `preempt`, `restore` and \
                             `refresh_ms` are for the role `owner`";
                    return Err(bad(m));
                }
                return Ok((sub, None));
            }
            if on_lost.contains(&LostMark::Refuse) {
                return Err(bad("`refuse` in `on_lost` is not built"));
            }
            let refreshes = handles.contains(&Handle::Refresh);
            let changes = handles.contains(&Handle::Check) || handles.contains(&Handle::Apply);
            // The owner of a path in a datastore that each peer writes examines and applies
            // the changes. It does not write the data, so the fields for its data are not
            // for it (docs/transaction-design.md).
            let shared = self.each_peer_writes(&datastore);
            if changes && !(shared && self.schema_for(&datastore).is_some()) {
                let m = "`check` and `apply` in `handles` need a datastore with a schema \
                         and the write permission `any`";
                return Err(bad(m));
            }
            let state = refreshes || refresh_ms.is_some() || !on_lost.is_empty();
            // `restore` is not refused: a peer that connects again sets it, and the peer
            // does not know the write permission. It does nothing here.
            if shared && (state || !preempt) {
                let m = format!(
                    "`refresh`, `refresh_ms`, `on_lost` and `preempt: false` are not for \
                     `{datastore}`: its write permission is `any`"
                );
                return Err(bad(m));
            }
            if refresh_ms.is_some() && !refreshes {
                return Err(bad("`refresh_ms` needs `refresh` in `handles`"));
            }
            let p = path::parse_path(&path).map_err(bad)?;
            if self.owner_regs.has(peer, &datastore, &p) {
                return Err(bad(format!(
                    "the peer owns `{path}` with another registration"
                )));
            }
            let on_lost = match on_lost.first() {
                Some(LostMark::Remove) => OnLost::Remove,
                Some(LostMark::Keep) => OnLost::Keep,
                // the data is not the data of the owner
                None if shared => OnLost::Keep,
                _ => OnLost::Stale,
            };
            if refreshes && refresh_ms.is_none() {
                return Err(bad("`refresh` in `handles` needs `refresh_ms`"));
            }
            let pattern = p.iter().cloned().map(path::Seg::Lit).collect();
            self.one_group(peer, &datastore, &[pattern], group.as_deref())?;
            Ok((sub, Some((p, on_lost, refresh_ms))))
        })();
        let (sub, owner_reg) = match checked {
            Ok(parts) => parts,
            Err(e) => return self.reply(out, conn, Some(id), Err(e), now),
        };
        if let Some((p, on_lost, refresh_ms)) = owner_reg {
            // A hub that started a short time ago has no owners from before. Each peer
            // connects again then, and the first one is not the owner from before. So the
            // hub follows the priority for that time (docs/preempt-design.md).
            let grace = Duration::from_millis(self.cfg.preempt_grace_ms);
            let young = now.saturating_duration_since(self.started) < grace;
            let yields = restore && !preempt && !young;
            let owner_reg = OwnerReg {
                peer: peer.to_owned(),
                datastore: datastore.clone(),
                path: p,
                priority,
                on_lost,
                refresh_ms,
                reg,
                group,
                calls: handles.contains(&Handle::Call),
                checks: handles.contains(&Handle::Check),
                applies: handles.contains(&Handle::Apply),
                waits: yields,
                seq: 0,
            };
            let told = match self.add_owner(owner_reg) {
                Ok(told) => told,
                Err(e) => return self.reply(out, conn, Some(id), Err(e), now),
            };
            // The state of the owner comes before the reply. So a peer that registers
            // again knows the state when all the replies are there.
            self.tell_owners(out, told, now);
        }
        let Some(sub) = sub else {
            return self.reply(out, conn, Some(id), Ok::<_, Fault>(None), now);
        };
        let options = read::SubOptions {
            initial,
            tags,
            schema,
        };
        self.subscribe(out, id, sub, &path, options, now);
    }

    /// One path has the owner registrations of one group only (docs/write-rule-design.md).
    /// A peer without a group is a group of its own.
    fn one_group(
        &self,
        peer: &str,
        datastore: &str,
        paths: &[Vec<path::Seg>],
        group: Option<&str>,
    ) -> Result<(), Refusal> {
        let at = |p: &[path::Seg]| paths.iter().any(|q| path::same_pattern(p, q));
        let fixed = self.owner_regs.all().filter(|c| c.datastore == datastore);
        let fixed = fixed.filter(|c| {
            let p: Vec<path::Seg> = c.path.iter().cloned().map(path::Seg::Lit).collect();
            at(&p)
        });
        let fixed = fixed.map(|c| (&c.peer, &c.group));
        let more = self.txns.all().filter(|c| c.datastore == datastore);
        let more = more.filter(|c| c.paths.iter().any(|p| at(p)));
        let more = more.map(|c| (&c.peer, &c.group));
        for (other, theirs) in fixed.chain(more) {
            if other != peer && (group.is_none() || theirs.as_deref() != group) {
                let m = "a peer of another group owns the path";
                return Err((Code::Denied, m.into()));
            }
        }
        Ok(())
    }

    /// The owner registration `reg` of `peer` with the paths `paths`, if it follows the rules
    /// (docs/register-design.md). `state` tells that the request has a field for the data
    /// of an owner.
    #[allow(clippy::too_many_arguments)]
    fn paths_reg<'p>(
        &self,
        peer: &str,
        reg: u64,
        datastore: &str,
        paths: impl Iterator<Item = &'p String>,
        roles: &[RegRole],
        handles: &[Handle],
        priority: i64,
        state: bool,
    ) -> Result<txn::PathsReg, Refusal> {
        self.known(datastore)?;
        let only = |h: &Handle| matches!(h, Handle::Call | Handle::Check | Handle::Apply);
        if roles.contains(&RegRole::Subscriber) || handles.is_empty() || !handles.iter().all(only) {
            let m = "an owner with more than one path, or with a pattern, has the role \
                     `owner` only, and `call`, `check` or `apply` in `handles` only";
            return Err(bad(m));
        }
        if !(self.each_peer_writes(datastore) && self.schema_for(datastore).is_some()) {
            let m = "`check` and `apply` in `handles` need a datastore with a schema \
                     and the write permission `any`";
            return Err(bad(m));
        }
        if state {
            let m = "`refresh_ms`, `on_lost` and `preempt: false` are not for an owner that \
                     only examines and applies";
            return Err(bad(m));
        }
        let mut all: Vec<Vec<path::Seg>> = Vec::new();
        let mut texts = Vec::new();
        for text in paths {
            texts.push(text.clone());
            let pattern = path::parse_pattern(text).map_err(bad)?;
            if pattern.contains(&path::Seg::Any) {
                return Err(bad(format!(
                    "`{text}`: `**` is not for an owner. A path names the node and all below it"
                )));
            }
            self.in_schema(datastore, &pattern)?;
            if all.iter().any(|p| nodes::overlap(p, &pattern)) {
                return Err(bad(format!(
                    "`{text}` can match a node of another path of the registration"
                )));
            }
            all.push(pattern);
        }
        Ok(txn::PathsReg {
            peer: peer.to_owned(),
            datastore: datastore.to_owned(),
            reg,
            priority,
            group: None,
            calls: handles.contains(&Handle::Call),
            checks: handles.contains(&Handle::Check),
            applies: handles.contains(&Handle::Apply),
            paths: all,
            texts,
        })
    }

    /// End the registration `reg` of the connection: its owner registration and its subscription.
    pub(super) fn unregister(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        reg: u64,
        now: Instant,
    ) -> Result<Vec<Held>, Refusal> {
        if self.txns.unregister(peer, reg) {
            return Ok(Vec::new());
        }
        let subscribed = self.subs.remove(conn, reg);
        let owner_reg = self.owner_regs.registered(peer, reg);
        let at = owner_reg.map(|c| (c.datastore.clone(), path::to_string(&c.path)));
        match at {
            Some((datastore, path)) => self.end_owner(out, peer, &datastore, &path, now),
            None if subscribed => Ok(Vec::new()),
            None => Err(bad(format!("no registration {reg}"))),
        }
    }
}
