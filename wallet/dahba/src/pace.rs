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
    fn a_wallet_that_never_stays_behind() {
        let mut pace = Pace::new(0, QUIET);
        assert_eq!(pace.at(1, Instant::now()), 0);
        assert_eq!(pace.at(2, Instant::now()), 0);
    }
}
