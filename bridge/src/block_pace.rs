//! No more than twenty blocks a second from one bridge.
//!
//! The network makes ten blocks a second all together, and its difficulty takes most of an hour to
//! follow a miner far faster than the others. Until it has, that miner's blocks would come at many
//! times the network's pace: more than the nodes between the miners pass on in time (December 5,
//! 2026: 70 a second, and the miners lost each other). The app holds its own miner to the same rule
//! (`OWN_BLOCKS_APART` in app/src-tauri/src/main.rs); this holds every miner behind a bridge to it,
//! the bridge's own processor miner and the rigs on its mining port alike, all counted together.
//!
//! The limit stands above the network's pace, not at it, for the reason given in the app: at the
//! network's own pace a miner alone would always be a little under it, and the difficulty would
//! fall without end.
//!
//! A block that comes sooner than the time below after the one before is not handed to the node.
//! It still counts as a share of the miner that found it.

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::time::{Duration, Instant};
use tracing::info;

/// The least time between two blocks of one bridge: twenty a second at most, twice what the
/// network makes
pub const BLOCKS_APART: Duration = Duration::from_millis(50);

/// How often the count of blocks held back is written to the log
const HELD_BACK_SAID_EVERY: Duration = Duration::from_secs(30);

/// A block's turn: given by [`BlockPace::take`], and handed to [`BlockPace::give_back`] when the
/// node did not take the block
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Turn {
    at: Instant,
    before: Option<Instant>,
}

#[derive(Debug)]
pub struct BlockPace {
    apart: Duration,
    /// When the last block went to the node
    last: Option<Instant>,
    held_back: u64,
    said: Option<Instant>,
}

impl BlockPace {
    pub const fn new(apart: Duration) -> Self {
        Self { apart, last: None, held_back: 0, said: None }
    }

    /// Whether a block found at `now` may go to the node. `None`: it came too soon after the one
    /// before and is held back.
    pub fn take(&mut self, now: Instant) -> Option<Turn> {
        if self.last.is_some_and(|last| now.saturating_duration_since(last) < self.apart) {
            self.held_back = self.held_back.saturating_add(1);
            return None;
        }
        let turn = Turn { at: now, before: self.last };
        self.last = Some(now);
        Some(turn)
    }

    /// The node did not take the block of this turn: the next block need not wait for it. Nothing
    /// changes when a later block has gone to the node since.
    pub fn give_back(&mut self, turn: Turn) {
        if self.last == Some(turn.at) {
            self.last = turn.before;
        }
    }

    /// How many blocks were held back since this was last asked, at most once in `every`, and
    /// only when there were any
    fn held_back_to_say(&mut self, now: Instant, every: Duration) -> Option<u64> {
        if self.held_back == 0 || self.said.is_some_and(|said| now.saturating_duration_since(said) < every) {
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.held_back))
    }
}

/// One pace for the whole bridge: every mining port and the bridge's own miner
static PACE: Lazy<Mutex<BlockPace>> = Lazy::new(|| Mutex::new(BlockPace::new(BLOCKS_APART)));

/// Whether a block found now may go to the node (see [`BlockPace::take`])
pub fn take() -> Option<Turn> {
    let now = Instant::now();
    let mut pace = PACE.lock();
    let turn = pace.take(now);
    if let Some(held_back) = pace.held_back_to_say(now, HELD_BACK_SAID_EVERY) {
        info!("{held_back} blocks held back: one bridge hands the node no more than 20 blocks a second");
    }
    turn
}

/// The node did not take the block of this turn (see [`BlockPace::give_back`])
pub fn give_back(turn: Turn) {
    PACE.lock().give_back(turn);
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, reason = "times of a test, seconds apart")]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn no_more_than_twenty_blocks_a_second() {
        assert_eq!(BLOCKS_APART, Duration::from_millis(50));
        let mut pace = BlockPace::new(BLOCKS_APART);
        let start = Instant::now();
        // A rig that finds a block every millisecond, for ten seconds
        let went = (0..10_000u32).filter(|found| pace.take(start + MS * *found).is_some()).count();
        assert_eq!(went, 200);
        assert_eq!(pace.held_back, 9_800);
    }

    #[test]
    fn a_slow_miner_loses_nothing() {
        let mut pace = BlockPace::new(BLOCKS_APART);
        let start = Instant::now();
        // The network's own pace, and exactly the limit: every block goes
        assert!((0..100u32).all(|found| pace.take(start + MS * 100 * found).is_some()));
        let mut pace = BlockPace::new(BLOCKS_APART);
        assert!((0..100u32).all(|found| pace.take(start + MS * 50 * found).is_some()));
        assert_eq!(pace.held_back, 0);
    }

    #[test]
    fn a_block_the_node_refused_does_not_cost_the_next_one() {
        let mut pace = BlockPace::new(BLOCKS_APART);
        let start = Instant::now();
        let first = pace.take(start).unwrap();
        assert!(pace.take(start + MS * 10).is_none());
        // The node refused the first: the next goes at once
        pace.give_back(first);
        let second = pace.take(start + MS * 20).unwrap();
        // and counts from its own time
        assert!(pace.take(start + MS * 60).is_none());
        assert!(pace.take(start + MS * 70).is_some());
        // A turn given back late changes nothing: a later block has gone since
        pace.give_back(second);
        assert!(pace.take(start + MS * 80).is_none());
    }

    #[test]
    fn a_refused_block_gives_the_time_of_the_one_before_back() {
        let mut pace = BlockPace::new(BLOCKS_APART);
        let start = Instant::now();
        pace.take(start).unwrap();
        let refused = pace.take(start + MS * 50).unwrap();
        pace.give_back(refused);
        // Counted from the block at the start again, which is long enough ago
        assert!(pace.take(start + MS * 60).is_some());
    }

    #[test]
    fn the_blocks_held_back_are_said_now_and_then() {
        let mut pace = BlockPace::new(BLOCKS_APART);
        let start = Instant::now();
        let every = Duration::from_secs(30);
        assert_eq!(pace.held_back_to_say(start, every), None);
        pace.take(start).unwrap();
        (1..=3u32).for_each(|found| assert!(pace.take(start + MS * found).is_none()));
        assert_eq!(pace.held_back_to_say(start + MS * 4, every), Some(3));
        assert!(pace.take(start + MS * 5).is_none());
        assert_eq!(pace.held_back_to_say(start + MS * 6, every), None);
        assert_eq!(pace.held_back_to_say(start + every + MS * 4, every), Some(1));
    }
}
