//! What the wallet knew a little while ago, to go back to.
//!
//! A wallet cannot take a block back out of what it read: the note commitment tree only grows.
//! So when a block it read leaves the chain, it has to start from something older. Starting from
//! the first block is always right, and it is minutes of work on every core, far longer in a
//! browser: a chain of half a million blocks takes a wallet that owns nothing on it some four
//! minutes.
//!
//! It is not rare either. The newest one to four blocks of that chain changed places all the
//! time. A wallet stays further behind than that while blocks arrive, and reads right up to the
//! newest block once none has come for a few seconds (see `Pace`), which is also what a node
//! does whose feed of blocks stalls for that long. The blocks then come all at once, the newest
//! ones change places, and the wallet has read one that left the chain.
//!
//! So the wallet puts what it knows aside now and then, and goes back to the newest of that. Two
//! are kept: the newest may itself be on blocks that leave the chain, the one before it is a
//! minute deeper. Only when neither is of use does the wallet read from the first block.
//!
//! They are kept as the bytes a wallet saves, but for the coins it only counts, which share the
//! memory of the wallet's own (`Kept`). Putting one aside costs a wallet with a long history a
//! moment, and it is done no more often than that cost allows.
//!
//! On a network whose miners hear of each other's blocks seconds late, far more than the newest
//! four blocks change places: the block a wallet has read to, thirty under the newest, left the
//! chain every few seconds, most often with twenty blocks, now and then with some hundreds. Going
//! back a minute each time is then all the wallet does. So a wallet whose state is small also
//! keeps a few states near where it reads (`near`), a hundred blocks apart: what it goes back to
//! first, and reads on from in a fraction of a second. The two above stay what they were, the
//! deeper ground under them and what a wallet leaves as its place.

use crate::state::{Kept, State};
use kaspa_hashes::Hash;
use std::{collections::VecDeque, sync::Arc, time::Duration};
use web_time::Instant;

/// How many states are kept
const KEPT: usize = 2;
/// The least time between two of them
const APART: Duration = Duration::from_secs(60);
/// The least number of blocks between two of them: more than a wallet stays behind the newest
/// block, so that the older one is out of reach of what made the newer one useless
const BLOCKS_APART: u64 = 100;
/// Putting a state aside takes at most this part of the wallet's time: one in fifty
const COST_SHARE: u32 = 50;
/// How many states are kept near where the wallet reads, beside the two (see the top of this file)
const NEAR_KEPT: usize = 6;
/// The least time between two of those
const NEAR_APART: Duration = Duration::from_secs(5);
/// A state of more bytes than this is not kept near: a wallet that mined holds megabytes, and
/// six more copies of that is more than a browser should be asked for
const NEAR_BYTES_AT_MOST: usize = 256 * 1024;

#[derive(Default)]
pub(crate) struct Earlier {
    /// Oldest first: the block each was read up to, that block's blue score, and the state as saved bytes
    states: VecDeque<(Hash, u64, Arc<Kept>)>,
    /// When the newest was put aside, and how long that took
    last: Option<(Instant, Duration)>,
    /// The blue score of a state the wallet was handed and did not read up to itself, and
    /// whether it is the wallet's own to leave as its place (see `keep_given`)
    given: Option<(u64, bool)>,
    /// The states kept near where the wallet reads, oldest first, as `states` holds them
    near: VecDeque<(Hash, u64, Arc<Kept>)>,
    /// When the newest of `near` was put aside
    near_last: Option<Instant>,
    /// The wallet's state is too large to keep near (`NEAR_BYTES_AT_MOST`)
    near_off: bool,
    /// When a state was last put aside for what the wallet had found (`keep_found`), and how
    /// long that took
    found_last: Option<(Instant, Duration)>,
}

impl Earlier {
    /// Puts the state aside if the last one is old enough by time and by blocks
    pub(crate) fn keep(&mut self, state: &State) {
        self.keep_at(state, Instant::now());
    }

    /// Puts the state aside however lately the last one was, where the wallet has just passed over
    /// most of the chain (`Wallet::pass_over`): that takes seconds, less than the time between two
    /// states, and without this one a wallet whose newest blocks change places went back to where
    /// its first answer had left it, near the first block. It stands well under the newest block
    /// there, on blocks that do not leave the chain.
    pub(crate) fn keep_now(&mut self, state: &State) {
        self.keep_if(state, Instant::now(), true);
    }

