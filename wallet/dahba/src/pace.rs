//! How far behind the chain's newest block a wallet reads, from one look at the chain to the next.
//!
//! With many miners the newest blocks of the chain change places all the time, and a wallet that
//! had read a block which then left the chain reads the whole chain again. So while blocks are
//! arriving a wallet stays a few seconds' worth of them behind ([`Wallet::stay_behind`]). On a chain
//! where nobody is mining that would hide the last blocks for good: once the newest block has been
//! the same for a while, nothing is changing places any more, and the wallet reads up to it.
//!
//! [`Wallet::stay_behind`]: crate::Wallet::stay_behind

use std::time::Duration;
use web_time::Instant;

/// Saving what a wallet has read takes at most this part of its time: one in fifty
const SAVING_SHARE: u32 = 50;
/// ...and writes at most this many bytes a second, counted over the time between two saves
const SAVED_BYTES_A_SECOND: u64 = 256 * 1024;

/// How long a wallet that follows the chain waits between two saves of what it has read: `least`
/// for a wallet of ordinary size, and longer the more a save costs. A save writes everything the
/// wallet knows, and a wallet that mined holds a note for every block it found: a great
/// many of them are over a hundred megabytes, which written every few seconds is terabytes
/// a day on the computer's disk. `took` and `bytes` are what the last save cost.
///
/// What a wallet has not saved it reads again the next time it opens, which for these minutes of
/// the chain takes a second or two.
pub fn between_saves(least: Duration, took: Duration, bytes: usize) -> Duration {
    let for_the_disk = Duration::from_secs((bytes as u64) / SAVED_BYTES_A_SECOND);
    least.max(took.saturating_mul(SAVING_SHARE)).max(for_the_disk)
}

/// After the node turned a background combining down, the next one waits this long, and twice as
/// long after every further one in a row, up to `COMBINE_RESTS_AT_MOST`
const COMBINE_RESTS: Duration = Duration::from_secs(60);
const COMBINE_RESTS_AT_MOST: Duration = Duration::from_secs(30 * 60);
/// The part of the whole processor that combining in the background takes, one in this many,
/// counted over the proof and the rest after it
const COMBINING_SHARE: u32 = 16;

/// How long the background combining waits after the node turned down `refused` of its
/// transactions in a row. A combining is turned down when its pieces were spent meanwhile, which
/// is what happens when the same wallet is open in a second app that combines too: both pick the
/// smallest pieces. Every try is a proof, seconds of several processor cores, and an app
/// can lose dozens of them in an hour to a second app with the same wallet.
pub fn rest_after_refusals(refused: u32) -> Duration {
    match refused {
        0 => Duration::ZERO,
        refused => COMBINE_RESTS.saturating_mul(1u32.checked_shl(refused.saturating_sub(1)).unwrap_or(u32::MAX)).min(COMBINE_RESTS_AT_MOST),
    }
}

/// How long the background combining rests after a proof that took `took` on `threads` of the
/// processor's `cores`, so that over the proof and the rest it uses a sixteenth of the processor.
/// A wallet that mines gets a piece with every block it finds, far more than any computer can
/// combine as they come: without a rest the combining never ends, and the computer runs hot for
/// as long as the wallet is open. A combining the user asks for does not rest.
pub fn rest_after_combining(took: Duration, threads: usize, cores: usize) -> Duration {
    let (threads, cores) = (threads.max(1) as f64, cores.max(1) as f64);
    let times = (f64::from(COMBINING_SHARE) * (threads / cores).min(1.0) - 1.0).max(0.0);
    took.mul_f64(times)
}

/// Since when the newest block has been the newest
#[derive(Clone, Copy)]
enum Since {
    /// It was already old when the wallet first looked
    BeforeTheFirstLook,
    At(Instant),
}

pub struct Pace {
    behind: u64,
    quiet: Duration,
    /// The newest block's blue score at the last look, and since when it has been that
    seen: Option<(u64, Since)>,
}

impl Pace {
    /// A wallet that reads `behind` blocks behind the newest one while blocks arrive, and up to the
    /// newest one once that has not changed for `quiet`. With zero it always reads up to the newest.
    pub fn new(behind: u64, quiet: Duration) -> Self {
        Self { behind, quiet, seen: None }
    }

