//! The wallet engine against a real node. Run with `--release` (it creates proofs):
//! `cargo test -p kaspa-testing-integration --release wallet`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, connect, mine},
};
use dahba_wallet::{
    Balance, Destination, Error, Kind, MAX_SPENDS, Pace, RewardAddresses, Source, State, Vault, Wallet, format_amount, new_phrase,
    parse_amount,
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{
    block::Block, constants::SOMPI_PER_KASPA, merkle::calc_hash_merkle_root, network::NetworkType, shielded::REWARD_ANCHOR_INTERVAL,
    tx::ScriptPublicKey,
};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::pay_to_address_script;
use kaspad_lib::args::Args;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

const COIN: u64 = SOMPI_PER_KASPA;

/// Mines two blocks (the second accepts what the first carries) and brings the wallets up to date
async fn confirm(client: &GrpcClient, blank_address: &Address, wallets: &mut [&mut Wallet]) {
    mine(client, &[], blank_address, 2).await;
    for wallet in wallets {
        wallet.sync(client).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_public_and_private_payments() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);

    let alice_phrase = new_phrase(24).unwrap();
    assert_eq!(alice_phrase.split(' ').count(), 24);
    let mut alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    assert!(alice.public_address().to_string().starts_with("dahbasim1q"));
    assert!(alice.private_address().starts_with("dahbasim1z"));
    assert_ne!(alice.private_address(), bob.private_address());

    // Alice mines five blocks. A block's reward is paid out by the blocks after it, and can be spent
    // a thousand blocks later.
    mine(&client, &[], &alice.public_address(), 5).await;
    mine(&client, &[], &blank_address, 5).await;
    alice.sync(&client).await.unwrap();
    let mined = alice.balance().public;
    assert!(mined >= 100 * COIN, "{mined}");
    assert_eq!(alice.balance().public_spendable, 0, "fresh rewards cannot be spent yet");
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity()).await;
    alice.sync(&client).await.unwrap();
    assert_eq!(alice.balance(), Balance { public: mined, public_spendable: mined, private: 0, private_spendable: 0 });
    assert!(alice.state.activity.iter().all(|activity| activity.is_coinbase && activity.public > 0));

    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;

    // Public to public
    let plan = alice.plan(Source::Public, Destination::Public(bob.public_address()), 10 * COIN, feerate).unwrap();
    let public_fee = plan.fee;
    // Two signatures, one of them ML-DSA, and the address's script: about eleven thousand grams
    assert!(public_fee > COIN / 200 && public_fee < COIN / 50, "{public_fee}");
    alice.send(&client, &plan).await.unwrap();
    assert!(alice.balance().public_spendable < mined - 10 * COIN, "what the payment uses is set aside at once");
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert_eq!(bob.balance().public, 10 * COIN);
    assert_eq!(alice.balance().public, mined - 10 * COIN - public_fee);
    assert_eq!(alice.state.payments.last().unwrap().public, -((10 * COIN + public_fee) as i64));
    assert_eq!(alice.state.lines().next().unwrap().kind, Kind::Sent, "the payment is the newest line of the history");

    // Public to private: Alice moves 100 coins into her own private balance
    let plan = alice.plan(Source::Public, alice.own_destination(Source::Public), 100 * COIN, feerate).unwrap();
    let shield_fee = plan.fee;
    assert!(shield_fee > public_fee, "a private transaction is heavier, so it costs more");
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice]).await;
    assert_eq!(alice.balance().private, 100 * COIN);
    assert_eq!(alice.balance().public, mined - 110 * COIN - public_fee - shield_fee);
    let moved = alice.state.payments.last().unwrap();
    assert_eq!((moved.public, moved.private), (-((100 * COIN + shield_fee) as i64), (100 * COIN) as i64));

    // Private to private: 30 coins to Bob's private address
    let destination = alice.parse_destination(&bob.private_address()).unwrap();
    let plan = alice.plan(Source::Private, destination, 30 * COIN, feerate).unwrap();
    let private_fee = plan.fee;
    alice.send(&client, &plan).await.unwrap();
    assert_eq!(alice.balance().private_spendable, 0, "her one note is in use");
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert_eq!(bob.balance().private, 30 * COIN);
    assert_eq!(alice.balance().private, 70 * COIN - private_fee);
    assert_eq!(alice.balance().private_spendable, alice.balance().private, "the change came back as a new note");
    assert_eq!(bob.state.payments.last().unwrap().private, (30 * COIN) as i64);
    // A payment to somebody else is not taken for the wallet combining its own pieces
    assert_eq!(alice.state.lines().next().unwrap().kind, Kind::SentPrivately);
    assert_eq!(bob.state.lines().next().unwrap().kind, Kind::ReceivedPrivately);

    // Private to public: Bob takes 12 coins out to his own public address
    let plan = bob.plan(Source::Private, bob.own_destination(Source::Private), 12 * COIN, feerate).unwrap();
    let unshield_fee = plan.fee;
    bob.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    assert_eq!(bob.balance().public, 22 * COIN);
    assert_eq!(bob.balance().private, 18 * COIN - unshield_fee);

    // What cannot be paid, and what cannot be read
    assert!(matches!(
        bob.plan(Source::Private, bob.own_destination(Source::Private), 18 * COIN, feerate),
        Err(Error::InsufficientFunds { .. })
    ));
    assert!(matches!(bob.plan(Source::Public, Destination::Public(alice.public_address()), 0, feerate), Err(Error::ZeroAmount)));
    assert!(matches!(alice.parse_destination("dahba1qqqq"), Err(Error::BadAddress)));
    // The form with a colon is not read, for an address which is otherwise right
    let colon_form = alice.public_address().to_string().replacen('1', ":", 1);
    assert!(matches!(alice.parse_destination(&colon_form), Err(Error::BadAddress)));
    // A text of the private kind which holds no private address is no address of either kind
    let posing = kaspa_addresses::Address::new(alice.public_address().prefix, Version::Shielded, &[0xff; 43]).to_string();
    assert!(posing.starts_with("dahbasim1z"));
    assert!(matches!(alice.parse_destination(&posing), Err(Error::BadAddress)));
    let mainnet_address = Address::new(NetworkType::Mainnet.into(), Version::PubKey, &[1; 32]).to_string();
    assert!(matches!(alice.parse_destination(&mainnet_address), Err(Error::BadAddress)), "an address of another network");

    // Alice moves on to new public addresses, as far as the wallet lets her each time, and is paid
    // there, twice. The second address is further from her first one than a new wallet watches ahead.
    let first_address = alice.public_address();
    let before = alice.balance().public;
    for _ in 0..2 {
        for _ in 0..20 {
            alice.next_public_address().unwrap();
        }
        assert!(matches!(alice.next_public_address(), Err(Error::TooManyUnusedAddresses)));
        let plan = bob.plan(Source::Public, Destination::Public(alice.public_address()), 3 * COIN, feerate).unwrap();
        bob.send(&client, &plan).await.unwrap();
        confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    }
    assert_eq!(alice.balance().public, before + 6 * COIN);

    // Bob sends nearly all his public funds. What would be left is too small for the network to
    // carry as an output, so it goes with the fee. An amount that small cannot be sent at all.
    let all = bob.balance().public_spendable;
    // His funds sit at two quantum-safe addresses, which cost about 0.03 coins to spend
    let plan = bob.plan(Source::Public, Destination::Public(alice.public_address()), all - COIN / 25, feerate).unwrap();
    assert_eq!((plan.change, plan.fee), (0, COIN / 25));
    assert!(matches!(bob.plan(Source::Public, Destination::Public(alice.public_address()), 1000, feerate), Err(Error::TooSmall)));
    bob.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert_eq!(bob.balance().public, 0);
    assert_eq!(alice.balance().public, before + 6 * COIN + all - COIN / 25);

    // Carol is paid at the two kinds of address wallets handed out before: her Schnorr key itself,
    // and the script that asks for a lattice signature beside it. Her wallet finds both and spends
    // each with what it asks for; her change comes back to an address of today's kind, whose
    // second signature is the hash-based one.
    let carol_phrase = new_phrase(12).unwrap();
    let mut carol = Wallet::new(&carol_phrase, NetworkType::Simnet, State::default()).unwrap();
    let [lattice, key] = carol.earlier_public_addresses();
    assert!(key.version == Version::PubKey && lattice.version == Version::ScriptHash);
    assert!(carol.public_address().version == Version::ScriptHash && carol.public_address() != lattice);
    let length = carol.public_address().to_string().len();
    assert!(key.to_string().len() == length && lattice.to_string().len() == length, "the kinds look alike");

    let plan = alice.plan(Source::Public, Destination::Public(key), 7 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut carol]).await;
    assert_eq!(carol.balance().public, 7 * COIN);
    let plan = carol.plan(Source::Public, Destination::Public(bob.public_address()), 3 * COIN, feerate).unwrap();
    let key_fee = plan.fee;
    carol.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob, &mut carol]).await;
    assert_eq!(carol.balance().public, 4 * COIN - key_fee);

    // Her change, at an address of today's kind
    let plan = carol.plan(Source::Public, Destination::Public(bob.public_address()), 2 * COIN, feerate).unwrap();
    let hash_based_fee = plan.fee;
    carol.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob, &mut carol]).await;
    assert_eq!(carol.balance().public, 2 * COIN - key_fee - hash_based_fee);

    // The lattice kind: the largest piece she has, so the next payment spends it
    let plan = alice.plan(Source::Public, Destination::Public(lattice), 5 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut carol]).await;
    assert_eq!(carol.balance().public, 7 * COIN - key_fee - hash_based_fee);
    let plan = carol.plan(Source::Public, Destination::Public(bob.public_address()), COIN, feerate).unwrap();
    let lattice_fee = plan.fee;
    carol.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob, &mut carol]).await;
    assert_eq!(carol.balance().public, 6 * COIN - key_fee - hash_based_fee - lattice_fee);
    assert_eq!(bob.balance().public, 6 * COIN);

    assert!(hash_based_fee > lattice_fee && lattice_fee > key_fee, "the more a spend carries, the more it costs");
    println!(
        "fees at {feerate} a gram: hash-based {hash_based_fee}, lattice {lattice_fee}, key {key_fee}, first public {public_fee}, shield {shield_fee}, private {private_fee}, unshield {unshield_fee}"
    );
    let mut restored = Wallet::new(&carol_phrase, NetworkType::Simnet, State::default()).unwrap();
    restored.sync(&client).await.unwrap();
    assert_eq!(restored.balance(), carol.balance());

    // Dora is paid at her first address and moves on to the next one. Then she closes her wallet
    // and opens it again with what it saved, as the apps do. The hash-based key of the first
    // address is not made again: it comes from what was saved, finds her funds and spends them.
    let dora_phrase = new_phrase(12).unwrap();
    let mut dora = Wallet::new(&dora_phrase, NetworkType::Simnet, State::default()).unwrap();
    let plan = alice.plan(Source::Public, Destination::Public(dora.public_address()), 4 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut dora]).await;
    let second_address = dora.next_public_address().unwrap();
    let saved = bincode::serialize(&dora.state).unwrap();
    let mut dora = Wallet::new(&dora_phrase, NetworkType::Simnet, bincode::deserialize(&saved).unwrap()).unwrap();
    assert_eq!((dora.public_address(), dora.balance().public_spendable), (second_address, 4 * COIN));
    let plan = dora.plan(Source::Public, Destination::Public(bob.public_address()), COIN, feerate).unwrap();
    assert_eq!(plan.fee, hash_based_fee, "one hash-based address pays, as in Carol's payment");
    dora.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob, &mut dora]).await;
    assert_eq!((dora.balance().public, bob.balance().public), (3 * COIN - hash_based_fee, 7 * COIN));

    // Private to somebody else's public address. The pool loses what Alice's private balance
    // loses, as when a wallet combines its own pieces, and one note comes back: it is a payment
    // all the same, and is listed as one.
    let destination = alice.parse_destination(&dora.public_address().to_string()).unwrap();
    let plan = alice.plan(Source::Private, destination, 2 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut dora]).await;
    assert_eq!(dora.balance().public, 5 * COIN - hash_based_fee);
    assert!(!alice.state.payments.last().unwrap().combining, "a payment to a public address is not a combining");
    assert_eq!(alice.state.lines().next().unwrap().kind, Kind::SentPrivately);

    // The seed phrase alone brings everything back, the payments to later addresses included
    let mut restored = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    assert_eq!(restored.public_address(), first_address);
    restored.sync(&client).await.unwrap();
    assert_eq!(restored.balance(), alice.balance());
    assert_eq!(restored.state.activity.len(), alice.state.activity.len());
    assert_eq!(*restored.state.payments, *alice.state.payments);
    assert_eq!(restored.private_address(), alice.private_address());
    assert_eq!(restored.public_address(), alice.public_address(), "it shows the address the old wallet was on");

    // A wallet which stopped at a block the node does not have (the node's data was reset, or the
    // block got too old) reads the chain again
    let stale = State { cursor: Some(Hash::from_u64_word(7)), daa_score: 5, ..Default::default() };
    let mut lost = Wallet::new(&alice_phrase, NetworkType::Simnet, stale).unwrap();
    assert!(lost.sync(&client).await.unwrap());
    assert_eq!(lost.balance(), alice.balance());

    client.disconnect().await.unwrap();
    kaspad.shutdown();
}

