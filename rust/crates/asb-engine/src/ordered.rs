//! A map with the order of a JavaScript object.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// A key keeps its place, and a key that comes back after a delete goes to the end. Only `ordered` needs a sort, so a delete costs nothing.
#[derive(Debug)]
pub(crate) struct OrderedMap<K, V> {
    entries: HashMap<K, (u64, V)>,
    next_place: u64,
}

impl<K, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        Self { entries: HashMap::new(), next_place: 0 }
    }
}

impl<K: Eq + Hash, V> OrderedMap<K, V> {
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn contains<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.entries.contains_key(key)
    }

    pub(crate) fn get<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.entries.get(key).map(|(_, value)| value)
    }

    pub(crate) fn get_mut<Q: Eq + Hash + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.entries.get_mut(key).map(|(_, value)| value)
    }

    /// `map[key] ??= make()`
    pub(crate) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        let (_, value) = self.entries.entry(key).or_insert_with(|| {
            self.next_place += 1;
            (self.next_place, make())
        });
        value
    }

    /// `false` when there was no such key.
    pub(crate) fn remove<Q: Eq + Hash + ?Sized>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.entries.remove(key).is_some()
    }

    /// Looks at each entry, in no order.
    pub(crate) fn retain(&mut self, mut is_kept: impl FnMut(&K, &mut V) -> bool) {
        self.entries.retain(|key, (_, value)| is_kept(key, value));
    }

    pub(crate) fn ordered(&self) -> Vec<(&K, &V)> {
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_unstable_by_key(|(_, (place, _))| *place);
        entries.into_iter().map(|(key, (_, value))| (key, value)).collect()
    }
}
