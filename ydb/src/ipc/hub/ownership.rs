//! Ownership: claims, and what happens to the data when a claim ends.

use super::*;

impl Hub {
    pub(super) fn claim(
        &mut self,
        peer: &str,
        datastore: &str,
        path: &str,
        priority: i64,
        on_lost: OnLost,
    ) -> Result<Option<Value>, (Code, String)> {
        self.owner_only(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        let is_provider = self
            .dir
            .get(peer)
            .is_some_and(|r| r.roles.contains(&Role::Provider));
        if !is_provider {
            return Err((Code::Denied, "the peer did not say it is a provider".into()));
        }
        self.path_in_schema(datastore, &p)?;
        self.claims.add(peer, datastore, p, priority, on_lost);
        Ok(None)
    }

    pub(super) fn unclaim(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        self.owner_only(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        let c = self.claims.remove(peer, datastore, &p).ok_or((
            Code::BadValue,
            format!("`{path}` is not claimed by this peer"),
        ))?;
        self.released(out, vec![c], now);
        Ok(())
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
