//! What a mining earns, taken from the chain itself.
//!
//! The Mining page says what a mining can expect, in coins and in dollars. Three times that
//! figure was wrong by a wide margin, and each time it had been worked out from something beside
//! the chain:
//! - from hashes a second: where a block takes a moment to find, every miner's hashes come to
//!   about the network's, and each app showed the whole network's pay;
//! - from the wallet's newest reward as "what a block pays": once rewards were added up on the
//!   chain and paid out every 6,000 blocks, that was a payout of thousands of blocks, and the page
//!   said a thousand times too much, another figure after every payout;
//! - from blocks the app found and the chain then left aside.
//!
//! So the two figures an estimate stands on are read off the chain, and nothing else is:
//! - what a block pays: the node writes it into every block it gives a miner to work on, by the
//!   rules in force for that very block (`block_pays`). No table of rewards, no wallet row and no
//!   figure kept in the app can go out of date under it.
//! - which of this app's blocks are paid: asked of the chain some seconds after each (`Blocks`).
//!   A block that stood too far aside from the others is not paid, whoever found it.
//!
//! What a mining can expect is its paid blocks a second times what a block pays (`finds`,
//! `expects`): worked out here, once, for every screen, and never more than the whole network is
//! paid. A test on a real node holds the figures against what a wallet is paid in the end
//! (`what_the_page_is_told_a_mining_earns_is_what_the_wallet_is_paid`).

use kaspa_hashes::Hash;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The smallest units in one coin
const UNITS_IN_A_COIN: f64 = 100_000_000.0;

/// How long after a block was found the chain is asked what it made of it. By then some hundred
/// blocks stand on it, and which blocks count no longer changes.
pub const ASKED_AFTER: Duration = Duration::from_secs(10);
/// How many blocks are asked about in one go, so that asking never holds the mining's figures up
pub const ASKED_AT_ONCE: usize = 40;
/// A block that no block of the chain has taken in after this long will not be: it is not paid
pub const GIVEN_UP_AFTER: Duration = Duration::from_secs(90);
/// The part of this app's blocks that is paid is taken over the blocks found in this long
pub const KEPT_OVER: Duration = Duration::from_secs(300);
/// ...and told once this many of them have been asked about: fewer say too little
pub const KEPT_FROM: usize = 20;
/// No more blocks than this wait to be asked about: a mining finds twenty a second at the most
const WAITING_AT_MOST: usize = 8192;
/// How many blocks a second a mining finds is taken over this long, so that the figures stand still
pub const PACE_OVER: Duration = Duration::from_secs(60);
/// ...and goes by the blocks found once the mining has run this long and found this many. Before
/// that, and for a mining that finds a block now and then, there are too few to go by.
pub const PACE_AFTER: Duration = Duration::from_secs(20);
pub const PACE_FROM: usize = 20;

/// What a block pays its miner, in the smallest units, as the node wrote it into the block's first
/// transaction: eight bytes of the block's height in blue blocks, then eight bytes of the reward
/// (`CoinbaseManager::serialize_coinbase_payload`). The node works it out by the rules in force
/// for that block, and every node checks it, so it is the chain's own word.
pub fn block_pays(coinbase_payload: &[u8]) -> Option<u64> {
    let reward: [u8; 8] = coinbase_payload.get(8..16)?.try_into().ok()?;
    Some(u64::from_le_bytes(reward))
}

/// The smallest units as coins, for the screens
pub fn coins(units: u64) -> f64 {
    units as f64 / UNITS_IN_A_COIN
}

/// What the chain made of a block
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// It counts: its miner is paid for it
    Paid,
    /// It stood too far aside from the others: it is in the chain and pays its miner nothing
    Aside,
    /// The node has it and no block of the chain has taken it in yet
    NotYet,
    /// The node does not have it: it went out through the network's node while this one fetches the chain
    Unknown,
}

/// This mining's blocks, and what the chain made of them
#[derive(Default)]
pub struct Blocks {
    /// Found and not asked about yet, oldest first
    waiting: VecDeque<(Instant, Hash)>,
    /// Asked about: when each was found, and whether it is paid. Oldest first.
    told: VecDeque<(Instant, bool)>,
    /// Since the mining began
    paid: u64,
    aside: u64,
    /// When the mining began, and when it found each of its newest blocks
    began: Option<Instant>,
    finds: VecDeque<Instant>,
}

