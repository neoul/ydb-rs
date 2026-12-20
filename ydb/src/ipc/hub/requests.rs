//! Requests in flight (docs/ipc-design.md, "Ids"): `(from, id)` names a
//! request; the hub knows who owns it and when it expires.

use std::collections::HashMap;
use std::time::Instant;

/// Most requests one peer may have pending.
pub(crate) const MAX_PENDING: usize = 1024;
/// Time out when `timeout_ms` is absent.
pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Largest `timeout_ms` the hub accepts.
pub(crate) const MAX_TIMEOUT_MS: u64 = 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    pub from: String,
    /// Where the call went, for the check of its reply.
    pub datastore: String,
    pub path: Vec<String>,
    pub id: u64,
    /// The peer id and connection that got the request.
    pub owner: String,
    pub owner_conn: u64,
    pub requester_conn: u64,
    pub deadline: Instant,
}

/// Why a request was not accepted.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The `id` is already pending for this requester.
    Duplicate,
    /// The requester has [`MAX_PENDING`] requests pending.
    Busy,
}

#[derive(Default)]
pub(crate) struct Requests {
    map: HashMap<(String, u64), Pending>,
    count: HashMap<String, usize>,
}

impl Requests {
    pub(crate) fn add(&mut self, p: Pending) -> Result<(), Refused> {
        let key = (p.from.clone(), p.id);
        if self.map.contains_key(&key) {
            return Err(Refused::Duplicate);
        }
        let n = self.count.entry(p.from.clone()).or_insert(0);
        if *n >= MAX_PENDING {
            return Err(Refused::Busy);
        }
        *n += 1;
        self.map.insert(key, p);
        Ok(())
    }

    pub(crate) fn get(&self, from: &str, id: u64) -> Option<&Pending> {
        self.map.get(&(from.to_owned(), id))
    }

    pub(crate) fn remove(&mut self, from: &str, id: u64) -> Option<Pending> {
        let p = self.map.remove(&(from.to_owned(), id))?;
        if let Some(n) = self.count.get_mut(from) {
            *n -= 1;
            if *n == 0 {
                self.count.remove(from);
            }
        }
        Some(p)
    }

    /// Remove and return the entries whose deadline is at or before `now`.
    pub(crate) fn expired(&mut self, now: Instant) -> Vec<Pending> {
        let keys: Vec<_> = self
            .map
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|(f, i)| self.remove(&f, i))
            .collect()
    }

    /// Remove and return the entries asked by `from`.
    pub(crate) fn remove_from(&mut self, from: &str) -> Vec<Pending> {
        let ids: Vec<u64> = self
            .map
            .keys()
            .filter(|(f, _)| f == from)
            .map(|(_, i)| *i)
            .collect();
        ids.into_iter()
            .filter_map(|i| self.remove(from, i))
            .collect()
    }

    /// Remove and return the entries owned by `owner`.
    pub(crate) fn remove_owned_by(&mut self, owner: &str) -> Vec<Pending> {
        let keys: Vec<_> = self
            .map
            .iter()
            .filter(|(_, p)| p.owner == owner)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|(f, i)| self.remove(&f, i))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn deadlines(&self) -> Vec<Instant> {
        self.map.values().map(|p| p.deadline).collect()
    }

    #[cfg(test)]
    pub(crate) fn pending_from(&self, from: &str) -> usize {
        self.count.get(from).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pending(from: &str, id: u64, owner: &str, deadline: Instant) -> Pending {
        Pending {
            datastore: "main".into(),
            path: Vec::new(),
            from: from.into(),
            id,
            owner: owner.into(),
            owner_conn: 2,
            requester_conn: 1,
            deadline,
        }
    }

    #[test]
    fn a_request_is_found_by_from_and_id_and_removed_once() {
        let mut r = Requests::default();
        let t = Instant::now();
        r.add(pending("a.1", 7, "p.1", t)).unwrap();
        r.add(pending("b.1", 7, "p.1", t)).unwrap();
        assert_eq!(
            r.len(),
            2,
            "the same id from another requester is another request"
        );
        assert_eq!(r.get("a.1", 7).unwrap().owner, "p.1");
        assert!(r.get("a.1", 8).is_none());
        assert!(r.remove("a.1", 7).is_some());
        assert!(r.remove("a.1", 7).is_none());
        assert_eq!(r.pending_from("a.1"), 0);
        assert_eq!(r.pending_from("b.1"), 1);
    }

    #[test]
    fn a_duplicate_id_and_too_many_requests_are_refused() {
        let mut r = Requests::default();
        let t = Instant::now();
        r.add(pending("a.1", 1, "p", t)).unwrap();
        assert_eq!(r.add(pending("a.1", 1, "p", t)), Err(Refused::Duplicate));
        for i in 2..=MAX_PENDING as u64 {
            r.add(pending("a.1", i, "p", t)).unwrap();
        }
        assert_eq!(r.add(pending("a.1", 5000, "p", t)), Err(Refused::Busy));
        // another requester is not affected, and a finished request frees a place
        r.add(pending("b.1", 1, "p", t)).unwrap();
        r.remove("a.1", 1).unwrap();
        r.add(pending("a.1", 5000, "p", t)).unwrap();
    }

    #[test]
    fn expired_requests_are_returned_once() {
        let mut r = Requests::default();
        let t = Instant::now();
        r.add(pending("a.1", 1, "p", t + Duration::from_millis(10)))
            .unwrap();
        r.add(pending("a.1", 2, "p", t + Duration::from_millis(100)))
            .unwrap();
        assert!(r.expired(t).is_empty());
        let e = r.expired(t + Duration::from_millis(10));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].id, 1);
        assert!(r.expired(t + Duration::from_millis(10)).is_empty());
        assert_eq!(r.expired(t + Duration::from_secs(1)).len(), 1);
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn a_lost_requester_or_owner_takes_its_entries() {
        let mut r = Requests::default();
        let t = Instant::now();
        r.add(pending("a.1", 1, "p.1", t)).unwrap();
        r.add(pending("a.1", 2, "p.2", t)).unwrap();
        r.add(pending("b.1", 1, "p.1", t)).unwrap();
        assert_eq!(r.remove_owned_by("p.1").len(), 2);
        assert_eq!(r.remove_owned_by("p.1").len(), 0);
        assert_eq!(r.remove_from("a.1").len(), 1);
        assert_eq!(r.len(), 0);
        assert_eq!(r.pending_from("a.1"), 0);
    }
}
