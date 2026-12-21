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
    /// The id of the request is the number of the registration.
    Register,
    Unregister(u64),
}

/// The routes of the events of one peer.
#[derive(Default)]
pub(crate) struct Routes {
    /// The function of `ydbx_set_callback`.
    pub peer: Option<Callback>,
    /// The requests of `ydbx_start` that wait for their reply.
    started: HashMap<u64, (Option<Callback>, Effect)>,
    /// The function of each registration with a callback.
    regs: HashMap<u64, Callback>,
    /// Registration, datastore and path of each owner, with a callback or without one.
    owners: Vec<(u64, String, String)>,
    /// The calls that went to an owner and wait for the answer: from and id.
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
            } => {
                if let Some(c) = callback {
                    self.regs.insert(id, c);
                }
                if registration.owner {
                    self.owns(id, datastore, path);
                }
                Effect::Register
            }
            Request::Unregister { reg } => Effect::Unregister(*reg),
            _ => Effect::None,
        };
        self.started.insert(id, (callback, effect));
    }

    /// The registration `reg` owns `path`. A call at the path goes to its function, or to
    /// the function of the peer if it has none, and not to an owner above it.
    pub fn owns(&mut self, reg: u64, datastore: &str, path: &str) {
        self.owners
            .push((reg, datastore.to_owned(), path.to_owned()));
    }

    /// The registration `reg` ended, or the hub refused it.
    pub fn forget(&mut self, reg: u64) {
        self.regs.remove(&reg);
        self.owners.retain(|(r, _, _)| *r != reg);
    }

    /// An answer to a call or a refresh was sent.
    pub fn answered(&mut self, from: &str, id: u64) {
        self.calls.remove(&(from.to_owned(), id));
    }

    /// The function of the owner with the longest path that contains `path`, if that owner
    /// has one.
    fn owner_for(&self, datastore: &str, path: &str) -> Option<Callback> {
        let on = self.owners.iter();
        let on = on.filter(|(_, d, at)| d == datastore && below(path, at));
        let (reg, _, _) = on.max_by_key(|(_, _, at)| at.len())?;
        self.regs.get(reg).copied()
    }

    /// The function of a request that gets `event`, if one does. It also keeps the routes
    /// up to date, so call it for each event, also for the events of `ydbx_poll`.
    pub fn route(&mut self, event: &Incoming) -> Option<Callback> {
        match event {
            Incoming::Change { reg, .. }
            | Incoming::Event { reg, .. }
            | Incoming::Stale { reg, .. }
            | Incoming::Synced { reg }
            | Incoming::Owner { reg, .. } => self.regs.get(reg).copied(),
            Incoming::Call(c) => {
                let found = self.owner_for(&c.datastore, &c.path);
                if let Some(f) = found {
                    self.calls.insert((c.from.clone(), c.id), f);
                }
                found
            }
            Incoming::Refresh(c) => self.owner_for(&c.datastore, &c.path),
            Incoming::Cancelled { from, id } => self.calls.remove(&(from.clone(), *id)),
            Incoming::Reply { id, result } => {
                let (callback, effect) = self.started.remove(id)?;
                match (effect, result.is_ok()) {
                    (Effect::Register, false) => self.forget(*id),
                    (Effect::Unregister(reg), true) => self.forget(reg),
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
