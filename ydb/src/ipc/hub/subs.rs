//! Subscriptions: which connection wants changes under which pattern.

use super::path::{literal_prefix, relevant, Seg};

#[derive(Clone, Debug)]
pub(crate) struct Sub {
    pub conn: u64,
    /// Chosen by the subscriber, unique on its connection.
    pub id: u64,
    pub datastore: String,
    pub pattern: Vec<Seg>,
    /// The pattern as the subscriber wrote it.
    pub text: String,
    /// The payloads have the tags of the lists.
    pub tags: bool,
}

impl Sub {
    /// The node whose subtree holds everything the pattern can match.
    pub(crate) fn root(&self) -> Vec<String> {
        literal_prefix(&self.pattern)
    }
}

#[derive(Default)]
pub(crate) struct Subs {
    list: Vec<Sub>,
}

impl Subs {
    /// False if the connection already has a subscription with this id.
    pub(crate) fn add(&mut self, sub: Sub) -> bool {
        if self
            .list
            .iter()
            .any(|s| s.conn == sub.conn && s.id == sub.id)
        {
            return false;
        }
        self.list.push(sub);
        true
    }

    pub(crate) fn remove(&mut self, conn: u64, id: u64) -> bool {
        let n = self.list.len();
        self.list.retain(|s| !(s.conn == conn && s.id == id));
        self.list.len() != n
    }

    /// True if the connection has a subscription with this id.
    pub(crate) fn has(&self, conn: u64, id: u64) -> bool {
        self.list.iter().any(|s| s.conn == conn && s.id == id)
    }

    /// The subscriptions of a connection.
    pub(crate) fn on_conn(&self, conn: u64) -> impl Iterator<Item = &Sub> {
        self.list.iter().filter(move |s| s.conn == conn)
    }

    pub(crate) fn remove_conn(&mut self, conn: u64) {
        self.list.retain(|s| s.conn != conn);
    }

    /// The subscriptions a change at `path` concerns.
    pub(crate) fn matching<'a>(
        &'a self,
        datastore: &'a str,
        path: &'a [String],
    ) -> impl Iterator<Item = &'a Sub> + 'a {
        self.list
            .iter()
            .filter(move |s| s.datastore == datastore && relevant(&s.pattern, path))
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::hub::path::{parse_path, parse_pattern};

    fn sub(conn: u64, id: u64, inst: &str, pat: &str) -> Sub {
        Sub {
            conn,
            id,
            datastore: inst.into(),
            text: pat.into(),
            pattern: parse_pattern(pat).unwrap(),
            tags: false,
        }
    }

    fn who(s: &Subs, inst: &str, path: &str) -> Vec<(u64, u64)> {
        let p = parse_path(path).unwrap();
        s.matching(inst, &p).map(|s| (s.conn, s.id)).collect()
    }

    #[test]
    fn a_change_goes_to_the_subscribers_whose_pattern_it_concerns() {
        let mut s = Subs::default();
        assert!(s.add(sub(1, 1, "main", "/a/**")));
        assert!(s.add(sub(2, 1, "main", "/b")));
        assert!(s.add(sub(3, 1, "other", "/a/**")));
        assert_eq!(who(&s, "main", "/a/x"), [(1, 1)]);
        assert_eq!(who(&s, "main", "/b/c"), [(2, 1)]);
        assert_eq!(who(&s, "main", "/"), [(1, 1), (2, 1)]);
        assert_eq!(who(&s, "main", "/c"), []);
        assert_eq!(who(&s, "other", "/a"), [(3, 1)]);
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn an_id_is_unique_per_connection_and_removal_works() {
        let mut s = Subs::default();
        assert!(s.add(sub(1, 1, "main", "/a")));
        assert!(!s.add(sub(1, 1, "main", "/b")), "same connection and id");
        assert!(s.add(sub(2, 1, "main", "/b")), "another connection");
        assert!(!s.remove(1, 9));
        assert!(s.remove(1, 1));
        assert!(!s.remove(1, 1));
        s.remove_conn(2);
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn the_root_is_the_literal_prefix() {
        assert_eq!(sub(1, 1, "m", "/a/b/*/c").root(), ["a", "b"]);
        assert!(sub(1, 1, "m", "/**").root().is_empty());
    }
}
