use crate::{consensus::test_consensus::TestConsensus, model::services::reachability::ReachabilityService};
use kaspa_consensus_core::{
    BlockHashSet,
    api::ConsensusApi,
    block::{Block, BlockTemplate, MutableBlock, TemplateBuildMode, TemplateTransactionSelector},
    blockhash,
    blockstatus::BlockStatus,
    coinbase::MinerData,
    config::{ConfigBuilder, params::MAINNET_PARAMS},
    constants::BLOCK_VERSION,
    tx::{ScriptPublicKey, ScriptVec, Transaction},
};
use kaspa_hashes::Hash;
use std::{collections::VecDeque, thread::JoinHandle};

struct OnetimeTxSelector {
    txs: Option<Vec<Transaction>>,
}

impl OnetimeTxSelector {
    fn new(txs: Vec<Transaction>) -> Self {
        Self { txs: Some(txs) }
    }
}

impl TemplateTransactionSelector for OnetimeTxSelector {
    fn select_transactions(&mut self) -> Vec<Transaction> {
        self.txs.take().unwrap()
    }

    fn reject_selection(&mut self, _tx_id: kaspa_consensus_core::tx::TransactionId) {
        unimplemented!()
    }

    fn is_successful(&self) -> bool {
        true
    }
}

struct TestContext {
    consensus: TestConsensus,
    join_handles: Vec<JoinHandle<()>>,
    miner_data: MinerData,
    simulated_time: u64,
    current_templates: VecDeque<BlockTemplate>,
    current_tips: BlockHashSet,
}

impl Drop for TestContext {
    fn drop(&mut self) {
        self.consensus.shutdown(std::mem::take(&mut self.join_handles));
    }
}

impl TestContext {
    fn new(consensus: TestConsensus) -> Self {
        let join_handles = consensus.init();
        let genesis_hash = consensus.params().genesis.hash;
        let simulated_time = consensus.params().genesis.timestamp;
        Self {
            consensus,
            join_handles,
            miner_data: new_miner_data(),
            simulated_time,
            current_templates: Default::default(),
            current_tips: BlockHashSet::from_iter([genesis_hash]),
        }
    }

    pub fn build_block_template_row(&mut self, nonces: impl Iterator<Item = usize>) -> &mut Self {
        for nonce in nonces {
            self.simulated_time += self.consensus.params().target_time_per_block();
            self.current_templates.push_back(self.build_block_template(nonce as u64, self.simulated_time));
        }
        self
    }

    pub fn assert_row_parents(&mut self) -> &mut Self {
        for t in self.current_templates.iter() {
            assert_eq!(self.current_tips, BlockHashSet::from_iter(t.block.header.direct_parents().iter().copied()));
        }
        self
    }

    pub async fn validate_and_insert_row(&mut self) -> &mut Self {
        self.current_tips.clear();
        while let Some(t) = self.current_templates.pop_front() {
            self.current_tips.insert(t.block.header.hash);
            self.validate_and_insert_block(t.block.to_immutable()).await;
        }
        self
    }

    pub async fn build_and_insert_disqualified_chain(&mut self, mut parents: Vec<Hash>, len: usize) -> Hash {
        // The chain will be disqualified since build_block_with_parents builds utxo-invalid blocks
        for _ in 0..len {
            self.simulated_time += self.consensus.params().target_time_per_block();
            let b = self.build_block_with_parents(parents, 0, self.simulated_time);
            parents = vec![b.header.hash];
            self.validate_and_insert_block(b.to_immutable()).await;
        }
        parents[0]
    }

    pub fn build_block_template(&self, nonce: u64, timestamp: u64) -> BlockTemplate {
        let mut t = self
            .consensus
            .build_block_template(
                self.miner_data.clone(),
                Box::new(OnetimeTxSelector::new(Default::default())),
                TemplateBuildMode::Standard,
            )
            .unwrap();
        t.block.header.timestamp = timestamp;
        t.block.header.nonce = nonce;
        t.block.header.finalize();
        t
    }

    pub fn build_block_with_parents(&self, parents: Vec<Hash>, nonce: u64, timestamp: u64) -> MutableBlock {
        let mut b = self.consensus.build_block_with_parents_and_transactions(blockhash::NONE, parents, Default::default());
        b.header.timestamp = timestamp;
        b.header.nonce = nonce;
        b.header.finalize(); // This overrides the NONE hash we passed earlier with the actual hash
        b
    }

    pub async fn validate_and_insert_block(&mut self, block: Block) -> &mut Self {
        let status = self.consensus.validate_and_insert_block(block).virtual_state_task.await.unwrap();
        assert!(status.has_block_body());
        self
    }

