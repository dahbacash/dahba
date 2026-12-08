//! Whether a node's stored chain was left behind by a change of the rules.
//!
//! A rule that changes at a set DAA score (the lower reward) splits the nodes that have the change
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

use crate::{
    model::stores::{
        block_transactions::{BlockTransactionsStoreReader, DbBlockTransactionsStore},
        headers::{DbHeadersStore, HeaderStoreReader},
        virtual_state::{DbVirtualStateStore, LkgVirtualState, VirtualStateStoreReader},
    },
    processes::coinbase::CoinbaseManager,
};
use kaspa_consensus_core::config::params::{ForkActivation, Params};
use kaspa_database::prelude::{CachePolicy, DB};
use std::sync::Arc;

/// How far under the switch a chain's tip is taken to have stopped at it. The tip of a node that
/// turned the switch's first block down is that block's selected parent, whose DAA score is lower
/// by the block's mergeset at most. A minute of blocks is well above any mergeset.
const STOPPED_WITHIN: u64 = 600;

/// The rules a node's data can have been used under, as one line of text: the DAA score of the
/// lower reward's switch. `None` on a network that never switches, where there is nothing to be
/// left behind by.
pub fn rules_of(params: &Params) -> Option<String> {
    let switch = params.lower_reward_activation;
    (switch != ForkActivation::never() && switch != ForkActivation::always()).then(|| format!("lower-reward@{}", switch.daa_score()))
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

/// Looks at the chain stored in `db` (a consensus database that no node has open) and says why it
/// is a chain of the rules before the switch, if it is. `None` for a chain that is fine under the
/// present rules, and for data that holds no chain yet.
pub fn left_behind(db: Arc<DB>, params: &Params) -> Option<String> {
    let switch = params.lower_reward_activation;
    if switch == ForkActivation::never() || switch == ForkActivation::always() {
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
    use kaspa_consensus_core::config::params::{DEVNET_PARAMS, LOWER_REWARD_FROM, MAINNET_PARAMS, SIMNET_PARAMS, TESTNET_PARAMS};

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

    #[test]
    fn each_network_that_switches_names_its_rules() {
        assert_eq!(rules_of(&MAINNET_PARAMS), Some(format!("lower-reward@{LOWER_REWARD_FROM}")));
        assert_eq!(rules_of(&TESTNET_PARAMS), Some("lower-reward@7900".to_owned()));
        assert_eq!(rules_of(&SIMNET_PARAMS), None);
        assert_eq!(rules_of(&DEVNET_PARAMS), None);
    }
}