    /// Puts the state aside where the wallet has found more without reading on: the block rewards
    /// of a stretch it passed over (`Wallet::fill_apply`), the tree around coins it had counted
    /// (`Wallet::wake_apply`). That is a minute's work for a wallet that mined, and it stands on
    /// the block it stood on before, or close above it. So the state takes the stead of the one
    /// put aside at that block. Where none was, it is put aside as `keep_now` does, or else near
    /// where the wallet reads, however lately and however close the last one was.
    ///
    /// Without it nothing was put aside once the first find was: the wallet had not moved. One
    /// whose block then left the chain went back to where it had found a part, and what it left
    /// as its place was that part with every payment it had passed over beside it, which is more
    /// than a node keeps.
    ///
    /// `all`: the wallet has found all there was to find. What it finds on the way there is put
    /// aside no more often than the cost of that allows (`COST_SHARE`): a wallet that mined much
    /// finds coins many times in a row, and its state is megabytes.
    pub(crate) fn keep_found(&mut self, state: &State, all: bool) {
        let Some(cursor) = state.cursor else { return };
        let stands_at = |kept: &VecDeque<(Hash, u64, Arc<Kept>)>| kept.back().is_some_and(|(kept, _, _)| *kept == cursor);
        let now = Instant::now();
        let rested = self.found_last.is_none_or(|(at, cost)| now.saturating_duration_since(at) >= cost.saturating_mul(COST_SHARE));
        if !all && !rested {
            return;
        }
        if !stands_at(&self.states) && !stands_at(&self.near) {
            self.keep_if(state, now, true);
            if stands_at(&self.states) || stands_at(&self.near) {
                self.found_last = self.last.filter(|(at, _)| *at == now).or(Some((now, Duration::ZERO)));
                return;
            }
        }
        let Some(bytes) = Kept::of(state).map(Arc::new) else { return };
        self.found_last = Some((now, now.elapsed()));
        let fits_near = !self.near_off && bytes.len() <= NEAR_BYTES_AT_MOST;
        // The one kept near at this block holds less: it gives way
        if stands_at(&self.near) {
            match fits_near {
                true => {
                    self.near.back_mut().expect("one is kept there").2 = bytes.clone();
                    if !stands_at(&self.states) {
                        return;
                    }
                }
                false => drop(self.near.pop_back()),
            }
        }
        if stands_at(&self.states) {
            // More than the place a node handed out at this block holds: the wallet's own to leave
            if self.given == Some((state.blue_score, false)) {
                self.given = None;
            }
            self.states.back_mut().expect("one is kept there").2 = bytes;
            return;
        }
        // Close above the newest of the two. Near where the wallet reads, then: that one stays
        // what it is, out of reach of what makes this one useless.
        if fits_near {
            if self.near.len() == NEAR_KEPT {
                self.near.pop_front();
            }
            self.near.push_back((cursor, state.blue_score, bytes));
            self.near_last = Some(now);
            return;
        }
        // A wallet too large to keep any near (one that mined much): in the stead of the newest of
        // the two, but for one the wallet was handed, which is all it has of the chain below
        let handed = self.given.is_some_and(|(given, _)| self.states.back().is_some_and(|(_, score, _)| *score == given));
        if self.states.len() == KEPT {
            drop(if handed { self.states.pop_front() } else { self.states.pop_back() });
        }
        self.states.push_back((cursor, state.blue_score, bytes));
    }

    /// Puts aside a state the wallet was handed, a place, in the stead of all it had: what to go
    /// back to when a block read from there on leaves the chain, which would be the first block
    /// without it. The next state the wallet reads up to is put aside as the first one always is.
    ///
    /// `own`: whether the wallet leaves it as its own place (`settled`). A place of its phrase
    /// that a node handed out is not left again, the node has it. The chain's place a wallet
    /// made new began at is: it is all this wallet knows of the chain of before it was made, it
    /// stands on a block deep in the chain, and until the wallet has read on for a while it is
    /// the only state it has that does.
    pub(crate) fn keep_given(&mut self, state: &State, own: bool) {
        self.clear();
        let Some(cursor) = state.cursor else { return };
        let Some(bytes) = Kept::of(state).map(Arc::new) else { return };
        self.states.push_back((cursor, state.blue_score, bytes));
        self.given = Some((state.blue_score, own));
    }

    fn keep_at(&mut self, state: &State, now: Instant) {
        self.keep_if(state, now, false);
    }

