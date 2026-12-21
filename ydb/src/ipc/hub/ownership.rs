//! Ownership: claims, and what happens to the data when a claim ends.

use super::*;

/// The owner of a claimed path before a change of the claims.
pub(super) struct Held {
    datastore: String,
    path: Vec<String>,
    owner: Option<String>,
    /// The peer of a claim that the change adds.
    new: Option<String>,
}

impl Hub {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn claim(
        &mut self,
        peer: &str,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: OnLost,
        refresh_ms: Option<u64>,
        yields: bool,
    ) -> Result<Vec<Held>, (Code, String)> {
        self.owner_only(datastore)?;
        if refresh_ms == Some(0) {
            return Err((Code::BadValue, "`refresh_ms` must be 1 or more".into()));
        }
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        let is_provider = self
            .dir
            .get(peer)
            .is_some_and(|r| r.roles.contains(&Role::Provider));
        if !is_provider {
            return Err((Code::Denied, "the peer did not say it is a provider".into()));
        }
        self.path_in_schema(datastore, &p)?;
        let mut held = Held {
            datastore: datastore.to_owned(),
            owner: self.claims.holder(datastore, &p).map(|c| c.peer.clone()),
            path: p.clone(),
            new: None,
        };
        if self
            .claims
            .add(peer, datastore, p, priority, on_lost, refresh_ms, yields)
        {
            held.new = Some(peer.to_owned());
        }
        Ok(vec![held])
    }

    /// The owner of the path of each claim of `peer`, before the claims go away.
    pub(super) fn holders_for(&self, peer: &str) -> Vec<Held> {
        let of = self.claims.of(peer);
        of.map(|c| Held {
            datastore: c.datastore.clone(),
            owner: self
                .claims
                .holder(&c.datastore, &c.path)
                .map(|h| h.peer.clone()),
            path: c.path.clone(),
            new: None,
        })
        .collect()
    }

    /// Tell the providers whose state on a path changed (docs/preempt-design.md). A
    /// provider is the owner of its path if the hub does not tell it another thing.
    pub(super) fn tell_owners(&mut self, out: &mut Vec<Out>, before: Vec<Held>, now: Instant) {
        for held in before {
            let (datastore, path) = (&held.datastore, &held.path);
            let owner = self.claims.holder(datastore, path).map(|c| c.peer.clone());
            let mut told: Vec<(String, bool)> = Vec::new();
            if owner != held.owner {
                // the old owner has its claim and lost the path
                let old = held.owner.clone();
                let old = old.filter(|o| self.claims.has(o, datastore, path));
                told.extend(old.map(|o| (o, false)));
                // a claim that was behind another one is the owner now
                let took = owner.clone().filter(|o| held.new.as_ref() != Some(o));
                told.extend(took.map(|o| (o, true)));
            }
            // a new claim that is not the owner
            let behind = held.new.clone().filter(|n| owner.as_ref() != Some(n));
            told.extend(behind.map(|n| (n, false)));
            for (peer, owner) in told {
                let Some(&conn) = self.by_peer.get(&peer) else {
                    continue;
                };
                let notice = Notice::Owner {
                    datastore: datastore.clone(),
                    path: self.shown(datastore, path),
                    owner,
                };
                let sub = self.claims.reg(&peer, datastore, path);
                self.send(out, conn, &Message::Notify { sub, notice }, now);
            }
        }
    }

    pub(super) fn unclaim(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        now: Instant,
    ) -> Result<Vec<Held>, (Code, String)> {
        self.owner_only(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        let held = Held {
            datastore: datastore.to_owned(),
            owner: self.claims.holder(datastore, &p).map(|c| c.peer.clone()),
            path: p.clone(),
            new: None,
        };
        let c = self.claims.remove(peer, datastore, &p).ok_or((
            Code::BadValue,
            format!("`{path}` is not claimed by this peer"),
        ))?;
        self.released(out, vec![c], now);
        Ok(vec![held])
    }

    /// Claims were given up or lost: where nobody else claims the same path,
    /// the data is treated as the claim said (`on_lost`).
    pub(super) fn released(
        &mut self,
        out: &mut Vec<Out>,
        claims: Vec<claims::Claim>,
        now: Instant,
    ) {
        for c in claims {
            if self.claims.others_on(&c.datastore, &c.path) {
                continue; // the next claim takes over, the data stays
            }
            match c.on_lost {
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
                            .claims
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
