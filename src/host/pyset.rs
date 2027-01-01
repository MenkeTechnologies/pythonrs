//! The elements of a `set`/`frozenset` and the order they iterate in.
//!
//! A CPython set iterates (and reprs) in the slot order of its open-addressing
//! table (`Objects/setobject.c`), not in insertion order. That order depends on
//! every element's hash and on the table's history: its size, and the dummy
//! entries deletions leave behind. Numbers, `None`, tuples of them and user
//! `__hash__` results hash alike in every process, and `str`/`bytes` hash from
//! `PYTHONHASHSEED`, so the order is observable and reproducible.
//!
//! [`SetMap`] finds elements by [`PKey`] in an `IndexMap` and models the table
//! beside it. A set that has only ever been added to, one element at a time,
//! keeps no table: inserting its elements in order into a fresh one rebuilds
//! it, so the common build-and-test-membership set never pays for it. The first
//! deletion or presizing merge builds the table, which is kept up to date from
//! then on.

use super::{PKey, PyHasher};
use fusevm::Value;
use indexmap::map::Entry;
use indexmap::IndexMap;
use std::borrow::Cow;

type Entries = IndexMap<PKey, Value, PyHasher>;

/// `PySet_MINSIZE`.
const MINSIZE: usize = 8;
/// `LINEAR_PROBES`.
const LINEAR_PROBES: usize = 9;
/// `PERTURB_SHIFT`.
const PERTURB_SHIFT: u32 = 5;

/// One slot of the modelled table; `entry` indexes [`SetMap::entries`].
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Empty,
    /// A deleted entry (`dummy`), which still occupies its slot.
    Dummy,
    Live {
        hash: i64,
        entry: u32,
    },
}

/// The slots each probe round visits, in `setobject.c`'s order: a run of up to
/// `LINEAR_PROBES + 1` neighbours, then a perturbed jump.
struct Probe {
    mask: usize,
    perturb: u64,
    at: usize,
}

impl Probe {
    fn new(mask: usize, hash: i64) -> Probe {
        Probe {
            mask,
            perturb: hash as u64,
            at: hash as usize & mask,
        }
    }

    fn run(&self) -> std::ops::RangeInclusive<usize> {
        let extra = if self.at + LINEAR_PROBES <= self.mask {
            LINEAR_PROBES
        } else {
            0
        };
        self.at..=self.at + extra
    }

    fn jump(&mut self) {
        self.perturb >>= PERTURB_SHIFT;
        self.at = self
            .at
            .wrapping_mul(5)
            .wrapping_add(1)
            .wrapping_add(self.perturb as usize)
            & self.mask;
    }
}

/// `PySetObject`'s table: `slots`, `fill` (live and dummy entries), `used`.
#[derive(Clone)]
struct Table {
    slots: Vec<Slot>,
    fill: usize,
    used: usize,
}

impl Table {
    fn with_size(size: usize) -> Table {
        Table {
            slots: vec![Slot::Empty; size],
            fill: 0,
            used: 0,
        }
    }

    fn mask(&self) -> usize {
        self.slots.len() - 1
    }

    /// The slot holding `entry`, whose hash is `hash`.
    fn find(&self, hash: i64, entry: usize) -> usize {
        let wanted = Slot::Live {
            hash,
            entry: entry as u32,
        };
        let mut probe = Probe::new(self.mask(), hash);
        loop {
            if let Some(i) = probe.run().find(|&i| self.slots[i] == wanted) {
                return i;
            }
            probe.jump();
        }
    }

