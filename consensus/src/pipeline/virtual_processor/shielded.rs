//! Shielded pool state transitions of a chain block (see `kaspa_consensus_core::shielded`).
//!
//! Every accepted shielded transaction adds one record per nullifier to the UTXO diff of the chain
//! block that accepts it, and every block reward adds a note to the coin's pool. A chain block whose
//! mergeset moved a pool replaces that pool's tip record, and adds an anchor record for the new tree
//! root if it accepted a bundle for the pool or is due to (see `seal_shielded`). From there the pool
//! state is carried, reverted and committed to by the same machinery as the UTXO set it lives in.
//!
//! The coin's pool is as old as the chain and its tip is found through a store of its own. The pool
//! of a token is found through the UTXO set alone (see `token_tip_outpoint`), so nothing but the UTXO
//! set has to be synced, pruned or reorged for it.

use super::{VirtualStateProcessor, utxo_validation::UtxoProcessingContext};
use crate::model::stores::shielded_tips::ShieldedTipsStoreReader;
use dahba_shielded::{PoolError, PoolHead, reward::reward_commitment};
use kaspa_consensus_core::{
    BlockHashSet,
    errors::tx::TxResult,
    muhash::MuHashExtensions,
    shielded::{
        COIN_POOL, OwedRewards, ShieldedTip, TOKEN_POINTER_PARTS, anchor_outpoint, crosses_reward_anchor_interval,
        crosses_reward_payout_interval, is_shielded_reward, marker_entry, nullifier_outpoint, owed_pointer_outpoint,
        owed_rewards_outpoint, pool_anchor_outpoint, pool_bundles, tip_outpoint, token_pointer_entry, token_pointer_outpoint,
        token_tip_outpoint,
    },
    tx::{Transaction, TransactionOutpoint, TransactionOutput, UtxoEntry},
    utxo::{utxo_diff::UtxoDiff, utxo_view::UtxoView},
};
use kaspa_core::info;
use kaspa_hashes::{Hash, ZERO_HASH};
use kaspa_muhash::MuHash;
use parking_lot::Mutex;
use rayon::{ThreadPool, prelude::*};
use smallvec::SmallVec;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::LazyLock,
};

/// The pool of one token while transactions go through it
struct TokenPool {
    /// The tip record the pool was read from, to be replaced if the pool moves. None for a pool no
    /// transaction has moved before.
    record: Option<(TransactionOutpoint, UtxoEntry)>,
    head: PoolHead,
    moved: bool,
}

impl TokenPool {
    fn read(pool: Hash, utxo_view: &impl UtxoView) -> Self {
        let record = token_tip_outpoint(pool, utxo_view).map(|outpoint| {
            let entry = utxo_view.get(&outpoint).expect("the pointer of a token pool names a tip record of the same UTXO set");
            (outpoint, entry)
        });
        let tip = match &record {
            Some((outpoint, entry)) => {
                ShieldedTip::from_token_utxo(pool, outpoint, entry).expect("the entry at a token tip outpoint is a tip record")
            }
            None => ShieldedTip::default(),
        };
        Self { record, head: decode_tip(&tip), moved: false }
    }

    /// Whether anything was ever paid into the pool, before this run or in it
    fn is_open(&self) -> bool {
        self.record.is_some() || self.moved
    }
}

/// The pools as a run of transactions moves them, in consensus order: the coin's own, and that of
/// each token a transaction brings a bundle for.
pub(super) struct Pools {
    coin: PoolHead,
    /// Whether the coin's pool took a reward or a bundle
    coin_moved: bool,
    /// Whether the coin's pool took a bundle. The new tree root then becomes an anchor at once, so
    /// that what was just received can be spent from.
    coin_took_bundle: bool,
    /// Token pools by name, each read from the UTXO set when a transaction first names it. Kept in
    /// the order of the names so that their records are written in one order everywhere.
    tokens: BTreeMap<Hash, TokenPool>,
}

impl Pools {
    /// `coin_tip` is the head of the coin's pool before the run
    pub fn new(coin_tip: &ShieldedTip) -> Self {
        Self { coin: decode_tip(coin_tip), coin_moved: false, coin_took_bundle: false, tokens: BTreeMap::new() }
    }

    /// Runs the bundles of `tx` through their pools, if it is a shielded transaction. A pool refuses
    /// a bundle that takes out more than the pool holds or does not fit in its note commitment tree.
    /// If one pool refuses, all are left as they were.
    ///
    /// The pool of a token is opened by the first bundle that pays into it, which only a transaction
    /// spending an output of the token can carry. Until then the pool takes no other bundle: there is
    /// nothing in it to move, and a bundle that only adds notes of no value would leave records in
    /// the UTXO set under any name anyone cares to write.
    ///
    /// `utxo_view` is the UTXO set the run started from, which token pools are read from.
    pub fn apply(&mut self, tx: &Transaction, utxo_view: &impl UtxoView) -> TxResult<()> {
        // Each bundle is tried on a copy of its pool. The copies replace the pools only once every
        // one of them took its bundle.
        let mut taken: SmallVec<[(Hash, PoolHead); 2]> = SmallVec::new();
        for bundle in pool_bundles(tx)?.iter() {
            let mut head = if bundle.is_coin() {
                self.coin.clone()
            } else {
                let token = self.tokens.entry(bundle.pool).or_insert_with(|| TokenPool::read(bundle.pool, utxo_view));
                if !token.is_open() && bundle.payload.value_balance() >= 0 {
                    return Err(PoolError::PoolNotOpen.into());
                }
                token.head.clone()
            };
            head.apply(&bundle.payload)?;
            taken.push((bundle.pool, head));
        }
        // A transaction names a pool once at most, so no copy above was made from a stale pool
        for (pool, head) in taken {
            if pool == COIN_POOL {
                (self.coin, self.coin_moved, self.coin_took_bundle) = (head, true, true);
            } else {
                let token = self.tokens.get_mut(&pool).expect("read above");
                (token.head, token.moved) = (head, true);
            }
        }
        Ok(())
    }
}

/// The note commitments of the rewards one coinbase transaction pays, in the order of its outputs
type RewardCommitments = Vec<Option<[u8; 32]>>;

/// How many coinbase transactions' commitments are kept at a time. A node that catches up holds
/// two batches of 990 blocks between the body of a block and the chain block that accepts its
/// coinbase transaction. That of a block which never becomes a selected parent is never taken, and
/// leaves by this bound.
const REWARDS_AHEAD_KEPT: usize = 8192;

/// The note commitments of block rewards, worked out before the chain block that accepts them is
/// reached (`work_out_rewards_ahead`).
///
/// A note commitment takes most of a millisecond, and the blocks of a chain are accepted one after
/// another on a single thread. With the commitments worked out there, a node that caught up spent
/// four tenths of that thread's time on them, with most of its cores idle: 1,030 blocks a second
/// on a twelve-core Mac, and 1,360 with them worked out ahead.
///
/// The record is the process's own and no part of a consensus state: a commitment follows from the
/// coinbase transaction alone (`dahba_shielded::reward`), whose id names its outputs, so the same
/// id gives the same commitments wherever it is asked. A record that is not here is worked out on
/// the spot, as before.
#[derive(Default)]
struct RewardsAhead {
    made: HashMap<Hash, RewardCommitments>,
    /// The ids in the order they came, for the bound. One that was taken stays until its turn.
    order: VecDeque<Hash>,
}

impl RewardsAhead {
    fn keep(&mut self, id: Hash, made: RewardCommitments, kept: usize) {
        if self.made.insert(id, made).is_none() {
            self.order.push_back(id);
        }
        while self.order.len() > kept {
            let oldest = self.order.pop_front().expect("longer than the bound");
            self.made.remove(&oldest);
        }
    }

