//! Who owns which path (docs/ipc-design.md, "Ownership"): the longest claimed
//! prefix wins; on one path the highest priority wins and, for equal
//! priorities, the claim made first.

use super::path::{same_path, starts_with};
use crate::ipc::op::OnLost;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    /// The peer id of the provider.
    pub peer: String,
    pub datastore: String,
    pub path: Vec<String>,
    pub priority: i64,
    pub on_lost: OnLost,
    /// Order of claiming, for equal priorities.
    seq: u64,
}

/// The owner of a place of the tree and of all below it, for the peer of a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Zone {
    /// The peer owns all of it.
    Own,
    /// Other peers own all of it.
    Foreign,
    /// The peer owns a part of it.
    Mixed,
}

#[derive(Default)]
pub(crate) struct Claims {
    list: Vec<Claim>,
    next: u64,
}

impl Claims {
    /// Add a claim. A peer that claims the same path again changes its
    /// priority and `on_lost` and keeps its place in the queue.
    pub(crate) fn add(
        &mut self,
        peer: &str,
        datastore: &str,
        path: Vec<String>,
        priority: i64,
        on_lost: OnLost,
    ) {
        if let Some(c) = self
            .list
            .iter_mut()
            .find(|c| c.peer == peer && c.datastore == datastore && same_path(&c.path, &path))
        {
            c.priority = priority;
            c.on_lost = on_lost;
            return;
        }
        self.next += 1;
        self.list.push(Claim {
            peer: peer.to_owned(),
            datastore: datastore.to_owned(),
            path,
            priority,
            on_lost,
            seq: self.next,
        });
    }

    /// Drop one claim; true if it existed.
    pub(crate) fn remove(&mut self, peer: &str, datastore: &str, path: &[String]) -> Option<Claim> {
        let i = self
            .list
            .iter()
            .position(|c| c.peer == peer && c.datastore == datastore && same_path(&c.path, path))?;
        Some(self.list.remove(i))
    }