    /// `set_add_entry` for an element known to be absent: it takes the last
    /// dummy probed on the way to an empty slot, or that empty slot, which can
    /// grow the table.
    fn add(&mut self, hash: i64, entry: usize) {
        let live = Slot::Live {
            hash,
            entry: entry as u32,
        };
        let mut probe = Probe::new(self.mask(), hash);
        let mut dummy = None;
        let empty = 'search: loop {
            for i in probe.run() {
                match self.slots[i] {
                    Slot::Empty => break 'search i,
                    Slot::Dummy => dummy = Some(i),
                    Slot::Live { .. } => {}
                }
            }
            probe.jump();
        };
        self.used += 1;
        if let Some(i) = dummy {
            self.slots[i] = live;
            return;
        }
        self.slots[empty] = live;
        self.fill += 1;
        if self.fill * 5 >= self.mask() * 3 {
            self.resize(self.grown());
        }
    }

    /// The size `set_add_entry` and `set_difference_update_internal` ask for.
    fn grown(&self) -> usize {
        if self.used > 50000 {
            self.used * 2
        } else {
            self.used * 4
        }
    }

    /// `set_insert_clean`: the first empty slot of a table without dummies.
    fn insert_clean(&mut self, hash: i64, entry: u32) {
        let mut probe = Probe::new(self.mask(), hash);
        loop {
            if let Some(i) = probe.run().find(|&i| self.slots[i] == Slot::Empty) {
                self.slots[i] = Slot::Live { hash, entry };
                return;
            }
            probe.jump();
        }
    }

    /// `set_table_resize`: the smallest table larger than `minused`, refilled in
    /// slot order without the dummies.
    fn resize(&mut self, minused: usize) {
        let mut size = MINSIZE;
        while size <= minused {
            size <<= 1;
        }
        if size == MINSIZE && self.slots.len() == MINSIZE && self.fill == self.used {
            return;
        }
        let old = std::mem::replace(&mut self.slots, vec![Slot::Empty; size]);
        self.fill = self.used;
        for slot in old {
            if let Slot::Live { hash, entry } = slot {
                self.insert_clean(hash, entry);
            }
        }
    }

    /// The one big resize before merging `incoming` elements.
    fn presize(&mut self, incoming: usize) {
        if (self.fill + incoming) * 5 >= self.mask() * 3 {
            self.resize((self.used + incoming) * 2);
        }
    }

    /// The live entries' indices, in slot order.
    fn order(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots.iter().filter_map(|s| match s {
            Slot::Live { entry, .. } => Some(*entry as usize),
            _ => None,
        })
    }
}

/// A set's elements: key → original element. Reading goes through the
/// `IndexMap` ([`Deref`](std::ops::Deref)), whose own order means nothing;
/// [`SetMap::ordered`] is the order Python sees.
#[derive(Clone, Default)]
pub struct SetMap {
    entries: Entries,
    /// The table, once replaying `entries` no longer rebuilds it.
    table: Option<Table>,
    /// `set.pop()`'s search finger.
    finger: usize,
}

impl std::ops::Deref for SetMap {
    type Target = Entries;
    fn deref(&self) -> &Entries {
        &self.entries
    }
}

impl IntoIterator for SetMap {
    type Item = (PKey, Value);
    type IntoIter = indexmap::map::IntoIter<PKey, Value>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl FromIterator<(PKey, Value)> for SetMap {
    fn from_iter<I: IntoIterator<Item = (PKey, Value)>>(items: I) -> SetMap {
        let mut out = SetMap::default();
        for (key, item) in items {
            out.add(key, item);
        }
        out
    }
}

fn hash_of(key: &PKey) -> i64 {
    crate::builtins::hash_key(key)
}

impl SetMap {
    /// The table, rebuilt by replay when the set does not keep one.
    fn table(&self) -> Cow<'_, Table> {
        match &self.table {
            Some(t) => Cow::Borrowed(t),
            None => {
                let mut t = Table::with_size(MINSIZE);
                for (entry, key) in self.entries.keys().enumerate() {
                    t.add(hash_of(key), entry);
                }
                Cow::Owned(t)
            }
        }
    }

    /// The table, kept from here on.
    fn keep_table(&mut self) -> &mut Table {
        if self.table.is_none() {
            self.table = Some(self.table().into_owned());
        }
        self.table.as_mut().unwrap()
    }