    fn take(&mut self, id: Hash) -> Option<RewardCommitments> {
        self.made.remove(&id)
    }
}

static REWARDS_AHEAD: LazyLock<Mutex<RewardsAhead>> = LazyLock::new(Default::default);

/// The outputs of `coinbase` that pay a reward into the pool, with their places
fn shielded_rewards(coinbase: &Transaction) -> Vec<(usize, &TransactionOutput)> {
    coinbase.outputs.iter().enumerate().filter(|(_, output)| is_shielded_reward(&output.script_public_key)).collect()
}

/// Works out the note commitments of the rewards `coinbase` pays on a thread of `pool`, for the
/// chain block that will accept it (see `RewardsAhead`). Called once the body of its block is
/// known to be valid, so a block that is not costs nothing here.
pub(crate) fn work_out_rewards_ahead(coinbase: &Transaction, pool: &ThreadPool) {
    let rewards: Vec<(u32, Vec<u8>, u64)> = shielded_rewards(coinbase)
        .into_iter()
        .map(|(index, output)| (index as u32, output.script_public_key.script().to_vec(), output.value))
        .collect();
    if rewards.is_empty() {
        return;
    }
    let id = coinbase.id();
    pool.spawn(move || {
        let made = rewards.iter().map(|(index, script, value)| reward_commitment(id, *index, script, *value)).collect();
        REWARDS_AHEAD.lock().keep(id, made, REWARDS_AHEAD_KEPT);
    });
}

/// The pools while the mergeset of a chain block is processed
pub(super) struct ShieldedProcessing {
    /// The tip of the coin's pool this block inherits from its selected parent and, once sealed, the
    /// tip of this block
    pub tip: ShieldedTip,
    /// The working state, decoded from `tip` when the first reward or shielded transaction shows up
    pools: Option<Pools>,
}

impl ShieldedProcessing {
    pub fn new(selected_parent_tip: ShieldedTip) -> Self {
        Self { tip: selected_parent_tip, pools: None }
    }

    /// Pays the block rewards of an accepted coinbase transaction into the pool: each output to a
    /// shielded address becomes a note there (see `dahba_shielded::reward`). Its public outputs,
    /// where a network has them, are ordinary UTXOs and none of the pool's business.
    pub fn accept_rewards(&mut self, coinbase: &Transaction) {
        let rewards = shielded_rewards(coinbase);
        if rewards.is_empty() {
            return;
        }
        let id = coinbase.id();
        // Worked out ahead when the body of the coinbase transaction's block came in, as a rule
        let ahead = REWARDS_AHEAD.lock().take(id).filter(|made| made.len() == rewards.len());
        let commitments = ahead.unwrap_or_else(|| {
            // A note commitment takes most of a millisecond and a block that merges many pays as
            // many rewards. They do not depend on each other, so they are worked out side by side;
            // the tree takes them in the order of the outputs.
            let commit = |&(index, output): &(usize, &TransactionOutput)| {
                reward_commitment(id, index as u32, output.script_public_key.script(), output.value)
            };
            if rewards.len() < 4 { rewards.iter().map(commit).collect() } else { rewards.par_iter().map(commit).collect() }
        });
        let pools = self.pools.get_or_insert_with(|| Pools::new(&self.tip));
        for ((index, output), commitment) in rewards.into_iter().zip(commitments) {
            if commitment.is_some_and(|commitment| pools.coin.add_reward(output.value, &commitment)) {
                pools.coin_moved = true;
            } else {
                // The note commitment tree is full (a block naming a bad address is never accepted)
                info!("The reward of output {} of coinbase transaction {} cannot enter the shielded pool", index, id);
            }
        }
    }

    /// Applies a transaction which passed validation in UTXO context to the pools, in consensus order.
    /// Returns false if a pool refuses it, in which case the transaction is not accepted.
    ///
    /// `selected_parent_utxo_view` is where the token pools stand before this mergeset.
    pub fn accept(&mut self, tx: &Transaction, selected_parent_utxo_view: &impl UtxoView) -> bool {
        if !tx.is_shielded() {
            return true;
        }
        let pools = self.pools.get_or_insert_with(|| Pools::new(&self.tip));
        match pools.apply(tx, selected_parent_utxo_view) {
            Ok(()) => true,
            Err(err) => {
                info!("Rejecting transaction {} due to shielded pool rule: {}", tx.id(), err);
                false
            }
        }
    }
}

fn decode_tip(tip: &ShieldedTip) -> PoolHead {
    PoolHead::from_tip(tip).expect("tip records are written by consensus")
}

/// The id under which the shielded tips store keeps a tip
pub(super) fn tip_id(tip: &ShieldedTip) -> Hash {
    if tip.is_empty() { ZERO_HASH } else { tip.outpoint().transaction_id }
}

/// Records the nullifiers of an accepted shielded transaction, those of every pool in the one set
pub(super) fn add_nullifier_records(multiset_hash: &mut MuHash, mergeset_diff: &mut UtxoDiff, tx: &Transaction, pov_daa_score: u64) {
    let bundles = pool_bundles(tx).expect("validated in isolation");
    for nullifier in bundles.iter().flat_map(|bundle| bundle.payload.nullifiers()) {
        let (outpoint, entry) = (nullifier_outpoint(nullifier), marker_entry(pov_daa_score));
        multiset_hash.add_utxo(&outpoint, &entry);
        mergeset_diff.add_entry(outpoint, entry).unwrap();
    }
}

