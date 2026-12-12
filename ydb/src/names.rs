//! A mapping that knows how many of its keys have the form `module:name`.
//!
//! A path may name a node without its module (RFC 7951 §4). The count tells that there is
//! nothing to search for in a mapping without qualified keys, so that a key that is missing
//! does not cost a look at every key.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::Hash;
use std::ops::Deref;

use indexmap::IndexMap;

/// Is `s` a YANG identifier (RFC 7950 §6.2)?
pub(crate) fn is_identifier(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && c.all(|x| x.is_ascii_alphanumeric() || matches!(x, '_' | '-' | '.'))
}

/// The name in `module:name`, if `key` has that form.
pub(crate) fn local_name(key: &str) -> Option<&str> {
    let (module, name) = key.split_once(':')?;
    (is_identifier(module) && is_identifier(name)).then_some(name)
}

fn counts(key: &str) -> usize {
    usize::from(local_name(key).is_some())
}

/// The entries of a mapping node ([`Value::Map`](crate::Value::Map) and
/// [`Value::OMap`](crate::Value::OMap)). `M` is the map that holds them, and `Names<M>`
/// reads like it. A change of the keys goes through the methods here.
#[derive(Clone, Default)]
pub struct Names<M> {
    map: M,
    qualified: usize,
}

impl<M> Names<M> {
    /// The number of keys of the form `module:name`.
    pub(crate) fn qualified(&self) -> usize {
        self.qualified
    }

    /// The map itself.
    pub fn into_inner(self) -> M {
        self.map
    }
}

impl<M> Deref for Names<M> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.map
    }
}

impl<M: fmt::Debug> fmt::Debug for Names<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.map.fmt(f)
    }
}

impl<M: PartialEq> PartialEq for Names<M> {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl<M: IntoIterator> IntoIterator for Names<M> {
    type Item = M::Item;
    type IntoIter = M::IntoIter;

    fn into_iter(self) -> M::IntoIter {
        self.map.into_iter()
    }
}

impl<'a, M> IntoIterator for &'a Names<M>
where
    &'a M: IntoIterator,
{
    type Item = <&'a M as IntoIterator>::Item;
    type IntoIter = <&'a M as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&self.map).into_iter()
    }
}

impl<V> From<BTreeMap<String, V>> for Names<BTreeMap<String, V>> {
    fn from(map: BTreeMap<String, V>) -> Self {
        let qualified = map.keys().map(|k| counts(k)).sum();
        Names { map, qualified }
    }
}

impl<V> From<IndexMap<String, V>> for Names<IndexMap<String, V>> {
    fn from(map: IndexMap<String, V>) -> Self {
        let qualified = map.keys().map(|k| counts(k)).sum();
        Names { map, qualified }
    }
}

impl<V> Names<BTreeMap<String, V>> {
    /// As [`BTreeMap::insert`].
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        let n = counts(&key);
        let old = self.map.insert(key, value);
        if old.is_none() {
            self.qualified += n;
        }
        old
    }

    /// As [`BTreeMap::remove`].
    pub fn remove(&mut self, key: &str) -> Option<V> {
        let old = self.map.remove(key);
        if old.is_some() {
            self.qualified -= counts(key);
        }
        old
    }

    /// As [`BTreeMap::get_mut`].
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        String: Borrow<Q>,
    {
        self.map.get_mut(key)
    }

    /// As [`BTreeMap::retain`].
    pub fn retain(&mut self, mut keep: impl FnMut(&String, &mut V) -> bool) {
        let qualified = &mut self.qualified;
        self.map.retain(|k, v| {
            let stays = keep(k, v);
            if !stays {
                *qualified -= counts(k);
            }
            stays
        });
    }

    /// As [`BTreeMap::values_mut`].
    pub fn values_mut(&mut self) -> std::collections::btree_map::ValuesMut<'_, String, V> {
        self.map.values_mut()
    }

    /// As [`BTreeMap::iter_mut`].
    pub fn iter_mut(&mut self) -> std::collections::btree_map::IterMut<'_, String, V> {
        self.map.iter_mut()
    }
}

