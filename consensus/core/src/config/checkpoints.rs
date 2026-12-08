//! Later blocks of the main network's chain, named so that a node can take a pruning proof (see
//! `Params::checkpoints`). The node's first blocks are fixed (`Params::launch_chain`), and a proof
//! lets a node skip the headers that list is checked against; a proof is therefore taken only if
//! it leads through every block named here, each of which has all of the first blocks in its past.
//!
//! A block named here has to be a pruning point of the chain or one to come: a chain block that
//! is the first to reach a multiple of the finality depth in blue score. The app's
//! `print_checkpoint` test reads a copy of the chain and prints the newest one that no longer
//! changes. One block is enough for good, since every later proof carries it; newer ones may be
//! added, and none may be taken out or changed unless the chain is started over.
//!
//! It was empty until December 7, 2026: up to block 1,512,000, when the first block was pruned, a
//! new node read every header from the first block. Past that a new node needs a block named here.

#[allow(unused_imports)]
use super::launch_chain::hash;
use kaspa_hashes::Hash;

#[rustfmt::skip]
pub const CHECKPOINTS: &[Hash] = &[
    // The first pruning point after the first block: the first chain block at blue score 432,000
    // (DAA score 436,331, December 6, 2026). Named on December 7, 2026 at DAA score 2,013,663, when
    // the team's nodes, which read every header from the first block, had held it as their
    // pruning point for some hours.
    hash("9d5dc7f7147a97972f0cd09bb1b432643c1c91ae18ad1768bf33fbf61633845b"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn checkpoints_are_no_launch_blocks() {
        let launch: HashSet<_> = super::super::launch_chain::LAUNCH_CHAIN.iter().collect();
        assert!(CHECKPOINTS.iter().all(|checkpoint| !launch.contains(checkpoint)));
        assert_eq!(CHECKPOINTS.iter().collect::<HashSet<_>>().len(), CHECKPOINTS.len());
    }
}
