//! The note commitment tree of the selected chain, kept for wallets, and what a wallet is told of
//! it (`kaspa_consensus_core::wallet_skip`).

use super::Consensus;
use crate::model::stores::{
    acceptance_data::AcceptanceDataStoreReader,
    headers::HeaderStoreReader,
    wallet_tree::{DbWalletTreeStore, WalletTreeAddition, WalletTreeBlock},
};
use kaspa_consensus_core::{
    ChainPath,
    api::ConsensusApi,
    errors::consensus::{ConsensusError, ConsensusResult},
    shielded::{REWARD_ANCHOR_INTERVAL, is_shielded_reward, payload_bundles},
    subnets::SUBNETWORK_ID_COINBASE,
    tx::Transaction,
    wallet_book::{
        self, BYTES_AN_ANSWER as BOOK_BYTES_AN_ANSWER, BookAddresses, BookAnswer, BookBlock, BookCoinbase, BookLines, BookNodes, BookQuestion,
        BookReward, CHUNK, ChunkAddresses, KeptReward, KeptRewards, LINES_WITH_ADDRESSES, PART_LEVEL_LEAST, PART_LEVEL_MOST, SHORT_ADDRESS_SIZE, chunk_of, short_address,
    },
    wallet_chain::WalletChainBlock,
    wallet_skip::{
        STILL_BEING_MADE, TREE_DEPTH, TreeNode, WalletSkip, WalletSkipEnd, WalletSkipShort, WalletSkipShortStep, WalletSkipStep, WalletSkipTree,
        encode, encode_short, leave_proofs_out, shorten_payments, waited_for,
    },
};
use kaspa_core::{debug, info};
use kaspa_database::prelude::{StoreError, StoreResultExt};
use kaspa_hashes::Hash;
use rayon::prelude::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// How long one question may spend on bringing the index up to the chain. The node keeps an
/// index it has level by itself (`RpcCoreService::keep_wallet_tree`), so a question finds a few
/// blocks to add at most. One that is further behind than this (the first question a node ever
/// gets, which begins the index, or a node just started) is brought up by the node meanwhile;
/// until it is level, wallets are told so and read block by block.
const FOLLOWS_FOR: Duration = Duration::from_secs(3);

/// How long a question waits for another one to be done with the index. Answers take
/// milliseconds; one that takes longer is bringing the index up, and the wallet is told so.
const WAITS_FOR: Duration = Duration::from_millis(500);

/// How many chain blocks that hold something an answer carries at most
const STEPS_AN_ANSWER: usize = 256;

/// An answer ends after the block that takes its payments past this many bytes: a wallet gets
/// the first of them soon and sees itself get on, and a browser's wallet, which holds still while
/// it reads an answer (two and a half seconds for four megabytes), answers its screens between
const BYTES_AN_ANSWER: usize = 1024 * 1024;

/// The same for an answer in the short form, whose payments are a sixth of the bytes: as many
/// bytes of them, in more blocks. A browser's wallet reads such an answer in half a second.
const STEPS_A_SHORT_ANSWER: usize = 4096;

/// How long one look spends on reading the rewards of blocks the tree has and the book has not
/// (`follow_wallet_book`): a node brought up to date reads those of the whole chain, minutes of
/// work, a little at a time, so that wallets that pass over are answered between
const BOOK_FOLLOWS_FOR: Duration = Duration::from_millis(150);

/// How many chain blocks' rewards are read and kept in one write
const BOOK_BLOCKS_AT_A_TIME: u64 = 512;

/// A book this many chain blocks behind the tree is one that is being made, of the whole chain:
/// the node's log says how far it is, this often
const BOOK_BEING_MADE: u64 = 20_000;
const BOOK_SAYS_EVERY: Duration = Duration::from_secs(10);
/// When the log last said so: `None` once it has said the book is whole
static BOOK_SAID: Mutex<Option<Instant>> = Mutex::new(None);

/// How many chunks the addresses of one answer are of at most: chunks with next to nothing in
/// them, as all are since rewards are added up
/// How long one question counts the addresses of the chunks it does not give
const BOOK_COUNTS_FOR: Duration = Duration::from_millis(100);
/// How long one question for addresses reads chunks, once it has one: other wallets wait for
/// the index meanwhile (`WAITS_FOR`). What is told of a whole chunk is made once and kept
/// (`book_chunk`), so only the first questions a node gets come near this.
const BOOK_ANSWERS_FOR: Duration = Duration::from_millis(100);
const BOOK_CHUNKS_AN_ANSWER: usize = 4096;

const NOT_LEVEL: ConsensusError = ConsensusError::General(STILL_BEING_MADE);
const NOT_THE_CHAINS: ConsensusError = ConsensusError::General("the tree kept for wallets is not the chain's");

fn unreadable(_: StoreError) -> ConsensusError {
    ConsensusError::General("the tree kept for wallets could not be read")
}

