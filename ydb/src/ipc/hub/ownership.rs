//! Ownership: owner registrations, and what happens to the data when an owner registration ends.

use super::owner_regs::OwnerReg;
use super::path::Seg as Pat;
use super::*;
use crate::ipc::op::OwnerState;

/// A registration with a new state. The hub tells its peer (docs/write-rule-design.md).
pub(super) struct Told {
    peer: String,
    reg: u64,
    datastore: String,
    path: String,
    state: OwnerState,
}

impl Hub {
    /// Add an owner registration. The answer has the registration, if it waits.
    pub(super) fn add_owner(&mut self, owner_reg: OwnerReg) -> Result<Vec<Told>, (Code, String)> {
        self.known(&owner_reg.datastore)?;
        if owner_reg.refresh_ms == Some(0) {
            return Err((Code::BadValue, "`refresh_ms` must be 1 or more".into()));
        }
        let waits = owner_reg
            .waits
            .then(|| self.told(&owner_reg, OwnerState::Waiting));
        self.owner_regs.add(owner_reg);
        Ok(waits.into_iter().collect())
    }

    /// The message for the registration `c` with the state `state`. A registration has its
    /// first path in the message.
    fn told(&self, c: &OwnerReg, state: OwnerState) -> Told {
        let path = match c.fixed() {
            Some(p) => self.shown(&c.datastore, &p),
            None => c.texts[0].clone(),
        };
        Told {
            peer: c.peer.clone(),
            reg: c.reg,
            datastore: c.datastore.clone(),
            path,
            state,
        }
    }

