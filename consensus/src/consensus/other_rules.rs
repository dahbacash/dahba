//! Whether a node's stored chain was left behind by a change of the rules.
//!
//! A rule that changes at a set DAA score (the lower reward, the count of block levels) splits the nodes that have the change
//! from those that do not: a node of before turns down the first block of the new rule, marks it
//! invalid for good, and from there on either stands still or goes on with blocks of the old rule
//! (its own, or other nodes' of before). Updating the program does not help it: the mark stays, and
//! so do the old rule's blocks, which its own new blocks would then name as parents.
//!
//! So a node that opens stored data which it has not yet used under its present rules looks at the
//! chain's tip (`left_behind`). A tip that stopped right under the switch, or one from the switch
//! on that does not pay what the present rules say, is a chain of the old rules: the caller deletes
//! the data and the node fetches the chain again, as a new node does. The check is made once: the
//! caller writes down which rules the data has been used under (see `kaspad`'s daemon).
//!
//! The count of block levels (`Params::more_levels_activation`) is told another way, as a node of
//! before it takes the first blocks from the switch on: those whose parents are all under it. It
//! turns down every block built on one of them, which names that parent at the higher levels too.
//! Its tip is then either one of those first blocks, or a block of the old count built on them.
//!
//! The rewards added up (`Params::pooled_rewards_activation`) are told by the list itself. A node of
//! before does not follow the first block from the switch on, whose coinbase transaction pays
//! nothing, and its chain either stops under the switch or goes on with blocks that pay their
//! miners one by one: a chain past the switch whose UTXO set holds no list of rewards owed.

use crate::{
    model::stores::{
        block_transactions::{BlockTransactionsStoreReader, DbBlockTransactionsStore},
        ghostdag::{DbGhostdagStore, GhostdagStoreReader},
        headers::{DbHeadersStore, HeaderStoreReader},
        utxo_set::DbUtxoSetStore,
        virtual_state::{DbVirtualStateStore, LkgVirtualState, VirtualStateStoreReader},
    },
    processes::coinbase::CoinbaseManager,
};
use kaspa_consensus_core::{
    config::params::{ForkActivation, Params},
    header::Header,
    shielded::owed_pointer_outpoint,
    utxo::utxo_view::UtxoView,
};
use kaspa_database::{
    prelude::{CachePolicy, DB},
    registry::DatabaseStorePrefixes,
};
use std::sync::Arc;

/// How far under the switch a chain's tip is taken to have stopped at it. The tip of a node that
/// turned the switch's first block down is that block's selected parent, whose DAA score is lower
/// by the block's mergeset at most. A minute of blocks is well above any mergeset.
const STOPPED_WITHIN: u64 = 600;

/// The rules a node's data can have been used under, as one line of text: the DAA score of the
/// lower reward's switch. `None` on a network that never switches, where there is nothing to be
/// left behind by.
pub fn rules_of(params: &Params) -> Option<String> {
    let rules = [
        ("lower-reward", params.lower_reward_activation),
        ("more-levels", params.more_levels_activation),
        ("pooled-rewards", params.pooled_rewards_activation),
    ]
    .into_iter()
    .filter(|(_, switch)| switches(*switch))
    .map(|(name, switch)| format!("{name}@{}", switch.daa_score()))
    .collect::<Vec<_>>();
    (!rules.is_empty()).then(|| rules.join(" "))
}

/// Whether a rule changes at a block of the chain, and not from the first block or never
fn switches(switch: ForkActivation) -> bool {
    switch != ForkActivation::never() && switch != ForkActivation::always()
}

/// Why a chain with this tip is one of the old rules, if it is. `paid` is the reward in the tip's
/// coinbase and `due` the one the present rules give a block of its DAA score.
fn why_left_behind(switch: u64, tip_daa_score: u64, paid: Option<u64>, due: u64) -> Option<String> {
    if tip_daa_score < switch {
        return (tip_daa_score + STOPPED_WITHIN >= switch)
            .then(|| format!("its chain stopped at block {tip_daa_score}, right under the change of rules at block {switch}"));
    }
    match paid {
        Some(paid) if paid != due => Some(format!(
            "its chain went on past the change of rules at block {switch} with blocks of the rules before (block {tip_daa_score} pays {paid}, not {due})"
        )),
        // The right reward, or a tip whose transactions are not stored (nothing to go by)
        _ => None,
    }
}

/// A block of a chain with the headers of its direct parents, each with the level its block has
/// under the present rules
type WithParents = (Arc<Header>, Vec<(Arc<Header>, u8)>);