    /// Whether the chain has not been looked at yet
    pub fn is_new(&self) -> bool {
        self.seen.is_none()
    }

    /// Says that the newest block, seen for the first time, was made long ago by its own time: the
    /// chain is standing still, and there is no need to watch it for a while to know that.
    pub fn found_still(&mut self, newest: u64) {
        self.seen = Some((newest, Since::BeforeTheFirstLook));
    }

    /// How many blocks to stay behind in a read that starts now, `newest` being the blue score of
    /// the node's newest block
    pub fn at(&mut self, newest: u64, now: Instant) -> u64 {
        if self.behind == 0 {
            return 0;
        }
        match self.seen {
            Some((score, since)) if score == newest => match since {
                Since::BeforeTheFirstLook => 0,
                Since::At(since) if now.saturating_duration_since(since) >= self.quiet => 0,
                Since::At(_) => self.behind,
            },
            _ => {
                self.seen = Some((newest, Since::At(now)));
                self.behind
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Duration = Duration::from_secs(4);

    #[test]
    fn a_wallet_stays_behind_only_while_blocks_arrive() {
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut pace = Pace::new(30, QUIET);
        assert!(pace.is_new());
        // Blocks are arriving: every look finds a newer one
        assert_eq!(pace.at(100, after(0)), 30);
        assert_eq!(pace.at(110, after(1)), 30);
        assert_eq!(pace.at(120, after(2)), 30);
        // The chain stops. Not long enough yet...
        assert_eq!(pace.at(120, after(5)), 30);
        // ...and now it has been still for long enough, and stays so
        assert_eq!(pace.at(120, after(6)), 0);
        assert_eq!(pace.at(120, after(600)), 0);
        // The first new block brings the distance back at once
        assert_eq!(pace.at(121, after(601)), 30);
        assert_eq!(pace.at(121, after(604)), 30);
        assert_eq!(pace.at(121, after(605)), 0);
    }

    #[test]
    fn a_chain_found_standing_still_is_read_to_its_end_at_once() {
        let now = Instant::now();
        let mut pace = Pace::new(30, QUIET);
        pace.found_still(808);
        assert!(!pace.is_new());
        assert_eq!(pace.at(808, now), 0);
        assert_eq!(pace.at(809, now), 30);
    }

    #[test]
    fn a_wallet_with_much_to_save_saves_less_often() {
        let least = Duration::from_secs(5);
        // An ordinary wallet: some hundred kilobytes in a few milliseconds
        assert_eq!(between_saves(least, Duration::from_millis(3), 300 * 1024), least);
        // One that takes a quarter of a second to save
        assert_eq!(between_saves(least, Duration::from_millis(250), 1024 * 1024), Duration::from_millis(12_500));
        // 136 megabytes: every nine minutes, not every five seconds
        assert_eq!(between_saves(least, Duration::from_millis(400), 136 * 1024 * 1024), Duration::from_secs(544));
    }

    #[test]
    fn combinings_turned_down_in_a_row_wait_longer_each_time() {
        let minutes = |refused| rest_after_refusals(refused).as_secs() / 60;
        assert_eq!(rest_after_refusals(0), Duration::ZERO);
        assert_eq!([1, 2, 3, 4, 5, 6, 7, 40].map(minutes), [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(rest_after_refusals(u32::MAX), COMBINE_RESTS_AT_MOST);
    }

    #[test]
    fn combining_in_the_background_takes_a_sixteenth_of_the_processor() {
        let proof = Duration::from_secs(4);
        // A quarter of the cores for four seconds, then nothing for twelve
        assert_eq!(rest_after_combining(proof, 3, 12), Duration::from_secs(12));
        // Eight of twelve, as a browser does it: forty seconds and two thirds
        assert_eq!(rest_after_combining(proof, 8, 12).as_millis(), 38_666);
        // One core of sixteen is the share already
        assert_eq!(rest_after_combining(proof, 1, 16), Duration::ZERO);
        // All of a processor with one core
        assert_eq!(rest_after_combining(proof, 4, 1), Duration::from_secs(60));
    }

    #[test]
    fn a_wallet_that_never_stays_behind() {
        let mut pace = Pace::new(0, QUIET);
        assert_eq!(pace.at(1, Instant::now()), 0);
        assert_eq!(pace.at(2, Instant::now()), 0);
    }
}
