//! The mined coins a wallet only counts, held so that millions of them fit in a browser.
//!
//! A wallet that mined block by block for long counts millions of coins. As a map from
//! nullifier to place and amount, five million are half a gigabyte, half as much again whenever
//! the map grows, and the wallet keeps what it knew a while ago to go back to (`crate::earlier`),
//! the state an app wrote down, and the bytes of each save: every one of them the same coins once
//! more. A browser gives the engine two gigabytes, which that does not fit in.
//!
//! So the coins are kept in the tree's order, in groups of a few hundred leaves, and a copy of
//! them shares every group that is the same in both: a copy costs a pointer a group, and a
//! change copies the one group it is in. Coins are found a chunk of the chain at a time and
//! woken from one end, so what changes is a few groups, and what the wallet put aside a minute
//! ago is the same memory as what it holds now. Beside the groups is a table that finds a coin
//! by its nullifier: eight bytes a coin, which no copy carries until it is asked for one.
//!
//! Saved, they are what they always were: a map and its total.

use hashbrown::HashTable;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
    ser::{SerializeMap, SerializeStruct},
};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::{Arc, OnceLock},
};

/// A group is the coins of this many leaves of the tree, as a power of two
const GROUP_BITS: u32 = 8;

/// The bytes a coin is saved as: its nullifier, its place, its amount
pub(crate) const COIN_BYTES: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Coin {
    position: u64,
    value: u64,
    nullifier: [u8; 32],
}

/// By the group's first leaf over its size, each in the tree's order with one coin a leaf
type Groups = BTreeMap<u64, Arc<Vec<Coin>>>;

/// The mined coins a wallet only counts: for each, the nullifier that spending it reveals, its
/// place in the tree and its amount.
///
/// Every block pays its miner a coin of its own, ten a second on the whole network, and a wallet
/// that keeps each as a note with its path keeps some 350 bytes for it and twice that in memory.
/// A browser holds a few hundred thousand of those and then no more.
/// So past a number of notes (`Rewards::awake_at_most`, which the app sets) a reward of the
/// wallet's is no note: it is counted here. It is part of the balance, it leaves the balance
/// when the chain shows its nullifier, and it cannot be paid from this wallet as it is, which
/// keeps no path for it.
#[derive(Clone, Debug, Default)]
pub struct Dormant {
    groups: Groups,
    /// A coin at a leaf that holds one already. The chain has one coin a leaf, so there is none.
    spill: HashMap<[u8; 32], (u64, u64)>,
    /// How many are in the groups
    grouped: usize,
    total: u64,
    /// Where each coin of the groups is, by its nullifier: made when a coin is first asked for
    index: OnceLock<HashTable<u64>>,
}

/// The coin at a leaf
fn held(groups: &Groups, position: u64) -> Option<&Coin> {
    let group = groups.get(&(position >> GROUP_BITS))?;
    group.binary_search_by_key(&position, |coin| coin.position).ok().map(|at| &group[at])
}

/// A nullifier is as good as random already; this only spreads one that a test wrote by hand
fn hash(nullifier: &[u8; 32]) -> u64 {
    nullifier.chunks_exact(8).fold(0u64, |hash, word| {
        (hash.rotate_left(5) ^ u64::from_le_bytes(word.try_into().expect("eight bytes"))).wrapping_mul(0x517c_c1b7_2722_0a95)
    })
}

fn hash_at(groups: &Groups, position: u64) -> u64 {
    held(groups, position).map_or(0, |coin| hash(&coin.nullifier))
}