    pub fn assert_tips(&mut self) -> &mut Self {
        assert_eq!(BlockHashSet::from_iter(self.consensus.get_tips().into_iter()), self.current_tips);
        self
    }

    pub fn assert_tips_num(&mut self, expected_num: usize) -> &mut Self {
        assert_eq!(BlockHashSet::from_iter(self.consensus.get_tips().into_iter()).len(), expected_num);
        self
    }

    pub fn assert_virtual_parents_subset(&mut self) -> &mut Self {
        assert!(self.consensus.get_virtual_parents().is_subset(&self.current_tips));
        self
    }

    pub fn assert_valid_utxo_tip(&mut self) -> &mut Self {
        // Assert that at least one body tip was resolved with valid UTXO
        assert!(self.consensus.body_tips().iter().copied().any(|h| self.consensus.block_status(h) == BlockStatus::StatusUTXOValid));
        self
    }
}

#[tokio::test]
async fn template_mining_sanity_test() {
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let rounds = 10;
    let width = 3;
    for _ in 0..rounds {
        ctx.build_block_template_row(0..width)
            .assert_row_parents()
            .validate_and_insert_row()
            .await
            .assert_tips()
            .assert_virtual_parents_subset()
            .assert_valid_utxo_tip();
    }
}

#[tokio::test]
async fn block_template_uses_current_block_version() {
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let join_handles = consensus.init();
    let miner_data = new_miner_data();

    let template = consensus
        .build_block_template(miner_data, Box::new(OnetimeTxSelector::new(Default::default())), TemplateBuildMode::Standard)
        .unwrap();
    assert_eq!(template.block.header.version, BLOCK_VERSION);

    consensus.shutdown(join_handles);
}

#[tokio::test]
async fn antichain_merge_test() {
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
        })
        .build();

    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Build a large 32-wide antichain
    ctx.build_block_template_row(0..32)
        .validate_and_insert_row()
        .await
        .assert_tips()
        .assert_virtual_parents_subset()
        .assert_valid_utxo_tip();

    // Mine a long enough chain s.t. the antichain is fully merged
    for _ in 0..32 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }
    ctx.assert_tips_num(1);
}

#[tokio::test]
async fn basic_utxo_disqualified_test() {
    kaspa_core::log::try_init_logger("info");
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
        })
        .build();

    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Mine a valid chain
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }

    // Get current sink
    let sink = ctx.consensus.get_sink();

    // Mine a longer disqualified chain
    let disqualified_tip = ctx.build_and_insert_disqualified_chain(vec![config.genesis.hash], 20).await;

    assert_ne!(sink, disqualified_tip);
    assert_eq!(sink, ctx.consensus.get_sink());
    assert_eq!(BlockHashSet::from_iter([sink, disqualified_tip]), BlockHashSet::from_iter(ctx.consensus.get_tips().into_iter()));
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip));
}

#[tokio::test]
async fn double_search_disqualified_test() {
    // TODO: add non-coinbase transactions and concurrency in order to complicate the test

    kaspa_core::log::try_init_logger("info");
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
            p.min_difficulty_window_size = p.difficulty_window_size;
        })
        .build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Mine 3 valid blocks over genesis
    ctx.build_block_template_row(0..3)
        .validate_and_insert_row()
        .await
        .assert_tips()
        .assert_virtual_parents_subset()
        .assert_valid_utxo_tip();

    // Mark the one expected to remain on virtual chain
    let original_sink = ctx.consensus.get_sink();

    // Find the roots to be used for the disqualified chains
    let mut virtual_parents = ctx.consensus.get_virtual_parents();
    assert!(virtual_parents.remove(&original_sink));
    let mut iter = virtual_parents.into_iter();
    let root_1 = iter.next().unwrap();
    let root_2 = iter.next().unwrap();
    assert_eq!(iter.next(), None);

    // Mine a valid chain
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }

    // Get current sink
    let sink = ctx.consensus.get_sink();

    assert!(ctx.consensus.reachability_service().is_chain_ancestor_of(original_sink, sink));

    // Mine a long disqualified chain
    let disqualified_tip_1 = ctx.build_and_insert_disqualified_chain(vec![root_1], 30).await;

    // And another shorter disqualified chain
    let disqualified_tip_2 = ctx.build_and_insert_disqualified_chain(vec![root_2], 20).await;

    assert_eq!(ctx.consensus.get_block_status(root_1), Some(BlockStatus::StatusUTXOValid));
    assert_eq!(ctx.consensus.get_block_status(root_2), Some(BlockStatus::StatusUTXOValid));

    assert_ne!(sink, disqualified_tip_1);
    assert_ne!(sink, disqualified_tip_2);
    assert_eq!(sink, ctx.consensus.get_sink());
    assert_eq!(
        BlockHashSet::from_iter([sink, disqualified_tip_1, disqualified_tip_2]),
        BlockHashSet::from_iter(ctx.consensus.get_tips().into_iter())
    );
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip_1));
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip_2));

    // Mine a long enough valid chain s.t. both disqualified chains are fully merged
    for _ in 0..30 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }
    ctx.assert_tips_num(1);
}

