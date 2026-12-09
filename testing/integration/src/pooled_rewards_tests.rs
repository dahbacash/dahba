//! Real nodes over the switch to rewards that are added up (`Params::pooled_rewards_activation`),
//! on a network that prunes after a few hundred blocks and pays the rewards owed every sixty.
//!
//! Under the switch every block pays the block before it. From the switch on a block pays
//! nothing, and the block that reaches a multiple of sixty pays the miner one coin for all the
//! blocks since the last. A node of the rules before follows the chain up to the switch and no
//! further; started again as a node of the present rules, it sees that its chain is one of the
//! rules before, deletes it and takes the network's. Once the pruning point is past the switch a
//! node with nothing joins through the pruning proof, the list of rewards owed with it, and the
//! blocks it then mines pay what the others expect.

use crate::{
    common::{daemon::Daemon, utils::wait_for},
    shielded_tests::daemons::{args, connect},
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_GENESIS;
use kaspa_consensus_core::{config::params::ForkActivation, header::Header, shielded::crosses_reward_payout_interval};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::pay_to_address_script;
use kaspad_lib::args::Args;
use std::{path::PathBuf, time::Duration};

/// The first block that pays nothing by itself. The whole chain stays well under a thousand
/// blocks: found as fast as a test finds them, more would take the work asked for past what a
/// block's work is counted in.
const SWITCH: u64 = 60;
/// The blue score between two payouts
const PAYOUT_EVERY: u64 = 60;

/// The arguments of a node on the small network, of the rules before throughout (`pooled` never)
/// or with the switch
fn node_args(name: &str, pooled: ForkActivation) -> Args {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
    let mut params: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base).unwrap()).unwrap();
    params["pooled_rewards_activation"] = serde_json::to_value(pooled).unwrap();
    params["reward_payout_interval"] = PAYOUT_EVERY.into();
    let path = std::env::temp_dir().join(format!("dahba-pooled-test-{}-{name}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_string(&params).unwrap()).unwrap();
    Args { override_params_file: Some(path.to_string_lossy().to_string()), ..args() }
}

async fn sink(client: &GrpcClient) -> Hash {
    client.get_block_dag_info().await.unwrap().sink
}

/// A block as its miner got it from the node: what tells whether it pays, and what it pays
struct Mined {
    hash: Hash,
    daa_score: u64,
    blue_score: u64,
    /// The subsidy the block says it brings
    subsidy: u64,
    /// What its coinbase transaction pays the miner's address
    pays: Vec<u64>,
    /// How many outputs the coinbase transaction has in all
    outputs: usize,
}

/// Mines `count` blocks on `miner`, one on another, waits for every node to be on each and adds
/// them to `chain`
async fn mine(miner: &GrpcClient, others: &[&GrpcClient], address: &Address, count: u64, chain: &mut Vec<Mined>) -> Hash {
    let script = pay_to_address_script(address);
    for _ in 0..count {
        let template = miner.get_block_template(address.clone(), vec![]).await.unwrap();
        let header: Header = (&template.block.header).try_into().unwrap();
        let coinbase = &template.block.transactions[0];
        chain.push(Mined {
            hash: header.hash,
            daa_score: header.daa_score,
            blue_score: header.blue_score,
            subsidy: u64::from_le_bytes(coinbase.payload[8..16].try_into().unwrap()),
            pays: coinbase.outputs.iter().filter(|output| output.script_public_key == script).map(|output| output.value).collect(),
            outputs: coinbase.outputs.len(),
        });
        miner.submit_block(template.block, false).await.unwrap();
        for client in [miner].into_iter().chain(others.iter().copied()) {
            let mut waited = 0;
            while sink(client).await != header.hash {
                tokio::time::sleep(Duration::from_millis(2)).await;
                waited += 1;
                assert!(waited < 5000, "a node did not reach the mined block");
            }
        }
    }
    chain.last().unwrap().hash
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn nodes_go_over_the_switch_to_rewards_that_are_added_up() {
    kaspa_core::log::try_init_logger("INFO");
    let switch = ForkActivation::new(SWITCH);
    let address = Address::new(kaspa_consensus_core::network::NetworkType::Simnet.into(), Version::PubKey, &[7; 32]);
    let mut chain = Vec::new();

    // A node of the present rules starts the chain, and a node of the rules before follows it
    let mut first = Daemon::new_random_with_args(node_args("first", switch), 10);
    let client1 = first.start().await;
    let old_dir = tempfile::tempdir().unwrap();
    let mut old = Daemon::new_in_dir(node_args("old", ForkActivation::never()), old_dir.path(), 10);
    let old_client = old.start().await;
    connect(&old_client, &first).await;
    mine(&client1, &[&old_client], &address, SWITCH - 10, &mut chain).await;
    assert!(chain.iter().skip(2).all(|block| block.pays.len() == 1), "under the switch every block pays the one before it");

    // Over the switch: the node of before stays behind
    let over = mine(&client1, &[], &address, 110, &mut chain).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let stayed_at: Header = (&old_client.get_block(sink(&old_client).await, false).await.unwrap().header).try_into().unwrap();
    assert_ne!(stayed_at.hash, over, "the node of the rules before followed the chain over the switch");
    assert!(stayed_at.daa_score >= SWITCH - 10 && stayed_at.daa_score < SWITCH, "it stayed at block {}", stayed_at.daa_score);

    // It goes on by itself, as the miner of an app that was not updated does, with blocks that
    // each pay the blocks they merge
    let mut of_before = Vec::new();
    mine(&old_client, &[], &address, 80, &mut of_before).await;
    assert!(of_before.iter().all(|block| !block.pays.is_empty()));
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
    let tip = mine(&client1, &[&updated_client], &address, 350, &mut chain).await;
    let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
    let pruned_to: Header = (&client1.get_block(pruning_point, false).await.unwrap().header).try_into().unwrap();
    assert!(pruned_to.daa_score > SWITCH + 100, "the pruning point did not move past the switch");

    // A node with nothing joins through the proof: it holds nothing of before the pruning point,
    // and the list of rewards owed came with the UTXO set
    let mut joiner = Daemon::new_random_with_args(node_args("joiner", switch), 10);
    let joiner_client = joiner.start().await;
    connect(&joiner_client, &first).await;
    wait_for(100, 300, || async { sink(&joiner_client).await == tip }, "the new node did not join").await;
    assert_eq!(joiner_client.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);
    assert!(joiner_client.get_block(chain[5].hash, false).await.is_err(), "the new node took the chain from its first block");

    // It mines on the chain it took, over two payouts, and the others follow its blocks: what
    // they pay is what the others worked out for themselves
    mine(&joiner_client, &[&client1, &updated_client], &address, 2 * PAYOUT_EVERY + 5, &mut chain).await;

    // Block by block: from the switch on a block pays at the set blocks alone, one coin
    let (mut paying, mut silent) = (0, 0);
    for block in chain.iter().filter(|block| block.daa_score >= SWITCH) {
        if crosses_reward_payout_interval(block.blue_score, 1, PAYOUT_EVERY) {
            assert_eq!((block.pays.len(), block.outputs), (1, 1), "the block at blue score {} pays one coin", block.blue_score);
            paying += 1;
        } else {
            assert_eq!(block.outputs, 0, "the block at blue score {} pays nothing", block.blue_score);
            silent += 1;
        }
    }
    // One payout for every multiple of the interval the chain passed under the rule
    let first_under_the_rule = chain.iter().find(|block| block.daa_score >= SWITCH).unwrap().blue_score;
    let multiples = chain.last().unwrap().blue_score / PAYOUT_EVERY - (first_under_the_rule - 1) / PAYOUT_EVERY;
    assert_eq!(paying, multiples as usize);
    assert!(paying >= 8);
    assert!(silent > 500);

    // What the miner holds: the coins of the blocks under the switch and one for each payout, and
    // in them every reward up to the last payout, to the unit. A coinbase transaction is in the
    // UTXO set once the next block accepts it, and a payout holds the rewards of the blocks up to
    // two before its own (the block before it is added to the list by the payout block itself).
    let accepted = &chain[..chain.len() - 1];
    let last_payout = accepted.iter().rposition(|block| block.daa_score >= SWITCH && !block.pays.is_empty()).unwrap();
    let earned: u64 = chain[..last_payout - 1].iter().map(|block| block.subsidy).sum();
    let paid: u64 = accepted.iter().flat_map(|block| block.pays.iter()).sum();
    assert_eq!(paid, earned, "the coins paid are the rewards earned");
    for client in [&client1, &updated_client, &joiner_client] {
        assert_eq!(client.get_balance_by_address(address.clone()).await.unwrap(), paid);
    }
    let coins = client1.get_utxos_by_addresses(vec![address.clone()]).await.unwrap().len();
    assert_eq!(coins, accepted.iter().map(|block| block.pays.len()).sum::<usize>());
    let under = chain.iter().filter(|block| block.daa_score < SWITCH).count();
    assert!(coins <= under + paying, "{coins} coins from {} blocks", chain.len());

    for client in [&client1, &updated_client, &joiner_client] {
        client.disconnect().await.unwrap();
    }
    for daemon in [&mut first, &mut updated, &mut joiner] {
        daemon.shutdown();
    }
}

/// A wallet that mines on a network like the main one, where rewards are private and added up:
/// it holds one coin for each payout and not one for each block, to the unit what its blocks
/// earned, and it can spend them from the next block on that anchors the tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_wallet_that_mines_holds_a_coin_for_each_payout_and_spends_it() {
    use dahba_wallet::{Source, State, Wallet, new_phrase};
    use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType, shielded::REWARD_ANCHOR_INTERVAL};

    kaspa_core::log::try_init_logger("INFO");
    const RULE_FROM: u64 = 5;
    let params = serde_json::json!({
        "public_rewards": false,
        "pooled_rewards_activation": ForkActivation::new(RULE_FROM),
        "reward_payout_interval": PAYOUT_EVERY,
    });
    let path = std::env::temp_dir().join(format!("dahba-pooled-wallet-test-{}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_string(&params).unwrap()).unwrap();
    let mut kaspad =
        Daemon::new_random_with_args(Args { override_params_file: Some(path.to_string_lossy().to_string()), ..args() }, 10);
    let client = kaspad.start().await;

    let mut alice = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let nobody = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    // A miner names one address for a while, and so do these two
    let (address, blank) = (alice.reward_addresses().next(), nobody.reward_addresses().next());

    // Alice mines past three payouts, and somebody else mines on until a little before the block
    // that anchors what the last two paid
    let mut chain = Vec::new();
    mine(&client, &[], &address, 3 * PAYOUT_EVERY + 5, &mut chain).await;
    let before_the_mark = 2 * REWARD_ANCHOR_INTERVAL - 3;
    assert!(chain.last().unwrap().blue_score < before_the_mark);
    let mut others = Vec::new();
    mine(&client, &[], &blank, before_the_mark - chain.last().unwrap().blue_score, &mut others).await;
    alice.sync(&client).await.unwrap();
    assert_eq!(alice.state.blue_score, before_the_mark);

    // What the blocks paid her: every one under the rule's first block the block before it, and
    // from there on the three payout blocks alone
    let under_the_rule: Vec<_> = chain.iter().filter(|block| block.daa_score >= RULE_FROM && !block.pays.is_empty()).collect();
    assert_eq!(under_the_rule.len(), 3);
    let coins: usize = chain.iter().map(|block| block.pays.len()).sum();
    let paid: u64 = chain.iter().flat_map(|block| block.pays.iter()).sum();
    assert!(coins <= RULE_FROM as usize + 3, "{coins} coins from {} blocks", chain.len());
    assert_eq!(alice.state.notes.len(), coins);
    assert_eq!(alice.balance().private, paid);
    assert!(paid >= 3 * (PAYOUT_EVERY - 5) * SOMPI_PER_KASPA, "{paid}");
    // The blocks she found after the last payout are owed to her and not paid yet
    let earned: u64 = chain.iter().map(|block| block.subsidy).sum();
    assert!(earned > paid);

    // Spendable so far: what entered the tree before the first mark. The payouts after it wait for
    // the second mark, which is a block that pays nothing itself.
    let anchored: u64 =
        chain.iter().filter(|block| block.blue_score < REWARD_ANCHOR_INTERVAL).flat_map(|block| block.pays.iter()).sum();
    assert!(anchored > 0 && anchored < paid);
    assert_eq!(alice.balance().private_spendable, anchored);
    mine(&client, &[], &blank, 4, &mut others).await;
    alice.sync(&client).await.unwrap();
    assert!(others.iter().all(|block| block.outputs == 0), "the blocks around the mark pay nothing");
    assert_eq!(alice.balance().private_spendable, paid);

    // And she spends from a payout: thirty coins to Bob, privately
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let destination = alice.parse_destination(&bob.private_address()).unwrap();
    let plan = alice.plan(Source::Private, destination, 30 * SOMPI_PER_KASPA, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    mine(&client, &[], &blank, 2, &mut others).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert_eq!(bob.balance().private, 30 * SOMPI_PER_KASPA);
    assert_eq!(alice.balance().private, paid - 30 * SOMPI_PER_KASPA - plan.fee);

    client.disconnect().await.unwrap();
    kaspad.shutdown();
}