/// Mines `count` blocks, each naming a new address for its reward
async fn mine_privately(client: &GrpcClient, rewards: &RewardAddresses, count: u64) {
    for _ in 0..count {
        mine(client, &[], &rewards.next(), 1).await;
    }
}

/// A block the node would build for `address`, changed to name `script` for its reward and nothing
/// else. Proof of work is not checked on the simulation network, so the result is a block a miner
/// could have sent.
async fn block_naming(client: &GrpcClient, address: &Address, script: &ScriptPublicKey) -> Block {
    let block = Block::try_from(client.get_block_template(address.clone(), vec![]).await.unwrap().block).unwrap();
    let mut transactions = block.transactions.as_ref().clone();
    // The coinbase payload: blue score (8 bytes), subsidy (8), then the script as version (2),
    // length (1) and bytes, then whatever the miner adds
    let payload = &transactions[0].payload;
    let extra_data = &payload[19 + payload[18] as usize..];
    let length = u8::try_from(script.script().len()).unwrap();
    transactions[0].payload = [&payload[..16], &script.version().to_le_bytes(), &[length], script.script(), extra_data].concat();
    transactions[0].finalize();
    let mut header = block.header.as_ref().clone();
    header.hash_merkle_root = calc_hash_merkle_root(transactions.iter());
    header.finalize();
    Block::new(header, transactions)
}

