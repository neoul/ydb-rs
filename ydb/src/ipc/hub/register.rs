//! `register` and `unregister`: what a peer does at a path (docs/register-design.md).
//!
//! A registration with the role `owner` makes one owner registration, and one with the role
//! `subscriber` makes one subscription. Both have the number of the registration.

use super::owner_regs::OwnerReg;
use super::ownership::Told;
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
        let checked = (|| {
            if self.subs.has(conn, reg) || self.owner_regs.registered(peer, reg).is_some() {
                return Err(bad(format!("registration {reg} exists")));
            }
            self.known(&datastore)?;
            // more than one path, or a pattern, is for the role `owner` only
            let one = more_paths.is_empty() && path::parse_path(&path).is_ok();
            if owner && subscriber && !one {
                let m = "an owner with more than one path, or with a pattern, has the role \
                         `owner` only";
                return Err(bad(m));
            }
            if !owner && !more_paths.is_empty() {
                return Err(bad("more than one path is for the role `owner`"));
            }
            // the subscription must not fail after the owner registration is there
            let sub = match subscriber {
                true => Some(self.checked_sub(conn, reg, &datastore, &path, tags)?),
                false => None,
            };
            if !owner {
                let none = handles.is_empty() && on_lost.is_empty() && refresh_ms.is_none();
                if !none || priority != 0 {
                    let m = "`handles`, `priority`, `on_lost` and `refresh_ms` are for the \
                             role `owner`";
                    return Err(bad(m));
                }
                return Ok((sub, None));
            }
            if on_lost.contains(&LostMark::Refuse) {
                return Err(bad("`refuse` in `on_lost` is not built"));
            }
            let refreshes = handles.contains(&Handle::Refresh);
            let changes = handles.contains(&Handle::Check) || handles.contains(&Handle::Apply);
            if changes && self.schema_for(&datastore).is_none() {
                let m = "`check` and `apply` in `handles` need a datastore with a schema";
                return Err(bad(m));
            }
            if refresh_ms.is_some() && !refreshes {
                return Err(bad("`refresh_ms` needs `refresh` in `handles`"));
            }
            if refreshes && refresh_ms.is_none() {
                return Err(bad("`refresh` in `handles` needs `refresh_ms`"));
            }
            let texts: Vec<String> = std::iter::once(&path).chain(&more_paths).cloned().collect();
            let paths = self.owner_paths(peer, &datastore, &texts)?;
            self.one_group(peer, &datastore, &paths, group.as_deref())?;
            let on_lost = match on_lost.first() {
                Some(LostMark::Remove) => OnLost::Remove,
                Some(LostMark::Keep) => OnLost::Keep,
                _ => OnLost::Stale,
            };
            let owner_reg = OwnerReg {
                peer: peer.to_owned(),
                datastore: datastore.clone(),
                paths,
                texts,
                priority,
                on_lost,
                refresh_ms,
                reg,
                group: group.clone(),
                calls: handles.contains(&Handle::Call),
                checks: handles.contains(&Handle::Check),
                applies: handles.contains(&Handle::Apply),
                waits: false,
                seq: 0,
            };
            Ok((sub, Some(owner_reg)))
        })();
        let (sub, owner_reg) = match checked {
            Ok(parts) => parts,
            Err(e) => return self.reply(out, conn, Some(id), Err(e), now),
        };
        if let Some(mut owner_reg) = owner_reg {
            owner_reg.waits = self.joins(group.as_deref(), peer);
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

    /// The paths `texts` of an owner registration of `peer`, if they follow the rules
    /// (docs/register-design.md): no `**`, a node that the schema has, no two paths that
    /// can match one node, and no path that the peer has in another registration.
    fn owner_paths(
        &self,
        peer: &str,
        datastore: &str,
        texts: &[String],
    ) -> Result<Vec<Vec<path::Seg>>, Refusal> {
        let mut all: Vec<Vec<path::Seg>> = Vec::new();
        for text in texts {
            let pattern = match path::parse_path(text) {
                Ok(levels) => {
                    self.path_in_schema(datastore, &levels)?;
                    levels.into_iter().map(path::Seg::Lit).collect()
                }
                Err(_) => {
                    let pattern = path::parse_pattern(text).map_err(bad)?;
                    self.in_schema(datastore, &pattern)?;
                    pattern
                }
            };
            if pattern.contains(&path::Seg::Any) {
                return Err(bad(format!(
                    "`{text}`: `**` is not for an owner. A path names the node and all below it"
                )));
            }
            if all.iter().any(|p| nodes::overlap(p, &pattern)) {
                return Err(bad(format!(
                    "`{text}` can match a node of another path of the registration"
                )));
            }
            if self.owner_regs.has(peer, datastore, &pattern) {
                return Err(bad(format!(
                    "the peer owns `{text}` with another registration"
                )));
            }
            all.push(pattern);
        }
        Ok(all)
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
        let of = self.owner_regs.all().filter(|c| c.datastore == datastore);
        let of = of.filter(|c| paths.iter().any(|p| c.has(p)));
        for (other, theirs) in of.map(|c| (&c.peer, &c.group)) {
            if other != peer && (group.is_none() || theirs.as_deref() != group) {
                let m = "a peer of another group owns the path";
                return Err((Code::Denied, m.into()));
            }
        }
        Ok(())
    }

    /// End the registration `reg` of the connection: its owner registration and its subscription.
    pub(super) fn unregister(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        reg: u64,
        now: Instant,
    ) -> Result<Vec<Told>, Refusal> {
        let subscribed = self.subs.remove(conn, reg);
        match self.owner_regs.registered(peer, reg).is_some() {
            true => self.end_owner(out, peer, reg, now),
            false if subscribed => Ok(Vec::new()),
            false => Err(bad(format!("no registration {reg}"))),
        }
    }
}
