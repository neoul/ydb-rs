//! Which function of the program gets an event (docs/callback-design.md).

use std::collections::HashMap;
use std::ffi::c_void;

use ydb::{Incoming, Request};

use crate::{ydbx_event, ydbx_peer};

/// A function of the program and its argument.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Callback {
    pub f: unsafe extern "C" fn(*mut ydbx_peer, *const ydbx_event, *mut c_void),
    pub arg: *mut c_void,
}

/// What the reply of a request changes in the routes.
#[derive(Debug)]
enum Effect {
    None,
    Subscribe,
    Claim { datastore: String, path: String },
    Unsubscribe(u64),
    Unclaim { datastore: String, path: String },
}

/// The routes of the events of one peer.
#[derive(Default)]
pub(crate) struct Routes {
    /// The function of `ydbx_set_callback`.
    pub peer: Option<Callback>,
    /// The requests of `ydbx_start` that wait for their reply.
    started: HashMap<u64, (Option<Callback>, Effect)>,
    subs: HashMap<u64, Callback>,
    /// Datastore, path and function of each claim with a callback.
    claims: Vec<(String, String, Callback)>,
    /// The number of the registration of each claim, by datastore and path.
    regs: HashMap<(String, String), u64>,
    /// The calls that went to a claim and wait for the answer: from and id.
    calls: HashMap<(String, u64), Callback>,
}

/// `path` is `at` or below it.
fn below(path: &str, at: &str) -> bool {
    at == "/"
        || path == at
        || path
            .strip_prefix(at)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl Routes {
    /// A request of `ydbx_start` was sent and has the id `id`.
    pub fn started(&mut self, id: u64, request: &Request, callback: Option<Callback>) {
        let effect = match request {
            Request::Register {
                datastore,
                path,
                registration,
            } if registration.owner => {
                self.forget_claim(datastore, path);
                self.owns(datastore, path, id);
                if let Some(c) = callback {
                    self.claims.push((datastore.clone(), path.clone(), c));
                }
                Effect::Claim {
                    datastore: datastore.clone(),
                    path: path.clone(),
                }
            }
            Request::Register { .. } => {
                if let Some(c) = callback {
                    self.subs.insert(id, c);
                }
                Effect::Subscribe
            }
            Request::Unregister { reg } => {
                let claim = self.regs.iter().find(|(_, r)| *r == reg);
                match claim.map(|(at, _)| at.clone()) {
                    Some((datastore, path)) => Effect::Unclaim { datastore, path },
                    None => Effect::Unsubscribe(*reg),
                }
            }
            _ => Effect::None,
        };
        self.started.insert(id, (callback, effect));
    }

    pub fn forget_sub(&mut self, sub: u64) {
        self.subs.remove(&sub);
    }

    pub fn forget_claim(&mut self, datastore: &str, path: &str) {
        self.claims.retain(|(d, p, _)| d != datastore || p != path);
        self.regs.remove(&(datastore.to_owned(), path.to_owned()));
    }

    /// The claim of `path` has the registration `reg`.
    pub fn owns(&mut self, datastore: &str, path: &str, reg: u64) {
        let at = (datastore.to_owned(), path.to_owned());
        self.regs.insert(at, reg);
    }

    /// The registration of the claim of `path`. 0, which no registration has, if the peer
    /// has no claim there.
    pub fn reg_for(&self, datastore: &str, path: &str) -> u64 {
        let at = (datastore.to_owned(), path.to_owned());
        self.regs.get(&at).copied().unwrap_or(0)
    }

    /// An answer to a call or a refresh was sent.
    pub fn answered(&mut self, from: &str, id: u64) {
        self.calls.remove(&(from.to_owned(), id));
    }

    /// The claim with the longest path that contains `path`.
    fn claim_for(&self, datastore: &str, path: &str) -> Option<Callback> {
        self.claims
            .iter()
            .filter(|(d, at, _)| d == datastore && below(path, at))
            .max_by_key(|(_, at, _)| at.len())
            .map(|(_, _, c)| *c)
    }

    /// The function of a request that gets `event`, if one does. It also keeps the routes
    /// up to date, so call it for each event, also for the events of `ydbx_poll`.
    pub fn route(&mut self, event: &Incoming) -> Option<Callback> {
        match event {
            Incoming::Change { reg, .. }
            | Incoming::Event { reg, .. }
            | Incoming::Stale { reg, .. }
            | Incoming::Synced { reg } => self.subs.get(reg).copied(),
            Incoming::Owner {
                datastore, path, ..
            } => self.claim_for(datastore, path),
            Incoming::Call(c) => {
                let found = self.claim_for(&c.datastore, &c.path);
                if let Some(f) = found {
                    self.calls.insert((c.from.clone(), c.id), f);
                }
                found
            }
            Incoming::Refresh(c) => self.claim_for(&c.datastore, &c.path),
            Incoming::Cancelled { from, id } => self.calls.remove(&(from.clone(), *id)),
            Incoming::Reply { id, result } => {
                let (callback, effect) = self.started.remove(id)?;
                match (effect, result.is_ok()) {
                    (Effect::Subscribe, false) => self.forget_sub(*id),
                    (Effect::Claim { datastore, path }, false) => {
                        self.forget_claim(&datastore, &path)
                    }
                    (Effect::Unsubscribe(sub), true) => self.forget_sub(sub),
                    (Effect::Unclaim { datastore, path }, true) => {
                        self.forget_claim(&datastore, &path)
                    }
                    _ => {}
                }
                callback
            }
            Incoming::Lost | Incoming::Connected | Incoming::Error { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_below_itself_its_parents_and_the_root() {
        assert!(below("/a/b", "/a"));
        assert!(below("/a", "/a"));
        assert!(below("/a", "/"));
        assert!(!below("/ab", "/a"));
        assert!(!below("/a", "/a/b"));
    }
}