    /// Drop every claim of a peer and return them.
    pub(crate) fn remove_peer(&mut self, peer: &str) -> Vec<Claim> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|c| c.peer == peer);
        self.list = kept;
        gone
    }

    /// The claim that owns `path`.
    pub(crate) fn owner(&self, datastore: &str, path: &[String]) -> Option<&Claim> {
        self.list
            .iter()
            .filter(|c| c.datastore == datastore && starts_with(path, &c.path))
            .max_by(|a, b| {
                a.path
                    .len()
                    .cmp(&b.path.len())
                    .then(a.priority.cmp(&b.priority))
                    .then(b.seq.cmp(&a.seq))
            })
    }

    /// True if another peer owns a node below `path`, so that a write at
    /// `path` by `peer` would overwrite data that is not its.
    pub(crate) fn foreign_below(&self, peer: &str, datastore: &str, path: &[String]) -> bool {
        self.list.iter().any(|c| {
            c.datastore == datastore
                && c.peer != peer
                && c.path.len() > path.len()
                && starts_with(&c.path, path)
                && self
                    .owner(datastore, &c.path)
                    .is_some_and(|o| o.peer != peer)
        })
    }

    /// Who owns the data at `path` and below it, for a write of `peer`
    /// (docs/write-ownership-design.md).
    pub(crate) fn zone(&self, peer: &str, datastore: &str, path: &[String]) -> Zone {
        let mine = |p: &[String]| self.owner(datastore, p).is_some_and(|o| o.peer == peer);
        let (mut own_below, mut other_below) = (false, false);
        for c in &self.list {
            if c.datastore == datastore && c.path.len() > path.len() && starts_with(&c.path, path) {
                if mine(&c.path) {
                    own_below = true;
                } else {
                    other_below = true;
                }
            }
        }
        match (mine(path), own_below, other_below) {
            (true, _, false) => Zone::Own,
            (false, false, _) => Zone::Foreign,
            _ => Zone::Mixed,
        }
    }

    /// Another claim on exactly this path.
    pub(crate) fn others_on(&self, datastore: &str, path: &[String]) -> bool {
        self.list
            .iter()
            .any(|c| c.datastore == datastore && same_path(&c.path, path))
    }

    /// Claims of other peers strictly below `path`.
    pub(crate) fn below(&self, datastore: &str, path: &[String]) -> Vec<&Claim> {
        self.list
            .iter()
            .filter(|c| {
                c.datastore == datastore && c.path.len() > path.len() && starts_with(&c.path, path)
            })
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::hub::path::parse_path;

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    fn add(c: &mut Claims, peer: &str, path: &str, prio: i64) {
        c.add(peer, "main", p(path), prio, OnLost::Stale);
    }

    fn owner<'a>(c: &'a Claims, path: &str) -> Option<&'a str> {
        c.owner("main", &p(path)).map(|c| c.peer.as_str())
    }

    #[test]
    fn nobody_owns_an_unclaimed_path() {
        let mut c = Claims::default();
        assert_eq!(owner(&c, "/a"), None);
        add(&mut c, "p1", "/a/b", 0);
        assert_eq!(owner(&c, "/a"), None);
        assert_eq!(owner(&c, "/x"), None);
        assert!(c.owner("other", &p("/a/b")).is_none());
    }

    #[test]
    fn the_longest_claimed_prefix_wins() {
        let mut c = Claims::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a/b", 0);
        assert_eq!(owner(&c, "/a/x"), Some("p1"));
        assert_eq!(owner(&c, "/a/b"), Some("p2"));
        assert_eq!(owner(&c, "/a/b/c/d"), Some("p2"));
        // priority does not beat a longer prefix
        add(&mut c, "p3", "/a", 100);
        assert_eq!(owner(&c, "/a/b/c"), Some("p2"));
        assert_eq!(owner(&c, "/a"), Some("p3"));
    }

    #[test]
    fn on_one_path_the_highest_priority_owns_and_equal_priorities_queue_in_order() {
        let mut c = Claims::default();
        add(&mut c, "p1", "/a", 5);
        add(&mut c, "p2", "/a", 5);
        add(&mut c, "p3", "/a", 5);
        assert_eq!(owner(&c, "/a"), Some("p1"), "the first claim keeps it");
        add(&mut c, "p4", "/a", 9);
        assert_eq!(owner(&c, "/a"), Some("p4"), "a higher priority takes over");
        c.remove("p4", "main", &p("/a")).unwrap();
        assert_eq!(owner(&c, "/a"), Some("p1"));
        c.remove_peer("p1");
        assert_eq!(owner(&c, "/a"), Some("p2"), "then in the order of claiming");
        // lowering the priority of the owner passes ownership on
        add(&mut c, "p2", "/a", 1);
        assert_eq!(owner(&c, "/a"), Some("p3"));
    }

    #[test]
    fn claiming_again_changes_the_priority_and_keeps_the_place() {
        let mut c = Claims::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p1", "/a", 3);
        assert_eq!(c.len(), 1);
        assert_eq!(c.owner("main", &p("/a")).unwrap().priority, 3);
    }

    #[test]
    fn removing_a_missing_claim_gives_nothing() {
        let mut c = Claims::default();
        add(&mut c, "p1", "/a", 0);
        assert!(c.remove("p2", "main", &p("/a")).is_none());
        assert!(c.remove("p1", "main", &p("/b")).is_none());
        assert!(c.remove("p1", "other", &p("/a")).is_none());
        assert!(c.remove_peer("p9").is_empty());
        assert_eq!(c.len(), 1);
        assert_eq!(c.remove_peer("p1").len(), 1);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn a_write_above_the_data_of_another_provider_is_detected() {
        let mut c = Claims::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a/b", 0);
        assert!(c.foreign_below("p1", "main", &p("/a")));
        assert!(!c.foreign_below("p2", "main", &p("/a")));
        assert!(!c.foreign_below("p1", "main", &p("/a/b")));
        assert!(!c.foreign_below("p1", "main", &p("/a/x")));
        // when p1 also owns the deeper path with a higher priority, nothing is foreign
        add(&mut c, "p1", "/a/b", 9);
        assert!(!c.foreign_below("p1", "main", &p("/a")));
        assert_eq!(c.below("main", &p("/a")).len(), 2);
        assert!(c.others_on("main", &p("/a/b")));
        assert!(!c.others_on("main", &p("/a/c")));
    }
}
