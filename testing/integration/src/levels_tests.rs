//! Real nodes over the switch of the count of block levels (`Params::more_levels_activation`), on
//! a network that prunes after a few hundred blocks.
//!
//! Before the switch no block is above level 0, as on the main network before its own. A node of
//! the count before follows the chain up to the switch and is left behind a few blocks past it;
//! started again as a node of the present count, it sees that its chain is one of the count
//! before, deletes it and takes the network's. Once the pruning point is past the switch, a node
//! with nothing joins through the pruning proof.

use crate::{
    common::{daemon::Daemon, utils::wait_for},
    shielded_tests::daemons::{args, connect, mine},
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_GENESIS;
use kaspa_consensus_core::{config::params::ForkActivation, header::Header};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::path::PathBuf;

/// The block whose level is the first to be counted from the higher figure
const SWITCH: u64 = 150;

/// The arguments of a node on the small network, with the count of levels of before the switch
/// throughout (`more_levels` never) or the switch
fn node_args(name: &str, more_levels: ForkActivation) -> Args {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
    let mut params: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base).unwrap()).unwrap();
    // With no work asked for, a block's hash has 256 bits, give or take a few: level 0 for every
    // block counted from 128, and one block in eight above it counted from 254
    params["max_block_level"] = 254.into();
    params["max_block_level_before"] = 128.into();
    params["more_levels_activation"] = serde_json::to_value(more_levels).unwrap();
    let path = std::env::temp_dir().join(format!("dahba-levels-test-{}-{name}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_string(&params).unwrap()).unwrap();
    Args { override_params_file: Some(path.to_string_lossy().to_string()), ..args() }
}

async fn sink(client: &GrpcClient) -> Hash {
    client.get_block_dag_info().await.unwrap().sink
}

async fn header(client: &GrpcClient, hash: Hash) -> Header {
    (&client.get_block(hash, false).await.unwrap().header).try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn nodes_go_over_the_switch_of_the_count_of_levels() {
    kaspa_core::log::try_init_logger("INFO");
    let switch = ForkActivation::new(SWITCH);
    let address = Address::new(kaspa_consensus_core::network::NetworkType::Simnet.into(), Version::PubKey, &[0; 32]);

    // A node of the present rules starts the chain, and a node of the rules before follows it
    let mut first = Daemon::new_random_with_args(node_args("first", switch), 10);
    let client1 = first.start().await;
    let old_dir = tempfile::tempdir().unwrap();
    let mut old = Daemon::new_in_dir(node_args("old", ForkActivation::never()), old_dir.path(), 10);
    let old_client = old.start().await;
    connect(&old_client, &first).await;
    let under = mine(&client1, &[&old_client], &address, SWITCH - 10).await;
    assert_eq!(header(&client1, under).await.parents_by_level.expanded_len(), 1, "a block under the switch is above level 0");

    // Over the switch. Blocks now name parents above level 0, and the node of before stays behind
    let over = mine(&client1, &[], &address, 110).await;
    assert!(header(&client1, over).await.parents_by_level.expanded_len() > 1, "no block from the switch on is above level 0");
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let stayed_at = header(&old_client, sink(&old_client).await).await;
    assert_ne!(stayed_at.hash, over, "the node of the rules before followed the chain over the switch");
    assert!(stayed_at.daa_score >= SWITCH - 10, "the node of the rules before stayed at block {}", stayed_at.daa_score);

    // It goes on by itself, as the miner of an app that was not updated does
    mine(&old_client, &[], &address, 80).await;
    old_client.disconnect().await.unwrap();
    old.shutdown();
    drop(old);

    // Updated: the same data under the present rules. The chain of before is deleted, and the
    // node takes the network's from its first block
    let mut updated = Daemon::new_in_dir(node_args("updated", switch), old_dir.path(), 10);
    let updated_client = updated.start().await;
    assert_eq!(sink(&updated_client).await, SIMNET_GENESIS.hash, "the chain of the rules before was kept");
    connect(&updated_client, &first).await;
    wait_for(100, 300, || async { sink(&updated_client).await == over }, "the updated node did not take the network's chain").await;

    // The chain grows, with the updated node checking every block, until the pruning point is
    // well past the switch
    let tip = mine(&client1, &[&updated_client], &address, 600).await;
    let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
    assert!(header(&client1, pruning_point).await.daa_score > SWITCH + 300, "the pruning point did not move past the switch");

    // A node with nothing joins through the proof: it holds nothing of before the pruning point
    let mut joiner = Daemon::new_random_with_args(node_args("joiner", switch), 10);
    let joiner_client = joiner.start().await;
    connect(&joiner_client, &first).await;
    wait_for(100, 300, || async { sink(&joiner_client).await == tip }, "the new node did not join").await;
    assert_eq!(joiner_client.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);
    assert!(joiner_client.get_block(under, false).await.is_err(), "the new node took the chain from its first block");

    // It mines on the chain it took, and the others accept its block
    mine(&joiner_client, &[&client1, &updated_client], &address, 1).await;

    for client in [&client1, &updated_client, &joiner_client] {
        client.disconnect().await.unwrap();
    }
    for daemon in [&mut first, &mut updated, &mut joiner] {
        daemon.shutdown();
    }
}