/// A node that holds a fixed point follows no chain that the block is not on, whatever work is in
/// the chain; once the key ends the fixed points the node follows the most work again; and a newer
/// fixed point brings it back, as long as finality allows.
#[tokio::test]
async fn a_chain_without_the_fixed_point_is_not_followed() {
    use kaspa_consensus_core::fixed_point::FixedPoint;
    kaspa_core::log::try_init_logger("info");
    let build = || ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    // What a node has been told, as the part that talks to peers writes it (the signature is checked there)
    let told = |serial, block: Hash| FixedPoint { serial, block, signature: [0; 64] };

    // The network's chain: ten blocks, one after another
    let config = build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let mut chain = Vec::new();
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
        chain.push(ctx.consensus.get_sink());
    }
    let sink = ctx.consensus.get_sink();

    // Another chain from the same first block, mined where nobody saw it: twice as long. (Its own
    // configuration: it has been told nothing.)
    let other_config = build();
    let mut other = TestContext::new(TestConsensus::new(&other_config));
    let mut other_chain = Vec::new();
    for _ in 0..24 {
        other.build_block_template_row(7..8);
        let block = other.current_templates.back().unwrap().block.clone().to_immutable();
        other.validate_and_insert_row().await;
        other_chain.push(block);
    }
    let other_tip = |n: usize| other_chain[n - 1].header.hash;
    assert!(!chain.contains(&other_tip(1)), "two chains");

    // The key holds the fifth block final. A block the node has not got changes nothing by itself.
    assert!(config.fixed_point.take(told(1, chain[4])));
    assert!(!other_config.fixed_point.take(told(0, chain[4])) || other_config.fixed_point.block() == Some(chain[4]));

    // The longer chain arrives. It is stored, and it is not followed.
    for block in other_chain[..20].iter().cloned() {
        ctx.validate_and_insert_block(block).await;
    }
    assert_eq!(ctx.consensus.get_sink(), sink, "the node stays on the chain of the fixed point");
    assert_eq!(BlockHashSet::from_iter([sink, other_tip(20)]), BlockHashSet::from_iter(ctx.consensus.get_tips().into_iter()));
    assert!(!ctx.consensus.get_virtual_parents().contains(&other_tip(20)));
    assert_eq!(
        ctx.consensus.get_block_status(other_tip(20)),
        Some(BlockStatus::StatusUTXOPendingVerification),
        "a block all the same"
    );

    // The node's next block is built on its own chain
    ctx.build_block_template_row(0..1).validate_and_insert_row().await;
    let next = ctx.consensus.get_sink();
    assert!(ctx.consensus.reachability_service().is_chain_ancestor_of(sink, next));
    assert!(ctx.consensus.reachability_service().is_chain_ancestor_of(chain[4], next));

    // A fixed point at a block this node does not have holds it to nothing
    assert!(config.fixed_point.take(told(2, 777.into())));
    ctx.validate_and_insert_block(other_chain[20].clone()).await;
    assert_eq!(ctx.consensus.get_sink(), other_tip(21), "with nothing to hold to, the most work is followed");
    // Back to the fifth block: the node returns to its chain (finality is far longer than this)
    assert!(config.fixed_point.take(told(3, chain[4])));
    ctx.validate_and_insert_block(other_chain[21].clone()).await;
    assert_eq!(ctx.consensus.get_sink(), next, "a newer fixed point brings the node back");

    // The key ends the fixed points: the chain with the most work is followed, as on a network without a key
    assert!(config.fixed_point.take(told(4, kaspa_hashes::ZERO_HASH)));
    assert_eq!(config.fixed_point.block(), None);
    ctx.validate_and_insert_block(other_chain[22].clone()).await;
    assert_eq!(ctx.consensus.get_sink(), other_tip(23));

    // And starts them again, at a block of the chain that is followed now: nothing changes
    assert!(config.fixed_point.take(told(5, other_tip(10))));
    ctx.validate_and_insert_block(other_chain[23].clone()).await;
    assert_eq!(ctx.consensus.get_sink(), other_tip(24));
}

fn new_miner_data() -> MinerData {
    let secp = secp256k1::Secp256k1::new();
    let mut rng = rand::thread_rng();
    let (_sk, pk) = secp.generate_keypair(&mut rng);
    let script = ScriptVec::from_slice(&pk.serialize());
    MinerData::new(ScriptPublicKey::new(0, script), vec![])
}

