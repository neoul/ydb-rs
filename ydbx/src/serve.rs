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
    /// The calls, checks and applies that went to an owner and wait for the answer: from
    /// and id.
    calls: HashMap<(String, u64), Callback>,
}

impl Routes {
    /// A request of `ydbx_start` was sent and has the id `id`.
    pub fn started(&mut self, id: u64, request: &Request, callback: Option<Callback>) {
        let effect = match request {
            Request::Register { .. } => {
                if let Some(c) = callback {
                    self.regs.insert(id, c);
                }
                Effect::Register
            }
            Request::Unregister { reg } => Effect::Unregister(*reg),
            _ => Effect::None,
        };
        self.started.insert(id, (callback, effect));
    }

    /// The registration `reg` ended, or the hub refused it.
    pub fn forget(&mut self, reg: u64) {
        self.regs.remove(&reg);
    }

    /// An answer to a call was sent.
    pub fn answered(&mut self, from: &str, id: u64) {
        self.calls.remove(&(from.to_owned(), id));
    }

    /// The function of a request that gets `event`, if one does. It also keeps the routes
    /// up to date, so call it for each event, also for the events of `ydbx_poll`.
    pub fn route(&mut self, event: &Incoming) -> Option<Callback> {
        match event {
            Incoming::Change { reg, .. }
            | Incoming::Event { reg, .. }
            | Incoming::Stale { reg, .. }
            | Incoming::Synced { reg }
            | Incoming::LoadResult { reg, .. }
            | Incoming::OwnerLoaded { reg, .. }
            | Incoming::Ready { reg, .. }
            | Incoming::Owner { reg, .. } => self.regs.get(reg).copied(),
            // the hub tells the registration of the owner, so the path does not choose
            Incoming::Call(c) => {
                let found = self.regs.get(&c.reg).copied();
                if let Some(f) = found {
                    self.calls.insert((c.from.clone(), c.id), f);
                }
                found
            }
            Incoming::Get(g) => self.regs.get(&g.reg).copied(),
            Incoming::Check(c) | Incoming::Apply(c) => {
                let found = self.regs.get(&c.request.reg).copied();
                if let Some(f) = found {
                    self.calls.insert((c.request.from.clone(), c.request.id), f);
                }
                found
            }
            Incoming::Cancelled { from, id } => self.calls.remove(&(from.clone(), *id)),
            Incoming::Reply { id, result, .. } => {
                let (callback, effect) = self.started.remove(id)?;
                match (effect, result.is_ok()) {
                    (Effect::Register, false) => self.forget(*id),
                    (Effect::Unregister(reg), true) => self.forget(reg),
                    _ => {}
                }
                callback
            }
            // the peer does not have a registration that the hub refused at the restore
            Incoming::RestoreFailed { failures } => {
                for f in failures {
                    self.forget(f.reg);
                }
                None
            }
            Incoming::Lost | Incoming::Connected | Incoming::Error { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn first(_: *mut ydbx_peer, _: *const ydbx_event, _: *mut c_void) {}
    unsafe extern "C" fn second(_: *mut ydbx_peer, _: *const ydbx_event, _: *mut c_void) {}

    fn callback(
        f: unsafe extern "C" fn(*mut ydbx_peer, *const ydbx_event, *mut c_void),
    ) -> Callback {
        Callback {
            f,
            arg: std::ptr::null_mut(),
        }
    }

    fn owner(path: &str) -> Request {
        Request::Register {
            datastore: "main".into(),
            path: path.into(),
            registration: ydb::Registration::owner(0),
        }
    }

    fn call(reg: u64, path: &str) -> ydb::IncomingCall {
        ydb::IncomingCall {
            from: "ui.1".into(),
            id: 9,
            reg,
            datastore: "main".into(),
            path: path.into(),
            timeout_ms: 100,
            payload: None,
        }
    }

    fn get(reg: u64, path: &str) -> ydb::IncomingGet {
        ydb::IncomingGet {
            from: "hub".into(),
            id: 9,
            reg,
            datastore: "main".into(),
            paths: vec![path.into()],
            timeout_ms: 100,
            initial: false,
            held: None,
        }
    }

    fn function_of(found: Option<Callback>) -> Option<usize> {
        found.map(|c| c.f as usize)
    }

    #[test]
    fn a_call_and_a_get_go_to_the_function_of_their_registration() {
        let mut routes = Routes::default();
        routes.started(1, &owner("/a"), Some(callback(first)));
        // the hub did not restore registration 2, and the peer did not learn which one
        routes.started(2, &owner("/a/b"), Some(callback(second)));
        // the hub tells the registration. The path does not choose the function.
        let at = Incoming::Call(call(1, "/a/b/x"));
        assert_eq!(
            function_of(routes.route(&at)),
            Some(first as *const () as usize)
        );
        let at = Incoming::Get(get(1, "/a/b"));
        assert_eq!(
            function_of(routes.route(&at)),
            Some(first as *const () as usize)
        );
        let at = Incoming::Call(call(2, "/a/x"));
        assert_eq!(
            function_of(routes.route(&at)),
            Some(second as *const () as usize)
        );
    }

    fn change(reg: u64) -> ydb::ChangeRequest {
        ydb::ChangeRequest {
            request: call(reg, "/a"),
            changes: Vec::new(),
            back: false,
        }
    }

    #[test]
    fn a_check_an_apply_and_their_cancel_go_to_the_function_of_their_registration() {
        let mut routes = Routes::default();
        routes.started(1, &owner("/a"), Some(callback(first)));
        routes.started(2, &owner("/a"), Some(callback(second)));
        let want = Some(second as *const () as usize);
        assert_eq!(function_of(routes.route(&Incoming::Check(change(2)))), want);
        assert_eq!(function_of(routes.route(&Incoming::Apply(change(2)))), want);
        let cancel = Incoming::Cancelled {
            from: "ui.1".into(),
            id: 9,
        };
        assert_eq!(function_of(routes.route(&cancel)), want);
        // the cancel of a request that got its answer goes to no registration
        routes.route(&Incoming::Apply(change(2)));
        routes.answered("ui.1", 9);
        assert!(routes.route(&cancel).is_none());
        // a registration without a function
        assert!(routes.route(&Incoming::Apply(change(3))).is_none());
    }

    #[test]
    fn a_call_of_a_registration_without_a_function_goes_to_no_registration() {
        let mut routes = Routes::default();
        routes.started(1, &owner("/a"), Some(callback(first)));
        routes.started(2, &owner("/a/b"), None);
        assert!(routes.route(&Incoming::Call(call(2, "/a/b/x"))).is_none());
        assert!(routes.route(&Incoming::Call(call(3, "/a/x"))).is_none());
    }
}