impl Dormant {
    pub fn len(&self) -> usize {
        self.grouped + self.spill.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What they are worth together
    pub fn total(&self) -> u64 {
        self.total
    }

    fn index(&self) -> &HashTable<u64> {
        self.index.get_or_init(|| {
            let mut index = HashTable::with_capacity(self.grouped);
            for coin in self.groups.values().flat_map(|group| group.iter()) {
                index.insert_unique(hash(&coin.nullifier), coin.position, |position| hash_at(&self.groups, *position));
            }
            index
        })
    }

    /// The place and the amount of the one with this nullifier, if it is here
    fn find(&self, nullifier: &[u8; 32]) -> Option<(u64, u64)> {
        let of_it = |position: &u64| held(&self.groups, *position).is_some_and(|coin| coin.nullifier == *nullifier);
        match self.index().find(hash(nullifier), of_it) {
            Some(position) => held(&self.groups, *position).map(|coin| (coin.position, coin.value)),
            None if self.spill.is_empty() => None,
            None => self.spill.get(nullifier).copied(),
        }
    }

    /// What the one with this nullifier is worth, if it is here
    pub fn value_of(&self, nullifier: &[u8; 32]) -> Option<u64> {
        self.find(nullifier).map(|(_, value)| value)
    }

    pub fn nullifiers(&self) -> impl Iterator<Item = &[u8; 32]> {
        self.coins().map(|(nullifier, ..)| nullifier)
    }

    /// Each coin: the nullifier that spending it reveals, its place in the tree, its amount.
    /// In the tree's order.
    pub fn coins(&self) -> impl Iterator<Item = (&[u8; 32], u64, u64)> {
        let grouped = self.groups.values().flat_map(|group| group.iter()).map(|coin| (&coin.nullifier, coin.position, coin.value));
        grouped.chain(self.spill.iter().map(|(nullifier, (position, value))| (nullifier, *position, *value)))
    }

    /// Takes out a coin that became a note of the wallet's, with its path
    pub(crate) fn wake(&mut self, nullifier: &[u8; 32]) -> Option<u64> {
        self.spend(nullifier)
    }

    /// A coin that is here already stays as it is
    pub(crate) fn add(&mut self, nullifier: [u8; 32], position: u64, value: u64) {
        if self.find(&nullifier).is_some() {
            return;
        }
        self.total = self.total.saturating_add(value);
        if held(&self.groups, position).is_some() {
            self.spill.insert(nullifier, (position, value));
            return;
        }
        let group = Arc::make_mut(self.groups.entry(position >> GROUP_BITS).or_default());
        let at = group.partition_point(|coin| coin.position < position);
        group.insert(at, Coin { position, value, nullifier });
        self.grouped += 1;
        let groups = &self.groups;
        if let Some(index) = self.index.get_mut() {
            index.insert_unique(hash(&nullifier), position, |position| hash_at(groups, *position));
        }
    }

    /// Takes out the one that was spent, and returns what it was worth
    pub(crate) fn spend(&mut self, nullifier: &[u8; 32]) -> Option<u64> {
        let (position, value) = self.find(nullifier)?;
        self.total = self.total.saturating_sub(value);
        if !held(&self.groups, position).is_some_and(|coin| coin.nullifier == *nullifier) {
            self.spill.remove(nullifier);
            return Some(value);
        }
        if let Some(index) = self.index.get_mut()
            && let Ok(entry) = index.find_entry(hash(nullifier), |at| *at == position)
        {
            entry.remove();
        }
        let key = position >> GROUP_BITS;
        let group = Arc::make_mut(self.groups.get_mut(&key).expect("the coin is in it"));
        let at = group.binary_search_by_key(&position, |coin| coin.position).expect("the coin is in it");
        group.remove(at);
        if group.is_empty() {
            self.groups.remove(&key);
        }
        self.grouped -= 1;
        Some(value)
    }

    /// The same coins, sharing this one's memory, without the table that finds a coin by its
    /// nullifier: what a state put aside holds. A change to either leaves the other as it is.
    pub(crate) fn aside(&self) -> Self {
        Self { groups: self.groups.clone(), spill: self.spill.clone(), grouped: self.grouped, total: self.total, index: OnceLock::new() }
    }

    /// Has this one use `other`'s memory for every group that is the same in both: for coins
    /// read back from what was saved, beside the ones the wallet holds
    pub(crate) fn share_with(&mut self, other: &Self) {
        for (key, group) in self.groups.iter_mut() {
            if let Some(theirs) = other.groups.get(key)
                && !Arc::ptr_eq(group, theirs)
                && **group == **theirs
            {
                *group = theirs.clone();
            }
        }
    }

    /// From coins in any order
    fn of(coins: impl Iterator<Item = Coin>) -> Self {
        let mut read = Reading::default();
        for coin in coins {
            read.take(coin);
        }
        read.done()
    }
}

impl PartialEq for Dormant {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() || self.total != other.total {
            return false;
        }
        if self.spill.is_empty() && other.spill.is_empty() {
            return self.groups == other.groups;
        }
        let sorted = |coins: &Self| {
            let mut coins: Vec<([u8; 32], u64, u64)> = coins.coins().map(|(nullifier, position, value)| (*nullifier, position, value)).collect();
            coins.sort_unstable();
            coins
        };
        sorted(self) == sorted(other)
    }
}

