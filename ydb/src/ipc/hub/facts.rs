//! A change that the datastore has, told to the other owners of its nodes. Each owner gets
//! an `apply` that it cannot refuse: its answer changes nothing. A load of an owner makes
//! such a change (docs/owner-load-design.md), and a push of an owner with the setting
//! `accept` (docs/owner-edit-design.md). `Hub::tell_fact` sends the requests.

use std::collections::HashMap;

use super::*;

/// The `apply` requests of facts without an answer, by the id of the request: the
/// connection of the owner and the end of its time.
#[derive(Default)]
pub(crate) struct Facts {
    sent: HashMap<u64, (u64, Instant)>,
}

impl Facts {
    pub(crate) fn has(&self, id: u64) -> bool {
        self.sent.contains_key(&id)
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        self.sent.values().map(|t| t.1).collect()
    }

    /// The owner at `conn` got the request `id`, and has until `end` to answer.
    pub(super) fn add(&mut self, id: u64, conn: u64, end: Instant) {
        self.sent.insert(id, (conn, end));
    }
}

impl Hub {
    /// The owner answered the `apply` of a fact. An error of the owner changes nothing.
    pub(super) fn fact_answered(&mut self, conn: u64, reply: Reply) {
        if self.facts.sent.get(&reply.id).is_none_or(|t| t.0 != conn) {
            return;
        }
        self.facts.sent.remove(&reply.id);
        if let Err((code, message)) = &reply.result {
            log::warn!(
                "ydb hub: an owner refused a change that the datastore has: {code:?} {message}"
            );
        }
    }

    /// Time passed: the owners that did not answer give up their requests.
    pub(super) fn fact_tick(&mut self, out: &mut Vec<Out>, now: Instant) {
        let late = |(id, t): (&u64, &(u64, Instant))| (t.1 <= now).then_some((*id, t.0));
        let late: Vec<(u64, u64)> = self.facts.sent.iter().filter_map(late).collect();
        for (id, conn) in late {
            self.facts.sent.remove(&id);
            let c = cancel_of(id, &self.cfg.hub_id);
            self.send(out, conn, &c, now);
        }
    }

    /// The connection `conn` closed: its requests end.
    pub(super) fn fact_peer_closed(&mut self, conn: u64) {
        self.facts.sent.retain(|_, t| t.0 != conn);
    }
}