    fn keep_if(&mut self, state: &State, now: Instant, at_once: bool) {
        let Some(cursor) = state.cursor else { return };
        // One kept near that stands above the wallet is of blocks the wallet went back under
        while self.near.back().is_some_and(|(_, score, _)| *score > state.blue_score) {
            self.near.pop_back();
        }
        let rested = at_once
            || self.last.is_none_or(|(at, cost)| now.saturating_duration_since(at) >= APART.max(cost.saturating_mul(COST_SHARE)));
        let moved = self.states.back().is_none_or(|(_, score, _)| state.blue_score >= score.saturating_add(BLOCKS_APART));
        if !rested || !moved {
            // Not one of the two: one of those near where the wallet reads, if it is due
            self.keep_near(state, cursor, now);
            return;
        }
        let started = Instant::now();
        let Some(bytes) = Kept::of(state).map(Arc::new) else { return };
        if self.states.len() == KEPT {
            self.states.pop_front();
        }
        self.states.push_back((cursor, state.blue_score, bytes));
        self.last = Some((now, started.elapsed()));
    }

    /// Puts the state aside near where the wallet reads, when the last such one is a hundred
    /// blocks under it and some seconds old. Not for a wallet whose state is large.
    fn keep_near(&mut self, state: &State, cursor: Hash, now: Instant) {
        if self.near_off {
            return;
        }
        // What was last put aside of this wallet tells its size without making the bytes again
        if self.states.back().is_some_and(|(_, _, bytes)| bytes.len() > NEAR_BYTES_AT_MOST) {
            self.near_off = true;
            self.near.clear();
            return;
        }
        let rested = self.near_last.is_none_or(|at| now.saturating_duration_since(at) >= NEAR_APART);
        let newest = self.near.back().map(|(_, score, _)| *score).max(self.states.back().map(|(_, score, _)| *score));
        let moved = newest.is_none_or(|score| state.blue_score >= score.saturating_add(BLOCKS_APART));
        if !rested || !moved {
            return;
        }
        let Some(bytes) = Kept::of(state).map(Arc::new) else { return };
        if bytes.len() > NEAR_BYTES_AT_MOST {
            self.near_off = true;
            self.near.clear();
            return;
        }
        if self.near.len() == NEAR_KEPT {
            self.near.pop_front();
        }
        self.near.push_back((cursor, state.blue_score, bytes));
        self.near_last = Some(now);
    }

    /// The newest state that was put aside, for a wallet that has read up to `cursor` and cannot
    /// go on from there. It stays put aside: the next blocks to leave the chain are as likely
    /// above it as these were. Only one that was read up to `cursor` itself is dropped first, since
    /// that is the block the wallet cannot go on from.
    pub(crate) fn back_from(&mut self, cursor: Option<Hash>) -> Option<State> {
        for kept in [&mut self.states, &mut self.near] {
            while kept.back().is_some_and(|(kept, _, _)| Some(*kept) == cursor) {
                kept.pop_back();
            }
        }
        loop {
            // The newest of the two kinds
            let near = self.near.back().map(|(_, score, _)| *score);
            let deep = self.states.back().map(|(_, score, _)| *score);
            let from = if near.is_some() && near >= deep { &mut self.near } else { &mut self.states };
            match from.back()?.2.state() {
                Some(state) => return Some(state),
                None => from.pop_back(),
            };
        }
    }

    /// The newest state that was put aside at or under a blue score, as the bytes a wallet
    /// saves, and the blue score it was read up to: what a wallet leaves with a node as its
    /// place (see `crate::place`), from far enough under the newest block to stay in the chain.
    pub(crate) fn settled(&self, at_most: u64) -> Option<(u64, &Arc<Kept>)> {
        let fits = |score: &u64| match self.given {
            // Handed out by a node as deep in its chain: settled as it is, where it is the wallet's to leave
            Some((given, own)) if given == *score => own,
            _ => *score <= at_most,
        };
        self.states.iter().rev().find(|(_, score, _)| fits(score)).map(|(_, score, bytes)| (*score, bytes))
    }

    pub(crate) fn clear(&mut self) {
        self.states.clear();
        self.last = None;
        self.given = None;
        self.near.clear();
        self.near_last = None;
        self.near_off = false;
        self.found_last = None;
    }

    #[cfg(test)]
    pub(crate) fn kept_near(&self) -> Vec<u64> {
        self.near.iter().map(|(_, score, _)| *score).collect()
    }

