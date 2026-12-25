//! Who owns which path (docs/ipc-design.md, "Ownership"). An owner registration has one
//! path or more, and a path can be a pattern. The owner with the most exact path owns a
//! node. On one path, the peers of one group have registrations, and the registration of
//! the active peer does not wait (docs/write-rule-design.md).

use std::collections::HashMap;

use super::path::{bucket, relevant, same, same_pattern, Seg as Pat};
use crate::ipc::op::OnLost;

/// How exact a path of a registration is, for a node at it or below it: a fixed step
/// comes before a pattern step, then the longer path (docs/register-design.md). The
/// greater value is the more exact one.
pub(crate) type Exact = Vec<bool>;

/// How exact `pattern` is for `path`. `None` if the pattern does not match the path or a
/// path above it.
pub(crate) fn exact(pattern: &[Pat], path: &[String]) -> Option<Exact> {
    if pattern.len() > path.len() {
        return None;
    }
    let step = |(p, level): (&Pat, &String)| match p {
        Pat::Lit(l) => same(l, level).then_some(true),
        Pat::One => Some(false),
        Pat::Any => None,
    };
    pattern.iter().zip(path).map(step).collect()
}

/// True if `pattern` can match a node below `path`, and not `path` itself.
pub(super) fn below(pattern: &[Pat], path: &[String]) -> bool {
    let step = |(p, level): (&Pat, &String)| match p {
        Pat::Lit(l) => same(l, level),
        _ => true,
    };
    pattern.len() > path.len() && pattern.iter().zip(path).all(step)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnerReg {
    /// The peer id of the owner.
    pub peer: String,
    pub datastore: String,
    /// The paths of the registration. A path names its node and all below it. It has no
    /// `**`.
    pub paths: Vec<Vec<Pat>>,
    /// The paths as the owner wrote them.
    pub texts: Vec<String>,
    /// The order of `apply` between the owners of one change.
    pub priority: i64,
    pub on_lost: OnLost,
    /// A `get` asks the owner for fresh data, at most once in this time
    /// (docs/pull-read-design.md).
    pub refresh_ms: Option<u64>,
    /// The number of the registration, on the connection of the peer
    /// (docs/register-design.md).
    pub reg: u64,
    /// The owner answers a `call`.
    pub calls: bool,
    /// The peers with the same group are copies of one program
    /// (docs/write-rule-design.md).
    pub group: Option<String>,
    /// The owner examines a change (docs/transaction-design.md).
    pub checks: bool,
    /// The hub has the data of the first load of the registration
    /// (docs/owner-load-design.md): the clock of the hub then.
    pub loaded_ms: Option<u64>,
    /// The list of the owners did not have the registration before it came
    /// (docs/owner-load-design.md).
    pub fresh: bool,
    /// The saved configuration went in after the first load of the registration, or was
    /// refused. From then on, the saved copy follows the data of the owner.
    pub settled: bool,
    /// The peer is not the active peer of its group. The registration does nothing until
    /// the peer is active (docs/write-rule-design.md).
    pub(crate) waits: bool,
    /// The order of the registrations.
    pub(crate) seq: u64,
}

/// The rank of an owner registration for the peer of a write. A path can have owners of
/// more than one group, and each of them writes it (docs/write-rule-design.md). So of the
/// registrations that do not wait, one of the peer is before the others.
type Mine = (bool, bool, std::cmp::Reverse<u64>);

impl OwnerReg {
    /// The path of a registration with one path and without a pattern.
    pub(crate) fn fixed(&self) -> Option<Vec<String>> {
        let [one] = &self.paths[..] else {
            return None;
        };
        let level = |p: &Pat| match p {
            Pat::Lit(l) => Some(l.clone()),
            _ => None,
        };
        one.iter().map(level).collect()
    }

    /// How exact the registration is for `path`: the most exact of its paths.
    pub(crate) fn exact(&self, path: &[String]) -> Option<Exact> {
        self.paths.iter().filter_map(|p| exact(p, path)).max()
    }

    /// True if a path of the registration can match a node below `path`.
    pub(crate) fn below(&self, path: &[String]) -> bool {
        self.paths.iter().any(|p| below(p, path))
    }

    /// True if the registration has the path `pattern`.
    pub(crate) fn has(&self, pattern: &[Pat]) -> bool {
        self.paths.iter().any(|p| same_pattern(p, pattern))
    }
}

/// Who writes.
#[derive(Clone, Copy)]
pub(crate) struct Writer<'a> {
    pub peer: &'a str,
    /// The registration that gives its data. Then the data of another registration below
    /// is not of the writer, also if it is of the same peer.
    pub reg: Option<u64>,
    /// Drop a change of the data of another owner. Without it, such a change is an error.
    pub ignore: bool,
}