/// The leaves a chain block added to the tree, in the tree's order, and whether the block holds
/// something a wallet may read besides rewards into the pool: a transaction that is no coinbase,
/// or a coinbase output that is no such reward
fn leaves_of(block: &WalletChainBlock) -> (bool, Vec<TreeNode>) {
    let mut holds = false;
    let mut leaves = Vec::new();
    for transaction in &block.transactions {
        if transaction.subnetwork_id == SUBNETWORK_ID_COINBASE {
            holds |= transaction.outputs.iter().any(|output| !is_shielded_reward(&output.script_public_key));
            leaves.extend(transaction.outputs.iter().filter_map(|output| output.leaf));
        } else {
            holds = true;
            let bundles = payload_bundles(&transaction.subnetwork_id, &transaction.payload).unwrap_or_default();
            if let Some(bundle) = bundles.iter().find(|bundle| bundle.is_coin()) {
                leaves.extend(bundle.payload.commitments().copied());
            }
        }
    }
    (holds, leaves)
}

/// The rewards a chain block pays, as the book keeps them: for each, which of the block's
/// leaves is its own, counted as [`leaves_of`] orders them. `None` for a block that pays none.
fn rewards_of(block: &WalletChainBlock) -> Option<KeptRewards> {
    let mut leaf = 0u32;
    let mut coinbases = Vec::new();
    for transaction in &block.transactions {
        if transaction.subnetwork_id == SUBNETWORK_ID_COINBASE {
            let mut rewards = Vec::new();
            for (output, paid) in transaction.outputs.iter().enumerate().filter(|(_, paid)| paid.leaf.is_some()) {
                if let (true, Ok(address), Ok(output)) =
                    (is_shielded_reward(&paid.script_public_key), paid.script_public_key.script().try_into(), u32::try_from(output))
                {
                    rewards.push(KeptReward { output, leaf, value: paid.value, address });
                }
                leaf = leaf.saturating_add(1);
            }
            if !rewards.is_empty() {
                coinbases.push((transaction.id, rewards));
            }
        } else {
            let bundles = payload_bundles(&transaction.subnetwork_id, &transaction.payload).unwrap_or_default();
            if let Some(bundle) = bundles.iter().find(|bundle| bundle.is_coin()) {
                leaf = leaf.saturating_add(bundle.payload.commitments().count() as u32);
            }
        }
    }
    (!coinbases.is_empty()).then_some(KeptRewards { timestamp: block.timestamp, daa_score: block.daa_score, coinbases })
}