fn inactivity_shortcut_config() -> kaspa_consensus_core::config::Config {
    ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.finality_depth = 2;
        })
        .build()
}

/// Blocks with `bs <= finality_depth` have no older chain block at the target
/// depth, so the recorded `inactivity_shortcut_block` clamps to genesis. Forward
/// walks begin advancing it once descendants cross `bs = finality_depth + 1`.
#[tokio::test]
async fn inactivity_shortcut_block_clamps_to_genesis_within_finality_depth() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let finality_depth = config.finality_depth();
    assert_eq!(finality_depth, 2);

    let mut chain = vec![config.genesis.hash];
    for _ in 0..2 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    for hash in chain.iter().copied().skip(1) {
        let header = ctx.consensus.get_header(hash).unwrap();
        assert!(header.blue_score <= finality_depth);
        let meta = ctx.consensus.smt_block_metadata(hash);
        assert_eq!(meta.inactivity_shortcut_block(), config.genesis.hash, "bs={}", header.blue_score);
    }
}

/// Tip at `bs = finality_depth + 4` records the chain block at
/// `bs = target_bs = tip_bs - finality_depth - 1` as its
/// inactivity_shortcut block hash.
#[tokio::test]
async fn inactivity_shortcut_resolves_to_chain_block_at_target_bs() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let finality_depth = config.finality_depth();

    let mut chain = Vec::new();
    for _ in 0..6 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    let tip = *chain.last().unwrap();
    let tip_header = ctx.consensus.get_header(tip).unwrap();
    assert_eq!(tip_header.blue_score, 6);
    let target_bs = tip_header.blue_score - finality_depth - 1; // = 3

    let expected_block = *chain.iter().find(|h| ctx.consensus.get_header(**h).unwrap().blue_score == target_bs).unwrap();
    let recorded = ctx.consensus.smt_block_metadata(tip).inactivity_shortcut_block();
    assert_eq!(recorded, expected_block);
}

/// Consecutive chain blocks: the inactivity_shortcut advances by one chain
/// block per parent-to-child step, since `target_bs` grows in lockstep with
/// `blue_score` on a no-merge chain.
#[tokio::test]
async fn inactivity_shortcut_advances_one_block_per_chain_step() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));

    let mut chain = vec![config.genesis.hash];
    for _ in 0..6 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    for (i, hash) in chain.iter().copied().enumerate().skip(4) {
        let expected = chain[i - 3];
        assert_eq!(ctx.consensus.smt_block_metadata(hash).inactivity_shortcut_block(), expected, "block index {i}");
    }
}

