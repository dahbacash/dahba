//! Leaves the chain's places beside a node (see the library).
//!
//!   PLACER_NODE      the node's wallet port (Borsh), ws://127.0.0.1:27110 if not said
//!   PLACER_NETWORK   mainnet (if not said), testnet or devnet
//!   PLACER_DIR       the folder the node hands the chain's places out of: "chain" inside its
//!                    folder of places (`--walletplaces`)
//!   PLACER_STALE     1 to leave places beside a node that does not call itself level with the
//!                    network: for a test on a copy of a chain, which no node adds blocks to, or
//!                    on a network of one node, which has no peers to be level with
//!
//! It holds no secret and asks for none: the phrase of its wallet is made anew at every start and
//! written nowhere, so nobody is ever paid at it, and what it leaves holds no key and no address.

use dahba_placer::{EVERY, leave, newest, tidy};
use dahba_wallet::{State, Wallet, new_phrase};
use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use std::{env, path::PathBuf, process::exit, time::Duration};

/// How far under the node's newest block the wallet reads, in blue score: ten seconds of blocks,
/// which leave the chain only when the network was split
const DEPTH: u64 = 100;
/// How long it rests when it has read everything
const RESTS: Duration = Duration::from_secs(1);
/// And when the node could not be asked, or is not level with the network
const WAITS: Duration = Duration::from_secs(5);
/// Places that no longer stay are taken out after this many were left
const TIDIES_EVERY: u32 = 30;

fn setting(name: &str, default: &str) -> String {
    env::var(name).ok().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| default.to_owned())
}

fn stop(why: &str) -> ! {
    eprintln!("{why}");
    exit(2)
}

fn network() -> (NetworkType, NetworkId) {
    match setting("PLACER_NETWORK", "mainnet").to_lowercase().as_str() {
        "mainnet" => (NetworkType::Mainnet, NetworkId::new(NetworkType::Mainnet)),
        "testnet" => (NetworkType::Testnet, NetworkId::with_suffix(NetworkType::Testnet, 10)),
        "devnet" => (NetworkType::Devnet, NetworkId::new(NetworkType::Devnet)),
        _ => stop("PLACER_NETWORK is mainnet, testnet or devnet."),
    }
}

#[tokio::main]
async fn main() {
    let (kind, id) = network();
    let dir = PathBuf::from(env::var("PLACER_DIR").unwrap_or_else(|_| stop("PLACER_DIR names the folder the places go into.")));
    let node = setting("PLACER_NODE", "ws://127.0.0.1:27110");
    let rpc = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(node.as_str()), None, Some(id), None)
        .unwrap_or_else(|why| stop(&format!("PLACER_NODE is not a node's address: {why}")));
    // The node may start after this program, and stop under it: the client goes on trying
    let options = ConnectOptions { block_async_connect: false, strategy: ConnectStrategy::Retry, ..Default::default() };
    if let Err(why) = rpc.connect(Some(options)).await {
        stop(&format!("the connection to the node could not be set up: {why}"));
    }

    // It goes on from the last place it left, where that can still be read
    let (mut left, state) = match newest(&dir).and_then(|(left, bytes)| Some((left, Wallet::chain_place_state(kind, &bytes)?))) {
        Some((left, state)) => (left, state),
        None => (0, State::default()),
    };
    let phrase = new_phrase(24).unwrap_or_else(|why| stop(&why.to_string()));
    let open = |state: State| {
        let mut wallet = Wallet::new(&phrase, kind, state).unwrap_or_else(|why| stop(&why.to_string()));
        // No block reward is ever this phrase's: it passes over the blocks that hold nothing else
        wallet.pass_over_rewards(true);
        wallet.stay_behind(DEPTH);
        wallet
    };
    let mut wallet = open(state);
    println!("leaving the chain's places of {id} in {}, from blue score {left}", dir.display());

    let stale = setting("PLACER_STALE", "") == "1";
    let mut since_tidied = 0;
    loop {
        // A node that is not level with the network has an old chain: nothing is left of that
        let level = rpc.get_server_info().await.is_ok_and(|node| node.is_synced || stale);
        let more = match level {
            true => wallet.sync_step(&rpc).await.map(|(_, more)| more),
            false => Ok(false),
        };
        match more {
            // More to read: at once
            Ok(true) => continue,
            Ok(false) if level => {}
            _ => {
                tokio::time::sleep(WAITS).await;
                continue;
            }
        }
        if wallet.state.blue_score >= left.saturating_add(EVERY)
            && let Some(place) = wallet.chain_place()
        {
            // Every wallet made new builds on this tree: left only if it is the chain's
            match wallet.tree_is_the_chains_now(&rpc).await {
                Some(true) => match leave(&dir, &place) {
                    Ok(()) => {
                        left = place.blue_score;
                        since_tidied += 1;
                    }
                    Err(why) => eprintln!("a place could not be written: {why}"),
                },
                Some(false) => {
                    eprintln!("the tree read up to blue score {} is not the chain's: the chain is read again", place.blue_score);
                    wallet = open(State::default());
                    continue;
                }
                // The node cannot say for that block: asked again after the next blocks
                None => {}
            }
            if since_tidied >= TIDIES_EVERY {
                tidy(&dir);
                since_tidied = 0;
            }
        }
        tokio::time::sleep(RESTS).await;
    }
}
