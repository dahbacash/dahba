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
    assert_eq!(ctx.consensus.get_block_status(other_tip(20)), Some(BlockStatus::StatusUTXOPendingVerification), "a block all the same");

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