/// The leaves `get_wallet_chain` gives are worked out at the first ask and read from the store from
/// then on: the answer is the same bytes either way.
#[tokio::test]
async fn wallet_chain_leaves_are_kept_after_the_first_ask() {
    use crate::model::stores::wallet_leaves::{WalletLeaves, WalletLeavesStore, WalletLeavesStoreReader};
    use dahba_shielded::reward::{reward_commitment, template_only_script};
    use kaspa_consensus_core::{shielded::is_shielded_reward, subnets::SUBNETWORK_ID_COINBASE, wallet_chain::decode};
    use kaspa_database::prelude::StoreResultExt;
    use std::sync::Arc;

    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Rewards to a shielded address, with a row of two blocks so that one coinbase pays two of
    // them, then rewards to a public script: the chain blocks that accept those have no leaves
    ctx.miner_data = MinerData::new(template_only_script(), vec![]);
    for width in [1, 1, 2, 1, 1] {
        ctx.build_block_template_row(0..width).validate_and_insert_row().await;
    }
    ctx.miner_data = new_miner_data();
    for _ in 0..3 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
    }

    let store = ctx.consensus.wallet_leaves_store.clone();
    let ask = || ctx.consensus.get_wallet_chain(config.genesis.hash, None).unwrap();
    let chain = ctx.consensus.get_virtual_chain_from_block(config.genesis.hash, None).unwrap().added;
    assert_eq!(chain.len(), 8);
    assert!(chain.iter().all(|hash| store.get(*hash).optional().unwrap().is_none()), "nothing is kept before a wallet asks");

    let (removed, first, count) = ask();
    assert!(!removed);
    assert_eq!(count, 8);

    // What the answer holds: the leaf of each reward, as anyone works it out from the coinbase
    let blocks = decode(&first).unwrap();
    assert_eq!(blocks.iter().map(|block| block.hash).collect::<Vec<_>>(), chain);
    let mut with_leaves = Vec::new();
    for block in &blocks {
        let mut expected: WalletLeaves = Vec::new();
        for transaction in &block.transactions {
            for (index, output) in transaction.outputs.iter().enumerate() {
                if transaction.subnetwork_id == SUBNETWORK_ID_COINBASE && is_shielded_reward(&output.script_public_key) {
                    let leaf = reward_commitment(transaction.id, index as u32, output.script_public_key.script(), output.value);
                    assert!(leaf.is_some());
                    assert_eq!(output.leaf, leaf);
                    expected.push(leaf);
                } else {
                    assert_eq!(output.leaf, None);
                }
            }
        }
        // And what the store holds after the ask: the same leaves in the same order
        let kept = store.get(block.hash).optional().unwrap();
        if expected.is_empty() {
            assert!(kept.is_none(), "a block without rewards has no record");
        } else {
            assert_eq!(*kept.unwrap(), expected);
            with_leaves.push((block.hash, expected));
        }
    }
    assert!(with_leaves.len() >= 4, "the shielded rewards were accepted");
    assert!(with_leaves.iter().any(|(_, leaves)| leaves.len() == 2), "one coinbase paid two rewards");
    assert!(with_leaves.len() < blocks.len(), "and the public ones too");

    // The second ask reads the store, and says the same
    assert_eq!(ask().1, first);

    // That it reads the store shows with a record changed by hand: the answer follows it
    let (changed, leaves) = with_leaves.iter().find(|(_, leaves)| leaves.len() == 2).unwrap().clone();
    let marked: WalletLeaves = vec![Some([0xab; 32]), None];
    store.insert(changed, Arc::new(marked.clone())).unwrap();
    let answer = decode(&ask().1).unwrap();
    let given: WalletLeaves = answer
        .iter()
        .find(|block| block.hash == changed)
        .unwrap()
        .transactions
        .iter()
        .flat_map(|transaction| transaction.outputs.iter())
        .filter(|output| is_shielded_reward(&output.script_public_key))
        .map(|output| output.leaf)
        .collect();
    assert_eq!(given, marked);

    // A record that is not as long as the block's rewards is not used: made again and written over
    store.insert(changed, Arc::new(vec![Some([0xab; 32])])).unwrap();
    assert_eq!(ask().1, first);
    assert_eq!(*store.get(changed).unwrap(), leaves);
}

/// Where the block rewards stand in the eyes of the virtual block of a chain that adds them up
struct RewardsAtVirtual {
    /// The coins of the UTXO set: what coinbase transactions have paid
    coins: u64,
    /// How many coins that is
    coin_count: usize,
    /// What is on the list of rewards owed, the part no miner is named for yet with it
    listed: u64,
    /// What the next block's coinbase transaction has to pay: `None` before the rule
    due: Option<Vec<(ScriptPublicKey, u64)>>,
    daa_score: u64,
    blue_score: u64,
}

impl RewardsAtVirtual {
    fn read(consensus: &TestConsensus) -> Self {
        use kaspa_consensus_core::{
            shielded::{OwedRewards, owed_rewards_outpoint},
            utxo::utxo_view::UtxoView,
        };
        let stores = consensus.virtual_stores();
        let read = stores.read();
        let state = crate::model::stores::virtual_state::VirtualStateStoreReader::get(&read.state).unwrap();
        let amounts: Vec<u64> = read.utxo_set.iterator().map(|entry| entry.unwrap().1.amount).filter(|amount| *amount > 0).collect();
        let listed = owed_rewards_outpoint(&read.utxo_set)
            .map_or(0, |outpoint| OwedRewards::from_utxo(&outpoint, &read.utxo_set.get(&outpoint).unwrap()).unwrap().total());
        Self {
            coins: amounts.iter().sum(),
            coin_count: amounts.len(),
            listed,
            due: state.reward_payout.0.clone(),
            daa_score: state.daa_score,
            blue_score: state.ghostdag_data.blue_score,
        }
    }

    /// All the rewards there are, wherever they stand
    fn all(&self) -> u64 {
        self.coins + self.listed + self.due.iter().flatten().map(|(_, amount)| amount).sum::<u64>()
    }
}

/// The subsidy a block says it brings (the second field of its coinbase payload)
fn subsidy_of(coinbase_payload: &[u8]) -> u64 {
    u64::from_le_bytes(coinbase_payload[8..16].try_into().unwrap())
}

fn miner_named(name: u8) -> MinerData {
    MinerData::new(ScriptPublicKey::new(0, ScriptVec::from_slice(&[name; 33])), vec![])
}

/// The blue score between two payouts on the chains of the tests below
const PAYOUT_EVERY: u64 = 400;

fn pooled_rewards_config(blocks_before: u64) -> kaspa_consensus_core::config::Config {
    use kaspa_consensus_core::config::params::ForkActivation;
    ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.pooled_rewards_activation = ForkActivation::new(p.genesis.daa_score + blocks_before);
            p.reward_payout_interval = PAYOUT_EVERY;
        })
        .build()
}