/// Mining on a network like the real ones, where a block reward is paid to a private address and to
/// nothing else: the node, the chain as others see it, and the wallet of the miner.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_private_rewards() {
    kaspa_core::log::try_init_logger("INFO");
    // The simulation network lets a miner name a public script, for the tests inherited from Kaspa.
    // This test turns that off, which leaves the rule of the main network.
    let params_path = std::env::temp_dir().join(format!("dahba-private-rewards-{}.json", std::process::id()));
    std::fs::write(&params_path, r#"{"public_rewards": false}"#).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut kaspad = Daemon::new_random_with_args(args.clone(), 10);
    let client = kaspad.start().await;

    let alice_phrase = new_phrase(24).unwrap();
    let mut alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    // Mines the blocks that are only there to move the chain on
    let mut nobody = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let (alice_rewards, blank) = (alice.reward_addresses(), nobody.reward_addresses());

    // No block is built for a public address
    let refused = client.get_block_template(alice.public_address(), vec![]).await.unwrap_err().to_string();
    assert!(refused.contains("shielded addresses only"), "{refused}");

    // Nor is a block taken in which names one, however it was made. Changing the script a block
    // names is fine by itself: the same block naming another private address is accepted.
    let genesis = client.get_block_dag_info().await.unwrap().sink;
    let public = block_naming(&client, &blank.next(), &pay_to_address_script(&alice.public_address())).await;
    assert!(!client.submit_block((&public).into(), false).await.is_ok_and(|answer| answer.report.is_success()));
    let not_an_address = kaspa_consensus_core::shielded::reward_script(&[0xff; 43]);
    let broken = block_naming(&client, &blank.next(), &not_an_address).await;
    assert!(!client.submit_block((&broken).into(), false).await.is_ok_and(|answer| answer.report.is_success()));
    assert_eq!(client.get_block_dag_info().await.unwrap().sink, genesis, "the chain did not move");
    let private = block_naming(&client, &blank.next(), &pay_to_address_script(&blank.next())).await;
    assert!(client.submit_block((&private).into(), false).await.unwrap().report.is_success());
    let mut waited = 0;
    while client.get_block_dag_info().await.unwrap().sink != private.hash() {
        tokio::time::sleep(Duration::from_millis(2)).await;
        waited += 1;
        assert!(waited < 5000, "the block naming another private address was not taken in");
    }

    // Alice mines five blocks, each naming another of her private addresses. A block's reward is paid
    // by the block after it and is in the pool one block later.
    let mut named = HashSet::new();
    for _ in 0..5 {
        let address = alice_rewards.next();
        assert!(address.to_string().starts_with("dahbasim1z") && address.version == Version::Shielded);
        mine(&client, &[], &address, 1).await;
        assert!(named.insert(address), "an address is named once");
    }
    mine_privately(&client, &blank, 2).await;
    alice.sync(&client).await.unwrap();
    let mined = alice.balance().private;
    assert_eq!(alice.state.notes.len(), 5, "a private coin per block");
    assert!(mined >= 5 * COIN, "{mined}");
    assert_eq!(alice.balance(), Balance { public: 0, public_spendable: 0, private: mined, private_spendable: 0 });
    assert!(alice.state.activity.iter().all(|activity| activity.is_coinbase && activity.private > 0 && activity.public == 0));
    let received: HashSet<_> = alice.state.notes.values().map(|note| note.recipient.clone()).collect();
    assert_eq!(received, named.iter().map(|address| address.payload.to_vec()).collect());

    // What everyone sees of a reward is the address its block named and the amount. It is not a
    // coin anyone can look up or spend from: the node has nothing under that address.
    let sink = client.get_block_dag_info().await.unwrap().sink;
    let coinbase = client.get_block(sink, true).await.unwrap().transactions.remove(0);
    let shown = coinbase.outputs[0].verbose_data.as_ref().expect("the output has an address").script_public_key_address.clone();
    assert_eq!(shown.version, Version::Shielded);
    let named: Vec<_> = named.into_iter().collect();
    assert!(client.get_utxos_by_addresses(named.clone()).await.unwrap().is_empty());
    assert_eq!(client.get_balance_by_address(named[0].clone()).await.unwrap(), 0);

    // The rewards can be spent once the chain has recorded a tree root that covers them, which it
    // does every hundred blocks when nobody sends anything private
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL - 1 - alice.state.blue_score).await;
    alice.sync(&client).await.unwrap();
    assert_eq!((alice.state.blue_score, alice.balance().private_spendable), (REWARD_ANCHOR_INTERVAL - 1, 0));
    mine_privately(&client, &blank, 1).await;
    alice.sync(&client).await.unwrap();
    assert_eq!(alice.balance().private_spendable, mined);
    assert_eq!(alice.private_pieces(), 5);

    // Every coin there is sits in the pool, and the node's count of the supply says so. The node
    // counts what its newest block pays as well, which wallets see with the block after it.
    let supply = client.get_coin_supply().await.unwrap().circulating_sompi;
    mine_privately(&client, &blank, 1).await;
    alice.sync(&client).await.unwrap();
    nobody.sync(&client).await.unwrap();
    assert_eq!(alice.balance().private + nobody.balance().private, supply);

    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let confirm = async |wallets: &mut [&mut Wallet]| {
        mine_privately(&client, &blank, 2).await;
        for wallet in wallets {
            wallet.sync(&client).await.unwrap();
        }
    };

    // Private to public, out of a reward: Bob is paid ten coins at a public address
    let plan = alice.plan(Source::Private, Destination::Public(bob.public_address()), 10 * COIN, feerate).unwrap();
    let unshield_fee = plan.fee;
    alice.send(&client, &plan).await.unwrap();
    confirm(&mut [&mut alice, &mut bob]).await;
    assert_eq!(bob.balance().public, 10 * COIN);
    assert_eq!(alice.balance().private, mined - 10 * COIN - unshield_fee);
    // The chain block that accepts a private transaction records the new root at once, so the change is ready
    assert_eq!(alice.balance().private_spendable, alice.balance().private);

    // Private to private
    let destination = alice.parse_destination(&bob.private_address()).unwrap();
    let plan = alice.plan(Source::Private, destination, 30 * COIN, feerate).unwrap();
    let private_fee = plan.fee;
    alice.send(&client, &plan).await.unwrap();
    confirm(&mut [&mut alice, &mut bob]).await;
    assert_eq!(bob.balance().private, 30 * COIN);
    assert_eq!(alice.balance().private, mined - 40 * COIN - unshield_fee - private_fee);

    // Alice mines twenty more blocks. Bob's next private payment makes the chain record a root, which
    // covers her new rewards too.
    mine_privately(&client, &alice_rewards, 20).await;
    mine_privately(&client, &blank, 2).await;
    let plan = bob.plan(Source::Private, bob.own_destination(Source::Private), COIN, feerate).unwrap();
    bob.send(&client, &plan).await.unwrap();
    confirm(&mut [&mut alice, &mut bob]).await;
    let before = alice.balance();
    assert_eq!(before.private_spendable, before.private);
    let pieces = alice.private_pieces();
    assert!(pieces >= 24, "{pieces}");

    // Her funds are in more pieces than one payment can use. The wallet says how much one can carry,
    // and that much it can plan.
    let nearly_all = before.private - COIN;
    let Err(Error::TooManyPieces { pieces: counted, most }) =
        alice.plan(Source::Private, Destination::Public(bob.public_address()), nearly_all, feerate)
    else {
        panic!("a payment of more than {MAX_SPENDS} pieces was planned");
    };
    assert_eq!(counted, pieces);
    let most = parse_amount(&most).unwrap();
    assert!(most < nearly_all && most > 0);
    assert!(alice.plan(Source::Private, Destination::Public(bob.public_address()), most, feerate).is_ok());
    assert!(alice.plan(Source::Private, Destination::Public(bob.public_address()), most + 1, feerate).is_err());

    // Combining turns the smallest pieces into one, for the fee of the transaction
    let plan = alice.plan_combine(feerate).unwrap();
    let combine_fee = plan.fee;
    alice.send(&client, &plan).await.unwrap();
    assert_eq!(alice.private_pieces(), pieces - MAX_SPENDS, "the pieces in use are set aside");
    confirm(&mut [&mut alice]).await;
    assert_eq!(alice.private_pieces(), pieces - MAX_SPENDS + 1);
    assert_eq!(alice.balance().private, before.private - combine_fee);
    assert_eq!(alice.balance().private_spendable, alice.balance().private);
    assert!(matches!(bob.plan_combine(feerate), Err(Error::NothingToCombine)));

    // The seed phrase alone finds every reward, at whichever of her addresses it was paid
    let mut restored = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    restored.sync(&client).await.unwrap();
    assert_eq!(restored.balance(), alice.balance());
    assert_eq!(restored.private_pieces(), alice.private_pieces());
    assert_eq!(restored.state.activity.len(), alice.state.activity.len());
    assert_eq!(*restored.state.payments, *alice.state.payments);

    // A second node takes the whole chain in and arrives at the same state
    let mut kaspad2 = Daemon::new_random_with_args(args, 10);
    let client2 = kaspad2.start().await;
    connect(&client2, &kaspad).await;
    let sink = client.get_block_dag_info().await.unwrap().sink;
    let mut waited = 0;
    while client2.get_block_dag_info().await.unwrap().sink != sink {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
        assert!(waited < 1200, "the second node did not reach the first one's last block");
    }
    assert_eq!(client2.get_coin_supply().await.unwrap().circulating_sompi, client.get_coin_supply().await.unwrap().circulating_sompi);
    let mut on_second = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    on_second.sync(&client2).await.unwrap();
    assert_eq!(on_second.balance(), alice.balance());

    client.disconnect().await.unwrap();
    client2.disconnect().await.unwrap();
    kaspad.shutdown();
    kaspad2.shutdown();
    let _ = std::fs::remove_file(params_path);
}