impl Blocks {
    /// A mining that begins now
    pub fn beginning(now: Instant) -> Self {
        Self { began: Some(now), ..Self::default() }
    }

    /// A block of this mining was handed in and taken
    pub fn found(&mut self, at: Instant, hash: Hash) {
        if self.waiting.len() == WAITING_AT_MOST {
            self.waiting.pop_front();
        }
        self.waiting.push_back((at, hash));
        self.finds.push_back(at);
    }

    /// How many blocks a second this mining finds, over the last minute. Not known for a mining
    /// that has only just begun or finds too few to go by.
    pub fn pace(&mut self, now: Instant) -> Option<f64> {
        while self.finds.front().is_some_and(|at| now.saturating_duration_since(*at) > PACE_OVER) {
            self.finds.pop_front();
        }
        let over = now.saturating_duration_since(self.began?).min(PACE_OVER);
        (over >= PACE_AFTER && self.finds.len() >= PACE_FROM).then(|| self.finds.len() as f64 / over.as_secs_f64())
    }

    /// The blocks that are old enough to be asked about, oldest first, a handful at a time
    pub fn due(&self, now: Instant) -> Vec<Hash> {
        self.waiting
            .iter()
            .take_while(|(at, _)| now.saturating_duration_since(*at) >= ASKED_AFTER)
            .take(ASKED_AT_ONCE)
            .map(|(_, hash)| *hash)
            .collect()
    }

    /// What the chain said of one of them
    pub fn tell(&mut self, now: Instant, hash: Hash, held: Held) {
        let Some(place) = self.waiting.iter().position(|(_, waiting)| *waiting == hash) else { return };
        let at = self.waiting[place].0;
        let late = now.saturating_duration_since(at) >= GIVEN_UP_AFTER;
        let paid = match held {
            Held::Paid => true,
            Held::Aside => false,
            // Not taken in after all this time: nothing will take it in any more
            Held::NotYet if late => false,
            Held::NotYet => return,
            // A block this node never saw says nothing either way
            Held::Unknown if late => {
                self.waiting.remove(place);
                return;
            }
            Held::Unknown => return,
        };
        self.waiting.remove(place);
        self.told.push_back((at, paid));
        match paid {
            true => self.paid += 1,
            false => self.aside += 1,
        }
    }

    /// The part of this mining's blocks that is paid, from 0 to 1, over the blocks found lately.
    /// Not known until enough of them have been asked about.
    pub fn kept(&mut self, now: Instant) -> Option<f64> {
        while self.told.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > KEPT_OVER) {
            self.told.pop_front();
        }
        if self.told.len() < KEPT_FROM {
            return None;
        }
        Some(self.told.iter().filter(|(_, paid)| *paid).count() as f64 / self.told.len() as f64)
    }

    /// How many were paid and how many were left aside since the mining began
    pub fn so_far(&self) -> (u64, u64) {
        (self.paid, self.aside)
    }
}

/// A figure that is no number counts as nothing
fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

/// Blocks a second a mining can expect to find. One that finds blocks all the time is measured by
/// them (`pace`): while a block takes a moment to find, most of the time goes to
/// handing it in and waiting for the next, and every miner's hashes come to about the network's,
/// so its part of the hashes says nothing. One that finds a block now and then has too few to go
/// by, and its part of the network's hashes (its own over the last minute) is the better guess.
/// Never more than the chain has room for (`network`, blocks a second).
pub fn finds(pace: Option<f64>, hashes_a_second: f64, network_hashes_a_second: Option<u64>, network: f64) -> f64 {
    let network = finite(network).max(0.0);
    let found = match (pace, network_hashes_a_second) {
        (Some(pace), _) => finite(pace),
        (None, Some(all)) if all > 0 => (finite(hashes_a_second) / all as f64).clamp(0.0, 1.0) * network,
        (None, _) => 0.0,
    };
    found.clamp(0.0, network)
}