/// Puts another transaction list in a block: the header says the new list
fn with_coinbase_outputs(
    mut block: MutableBlock,
    change: impl FnOnce(&mut Vec<kaspa_consensus_core::tx::TransactionOutput>),
) -> Block {
    change(&mut block.transactions[0].outputs);
    block.transactions[0].finalize();
    block.header.hash_merkle_root = kaspa_consensus_core::merkle::calc_hash_merkle_root(block.transactions.iter());
    block.header.finalize();
    block.to_immutable()
}

/// From the block the rule starts at, a chain adds the rewards of its blocks up by miner and pays
/// them at the blocks where the blue score passes a multiple of the interval: one coin a miner there,
/// no coin anywhere else, and to the last unit what the blocks earned. A block that pays anything
/// else is not followed, and what a block has to pay does not depend on who mines it.
#[tokio::test]
async fn under_the_rule_rewards_are_added_up_and_paid_at_set_blocks() {
    use kaspa_consensus_core::{shielded::crosses_reward_payout_interval, tx::TransactionOutput};

    let config = pooled_rewards_config(30);
    let activation = config.genesis.daa_score + 30;
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let miners = [miner_named(1), miner_named(2), miner_named(3)];
    let template_of = |ctx: &TestContext, miner: &MinerData| {
        ctx.consensus
            .build_block_template(miner.clone(), Box::new(OnetimeTxSelector::new(Default::default())), TemplateBuildMode::Standard)
            .unwrap()
    };

    let mut earned = subsidy_of(config.genesis.coinbase_payload);
    let mut blocks = Vec::new();
    let (mut coins_at_the_rule, mut refused_between, mut refused_at_payout, mut payouts_seen) = (None, false, false, 0);
    // The blocks that were not followed, until a block merges them
    let mut not_followed: Vec<(Hash, u64)> = Vec::new();
    let mut round = 0;
    loop {
        // A block that is not followed stays a block of the DAG all the same: one of the next
        // blocks merges it, and what it earned goes on the list under its miner like any other's
        let (tips, parents) = (ctx.consensus.get_tips(), ctx.consensus.get_virtual_parents());
        not_followed.retain(|(hash, subsidy)| {
            let merged = parents.contains(hash) || !tips.contains(hash);
            earned += if merged { *subsidy } else { 0 };
            !merged
        });
        let at = RewardsAtVirtual::read(&ctx.consensus);
        if at.blue_score > 2 * PAYOUT_EVERY + 20 {
            break;
        }
        if at.daa_score >= activation {
            // Nothing is made and nothing is lost on the way from the blocks to the coins
            assert_eq!(at.all(), earned, "at blue score {}", at.blue_score);
            coins_at_the_rule.get_or_insert(at.coin_count);
            let due = at.due.as_ref().expect("under the rule every block is told what to pay");

            // The next block pays the same and leaves the same UTXO set behind whoever mines it
            if !due.is_empty() || round % 97 == 0 {
                let (one, other) = (template_of(&ctx, &miners[0]), template_of(&ctx, &miners[1]));
                assert_eq!(one.block.header.utxo_commitment, other.block.header.utxo_commitment);
                assert_eq!(one.block.transactions[0].outputs, other.block.transactions[0].outputs);
                let paid: Vec<_> =
                    one.block.transactions[0].outputs.iter().map(|output| (output.script_public_key.clone(), output.value)).collect();
                assert_eq!(&paid, due);
            }

            // A block that pays what the rule does not say is not followed: between payouts one that
            // pays a coin, at a payout one that pays nothing and one that moves a unit between miners
            let sink = ctx.consensus.get_sink();
            let mut wrong = Vec::new();
            if due.is_empty() && !refused_between && at.blue_score > 100 {
                refused_between = true;
                let script = miners[0].script_public_key.clone();
                wrong.push(with_coinbase_outputs(ctx.build_block_template(900, ctx.simulated_time + 1).block, |outputs| {
                    outputs.push(TransactionOutput::new(1, script))
                }));
            }
            if due.len() > 1 && !refused_at_payout {
                refused_at_payout = true;
                wrong.push(with_coinbase_outputs(ctx.build_block_template(901, ctx.simulated_time + 1).block, |outputs| {
                    outputs.clear()
                }));
                wrong.push(with_coinbase_outputs(ctx.build_block_template(902, ctx.simulated_time + 1).block, |outputs| {
                    outputs[0].value -= 1;
                    outputs[1].value += 1;
                }));
            }
            for block in wrong {
                let hash = block.header.hash;
                not_followed.push((hash, subsidy_of(&block.transactions[0].payload)));
                ctx.consensus.validate_and_insert_block(block).virtual_state_task.await.unwrap();
                assert_eq!(ctx.consensus.block_status(hash), BlockStatus::StatusDisqualifiedFromChain);
                assert_eq!(ctx.consensus.get_sink(), sink);
            }
            payouts_seen += usize::from(!due.is_empty());
        }

        // Three miners take turns, and every few blocks two blocks are found at once
        ctx.miner_data = miners[round % miners.len()].clone();
        let width = if round % 7 == 3 { 2 } else { 1 };
        ctx.build_block_template_row(0..width).validate_and_insert_row().await;
        for hash in ctx.current_tips.iter() {
            let block = ctx.consensus.get_block(*hash).unwrap();
            earned += subsidy_of(&block.transactions[0].payload);
            blocks.push(block);
        }
        round += 1;
    }
    assert!(refused_between && refused_at_payout && not_followed.is_empty());
    assert!(payouts_seen >= 2);

    // Block by block: under the rule a coinbase transaction pays at the set blocks alone, a miner once
    let (mut paying, mut silent) = (0, 0);
    for block in blocks.iter().filter(|block| block.header.daa_score >= activation) {
        let ghostdag = ctx.consensus.get_ghostdag_data(block.header.hash).unwrap();
        let outputs = &block.transactions[0].outputs;
        if crosses_reward_payout_interval(ghostdag.blue_score, ghostdag.mergeset_blues.len() as u64, PAYOUT_EVERY) {
            let scripts: std::collections::HashSet<_> = outputs.iter().map(|output| output.script_public_key.clone()).collect();
            assert_eq!(scripts.len(), outputs.len(), "a miner is paid once");
            assert!(!outputs.is_empty() && outputs.len() <= miners.len());
            paying += 1;
        } else {
            assert!(outputs.is_empty(), "the block at blue score {} pays nothing", ghostdag.blue_score);
            silent += 1;
        }
    }
    assert!(paying >= 2 && silent > 2 * PAYOUT_EVERY as usize - 100);

    // Some eight hundred blocks under the rule made a handful of coins
    let at = RewardsAtVirtual::read(&ctx.consensus);
    assert_eq!(at.all(), earned);
    assert!(at.coin_count <= coins_at_the_rule.unwrap() + 2 * miners.len(), "{} coins", at.coin_count);
}