    /// The elements in iteration order.
    pub fn ordered(&self) -> Vec<(&PKey, &Value)> {
        let at = |i| self.entries.get_index(i).unwrap();
        self.table().order().map(at).collect()
    }

    /// Add an element; one already present stays as it is. Whether it was new.
    pub fn add(&mut self, key: PKey, item: Value) -> bool {
        match self.entries.entry(key) {
            Entry::Occupied(_) => false,
            Entry::Vacant(slot) => {
                if let Some(t) = &mut self.table {
                    t.add(hash_of(slot.key()), slot.index());
                }
                slot.insert(item);
                true
            }
        }
    }

    /// Remove an element, leaving a dummy in its slot (`set_discard_entry`).
    pub fn discard(&mut self, key: &PKey) -> Option<Value> {
        let entry = self.entries.get_index_of(key)?;
        let hash = hash_of(key);
        let slot = self.keep_table().find(hash, entry);
        Some(self.vacate(slot, entry).1)
    }

    /// `set_pop_impl`: the first element at or after the finger.
    pub fn pop(&mut self) -> Option<Value> {
        if self.entries.is_empty() {
            return None;
        }
        let finger = self.finger;
        let table = self.keep_table();
        let size = table.slots.len();
        let (slot, entry) = (finger & (size - 1)..size)
            .chain(0..size)
            .find_map(|i| match table.slots[i] {
                Slot::Live { entry, .. } => Some((i, entry as usize)),
                _ => None,
            })?;
        self.finger = slot + 1;
        Some(self.vacate(slot, entry).1)
    }

    /// Turn `slot` into a dummy and drop its entry. The last entry takes the
    /// dropped one's index, so its slot is pointed there.
    fn vacate(&mut self, slot: usize, entry: usize) -> (PKey, Value) {
        let removed = self.entries.swap_remove_index(entry).unwrap();
        let moved = self.entries.get_index(entry).map(|(k, _)| hash_of(k));
        let last = self.entries.len();
        let table = self.table.as_mut().unwrap();
        table.slots[slot] = Slot::Dummy;
        table.used -= 1;
        if let Some(hash) = moved {
            let at = table.find(hash, last);
            table.slots[at] = Slot::Live {
                hash,
                entry: entry as u32,
            };
        }
        removed
    }