impl Consensus {
    /// The records of these chain blocks as a wallet reads them (`get_wallet_chain`), in the order
    /// given. They end early where a block's acceptance data is not there, and where the blocks
    /// merged so far pass `limit`: what there is so far is the answer, at least one block.
    pub(crate) fn wallet_chain_records(
        &self,
        added: Vec<Hash>,
        limit: usize,
        leaves_made_at_most: Option<usize>,
    ) -> ConsensusResult<Vec<WalletChainBlock>> {
        use crate::model::stores::wallet_leaves::{WalletLeaves, WalletLeavesStore, WalletLeavesStoreReader};
        use dahba_shielded::reward::reward_commitment;
        use kaspa_consensus_core::wallet_chain::{WalletChainInput, WalletChainOutput, WalletChainTransaction};
        use std::collections::HashMap;

        // The blocks' transactions are read below: the stores have to stay as they are meanwhile.
        // Not while leaves are made, which can take long: nothing of the node waits for a wallet.
        let guard = self.pruning_lock.blocking_read();
        // What each chain block accepted, in the order consensus took it: the selected parent's
        // coinbase first, then the transactions of each merged block in the block's own order
        let mut read: Vec<(Hash, Vec<Transaction>)> = Vec::with_capacity(added.len());
        let mut merged = 0usize;
        for hash in added {
            let Some(acceptance) = self.acceptance_data_store.get(hash).optional().unwrap() else {
                // What is there so far is an answer; with nothing, the one who asked hears why
                if read.is_empty() {
                    return Err(ConsensusError::MissingData(hash));
                }
                break;
            };
            merged = merged.saturating_add(acceptance.len());
            if merged > limit && !read.is_empty() {
                break;
            }
            let mut transactions = Vec::new();
            for block in acceptance.iter().filter(|block| !block.accepted_transactions.is_empty()) {
                let indices = block.accepted_transactions.iter().map(|accepted| accepted.index_within_block).collect();
                transactions.extend(self.get_block_transactions(block.block_hash, Some(indices))?);
            }
            read.push((hash, transactions));
        }

        // The leaf of every block reward, as `accept_rewards` made it when the block was accepted:
        // for each chain block, where its rewards are, in the order they are met here
        let mut rewards: Vec<Vec<(usize, usize)>> = read
            .iter()
            .map(|(_, transactions)| {
                transactions
                    .iter()
                    .enumerate()
                    .filter(|(_, transaction)| transaction.subnetwork_id == SUBNETWORK_ID_COINBASE)
                    .flat_map(|(transaction, coinbase)| {
                        coinbase
                            .outputs
                            .iter()
                            .enumerate()
                            .filter(|(_, output)| is_shielded_reward(&output.script_public_key))
                            .map(move |(output, _)| (transaction, output))
                    })
                    .collect()
            })
            .collect();
        // A leaf is worked out once, the first time its chain block is asked for, and kept. A block
        // without rewards has nothing to keep. A record of another length than the block's rewards
        // is not this block's (it does not happen): the leaves are made again and written over it.
        let mut kept: Vec<Option<Arc<WalletLeaves>>> = read
            .iter()
            .zip(&rewards)
            .map(|((hash, _), rewards)| {
                if rewards.is_empty() {
                    return Some(Default::default());
                }
                self.wallet_leaves_store.get(*hash).optional().unwrap().filter(|kept| kept.len() == rewards.len())
            })
            .collect();
        // Where the one who asks sets a limit to the leaves made (making one takes most of a
        // millisecond), the records end where it would take more
        let mut to_make = 0usize;
        let within = rewards.iter().zip(&kept).position(|(rewards, kept)| {
            if kept.is_none() {
                to_make = to_make.saturating_add(rewards.len());
            }
            leaves_made_at_most.is_some_and(|most| to_make > most)
        });
        if let Some(end) = within.map(|block| block.max(1)) {
            read.truncate(end);
            rewards.truncate(end);
            kept.truncate(end);
        }
        let headers: Vec<_> = read.iter().map(|(hash, _)| self.headers_store.get_compact_header_data(*hash).unwrap()).collect();
        drop(guard);

        // They do not depend on each other: on all cores
        let missing: Vec<(usize, usize, usize)> = rewards
            .iter()
            .enumerate()
            .filter(|(block, _)| kept[*block].is_none())
            .flat_map(|(block, rewards)| rewards.iter().map(move |&(transaction, output)| (block, transaction, output)))
            .collect();
        let mut made = missing
            .par_iter()
            .map(|&(block, transaction, output)| {
                let coinbase = &read[block].1[transaction];
                let paid = &coinbase.outputs[output];
                reward_commitment(coinbase.id(), output as u32, paid.script_public_key.script(), paid.value)
            })
            .collect::<Vec<Option<[u8; 32]>>>()
            .into_iter();
        // Written while the pruning lock is held, and only for a block that is still there: a record
        // cannot be left behind for a block that pruning has removed meanwhile
        let guard = self.pruning_lock.blocking_read();
        for (block, kept) in kept.iter_mut().enumerate().filter(|(_, kept)| kept.is_none()) {
            let leaves: Arc<WalletLeaves> = Arc::new(made.by_ref().take(rewards[block].len()).collect());
            if self.acceptance_data_store.get(read[block].0).optional().unwrap().is_some() {
                self.wallet_leaves_store.insert(read[block].0, leaves.clone()).unwrap();
            }
            *kept = Some(leaves);
        }
        drop(guard);
        let leaves: HashMap<(usize, usize, usize), Option<[u8; 32]>> = rewards
            .iter()
            .zip(&kept)
            .enumerate()
            .flat_map(|(block, (rewards, kept))| {
                let kept = kept.as_ref().expect("every block's leaves were read or made above");
                rewards.iter().zip(kept.iter()).map(move |(&(transaction, output), leaf)| ((block, transaction, output), *leaf))
            })
            .collect();

        let blocks: Vec<WalletChainBlock> = read
            .iter()
            .enumerate()
            .map(|(block, (hash, transactions))| {
                let header = &headers[block];
                WalletChainBlock {
                    hash: *hash,
                    blue_score: header.blue_score,
                    daa_score: header.daa_score,
                    timestamp: header.timestamp,
                    transactions: transactions
                        .iter()
                        .enumerate()
                        .map(|(index, transaction)| {
                            let coinbase = transaction.subnetwork_id == SUBNETWORK_ID_COINBASE;
                            WalletChainTransaction {
                                id: transaction.id(),
                                subnetwork_id: transaction.subnetwork_id,
                                inputs: transaction
                                    .inputs
                                    .iter()
                                    .map(|input| WalletChainInput {
                                        previous_outpoint: input.previous_outpoint,
                                        signature_script: input.signature_script.clone(),
                                    })
                                    .collect(),
                                outputs: transaction
                                    .outputs
                                    .iter()
                                    .enumerate()
                                    .map(|(output, paid)| WalletChainOutput {
                                        value: paid.value,
                                        script_public_key: paid.script_public_key.clone(),
                                        covenant: paid.covenant,
                                        leaf: leaves.get(&(block, index, output)).copied().flatten(),
                                    })
                                    .collect(),
                                payload: if coinbase { Vec::new() } else { transaction.payload.clone() },
                            }
                        })
                        .collect(),
                }
            })
            .collect();
        Ok(blocks)
    }