/// A chain that paid the rewards owed is left for a heavier one that pays them at a block of its
/// own: the node that went over stands exactly where a node stands that never saw the first chain
/// ahead, and no reward is paid twice or lost.
#[tokio::test]
async fn rewards_owed_follow_the_chain_over_a_reorg() {
    let config = pooled_rewards_config(10);
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let (alice, bob) = (miner_named(1), miner_named(2));
    let mut earned = subsidy_of(config.genesis.coinbase_payload);
    let utxo_set_of = |consensus: &TestConsensus| {
        let stores = consensus.virtual_stores();
        let read = stores.read();
        let mut entries: Vec<_> = read.utxo_set.iterator().map(|entry| entry.unwrap()).collect();
        entries.sort_by_key(|(outpoint, _)| (outpoint.transaction_id, outpoint.index));
        entries
    };

    // One chain up to a few blocks before the first payout
    let mut common = Vec::new();
    ctx.miner_data = alice.clone();
    while RewardsAtVirtual::read(&ctx.consensus).blue_score < PAYOUT_EVERY - 5 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        common.push(ctx.consensus.get_block(ctx.consensus.get_sink()).unwrap());
    }
    earned += common.iter().map(|block| subsidy_of(&block.transactions[0].payload)).sum::<u64>();
    let fork = ctx.consensus.get_sink();
    let before = RewardsAtVirtual::read(&ctx.consensus);
    assert_eq!(before.all(), earned);

    // The first chain goes past the payout: its coins are in the UTXO set
    let mut first = Vec::new();
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        first.push(ctx.consensus.get_block(ctx.consensus.get_sink()).unwrap());
    }
    earned += first.iter().map(|block| subsidy_of(&block.transactions[0].payload)).sum::<u64>();
    let on_first = RewardsAtVirtual::read(&ctx.consensus);
    assert_eq!(on_first.all(), earned);
    assert!(on_first.coin_count > before.coin_count, "the first chain paid");
    let first_tip = ctx.consensus.get_sink();

    // Another miner's chain from the same block, twice as long. Every step of the way the sums hold.
    let mut second = Vec::new();
    let mut tip = fork;
    for _ in 0..20 {
        ctx.simulated_time += config.target_time_per_block();
        let mut block = ctx.consensus.build_utxo_valid_block_with_parents(blockhash::NONE, vec![tip], bob.clone(), vec![]);
        block.header.timestamp = ctx.simulated_time;
        block.header.finalize();
        let block = block.to_immutable();
        tip = block.header.hash;
        earned += subsidy_of(&block.transactions[0].payload);
        ctx.validate_and_insert_block(block.clone()).await;
        second.push(block);
        assert_eq!(RewardsAtVirtual::read(&ctx.consensus).all(), earned);
    }
    assert_eq!(ctx.consensus.get_sink(), tip, "the heavier chain is followed");
    assert_ne!(tip, first_tip);

    // A few blocks on top of both
    let mut after = Vec::new();
    for _ in 0..3 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        after.push(ctx.consensus.get_block(ctx.consensus.get_sink()).unwrap());
    }
    earned += after.iter().map(|block| subsidy_of(&block.transactions[0].payload)).sum::<u64>();
    assert_eq!(RewardsAtVirtual::read(&ctx.consensus).all(), earned);

    // A node that hears of the second chain first never follows the first one
    let other = TestConsensus::new(&config);
    let other_handles = other.init();
    for block in common.iter().chain(second.iter()).chain(first.iter()).chain(after.iter()) {
        let status = other.validate_and_insert_block(block.clone()).virtual_state_task.await.unwrap();
        assert!(status.has_block_body());
    }
    assert_eq!(other.get_sink(), ctx.consensus.get_sink());
    assert_eq!(utxo_set_of(&other), utxo_set_of(&ctx.consensus));
    assert_eq!(RewardsAtVirtual::read(&other).all(), earned);
    other.shutdown(other_handles);
}