impl Eq for Dormant {}

/// Coins as they come out of what was saved: in the tree's order from a wallet that saved them
/// so, in no order from one of before
#[derive(Default)]
struct Reading {
    groups: BTreeMap<u64, Vec<Coin>>,
    /// The coins of one group that came one after another, not yet in `groups`
    run: Vec<Coin>,
}

impl Reading {
    fn take(&mut self, coin: Coin) {
        if self.run.last().is_some_and(|last| last.position >> GROUP_BITS != coin.position >> GROUP_BITS) {
            self.end_run();
        }
        self.run.push(coin);
    }

    fn end_run(&mut self) {
        if let Some(first) = self.run.first() {
            self.groups.entry(first.position >> GROUP_BITS).or_default().append(&mut self.run);
        }
    }

    fn done(mut self) -> Dormant {
        self.end_run();
        let mut dormant = Dormant::default();
        for (key, mut group) in self.groups {
            if !group.is_sorted_by_key(|coin| coin.position) {
                group.sort_unstable_by_key(|coin| (coin.position, coin.nullifier));
            }
            // One coin a leaf. A second one there is kept beside the groups, the same one twice is one.
            let mut kept: Vec<Coin> = Vec::with_capacity(group.len());
            for coin in group {
                match kept.last() {
                    Some(last) if last.position == coin.position => {
                        if last.nullifier != coin.nullifier && dormant.spill.insert(coin.nullifier, (coin.position, coin.value)).is_none() {
                            dormant.total = dormant.total.saturating_add(coin.value);
                        }
                    }
                    _ => {
                        dormant.total = dormant.total.saturating_add(coin.value);
                        kept.push(coin);
                    }
                }
            }
            kept.shrink_to_fit();
            dormant.grouped += kept.len();
            dormant.groups.insert(key, Arc::new(kept));
        }
        dormant
    }
}

/// Saved as the map from nullifier to place and amount that it was kept as, and the total
impl Serialize for Dormant {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut parts = serializer.serialize_struct("Dormant", 2)?;
        parts.serialize_field("pieces", &Pieces(self))?;
        parts.serialize_field("total", &self.total)?;
        parts.end()
    }
}

struct Pieces<'a>(&'a Dormant);

impl Serialize for Pieces<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (nullifier, position, value) in self.0.coins() {
            map.serialize_entry(nullifier, &(position, value))?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Dormant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "Dormant")]
        struct Saved {
            pieces: Read,
            // What the coins are worth is added up from the coins
            #[allow(dead_code)]
            total: u64,
        }
        Ok(Saved::deserialize(deserializer)?.pieces.0)
    }
}

struct Read(Dormant);