impl Writer<'_> {
    fn is(&self, c: &OwnerReg) -> bool {
        c.peer == self.peer && self.reg.is_none_or(|r| r == c.reg)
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

/// The owners of the owned paths of one datastore, as one peer sees them. It is made
/// for one edit, so that a question about a path does not read all the owner registrations.
pub(crate) struct Zones {
    /// The paths without a pattern, as a tree.
    nodes: Vec<ZNode>,
    /// The paths with a pattern: the rank of the registration, and if it is of the peer.
    patterns: Vec<(Vec<Pat>, Mine, bool)>,
    /// A path without an owner is of each peer. Without it, such a path is of no peer.
    open: bool,
}

/// A level of an owned path.
#[derive(Default)]
struct ZNode {
    level: String,
    parent: usize,
    /// The nodes one level below, by [`bucket`].
    kids: HashMap<String, Vec<usize>>,
    /// The owner registration that owns this path: its rank, and if it is of the peer.
    best: Option<(Mine, bool)>,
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
        // the most exact owner at the path or above it
        let mut best: Option<(Exact, Mine, bool)> = None;
        let mut take = |found: (Exact, Mine, bool)| {
            if best
                .as_ref()
                .is_none_or(|b| (&found.0, found.1) > (&b.0, b.1))
            {
                best = Some(found);
            }
        };
        let (mut at, mut end) = (0, Some(0));
        if let Some((rank, mine)) = self.nodes[0].best {
            take((Vec::new(), rank, mine));
        }
        for (depth, level) in path.iter().enumerate() {
            let Some(k) = self.child(at, level) else {
                // no path without a pattern is at this path or below it
                end = None;
                break;
            };
            at = k;
            if let Some((rank, mine)) = self.nodes[at].best {
                take((vec![true; depth + 1], rank, mine));
            }
        }
        let (mut own_below, mut other_below) = match end.map(|_| &self.nodes[at]) {
            Some(n) => (n.own_below, n.other_below),
            None => (false, false),
        };
        for (pattern, rank, mine) in &self.patterns {
            if let Some(e) = exact(pattern, path) {
                take((e, *rank, *mine));
            } else if below(pattern, path) {
                own_below |= *mine;
                other_below |= !*mine;
            }
        }
        let mine = best.map_or(self.open, |b| b.2);
        match (mine, own_below, other_below) {
            (true, _, false) => Zone::Own,
            (false, false, _) => Zone::Foreign,
            _ => Zone::Mixed,
        }
    }
}

#[derive(Default)]
pub(crate) struct OwnerRegs {
    list: Vec<OwnerReg>,
    next: u64,
}

impl OwnerRegs {
    /// Add an owner registration. The hub sets `seq`.
    pub(crate) fn add(&mut self, mut owner_reg: OwnerReg) {
        self.next += 1;
        owner_reg.seq = self.next;
        self.list.push(owner_reg);
    }

    /// The registrations of `peer` with the group `group` do not wait from now on.
    pub(crate) fn start(&mut self, peer: &str, group: &str) {
        let of = |c: &&mut OwnerReg| c.peer == peer && c.group.as_deref() == Some(group);
        for c in self.list.iter_mut().filter(of) {
            c.waits = false;
        }
    }