impl UtxoProcessingContext<'_> {
    fn add_record(&mut self, outpoint: TransactionOutpoint, entry: UtxoEntry) {
        self.multiset_hash.add_utxo(&outpoint, &entry);
        self.mergeset_diff.add_entry(outpoint, entry).unwrap();
    }

    fn remove_record(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry) {
        self.multiset_hash.remove_utxo(outpoint, entry);
        self.mergeset_diff.remove_entry(outpoint, entry).unwrap();
    }

    /// Closes the mergeset: every pool it moved gets a new tip record. For the coin's pool, the new
    /// tree root becomes an anchor if the mergeset had a bundle for it, and otherwise once every
    /// [`REWARD_ANCHOR_INTERVAL`](kaspa_consensus_core::shielded::REWARD_ANCHOR_INTERVAL) of blue
    /// score: rewards alone move the pool with every chain block, and an anchor record for each would
    /// only grow the UTXO set. A token's pool moves by bundles alone, so its new root always becomes an
    /// anchor. A mergeset which left a pool as it was leaves its records alone.
    ///
    /// `anchors_when_due`: the chain block that reaches the interval makes the root of the coin's
    /// pool an anchor whether or not its own mergeset moved the pool, if the root is not one yet.
    /// Where rewards are added up they enter the pool at the block after a payout and at no other,
    /// which is seldom one that reaches the interval: without this they could not be spent before
    /// somebody's shielded transaction came by. Where every chain block pays rewards into the pool
    /// the two rules say the same.
    pub(super) fn seal_shielded(&mut self, selected_parent_utxo_view: &impl UtxoView, pov_daa_score: u64, anchors_when_due: bool) {
        let pools = self.shielded.pools.take();
        let coin_moved = pools.as_ref().is_some_and(|pools| pools.coin_moved);
        if let Some(pools) = pools {
            if pools.coin_moved {
                self.seal_coin_pool(&pools.coin, pools.coin_took_bundle, selected_parent_utxo_view, pov_daa_score);
            }
            for (pool, token) in pools.tokens {
                if token.moved {
                    self.seal_token_pool(pool, token, pov_daa_score);
                }
            }
        }

        let (blue_score, mergeset_blues) = (self.ghostdag_data.blue_score, self.ghostdag_data.mergeset_blues.len() as u64);
        if anchors_when_due
            && !coin_moved
            && !self.shielded.tip.is_empty()
            && crosses_reward_anchor_interval(blue_score, mergeset_blues)
        {
            let outpoint = anchor_outpoint(&decode_tip(&self.shielded.tip).root());
            if selected_parent_utxo_view.get(&outpoint).is_none() {
                self.add_record(outpoint, marker_entry(pov_daa_score));
            }
        }
    }

    fn seal_coin_pool(&mut self, head: &PoolHead, took_bundle: bool, selected_parent_utxo_view: &impl UtxoView, pov_daa_score: u64) {
        let (old_tip, new_tip) = (std::mem::take(&mut self.shielded.tip), head.to_tip());

        if !old_tip.is_empty() {
            let outpoint = old_tip.outpoint();
            let entry = selected_parent_utxo_view.get(&outpoint).expect("the tip record of the selected parent is in its UTXO set");
            self.remove_record(&outpoint, &entry);
        }
        self.add_record(new_tip.outpoint(), new_tip.entry(pov_daa_score));

        let (blue_score, mergeset_blues) = (self.ghostdag_data.blue_score, self.ghostdag_data.mergeset_blues.len() as u64);
        if took_bundle || crosses_reward_anchor_interval(blue_score, mergeset_blues) {
            // Whatever moves the pool appends to the tree, and a tree only grows, so a chain never arrives
            // at the same root twice
            self.add_record(anchor_outpoint(&head.root()), marker_entry(pov_daa_score));
        }

        self.shielded.tip = new_tip;
    }

    fn seal_token_pool(&mut self, pool: Hash, token: TokenPool, pov_daa_score: u64) {
        let new_tip = token.head.to_tip();
        let new_outpoint = new_tip.token_outpoint(pool);
        // Every bundle appends to the tree, so the new tip is never the old one
        if let Some((outpoint, entry)) = &token.record {
            self.remove_record(outpoint, entry);
        }
        self.add_record(new_outpoint, new_tip.token_entry(pov_daa_score));

        // The pointer follows the tip record. A part that stays as it is stays as one and the same entry.
        let old_parts = token.record.map(|(outpoint, _)| outpoint.transaction_id.to_le_u64());
        let new_parts: [u64; TOKEN_POINTER_PARTS] = new_outpoint.transaction_id.to_le_u64();
        for (index, part) in new_parts.into_iter().enumerate() {
            let outpoint = token_pointer_outpoint(pool, index);
            match old_parts.map(|old| old[index]) {
                Some(old) if old == part => continue,
                Some(old) => self.remove_record(&outpoint, &token_pointer_entry(old)),
                None => {}
            }
            self.add_record(outpoint, token_pointer_entry(part));
        }

        // As in the coin's pool, a tree only grows, so a chain never arrives at the same root twice
        self.add_record(pool_anchor_outpoint(pool, &token.head.root()), marker_entry(pov_daa_score));
    }
}

impl UtxoProcessingContext<'_> {
    /// Closes the mergeset's rewards on a chain that adds them up (see [`OwedRewards`]): says what
    /// the block's coinbase transaction has to pay (`reward_payout`), and writes the list of
    /// rewards owed as the block leaves it.
    ///
    /// In this order: what the selected parent was owed for the red blocks it merged goes on the
    /// list under the script its miner named, which only a block on top of it can know. If the
    /// block is one that pays out, its coinbase pays the list as it then stands and the list
    /// starts empty; else its coinbase pays nothing, or from a full list the scripts owed the
    /// least (`OwedRewards::take_payout`). Then every blue block of the mergeset goes
    /// on the list with its subsidy and its fees, and what the red ones bring is left under no
    /// script for the next chain block. A block outside the DAA window brings its fees and no
    /// subsidy, as it did when coinbase transactions paid the mergeset.
    ///
    /// Nothing here reads who mined the block itself, so the state a template is built on is the
    /// state of the block whoever mines it.
    pub(super) fn seal_owed_rewards(
        &mut self,
        selected_parent_utxo_view: &impl UtxoView,
        pov_daa_score: u64,
        mergeset_non_daa: &BlockHashSet,
        scripts_at_most: usize,
        payout_interval: u64,
    ) {
        const FITS: &str = "all the coins there will ever be fit in one amount";
        let record = owed_rewards_outpoint(selected_parent_utxo_view).map(|outpoint| {
            let entry =
                selected_parent_utxo_view.get(&outpoint).expect("the pointer of the rewards owed names a record of the same UTXO set");
            (outpoint, entry)
        });
        let mut owed = match &record {
            Some((outpoint, entry)) => {
                OwedRewards::from_utxo(outpoint, entry).expect("the entry the pointer names is the list of rewards owed")
            }
            None => OwedRewards::default(),
        };

        let unassigned = std::mem::take(&mut owed.unassigned);
        owed.add(&self.mergeset_rewards[&self.ghostdag_data.selected_parent].script_public_key, unassigned).expect(FITS);

        let (blue_score, mergeset_blues) = (self.ghostdag_data.blue_score, self.ghostdag_data.mergeset_blues.len() as u64);
        let whole = crosses_reward_payout_interval(blue_score, mergeset_blues, payout_interval);
        self.reward_payout = Some(owed.take_payout(whole, scripts_at_most));

        for blue in self.ghostdag_data.mergeset_blues.iter().filter(|blue| !mergeset_non_daa.contains(blue)) {
            let reward = &self.mergeset_rewards[blue];
            owed.add(&reward.script_public_key, reward.subsidy + reward.total_fees).expect(FITS);
        }
        for red in self.ghostdag_data.mergeset_reds.iter() {
            let reward = &self.mergeset_rewards[red];
            let brings = if mergeset_non_daa.contains(red) { reward.total_fees } else { reward.subsidy + reward.total_fees };
            owed.unassigned = owed.unassigned.checked_add(brings).expect(FITS);
        }

        // A list that stays as it is stays as one and the same record
        let new_outpoint = owed.outpoint();
        if record.as_ref().is_some_and(|(outpoint, _)| *outpoint == new_outpoint) {
            return;
        }
        if let Some((outpoint, entry)) = &record {
            self.remove_record(outpoint, entry);
        }
        self.add_record(new_outpoint, owed.entry(pov_daa_score));
        // The pointer follows the record. A part that stays as it is stays as one and the same entry.
        let old_parts = record.map(|(outpoint, _)| outpoint.transaction_id.to_le_u64());
        let new_parts: [u64; TOKEN_POINTER_PARTS] = new_outpoint.transaction_id.to_le_u64();
        for (index, part) in new_parts.into_iter().enumerate() {
            let outpoint = owed_pointer_outpoint(index);
            match old_parts.map(|old| old[index]) {
                Some(old) if old == part => continue,
                Some(old) => self.remove_record(&outpoint, &token_pointer_entry(old)),
                None => {}
            }
            self.add_record(outpoint, token_pointer_entry(part));
        }
    }
}