/// Coins a second a mining can expect: the blocks a second it finds, the part of them the chain
/// pays (all of them until that is known), and what a block pays. Never more than the whole
/// network is paid: `network` is how many blocks a second the chain has room for.
pub fn expects(found_a_second: f64, kept: Option<f64>, pays: u64, network: f64) -> f64 {
    let found = finite(found_a_second).clamp(0.0, finite(network).max(0.0));
    found * finite(kept.unwrap_or(1.0)).clamp(0.0, 1.0) * coins(pays)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(of: u64) -> Hash {
        Hash::from_u64_word(of)
    }

    #[test]
    fn what_a_block_pays_is_read_from_the_block() {
        // Height 5,885,255, 1.79487291 coins, then the miner's script and whatever it added
        let mut payload = 5_885_255u64.to_le_bytes().to_vec();
        payload.extend(179_487_291u64.to_le_bytes());
        payload.extend([0, 0, 2, 0xaa, 0xbb, b'x']);
        assert_eq!(block_pays(&payload), Some(179_487_291));
        assert_eq!(coins(179_487_291), 1.79487291);
        // Too short to hold a reward: nothing is said, and nothing is made up
        assert_eq!(block_pays(&payload[..15]), None);
        assert_eq!(block_pays(&[]), None);
    }

    #[test]
    fn a_block_is_asked_about_once_it_is_old_enough() {
        let start = Instant::now();
        let mut blocks = Blocks::default();
        blocks.found(start, hash(1));
        blocks.found(start + Duration::from_secs(5), hash(2));
        assert!(blocks.due(start + Duration::from_secs(9)).is_empty());
        assert_eq!(blocks.due(start + ASKED_AFTER), vec![hash(1)]);
        assert_eq!(blocks.due(start + Duration::from_secs(15)), vec![hash(1), hash(2)]);
        blocks.tell(start + Duration::from_secs(15), hash(1), Held::Paid);
        assert_eq!(blocks.due(start + Duration::from_secs(15)), vec![hash(2)]);
        // Many at once are asked about a handful at a time
        for more in 0..100 {
            blocks.found(start, hash(100 + more));
        }
        assert_eq!(blocks.due(start + Duration::from_secs(60)).len(), ASKED_AT_ONCE);
    }

    #[test]
    fn the_part_that_is_paid_goes_by_what_the_chain_said() {
        let start = Instant::now();
        let mut blocks = Blocks::default();
        let asked = start + ASKED_AFTER;
        for each in 0..19 {
            blocks.found(start, hash(each));
            blocks.tell(asked, hash(each), Held::Paid);
        }
        assert_eq!(blocks.kept(asked), None, "nineteen blocks say too little");
        blocks.found(start, hash(19));
        blocks.tell(asked, hash(19), Held::Aside);
        assert_eq!(blocks.kept(asked), Some(0.95));
        assert_eq!(blocks.so_far(), (19, 1));
        // A block nothing has taken in yet is asked about again, and after long enough it is not paid
        blocks.found(start, hash(20));
        blocks.tell(asked, hash(20), Held::NotYet);
        assert_eq!(blocks.due(asked), vec![hash(20)]);
        assert_eq!(blocks.kept(asked), Some(0.95));
        blocks.tell(start + GIVEN_UP_AFTER, hash(20), Held::NotYet);
        assert!(blocks.due(start + GIVEN_UP_AFTER).is_empty());
        assert_eq!(blocks.so_far(), (19, 2));
        // A block this node never saw counts neither way
        blocks.found(start, hash(21));
        blocks.tell(asked, hash(21), Held::Unknown);
        assert_eq!(blocks.due(asked), vec![hash(21)]);
        blocks.tell(start + GIVEN_UP_AFTER, hash(21), Held::Unknown);
        assert!(blocks.due(start + GIVEN_UP_AFTER).is_empty());
        assert_eq!(blocks.so_far(), (19, 2));
        // What was found long ago no longer says how the mining does now
        assert_eq!(blocks.kept(start + KEPT_OVER + Duration::from_secs(1)), None);
        // An answer about a block that is not waiting changes nothing
        blocks.tell(asked, hash(999), Held::Paid);
        assert_eq!(blocks.so_far(), (19, 2));
    }

    #[test]
    fn a_mining_on_a_line_of_its_own_expects_nothing() {
        let start = Instant::now();
        let mut blocks = Blocks::default();
        for each in 0..50 {
            blocks.found(start, hash(each));
            blocks.tell(start + ASKED_AFTER, hash(each), Held::Aside);
        }
        let kept = blocks.kept(start + ASKED_AFTER);
        assert_eq!(kept, Some(0.0));
        assert_eq!(expects(6.3, kept, 179_487_291, 10.0), 0.0);
    }

    #[test]
    fn a_mining_is_measured_by_the_blocks_it_finds() {
        let start = Instant::now();
        let mut blocks = Blocks::beginning(start);
        // 3.5 blocks a second for two minutes
        for each in 0..420u64 {
            blocks.found(start + Duration::from_millis(each * 2000 / 7), hash(each));
        }
        // Too early to go by them
        assert_eq!(Blocks::beginning(start).pace(start + Duration::from_secs(19)), None);
        let pace = blocks.pace(start + Duration::from_secs(120)).unwrap();
        assert!((pace - 3.5).abs() < 0.05, "{pace}");
        // A minute after its last block it finds none
        assert_eq!(blocks.pace(start + Duration::from_secs(181)), None);
        // A mining that finds a block now and then is not measured by them
        let mut seldom = Blocks::beginning(start);
        for each in 0..5u64 {
            seldom.found(start + Duration::from_secs(each * 10), hash(each));
        }
        assert_eq!(seldom.pace(start + Duration::from_secs(60)), None);
        // A mining never said to have begun has no pace
        assert_eq!(Blocks::default().pace(start), None);

        // Measured, the hashes say nothing: an app can hash about what the network is said to, or
        // several times that, and still find only its own part of the blocks
        assert_eq!(finds(Some(2.5), 139e6, Some(120_000_000), 10.0), 2.5);
        assert_eq!(finds(Some(1.5), 553e6, Some(120_000_000), 10.0), 1.5);
        // Not measured: its part of the network's hashes, and never more than all of the blocks
        assert_eq!(finds(None, 1e6, Some(100_000_000), 10.0), 0.1);
        assert_eq!(finds(None, 553e6, Some(120_000_000), 10.0), 10.0);
        assert_eq!(finds(None, 1e6, None, 10.0), 0.0);
        assert_eq!(finds(None, 1e6, Some(0), 10.0), 0.0);
        assert_eq!(finds(Some(25.0), 0.0, None, 10.0), 10.0);
        assert_eq!(finds(Some(f64::NAN), f64::NAN, Some(5), 10.0), 0.0);
    }

    /// Whatever goes in, no mining is said to earn more than all miners together are paid
    #[test]
    fn no_mining_expects_more_than_the_whole_network_is_paid() {
        const PAYS: u64 = 179_487_291;
        let whole = 10.0 * coins(PAYS);
        // The whole network a day: about 1.55 million coins
        assert_eq!((whole * 86_400.0).round(), 1_550_770.0);
        let founds = [0.0, 0.001, 0.3, 3.5, 10.0, 10.5, 20.0, 1e9, f64::INFINITY, f64::NAN, -1.0];
        let kepts = [None, Some(0.0), Some(0.5), Some(1.0), Some(1.7), Some(-0.2), Some(f64::NAN)];
        for found in founds {
            for kept in kepts {
                let expected = expects(found, kept, PAYS, 10.0);
                assert!((0.0..=whole).contains(&expected), "{found} blocks a second, {kept:?} kept: {expected} coins a second");
            }
        }
        // A miner that finds 3.5 blocks a second of the network's ten, all of them paid
        let a_day = expects(3.5, Some(1.0), PAYS, 10.0) * 86_400.0;
        assert_eq!(a_day.round(), 542_770.0, "about 35% of the network's pay, not a payout times every block");
        // Half of its blocks left aside: half the pay
        assert_eq!(expects(3.5, Some(0.5), PAYS, 10.0), expects(1.75, None, PAYS, 10.0));
    }
}
