//! A network whose first blocks are fixed (`Params::launch_chain`) lets a new node join through a
//! pruning proof only if the proof leads through a later block of the chain that the node names
//! (`Params::checkpoints`). Real nodes, on a network that prunes after a few hundred blocks.

use crate::{
    common::{daemon::Daemon, utils::wait_for},
    shielded_tests::daemons::{args, connect, mine},
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::{SIMNET_GENESIS, SIMNET_PARAMS};
use dahba_wallet::{State, Wallet, holds_the_chain_from, new_phrase};
use kaspa_consensus_core::{config::params::OverrideParams, network::NetworkType};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// The arguments of a node on the small network, with its first blocks and named blocks set
fn node_args(name: &str, launch_chain: &[Hash], checkpoints: &[Hash]) -> Args {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
    let mut params: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base).unwrap()).unwrap();
    params["launch_chain"] = serde_json::to_value(launch_chain).unwrap();
    params["checkpoints"] = serde_json::to_value(checkpoints).unwrap();
    let path = std::env::temp_dir().join(format!("dahba-checkpoint-test-{}-{name}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_string(&params).unwrap()).unwrap();
    Args { override_params_file: Some(path.to_string_lossy().to_string()), ..args() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_new_node_joins_through_a_named_block() {
    kaspa_core::log::try_init_logger("INFO");
    let first_args = node_args("first", &[], &[]);
    let overrides: OverrideParams =
        serde_json::from_str(&std::fs::read_to_string(first_args.override_params_file.as_ref().unwrap()).unwrap()).unwrap();
    let params = SIMNET_PARAMS.override_params(overrides);
    let finality_depth = params.finality_depth();

    // The first node starts the chain, one block on another
    let mut first = Daemon::new_random_with_args(first_args, 10);
    let client1 = first.start().await;
    let address = Address::new(first.network.into(), Version::PubKey, &[0; 32]);
    let mut launch_chain = Vec::new();
    for _ in 0..5 {
        launch_chain.push(mine(&client1, &[], &address, 1).await);
    }

    // The first chain block to reach the finality depth in blue score will be the first pruning
    // point after the genesis block. It is the block to name
    let named = mine(&client1, &[], &address, finality_depth - 5).await;
    assert_eq!(client1.get_block(named, false).await.unwrap().header.blue_score, finality_depth);

    // The chain grows until that block has been the pruning point and a later one is
    mine(&client1, &[], &address, params.pruning_depth() + finality_depth + 50).await;
    let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
    assert_ne!(pruning_point, SIMNET_GENESIS.hash, "the pruning point did not move");
    assert_ne!(pruning_point, named, "the pruning point is still the named block");

    // Three new nodes with the same first blocks: one names no later block, one names a block that
    // is not on the chain, one names the right block
    let other_block = Hash::from_bytes([7; 32]);
    let mut nameless = Daemon::new_random_with_args(node_args("nameless", &launch_chain, &[]), 10);
    let mut misled = Daemon::new_random_with_args(node_args("misled", &launch_chain, &[named, other_block]), 10);
    let mut joiner = Daemon::new_random_with_args(node_args("joiner", &launch_chain, &[named]), 10);
    let nameless_client = nameless.start().await;
    let misled_client = misled.start().await;
    let joiner_client = joiner.start().await;
    // The first two drop the connection as soon as they are offered the chain. That each of the
    // three did reach the first node is seen there: it is watched for who is connected to it.
    let watched = client1.clone();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(HashSet::new()));
    let seen_by_watch = seen.clone();
    let watch = tokio::spawn(async move {
        loop {
            if let Ok(peers) = watched.get_connected_peer_info().await {
                seen_by_watch.lock().unwrap().extend(peers.peer_info.into_iter().map(|peer| peer.id));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let reach_first = async |client: &kaspa_grpc_client::GrpcClient, others: usize| {
        for _ in 0..100 {
            client.add_peer(format!("127.0.0.1:{}", first.p2p_port).try_into().unwrap(), false).await.unwrap();
            for _ in 0..100 {
                if seen.lock().unwrap().len() > others {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
        panic!("a new node did not reach the first one");
    };
    reach_first(&nameless_client, 0).await;
    reach_first(&misled_client, 1).await;
    connect(&joiner_client, &first).await;

    // Only the last one joins
    let target = client1.get_block_dag_info().await.unwrap().sink;
    wait_for(100, 300, || async { joiner_client.get_block_dag_info().await.unwrap().sink == target }, "the new node did not sync")
        .await;
    assert_eq!(joiner_client.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);

    // It mines on the chain it took, and the first node accepts its block
    mine(&joiner_client, &[&client1], &address, 1).await;

    // The other two were offered the chain as well, and still have only the genesis block
    tokio::time::sleep(Duration::from_secs(2)).await;
    watch.abort();
    assert_eq!(seen.lock().unwrap().len(), 3, "the first node saw all three new nodes");
    for (client, name) in [(&nameless_client, "no block"), (&misled_client, "another block")] {
        assert_eq!(client.get_block_dag_info().await.unwrap().sink, SIMNET_GENESIS.hash, "the node that names {name} took the chain");
    }

    for client in [&client1, &nameless_client, &misled_client, &joiner_client] {
        client.disconnect().await.unwrap();
    }
    for daemon in [&mut first, &mut nameless, &mut misled, &mut joiner] {
        daemon.shutdown();
    }
}

/// A node that joined through a named block has nothing of before the block it joined at, even
/// one that keeps every block from there on (as an app's does). A wallet restored on it would
/// show less than it holds, and `holds_the_chain_from` is how an app knows not to read there.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_node_that_joined_late_is_known_not_to_hold_the_first_blocks() {
    kaspa_core::log::try_init_logger("INFO");
    let keeper_args = Args { archival: true, ..node_args("keeper", &[], &[]) };
    let overrides: OverrideParams =
        serde_json::from_str(&std::fs::read_to_string(keeper_args.override_params_file.as_ref().unwrap()).unwrap()).unwrap();
    let params = SIMNET_PARAMS.override_params(overrides);
    let finality_depth = params.finality_depth();

    // The network's node keeps every block. The first rewards are one phrase's.
    let mut keeper = Daemon::new_random_with_args(keeper_args, 10);
    let keeper_client = keeper.start().await;
    let phrase = new_phrase(12).unwrap();
    let rewards = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap().reward_addresses();
    let mut launch_chain = Vec::new();
    for _ in 0..5 {
        launch_chain.push(mine(&keeper_client, &[], &rewards.next(), 1).await);
    }
    let address = Address::new(keeper.network.into(), Version::PubKey, &[0; 32]);
    let named = mine(&keeper_client, &[], &address, finality_depth - 5).await;
    mine(&keeper_client, &[], &address, params.pruning_depth() + finality_depth + 50).await;
    let pruning_point = keeper_client.get_block_dag_info().await.unwrap().pruning_point_hash;
    assert_ne!(pruning_point, SIMNET_GENESIS.hash, "the pruning point did not move");

    // A new node, which keeps every block too, joins through the named block
    let mut joiner = Daemon::new_random_with_args(Args { archival: true, ..node_args("late", &launch_chain, &[named]) }, 10);
    let joiner_client = joiner.start().await;
    connect(&joiner_client, &keeper).await;
    let target = keeper_client.get_block_dag_info().await.unwrap().sink;
    wait_for(100, 300, || async { joiner_client.get_block_dag_info().await.unwrap().sink == target }, "the new node did not sync").await;
    assert_eq!(joiner_client.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);

    // The one holds the chain from its first block, the other does not, and says so
    assert_eq!(holds_the_chain_from(&keeper_client, SIMNET_GENESIS.hash).await, Some(true));
    assert_eq!(holds_the_chain_from(&joiner_client, SIMNET_GENESIS.hash).await, Some(false));

    // What that means for the phrase: all of its rewards on the first node, none of them on the other
    let mut whole = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
    whole.sync(&keeper_client).await.unwrap();
    assert!(!whole.state.partial);
    assert!(whole.balance().private > 0, "the phrase holds nothing of its rewards");
    let mut late = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
    late.sync(&joiner_client).await.unwrap();
    assert!(late.state.partial, "the wallet read the whole chain on a node that does not hold it");
    assert_eq!(late.balance().private, 0);

    for client in [&keeper_client, &joiner_client] {
        client.disconnect().await.unwrap();
    }
    for daemon in [&mut keeper, &mut joiner] {
        daemon.shutdown();
    }
}