impl VirtualStateProcessor {
    /// Reads the shielded tip of a UTXO-valid `block` out of the view of its UTXO set
    pub(super) fn shielded_tip_of(&self, block: Hash, utxo_view: &impl UtxoView) -> ShieldedTip {
        let tip_id = self.shielded_tips_store.get(block).unwrap();
        if tip_id == ZERO_HASH {
            return ShieldedTip::default();
        }
        let outpoint = tip_outpoint(tip_id);
        let entry = utxo_view.get(&outpoint).expect("the tip record of a UTXO-valid block is in its UTXO set");
        ShieldedTip::from_utxo(&outpoint, &entry).expect("the entry at a tip outpoint is a tip record")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::stores::ghostdag::GhostdagData;
    use kaspa_consensus_core::{
        shielded::payload_size, subnets::SUBNETWORK_ID_SHIELDED, tx::ScriptPublicKey, utxo::utxo_collection::UtxoCollection,
    };

    /// A shielded transaction as the pool sees it: only the action count, the value balance and the
    /// commitments matter there, since proofs are checked earlier
    fn shielded_tx(value_balance: i64) -> Transaction {
        let mut payload = vec![0; payload_size(2)];
        payload[0] = 2;
        payload[2..10].copy_from_slice(&value_balance.to_le_bytes());
        Transaction::new(0, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, payload)
    }

    /// The commitments worked out ahead are the ones worked out on the spot, and a chain block that
    /// finds them ends at the same pool as one that does not
    #[test]
    fn rewards_worked_out_ahead_are_the_ones_worked_out_on_the_spot() {
        use dahba_shielded::reward::{reward_commitment, template_only_script};
        use kaspa_consensus_core::{
            subnets::SUBNETWORK_ID_COINBASE,
            tx::{ScriptPublicKey, TransactionOutput, scriptvec},
        };
        use std::time::{Duration, Instant};

        let reward = template_only_script();
        let outputs = vec![
            TransactionOutput::new(700, reward.clone()),
            TransactionOutput::new(5, ScriptPublicKey::new(0, scriptvec![1])),
            TransactionOutput::new(300, reward.clone()),
        ];
        let coinbase = Transaction::new(0, vec![], outputs, 0, SUBNETWORK_ID_COINBASE, 0, b"worked out ahead".to_vec());
        let id = coinbase.id();
        let on_the_spot: RewardCommitments =
            [(0, 700), (2, 300)].into_iter().map(|(index, value)| reward_commitment(id, index, reward.script(), value)).collect();
        assert!(on_the_spot.iter().all(Option::is_some));

        let ghostdag_data = GhostdagData::default();
        let pool_after = |coinbase: &Transaction| {
            let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
            ctx.shielded.accept_rewards(coinbase);
            ctx.seal_shielded(&UtxoCollection::new(), 10, false);
            ctx.shielded.tip.clone()
        };
        assert!(REWARDS_AHEAD.lock().take(id).is_none());
        let without = pool_after(&coinbase);
        assert_eq!(without.pool_balance, 1000);

        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let ahead = |coinbase: &Transaction| {
            work_out_rewards_ahead(coinbase, &pool);
            let began = Instant::now();
            while !REWARDS_AHEAD.lock().made.contains_key(&coinbase.id()) {
                assert!(began.elapsed() < Duration::from_secs(30), "the commitments were not worked out");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        ahead(&coinbase);
        assert_eq!(REWARDS_AHEAD.lock().take(id), Some(on_the_spot));

        // Found by the block that accepts the transaction, and taken out by it
        ahead(&coinbase);
        let with = pool_after(&coinbase);
        assert_eq!(with, without);
        assert!(REWARDS_AHEAD.lock().take(id).is_none());

        // A transaction that pays no reward into the pool leaves nothing
        let public = Transaction::new(
            0,
            vec![],
            vec![TransactionOutput::new(5, ScriptPublicKey::new(0, scriptvec![1]))],
            0,
            SUBNETWORK_ID_COINBASE,
            0,
            b"pays no reward".to_vec(),
        );
        work_out_rewards_ahead(&public, &pool);
        pool.install(|| ());
        assert!(REWARDS_AHEAD.lock().take(public.id()).is_none());
    }

    /// The record of commitments worked out ahead holds no more than its bound: the oldest leave
    #[test]
    fn rewards_worked_out_ahead_leave_by_the_bound() {
        let mut ahead = RewardsAhead::default();
        let made = |n: u8| vec![Some([n; 32])];
        for n in 1..=3u8 {
            ahead.keep(Hash::from_u64_word(n as u64), made(n), 2);
        }
        assert_eq!(ahead.take(Hash::from_u64_word(1)), None, "the oldest left");
        assert_eq!(ahead.take(Hash::from_u64_word(3)), Some(made(3)));
        assert_eq!(ahead.take(Hash::from_u64_word(3)), None, "taken once");
        // One that was taken still counts until its turn, so the record never holds more than the bound
        for n in 4..=9u8 {
            ahead.keep(Hash::from_u64_word(n as u64), made(n), 2);
            assert!(ahead.made.len() <= 2 && ahead.order.len() <= 2);
        }
        assert_eq!(ahead.take(Hash::from_u64_word(8)), Some(made(8)));
        assert_eq!(ahead.take(Hash::from_u64_word(9)), Some(made(9)));
    }

    /// Rewards paid to shielded addresses go into the pool as notes and never into the UTXO set. They
    /// move the tip record with every chain block, and the tree root becomes an anchor only when the
    /// chain crosses the interval (or the mergeset has a shielded transaction).
    #[test]
    fn rewards_enter_the_pool_and_are_anchored_at_intervals() {
        use dahba_shielded::reward::{reward_commitment, template_only_script};
        use kaspa_consensus_core::{
            shielded::REWARD_ANCHOR_INTERVAL,
            subnets::SUBNETWORK_ID_COINBASE,
            tx::{ScriptPublicKey, TransactionOutput, ValidatedTransaction, scriptvec},
        };
        use std::sync::Arc;

        let reward = template_only_script();
        let public = ScriptPublicKey::new(0, scriptvec![1]);
        let coinbase = |payload: u8| {
            let outputs = vec![
                TransactionOutput::new(700, reward.clone()),
                TransactionOutput::new(5, public.clone()),
                TransactionOutput::new(300, reward.clone()),
            ];
            Transaction::new(0, vec![], outputs, 0, SUBNETWORK_ID_COINBASE, 0, vec![payload])
        };
        let chain_block = |blue_score| GhostdagData { blue_score, mergeset_blues: Arc::new(vec![1.into()]), ..Default::default() };
        let mut utxo_set = UtxoCollection::new();

        // The two rewards are not UTXOs: only the public output is, in the diff and in the commitment
        let first = coinbase(1);
        let mut diff = UtxoDiff::default();
        diff.add_transaction(&ValidatedTransaction::new_coinbase(&first), 10).unwrap();
        assert_eq!(diff.add.len(), 1);
        assert_eq!(diff.add.values().next().unwrap().script_public_key, public);
        let mut with_rewards = MuHash::new();
        with_rewards.add_transaction(&ValidatedTransaction::new_coinbase(&first), 10);
        let mut public_only = MuHash::new();
        public_only.add_utxo(diff.add.keys().next().unwrap(), diff.add.values().next().unwrap());
        assert_eq!(with_rewards.finalize(), public_only.finalize());

        // A chain block between two interval marks: the pool holds the rewards and no anchor is added
        let ghostdag_data = chain_block(5);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        ctx.shielded.accept_rewards(&first);
        ctx.seal_shielded(&utxo_set, 10, false);
        let tip = ctx.shielded.tip.clone();
        assert_eq!(tip.pool_balance, 1000);
        assert_eq!(ctx.mergeset_diff.add.len(), 1, "the tip record alone");
        assert!(ctx.mergeset_diff.add.contains_key(&tip.outpoint()));
        utxo_set.extend(ctx.mergeset_diff.add.clone());

        // The tree holds the notes any node or wallet derives from the coinbase transaction, in order
        let mut expected = decode_tip(&ShieldedTip::default());
        for (index, value) in [(0, 700), (2, 300)] {
            assert!(expected.add_reward(value, &reward_commitment(first.id(), index, reward.script(), value).unwrap()));
        }
        assert_eq!(decode_tip(&tip).root(), expected.root());

        // The chain block that reaches the interval mark anchors everything paid so far
        let ghostdag_data = chain_block(REWARD_ANCHOR_INTERVAL);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.shielded.accept_rewards(&coinbase(2));
        ctx.seal_shielded(&utxo_set, 20, false);
        let anchored = ctx.shielded.tip.clone();
        assert_eq!(anchored.pool_balance, 2000);
        assert!(ctx.mergeset_diff.remove.contains_key(&tip.outpoint()), "the old tip record goes");
        assert_eq!(ctx.mergeset_diff.add.len(), 2, "a new tip record and an anchor");
        assert!(ctx.mergeset_diff.add.contains_key(&anchor_outpoint(&decode_tip(&anchored).root())));

        // So does one whose mergeset has a shielded transaction, wherever it is
        let ghostdag_data = chain_block(7);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.shielded.accept_rewards(&coinbase(3));
        assert!(ctx.shielded.accept(&shielded_tx(-7), &utxo_set));
        ctx.seal_shielded(&utxo_set, 30, false);
        assert_eq!(ctx.shielded.tip.pool_balance, 2007);
        assert!(ctx.mergeset_diff.add.contains_key(&anchor_outpoint(&decode_tip(&ctx.shielded.tip).root())));

        // A coinbase transaction that pays no shielded reward leaves the pool alone, mark or no mark
        let ghostdag_data = chain_block(2 * REWARD_ANCHOR_INTERVAL);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.shielded.accept_rewards(&Transaction::new(
            0,
            vec![],
            vec![TransactionOutput::new(5, public.clone())],
            0,
            SUBNETWORK_ID_COINBASE,
            0,
            vec![],
        ));
        ctx.seal_shielded(&utxo_set, 40, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        assert_eq!(ctx.shielded.tip, tip);

        // Where chain blocks go without paying into the pool (rewards that are added up enter it at
        // the block after a payout and at no other), the block that reaches the mark anchors the
        // root as it stands, which no block has anchored: what the pool holds can be spent
        let root = anchor_outpoint(&decode_tip(&tip).root());
        assert!(!utxo_set.contains_key(&root));
        let ghostdag_data = chain_block(2 * REWARD_ANCHOR_INTERVAL);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.seal_shielded(&utxo_set, 40, true);
        assert!(ctx.mergeset_diff.remove.is_empty() && ctx.mergeset_diff.add.len() == 1 && ctx.mergeset_diff.add.contains_key(&root));
        assert_eq!(ctx.shielded.tip, tip, "the pool itself is as it was");
        let mut by_hand = MuHash::new();
        by_hand.add_utxo(&root, &marker_entry(40));
        assert_eq!(ctx.multiset_hash.finalize(), by_hand.finalize(), "the anchor is in the commitment");
        // A block that does not reach a mark leaves it to the one that does
        let ghostdag_data = chain_block(2 * REWARD_ANCHOR_INTERVAL - 1);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.seal_shielded(&utxo_set, 39, true);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        // A root that is an anchor already is not made one again at the next mark
        utxo_set.insert(root, marker_entry(40));
        let ghostdag_data = chain_block(3 * REWARD_ANCHOR_INTERVAL);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.seal_shielded(&utxo_set, 50, true);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        // And a pool nothing has entered yet has no root to anchor
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        ctx.seal_shielded(&UtxoCollection::new(), 50, true);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        // A block that reaches the mark and pays into the pool anchors the new root, as it did
        let ghostdag_data = chain_block(3 * REWARD_ANCHOR_INTERVAL);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), tip.clone());
        ctx.shielded.accept_rewards(&coinbase(4));
        ctx.seal_shielded(&utxo_set, 50, true);
        assert_eq!(ctx.mergeset_diff.add.len(), 2, "a new tip record and its anchor, and no other");
        assert!(ctx.mergeset_diff.add.contains_key(&anchor_outpoint(&decode_tip(&ctx.shielded.tip).root())));
    }

    /// A transaction that carries a list of bundles, as the pools see it: for each, the pool, the
    /// value balance and what the two note commitments are filled with
    fn pools_tx(bundles: &[(Hash, i64, u8)]) -> Transaction {
        use kaspa_consensus_core::{
            shielded::{ACTION_SIZE, HEADER_SIZE},
            subnets::SUBNETWORK_ID_SHIELDED_POOLS,
        };
        let mut payload = vec![bundles.len() as u8];
        for &(pool, value_balance, commitments) in bundles {
            let mut bundle = vec![0; payload_size(2)];
            bundle[0] = 2;
            bundle[2..10].copy_from_slice(&value_balance.to_le_bytes());
            for action in 0..2 {
                // The first byte of a commitment; the rest stays zero, so it is a field element
                bundle[HEADER_SIZE + action * ACTION_SIZE + 32] = commitments + action as u8;
            }
            payload.extend_from_slice(&pool.as_bytes());
            payload.extend_from_slice(&bundle);
        }
        Transaction::new(1, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED_POOLS, 0, payload)
    }

    /// What a chain block does to a UTXO set: its diff, applied
    fn apply(utxo_set: &mut UtxoCollection, diff: &UtxoDiff) {
        for outpoint in diff.remove.keys() {
            assert!(utxo_set.remove(outpoint).is_some(), "a removed entry was there");
        }
        utxo_set.extend(diff.add.clone());
    }

    /// The balance and tree root of a token pool as a UTXO set says them
    fn token_state(pool: Hash, utxo_set: &UtxoCollection) -> Option<(u64, [u8; 32])> {
        token_tip_outpoint(pool, utxo_set)?;
        let token = TokenPool::read(pool, utxo_set);
        Some((token.head.to_tip().pool_balance, token.head.root()))
    }

    #[test]
    fn a_token_pool_lives_in_the_utxo_set_under_its_name() {
        let ghostdag_data = GhostdagData::default();
        let (token, other) = (Hash::from_bytes([5; 32]), Hash::from_bytes([9; 32]));
        let mut utxo_set = UtxoCollection::new();
        assert_eq!(token_state(token, &utxo_set), None);

        // Seven of the token go into its pool: a tip record, the four parts of its pointer, an anchor.
        // The coin's pool is not touched, and the UTXO set gains no coins.
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, -7, 1)]), &utxo_set));
        ctx.seal_shielded(&utxo_set, 10, false);
        assert!(ctx.shielded.tip.is_empty(), "the coin's pool stays as it was");
        assert_eq!((ctx.mergeset_diff.add.len(), ctx.mergeset_diff.remove.len()), (1 + TOKEN_POINTER_PARTS + 1, 0));
        assert!(ctx.mergeset_diff.add.values().all(|entry| entry.amount == 0));
        apply(&mut utxo_set, &ctx.mergeset_diff);
        let (balance, root) = token_state(token, &utxo_set).unwrap();
        assert_eq!(balance, 7);
        assert!(utxo_set.contains_key(&pool_anchor_outpoint(token, &root)));
        assert!(!utxo_set.contains_key(&anchor_outpoint(&root)), "a token's root is no anchor of the coin's pool");
        assert!(!utxo_set.contains_key(&pool_anchor_outpoint(other, &root)), "nor of another token's");
        assert_eq!(token_state(other, &utxo_set), None);
        let first_commitment = ctx.multiset_hash.finalize();

        // Three come out again: the old tip record goes, the pointer follows the new one, the old
        // anchor stays (a note may still be spent from it) and the new root is one too
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), ctx.multiset_hash.clone(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 3, 3)]), &utxo_set));
        ctx.seal_shielded(&utxo_set, 20, false);
        assert_eq!(ctx.mergeset_diff.remove.len(), 1 + TOKEN_POINTER_PARTS, "the old tip record and the old pointer");
        assert_eq!(ctx.mergeset_diff.add.len(), 1 + TOKEN_POINTER_PARTS + 1);
        apply(&mut utxo_set, &ctx.mergeset_diff);
        assert_eq!(utxo_set.len(), 1 + TOKEN_POINTER_PARTS + 2, "one tip record, one pointer, two anchors");
        let (balance, new_root) = token_state(token, &utxo_set).unwrap();
        assert_eq!(balance, 4);
        assert_ne!(new_root, root);
        assert!(utxo_set.contains_key(&pool_anchor_outpoint(token, &root)));
        assert!(utxo_set.contains_key(&pool_anchor_outpoint(token, &new_root)));
        assert_ne!(ctx.multiset_hash.finalize(), first_commitment, "the header commits to the pool through the UTXO set");

        // A pool never pays out more than it took in, whatever the proofs say. A refused bundle
        // leaves no trace.
        let sealed = ctx.multiset_hash.finalize();
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), ctx.multiset_hash.clone(), ShieldedTip::default());
        assert!(!ctx.shielded.accept(&pools_tx(&[(token, 5, 5)]), &utxo_set));
        assert!(!ctx.shielded.accept(&pools_tx(&[(other, 1, 5)]), &utxo_set), "a pool nothing was paid into holds nothing");
        ctx.seal_shielded(&utxo_set, 30, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        assert_eq!(ctx.multiset_hash.finalize(), sealed);

        // Several transactions of one mergeset go through the pool in order, and it is sealed once
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), ctx.multiset_hash.clone(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 4, 5)]), &utxo_set), "all the pool holds");
        assert!(!ctx.shielded.accept(&pools_tx(&[(token, 1, 7)]), &utxo_set), "it is empty now");
        assert!(ctx.shielded.accept(&pools_tx(&[(token, -2, 9)]), &utxo_set));
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 1, 11)]), &utxo_set), "and holds two again");
        ctx.seal_shielded(&utxo_set, 40, false);
        apply(&mut utxo_set, &ctx.mergeset_diff);
        assert_eq!(token_state(token, &utxo_set).unwrap().0, 1);
        assert_eq!(utxo_set.len(), 1 + TOKEN_POINTER_PARTS + 3, "one more anchor: the root the mergeset ends on");
    }

    /// The pool of a token is opened by the first bundle that pays into it. Before that it takes
    /// nothing, not even a note of no value; after that it stays open, also when it holds nothing.
    #[test]
    fn a_token_pool_is_opened_by_paying_into_it() {
        let ghostdag_data = GhostdagData::default();
        let token = Hash::from_bytes([5; 32]);
        let mut utxo_set = UtxoCollection::new();

        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(!ctx.shielded.accept(&pools_tx(&[(token, 0, 1)]), &utxo_set), "nothing was paid into it");
        assert!(!ctx.shielded.accept(&pools_tx(&[(token, 1, 1)]), &utxo_set));
        assert!(!ctx.shielded.accept(&pools_tx(&[(COIN_POOL, -5, 1), (token, 0, 3)]), &utxo_set), "paying coins does not open it");
        ctx.seal_shielded(&utxo_set, 10, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.shielded.tip.is_empty(), "no record of the name is left behind");
        // The coin's own pool was open from the first block
        assert!(ctx.shielded.accept(&pools_tx(&[(COIN_POOL, 0, 1)]), &utxo_set));

        // One of the token is paid in. The pool is open to the transactions after it in the same
        // mergeset, and to every block after, also once it holds nothing again
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, -1, 1)]), &utxo_set));
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 0, 3)]), &utxo_set));
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 1, 5)]), &utxo_set));
        ctx.seal_shielded(&utxo_set, 10, false);
        apply(&mut utxo_set, &ctx.mergeset_diff);
        assert_eq!(token_state(token, &utxo_set).unwrap().0, 0);
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 0, 7)]), &utxo_set), "empty, and open");
    }

    /// A transaction's bundles go through together or not at all, and each pool keeps its own count
    #[test]
    fn the_bundles_of_a_transaction_stand_or_fall_together() {
        let ghostdag_data = GhostdagData::default();
        let (token, other) = (Hash::from_bytes([5; 32]), Hash::from_bytes([9; 32]));
        let mut utxo_set = UtxoCollection::new();

        // Coins and two tokens enter their pools in one transaction
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(COIN_POOL, -100, 1), (token, -7, 3), (other, -9, 5)]), &utxo_set));
        ctx.seal_shielded(&utxo_set, 10, false);
        apply(&mut utxo_set, &ctx.mergeset_diff);
        let coin_tip = ctx.shielded.tip.clone();
        assert_eq!(coin_tip.pool_balance, 100);
        assert_eq!(utxo_set.get(&coin_tip.outpoint()).unwrap().amount, 100, "the coin's tip record counts coins");
        assert_eq!((token_state(token, &utxo_set).unwrap().0, token_state(other, &utxo_set).unwrap().0), (7, 9));
        assert!(utxo_set.contains_key(&anchor_outpoint(&decode_tip(&coin_tip).root())), "the coin's pool took a bundle");
        // The pools are told apart by name alone, so what one holds is of no use in another
        let roots = [decode_tip(&coin_tip).root(), token_state(token, &utxo_set).unwrap().1, token_state(other, &utxo_set).unwrap().1];
        assert!(!utxo_set.contains_key(&pool_anchor_outpoint(token, &roots[0])));
        assert!(!utxo_set.contains_key(&pool_anchor_outpoint(token, &roots[2])));
        assert!(!utxo_set.contains_key(&anchor_outpoint(&roots[1])));

        // The last bundle asks for more than its pool holds: no pool moves, the first two included
        let before = utxo_set.clone();
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), coin_tip.clone());
        assert!(!ctx.shielded.accept(&pools_tx(&[(COIN_POOL, 50, 7), (token, 7, 9), (other, 10, 11)]), &utxo_set));
        assert!(!ctx.shielded.accept(&pools_tx(&[(COIN_POOL, 101, 7), (token, 1, 9)]), &utxo_set), "the first one does");
        ctx.seal_shielded(&utxo_set, 20, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty());
        assert_eq!(ctx.shielded.tip, coin_tip);
        assert_eq!(utxo_set, before);

        // A token cannot be taken out as coins, nor one token as another: the counts are apart
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), coin_tip.clone());
        assert!(!ctx.shielded.accept(&pools_tx(&[(token, 8, 7)]), &utxo_set), "the other token's nine do not help");
        assert!(ctx.shielded.accept(&pools_tx(&[(token, 7, 7)]), &utxo_set));
        assert!(ctx.shielded.accept(&pools_tx(&[(COIN_POOL, 100, 9)]), &utxo_set));
        assert!(!ctx.shielded.accept(&pools_tx(&[(COIN_POOL, 1, 11)]), &utxo_set), "the tokens in their pools are no coins");
        // A transaction that moves only tokens leaves the coin's pool alone
        ctx.seal_shielded(&utxo_set, 20, false);
        apply(&mut utxo_set, &ctx.mergeset_diff);
        assert_eq!((ctx.shielded.tip.pool_balance, token_state(token, &utxo_set).unwrap().0), (0, 0));
        assert_eq!(token_state(other, &utxo_set).unwrap().0, 9);

        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ctx.shielded.tip.clone());
        assert!(ctx.shielded.accept(&pools_tx(&[(other, -1, 13)]), &utxo_set));
        let coin_tip = ctx.shielded.tip.clone();
        ctx.seal_shielded(&utxo_set, 30, false);
        assert_eq!(ctx.shielded.tip, coin_tip);
        assert!(ctx.mergeset_diff.add.keys().chain(ctx.mergeset_diff.remove.keys()).all(|outpoint| *outpoint != coin_tip.outpoint()));
    }

    /// Two chain blocks on the same parent, with the same DAA score, each move a token pool in its
    /// own way. A node that goes from one to the other works the change out with the UTXO diff
    /// algebra, which knows an entry by its outpoint and DAA score: the pool it ends up with must be
    /// that of the block it went to, record for record.
    #[test]
    fn a_reorg_carries_a_token_pool_over() {
        let ghostdag_data = GhostdagData::default();
        let (token, other) = (Hash::from_bytes([5; 32]), Hash::from_bytes([9; 32]));

        // The common past: the pool holds ten
        let mut past = UtxoCollection::new();
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&pools_tx(&[(token, -10, 1)]), &past));
        ctx.seal_shielded(&past, 10, false);
        apply(&mut past, &ctx.mergeset_diff);
        let past_commitment = ctx.multiset_hash.clone();

        // Each branch is a block on that past with the DAA score 20
        let branch = |txs: &[Transaction]| {
            let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), past_commitment.clone(), ShieldedTip::default());
            for tx in txs {
                assert!(ctx.shielded.accept(tx, &past));
            }
            ctx.seal_shielded(&past, 20, false);
            let mut utxo_set = past.clone();
            apply(&mut utxo_set, &ctx.mergeset_diff);
            (ctx.mergeset_diff, utxo_set, ctx.multiset_hash.finalize())
        };
        let branches = [
            // The same amount by other notes; another amount; two transactions; another token besides;
            // and a block that leaves the pool alone
            branch(&[pools_tx(&[(token, 4, 3)])]),
            branch(&[pools_tx(&[(token, 4, 5)])]),
            branch(&[pools_tx(&[(token, -1, 3)])]),
            branch(&[pools_tx(&[(token, 4, 3)]), pools_tx(&[(token, 6, 7)])]),
            branch(&[pools_tx(&[(token, 4, 3)]), pools_tx(&[(other, -2, 7)])]),
            branch(&[]),
        ];
        let expected = [Some(6), Some(6), Some(11), Some(0), Some(6), Some(10)];
        for ((_, utxo_set, _), expected) in branches.iter().zip(expected) {
            assert_eq!(token_state(token, utxo_set).map(|(balance, _)| balance), expected);
        }
        // Different notes make different pools, also where the balance is the same
        assert_ne!(token_state(token, &branches[0].1), token_state(token, &branches[1].1));
        assert_ne!(branches[0].2, branches[1].2);

        for (from, (from_diff, from_set, _)) in branches.iter().enumerate() {
            for (to, (to_diff, to_set, _)) in branches.iter().enumerate() {
                // As the virtual processor does it: back down one branch and up the other, as one diff
                let mut change = UtxoDiff::default();
                change.with_diff_in_place(&from_diff.as_reversed()).unwrap();
                change.with_diff_in_place(to_diff).unwrap();
                let mut utxo_set = from_set.clone();
                apply(&mut utxo_set, &change);
                assert_eq!(&utxo_set, to_set, "from branch {from} to branch {to}");
                // And as a difference between the two, which is how a node stores a block off the chain
                let difference = from_diff.diff_from(to_diff).unwrap();
                let mut utxo_set = from_set.clone();
                apply(&mut utxo_set, &difference);
                assert_eq!(&utxo_set, to_set, "from branch {from} to branch {to}, by difference");
            }
        }
    }

    #[test]
    fn a_mergeset_seals_only_if_it_moved_the_pool() {
        let ghostdag_data = GhostdagData::default();
        let untouched_hash = MuHash::new().finalize();
        let mut utxo_set = UtxoCollection::new();

        // The pool is empty and the only shielded transaction tries to take coins out of it
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&Transaction::new(0, vec![], vec![], 0, Default::default(), 0, vec![]), &utxo_set));
        assert!(!ctx.shielded.accept(&shielded_tx(5), &utxo_set));
        ctx.seal_shielded(&utxo_set, 10, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty(), "no record is written");
        assert!(ctx.shielded.tip.is_empty());
        assert_eq!(ctx.multiset_hash.finalize(), untouched_hash);

        // Seven coins go in: the first tip record and the first anchor
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), MuHash::new(), ShieldedTip::default());
        assert!(ctx.shielded.accept(&shielded_tx(-7), &utxo_set));
        ctx.seal_shielded(&utxo_set, 10, false);
        let tip = ctx.shielded.tip.clone();
        assert_eq!(tip.pool_balance, 7);
        assert_eq!(ctx.mergeset_diff.add.len(), 2);
        assert!(ctx.mergeset_diff.add.contains_key(&tip.outpoint()));
        assert!(ctx.mergeset_diff.add.contains_key(&anchor_outpoint(&decode_tip(&tip).root())));
        assert!(ctx.mergeset_diff.remove.is_empty());
        utxo_set.extend(ctx.mergeset_diff.add.clone());
        let sealed_hash = ctx.multiset_hash.finalize();

        // On top of that, a mergeset whose only shielded transaction is refused (it takes out more than
        // the pool holds) leaves the tip record and the anchor exactly as they are
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), ctx.multiset_hash.clone(), tip.clone());
        assert!(!ctx.shielded.accept(&shielded_tx(8), &utxo_set));
        ctx.seal_shielded(&utxo_set, 20, false);
        assert!(ctx.mergeset_diff.add.is_empty() && ctx.mergeset_diff.remove.is_empty(), "no record is touched");
        assert_eq!(ctx.shielded.tip, tip);
        assert_eq!(ctx.multiset_hash.finalize(), sealed_hash);

        // A refused transaction next to an accepted one: the pool moves by the accepted one alone
        let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), ctx.multiset_hash.clone(), tip.clone());
        assert!(!ctx.shielded.accept(&shielded_tx(8), &utxo_set));
        assert!(ctx.shielded.accept(&shielded_tx(3), &utxo_set));
        ctx.seal_shielded(&utxo_set, 30, false);
        assert_eq!(ctx.shielded.tip.pool_balance, 4);
        assert_eq!(ctx.mergeset_diff.remove.len(), 1, "the old tip record goes");
        assert!(ctx.mergeset_diff.remove.contains_key(&tip.outpoint()));
        assert_eq!(ctx.mergeset_diff.add.len(), 2, "a new tip record and a new anchor come");
    }

    /// One chain block of the rewards owed, by hand: the blocks it merges with what each earned,
    /// and what it leaves behind
    struct OwedStep {
        blue_score: u64,
        /// The selected parent first
        blues: Vec<(u64, u64, u8)>,
        reds: Vec<(u64, u64, u8)>,
        /// Of the blocks above, by place among blues and then reds, those outside the DAA window
        non_daa: Vec<usize>,
        /// How many scripts the list holds before it pays some
        list_holds: usize,
    }

    impl OwedStep {
        /// Works the step out on `utxo_set` and says what the block's coinbase must pay and what
        /// the record holds after it
        fn run(self, utxo_set: &mut UtxoCollection, commitment: &mut MuHash) -> (Vec<(ScriptPublicKey, u64)>, OwedRewards) {
            use kaspa_consensus_core::coinbase::BlockRewardData;
            use std::sync::Arc;

            let hash_of = |place: usize| Hash::from_u64_word(self.blue_score * 1_000 + place as u64 + 1);
            let blues: Vec<Hash> = (0..self.blues.len()).map(hash_of).collect();
            let reds: Vec<Hash> = (self.blues.len()..self.blues.len() + self.reds.len()).map(hash_of).collect();
            let non_daa: BlockHashSet = self.non_daa.iter().map(|place| hash_of(*place)).collect();
            let ghostdag_data = GhostdagData {
                blue_score: self.blue_score,
                selected_parent: blues[0],
                mergeset_blues: Arc::new(blues.clone()),
                mergeset_reds: Arc::new(reds.clone()),
                ..Default::default()
            };
            let mut ctx = UtxoProcessingContext::new((&ghostdag_data).into(), commitment.clone(), ShieldedTip::default());
            for (hash, (subsidy, fees, miner)) in blues.iter().chain(reds.iter()).zip(self.blues.iter().chain(self.reds.iter())) {
                ctx.mergeset_rewards.insert(*hash, BlockRewardData::new(*subsidy, *fees, miner_script(*miner)));
            }
            ctx.seal_owed_rewards(&*utxo_set, self.blue_score * 10, &non_daa, self.list_holds, REWARD_PAYOUT_INTERVAL);
            apply(utxo_set, &ctx.mergeset_diff);
            *commitment = ctx.multiset_hash.clone();

            let outpoint = owed_rewards_outpoint(&*utxo_set).expect("a chain that added up a reward has the record");
            let owed = OwedRewards::from_utxo(&outpoint, &utxo_set[&outpoint]).expect("the pointer names the record");
            (ctx.reward_payout.expect("a block under the rule is told what its coinbase pays"), owed)
        }
    }

    /// The interval the steps below are worked out with
    const REWARD_PAYOUT_INTERVAL: u64 = 1_000;

    fn miner_script(miner: u8) -> ScriptPublicKey {
        ScriptPublicKey::from_vec(0, vec![miner; 34])
    }

    /// The commitment of a UTXO set worked out from nothing but its entries
    fn commitment_of(utxo_set: &UtxoCollection) -> Hash {
        let mut commitment = MuHash::new();
        for (outpoint, entry) in utxo_set.iter() {
            commitment.add_utxo(outpoint, entry);
        }
        commitment.finalize()
    }

    /// Block rewards are added to the list by miner, the reward of red blocks waits one block for the
    /// name of the miner who merged them, and the list is paid whole where the blue score passes a
    /// multiple of the interval. Nothing is paid twice and nothing is lost on the way.
    #[test]
    fn rewards_owed_are_listed_by_miner_and_paid_whole_at_set_blocks() {
        let (mut utxo_set, mut commitment) = (UtxoCollection::new(), MuHash::new());
        let (a, b, c) = (miner_script(1), miner_script(2), miner_script(3));
        let k = kaspa_consensus_core::shielded::REWARD_SCRIPTS_AT_MOST;
        assert!(owed_rewards_outpoint(&utxo_set).is_none());

        // The first block under the rule: no record yet. Its coinbase pays nothing, and what its two
        // blue blocks earned is on the list in the order they came.
        let step = OwedStep { blue_score: 2, blues: vec![(100, 0, 1), (50, 0, 2)], reds: vec![], non_daa: vec![], list_holds: k };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty());
        assert_eq!((owed.unassigned, owed.owed.clone()), (0, vec![(a.clone(), 100), (b.clone(), 50)]));
        assert_eq!(utxo_set.len(), 1 + TOKEN_POINTER_PARTS, "the record and the parts of its pointer");
        assert!(utxo_set.values().all(|entry| entry.amount == 0), "a record is no coin");
        assert_eq!(commitment.finalize(), commitment_of(&utxo_set));

        // A block that merges two red blocks, one of them outside the DAA window: fees and all of the
        // one, the fees alone of the other, held with no name on them. The block is its own miner's
        // business: nothing here reads who mined it.
        let step =
            OwedStep { blue_score: 3, blues: vec![(100, 3, 3)], reds: vec![(70, 2, 9), (60, 1, 9)], non_daa: vec![2], list_holds: k };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty());
        assert_eq!((owed.unassigned, owed.owed.clone()), (73, vec![(a.clone(), 100), (b.clone(), 50), (c.clone(), 103)]));
        assert_eq!(utxo_set.len(), 1 + TOKEN_POINTER_PARTS, "the record before it is gone");
        assert_eq!(commitment.finalize(), commitment_of(&utxo_set));

        // The next block has that block as its selected parent and so knows its miner: the held
        // amount goes on the list under that name, then the block's own blue blocks. A blue block
        // outside the DAA window earns nothing, as before the rule.
        let step = OwedStep { blue_score: 5, blues: vec![(100, 0, 1), (40, 5, 2)], reds: vec![], non_daa: vec![1], list_holds: k };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty());
        assert_eq!((owed.unassigned, owed.owed.clone()), (0, vec![(a.clone(), 273), (b.clone(), 50), (c.clone(), 103)]));
        let listed = owed.total();
        assert_eq!(listed, 100 + 50 + 103 + 73 + 100);

        // A block that earned nothing changes nothing: the same record, not a new one like it
        let step = OwedStep { blue_score: 6, blues: vec![(0, 0, 3)], reds: vec![], non_daa: vec![], list_holds: k };
        let before = utxo_set.clone();
        let (payout, _) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty());
        assert_eq!(utxo_set, before);

        // The block before a multiple of the interval pays nothing yet, with a red reward waiting
        let step = OwedStep {
            blue_score: REWARD_PAYOUT_INTERVAL - 1,
            blues: vec![(10, 0, 2)],
            reds: vec![(7, 0, 9)],
            non_daa: vec![],
            list_holds: k,
        };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty());
        assert_eq!((owed.unassigned, owed.owed.clone()), (7, vec![(a.clone(), 273), (b.clone(), 60), (c.clone(), 103)]));

        // The block that passes the multiple pays the list whole, the waiting amount with it under
        // its selected parent's miner, one output a miner, and starts the list again with what its
        // own blocks earned
        let step = OwedStep {
            blue_score: REWARD_PAYOUT_INTERVAL + 1,
            blues: vec![(100, 0, 3), (100, 0, 3)],
            reds: vec![(30, 0, 9)],
            non_daa: vec![],
            list_holds: k,
        };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert_eq!(payout, vec![(a.clone(), 273), (b.clone(), 60), (c.clone(), 110)]);
        assert_eq!((owed.unassigned, owed.owed.clone()), (30, vec![(c.clone(), 200)]));
        assert_eq!(utxo_set.len(), 1 + TOKEN_POINTER_PARTS);
        assert_eq!(commitment.finalize(), commitment_of(&utxo_set));

        // A list that has as many miners on it as the rule lets it hold pays those owed the least at
        // once, wherever the blue score stands, and keeps the half owed the most (here one of three)
        let step = OwedStep {
            blue_score: REWARD_PAYOUT_INTERVAL + 2,
            blues: vec![(100, 0, 1)],
            reds: vec![],
            non_daa: vec![],
            list_holds: 3,
        };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(
            payout.is_empty(),
            "two miners on the list with the waiting amount, which goes to this block's selected parent: not full"
        );
        assert_eq!((owed.unassigned, owed.owed.clone()), (0, vec![(c.clone(), 200), (a.clone(), 130)]));
        let step = OwedStep {
            blue_score: REWARD_PAYOUT_INTERVAL + 3,
            blues: vec![(100, 0, 2)],
            reds: vec![],
            non_daa: vec![],
            list_holds: 3,
        };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert!(payout.is_empty(), "two miners: not full");
        assert_eq!(owed.owed.len(), 3);
        let step = OwedStep {
            blue_score: REWARD_PAYOUT_INTERVAL + 4,
            blues: vec![(100, 0, 2)],
            reds: vec![],
            non_daa: vec![],
            list_holds: 3,
        };
        let (payout, owed) = step.run(&mut utxo_set, &mut commitment);
        assert_eq!(payout, vec![(a.clone(), 130), (b.clone(), 100)]);
        assert_eq!((owed.unassigned, owed.owed.clone()), (0, vec![(c.clone(), 200), (b.clone(), 100)]));
        assert_eq!(commitment.finalize(), commitment_of(&utxo_set));
    }
}