    /// `set_clear_internal`. The finger stays, as it does there.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.table = None;
    }

    /// Make room for `incoming` elements at once, as merging a dict does
    /// (`set_update_dict_lock_held`); the keys are then added one by one.
    pub fn presize(&mut self, incoming: usize) {
        if self.table.is_some() || (self.len() + incoming) * 5 >= (MINSIZE - 1) * 3 {
            self.keep_table().presize(incoming);
        }
    }

    /// `set_merge_lock_held`: add every element of another set.
    pub fn merge(&mut self, other: &SetMap) {
        if other.is_empty() {
            return;
        }
        let from = other.table();
        self.presize(other.len());
        let table = self.table();
        let verbatim = table.fill == 0 && table.mask() == from.mask() && from.fill == from.used;
        if verbatim {
            self.entries = other.entries.clone();
            self.table = other.table.clone();
            return;
        }
        for entry in from.order() {
            let (key, item) = other.entries.get_index(entry).unwrap();
            self.add(key.clone(), item.clone());
        }
    }

    /// `set_copy`.
    pub fn copied(&self) -> SetMap {
        let mut out = SetMap::default();
        out.merge(self);
        out
    }

    /// `set_intersection` of two sets: the smaller one (`other` on a tie) is
    /// walked, and its own elements are the ones kept.
    pub fn intersection(&self, other: &SetMap) -> SetMap {
        let (walk, probe) = if other.len() > self.len() {
            (self, other)
        } else {
            (other, self)
        };
        let kept = walk.ordered().into_iter();
        kept.filter(|(k, _)| probe.contains_key(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// `set_difference` from a set or dict of `len` keys that holds the keys
    /// `holds` accepts and `keys` lists: a copy with those discarded when this
    /// set is over four times larger, else a new set of the elements it lacks.
    pub fn difference<'a>(
        &self,
        len: usize,
        keys: impl Iterator<Item = &'a PKey>,
        holds: impl Fn(&PKey) -> bool,
    ) -> SetMap {
        if self.len() >> 2 > len {
            let mut out = self.copied();
            out.discard_all(keys);
            return out;
        }
        let kept = self.ordered().into_iter();
        kept.filter(|(k, _)| !holds(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// `set_difference_update_internal`: discard `keys`, then rebuild the table
    /// if more than a quarter of it is dummies.
    pub fn discard_all<'a>(&mut self, keys: impl Iterator<Item = &'a PKey>) {
        for key in keys {
            self.discard(key);
        }
        if let Some(t) = &mut self.table {
            if t.fill - t.used > t.mask() / 4 {
                t.resize(t.grown());
            }
        }
    }

    /// `set_swap_bodies`: take over another set's elements and table. The finger
    /// is not part of the body, so this set's stays.
    pub fn take_body(&mut self, other: SetMap) {
        self.entries = other.entries;
        self.table = other.table;
    }

    /// Discard the element if present, add it if not.
    pub fn toggle(&mut self, key: PKey, item: Value) {
        if self.discard(&key).is_none() {
            self.add(key, item);
        }
    }

    /// `set_symmetric_difference_update_set`: toggle each element of `other`.
    pub fn symmetric_difference_update(&mut self, other: &SetMap) {
        for (key, item) in other.ordered() {
            self.toggle(key.clone(), item.clone());
        }
    }

    /// The same elements under the keys `rekey` gives them, which must hash as
    /// the old ones did; the layout is unchanged unless two keys became equal.
    pub fn rekeyed<E>(
        &self,
        mut rekey: impl FnMut(&Value) -> Result<PKey, E>,
    ) -> Result<SetMap, E> {
        let mut entries = Entries::default();
        for item in self.entries.values() {
            entries.entry(rekey(item)?).or_insert_with(|| item.clone());
        }
        let table = self.table.clone().filter(|_| entries.len() == self.len());
        Ok(SetMap {
            entries,
            table,
            finger: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(items: &[i64]) -> SetMap {
        items
            .iter()
            .map(|&n| (PKey::Int(n), Value::Int(n)))
            .collect()
    }

    fn listed(s: &SetMap) -> Vec<i64> {
        s.ordered()
            .into_iter()
            .map(|(_, v)| match v {
                Value::Int(n) => *n,
                _ => unreachable!(),
            })
            .collect()
    }

    /// The orders are CPython 3.15.3's.
    #[test]
    fn a_deleted_slot_is_reused_by_the_last_dummy_probed() {
        let mut s = ints(&[8, 16, 24, 32]);
        s.discard(&PKey::Int(16));
        s.add(PKey::Int(40), Value::Int(40));
        assert_eq!(listed(&s), [32, 8, 40, 24]);
    }

    #[test]
    fn a_difference_from_a_much_larger_set_keeps_its_table() {
        let a = ints(&[14, 275, 22, 264, 205, 278, 288, 62, 251, 47, 353, 85]);
        let b = ints(&[275, 234]);
        let d = a.difference(b.len(), b.keys(), |k| b.contains_key(k));
        assert_eq!(
            listed(&d),
            [288, 353, 264, 205, 14, 47, 85, 22, 278, 251, 62]
        );
    }

    #[test]
    fn pop_resumes_at_its_finger() {
        let mut s = ints(&[1, 9, 17]);
        s.pop();
        s.add(PKey::Int(25), Value::Int(25));
        assert_eq!(listed(&s), [25, 9, 17]);
        assert!(matches!(s.pop(), Some(Value::Int(9))));
    }
}
