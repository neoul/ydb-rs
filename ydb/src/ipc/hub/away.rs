//! The paths of the owners that are lost (docs/owner-load-design.md): no peer changes the
//! data at such a path until its owner is there again. A datastore with saved data keeps
//! the list of its owners in the file `owners.yaml`.

use super::owner_regs::OwnerReg;
use super::*;
use crate::ipc::wire;

/// The file of a saved datastore with the list of its owners.
pub(super) const OWNERS: &str = "owners.yaml";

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

/// One entry of the list of owners.
fn entry(name: &str, group: Option<&str>, texts: &[String]) -> Value {
    let mut m = vec![("name".to_owned(), Value::scalar(name))];
    if let Some(group) = group {
        m.push(("group".to_owned(), Value::scalar(group)));
    }
    let paths = texts.iter().map(Value::scalar).collect();
    m.push(("paths".to_owned(), Value::List(paths)));
    Value::Map(m)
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
    pub(super) fn gives_away(&mut self, f: &load::Giver, given: &crate::Node) {
        let name = self.dir.get(&f.peer).map(|r| r.name.as_str());
        let reg = self.owner_regs.registered(&f.peer, f.reg);
        let group = reg.and_then(|r| r.group.as_deref());
        let schema = self
            .stores
            .get(&f.datastore)
            .and_then(|s| s.schema_shared());
        let has = |p: &Vec<path::Seg>| !nodes::near(schema.as_deref(), given, p, &[]).is_empty();
        let before = self.away.len();
        self.away.retain(|a| {
            let same =
                Some(a.name.as_str()) == name || (group.is_some() && a.group.as_deref() == group);
            !(a.datastore == f.datastore && same && a.paths.iter().any(has))
        });
        if self.away.len() < before {
            self.save_owners(&f.datastore);
        }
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
    /// same program, by its name or its group, with one of these paths go away. `true`:
    /// the list had the program.
    pub(super) fn came_back(
        &mut self,
        name: &str,
        datastore: &str,
        group: Option<&str>,
        texts: &[String],
    ) -> bool {
        let same = |a: &Away| a.name == name || (group.is_some() && a.group.as_deref() == group);
        let has = |a: &Away| a.texts.iter().any(|t| texts.contains(t));
        let mut known = false;
        self.away.retain(|a| {
            let back = a.datastore == datastore && same(a) && has(a);
            known |= back && !a.expected;
            !back
        });
        known
    }

    /// The directory of the saved data of `datastore`, or of its saved copy.
    fn owners_dir(&self, datastore: &str) -> Option<std::path::PathBuf> {
        let own = self.stores.get(datastore).and_then(|s| s.saved_dir());
        let copy = || self.stores.get(self.copies.get(datastore)?)?.saved_dir();
        own.or_else(copy)
    }

    /// Write the list of the owners of `datastore`, if the datastore has saved data: the
    /// owner registrations of now, and those of the lost owners.
    pub(super) fn save_owners(&mut self, datastore: &str) {
        let Some(file) = self.owners_dir(datastore) else {
            return;
        };
        let file = file.join(OWNERS);
        // a peer that waits is not the owner: its group has one entry
        let of = |c: &&OwnerReg| c.datastore == datastore && !c.waits;
        let active = self.owner_regs.all().filter(of);
        let active = active.filter_map(|c| {
            let name = &self.dir.get(&c.peer)?.name;
            Some(entry(name, c.group.as_deref(), &c.texts))
        });
        let of = |a: &&Away| a.datastore == datastore && !a.expected;
        let away = self.away.iter().filter(of);
        let away = away.map(|a| entry(&a.name, a.group.as_deref(), &a.texts));
        let list = Value::List(active.chain(away).collect());
        let temporary = file.with_extension("new");
        let written = std::fs::write(&temporary, wire::emit(&list))
            .and_then(|()| std::fs::rename(&temporary, &file));
        if let Err(e) = written {
            log::warn!("ydb hub: cannot write `{}`: {e}", file.display());
        }
    }

    /// Read the list of the owners of each saved datastore, at the start of the hub. No
    /// owner is there, so each entry is a lost owner.
    pub(super) fn read_owners(&mut self) -> Result<(), String> {
        let names = self.cfg.datastores.iter().map(|d| d.name.clone());
        let dirs = names.filter_map(|name| Some((self.owners_dir(&name)?, name)));
        let dirs: Vec<(String, std::path::PathBuf)> = dirs.map(|(dir, name)| (name, dir)).collect();
        for (datastore, dir) in dirs {
            let file = dir.join(OWNERS);
            let text = match std::fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("`{}`: {e}", file.display())),
            };
            let bad = || format!("`{}` is not a list of owners", file.display());
            let list = wire::parse(&text, &Limits::default()).map_err(|_| bad())?;
            for e in list.as_list().ok_or_else(bad)? {
                let text = |v: &Value| v.as_str().map(str::to_owned);
                let name = e.get("name").and_then(text).ok_or_else(bad)?;
                let group = e.get("group").and_then(text);
                let texts = e.get("paths").and_then(Value::as_list).ok_or_else(bad)?;
                let texts: Vec<String> = texts.iter().filter_map(text).collect();
                let paths = patterns(&texts).ok_or_else(bad)?;
                self.away.push(Away {
                    datastore: datastore.clone(),
                    texts,
                    paths,
                    name,
                    group,
                    expected: false,
                });
            }
        }
        Ok(())
    }
}