    /// `peer` makes an owner registration with `group`. True if the registration waits: the
    /// group has an active peer, and it is not `peer` (docs/write-rule-design.md). A peer
    /// without a group is a group of its own.
    pub(super) fn join_group(&mut self, group: Option<&str>, peer: &str) -> bool {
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
    /// has these registrations, for [`Hub::tell_owners`].
    pub(super) fn leave_groups(
        &mut self,
        peer: &str,
        groups: impl Iterator<Item = String>,
    ) -> Vec<Told> {
        let mut told = Vec::new();
        for group in groups {
            let named = Some(group.as_str());
            let stays = self
                .owner_regs
                .of(peer)
                .any(|c| c.group.as_deref() == named);
            let Some(peers) = self.groups.get_mut(&group) else {
                continue;
            };
            let Some(at) = peers.iter().position(|p| p == peer) else {
                continue;
            };
            if stays {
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
            let starts = starts.filter(|c| c.group.as_deref() == named);
            told.extend(starts.map(|c| self.told(c, OwnerState::First)));
            self.owner_regs.start(&next, &group);
        }
        told
    }

    /// Tell the peers of the registrations with a new state (docs/write-rule-design.md).
    /// An owner registration is active if the hub does not tell it another thing.
    pub(super) fn tell_owners(&mut self, out: &mut Vec<Out>, told: Vec<Told>, now: Instant) {
        for t in told {
            let Some(&conn) = self.by_peer.get(&t.peer) else {
                continue;
            };
            let notice = Notice::Owner {
                datastore: t.datastore,
                path: t.path,
                state: t.state,
            };
            let reg = t.reg;
            let first = t.state == OwnerState::First;
            self.send(out, conn, &Message::Notify { reg, notice }, now);
            // a registration that becomes active gives its data (docs/owner-load-design.md)
            let waits_for_load = |c: &owner_regs::OwnerReg| c.loaded_ms.is_none();
            let load = self
                .owner_regs
                .registered(&t.peer, reg)
                .is_some_and(waits_for_load);
            if first && load && !self.loads.asked(conn, reg) {
                self.ask_load(out, conn, &t.peer, reg, now);
            }
        }
    }

    /// End the owner registration `reg` of `peer`.
    pub(super) fn end_owner(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        reg: u64,
        now: Instant,
    ) -> Result<Vec<Told>, (Code, String)> {
        let none = || (Code::BadValue, format!("no registration {reg}"));
        let c = self.owner_regs.remove(peer, reg).ok_or_else(none)?;
        let told = self.leave_groups(peer, c.group.iter().cloned());
        self.released(out, vec![c], now);
        Ok(told)
    }

    /// The nodes of `datastore` that the path `pattern` of an owner names now. A path
    /// without a pattern names its node, with data or without it.
    fn nodes_at(&self, datastore: &str, pattern: &[Pat]) -> Vec<Vec<String>> {
        let levels: Option<Vec<String>> = pattern
            .iter()
            .map(|p| match p {
                Pat::Lit(l) => Some(l.clone()),
                _ => None,
            })
            .collect();
        if let Some(levels) = levels {
            return vec![levels];
        }
        let Some(s) = self.stores.get(datastore) else {
            return Vec::new();
        };
        let content = s.content();
        match s.schema() {
            Some(schema) => nodes::matched(schema, &content, pattern),
            None => nodes::plain_matched(&content, pattern),
        }
    }

    /// Owner registrations were given up or lost. If no peer of the group is left, the
    /// data at each path is treated as the owner registration said (`on_lost`). A path
    /// that another registration has stays as it is: that owner writes it
    /// (docs/write-rule-design.md).
    pub(super) fn released(&mut self, out: &mut Vec<Out>, owner_regs: Vec<OwnerReg>, now: Instant) {
        for c in owner_regs {
            // the next peer of the group takes over, the data stays
            let group = c
                .group
                .as_ref()
                .is_some_and(|g| self.groups.contains_key(g));
            if group || c.on_lost == OnLost::Keep {
                continue;
            }
            let others = |p: &&Vec<Pat>| {
                let mut of = self.owner_regs.all().filter(|o| o.datastore == c.datastore);
                !of.any(|o| o.has(p))
            };
            let last = c.paths.iter().filter(others);
            let nodes = last.flat_map(|p| self.nodes_at(&c.datastore, p));
            let nodes: Vec<Vec<String>> = nodes.collect();
            self.cause = Cause::Lost;
            for node in nodes {
                self.lost(out, &c.datastore, &node, c.on_lost, now);
            }
            self.cause = Cause::Request;
        }
    }

    /// The owner of the node `node` is lost, with `on_lost`.
    fn lost(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        node: &[String],
        on_lost: OnLost,
        now: Instant,
    ) {
        // `on_lost` is for the state of the owner. The configuration below its path is
        // not its data (docs/write-rule-design.md).
        let part = self.schema_for(datastore).map(|s| config::part(s, node));
        let on_lost = match (part, on_lost) {
            (Some(config::Part::Config), _) => OnLost::Keep,
            (Some(config::Part::Both), OnLost::Remove) => OnLost::Stale,
            (_, on_lost) => on_lost,
        };
        match on_lost {
            OnLost::Keep => {}
            OnLost::Stale => {
                if let Some(s) = self.stores.get_mut(datastore) {
                    s.mark_stale(node);
                }
                self.notify_stale(out, datastore, node, now);
            }
            OnLost::Remove => {
                // What other owners own below the node stays.
                let below: Vec<Vec<Pat>> = self
                    .owner_regs
                    .below(datastore, node)
                    .iter()
                    .flat_map(|b| b.paths.clone())
                    .collect();
                let below = below.iter().flat_map(|p| self.nodes_at(datastore, p));
                let below: Vec<Vec<String>> = below.filter(|q| path::deeper(q, node)).collect();
                let s = self.stores.get_mut(datastore).expect("known datastore");
                let keep: Vec<(Vec<String>, Value)> = below
                    .into_iter()
                    .filter_map(|q| s.get(&q).map(|v| (q, v)))
                    .collect();
                if let Some(kept) = s.remove_lost(node, keep) {
                    let mut done = vec![store::Done {
                        path: node.to_vec(),
                        delete: true,
                        payload: None,
                        list: None,
                    }];
                    done.extend(kept.into_iter().map(|(path, v)| store::Done {
                        path,
                        delete: false,
                        payload: Some(v),
                        list: None,
                    }));
                    self.notify(out, datastore, done, now);
                }
            }
        }
    }
}