    #[cfg(test)]
    pub(crate) fn kept(&self) -> Vec<u64> {
        self.states.iter().map(|(_, score, _)| *score).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_that_was_handed_is_gone_back_to_and_not_left_as_a_place() {
        let mut earlier = Earlier::default();
        earlier.keep_now(&read_to(100));
        earlier.keep_given(&read_to(5_000), false);
        assert_eq!(earlier.kept(), vec![5_000]);
        assert!(earlier.settled(9_000).is_none());
        assert_eq!(earlier.back_from(Some(kaspa_hashes::Hash::from_u64_word(5_010))).map(|state| state.blue_score), Some(5_000));
        // The first state read after it is put aside at once, and is what a place is made of
        earlier.keep(&read_to(5_200));
        assert_eq!(earlier.kept(), vec![5_000, 5_200]);
        assert_eq!(earlier.settled(9_000).map(|(score, _)| score), Some(5_200));
        assert!(earlier.settled(5_100).is_none());

        // One that is the wallet's own to leave is settled as it is, however near the wallet stands
        earlier.keep_given(&read_to(7_000), true);
        assert_eq!(earlier.settled(7_010).map(|(score, _)| score), Some(7_000));
        assert_eq!(earlier.settled(6_000).map(|(score, _)| score), Some(7_000));
        // And gives way to a newer one once that is deep enough
        earlier.keep(&read_to(7_300));
        assert_eq!(earlier.settled(7_250).map(|(score, _)| score), Some(7_000));
        assert_eq!(earlier.settled(7_300).map(|(score, _)| score), Some(7_300));
    }

    /// What a wallet finds while it stands still (its mined coins in a node's book, the tree
    /// around them) is what it goes back to and what it leaves as its place
    #[test]
    fn what_a_wallet_finds_standing_still_takes_the_stead_of_what_it_put_aside_there() {
        // `daa_score` stands in for what the wallet has found
        let at = |blue_score: u64, found: u64| State { daa_score: found, ..read_to(blue_score) };
        let back = |earlier: &mut Earlier, from: u64| earlier.back_from(read_to(from).cursor).map(|state| (state.blue_score, state.daa_score));
        let settled =
            |earlier: &Earlier, at_most: u64| earlier.settled(at_most).map(|(score, saved)| (score, bincode::deserialize::<State>(&saved.bytes()).unwrap().daa_score));
        let mut earlier = Earlier::default();
        earlier.keep_now(&at(1_000, 0));
        // The first find where the wallet stands now is put aside, and every later one in its stead
        earlier.keep_found(&at(1_500, 1), true);
        earlier.keep_found(&at(1_500, 2), true);
        earlier.keep_found(&at(1_500, 3), true);
        assert_eq!((earlier.kept(), earlier.kept_near()), (vec![1_000, 1_500], vec![]));
        assert_eq!(back(&mut earlier, 1_530), Some((1_500, 3)));
        assert_eq!(settled(&earlier, 1_499), Some((1_000, 0)));
        assert_eq!(settled(&earlier, 1_500), Some((1_500, 3)));
        // Close above what was put aside last, a moment after it: near where the wallet reads,
        // and in its stead there as well
        earlier.keep_found(&at(1_540, 4), true);
        earlier.keep_found(&at(1_540, 5), true);
        assert_eq!((earlier.kept(), earlier.kept_near()), (vec![1_000, 1_500], vec![1_540]));
        assert_eq!(back(&mut earlier, 1_560), Some((1_540, 5)));
        // What it leaves as its place is still one of the two
        assert_eq!(settled(&earlier, u64::MAX), Some((1_500, 3)));
        // The block the wallet stood on left the chain: what was found under it stays
        assert_eq!(back(&mut earlier, 1_540), Some((1_500, 3)));
        assert_eq!((earlier.kept(), earlier.kept_near()), (vec![1_000, 1_500], vec![]));

        // On the way to all of it, no more often than the cost allows: one that took a tenth of a
        // second is followed by the next five seconds later, and by the one that holds it all at once
        earlier.found_last = Some((Instant::now(), Duration::from_millis(100)));
        earlier.keep_found(&at(1_500, 7), false);
        assert_eq!(back(&mut earlier, 1_530), Some((1_500, 3)));
        earlier.keep_found(&at(1_500, 8), true);
        assert_eq!(back(&mut earlier, 1_530), Some((1_500, 8)));

        // A wallet too large to keep any near puts it in the stead of the newest of the two
        earlier.near_off = true;
        earlier.keep_found(&at(1_560, 6), true);
        assert_eq!((earlier.kept(), earlier.kept_near()), (vec![1_000, 1_560], vec![]));
        assert_eq!(back(&mut earlier, 1_570), Some((1_560, 6)));

        // More than a place a node handed out holds, at the block of that place: the wallet's own to leave
        let mut earlier = Earlier::default();
        earlier.keep_given(&at(5_000, 0), false);
        assert_eq!(settled(&earlier, 9_000), None);
        earlier.keep_found(&at(5_000, 1), true);
        assert_eq!(earlier.kept(), vec![5_000]);
        assert_eq!(settled(&earlier, 9_000), Some((5_000, 1)));
    }

    fn read_to(blue_score: u64) -> State {
        State { cursor: Some(kaspa_hashes::Hash::from_u64_word(blue_score)), blue_score, ..Default::default() }
    }

    #[test]
    fn two_states_are_kept_a_minute_and_a_hundred_blocks_apart() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut earlier = Earlier::default();
        // A wallet that has read nothing has nothing to go back to
        earlier.keep_at(&State::default(), after(0));
        assert!(earlier.kept().is_empty());
        earlier.keep_at(&read_to(1_000), after(0));
        // Too soon, however far the wallet read meanwhile
        earlier.keep_at(&read_to(50_000), after(59));
        // Late enough, and too few blocks on
        earlier.keep_at(&read_to(1_099), after(600));
        assert_eq!(earlier.kept(), [1_000]);
        earlier.keep_at(&read_to(1_100), after(600));
        earlier.keep_at(&read_to(1_300), after(660));
        assert_eq!(earlier.kept(), [1_100, 1_300]);
        // A wallet that has read further goes back to the newest, as often as it has to
        for _ in 0..3 {
            let state = earlier.back_from(read_to(1_450).cursor).unwrap();
            assert_eq!((state.blue_score, state.cursor), (1_300, read_to(1_300).cursor));
        }
        assert_eq!(earlier.kept(), [1_100, 1_300]);
        // One that is on the very block of the newest cannot go on from that either
        assert_eq!(earlier.back_from(read_to(1_300).cursor).unwrap().blue_score, 1_100);
        assert_eq!(earlier.kept(), [1_100]);
        assert!(earlier.back_from(read_to(1_100).cursor).is_none());
        assert!(earlier.kept().is_empty());
        assert!(earlier.back_from(None).is_none());
    }