/// Wallets on a node that joined late and has no block older than its pruning point. A wallet
/// that starts there takes the note commitment tree as it was at that block and its public funds
/// from the node's index; from then on it receives, proves and spends like a wallet that read the
/// chain from the first block. What it does not see is private funds paid before that block.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_on_a_pruned_chain() {
    kaspa_core::log::try_init_logger("INFO");
    // A network that prunes after a few hundred blocks and pays rewards the way the main network does
    let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
    let mut rules: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(base).unwrap()).unwrap();
    rules["public_rewards"] = false.into();
    let params_path = std::env::temp_dir().join(format!("dahba-pruned-wallet-{}.json", std::process::id()));
    std::fs::write(&params_path, rules.to_string()).unwrap();
    let overrides = serde_json::from_value(rules).unwrap();
    let params = SIMNET_PARAMS.override_params(overrides);
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };

    let mut first = Daemon::new_random_with_args(args.clone(), 10);
    let client1 = first.start().await;
    let (alice_phrase, bob_phrase) = (new_phrase(12).unwrap(), new_phrase(12).unwrap());
    let mut alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    let bob = Wallet::new(&bob_phrase, NetworkType::Simnet, State::default()).unwrap();
    let nobody = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let blank = nobody.reward_addresses();

    // Early in the chain Alice mines, pays Bob at a public address and moves some to her own
    mine_privately(&client1, &alice.reward_addresses(), 5).await;
    mine_privately(&client1, &blank, REWARD_ANCHOR_INTERVAL).await;
    alice.sync(&client1).await.unwrap();
    let feerate = client1.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let plan = alice.plan(Source::Private, Destination::Public(bob.public_address()), 2 * COIN, feerate).unwrap();
    alice.send(&client1, &plan).await.unwrap();
    mine_privately(&client1, &blank, 2).await;
    alice.sync(&client1).await.unwrap();
    let plan = alice.plan(Source::Private, alice.own_destination(Source::Private), COIN, feerate).unwrap();
    alice.send(&client1, &plan).await.unwrap();
    mine_privately(&client1, &blank, 2).await;
    alice.sync(&client1).await.unwrap();
    assert_eq!(alice.balance().public, COIN);
    let alice_private = alice.balance().private;
    assert!(alice_private > 0 && !alice.state.partial);

    // The chain goes on until all of that is far below the pruning point, and a second node joins
    mine_privately(&client1, &blank, params.pruning_depth() + 2 * params.finality_depth() + 50).await;
    let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
    assert_ne!(pruning_point, params.genesis.hash, "the pruning point did not move");
    let mut second = Daemon::new_random_with_args(args, 10);
    let client2 = second.start().await;
    connect(&client2, &first).await;
    let target = client1.get_block_dag_info().await.unwrap().sink;
    for _ in 0..300 {
        if client2.get_block_dag_info().await.unwrap().sink == target {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(client2.get_block_dag_info().await.unwrap().sink, target, "the second node did not sync");

    // The node gives the tree's edge for a block of the chain it has, and for no other
    let edge = client2.get_shielded_frontier(None).await.unwrap();
    assert_eq!(edge.block_hash, target);
    assert!(edge.pool_balance > alice_private && edge.frontier.len() >= 40);
    assert!(client2.get_shielded_frontier(Some(params.genesis.hash)).await.is_err());
    assert!(client2.get_shielded_frontier(Some(Hash::from_u64_word(7))).await.is_err());

    // Bob and Alice open their wallets on the second node, from their seed phrases. Their public
    // funds are there. Alice's private funds of before the node's first block are not shown.
    let mut late_bob = Wallet::new(&bob_phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut late_alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    for wallet in [&mut late_bob, &mut late_alice] {
        wallet.stay_behind(0);
        assert!(wallet.sync(&client2).await.unwrap());
        assert!(wallet.state.partial);
        let at = client2.get_shielded_frontier(wallet.state.cursor).await.unwrap();
        assert_eq!(wallet.state.tree.size(), u64::from_le_bytes(at.frontier[..8].try_into().unwrap()) + 1);
        assert_eq!((wallet.state.blue_score, wallet.state.daa_score), (at.blue_score, at.daa_score));
    }
    assert_eq!(late_bob.balance(), Balance { public: 2 * COIN, public_spendable: 2 * COIN, private: 0, private_spendable: 0 });
    assert_eq!((late_alice.balance().public, late_alice.balance().private), (COIN, 0));

    // A wallet made today mines on the second node. Its rewards are in the tree after the edge it
    // started from, and once the chain records a root that covers them it pays Bob privately.
    let mut carol = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    carol.sync(&client2).await.unwrap();
    for _ in 0..3 {
        mine(&client2, &[&client1], &carol.reward_addresses().next(), 1).await;
    }
    for _ in 0..REWARD_ANCHOR_INTERVAL + 2 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    carol.sync(&client2).await.unwrap();
    assert!(carol.state.partial && carol.private_pieces() == 3, "{} pieces", carol.private_pieces());
    let destination = carol.parse_destination(&late_bob.private_address()).unwrap();
    let plan = carol.plan(Source::Private, destination, COIN, feerate).unwrap();
    carol.send(&client2, &plan).await.unwrap();
    for _ in 0..2 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    late_bob.sync(&client2).await.unwrap();
    carol.sync(&client2).await.unwrap();
    assert_eq!(late_bob.balance().private, COIN);
    assert_eq!(late_bob.balance().private_spendable, COIN, "the block that took the payment recorded the root");

    // Bob spends what he was just paid, from a note that came after his wallet's first block, and
    // spends his old public funds as well. Both nodes take the blocks.
    let plan = late_bob.plan(Source::Private, late_bob.own_destination(Source::Private), COIN / 2, feerate).unwrap();
    let fee = plan.fee;
    late_bob.send(&client2, &plan).await.unwrap();
    for _ in 0..2 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    late_bob.sync(&client2).await.unwrap();
    assert_eq!((late_bob.balance().public, late_bob.balance().private), (2 * COIN + COIN / 2, COIN / 2 - fee));
    let plan = late_bob.plan(Source::Public, Destination::Public(late_alice.public_address()), 2 * COIN, feerate).unwrap();
    late_bob.send(&client2, &plan).await.unwrap();
    for _ in 0..2 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    late_alice.sync(&client2).await.unwrap();
    assert_eq!(late_alice.balance().public, 3 * COIN);

    // A wallet that is told to stay behind reads up to the last block with more than that many
    // blocks on top of it: what the app does on the main network. Started on this node it has
    // Bob's public funds as they are now, from the index, and has not yet read the private
    // payment to him, which is four blocks old.
    let mut patient = Wallet::new(&bob_phrase, NetworkType::Simnet, State::default()).unwrap();
    patient.stay_behind(5);
    patient.sync(&client2).await.unwrap();
    late_bob.sync(&client2).await.unwrap();
    assert_eq!(client2.get_sink_blue_score().await.unwrap() - patient.state.blue_score, 6);
    assert_eq!((patient.balance().public, patient.balance().private), (late_bob.balance().public, 0));
    // Six blocks later it has read all that Bob's other wallet has, and then nothing more until
    // the chain moves
    for _ in 0..6 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    assert!(patient.sync(&client2).await.unwrap());
    late_bob.sync(&client2).await.unwrap();
    assert_eq!(client2.get_sink_blue_score().await.unwrap() - patient.state.blue_score, 6);
    assert_eq!(patient.balance(), late_bob.balance());
    assert!(!patient.sync(&client2).await.unwrap());

    // Once the chain has stood still for a moment the same wallet reads up to its newest block:
    // without that, the last blocks of a chain nobody is mining would never show.
    let mut pace = Pace::new(5, Duration::from_millis(50));
    let newest = client2.get_sink_blue_score().await.unwrap();
    assert_eq!(pace.at(newest, Instant::now()), 5);
    tokio::time::sleep(Duration::from_millis(60)).await;
    patient.stay_behind(pace.at(newest, Instant::now()));
    assert!(patient.sync(&client2).await.unwrap());
    assert_eq!(patient.state.blue_score, newest);
    // When blocks come again it stays behind again, from where it is: the node has nothing for
    // it to take back and nothing to read twice.
    for _ in 0..3 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    let newest = client2.get_sink_blue_score().await.unwrap();
    assert_eq!(pace.at(newest, Instant::now()), 5);
    patient.stay_behind(5);
    let ahead = client2.get_virtual_chain_from_block_v2(patient.state.cursor.unwrap(), None, Some(5)).await.unwrap();
    assert!(ahead.removed_chain_block_hashes.is_empty() && ahead.added_chain_block_hashes.is_empty());
    assert!(!patient.sync(&client2).await.unwrap());
    for _ in 0..6 {
        mine(&client2, &[&client1], &blank.next(), 1).await;
    }
    assert!(patient.sync(&client2).await.unwrap());
    assert_eq!(client2.get_sink_blue_score().await.unwrap() - patient.state.blue_score, 6);

    // Alice's first wallet was closed while the first node dropped the blocks it had stopped at.
    // It starts again at the node's oldest block, like a wallet restored there.
    assert!(alice.sync(&client1).await.unwrap());
    assert!(alice.state.partial);
    assert_eq!((alice.balance().public, alice.balance().private), (3 * COIN, 0));

    for client in [&client1, &client2] {
        client.disconnect().await.unwrap();
    }
    first.shutdown();
    second.shutdown();
}

#[test]
fn wallet_file_and_amounts() {
    let vault = Vault::create("correct horse");
    let file = vault.seal(b"twenty four words");
    let (reopened, contents) = Vault::open("correct horse", &file).unwrap();
    assert_eq!(contents, b"twenty four words");
    assert_eq!(reopened.unseal(&vault.seal(b"cache")).unwrap(), b"cache");
    assert!(matches!(Vault::open("wrong", &file), Err(Error::WrongPassword)));
    assert!(matches!(Vault::open("correct horse", b"junk"), Err(Error::CorruptFile)));
    assert!(matches!(Wallet::new("not a seed phrase", NetworkType::Simnet, State::default()), Err(Error::BadSeedPhrase)));

    assert_eq!(parse_amount("1.5"), Some(150_000_000));
    assert_eq!(parse_amount("0.00000001"), Some(1));
    assert_eq!(parse_amount("1,000"), Some(100_000_000_000));
    assert_eq!(parse_amount(".5"), Some(50_000_000));
    assert_eq!(parse_amount("1.123456789"), None);
    assert_eq!(parse_amount("abc"), None);
    assert_eq!(parse_amount(""), None);
    assert_eq!(format_amount(150_000_000), "1.5");
    assert_eq!(format_amount(100_000_000_000), "1000");
    assert_eq!(format_amount(1), "0.00000001");
}
