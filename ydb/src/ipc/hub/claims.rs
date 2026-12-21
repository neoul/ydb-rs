//! Who owns which path (docs/ipc-design.md, "Ownership"): the longest claimed
//! prefix wins; on one path the highest priority wins and, for equal
//! priorities, the claim made first.

use std::collections::HashMap;

use super::path::{bucket, same, same_path, starts_with};
use crate::ipc::op::OnLost;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    /// The peer id of the provider.
    pub peer: String,
    pub datastore: String,
    pub path: Vec<String>,
    pub priority: i64,
    pub on_lost: OnLost,
    /// A `get` asks the owner for fresh data, at most once in this time
    /// (docs/pull-read-design.md).
    pub refresh_ms: Option<u64>,
    /// The number of the registration, on the connection of the peer
    /// (docs/register-design.md). 0 for a claim that was made with `claim`.
    pub reg: u64,
    /// The owner answers a `call`.
    pub calls: bool,
    /// The claim is behind each claim on its path that does not wait
    /// (docs/preempt-design.md).
    waits: bool,
    /// Order of claiming, for equal priorities.
    seq: u64,
}

/// The rank of a claim on its path: it does not wait, its priority, and it came first.
type Rank = (bool, i64, std::cmp::Reverse<u64>);

impl Claim {
    /// The rank of the claim on its path: the highest one is the owner.
    fn rank(&self) -> Rank {
        (!self.waits, self.priority, std::cmp::Reverse(self.seq))
    }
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

/// The owners of the claimed paths of one datastore, as one peer sees them. It is made
/// for one edit, so that a question about a path does not read all the claims.
pub(crate) struct Zones {
    nodes: Vec<ZNode>,
}

/// A level of a claimed path.
#[derive(Default)]
struct ZNode {
    level: String,
    parent: usize,
    /// The nodes one level below, by [`bucket`].
    kids: HashMap<String, Vec<usize>>,
    /// The claim that owns this path: its rank, and if it is of the peer.
    best: Option<(Rank, bool)>,
    /// A path below this one has an owner that is the peer, or is not.
    own_below: bool,
    other_below: bool,
}

impl Zones {
    fn child(&self, at: usize, level: &str) -> Option<usize> {
        let kids = self.nodes[at].kids.get(&bucket(level))?;
        kids.iter()
            .copied()
            .find(|k| same(&self.nodes[*k].level, level))
    }

    /// Who owns the data at `path` and below it (docs/write-ownership-design.md).
    pub(crate) fn zone(&self, path: &[String]) -> Zone {
        let mut at = 0;
        let mut mine = self.nodes[0].best.is_some_and(|b| b.1);
        for level in path {
            let Some(k) = self.child(at, level) else {
                // no claim is at this path or below it
                return if mine { Zone::Own } else { Zone::Foreign };
            };
            at = k;
            if let Some(b) = self.nodes[at].best {
                mine = b.1;
            }
        }
        let n = &self.nodes[at];
        match (mine, n.own_below, n.other_below) {
            (true, _, false) => Zone::Own,
            (false, false, _) => Zone::Foreign,
            _ => Zone::Mixed,
        }
    }
}

#[derive(Default)]
pub(crate) struct Claims {
    list: Vec<Claim>,
    next: u64,
}

impl Claims {
    /// Add a claim. A peer that claims the same path again changes its
    /// priority, `on_lost` and `refresh_ms` and keeps its place in the queue. With `yields`,
    /// the claim waits if another peer has a claim on the path. True if the claim is new.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add(
        &mut self,
        peer: &str,
        datastore: &str,
        path: Vec<String>,
        priority: i64,
        on_lost: OnLost,
        refresh_ms: Option<u64>,
        yields: bool,
    ) -> bool {
        if let Some(c) = self
            .list
            .iter_mut()
            .find(|c| c.peer == peer && c.datastore == datastore && same_path(&c.path, &path))
        {
            c.priority = priority;
            c.on_lost = on_lost;
            c.refresh_ms = refresh_ms;
            return false;
        }
        self.next += 1;
        let waits = yields && self.others_on(datastore, &path);
        self.list.push(Claim {
            peer: peer.to_owned(),
            datastore: datastore.to_owned(),
            path,
            priority,
            on_lost,
            refresh_ms,
            reg: 0,
            calls: true,
            waits,
            seq: self.next,
        });
        true
    }

    /// The claim that is the owner of exactly this path, of the claims on it.
    pub(crate) fn holder(&self, datastore: &str, path: &[String]) -> Option<&Claim> {
        let on = |c: &&Claim| c.datastore == datastore && same_path(&c.path, path);
        self.list.iter().filter(on).max_by_key(|c| c.rank())
    }

