//! The paths of the owners that are lost (docs/owner-load-design.md): no peer changes the
//! data at such a path until its owner is there again.

use super::owner_regs::OwnerReg;
use super::*;

/// The paths of one owner registration whose peer is not there.
pub(super) struct Away {
    pub(super) datastore: String,
    /// The paths as the peer gave them.
    pub(super) texts: Vec<String>,
    pub(super) paths: Vec<Vec<path::Seg>>,
    /// The name of the peer.
    pub(super) name: String,
    pub(super) group: Option<String>,
    /// The entry is from the list of the configuration, and the owner did not come yet
    /// (docs/hub-config-design.md).
    pub(super) expected: bool,
}

/// The paths `texts` as patterns. `None`: a text is no path.
pub(super) fn patterns(texts: &[String]) -> Option<Vec<Vec<path::Seg>>> {
    let pattern = |text: &String| match path::parse_path(text) {
        Ok(levels) => Some(levels.into_iter().map(path::Seg::Lit).collect()),
        Err(_) => path::parse_pattern(text).ok(),
    };
    texts.iter().map(pattern).collect()
}

impl Hub {
    /// The registration of a lost owner at `path` of `datastore`, above it or below it.
    pub(super) fn away_at(&self, datastore: &str, path: &[String]) -> Option<&str> {
        let near = |a: &&Away| a.paths.iter().any(|p| path::relevant(p, path));
        let of = self.away.iter().filter(|a| a.datastore == datastore);
        of.filter(near).map(|a| a.name.as_str()).next()
    }

    /// The paths of the lost owners of `datastore`.
    pub(super) fn away_paths(&self, datastore: &str) -> Vec<Vec<path::Seg>> {
        let of = self.away.iter().filter(|a| a.datastore == datastore);
        of.flat_map(|a| a.paths.iter().cloned()).collect()
    }

    /// `f` gives the data `given`. If the same program has a lost path with data in it, the
    /// path is of `f` now. Without data there, another registration of the program can
    /// still come.
    pub(super) fn came_back_with_data(&mut self, f: &load::Giver, given: &crate::Node) {
        let name = self.dir.get(&f.peer).map(|r| r.name.as_str());
        let reg = self.owner_regs.registered(&f.peer, f.reg);
        let group = reg.and_then(|r| r.group.as_deref());
        let schema = self
            .stores
            .get(&f.datastore)
            .and_then(|s| s.schema_shared());
        let has = |p: &Vec<path::Seg>| !nodes::near(schema.as_deref(), given, p, &[]).is_empty();
        self.away.retain(|a| {
            let same =
                Some(a.name.as_str()) == name || (group.is_some() && a.group.as_deref() == group);
            !(a.datastore == f.datastore && same && a.paths.iter().any(has))
        });
    }

    /// The owner registrations `lost` of the peer `name` ended with its connection. Each
    /// of them keeps its paths closed. A registration of a group that has another peer does
    /// not: that peer takes over.
    pub(super) fn went_away(&mut self, name: &str, lost: &[OwnerReg]) {
        for c in lost {
            let group = c.group.as_ref();
            if group.is_some_and(|g| self.groups.contains_key(g)) {
                continue;
            }
            self.away.push(Away {
                datastore: c.datastore.clone(),
                texts: c.texts.clone(),
                paths: c.paths.clone(),
                name: name.to_owned(),
                group: c.group.clone(),
                expected: false,
            });
        }
    }

    /// The peer `name` registered `texts` in `datastore` as an owner. The entries of the
    /// same program, by its name or its group, with one of these paths go away.
    pub(super) fn came_back(
        &mut self,
        name: &str,
        datastore: &str,
        group: Option<&str>,
        texts: &[String],
    ) {
        let same = |a: &Away| a.name == name || (group.is_some() && a.group.as_deref() == group);
        let has = |a: &Away| a.texts.iter().any(|t| texts.contains(t));
        self.away
            .retain(|a| !(a.datastore == datastore && same(a) && has(a)));
    }
}