impl<'de> Deserialize<'de> for Read {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Coins;
        impl<'de> Visitor<'de> for Coins {
            type Value = Read;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("the coins a wallet only counts")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Read, A::Error> {
                let mut read = Reading::default();
                while let Some((nullifier, (position, value))) = map.next_entry::<[u8; 32], (u64, u64)>()? {
                    read.take(Coin { position, value, nullifier });
                }
                Ok(Read(read.done()))
            }
        }
        deserializer.deserialize_map(Coins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the coins were kept as before, and are still saved as
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct Before {
        pieces: HashMap<[u8; 32], (u64, u64)>,
        total: u64,
    }

    impl Before {
        fn add(&mut self, nullifier: [u8; 32], position: u64, value: u64) {
            if !self.pieces.contains_key(&nullifier) {
                self.pieces.insert(nullifier, (position, value));
                self.total += value;
            }
        }

        fn spend(&mut self, nullifier: &[u8; 32]) -> Option<u64> {
            let (_, value) = self.pieces.remove(nullifier)?;
            self.total -= value;
            Some(value)
        }
    }

    /// Numbers that look random and are the same at every run
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn nullifier(&mut self) -> [u8; 32] {
            let mut nullifier = [0; 32];
            for word in nullifier.chunks_exact_mut(8) {
                word.copy_from_slice(&self.roll().to_le_bytes());
            }
            nullifier
        }
    }

    fn same(now: &Dormant, before: &Before) {
        assert_eq!((now.len(), now.total()), (before.pieces.len(), before.total));
        let coins: HashMap<[u8; 32], (u64, u64)> = now.coins().map(|(nullifier, position, value)| (*nullifier, (position, value))).collect();
        assert_eq!(coins, before.pieces);
        for (nullifier, (_, value)) in &before.pieces {
            assert_eq!(now.value_of(nullifier), Some(*value));
        }
    }

    #[test]
    fn the_coins_are_what_a_map_of_them_holds_through_everything_done_with_them() {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
        let (mut now, mut before) = (Dormant::default(), Before::default());
        let mut known: Vec<[u8; 32]> = Vec::new();
        // What was put aside on the way, each with the map as it was then
        let mut aside: Vec<(Dormant, Before)> = Vec::new();
        for step in 0..60_000u32 {
            match dice.roll() % 10 {
                // A coin at a leaf near the last ones, as the chain's order has them, or anywhere
                0..=5 => {
                    let nullifier = dice.nullifier();
                    let position = if dice.roll() % 4 == 0 { dice.roll() % 3_000_000 } else { u64::from(step) * 3 + dice.roll() % 700 };
                    let value = 1 + dice.roll() % 1_000_000;
                    // Now and then a leaf that holds a coin already, which the chain never has
                    let position = if dice.roll() % 200 == 0 { before.pieces.values().next().map_or(position, |(position, _)| *position) } else { position };
                    now.add(nullifier, position, value);
                    before.add(nullifier, position, value);
                    known.push(nullifier);
                }
                // One that is there, a second time
                6 if !known.is_empty() => {
                    let nullifier = known[(dice.roll() % known.len() as u64) as usize];
                    let (position, value) = (dice.roll() % 1_000, dice.roll() % 1_000);
                    now.add(nullifier, position, value);
                    before.add(nullifier, position, value);
                }
                7..=8 if !known.is_empty() => {
                    let nullifier = known.swap_remove((dice.roll() % known.len() as u64) as usize);
                    assert_eq!(now.spend(&nullifier), before.spend(&nullifier));
                    assert_eq!(now.value_of(&nullifier), None);
                    known.push(nullifier);
                }
                _ => {
                    let nullifier = dice.nullifier();
                    assert_eq!((now.value_of(&nullifier), now.spend(&nullifier)), (None, None));
                }
            }
            if step % 7_000 == 0 {
                aside.push((if step % 14_000 == 0 { now.aside() } else { now.clone() }, before.clone()));
            }
        }
        same(&now, &before);
        // What was put aside is as it was then, whatever was done since
        for (kept, then) in &aside {
            same(kept, then);
        }
        // And one of them changed leaves the wallet's as it is
        let (mut kept, mut then) = aside.swap_remove(3);
        for nullifier in known.iter().take(5_000) {
            assert_eq!(kept.spend(nullifier), then.spend(nullifier));
        }
        same(&kept, &then);
        same(&now, &before);
    }

