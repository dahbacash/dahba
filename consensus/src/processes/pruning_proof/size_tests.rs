//! A pruning proof that is too large is not built (see `MOST_HEADERS_OF_A_PROOF_LEVEL`).

use super::MOST_HEADERS_OF_A_PROOF_LEVEL;
use crate::{
    consensus::test_consensus::TestConsensus,
    model::stores::pruning::{PruningProofDescriptor, PruningStoreReader},
};
use kaspa_consensus_core::{
    api::ConsensusApi,
    config::{ConfigBuilder, params::DEVNET_PARAMS},
    errors::consensus::ConsensusError,
};

/// A descriptor of the first block's proof with `headers_of_level_0` headers at level 0
fn descriptor(tc: &TestConsensus, headers_of_level_0: u64) -> PruningProofDescriptor {
    let first = tc.params().genesis.hash;
    let levels = tc.params().max_block_level as usize + 1;
    let mut counts = vec![1; levels];
    counts[0] = headers_of_level_0;
    PruningProofDescriptor::new(first, vec![first; levels], vec![first; levels], counts)
}

#[test]
fn a_proof_of_the_first_block_is_built() {
    let config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().build();
    let tc = TestConsensus::new(&config);
    let consensus = tc.consensus_clone();
    let proof = consensus.get_pruning_point_proof().expect("the first block is its own proof");
    assert_eq!(proof.len(), tc.params().max_block_level as usize + 1);
    assert!(proof.iter().all(|level| level.len() == 1 && level[0].hash == tc.params().genesis.hash));
}

#[test]
fn a_proof_with_too_many_headers_at_a_level_is_not_built_and_not_looked_for_again() {
    let config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().build();
    let tc = TestConsensus::new(&config);
    let consensus = tc.consensus_clone();
    let store = consensus.storage.pruning_point_store.clone();
    assert_eq!(store.read().pruning_point().unwrap(), tc.params().genesis.hash);

    // What a node keeps of a proof it built: here one whose level 0 is past the most headers
    store.write().set_pruning_proof_descriptor(descriptor(&tc, MOST_HEADERS_OF_A_PROOF_LEVEL + 1)).unwrap();
    let turned_down = |result| match result {
        Err(ConsensusError::ProofNotBuilt(why)) => why,
        other => panic!("the proof is not built, yet: {:?}", other.map(|_| "a proof")),
    };
    let why = turned_down(consensus.get_pruning_point_proof());
    assert_eq!(why, format!("level 0 of the proof takes more than {MOST_HEADERS_OF_A_PROOF_LEVEL} headers"));

    // The answer is kept for the pruning point: the next one who asks costs the node nothing.
    // Shown by what is stored now being a proof that would be built
    store.write().set_pruning_proof_descriptor(descriptor(&tc, 1)).unwrap();
    assert_eq!(turned_down(consensus.get_pruning_point_proof()), why);
}
