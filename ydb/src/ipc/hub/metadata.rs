//! The time and the owners of the nodes of a read (docs/node-metadata-design.md).

use super::owner_regs::{below, exact};
use super::*;
use crate::ipc::message::{Modified, NodeMetadata, NodeOwner};
use crate::node::{Node, Value as Data};
use crate::path::Path;

impl Hub {
    /// What the hub knows about the nodes of the kind `nodes` at `path` and below it.
    pub(super) fn metadata(&self, datastore: &str, path: &[String], nodes: Nodes) -> NodeMetadata {
        let mut modified = Vec::new();
        let place = Path::parse(&path::to_string(path)).ok();
        let node = place.and_then(|p| Some((self.stores[datastore].node_at(&p, nodes)?, p)));
        if let Some((mut node, place)) = node {
            // a sequence is one node: a part of it has the time of the whole
            let root = self.stores[datastore].tree();
            let above = (0..place.len()).filter_map(|len| {
                root.at_path(&Path::from_segments(place.segments()[..len].to_vec()))
            });
            if let Some(whole) = above.into_iter().find(|n| n.is_seq()) {
                let time = whole.modified;
                node = Node::null();
                node.modified = time;
            }
            self.times(datastore, &place, &node, 0, &mut modified);
        }
        NodeMetadata {
            modified,
            owners: self.owners_near(datastore, path),
        }
    }

    /// The times of `node` at `at` and of the nodes below it that differ from the time
    /// `above` of the node above.
    fn times(&self, datastore: &str, at: &Path, node: &Node, above: u64, out: &mut Vec<Modified>) {
        if node.modified != above {
            out.push(Modified {
                path: self.shown(datastore, &path::levels_of(at)),
                time_ms: (node.modified != 0).then_some(node.modified),
            });
        }
        // a sequence is one node
        if let Data::Map(_) | Data::OMap(_) = node.value {
            for (seg, child) in node.entries() {
                self.times(datastore, &at.join(seg), child, node.modified, out);
            }
        }
    }

    /// The owners of `path`, those with the most exact path, and then the owners of the paths
    /// below it. An owner that waits is not one of them, and a lost owner is.
    fn owners_near(&self, datastore: &str, path: &[String]) -> Vec<NodeOwner> {
        let active = self.owner_regs.all();
        let active = active.filter(|c| c.datastore == datastore && !c.waits);
        let active = active.filter_map(|c| {
            let name = &self.dir.get(&c.peer)?.name;
            Some((&c.paths, &c.texts, name, &c.group, false))
        });
        let lost = self.away.iter().filter(|a| a.datastore == datastore);
        let lost = lost.map(|a| (&a.paths, &a.texts, &a.name, &a.group, true));
        let (mut own, mut under) = (Vec::new(), Vec::new());
        for (paths, texts, name, group, lost) in active.chain(lost) {
            for (pattern, text) in paths.iter().zip(texts) {
                let owner = || NodeOwner {
                    path: text.clone(),
                    name: name.clone(),
                    group: group.clone(),
                    lost,
                };
                if let Some(exact) = exact(pattern, path) {
                    own.push((exact, owner()));
                } else if below(pattern, path) {
                    under.push(owner());
                }
            }
        }
        let most = own.iter().map(|o| o.0.clone()).max();
        own.retain(|o| Some(&o.0) == most.as_ref());
        own.into_iter().map(|o| o.1).chain(under).collect()
    }
}
