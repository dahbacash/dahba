//! A network that counts its blocks' levels from a higher figure from a set block on
//! (`Params::more_levels_activation`).
//!
//! Before the switch no block is above level 0 here, as on the main network before its own, and
//! the proof of a pruning point holds every header of the chain. Past the switch the blocks
//! spread over the levels, and the proof of a pruning point that is well past it holds a part of
//! the chain, which a node with nothing takes.

use crate::consensus::test_consensus::TestConsensus;
use kaspa_consensus_core::{
    api::ConsensusApi,
    config::{
        Config, ConfigBuilder,
        params::{DEVNET_PARAMS, ForkActivation},
    },
    header::Header,
    pruning::PruningProofMetadata,
};
use kaspa_hashes::Hash;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The block whose level is the first to be counted from the higher figure
const SWITCH: u64 = 300;
const BLOCKS: u64 = 1_200;
const PRUNING_DEPTH: u64 = 100;

fn config(more_levels: ForkActivation) -> Config {
    ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.finality_depth = 2;
            p.mergeset_size_limit = 2;
            p.ghostdag_k = 2;
            p.merge_depth = 3;
            p.pruning_depth = PRUNING_DEPTH;
            p.pruning_proof_m = 16;
            // With no work asked for, a block's hash has 256 bits, give or take a few: level 0
            // for every block counted from 128, and one block in eight above it counted from 254
            p.max_block_level = 254;
            p.max_block_level_before = 128;
            p.more_levels_activation = more_levels;
        })
        .build()
}

/// A chain of `BLOCKS` blocks, one on another, on a node that prunes. Returns the node once its
/// pruning point is past the switch, with the headers of the chain.
async fn chain(config: &Config) -> (TestConsensus, Vec<Arc<Header>>) {
    let tc = TestConsensus::new(config);
    let wait_handles = tc.init();
    let mut tip = config.genesis.hash;
    let mut headers = Vec::new();
    for i in 1..=BLOCKS {
        let hash: Hash = i.into();
        tc.add_empty_utxo_valid_block_with_parents(hash, vec![tip]).await.unwrap();
        headers.push(tc.get_header(hash).unwrap());
        tip = hash;
    }
    let started = Instant::now();
    while tc.get_header(tc.pruning_point()).unwrap().daa_score < BLOCKS - 2 * PRUNING_DEPTH {
        assert!(started.elapsed() < Duration::from_secs(30), "the pruning point did not move");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The handles are not waited for: the node goes on to the end of the test
    std::mem::forget(wait_handles);
    (tc, headers)
}

#[tokio::test]
async fn blocks_name_their_parents_at_the_levels_they_reach_from_the_switch_on() {
    let config = config(ForkActivation::new(SWITCH));
    let (_tc, headers) = chain(&config).await;
    let levels = config.block_levels();
    let level_of = |header: &Header| kaspa_pow::calc_block_level(header, levels.counted_from(header));

    // Under the switch, and for the first block from it on, whose parent is under it: level 0
    // alone is written, and every level above it is the first block's
    for header in headers.iter().filter(|header| header.daa_score <= SWITCH) {
        assert_eq!(header.parents_by_level.expanded_len(), 1, "block {} names parents above level 0", header.daa_score);
    }
    assert!(headers.iter().filter(|header| header.daa_score < SWITCH).all(|header| level_of(header) == 0));

    // From there on a block names its parent at every level the parent reaches
    let mut above_level_0 = 0;
    for pair in headers.windows(2).filter(|pair| pair[0].daa_score >= SWITCH) {
        let (parent, block) = (&pair[0], &pair[1]);
        let level = level_of(parent);
        above_level_0 += (level >= 1) as u64;
        for at in 0..=level as usize {
            assert_eq!(block.parents_by_level.get(at), Some(&[parent.hash][..]), "block {} at level {at}", block.daa_score);
        }
    }
    let after = BLOCKS - SWITCH;
    assert!(above_level_0 > after / 16 && above_level_0 < after / 4, "{above_level_0} of {after} blocks are above level 0");
}

#[tokio::test]
async fn the_proof_holds_a_part_of_the_chain_once_the_pruning_point_is_past_the_switch() {
    // No switch: every header from the first block to the pruning point
    let never = config(ForkActivation::never());
    let (tc, _) = chain(&never).await;
    let proof = tc.get_pruning_point_proof().unwrap();
    let pruning_point = tc.get_header(tc.pruning_point()).unwrap();
    assert_eq!(proof.len(), 255);
    assert_eq!(proof[0].len() as u64, pruning_point.blue_score + 1, "the proof holds the whole chain");
    assert_eq!(proof[0][0].hash, never.genesis.hash);

    // With the switch: a part of it
    let switched = config(ForkActivation::new(SWITCH));
    let (tc, _) = chain(&switched).await;
    let proof = tc.get_pruning_point_proof().unwrap();
    let pruning_point = tc.get_header(tc.pruning_point()).unwrap();
    assert!(pruning_point.daa_score > SWITCH + 500);
    assert_eq!(proof.len(), 255);
    let whole = pruning_point.blue_score + 1;
    assert!((proof[0].len() as u64) < whole / 2, "level 0 of the proof holds {} of {whole} headers", proof[0].len());
    assert_ne!(proof[0][0].hash, switched.genesis.hash);
    assert!(proof[0][0].daa_score > SWITCH, "level 0 starts at block {}, under the switch", proof[0][0].daa_score);
    assert_eq!(proof[0].last().unwrap().hash, pruning_point.hash);
    // The levels thin out upward, and the first block stands at the highest
    assert!(proof[1].len() > 16 && proof[1].len() < proof[0].len());
    assert_eq!(proof[254].iter().map(|header| header.hash).collect::<Vec<_>>(), vec![switched.genesis.hash]);

    // A node with nothing takes it
    let fresh = TestConsensus::new(&switched);
    let wait_handles = fresh.init();
    let metadata = PruningProofMetadata::new(pruning_point.blue_work);
    fresh.consensus_clone().validate_pruning_proof(&proof, &metadata).expect("the proof is taken");

    // And a node that counts the levels the old way throughout does not: the headers from the
    // switch on are not at the levels the proof has them at
    let old = TestConsensus::new(&never);
    let old_handles = old.init();
    assert!(old.consensus_clone().validate_pruning_proof(&proof, &metadata).is_err());
    std::mem::forget((wait_handles, old_handles));
}
