//! The hub's table of connected peers (docs/ipc-design.md, "Peers: names, ids
//! and peer information").
//!
//! A peer joins with a name it chooses; the hub issues the id. Names are not
//! unique (peers that provide the same function share one), ids are. A peer is
//! found by id, or by name, which may match several.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher, RandomState};

use super::session::{valid_name, Role};
use super::transport::Remote;
use super::wire::Value;

/// A connected peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerRecord {
    /// Issued by the hub: the name, a dot and a random suffix.
    pub id: String,
    /// Chosen by the peer; not unique.
    pub name: String,
    pub roles: Vec<Role>,
    pub lease_ms: u64,
    /// What the transport knows about the connection.
    pub remote: Remote,
}

impl PeerRecord {
    /// The record as the hub shows it to every peer: id, name, roles, the
    /// transport and what that transport knows (address and, for Unix sockets,
    /// the process).
    pub(crate) fn describe(&self) -> Value {
        Value::Map(vec![
            ("id".into(), Value::scalar(&self.id)),
            ("name".into(), Value::scalar(&self.name)),
            (
                "roles".into(),
                Value::List(
                    self.roles
                        .iter()
                        .map(|r| Value::scalar(r.as_str()))
                        .collect(),
                ),
            ),
            ("transport".into(), Value::scalar(self.remote.transport)),
            (
                "info".into(),
                Value::Map(
                    self.remote
                        .info()
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), Value::Scalar(v)))
                        .collect(),
                ),
            ),
        ])
    }
}

/// Why a name did not give exactly one peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    NotFound,
    /// Several peers have the name; their ids.
    Ambiguous(Vec<String>),
}

/// The connected peers, by id.
#[derive(Default)]
pub(crate) struct Directory {
    peers: BTreeMap<String, PeerRecord>,
    issued: u64,
}

impl Directory {
    pub(crate) fn new() -> Directory {
        Directory::default()
    }

    fn suffix(&mut self, digits: usize) -> String {
        self.issued += 1;
        let mut h = RandomState::new().build_hasher();
        h.write_u64(self.issued);
        let n = h.finish();
        format!("{n:016x}")[..digits].to_string()
    }

    /// Add a peer and return its new id. A name that is empty, long or has
    /// control characters is refused.
    pub(crate) fn add(
        &mut self,
        name: &str,
        roles: Vec<Role>,
        lease_ms: u64,
        remote: Remote,
    ) -> Result<String, String> {
        valid_name(name)?;
        // Four hex digits are enough to tell a few peers of one name apart;
        // a clash makes the suffix longer.
        let mut digits = 4;
        let mut tries = 0;
        let id = loop {
            let id = format!("{name}.{}", self.suffix(digits));
            if !self.peers.contains_key(&id) {
                break id;
            }
            tries += 1;
            if tries % 4 == 0 && digits < 16 {
                digits += 4;
            }
        };
        self.peers.insert(
            id.clone(),
            PeerRecord {
                id: id.clone(),
                name: name.to_owned(),
                roles,
                lease_ms,
                remote,
            },
        );
        Ok(id)
    }

    /// Set the lease the hub settled on for a peer.
    pub(crate) fn set_lease(&mut self, id: &str, lease_ms: u64) {
        if let Some(p) = self.peers.get_mut(id) {
            p.lease_ms = lease_ms;
        }
    }

    /// Forget a peer (its connection is gone).
    pub(crate) fn remove(&mut self, id: &str) -> Option<PeerRecord> {
        self.peers.remove(id)
    }

    pub(crate) fn get(&self, id: &str) -> Option<&PeerRecord> {
        self.peers.get(id)
    }

    /// Every peer with `name`, in id order.
    pub(crate) fn find_by_name(&self, name: &str) -> Vec<&PeerRecord> {
        self.peers.values().filter(|p| p.name == name).collect()
    }

    /// The one peer called `name`; none or several is an error.
    pub(crate) fn find_one(&self, name: &str) -> Result<&PeerRecord, Lookup> {
        let mut found = self.find_by_name(name);
        match found.len() {
            0 => Err(Lookup::NotFound),
            1 => Ok(found.remove(0)),
            _ => Err(Lookup::Ambiguous(
                found.iter().map(|p| p.id.clone()).collect(),
            )),
        }
    }

