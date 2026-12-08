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
//! They are kept as the bytes a wallet saves. Putting one aside costs a wallet with a long
//! history a moment, and it is done no more often than that cost allows.

use crate::state::State;
use kaspa_hashes::Hash;
use std::{collections::VecDeque, time::Duration};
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

#[derive(Default)]
pub(crate) struct Earlier {
    /// Oldest first: the block each was read up to, that block's blue score, and the state as saved bytes
    states: VecDeque<(Hash, u64, Vec<u8>)>,
    /// When the newest was put aside, and how long that took
    last: Option<(Instant, Duration)>,
    /// The blue score of a state the wallet was handed and did not read up to itself, and
    /// whether it is the wallet's own to leave as its place (see `keep_given`)
    given: Option<(u64, bool)>,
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
        let Ok(bytes) = bincode::serialize(state) else { return };
        self.states.push_back((cursor, state.blue_score, bytes));
        self.given = Some((state.blue_score, own));
    }

    fn keep_at(&mut self, state: &State, now: Instant) {
        self.keep_if(state, now, false);
    }

    fn keep_if(&mut self, state: &State, now: Instant, at_once: bool) {
        let Some(cursor) = state.cursor else { return };
        let rested = at_once
            || self.last.is_none_or(|(at, cost)| now.saturating_duration_since(at) >= APART.max(cost.saturating_mul(COST_SHARE)));
        let moved = self.states.back().is_none_or(|(_, score, _)| state.blue_score >= score.saturating_add(BLOCKS_APART));
        if !rested || !moved {
            return;
        }
        let started = Instant::now();
        let Ok(bytes) = bincode::serialize(state) else { return };
        if self.states.len() == KEPT {
            self.states.pop_front();
        }
        self.states.push_back((cursor, state.blue_score, bytes));
        self.last = Some((now, started.elapsed()));
    }

    /// The newest state that was put aside, for a wallet that has read up to `cursor` and cannot
    /// go on from there. It stays put aside: the next blocks to leave the chain are as likely
    /// above it as these were. Only one that was read up to `cursor` itself is dropped first, since
    /// that is the block the wallet cannot go on from.
    pub(crate) fn back_from(&mut self, cursor: Option<Hash>) -> Option<State> {
        while self.states.back().is_some_and(|(kept, _, _)| Some(*kept) == cursor) {
            self.states.pop_back();
        }
        loop {
            match bincode::deserialize(&self.states.back()?.2) {
                Ok(state) => return Some(state),
                Err(_) => self.states.pop_back(),
            };
        }
    }

    /// The newest state that was put aside at or under a blue score, as the bytes a wallet
    /// saves, and the blue score it was read up to: what a wallet leaves with a node as its
    /// place (see `crate::place`), from far enough under the newest block to stay in the chain.
    pub(crate) fn settled(&self, at_most: u64) -> Option<(u64, &[u8])> {
        let fits = |score: &u64| match self.given {
            // Handed out by a node as deep in its chain: settled as it is, where it is the wallet's to leave
            Some((given, own)) if given == *score => own,
            _ => *score <= at_most,
        };
        self.states.iter().rev().find(|(_, score, _)| fits(score)).map(|(_, score, bytes)| (*score, bytes.as_slice()))
    }

    pub(crate) fn clear(&mut self) {
        self.states.clear();
        self.last = None;
        self.given = None;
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
        assert_eq!(bincode::deserialize::<State>(saved).unwrap().blue_score, 1_000);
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