    #[test]
    fn they_are_saved_as_the_map_they_were_and_read_back_from_it() {
        let mut dice = Dice(7);
        let (mut now, mut before) = (Dormant::default(), Before::default());
        for step in 0..5_000u64 {
            let (nullifier, position, value) = (dice.nullifier(), if step % 50 == 0 { 3 } else { dice.roll() % 100_000 }, 1 + dice.roll() % 1_000);
            now.add(nullifier, position, value);
            before.add(nullifier, position, value);
        }
        let (saved, saved_before) = (bincode::serialize(&now).unwrap(), bincode::serialize(&before).unwrap());
        assert_eq!(saved.len(), saved_before.len());
        assert_eq!(saved.len(), 8 + now.len() * COIN_BYTES + 8);
        // A wallet of before reads what this one saves, and this one what that one saved
        assert_eq!(bincode::deserialize::<Before>(&saved).unwrap(), before);
        let read: Dormant = bincode::deserialize(&saved_before).unwrap();
        same(&read, &before);
        assert_eq!(read, now);
        let again: Dormant = bincode::deserialize(&saved).unwrap();
        assert_eq!(again, now);
        assert_eq!(bincode::deserialize::<Before>(&bincode::serialize(&again).unwrap()).unwrap(), before);
        // One coin a leaf, as the chain has them: saved again it is the same bytes, in the tree's order
        let mut plain = Dormant::default();
        for position in (0..3_000u64).rev() {
            plain.add(dice.nullifier(), position * 7, 1 + position);
        }
        let saved = bincode::serialize(&plain).unwrap();
        let again: Dormant = bincode::deserialize(&saved).unwrap();
        assert_eq!((again.spill.len(), &again), (0, &plain));
        assert_eq!(bincode::serialize(&again).unwrap(), saved);
        assert!(again.coins().map(|(_, position, _)| position).is_sorted());
        // Nothing saved is no coin
        assert_eq!(bincode::serialize(&Dormant::default()).unwrap(), vec![0; 16]);
        assert!(bincode::deserialize::<Dormant>(&[0; 16]).unwrap().is_empty());
    }

    #[test]
    fn a_copy_shares_what_is_the_same_and_keeps_what_changed() {
        let mut dice = Dice(11);
        let mut now = Dormant::default();
        let nullifiers: Vec<[u8; 32]> = (0..40_000).map(|_| dice.nullifier()).collect();
        for (position, nullifier) in nullifiers.iter().enumerate() {
            now.add(*nullifier, position as u64, 5);
        }
        let aside = now.aside();
        let shared = |a: &Dormant, b: &Dormant| a.groups.iter().filter(|(key, group)| b.groups.get(*key).is_some_and(|other| Arc::ptr_eq(group, other))).count();
        assert_eq!(shared(&now, &aside), now.groups.len());
        // Coins woken from one end, and new ones at the other: the groups between are one memory
        for nullifier in &nullifiers[..600] {
            assert_eq!(now.wake(nullifier), Some(5));
        }
        now.add(dice.nullifier(), 40_000, 5);
        assert!(shared(&now, &aside) >= now.groups.len() - 2);
        assert_eq!((aside.len(), aside.total(), now.len()), (40_000, 200_000, 39_401));
        assert_eq!(aside.value_of(&nullifiers[0]), Some(5));
        // Read back from what was saved, it is other memory until it is held beside the wallet's
        let mut read: Dormant = bincode::deserialize(&bincode::serialize(&aside).unwrap()).unwrap();
        assert_eq!(shared(&read, &now), 0);
        read.share_with(&now);
        assert!(shared(&read, &now) >= now.groups.len() - 2);
        assert_eq!(read, aside);
    }
}
