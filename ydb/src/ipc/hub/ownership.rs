//! Ownership: owner registrations, and what happens to the data when an owner registration ends.

use super::owner_regs::OwnerReg;
use super::*;
use crate::ipc::op::OwnerState;

/// The owner of an owned path before a change of the owner registrations.
pub(super) struct Held {
    datastore: String,
    path: Vec<String>,
    owner: Option<String>,
    /// The peer of an owner registration that the change adds.
    new: Option<String>,
}

impl Held {
    /// True if the two are for the same path of the same datastore.
    pub(super) fn same_place(&self, other: &Held) -> bool {
        self.datastore == other.datastore && path::same_path(&self.path, &other.path)
    }
}

impl Hub {
    /// Add the owner registration of an owner. With `waits`, the owner registration waits if
    /// another peer has a
    /// owner registration on the path.
    pub(super) fn add_owner(&mut self, owner_reg: OwnerReg) -> Result<Vec<Held>, (Code, String)> {
        let (peer, datastore) = (owner_reg.peer.clone(), owner_reg.datastore.clone());
        let (peer, datastore) = (peer.as_str(), datastore.as_str());
        self.known(datastore)?;
        if owner_reg.refresh_ms == Some(0) {
            return Err((Code::BadValue, "`refresh_ms` must be 1 or more".into()));
        }
        let p = owner_reg.path.clone();
        self.path_in_schema(datastore, &p)?;
        let held = Held {
            datastore: datastore.to_owned(),
            owner: self
                .owner_regs
                .holder(datastore, &p)
                .map(|c| c.peer.clone()),
            path: p,
            new: Some(peer.to_owned()),
        };
        self.owner_regs.add(owner_reg);
        Ok(vec![held])
    }

    /// `peer` makes an owner registration with `group`. True if the registration waits: the
    /// group has an active peer, and it is not `peer` (docs/write-rule-design.md). A peer
    /// without a group is a group of its own.
    pub(super) fn joins(&mut self, group: Option<&str>, peer: &str) -> bool {
        let Some(group) = group else {
            return false;
        };
        let peers = self.groups.entry(group.to_owned()).or_default();
        if !peers.iter().any(|p| p == peer) {
            peers.push(peer.to_owned());
        }
        peers[0] != peer
    }

    /// Owner registrations of `peer` with `groups` ended. A group that has no registration
    /// of `peer` now loses the peer. If the peer was active, the peer of the group that came
    /// first of the others is active: all its registrations of the group start. The answer
    /// has the paths of these registrations, for [`Hub::tell_owners`].
    pub(super) fn leaves(&mut self, peer: &str, groups: impl Iterator<Item = String>) -> Vec<Held> {
        let mut told = Vec::new();
        for group in groups {
            let named = Some(group.as_str());
            let fixed = self
                .owner_regs
                .of(peer)
                .any(|c| c.group.as_deref() == named);
            let with_paths = self.txns.of_peer(peer).any(|r| r.group.as_deref() == named);
            let Some(peers) = self.groups.get_mut(&group) else {
                continue;
            };
            let Some(at) = peers.iter().position(|p| p == peer) else {
                continue;
            };
            if fixed || with_paths {
                continue;
            }
            peers.remove(at);
            let Some(next) = peers.first().cloned() else {
                self.groups.remove(&group);
                continue;
            };
            if at != 0 {
                continue;
            }
            let starts = self.owner_regs.of(&next);
            for c in starts.filter(|c| c.group.as_deref() == named) {
                told.push(Held {
                    datastore: c.datastore.clone(),
                    owner: None,
                    path: c.path.clone(),
                    new: None,
                });
            }
            self.owner_regs.start(&next, &group);
            self.txns.start(&next, &group);
        }
        told
    }

    /// The owner of the path of each owner registration of `peer`, before the owner registrations
    /// go away.
    pub(super) fn holders_for(&self, peer: &str) -> Vec<Held> {
        let of = self.owner_regs.of(peer);
        of.map(|c| Held {
            datastore: c.datastore.clone(),
            owner: self
                .owner_regs
                .holder(&c.datastore, &c.path)
                .map(|h| h.peer.clone()),
            path: c.path.clone(),
            new: None,
        })
        .collect()
    }