/// Why a chain is one of the count of block levels before the switch, if it is. `chain` gives the
/// chain's blocks from its tip down, as far as it is to be looked at.
fn why_left_behind_by_levels(switch: u64, chain: impl IntoIterator<Item = WithParents>) -> Option<String> {
    for (depth, (block, parents)) in chain.into_iter().enumerate() {
        let daa_score = block.daa_score;
        if daa_score < switch {
            return None;
        }
        // The first blocks from the switch on are the same under both counts. A chain goes past
        // them within a second, unless its node turns down what is built on them.
        if depth == 0 && parents.iter().all(|(parent, _)| parent.daa_score < switch) {
            return Some(format!("its chain stopped at block {daa_score}, right at the change of rules at block {switch}"));
        }
        // A parent from the switch on that stands at level 1 or higher is the block's parent at
        // level 1 too. Under the count before, such a parent was at level 0 and the block named
        // older blocks there.
        let at_level_1 = block.parents_by_level.get(1).unwrap_or(&[]);
        if parents.iter().any(|(parent, level)| parent.daa_score >= switch && *level >= 1 && !at_level_1.contains(&parent.hash)) {
            return Some(format!(
                "its chain went on past the change of rules at block {switch} with blocks of the rules before (block {daa_score} does not name its parent at the levels above the first)"
            ));
        }
    }
    None
}

/// The same for the chain stored in `db`: its newest `STOPPED_WITHIN` blocks are looked at
fn left_behind_by_levels(db: Arc<DB>, params: &Params) -> Option<String> {
    if !switches(params.more_levels_activation) {
        return None;
    }
    let headers = DbHeadersStore::new(db.clone(), CachePolicy::Empty, CachePolicy::Empty);
    let ghostdag = DbGhostdagStore::new(db.clone(), 0, CachePolicy::Empty, CachePolicy::Empty);
    let levels = params.block_levels();
    let mut next =
        DbVirtualStateStore::new(db, LkgVirtualState::default()).get().ok().map(|state| state.ghostdag_data.selected_parent);
    let chain = std::iter::from_fn(|| {
        let block = headers.get_header(next?).ok()?;
        next = ghostdag.get_selected_parent(block.hash).ok();
        let parents = block
            .direct_parents()
            .iter()
            .map(|&parent| {
                let parent = headers.get_header(parent).ok()?;
                let level = kaspa_pow::calc_block_level(&parent, levels.counted_from(&parent));
                Some((parent, level))
            })
            .collect::<Option<Vec<_>>>()?;
        Some((block, parents))
    });
    why_left_behind_by_levels(params.more_levels_activation.daa_score(), chain.take(STOPPED_WITHIN as usize))
}

/// Looks at the chain stored in `db` (a consensus database that no node has open) and says why it
/// is a chain of the rules before a switch, if it is. `None` for a chain that is fine under the
/// present rules, and for data that holds no chain yet.
pub fn left_behind(db: Arc<DB>, params: &Params) -> Option<String> {
    left_behind_by_reward(db.clone(), params)
        .or_else(|| left_behind_by_levels(db.clone(), params))
        .or_else(|| left_behind_by_pooled_rewards(db, params))
}

/// Why a chain with this tip is one that pays every block's reward by itself, if it is. `listed`
/// says whether the UTXO set of a tip from the switch on holds the list of rewards owed, which the
/// first block under the rule starts and no block after it takes away.
fn why_left_behind_by_pooled_rewards(switch: u64, tip_daa_score: u64, listed: Option<bool>) -> Option<String> {
    if tip_daa_score < switch {
        return (tip_daa_score + STOPPED_WITHIN >= switch)
            .then(|| format!("its chain stopped at block {tip_daa_score}, right under the change of rules at block {switch}"));
    }
    (listed == Some(false)).then(|| {
        format!(
            "its chain went on past the change of rules at block {switch} with blocks of the rules before (no list of rewards owed at block {tip_daa_score})"
        )
    })
}

/// The same for the chain stored in `db`
fn left_behind_by_pooled_rewards(db: Arc<DB>, params: &Params) -> Option<String> {
    let switch = params.pooled_rewards_activation;
    if !switches(switch) {
        return None;
    }
    let switch = switch.daa_score();
    let tip = DbVirtualStateStore::new(db.clone(), LkgVirtualState::default()).get().ok()?.ghostdag_data.selected_parent;
    let tip_daa_score = DbHeadersStore::new(db.clone(), CachePolicy::Empty, CachePolicy::Empty).get_daa_score(tip).ok()?;
    let listed = (tip_daa_score >= switch).then(|| {
        let utxo_set = DbUtxoSetStore::new(db, CachePolicy::Empty, DatabaseStorePrefixes::VirtualUtxoset.into());
        utxo_set.get(&owed_pointer_outpoint(0)).is_some()
    });
    why_left_behind_by_pooled_rewards(switch, tip_daa_score, listed)
}

