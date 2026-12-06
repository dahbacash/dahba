//! Proof of work, checked for real. Most tests run on a network that skips the check; this one does not.

use kaspa_consensus::consensus::test_consensus::TestConsensus;
use kaspa_consensus_core::{
    api::ConsensusApi,
    blockstatus::BlockStatus,
    coinbase::MinerData,
    config::{ConfigBuilder, params::DEVNET_PARAMS},
    errors::block::RuleError,
    tx::ScriptPublicKey,
};
use kaspa_pow::State;

#[tokio::test]
async fn a_block_needs_dahba_proof_of_work() {
    // The development network checks proof of work and starts at an easy difficulty
    let config = ConfigBuilder::new(DEVNET_PARAMS).build();
    assert!(!config.params.skip_proof_of_work);
    let tc = TestConsensus::new(&config);
    let wait_handles = tc.init();

    let mut block = tc.build_block_with_parents_and_transactions(1.into(), vec![config.genesis.hash], vec![]);
    let state = State::new(&block.header);
    let wrong = (0..).find(|&nonce| !state.check_pow(nonce).0).unwrap();
    let right = (0..).find(|&nonce| state.check_pow(nonce).0).unwrap();

    // The header's hash is its name in these tests, so setting the nonce does not rename the block
    block.header.nonce = wrong;
    let verdict = tc.validate_and_insert_block(block.clone().to_immutable()).virtual_state_task.await;
    assert!(matches!(verdict, Err(RuleError::InvalidPoW)), "{verdict:?}");

    // A block that is right in every other way too
    let miner_data = MinerData::new(ScriptPublicKey::from_vec(0, vec![0x51]), vec![]);
    let mut block = tc.build_utxo_valid_block_with_parents(2.into(), vec![config.genesis.hash], miner_data, vec![]);
    let state = State::new(&block.header);
    block.header.nonce = (right..).find(|&nonce| state.check_pow(nonce).0).unwrap();
    let verdict = tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
    assert!(matches!(verdict, Ok(BlockStatus::StatusUTXOValid)), "{verdict:?}");

    tc.shutdown(wait_handles);
}