    /// Every peer, in id order.
    pub(crate) fn list(&self) -> Vec<&PeerRecord> {
        self.peers.values().collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.peers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::transport::Credentials;

    fn remote() -> Remote {
        Remote {
            transport: "unix",
            address: "unix".into(),
            credentials: Some(Credentials {
                pid: 42,
                uid: 1000,
                gid: 1000,
            }),
        }
    }

    fn add(d: &mut Directory, name: &str) -> String {
        d.add(name, vec![Role::Provider], 10_000, remote()).unwrap()
    }

    #[test]
    fn the_hub_issues_an_id_made_of_the_name_and_a_suffix() {
        let mut d = Directory::new();
        let id = add(&mut d, "fan-agent");
        let (name, suffix) = id.rsplit_once('.').unwrap();
        assert_eq!(name, "fan-agent");
        assert_eq!(suffix.len(), 4);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(d.get(&id).unwrap().name, "fan-agent");
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn peers_with_the_same_name_get_different_ids() {
        let mut d = Directory::new();
        let ids: Vec<_> = (0..200).map(|_| add(&mut d, "fan")).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 200, "ids are unique");
        assert_eq!(d.len(), 200);
        assert_eq!(d.find_by_name("fan").len(), 200);
    }

    #[test]
    fn the_lease_of_a_peer_can_be_set_and_an_unknown_peer_is_ignored() {
        let mut d = Directory::new();
        let id = add(&mut d, "fan");
        d.set_lease(&id, 5_000);
        assert_eq!(d.get(&id).unwrap().lease_ms, 5_000);
        d.set_lease("nobody.0000", 1);
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn a_bad_name_is_refused_and_nothing_is_added() {
        let mut d = Directory::new();
        for bad in ["", "tab\there", &"x".repeat(129)] {
            assert!(
                d.add(bad, vec![Role::Consumer], 1, remote()).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(d.len(), 0);
    }

    #[test]
    fn a_peer_is_found_by_name_and_a_removed_peer_is_gone() {
        let mut d = Directory::new();
        let a = add(&mut d, "fan");
        let b = add(&mut d, "fan");
        let c = add(&mut d, "led");
        let mut fans: Vec<_> = d.find_by_name("fan").iter().map(|p| p.id.clone()).collect();
        fans.sort();
        let mut want = vec![a.clone(), b.clone()];
        want.sort();
        assert_eq!(fans, want);
        assert!(d.find_by_name("nobody").is_empty());
        assert_eq!(d.find_one("led").unwrap().id, c);
        assert_eq!(d.remove(&a).unwrap().id, a);
        assert!(d.get(&a).is_none());
        assert!(d.remove(&a).is_none());
        assert_eq!(d.find_one("fan").unwrap().id, b);
    }

    #[test]
    fn finding_one_peer_by_name_fails_for_none_and_for_several() {
        let mut d = Directory::new();
        assert_eq!(d.find_one("fan").unwrap_err(), Lookup::NotFound);
        let a = add(&mut d, "fan");
        let b = add(&mut d, "fan");
        match d.find_one("fan").unwrap_err() {
            Lookup::Ambiguous(mut ids) => {
                ids.sort();
                let mut want = vec![a, b];
                want.sort();
                assert_eq!(ids, want);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_description_shows_what_the_transport_knows() {
        let mut d = Directory::new();
        let id = add(&mut d, "fan");
        let v = d.get(&id).unwrap().describe();
        assert_eq!(v.get("id").unwrap().as_str(), Some(id.as_str()));
        assert_eq!(v.get("name").unwrap().as_str(), Some("fan"));
        assert_eq!(v.get("transport").unwrap().as_str(), Some("unix"));
        let info = v.get("info").unwrap();
        assert_eq!(info.get("pid").unwrap().as_str(), Some("42"));
        assert_eq!(info.get("uid").unwrap().as_str(), Some("1000"));
        // A TCP peer has the address only.
        let tcp = Remote {
            transport: "tcp",
            address: "127.0.0.1:5000".into(),
            credentials: None,
        };
        let id = d.add("tcp-peer", vec![Role::Consumer], 1, tcp).unwrap();
        let v = d.get(&id).unwrap().describe();
        assert_eq!(
            v.get("info").unwrap().get("address").unwrap().as_str(),
            Some("127.0.0.1:5000")
        );
        assert!(v.get("info").unwrap().get("pid").is_none());
        // The description is itself wire YAML.
        let text = crate::ipc::wire::emit(&v);
        assert_eq!(
            crate::ipc::wire::parse(&text, &Default::default()).unwrap(),
            v
        );
    }
}