    /// All owner registrations.
    pub(crate) fn all(&self) -> impl Iterator<Item = &OwnerReg> {
        self.list.iter()
    }

    /// The owner registrations of `peer`.
    pub(crate) fn of<'a>(&'a self, peer: &'a str) -> impl Iterator<Item = &'a OwnerReg> {
        self.list.iter().filter(move |c| c.peer == peer)
    }

    /// The owner registration of `peer` with the registration `reg`.
    pub(crate) fn registered(&self, peer: &str, reg: u64) -> Option<&OwnerReg> {
        self.list.iter().find(|c| c.peer == peer && c.reg == reg)
    }

    /// True if `peer` has an owner registration with the path `pattern`.
    pub(crate) fn has(&self, peer: &str, datastore: &str, pattern: &[Pat]) -> bool {
        let of = |c: &&OwnerReg| c.peer == peer && c.datastore == datastore;
        self.list.iter().filter(of).any(|c| c.has(pattern))
    }

    /// End the owner registration `reg` of `peer`, and give it.
    pub(crate) fn remove(&mut self, peer: &str, reg: u64) -> Option<OwnerReg> {
        let at = |c: &OwnerReg| c.peer == peer && c.reg == reg;
        let i = self.list.iter().position(at)?;
        Some(self.list.remove(i))
    }