    /// Tell the providers whose state on a path changed (docs/write-rule-design.md). A
    /// provider is the owner of its path if the hub does not tell it another thing.
    pub(super) fn tell_owners(&mut self, out: &mut Vec<Out>, before: Vec<Held>, now: Instant) {
        // a path is there one time
        let mut places: Vec<Held> = Vec::new();
        for held in before {
            if !places.iter().any(|p| p.same_place(&held)) {
                places.push(held);
            }
        }
        for held in places {
            let (datastore, path) = (&held.datastore, &held.path);
            let owner = self
                .owner_regs
                .holder(datastore, path)
                .map(|c| c.peer.clone());
            let mut told: Vec<(String, OwnerState)> = Vec::new();
            if owner != held.owner {
                // the old owner has its owner registration and lost the path
                let old = held.owner.clone();
                let old = old.filter(|o| self.owner_regs.has(o, datastore, path));
                told.extend(old.map(|o| (o, OwnerState::Waiting)));
                // an owner registration that was behind another one is the owner now
                let took = owner.clone().filter(|o| held.new.as_ref() != Some(o));
                told.extend(took.map(|o| (o, OwnerState::First)));
            }
            // a new owner registration that is not the owner
            let behind = held.new.clone().filter(|n| owner.as_ref() != Some(n));
            told.extend(behind.map(|n| (n, OwnerState::Waiting)));
            for (peer, state) in told {
                let Some(&conn) = self.by_peer.get(&peer) else {
                    continue;
                };
                let notice = Notice::Owner {
                    datastore: datastore.clone(),
                    path: self.shown(datastore, path),
                    state,
                };
                let reg = self.owner_regs.reg(&peer, datastore, path);
                self.send(out, conn, &Message::Notify { reg, notice }, now);
            }
        }
    }

    pub(super) fn end_owner(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        now: Instant,
    ) -> Result<Vec<Held>, (Code, String)> {
        self.known(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        let held = Held {
            datastore: datastore.to_owned(),
            owner: self
                .owner_regs
                .holder(datastore, &p)
                .map(|c| c.peer.clone()),
            path: p.clone(),
            new: None,
        };
        let c = self.owner_regs.remove(peer, datastore, &p).ok_or((
            Code::BadValue,
            format!("`{path}` is not owned by this peer"),
        ))?;
        let mut told = vec![held];
        told.extend(self.leaves(peer, c.group.iter().cloned()));
        self.released(out, vec![c], now);
        Ok(told)
    }

    /// Owner registrations were given up or lost: where nobody else owns the same path,
    /// the data is treated as the owner registration said (`on_lost`).
    pub(super) fn released(
        &mut self,
        out: &mut Vec<Out>,
        owner_regs: Vec<owner_regs::OwnerReg>,
        now: Instant,
    ) {
        for c in owner_regs {
            // the next owner registration takes over, the data stays
            let group = c
                .group
                .as_ref()
                .is_some_and(|g| self.groups.contains_key(g));
            if group || self.owner_regs.others_on(&c.datastore, &c.path) {
                continue;
            }
            // `on_lost` is for the state of the owner. The configuration below its path is
            // not its data (docs/write-rule-design.md).
            let part = self
                .schema_for(&c.datastore)
                .map(|s| config::part(s, &c.path));
            let on_lost = match (part, c.on_lost) {
                (Some(config::Part::Config), _) => OnLost::Keep,
                (Some(config::Part::Both), OnLost::Remove) => OnLost::Stale,
                (_, on_lost) => on_lost,
            };
            match on_lost {
                OnLost::Keep => {}
                OnLost::Stale => {
                    if let Some(s) = self.stores.get_mut(&c.datastore) {
                        s.mark_stale(&c.path);
                    }
                    self.notify_stale(out, &c.datastore, &c.path, now);
                }
                OnLost::Remove => {
                    // What other providers own below the path stays.
                    let keep: Vec<(Vec<String>, Value)> = {
                        let below: Vec<Vec<String>> = self
                            .owner_regs
                            .below(&c.datastore, &c.path)
                            .iter()
                            .map(|b| b.path.clone())
                            .collect();
                        let s = self.stores.get_mut(&c.datastore).expect("known datastore");
                        below
                            .into_iter()
                            .filter_map(|q| s.get(&q).map(|v| (q, v)))
                            .collect()
                    };
                    let s = self.stores.get_mut(&c.datastore).expect("known datastore");
                    let before = s.config(&c.path);
                    if s.delete(&c.path).is_ok() {
                        self.notify(out, &c.datastore, &c.path, true, None, now);
                        for (q, v) in &keep {
                            let s = self.stores.get_mut(&c.datastore).expect("known datastore");
                            if s.put(q, v).is_ok() {
                                self.notify(out, &c.datastore, q, false, Some(v.clone()), now);
                            }
                        }
                        let s = self.stores.get_mut(&c.datastore).expect("known datastore");
                        s.save_removal(&c.path, &keep, before);
                    }
                }
            }
        }
    }
}