/// A miner that names a new address in every block fills the list of rewards owed. It is then paid
/// block by block, as every miner was before the rule, and the miner beside it that keeps its
/// address is still paid one coin at each set block and nowhere else.
#[tokio::test]
async fn a_new_address_every_block_does_not_bring_the_payout_of_others_forward() {
    use kaspa_consensus_core::shielded::{crosses_reward_payout_interval, payout_outputs_limit};

    let config = pooled_rewards_config(10);
    let activation = config.genesis.daa_score + 10;
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let steady = miner_named(1);
    let mut earned = subsidy_of(config.genesis.coinbase_payload);
    let mut chain = Vec::new();
    let mut round = 0u32;
    while RewardsAtVirtual::read(&ctx.consensus).blue_score <= 3 * PAYOUT_EVERY + 20 {
        // Two blocks in three are the other miner's, each under a script no block named before
        ctx.miner_data = match round % 3 {
            0 => steady.clone(),
            _ => {
                let mut script = [0xee; 33];
                script[..4].copy_from_slice(&round.to_le_bytes());
                MinerData::new(ScriptPublicKey::new(0, ScriptVec::from_slice(&script)), vec![])
            }
        };
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        let block = ctx.consensus.get_block(ctx.consensus.get_sink()).unwrap();
        earned += subsidy_of(&block.transactions[0].payload);
        chain.push(block);
        let at = RewardsAtVirtual::read(&ctx.consensus);
        if at.daa_score >= activation {
            assert_eq!(at.all(), earned, "at blue score {}", at.blue_score);
        }
        round += 1;
    }

    let of_one_block: std::collections::HashSet<u64> = chain.iter().map(|block| subsidy_of(&block.transactions[0].payload)).collect();
    let (mut at_set_blocks, mut from_a_full_list) = (0, 0);
    for block in chain.iter().filter(|block| block.header.daa_score >= activation) {
        let ghostdag = ctx.consensus.get_ghostdag_data(block.header.hash).unwrap();
        let outputs = &block.transactions[0].outputs;
        assert!(outputs.len() as u64 <= payout_outputs_limit(config.ghostdag_k() as u64));
        let to_steady = outputs.iter().filter(|output| output.script_public_key == steady.script_public_key).count();
        if crosses_reward_payout_interval(ghostdag.blue_score, ghostdag.mergeset_blues.len() as u64, PAYOUT_EVERY) {
            assert_eq!(to_steady, 1, "one coin for all it found since the last set block");
            at_set_blocks += 1;
        } else if !outputs.is_empty() {
            // The list was full: the scripts owed one block each are paid, the steady miner's stays
            assert_eq!(to_steady, 0, "the block at blue score {} pays the steady miner early", ghostdag.blue_score);
            assert!(
                outputs.iter().all(|output| of_one_block.contains(&output.value)),
                "{:?}",
                outputs.iter().map(|o| o.value).collect::<Vec<_>>()
            );
            from_a_full_list += 1;
        }
    }
    assert_eq!(at_set_blocks, 3);
    assert!(from_a_full_list >= 3, "the list filled {from_a_full_list} times");
}