    /// Drop every owner registration of a peer and return them.
    pub(crate) fn remove_peer(&mut self, peer: &str) -> Vec<OwnerReg> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|c| c.peer == peer);
        self.list = kept;
        gone
    }

    /// The owner registrations that own `path`: those with the most exact path at it or
    /// above it. Owners of different groups can have one path (docs/write-rule-design.md).
    /// Some of them can wait.
    pub(crate) fn owners(&self, datastore: &str, path: &[String]) -> Vec<&OwnerReg> {
        let of = self.list.iter().filter(|c| c.datastore == datastore);
        let all: Vec<(Exact, &OwnerReg)> = of.filter_map(|c| Some((c.exact(path)?, c))).collect();
        let Some(most) = all.iter().map(|found| &found.0).max().cloned() else {
            return Vec::new();
        };
        let owners = all.into_iter().filter(|found| found.0 == most);
        owners.map(|found| found.1).collect()
    }

    /// The owner registration that gets a `call` at `path`: of those that have `call`, the
    /// one with the most exact path at or above `path`, then the highest `priority`, then
    /// the first one. An owner registration without `call` hides no other one
    /// (docs/ipc-design.md). A registration that waits takes no part.
    pub(crate) fn caller(&self, datastore: &str, path: &[String]) -> Option<&OwnerReg> {
        let of = |c: &&OwnerReg| c.calls && !c.waits && c.datastore == datastore;
        let all = self.list.iter().filter(of);
        let all = all.filter_map(|c| Some((c.exact(path)?, c)));
        let key = |c: &OwnerReg| (c.priority, std::cmp::Reverse(c.seq));
        all.max_by(|a, b| (&a.0, key(a.1)).cmp(&(&b.0, key(b.1))))
            .map(|found| found.1)
    }

    /// True if another peer owns a node below `path`, so that a write at
    /// `path` by `peer` would overwrite data that is not its.
    pub(crate) fn foreign_below(&self, peer: &str, datastore: &str, path: &[String]) -> bool {
        let other = |c: &&OwnerReg| c.datastore == datastore && c.peer != peer && !c.waits;
        self.list.iter().filter(other).any(|c| c.below(path))
    }

    /// True if another owner registration is below one of the paths. If not, a write of
    /// `writer` at these paths has no data of another owner below it.
    pub(crate) fn others_below<'a>(
        &self,
        writer: &Writer,
        datastore: &str,
        mut paths: impl Iterator<Item = &'a Vec<String>> + Clone,
    ) -> bool {
        let other = |c: &&OwnerReg| c.datastore == datastore && !writer.is(c);
        let mut others = self.list.iter().filter(other);
        others.any(|c| paths.clone().any(|p| c.below(p))) && paths.next().is_some()
    }

    /// The owners of the owned paths of `datastore`, as `writer` sees them. `lost` has the
    /// paths of the lost owners. With `open`, the
    /// datastore has no schema: a path without an owner is of each peer. With `agreed`,
    /// the other owners applied the change, so their nodes are not closed for the writer.
    pub(crate) fn zones(
        &self,
        writer: &Writer,
        datastore: &str,
        open: bool,
        agreed: bool,
        lost: &[Vec<Pat>],
    ) -> Zones {
        let mut zones = Zones {
            nodes: vec![ZNode::default()],
            patterns: Vec::new(),
            open,
        };
        let here = self.list.iter().filter(|c| c.datastore == datastore);
        let there = here.flat_map(|c| {
            let mine = (writer.is(c) && !c.waits) || agreed;
            let rank: Mine = (!c.waits, mine, std::cmp::Reverse(c.seq));
            c.paths.iter().map(move |p| (p, rank, mine))
        });
        // a registration that is there comes before a lost one
        let last: Mine = (false, false, std::cmp::Reverse(u64::MAX));
        let gone = lost.iter().map(|p| (p, last, false));
        for (pattern, rank, mine) in there.chain(gone) {
            let levels: Option<Vec<&String>> = pattern
                .iter()
                .map(|p| match p {
                    Pat::Lit(l) => Some(l),
                    _ => None,
                })
                .collect();
            let Some(levels) = levels else {
                zones.patterns.push((pattern.clone(), rank, mine));
                continue;
            };
            let mut at = 0;
            for level in levels {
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
            // of the registrations of one group, the one that does not wait
            let better = zones.nodes[at].best.is_none_or(|(best, _)| rank > best);
            if better {
                zones.nodes[at].best = Some((rank, mine));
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

    /// An owner registration of another peer than `peer` that is at `path`, above it or
    /// below it, and that did not give its first load (docs/owner-load-design.md).
    pub(crate) fn not_loaded(&self, peer: &str, datastore: &str, path: &[String]) -> bool {
        let near = |c: &OwnerReg| c.paths.iter().any(|p| relevant(p, path));
        let open = |c: &&OwnerReg| c.datastore == datastore && c.peer != peer && !c.waits;
        self.list
            .iter()
            .filter(open)
            .any(|c| c.loaded_ms.is_none() && near(c))
    }

    /// The hub has the data of the first load of the registration `reg` of `peer`.
    pub(crate) fn set_loaded(&mut self, peer: &str, reg: u64) {
        let of = |c: &&mut OwnerReg| c.peer == peer && c.reg == reg;
        if let Some(c) = self.list.iter_mut().find(of) {
            c.loaded_ms = Some(super::times::now());
        }
    }

    pub(crate) fn set_fresh(&mut self, peer: &str, reg: u64, fresh: bool) {
        let of = |c: &&mut OwnerReg| c.peer == peer && c.reg == reg;
        if let Some(c) = self.list.iter_mut().find(of) {
            c.fresh = fresh;
        }
    }

    /// The saved configuration goes into `datastore` now.
    pub(crate) fn settle(&mut self, datastore: &str) {
        let of = |c: &&mut OwnerReg| c.datastore == datastore && c.loaded_ms.is_some();
        for c in self.list.iter_mut().filter(of) {
            c.settled = true;
        }
    }

    /// The owner registrations with a path that can match a node below `path`.
    pub(crate) fn below(&self, datastore: &str, path: &[String]) -> Vec<&OwnerReg> {
        let of = self.list.iter().filter(|c| c.datastore == datastore);
        of.filter(|c| c.below(path)).collect()
    }

    /// The owners with `check` or `apply` at `path`, above it or below it.
    pub(crate) fn takers(&self, datastore: &str, path: &[String]) -> Vec<&OwnerReg> {
        let near = |c: &OwnerReg| c.paths.iter().any(|p| relevant(p, path));
        self.list
            .iter()
            .filter(|c| c.datastore == datastore && near(c))
            .filter(|c| !c.waits)
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::hub::path::{parse_path, parse_pattern};

    fn p(s: &str) -> Vec<String> {
        parse_path(s).unwrap()
    }

    fn add(c: &mut OwnerRegs, peer: &str, path: &str, prio: i64) {
        let n = c.len() as u64 + 1;
        c.add(OwnerReg {
            peer: peer.into(),
            datastore: "main".into(),
            paths: vec![parse_pattern(path).unwrap()],
            texts: vec![path.into()],
            priority: prio,
            on_lost: OnLost::Stale,
            refresh_ms: None,
            reg: n,
            group: None,
            calls: true,
            checks: false,
            loaded_ms: Some(1),
            fresh: false,
            settled: false,
            waits: false,
            seq: 0,
        });
    }

    #[test]
    fn the_takers_of_a_path_are_the_owners_at_it_above_it_and_below_it() {
        let mut c = OwnerRegs::default();
        add(&mut c, "above", "/a", 7);
        add(&mut c, "at", "/a/b", 7);
        add(&mut c, "below", "/a/b/c", 7);
        add(&mut c, "beside", "/a/x", 7);
        add(&mut c, "each", "/a/*/c", 7);
        let names = |c: &OwnerRegs, datastore: &str, path: &str| -> Vec<String> {
            let takers = c.takers(datastore, &p(path));
            takers.iter().map(|t| t.peer.clone()).collect()
        };
        assert_eq!(names(&c, "main", "/a/b"), ["above", "at", "below", "each"]);
        assert_eq!(names(&c, "main", "/a/x/y"), ["above", "beside"]);
        assert!(names(&c, "main", "/other").is_empty());
        assert!(names(&c, "running", "/a/b").is_empty());
    }

    /// The peers that own `path` and do not wait.
    fn owners<'a>(c: &'a OwnerRegs, path: &str) -> Vec<&'a str> {
        let all = c.owners("main", &p(path));
        let active = all.into_iter().filter(|c| !c.waits);
        active.map(|c| c.peer.as_str()).collect()
    }

    fn owner<'a>(c: &'a OwnerRegs, path: &str) -> Option<&'a str> {
        match owners(c, path)[..] {
            [] => None,
            [one] => Some(one),
            _ => panic!("more than one owner"),
        }
    }

    #[test]
    fn nobody_owns_an_unowned_path() {
        let mut c = OwnerRegs::default();
        assert_eq!(owner(&c, "/a"), None);
        add(&mut c, "p1", "/a/b", 0);
        add(&mut c, "p2", "/c/*/d", 0);
        assert_eq!(owner(&c, "/a"), None);
        assert_eq!(owner(&c, "/x"), None);
        assert_eq!(owner(&c, "/c/1"), None);
        assert_eq!(owner(&c, "/c/1/e"), None);
        assert!(c.owners("other", &p("/a/b")).is_empty());
    }

    #[test]
    fn the_most_exact_path_owns_a_node() {
        let mut c = OwnerRegs::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a/b", 0);
        assert_eq!(owner(&c, "/a/x"), Some("p1"));
        assert_eq!(owner(&c, "/a/b"), Some("p2"));
        assert_eq!(owner(&c, "/a/b/c/d"), Some("p2"));
        // a fixed step comes before a pattern step, then the longer path
        add(&mut c, "each", "/a/*", 0);
        add(&mut c, "deep", "/a/*/c", 0);
        assert_eq!(owner(&c, "/a/x"), Some("each"));
        assert_eq!(owner(&c, "/a/x/c"), Some("deep"));
        assert_eq!(owner(&c, "/a/b/c"), Some("p2"));
        assert_eq!(owner(&c, "/a"), Some("p1"));
    }

    #[test]
    fn on_one_path_the_registration_that_does_not_wait_owns() {
        let mut c = OwnerRegs::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a", 9);
        c.list[1].waits = true;
        assert_eq!(owner(&c, "/a"), Some("p1"), "the priority does not choose");
        assert!(c.remove("p1", 1).is_some());
        // a path that only a peer that waits has is of no peer
        assert_eq!(owner(&c, "/a"), None);
        assert!(c.owners("main", &p("/a"))[0].waits);
    }

    #[test]
    fn each_registration_with_the_most_exact_path_owns_a_node() {
        let mut c = OwnerRegs::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a", 0);
        add(&mut c, "p3", "/a/b", 0);
        assert_eq!(owners(&c, "/a/x"), ["p1", "p2"]);
        assert_eq!(owners(&c, "/a/b/c"), ["p3"]);
        assert!(owners(&c, "/x").is_empty());
    }

    #[test]
    fn removing_a_missing_owner_gives_nothing() {
        let mut c = OwnerRegs::default();
        add(&mut c, "p1", "/a", 0);
        assert!(c.remove("p2", 1).is_none());
        assert!(c.remove("p1", 2).is_none());
        assert!(c.remove_peer("p9").is_empty());
        assert_eq!(c.len(), 1);
        assert_eq!(c.remove_peer("p1").len(), 1);
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn a_write_above_the_data_of_another_owner_is_detected() {
        let mut c = OwnerRegs::default();
        add(&mut c, "p1", "/a", 0);
        add(&mut c, "p2", "/a/b", 0);
        add(&mut c, "p3", "/x/*/y", 0);
        assert!(c.foreign_below("p1", "main", &p("/a")));
        assert!(!c.foreign_below("p2", "main", &p("/a")));
        assert!(!c.foreign_below("p1", "main", &p("/a/b")));
        assert!(!c.foreign_below("p1", "main", &p("/a/x")));
        assert!(c.foreign_below("p1", "main", &p("/x/1")));
        assert!(!c.foreign_below("p1", "main", &p("/x/1/y")));
        assert_eq!(c.below("main", &p("/a")).len(), 1);
        assert_eq!(c.below("main", &p("/x")).len(), 1);
        assert!(c.has("p3", "main", &parse_pattern("/x/*/y").unwrap()));
        assert!(!c.has("p3", "main", &parse_pattern("/x/1/y").unwrap()));
    }

    #[test]
    fn a_zone_follows_the_most_exact_owner_with_a_pattern_or_without_one() {
        let mut c = OwnerRegs::default();
        add(&mut c, "me", "/a/*/oper", 0);
        add(&mut c, "other", "/a/b/oper", 0);
        add(&mut c, "other", "/s", 0);
        let me = Writer {
            peer: "me",
            reg: None,
            ignore: false,
        };
        let closed = c.zones(&me, "main", false, false, &[]);
        assert_eq!(closed.zone(&p("/a/x/oper")), Zone::Own);
        assert_eq!(closed.zone(&p("/a/x/oper/deep")), Zone::Own);
        assert_eq!(closed.zone(&p("/a/b/oper")), Zone::Foreign);
        assert_eq!(closed.zone(&p("/a/x/mtu")), Zone::Foreign);
        assert_eq!(closed.zone(&p("/s/up")), Zone::Foreign);
        // a path above the two owners, and above one of them
        assert_eq!(closed.zone(&p("/a")), Zone::Mixed);
        assert_eq!(closed.zone(&p("/a/x")), Zone::Mixed);
        let open = c.zones(&me, "main", true, false, &[]);
        assert_eq!(open.zone(&p("/a/x/mtu")), Zone::Own);
        assert_eq!(open.zone(&p("/a/x")), Zone::Own);
        assert_eq!(open.zone(&p("/a/b")), Zone::Mixed);
        assert_eq!(open.zone(&p("/s")), Zone::Foreign);
        // the other owners applied the change
        let agreed = c.zones(&me, "main", true, true, &[]);
        assert_eq!(agreed.zone(&p("/a/b")), Zone::Own);
        assert_eq!(agreed.zone(&p("/s")), Zone::Own);
    }
}
