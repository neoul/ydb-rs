//! The messages that wait for the disk (docs/hub-threads-design.md).
//!
//! With a thread that saves, an edit is done before its record is on the disk. The hub
//! then holds each message that it makes, in the order of their making, until each record
//! that was given before is on the disk. So no peer sees data that is not saved.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::Out;

/// The output of one step of the hub.
struct Held {
    /// The first ticket that the step gave. It gave none if this is above `need`.
    first: u64,
    /// The last ticket that was given when the step ended.
    need: u64,
    outs: Vec<Out>,
    /// The connection and the id of the request of the step, if it was one.
    from: Option<(u64, u64)>,
}

impl Held {
    /// Did the step give one of `tickets`?
    fn gave(&self, tickets: &[u64]) -> bool {
        tickets.iter().any(|t| (self.first..=self.need).contains(t))
    }
}

pub(super) struct Hold {
    /// The last ticket that a datastore gave.
    tickets: Arc<AtomicU64>,
    /// The last ticket that was given at the end of the step before.
    seen: u64,
    /// Each ticket up to this one has its result.
    done: u64,
    held: VecDeque<Held>,
}

/// What a write that failed changes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Failed {
    /// The requests whose records are not on the disk: connection and id.
    pub requests: Vec<(u64, u64)>,
    /// The connections with other messages that were dropped.
    pub lost: Vec<u64>,
}

impl Hold {
    pub(super) fn new(tickets: Arc<AtomicU64>) -> Hold {
        Hold {
            tickets,
            seen: 0,
            done: 0,
            held: VecDeque::new(),
        }
    }

    /// The output of one step: the part that can go now.
    pub(super) fn pass(&mut self, outs: Vec<Out>, from: Option<(u64, u64)>) -> Vec<Out> {
        let need = self.tickets.load(Ordering::SeqCst);
        let first = self.seen + 1;
        self.seen = need;
        if need <= self.done && self.held.is_empty() {
            return outs;
        }
        if !outs.is_empty() || first <= need {
            self.held.push_back(Held {
                first,
                need,
                outs,
                from,
            });
        }
        Vec::new()
    }

    /// The write with `ticket` has its result: the messages that can go now.
    pub(super) fn release(&mut self, ticket: u64) -> Vec<Out> {
        self.done = self.done.max(ticket);
        let mut outs = Vec::new();
        while self.held.front().is_some_and(|h| h.need <= self.done) {
            outs.extend(self.held.pop_front().expect("checked above").outs);
        }
        outs
    }

    /// The writes with `tickets` (in their order) failed, and the hub took their edits
    /// back. Drop the messages of these edits. Drop each later message too: it can have
    /// data of these edits.
    pub(super) fn fail(&mut self, tickets: &[u64]) -> Failed {
        let mut failed = Failed::default();
        let Some(&first) = tickets.first() else {
            return failed;
        };
        for h in std::mem::take(&mut self.held) {
            if h.gave(tickets) {
                failed.requests.extend(h.from);
            } else if h.need >= first {
                for o in &h.outs {
                    let (Out::Send(c, _) | Out::Close(c)) = o;
                    if !failed.lost.contains(c) {
                        failed.lost.push(*c);
                    }
                }
            } else {
                self.held.push_back(h);
            }
        }
        failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(conn: u64) -> Vec<Out> {
        vec![Out::Send(conn, Arc::from(&b"m"[..]))]
    }

    fn conns(outs: &[Out]) -> Vec<u64> {
        outs.iter()
            .map(|o| match o {
                Out::Send(c, _) | Out::Close(c) => *c,
            })
            .collect()
    }

    fn hold() -> (Hold, Arc<AtomicU64>) {
        let tickets = Arc::new(AtomicU64::new(0));
        (Hold::new(tickets.clone()), tickets)
    }

    #[test]
    fn a_message_goes_at_once_when_nothing_waits() {
        let (mut h, _) = hold();
        assert_eq!(conns(&h.pass(send(1), None)), [1]);
    }

    #[test]
    fn a_message_waits_for_each_ticket_before_it() {
        let (mut h, tickets) = hold();
        tickets.store(1, Ordering::SeqCst);
        assert!(h.pass(send(1), Some((1, 5))).is_empty());
        assert!(h.pass(send(2), None).is_empty());
        tickets.store(2, Ordering::SeqCst);
        assert!(h.pass(send(3), Some((3, 6))).is_empty());
        assert_eq!(conns(&h.release(1)), [1, 2]);
        assert_eq!(conns(&h.release(2)), [3]);
        assert_eq!(conns(&h.pass(send(4), None)), [4]);
    }

    #[test]
    fn a_failed_ticket_drops_its_messages_and_the_later_ones() {
        let (mut h, tickets) = hold();
        tickets.store(1, Ordering::SeqCst);
        h.pass(send(1), Some((1, 5)));
        tickets.store(2, Ordering::SeqCst);
        h.pass(send(2), Some((2, 6)));
        h.pass(send(3), None);
        tickets.store(3, Ordering::SeqCst);
        h.pass(send(4), Some((4, 7)));
        assert_eq!(conns(&h.release(1)), [1]);
        // the tickets 2 and 3 are of the datastore that failed
        let failed = h.fail(&[2, 3]);
        assert_eq!(failed.requests, [(2, 6), (4, 7)]);
        assert_eq!(failed.lost, [3]);
        assert!(h.release(3).is_empty());
    }

    #[test]
    fn no_failed_ticket_drops_nothing() {
        let (mut h, tickets) = hold();
        tickets.store(1, Ordering::SeqCst);
        h.pass(send(1), None);
        assert_eq!(h.fail(&[]), Failed::default());
        assert_eq!(conns(&h.release(1)), [1]);
    }
}