/// The same for the lower reward alone
fn left_behind_by_reward(db: Arc<DB>, params: &Params) -> Option<String> {
    let switch = params.lower_reward_activation;
    if !switches(switch) {
        return None;
    }
    let switch = switch.daa_score();
    let tip = DbVirtualStateStore::new(db.clone(), LkgVirtualState::default()).get().ok()?.ghostdag_data.selected_parent;
    let tip_daa_score = DbHeadersStore::new(db.clone(), CachePolicy::Empty, CachePolicy::Empty).get_daa_score(tip).ok()?;
    let coinbase_manager = CoinbaseManager::new(
        params.coinbase_payload_script_public_key_max_len,
        params.max_coinbase_payload_len,
        params.deflationary_phase_daa_score,
        params.pre_deflationary_phase_base_subsidy,
        params.bps_history(),
        params.public_rewards,
        params.untagged_blocks_activation,
        params.lower_reward_activation,
    );
    let paid = (tip_daa_score >= switch)
        .then(|| {
            let transactions = DbBlockTransactionsStore::new(db, CachePolicy::Empty).get(tip).ok()?;
            Some(coinbase_manager.deserialize_coinbase_payload(&transactions.first()?.payload).ok()?.subsidy)
        })
        .flatten();
    why_left_behind(switch, tip_daa_score, paid, coinbase_manager.calc_block_subsidy(tip_daa_score))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::config::params::{
        DEVNET_PARAMS, LOWER_REWARD_FROM, MAINNET_PARAMS, MORE_LEVELS_FROM, POOLED_REWARDS_FROM, SIMNET_PARAMS, TESTNET_PARAMS,
    };
    use kaspa_hashes::Hash;

    const SWITCH: u64 = 2_060_000;
    const BEFORE: u64 = 538_803_331;
    const AFTER: u64 = 179_487_291;

    #[test]
    fn a_chain_of_the_old_rules_is_told_from_one_of_the_present_rules() {
        // Well under the switch: the node gets there under the present rules
        assert_eq!(why_left_behind(SWITCH, 1_900_000, None, BEFORE), None);
        assert_eq!(why_left_behind(SWITCH, SWITCH - STOPPED_WITHIN - 1, None, BEFORE), None);
        // Stopped at the switch: the first block of the new rule was turned down
        assert!(why_left_behind(SWITCH, SWITCH - 1, None, BEFORE).unwrap().contains("stopped at block 2059999"));
        assert!(why_left_behind(SWITCH, SWITCH - 248, None, BEFORE).is_some());
        assert!(why_left_behind(SWITCH, SWITCH - STOPPED_WITHIN, None, BEFORE).is_some());
        // Past the switch on the present rules
        assert_eq!(why_left_behind(SWITCH, SWITCH, Some(AFTER), AFTER), None);
        assert_eq!(why_left_behind(SWITCH, 9_000_000, Some(AFTER), AFTER), None);
        // Past the switch on the rules before
        assert!(why_left_behind(SWITCH, SWITCH, Some(BEFORE), AFTER).unwrap().contains("pays 538803331, not 179487291"));
        assert!(why_left_behind(SWITCH, SWITCH + 5_000, Some(BEFORE), AFTER).is_some());
        // Past the switch with a tip whose transactions are not stored: left alone
        assert_eq!(why_left_behind(SWITCH, SWITCH + 5_000, None, AFTER), None);
    }

    fn header(hash: u64, daa_score: u64, parents_by_level: Vec<Vec<Hash>>) -> Arc<Header> {
        let mut header = Header::from_precomputed_hash(hash.into(), vec![]);
        header.daa_score = daa_score;
        header.parents_by_level = parents_by_level.try_into().unwrap();
        Arc::new(header)
    }

    #[test]
    fn a_chain_of_the_old_count_of_levels_is_told_from_one_of_the_present_count() {
        const SWITCH: u64 = 1_000;
        let old: Hash = 1.into();
        let under = header(10, SWITCH - 1, vec![vec![old], vec![old]]);
        let first = header(11, SWITCH, vec![vec![under.hash], vec![old]]);
        let why =
            |tip: &Arc<Header>, parents: &[(Arc<Header>, u8)]| why_left_behind_by_levels(SWITCH, [(tip.clone(), parents.to_vec())]);

        // Under the switch: nothing to tell yet
        assert_eq!(why(&under, &[(header(9, SWITCH - 2, vec![vec![old]]), 0)]), None);
        // A first block from the switch on, as the tip: the node turned down what was built on it
        assert!(why(&first, &[(under.clone(), 0)]).unwrap().contains("stopped at block 1000"));
        // Built on it under the present count: the parent is named at level 1 as well
        let present = header(12, SWITCH + 1, vec![vec![first.hash], vec![first.hash]]);
        assert_eq!(why(&present, &[(first.clone(), 10)]), None);
        // Built on it under the count before: level 1 names the old block
        let before = header(13, SWITCH + 1, vec![vec![first.hash], vec![old]]);
        assert!(why(&before, &[(first.clone(), 10)]).unwrap().contains("with blocks of the rules before"));
        // And with no level above the first written at all
        let before = header(14, SWITCH + 1, vec![vec![first.hash]]);
        assert!(why(&before, &[(first.clone(), 10)]).is_some());
        // A parent that is at level 0 under the present count too says nothing
        let present = header(15, SWITCH + 1, vec![vec![first.hash], vec![old]]);
        assert_eq!(why(&present, &[(first.clone(), 0)]), None);
        // One parent under the switch and one from it on
        let present = header(16, SWITCH + 1, vec![vec![under.hash, first.hash], vec![first.hash]]);
        assert_eq!(why(&present, &[(under.clone(), 0), (first.clone(), 10)]), None);
        let before = header(17, SWITCH + 1, vec![vec![under.hash, first.hash], vec![old]]);
        assert!(why(&before, &[(under.clone(), 0), (first.clone(), 10)]).is_some());

        // Where few blocks are above level 0, the block that tells is further down the chain
        let low = header(18, SWITCH + 2, vec![vec![before.hash], vec![old]]);
        let tip = header(19, SWITCH + 3, vec![vec![low.hash], vec![old]]);
        let down = |second: &Arc<Header>| {
            [
                (tip.clone(), vec![(low.clone(), 0)]),
                (low.clone(), vec![(second.clone(), 0)]),
                (second.clone(), vec![(first.clone(), 10)]),
            ]
        };
        assert!(why_left_behind_by_levels(SWITCH, down(&before)).unwrap().contains("block 1001 does not name"));
        let present = header(20, SWITCH + 1, vec![vec![first.hash], vec![first.hash]]);
        assert_eq!(why_left_behind_by_levels(SWITCH, down(&present)), None);
        // And a chain is looked at down to the switch, no further
        assert_eq!(why_left_behind_by_levels(SWITCH, [(tip, vec![(low, 0)]), (under, vec![])]), None);
    }

    #[test]
    fn a_chain_that_pays_block_by_block_is_told_from_one_that_adds_rewards_up() {
        const SWITCH: u64 = 4_000_000;
        let why = why_left_behind_by_pooled_rewards;
        // Well under the switch: the node gets there under the present rules
        assert_eq!(why(SWITCH, SWITCH - STOPPED_WITHIN - 1, None), None);
        // Stopped at the switch: the first block that pays nothing was not followed
        assert!(why(SWITCH, SWITCH - 1, None).unwrap().contains("stopped at block 3999999"));
        assert!(why(SWITCH, SWITCH - STOPPED_WITHIN, None).is_some());
        // Past the switch with the list in the UTXO set
        assert_eq!(why(SWITCH, SWITCH, Some(true)), None);
        assert_eq!(why(SWITCH, SWITCH + 90_000, Some(true)), None);
        // Past the switch without it: blocks of the rules before
        assert!(why(SWITCH, SWITCH, Some(false)).unwrap().contains("no list of rewards owed at block 4000000"));
        assert!(why(SWITCH, SWITCH + 90_000, Some(false)).is_some());
    }

    #[test]
    fn each_network_that_switches_names_its_rules() {
        assert_eq!(
            rules_of(&MAINNET_PARAMS),
            Some(format!("lower-reward@{LOWER_REWARD_FROM} more-levels@{MORE_LEVELS_FROM} pooled-rewards@{POOLED_REWARDS_FROM}"))
        );
        assert_eq!(rules_of(&TESTNET_PARAMS), Some("lower-reward@7900".to_owned()));
        assert_eq!(rules_of(&SIMNET_PARAMS), None);
        assert_eq!(rules_of(&DEVNET_PARAMS), None);
    }
}