    /// The claim of `peer` on exactly this path.
    pub(crate) fn get_mut(
        &mut self,
        peer: &str,
        datastore: &str,
        path: &[String],
    ) -> Option<&mut Claim> {
        let on = |c: &Claim| c.datastore == datastore && same_path(&c.path, path);
        self.list.iter_mut().find(|c| c.peer == peer && on(c))
    }

    /// The number of the registration of the claim of `peer` on exactly this path.
    pub(crate) fn reg(&self, peer: &str, datastore: &str, path: &[String]) -> u64 {
        let on = |c: &Claim| c.datastore == datastore && same_path(&c.path, path);
        let found = self.list.iter().find(|c| c.peer == peer && on(c));
        found.map_or(0, |c| c.reg)
    }

    /// The claim of `peer` with the registration `reg`.
    pub(crate) fn registered(&self, peer: &str, reg: u64) -> Option<&Claim> {
        self.list
            .iter()
            .find(|c| c.peer == peer && c.reg == reg && reg != 0)
    }

    /// True if `peer` has a claim on exactly this path.
    pub(crate) fn has(&self, peer: &str, datastore: &str, path: &[String]) -> bool {
        let on = |c: &Claim| c.datastore == datastore && same_path(&c.path, path);
        self.list.iter().any(|c| c.peer == peer && on(c))
    }

    /// The claims of `peer`.
    pub(crate) fn of<'a>(&'a self, peer: &'a str) -> impl Iterator<Item = &'a Claim> {
        self.list.iter().filter(move |c| c.peer == peer)
    }

    /// A claim that is the owner of its path does not wait again.
    fn settle(&mut self) {
        let owners: Vec<usize> = (0..self.list.len())
            .filter(|i| {
                let c = &self.list[*i];
                c.waits
                    && self
                        .holder(&c.datastore, &c.path)
                        .is_some_and(|h| h.seq == c.seq)
            })
            .collect();
        for i in owners {
            self.list[i].waits = false;
        }
    }

    /// Drop one claim; true if it existed.
    pub(crate) fn remove(&mut self, peer: &str, datastore: &str, path: &[String]) -> Option<Claim> {
        let i = self
            .list
            .iter()
            .position(|c| c.peer == peer && c.datastore == datastore && same_path(&c.path, path))?;
        let gone = self.list.remove(i);
        self.settle();
        Some(gone)
    }

    /// Drop every claim of a peer and return them.
    pub(crate) fn remove_peer(&mut self, peer: &str) -> Vec<Claim> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|c| c.peer == peer);
        self.list = kept;
        self.settle();
        gone
    }

    /// The claim that owns `path`.
    pub(crate) fn owner(&self, datastore: &str, path: &[String]) -> Option<&Claim> {
        self.list
            .iter()
            .filter(|c| c.datastore == datastore && starts_with(path, &c.path))
            .max_by_key(|c| (c.path.len(), c.rank()))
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

    /// True if a claim of another peer is below one of the paths. If not, a write of
    /// `peer` at these paths has no data of another owner below it.
    pub(crate) fn others_below<'a>(
        &self,
        peer: &str,
        datastore: &str,
        mut paths: impl Iterator<Item = &'a Vec<String>> + Clone,
    ) -> bool {
        self.list.iter().any(|c| {
            c.datastore == datastore
                && c.peer != peer
                && paths
                    .clone()
                    .any(|p| c.path.len() > p.len() && starts_with(&c.path, p))
        }) && paths.next().is_some()
    }

    /// The owners of the claimed paths of `datastore`, as `peer` sees them.
    pub(crate) fn zones(&self, peer: &str, datastore: &str) -> Zones {
        let mut zones = Zones {
            nodes: vec![ZNode::default()],
        };
        for c in self.list.iter().filter(|c| c.datastore == datastore) {
            let mut at = 0;
            for level in &c.path {
                at = match zones.child(at, level) {
                    Some(k) => k,
                    None => {
                        let k = zones.nodes.len();
                        zones.nodes.push(ZNode {
                            level: level.clone(),
                            parent: at,
                            ..ZNode::default()
                        });
                        let kids = zones.nodes[at].kids.entry(bucket(level)).or_default();
                        kids.push(k);
                        k
                    }
                };
            }
            // the highest priority wins and, for equal priorities, the claim made first
            let better = zones.nodes[at].best.is_none_or(|(rank, _)| c.rank() > rank);
            if better {
                zones.nodes[at].best = Some((c.rank(), c.peer == peer));
            }
        }
        // a node comes after its parent, so the last nodes are the deepest
        for i in (1..zones.nodes.len()).rev() {
            let n = &zones.nodes[i];
            let (own, other) = (
                n.own_below || n.best.is_some_and(|b| b.1),
                n.other_below || n.best.is_some_and(|b| !b.1),
            );
            let parent = n.parent;
            zones.nodes[parent].own_below |= own;
            zones.nodes[parent].other_below |= other;
        }
        zones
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
        c.add(peer, "main", p(path), prio, OnLost::Stale, None, false);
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