impl<V> Names<IndexMap<String, V>> {
    /// As [`IndexMap::insert`].
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        let n = counts(&key);
        let old = self.map.insert(key, value);
        if old.is_none() {
            self.qualified += n;
        }
        old
    }

    /// As [`IndexMap::shift_insert`].
    pub fn shift_insert(&mut self, index: usize, key: String, value: V) -> Option<V> {
        let n = counts(&key);
        let old = self.map.shift_insert(index, key, value);
        if old.is_none() {
            self.qualified += n;
        }
        old
    }

    /// As [`IndexMap::shift_remove`].
    pub fn shift_remove(&mut self, key: &str) -> Option<V> {
        let old = self.map.shift_remove(key);
        if old.is_some() {
            self.qualified -= counts(key);
        }
        old
    }

    /// As [`IndexMap::shift_remove_entry`].
    pub fn shift_remove_entry(&mut self, key: &str) -> Option<(String, V)> {
        let old = self.map.shift_remove_entry(key);
        if old.is_some() {
            self.qualified -= counts(key);
        }
        old
    }

    /// As [`IndexMap::retain`].
    pub fn retain(&mut self, mut keep: impl FnMut(&String, &mut V) -> bool) {
        let qualified = &mut self.qualified;
        self.map.retain(|k, v| {
            let stays = keep(k, v);
            if !stays {
                *qualified -= counts(k);
            }
            stays
        });
    }

    /// As [`IndexMap::get_mut`].
    pub fn get_mut<Q: Hash + indexmap::Equivalent<String> + ?Sized>(
        &mut self,
        key: &Q,
    ) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    /// As [`IndexMap::values_mut`].
    pub fn values_mut(&mut self) -> indexmap::map::ValuesMut<'_, String, V> {
        self.map.values_mut()
    }

    /// As [`IndexMap::iter_mut`].
    pub fn iter_mut(&mut self) -> indexmap::map::IterMut<'_, String, V> {
        self.map.iter_mut()
    }
}

impl<V> FromIterator<(String, V)> for Names<BTreeMap<String, V>> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(entries: I) -> Self {
        BTreeMap::from_iter(entries).into()
    }
}

impl<V> FromIterator<(String, V)> for Names<IndexMap<String, V>> {
    fn from_iter<I: IntoIterator<Item = (String, V)>>(entries: I) -> Self {
        IndexMap::from_iter(entries).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_count_follows_every_change_of_the_keys() {
        let mut sorted: Names<BTreeMap<String, u8>> = Default::default();
        let mut ordered: Names<IndexMap<String, u8>> = Default::default();
        for k in ["plain", "a:x", "fd00::1", "udp:80"] {
            sorted.insert(k.into(), 1);
            ordered.insert(k.into(), 1);
        }
        // only `a:x` is a qualified name
        assert_eq!((sorted.qualified(), ordered.qualified()), (1, 1));
        // a second value for a key is not a second key
        sorted.insert("a:x".into(), 2);
        ordered.shift_insert(0, "a:x".into(), 2);
        assert_eq!((sorted.qualified(), ordered.qualified()), (1, 1));
        ordered.shift_insert(0, "b:y".into(), 3);
        assert_eq!(ordered.qualified(), 2);
        // what is not there takes nothing off
        sorted.remove("no:such");
        ordered.shift_remove("no:such");
        assert_eq!((sorted.qualified(), ordered.qualified()), (1, 2));
        sorted.remove("a:x");
        ordered.shift_remove("a:x");
        ordered.shift_remove("plain");
        assert_eq!((sorted.qualified(), ordered.qualified()), (0, 1));
        ordered.insert("c:z".into(), 4);
        sorted.insert("c:z".into(), 4);
        assert_eq!(ordered.shift_remove_entry("c:z"), Some(("c:z".into(), 4)));
        sorted.retain(|k, _| k != "c:z");
        ordered.retain(|k, _| k != "b:y");
        assert_eq!((sorted.qualified(), ordered.qualified()), (0, 0));
        let from: Names<_> = BTreeMap::from([("m:n".to_owned(), 1u8), ("o".to_owned(), 2)]).into();
        assert_eq!(from.qualified(), 1);
    }
}