    /// Brings the tree kept for wallets up to the chain, for as long as `until` allows. Returns
    /// whether it is level with the chain now.
    fn follow_wallet_tree(&self, store: &DbWalletTreeStore, until: Instant) -> ConsensusResult<bool> {
        let limit = (self.config.mergeset_size_limit() as usize).saturating_mul(10);
        let first = self.config.genesis.hash;
        loop {
            let tip = match store.tip().map_err(unreadable)? {
                Some(tip) => tip,
                None => {
                    store.begin(first, 0).map_err(unreadable)?;
                    0
                }
            };
            let newest = store.block(tip).map_err(unreadable)?.ok_or(NOT_THE_CHAINS)?;
            let ChainPath { added, removed } = match self.get_virtual_chain_from_block(newest.hash, Some(limit)) {
                Ok(path) => path,
                // The newest block it has is one this node no longer knows: made anew
                Err(_) if tip > 0 => {
                    store.begin(first, 0).map_err(unreadable)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !removed.is_empty() {
                // The chain moved off the newest blocks it has: the first of them in chain order
                // is the last of `removed`, and the block before that one is still on the chain
                let back = tip.checked_sub(removed.len() as u64);
                let lowest = removed.last().and_then(|hash| store.number_of(*hash).map_err(unreadable).transpose()).transpose()?;
                match (back, lowest) {
                    (Some(back), Some(lowest)) if lowest == back + 1 => store.go_back_to(back).map_err(unreadable)?,
                    _ => {
                        store.begin(first, 0).map_err(unreadable)?;
                        continue;
                    }
                }
            }
            if added.is_empty() {
                return Ok(true);
            }
            let records = self.wallet_chain_records(added, limit, None)?;
            if records.is_empty() {
                return Err(NOT_LEVEL);
            }
            let additions: Vec<WalletTreeAddition> = records
                .par_iter()
                .map(|block| {
                    let (holds, leaves) = leaves_of(block);
                    (block.hash, block.blue_score, holds, leaves)
                })
                .collect();
            let before = store.tip().map_err(unreadable)?.ok_or(NOT_THE_CHAINS)?;
            store.add(&additions).map_err(unreadable)?;
            // The rewards of these blocks go with them where those of every block before are
            // kept; where the book is behind, it reads them when it gets here (`follow_wallet_book`)
            if store.rewards_tip().map_err(unreadable)? == Some(before) {
                let rewards: Vec<(u64, Vec<u8>)> =
                    (before + 1..).zip(&records).filter_map(|(number, block)| Some((number, rewards_of(block)?.encode()))).collect();
                store.add_rewards(before + records.len() as u64, &rewards).map_err(unreadable)?;
            }
            if Instant::now() >= until {
                return Ok(false);
            }
        }
    }

    /// Whether the tree kept for wallets is, at its newest block, the tree consensus has there:
    /// as many leaves, and the same newest leaf. True where consensus cannot say for that block
    /// (the chain has moved on from it meanwhile).
    fn wallet_tree_is_the_chains(&self, store: &DbWalletTreeStore, newest: &WalletTreeBlock) -> ConsensusResult<bool> {
        let Ok((_, tip)) = self.get_shielded_tip(Some(newest.hash)) else { return Ok(true) };
        if tip.frontier.is_empty() {
            return Ok(newest.size == 0);
        }
        let (Some(position), Some(leaf)) = (tip.frontier.get(..8), tip.frontier.get(8..40)) else { return Ok(false) };
        let position = u64::from_le_bytes(position.try_into().expect("eight bytes"));
        if position.checked_add(1) != Some(newest.size) {
            return Ok(false);
        }
        Ok(store.nodes(&[(0, position)]).map_err(unreadable)?[0] == leaf)
    }

    /// Brings the tree kept for wallets up to the chain, for as long as a question may. Whether
    /// it is level now; `None` where no wallet ever asked this node to pass over: the index
    /// begins with the first that does (`wallet_skip`), and a node nobody asks keeps none.
    pub(crate) fn keep_wallet_tree(&self) -> ConsensusResult<Option<bool>> {
        let store: Arc<DbWalletTreeStore> = self.wallet_tree_store.clone();
        // A question has it: it brings the index up itself
        let Some(_held) = store.lock_within(WAITS_FOR) else { return Ok(Some(false)) };
        if store.tip().map_err(unreadable)?.is_none() {
            return Ok(None);
        }
        if !self.follow_wallet_tree(&store, Instant::now() + FOLLOWS_FOR)? {
            return Ok(Some(false));
        }
        // And the rewards beside it, where a wallet asked for them
        match store.rewards_tip().map_err(unreadable)? {
            Some(_) => self.follow_wallet_book(&store, Instant::now() + BOOK_FOLLOWS_FOR).map(Some),
            None => Ok(Some(true)),
        }
    }

    /// Reads the rewards of the chain blocks that the tree kept for wallets has and the book
    /// has not yet, for as long as `until` allows: those of the whole chain on a node that is
    /// asked for the book for the first time. Whether the book is level with the tree now.
    ///
    /// Of a block the node no longer has the transactions of, there is nothing to read: such a
    /// node has no book, and says so.
    fn follow_wallet_book(&self, store: &DbWalletTreeStore, until: Instant) -> ConsensusResult<bool> {
        loop {
            let tip = store.tip().map_err(unreadable)?.ok_or(NOT_LEVEL)?;
            let kept = match store.rewards_tip().map_err(unreadable)? {
                Some(kept) => kept,
                None => {
                    store.begin_rewards().map_err(unreadable)?;
                    0
                }
            };
            if kept >= tip {
                if BOOK_SAID.lock().is_ok_and(|mut said| said.take().is_some()) {
                    info!("Block rewards for wallets: those of all {tip} chain blocks are kept");
                }
                return Ok(true);
            }
            if tip - kept >= BOOK_BEING_MADE
                && let Ok(mut said) = BOOK_SAID.lock()
                && said.is_none_or(|at| at.elapsed() >= BOOK_SAYS_EVERY)
            {
                info!("Block rewards for wallets: reading the chain, {kept} of {tip} chain blocks so far");
                *said = Some(Instant::now());
            }
            let blocks = store.blocks(kept + 1, tip.min(kept + BOOK_BLOCKS_AT_A_TIME)).map_err(unreadable)?;
            let records = self.wallet_chain_records(blocks.iter().map(|block| block.hash).collect(), usize::MAX, None)?;
            if records.is_empty() || records.iter().zip(&blocks).any(|(record, block)| record.hash != block.hash) {
                return Err(NOT_THE_CHAINS);
            }
            let rewards: Vec<(u64, Vec<u8>)> = (kept + 1..)
                .zip(&records)
                .collect::<Vec<_>>()
                .into_par_iter()
                .filter_map(|(number, block)| Some((number, rewards_of(block)?.encode())))
                .collect();
            store.add_rewards(kept + records.len() as u64, &rewards).map_err(unreadable)?;
            if Instant::now() >= until {
                return Ok(false);
            }
        }
    }

    /// The lines of a chunk of the book, of its chain blocks up to the one numbered `high`, that
    /// name the addresses numbered from `from` up to before `to` in the chunk's list (each
    /// address once, in the order the chunk's blocks first name them), with those addresses
    /// whole. And the chunk's whole list in the short form. `few`: no lines where they are
    /// more than go along with a chunk's addresses.
    fn book_lines(&self, store: &DbWalletTreeStore, chunk: u64, high: u64, from: u32, to: u32, few: bool) -> ConsensusResult<(BookLines, Vec<u8>)> {
        let mut lines = BookLines { chunk, high_number: high, ..Default::default() };
        let Some(first) = chunk.checked_mul(CHUNK) else { return Ok((lines, Vec::new())) };
        let last = high.min(first.saturating_add(CHUNK - 1));
        if first > last {
            return Ok((lines, Vec::new()));
        }
        let kept = store.rewards(first, last).map_err(unreadable)?;
        let mut numbers: HashMap<[u8; 43], u32> = HashMap::new();
        let mut short = Vec::new();
        let mut bytes = 0usize;
        // Every address its number, and of each block the rewards that are asked for
        let mut wanted = Vec::new();
        for (number, record) in kept {
            let record = KeptRewards::decode(&record).ok_or(NOT_THE_CHAINS)?;
            let coinbases: Vec<BookCoinbase> = record
                .coinbases
                .into_iter()
                .map(|(id, rewards)| BookCoinbase {
                    id,
                    rewards: rewards
                        .into_iter()
                        .filter_map(|KeptReward { output, leaf, value, address }| {
                            let next = numbers.len() as u32;
                            let address = *numbers.entry(address).or_insert_with(|| {
                                short.extend_from_slice(&short_address(&address));
                                if (from..to).contains(&next) {
                                    lines.addresses.extend_from_slice(&address);
                                }
                                next
                            });
                            (from..to).contains(&address).then_some(BookReward { output, leaf, address, value })
                        })
                        .collect(),
                })
                .filter(|coinbase| !coinbase.rewards.is_empty())
                .collect();
            if !coinbases.is_empty() {
                bytes += 12 + coinbases.iter().map(|coinbase| 33 + 6 * coinbase.rewards.len()).sum::<usize>();
                wanted.push((number, record.timestamp, record.daa_score, coinbases));
            }
        }
        lines.first = from.min(numbers.len() as u32);
        if wanted.is_empty() || (few && bytes + lines.addresses.len() > LINES_WITH_ADDRESSES) {
            return Ok((BookLines { chunk, high_number: high, ..Default::default() }, short));
        }
        // Of each block that pays: the tree before it, and whether it holds more than rewards.
        // Read in one run where most blocks pay, one by one where few do.
        let before = first.saturating_sub(1);
        let run = match wanted.len() as u64 * 8 >= last - before {
            true => store.blocks(before, last).map_err(unreadable)?,
            false => Vec::new(),
        };
        let block = |number: u64| -> ConsensusResult<WalletTreeBlock> {
            match run.get((number - before) as usize) {
                Some(block) => Ok(*block),
                None => store.block(number).map_err(unreadable)?.ok_or(NOT_THE_CHAINS),
            }
        };
        for (number, timestamp, daa_score, coinbases) in wanted {
            // The first block of all has none before it and pays nothing
            let size_before = block(number.checked_sub(1).ok_or(NOT_THE_CHAINS)?)?.size;
            lines.blocks.push(BookBlock { number, holds: block(number)?.holds, size_before, timestamp, daa_score, coinbases });
        }
        Ok((lines, short))
    }

    /// What a wallet that asks for the addresses of a chunk is told of it, of its chain blocks up
    /// to the one numbered `high`: its addresses in the short form, and its lines where they
    /// are few enough to go along. Of a chunk that is whole by then it is made once and kept:
    /// making it reads the rewards of every block of the chunk, and a phrase typed in anew
    /// asks for every chunk the chain has.
    fn book_chunk(&self, store: &DbWalletTreeStore, chunk: u64, high: u64) -> ConsensusResult<(Vec<u8>, Vec<u8>)> {
        let whole = chunk.saturating_add(1).saturating_mul(CHUNK) <= high;
        if whole && let Some((addresses, lines)) = store.chunk_told(chunk).map_err(unreadable)? {
            store.count(chunk, (addresses.len() / SHORT_ADDRESS_SIZE) as u32);
            return Ok((addresses, lines));
        }
        // A whole chunk is told the same whatever the question's newest block: up to its last
        let (lines, addresses) = self.book_lines(store, chunk, if whole { chunk * CHUNK + (CHUNK - 1) } else { high }, 0, u32::MAX, true)?;
        let lines = if lines.blocks.is_empty() { Vec::new() } else { lines.encode() };
        if whole {
            store.keep_chunk_told(chunk, &addresses, &lines).map_err(unreadable)?;
            store.count(chunk, (addresses.len() / SHORT_ADDRESS_SIZE) as u32);
        }
        Ok((addresses, lines))
    }

    /// What a wallet asks of the book of block rewards (see `kaspa_consensus_core::wallet_book`):
    /// the question and the answer as that module writes them
    pub(crate) fn wallet_book(&self, question: &[u8]) -> ConsensusResult<Vec<u8>> {
        let question = wallet_book::decode_question(question).ok_or(ConsensusError::General("not a question of the book of rewards"))?;
        let store: Arc<DbWalletTreeStore> = self.wallet_tree_store.clone();
        let Some(_held) = store.lock_within(WAITS_FOR) else {
            debug!("Block rewards for wallets: not told, the tree is held by another question");
            return Err(NOT_LEVEL);
        };
        if !self.follow_wallet_tree(&store, Instant::now() + FOLLOWS_FOR)? {
            debug!("Block rewards for wallets: not told, the tree is behind the chain");
            return Err(NOT_LEVEL);
        }
        // The first question a node gets begins the book; the node reads on by itself
        // (`keep_wallet_tree`) and wallets are told so meanwhile
        if !self.follow_wallet_book(&store, Instant::now() + BOOK_FOLLOWS_FOR)? {
            debug!("Block rewards for wallets: not told, the rewards kept are behind the tree");
            return Err(NOT_LEVEL);
        }
        let number = |hash: Hash| store.number_of(hash).map_err(unreadable);
        debug!(
            "Block rewards for wallets: asked for {}",
            match &question {
                BookQuestion::Addresses { .. } => "addresses",
                BookQuestion::Lines { .. } => "lines",
                BookQuestion::LinesAt { .. } => "the lines of a chunk",
                BookQuestion::Nodes { .. } => "nodes",
            }
        );
        let answer = match question {
            BookQuestion::Addresses { low, high, from, down } => {
                let (Some(low_number), Some(high_number)) = (number(low)?, number(high)?) else {
                    return Ok(wallet_book::encode_answer(&BookAnswer::Gone));
                };
                let (first, last) = (chunk_of(low_number.saturating_add(1)), chunk_of(high_number));
                let mut chunk = Some(from.unwrap_or(if down { last } else { first })).filter(|chunk| (first..=last).contains(chunk));
                let (mut chunks, mut bytes) = (Vec::new(), 0usize);
                let answers_until = Instant::now() + BOOK_ANSWERS_FOR;
                while let Some(now) = chunk
                    .filter(|_| bytes < BOOK_BYTES_AN_ANSWER && chunks.len() < BOOK_CHUNKS_AN_ANSWER && (chunks.is_empty() || Instant::now() < answers_until))
                {
                    // Few lines go along: nothing more is asked of such a chunk
                    let (addresses, lines) = self.book_chunk(&store, now, high_number)?;
                    bytes += addresses.len() + lines.len();
                    chunks.push(ChunkAddresses { chunk: now, addresses, lines });
                    chunk = match down {
                        true => now.checked_sub(1).filter(|next| *next >= first),
                        false => now.checked_add(1).filter(|next| *next <= last),
                    };
                }
                // What is left of the stretch, counted a little at a time: whole chunks stay as they are
                let mut left = Some(0u64);
                let counts_until = Instant::now() + BOOK_COUNTS_FOR;
                let mut at = chunk;
                while let Some(now) = at {
                    let whole = now.saturating_add(1).saturating_mul(CHUNK) <= high_number;
                    let counted = match store.counted(now).filter(|_| whole) {
                        Some(counted) => Some(counted),
                        None if Instant::now() < counts_until => Some((self.book_chunk(&store, now, high_number)?.0.len() / SHORT_ADDRESS_SIZE) as u32),
                        None => None,
                    };
                    let Some(counted) = counted else {
                        left = None;
                        break;
                    };
                    left = left.map(|left| left + u64::from(counted));
                    at = match down {
                        true => now.checked_sub(1).filter(|next| *next >= first),
                        false => now.checked_add(1).filter(|next| *next <= last),
                    };
                }
                BookAnswer::Addresses(BookAddresses { low_number, high_number, chunks, next: chunk, left })
            }
            BookQuestion::Lines { high, chunk, from, to } => {
                let Some(high_number) = number(high)? else { return Ok(wallet_book::encode_answer(&BookAnswer::Gone)) };
                BookAnswer::Lines(self.book_lines(&store, chunk, high_number, from, to, false)?.0.encode())
            }
            BookQuestion::LinesAt { high, position } => {
                let Some(high_number) = number(high)? else { return Ok(wallet_book::encode_answer(&BookAnswer::Gone)) };
                let block = |number: u64| store.block(number).map_err(unreadable)?.ok_or(NOT_THE_CHAINS);
                // Sizes grow along the chain: the first block after which the tree holds the leaf
                let (mut low, mut high) = (0u64, high_number);
                if block(high)?.size <= position {
                    return Ok(wallet_book::encode_answer(&BookAnswer::Gone));
                }
                while low < high {
                    let middle = low + (high - low) / 2;
                    if block(middle)?.size > position {
                        high = middle;
                    } else {
                        low = middle + 1;
                    }
                }
                BookAnswer::Lines(self.book_lines(&store, chunk_of(low), high_number, 0, u32::MAX, false)?.0.encode())
            }
            BookQuestion::Nodes { high, level, parts } => {
                let Some(high_number) = number(high)? else { return Ok(wallet_book::encode_answer(&BookAnswer::Gone)) };
                if !(PART_LEVEL_LEAST..=PART_LEVEL_MOST).contains(&level) || parts.iter().any(|part| part >> (TREE_DEPTH - level) != 0) {
                    return Err(ConsensusError::General("no such part of the tree"));
                }
                let size = store.block(high_number).map_err(unreadable)?.ok_or(NOT_THE_CHAINS)?.size;
                let (mut answer, mut bytes) = (Vec::new(), 0usize);
                for part in parts {
                    if bytes >= BOOK_BYTES_AN_ANSWER {
                        break;
                    }
                    let within: Vec<Vec<u8>> = (0..level)
                        .map(|at| {
                            let first = part << (level - at);
                            let whole = (size >> at).saturating_sub(first).min(1 << (level - at));
                            let nodes = store.nodes_from(at, first, whole).map_err(unreadable)?;
                            (nodes.len() as u64 == whole * 32).then_some(nodes).ok_or(NOT_THE_CHAINS)
                        })
                        .collect::<ConsensusResult<_>>()?;
                    let beside = (level..TREE_DEPTH)
                        .map(|at| {
                            let index = (part >> (at - level)) ^ 1;
                            match (index + 1) << at <= size {
                                true => Ok(Some(store.nodes(&[(at, index)]).map_err(unreadable)?[0])),
                                false => Ok(None),
                            }
                        })
                        .collect::<ConsensusResult<_>>()?;
                    bytes += within.iter().map(Vec::len).sum::<usize>() + 33 * usize::from(TREE_DEPTH - level);
                    answer.push(BookNodes { level, part, size, within, beside });
                }
                BookAnswer::Nodes(answer)
            }
        };
        Ok(wallet_book::encode_answer(&answer))
    }

    /// What a wallet that has read the chain up to `low` needs to pass over the blocks that hold
    /// nothing for it (see `kaspa_consensus_core::wallet_skip`): whether `low` has left the chain,
    /// and the answer, encoded: in the short form where `short`.
    pub(crate) fn wallet_skip(&self, low: Hash, min_confirmation_count: Option<u64>, short: bool) -> ConsensusResult<(bool, Vec<u8>)> {
        let store: Arc<DbWalletTreeStore> = self.wallet_tree_store.clone();
        // One at a time: what is read below is the tree of one chain
        let Some(_held) = store.lock_within(WAITS_FOR) else { return Err(NOT_LEVEL) };
        if !self.follow_wallet_tree(&store, Instant::now() + FOLLOWS_FOR)? {
            return Err(NOT_LEVEL);
        }
        let tip = store.tip().map_err(unreadable)?.ok_or(NOT_LEVEL)?;
        let newest = store.block(tip).map_err(unreadable)?.ok_or(NOT_THE_CHAINS)?;
        if !self.wallet_tree_is_the_chains(&store, &newest)? {
            return Err(NOT_THE_CHAINS);
        }
        // A block the chain has moved off, or never had: the wallet has to go back
        let Some(start) = store.number_of(low).map_err(unreadable)? else { return Ok((true, Vec::new())) };
        let block = |number: u64| store.block(number).map_err(unreadable)?.ok_or(NOT_THE_CHAINS);
        let mut size = block(start)?.size;
        // Put together in the short form, and taken out of it at the end for a wallet that asked
        // for the other
        let mut skip = WalletSkipShort { size, ..Default::default() };
        let encoded = |skip: WalletSkipShort| match short {
            true => encode_short(&skip),
            false => encode(&WalletSkip {
                size: skip.size,
                steps: skip
                    .steps
                    .into_iter()
                    .map(|step| WalletSkipStep { before: step.before, blue_score_before: step.blue_score_before, block: step.block })
                    .collect(),
                end: skip.end,
            }),
        };

        // Where the wallet is left: the newest chain block that is as far below the newest block
        // as the wallet asked to stay, and two anchor intervals more. The wallet reads on from
        // there block by block and meets an anchor of the tree on the way, as it does when it
        // reads every block: which blocks anchor the tree is then for the wallet's own rule to say.
        let behind = min_confirmation_count.unwrap_or(0).saturating_add(REWARD_ANCHOR_INTERVAL.saturating_mul(2));
        let Some(reach) = newest.blue_score.checked_sub(behind) else { return Ok((false, encoded(skip))) };
        // Blue scores grow along the chain: the last block at or under `reach`, by halving
        let (mut low_number, mut high_number) = (start, tip);
        while low_number < high_number {
            let middle = low_number + (high_number - low_number).div_ceil(2);
            if block(middle)?.blue_score <= reach {
                low_number = middle;
            } else {
                high_number = middle - 1;
            }
        }
        let end = low_number;
        if end <= start {
            return Ok((false, encoded(skip)));
        }

        let tree = |from: u64, to: u64| -> ConsensusResult<WalletSkipTree> {
            Ok(WalletSkipTree {
                size: to,
                edge: store.edge(to).map_err(unreadable)?,
                roots: store.nodes(&waited_for(from, to)).map_err(unreadable)?,
            })
        };
        let most = if short { STEPS_A_SHORT_ANSWER } else { STEPS_AN_ANSWER };
        let holding = store.holding(start, end, most).map_err(unreadable)?;
        let mut more = holding.len() >= most;
        let mut bytes = 0usize;
        for number in holding {
            if bytes >= BYTES_AN_ANSWER {
                more = true;
                break;
            }
            let (before, this) = (block(number - 1)?, block(number)?);
            let mut records = self.wallet_chain_records(vec![this.hash], usize::MAX, None)?;
            let (Some(mut record), true) = (records.pop(), records.is_empty()) else { return Err(NOT_THE_CHAINS) };
            // The tree after the block goes to a wallet that asked for the short form: it adds
            // the leaves of no block that holds none of its notes
            let after = match short {
                true => {
                    shorten_payments(&mut record);
                    tree(before.size, this.size)?
                }
                false => {
                    leave_proofs_out(&mut record);
                    Default::default()
                }
            };
            bytes += record.transactions.iter().map(|transaction| transaction.payload.len()).sum::<usize>();
            skip.steps.push(WalletSkipShortStep {
                before: tree(size, before.size)?,
                after,
                blue_score_before: before.blue_score,
                block: record,
            });
            size = this.size;
        }
        if !more {
            let last = block(end)?;
            let daa_score = self.headers_store.get_compact_header_data(last.hash).optional().unwrap().ok_or(NOT_THE_CHAINS)?.daa_score;
            skip.end = Some(WalletSkipEnd { hash: last.hash, blue_score: last.blue_score, daa_score, tree: tree(size, last.size)? });
        }
        Ok((false, encoded(skip)))
    }
}