    #[test]
    fn a_small_wallet_goes_back_to_a_state_near_where_it_reads() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut earlier = Earlier::default();
        // A wallet that follows the chain, ten blocks a second, asked to put its state aside at every answer
        for second in 0..=70u64 {
            earlier.keep_at(&read_to(10_000 + second * 10), after(second));
        }
        // The two of before, a minute apart...
        assert_eq!(earlier.kept(), [10_000, 10_600]);
        // ...and six near where it reads, a hundred blocks apart and no nearer than the newest of the two
        assert_eq!(earlier.kept_near(), [10_100, 10_200, 10_300, 10_400, 10_500, 10_700]);
        // The block it had read to left the chain: back a few blocks, not a minute
        assert_eq!(earlier.back_from(read_to(10_705).cursor).unwrap().blue_score, 10_700);
        // That one left the chain too: the next under it, whichever kind it is
        assert_eq!(earlier.back_from(read_to(10_700).cursor).unwrap().blue_score, 10_600);
        assert_eq!(earlier.back_from(read_to(10_600).cursor).unwrap().blue_score, 10_500);
        assert_eq!(earlier.kept(), [10_000]);
        assert_eq!(earlier.kept_near(), [10_100, 10_200, 10_300, 10_400, 10_500]);
        // What a wallet leaves as its place is still one of the two
        assert_eq!(earlier.settled(u64::MAX).map(|(score, _)| score), Some(10_000));
        // A state it is handed takes the stead of all of them
        earlier.keep_given(&read_to(50_000), true);
        assert!(earlier.kept_near().is_empty());
    }

    #[test]
    fn a_state_put_aside_keeps_its_counted_coins_as_they_were() {
        let coin = |number: u64| Hash::from_u64_word(number).as_bytes();
        let mut earlier = Earlier::default();
        let mut state = read_to(1_000);
        for number in 0..6_000 {
            state.dormant.add(coin(number), number, 10);
        }
        earlier.keep_now(&state);
        // Coins woken and spent, and new ones found, a few hundred blocks on
        (state.cursor, state.blue_score) = (read_to(1_400).cursor, 1_400);
        for number in 0..500 {
            assert_eq!(state.dormant.spend(&coin(number)), Some(10));
        }
        state.dormant.add(coin(7_000), 7_000, 99);
        earlier.keep_now(&state);
        (state.cursor, state.blue_score) = (read_to(1_450).cursor, 1_450);
        assert_eq!(state.dormant.spend(&coin(5_999)), Some(10));
        // Back to the newest of the two, then to the one before: each with the coins it had
        let back = earlier.back_from(state.cursor).unwrap();
        assert_eq!((back.blue_score, back.dormant.len(), back.dormant.total()), (1_400, 5_501, 55_099));
        assert_eq!((back.dormant.value_of(&coin(5_999)), back.dormant.value_of(&coin(7_000)), back.dormant.value_of(&coin(3))), (Some(10), Some(99), None));
        let back = earlier.back_from(back.cursor).unwrap();
        assert_eq!((back.blue_score, back.dormant.len(), back.dormant.total()), (1_000, 6_000, 60_000));
        assert_eq!((back.dormant.value_of(&coin(3)), back.dormant.value_of(&coin(7_000))), (Some(10), None));
        // Written out, the one that is left is the state a wallet saves
        let (_, settled) = earlier.settled(u64::MAX).unwrap();
        assert_eq!(bincode::deserialize::<State>(&settled.bytes()).unwrap().dormant.len(), 6_000);
        // Six thousand coins are too many bytes to keep near where the wallet reads
        assert!(settled.len() > NEAR_BYTES_AT_MOST && earlier.kept_near().is_empty());
    }

    #[test]
    fn a_large_wallet_keeps_no_states_near() {
        let start = Instant::now();
        let mut earlier = Earlier::default();
        let mut large = read_to(1_000);
        large.hash_based_keys = (0..10_000).map(|index| (crate::keys::KeyPath { change: false, index }, [7; 32])).collect();
        assert!(bincode::serialize(&large).unwrap().len() > NEAR_BYTES_AT_MOST);
        earlier.keep_at(&large, start);
        large.blue_score = 2_000;
        earlier.keep_at(&large, start + Duration::from_secs(60));
        assert_eq!(earlier.kept(), [1_000, 2_000]);
        assert!(earlier.kept_near().is_empty());
    }

    #[test]
    fn the_newest_state_that_deep_is_the_settled_one() {
        let start = Instant::now();
        let mut earlier = Earlier::default();
        assert!(earlier.settled(u64::MAX).is_none());
        earlier.keep_at(&read_to(1_000), start);
        earlier.keep_at(&read_to(2_000), start + Duration::from_secs(60));
        assert_eq!(earlier.kept(), [1_000, 2_000]);
        assert_eq!(earlier.settled(5_000).map(|(score, _)| score), Some(2_000));
        assert_eq!(earlier.settled(2_000).map(|(score, _)| score), Some(2_000));
        assert_eq!(earlier.settled(1_999).map(|(score, _)| score), Some(1_000));
        assert!(earlier.settled(999).is_none());
        // What it hands out is the state as a wallet saves it
        let (_, saved) = earlier.settled(1_500).unwrap();
        assert_eq!(bincode::deserialize::<State>(&saved.bytes()).unwrap().blue_score, 1_000);
    }

    #[test]
    fn a_wallet_that_passed_over_the_chain_goes_back_to_where_that_left_it() {
        let start = Instant::now();
        let mut earlier = Earlier::default();
        // The first answer of a wallet that passes over, a moment after it was opened
        earlier.keep_at(&read_to(5_000), start);
        // Seconds later it is at the end: too soon for the clock, and put aside all the same
        earlier.keep_at(&read_to(400_000), start + Duration::from_secs(5));
        assert_eq!(earlier.kept(), [5_000]);
        earlier.keep_now(&read_to(784_000));
        assert_eq!(earlier.kept(), [5_000, 784_000]);
        assert_eq!(earlier.back_from(read_to(784_230).cursor).unwrap().blue_score, 784_000);
        // Not twice for the same place
        earlier.keep_now(&read_to(784_050));
        assert_eq!(earlier.kept(), [5_000, 784_000]);
    }

    #[test]
    fn a_state_that_is_slow_to_put_aside_is_put_aside_less_often() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut earlier = Earlier::default();
        earlier.keep_at(&read_to(1_000), after(0));
        // As if that had taken three seconds: the next is due after fifty times as long
        earlier.last = Some((after(0), Duration::from_secs(3)));
        earlier.keep_at(&read_to(2_000), after(149));
        assert_eq!(earlier.kept(), [1_000]);
        earlier.keep_at(&read_to(2_000), after(150));
        assert_eq!(earlier.kept(), [1_000, 2_000]);
    }
}
