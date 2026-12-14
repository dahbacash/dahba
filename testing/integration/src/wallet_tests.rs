//! The wallet engine against a real node. Run with `--release` (it creates proofs):
//! `cargo test -p kaspa-testing-integration --release wallet`

use crate::{
    common::{
        daemon::{ClientManager, Daemon},
        utils::wait_for,
    },
    shielded_tests::daemons::{args, connect, mine},
};
use dahba_wallet::{
    Balance, Destination, Error, Kind, MAX_SPENDS, NoPlace, Pace, RewardAddresses, Source, State, SteppedBack, Vault, Wallet, Why,
    format_amount, new_phrase, parse_amount,
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{
    block::Block,
    constants::SOMPI_PER_KASPA,
    merkle::calc_hash_merkle_root,
    network::NetworkType,
    shielded::{REWARD_ANCHOR_INTERVAL, declared_actions},
    tx::ScriptPublicKey,
};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::{WalletPlaceRequest, api::rpc::RpcApi};
use kaspa_wrpc_server::address::WrpcNetAddress;
use kaspa_txscript::pay_to_address_script;
use kaspad_lib::args::Args;
use std::{
    collections::HashSet,
    sync::Arc,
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
    // It makes one note, and that it does shows in the amount it moves: a bundle of one action
    assert_eq!(declared_actions(&alice.build(&plan).unwrap()), 1);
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
    // The payment and its change: two actions, as a payment between private addresses always has
    assert_eq!(declared_actions(&alice.build(&plan).unwrap()), 2);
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
    // One note holds it, and its change comes back in the same action: a bundle of one, which
    // weighs less than the two of a payment between private addresses
    assert_eq!(declared_actions(&bob.build(&plan).unwrap()), 1);
    assert!(unshield_fee < private_fee);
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

/// Blocks a wallet has read leave the chain. It goes back to what it knew a little while ago and
/// reads on from there, not from the first block, and ends where a wallet that reads the whole
/// chain ends, with funds it can spend.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_goes_back_a_little_when_blocks_leave_the_chain() {
    kaspa_core::log::try_init_logger("INFO");
    let params_path = std::env::temp_dir().join(format!("dahba-goes-back-{}.json", std::process::id()));
    std::fs::write(&params_path, r#"{"public_rewards": false}"#).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut first = Daemon::new_random_with_args(args.clone(), 10);
    let client1 = first.start().await;
    let mut second = Daemon::new_random_with_args(args, 10);
    let client2 = second.start().await;
    // Not for good, as `connect` does it: a node does not turn away a peer it was told to keep
    let join = || async {
        client2.add_peer(format!("127.0.0.1:{}", first.p2p_port).try_into().unwrap(), false).await.unwrap();
        let joined = || async { client1.get_connected_peer_info().await.unwrap().peer_info.len() == 1 };
        wait_for(50, 200, joined, "the nodes did not connect").await;
    };
    join().await;

    let alice_phrase = new_phrase(12).unwrap();
    let mut alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    let nobody = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let (alice_rewards, blank) = (alice.reward_addresses(), nobody.reward_addresses());
    // The wallet it is held against reads the general way, every leaf of the tree its own work;
    // Alice's reads the lean way, with the leaves the node gives (`get_wallet_chain`)
    let read_whole = || async {
        let mut wallet = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
        wallet.ask_the_general_way();
        wallet.sync(&client1).await.unwrap();
        wallet
    };
    let same = |one: &Wallet, other: &Wallet| {
        assert!(one.asks_lean() && !other.asks_lean());
        assert_eq!(one.state.cursor, other.state.cursor);
        assert_eq!(one.balance(), other.balance());
        assert_eq!((one.state.tree.size(), one.state.tree.anchored()), (other.state.tree.size(), other.state.tree.anchored()));
        assert_eq!(one.state.tree.root(), other.state.tree.root());
        assert_eq!(one.state.notes.keys().collect::<HashSet<_>>(), other.state.notes.keys().collect::<HashSet<_>>());
        assert_eq!(one.state.activity.len(), other.state.activity.len());
        assert_eq!(*one.state.payments, *other.state.payments);
    };

    // On both nodes Alice mines five blocks, and the chain goes on until she can spend the rewards.
    // Her wallet reads that, and puts it aside as the first of what it can go back to.
    for _ in 0..5 {
        mine(&client1, &[&client2], &alice_rewards.next(), 1).await;
    }
    for _ in 0..REWARD_ANCHOR_INTERVAL {
        mine(&client1, &[&client2], &blank.next(), 1).await;
    }
    alice.sync(&client1).await.unwrap();
    let (common, before) = (alice.state.cursor, alice.balance());
    assert!(before.private_spendable > 0);

    // The nodes part. On the first, the one her wallet asks, Alice mines three more blocks; the
    // second makes a longer chain without them.
    client1.ban("127.0.0.1".parse::<std::net::IpAddr>().unwrap().into()).await.unwrap();
    let apart = || async { client2.get_connected_peer_info().await.unwrap().peer_info.is_empty() };
    wait_for(50, 200, apart, "the nodes did not part").await;
    mine_privately(&client1, &alice_rewards, 3).await;
    mine_privately(&client1, &blank, 2).await;
    alice.sync(&client1).await.unwrap();
    assert!(alice.balance().private > before.private && alice.state.cursor != common);
    let left = alice.state.cursor.unwrap();
    // What an app has on its disk were it closed at this moment: what the wallet has read, which
    // stands on blocks that are about to leave the chain, and the state it wrote down from deeper
    // in the chain, the one the wallet put aside five blocks ago
    let closed = bincode::serialize(&alice.state).unwrap();
    let (settled_at, settled) = alice.settled(5).map(|(at, saved)| (at, saved.bytes())).expect("a state from five blocks under the newest");
    assert_eq!(settled_at + 5, alice.state.blue_score);
    assert!(alice.settled(6).is_none(), "nothing was put aside deeper than that");
    mine_privately(&client2, &blank, 12).await;

    // They meet again, and the longer chain is the chain
    client1.unban("127.0.0.1".parse::<std::net::IpAddr>().unwrap().into()).await.unwrap();
    join().await;
    mine(&client2, &[&client1], &blank.next(), 1).await;
    assert!(!client1.get_block(left, false).await.unwrap().verbose_data.unwrap().is_chain_block, "the blocks did not leave the chain");

    // An app that was closed before the blocks left and is opened after has a wallet with nothing
    // put aside. Without the state that was written down it reads the chain from its first block,
    // which is minutes for a wallet that mines.
    let opened = || Wallet::new(&alice_phrase, NetworkType::Simnet, bincode::deserialize(&closed).unwrap()).unwrap();
    let mut without = opened();
    assert_eq!(without.sync_step(&client1).await.unwrap(), (true, true));
    assert_eq!(without.state.cursor, None);
    assert_eq!(without.stepped_back(), vec![SteppedBack { why: Why::BlockLeft, from: settled_at + 5, to: 0 }]);
    // With it, it goes back to that state and reads on, and ends where a wallet that reads the
    // whole chain ends
    let mut with = opened();
    let written = with.saved(&settled).expect("what was written down is a state");
    with.go_back_to_saved(Box::new(move || Some(written.clone())));
    assert_eq!(with.sync_step(&client1).await.unwrap(), (true, true));
    assert_eq!(with.state.cursor, common, "back to what was written down, not to the first block");
    assert_eq!(with.balance(), before);
    assert_eq!(with.stepped_back(), vec![SteppedBack { why: Why::BlockLeft, from: settled_at + 5, to: settled_at }]);
    assert!(with.stepped_back().is_empty() && !with.saved_is_stale());
    with.sync(&client1).await.unwrap();
    same(&with, &read_whole().await);
    // A written down state the wallet stands on already is of no use to it when its block is
    // not the chain's: it says so, once, and reads the chain from its first block
    let mut on_it = Wallet::new(&alice_phrase, NetworkType::Simnet, bincode::deserialize(&settled).unwrap()).unwrap();
    let written = on_it.saved(&settled).expect("what was written down is a state");
    on_it.go_back_to_saved(Box::new(move || Some(written.clone())));
    on_it.state.cursor = Some(Hash::from_u64_word(9));
    assert_eq!(on_it.sync_step(&client1).await.unwrap(), (true, true));
    assert_eq!(on_it.state.cursor, None);
    assert_eq!(on_it.stepped_back(), vec![SteppedBack { why: Why::BlockUnknown, from: settled_at, to: 0 }]);
    assert!(on_it.saved_is_stale());
    on_it.forget_saved();
    assert!(!on_it.saved_is_stale());
    // And one that reads back nothing, or what is no state, is no state to go back to
    for nothing in [None, Some(vec![7u8; 40])] {
        let mut wallet = opened();
        let nothing = nothing.and_then(|written: Vec<u8>| wallet.saved(&written));
        assert!(nothing.is_none());
        wallet.go_back_to_saved(Box::new(move || nothing.clone()));
        assert_eq!(wallet.sync_step(&client1).await.unwrap(), (true, true));
        assert!(wallet.state.cursor.is_none() && wallet.saved_is_stale());
    }

    // The wallet's next look takes it back to what it had put aside
    assert_eq!(alice.sync_step(&client1).await.unwrap(), (true, true));
    assert_eq!(alice.state.cursor, common, "back to what was put aside, not to the first block");
    assert_eq!(alice.balance(), before);
    alice.sync(&client1).await.unwrap();
    same(&alice, &read_whole().await);

    // Its paths in the tree are those of the chain as it is now: what it holds can be spent
    for _ in 0..REWARD_ANCHOR_INTERVAL {
        mine(&client1, &[&client2], &blank.next(), 1).await;
    }
    alice.sync(&client1).await.unwrap();
    let feerate = client1.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let plan = alice.plan(Source::Private, alice.own_destination(Source::Private), COIN, feerate).unwrap();
    alice.send(&client1, &plan).await.unwrap();
    for _ in 0..2 {
        mine(&client1, &[&client2], &blank.next(), 1).await;
    }
    alice.sync(&client1).await.unwrap();
    assert!(alice.has_landed(&plan), "the payment out of what it went back to did not go through");
    same(&alice, &read_whole().await);

    // A wallet on a block the node does not have at all goes back the same way, to the same
    // place or a later one (this test may have run long enough for a second to be put aside)
    alice.state.cursor = Some(Hash::from_u64_word(7));
    assert_eq!(alice.sync_step(&client1).await.unwrap(), (true, true));
    assert!(alice.state.cursor.is_some() && alice.state.cursor != Some(Hash::from_u64_word(7)));
    alice.sync(&client1).await.unwrap();
    same(&alice, &read_whole().await);

    client1.disconnect().await.unwrap();
    client2.disconnect().await.unwrap();
    first.shutdown();
    second.shutdown();
}

/// Mines `count` blocks, each naming a new address for its reward
pub(crate) async fn mine_privately(client: &GrpcClient, rewards: &RewardAddresses, count: u64) {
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

/// A wallet leaves its place with the node: what it has read of the chain, sealed with a key of
/// its phrase. The same phrase typed in elsewhere asks for it and reads on from there, and not
/// from the first block. Held against the wallet that read every block: the same funds, history
/// and tree, block by block and by passing over, and it proves and spends. The node takes a place
/// only from who has its secret, keeps the newest, and hands it to anybody: it opens for the
/// phrase alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_reads_on_from_the_place_it_left_with_the_node() {
    kaspa_core::log::try_init_logger("INFO");
    let params_path = std::env::temp_dir().join(format!("dahba-place-{}.json", std::process::id()));
    std::fs::write(&params_path, r#"{"public_rewards": false}"#).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), wallet_places: true, ..args() };
    let mut kaspad = Daemon::new_random_with_args(args, 10);
    let client = kaspad.start().await;

    let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Simnet, state).unwrap();
    let alice_phrase = new_phrase(12).unwrap();
    let bob_phrase = new_phrase(12).unwrap();
    let mut alice = open(&alice_phrase, State::default());
    let mut bob = open(&bob_phrase, State::default());
    let nobody = open(&new_phrase(12).unwrap(), State::default());
    let (alice_rewards, blank) = (alice.reward_addresses(), nobody.reward_addresses());

    mine_privately(&client, &alice_rewards, 8).await;
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    alice.sync(&client).await.unwrap();
    let unit = alice.balance().private_spendable / 40;
    assert!(unit > 0, "Alice has nothing to pay with");
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let pay = async |from: &mut Wallet, to: Destination, amount: u64| {
        let plan = from.plan(Source::Private, to, amount, feerate).unwrap();
        from.send(&client, &plan).await.unwrap();
        mine_privately(&client, &blank, 2).await;
        from.sync(&client).await.unwrap();
    };
    let to_bob_privately = alice.parse_destination(&bob.private_address()).unwrap();
    let to_alice_privately = bob.parse_destination(&alice.private_address()).unwrap();
    let same = |one: &Wallet, other: &Wallet| {
        assert_eq!(one.state.cursor, other.state.cursor);
        assert_eq!(one.balance(), other.balance());
        assert_eq!((one.state.tree.size(), one.state.tree.anchored()), (other.state.tree.size(), other.state.tree.anchored()));
        assert_eq!(one.state.tree.root(), other.state.tree.root());
        assert_eq!(one.state.notes.keys().collect::<HashSet<_>>(), other.state.notes.keys().collect::<HashSet<_>>());
        assert_eq!(*one.state.payments, *other.state.payments);
        assert_eq!((one.state.blue_score, one.state.daa_score), (other.state.blue_score, other.state.daa_score));
    };

    // A wallet that has read nothing leaves none, and the node keeps none for it yet
    assert_eq!(bob.place().err(), Some(NoPlace::NotNow));
    assert_eq!(Wallet::ask_for_place(&client, bob.place_name()).await.unwrap(), None);

    // Bob is paid twice and is open: his wallet leaves its place
    pay(&mut alice, to_bob_privately.clone(), 6 * unit).await;
    mine_privately(&client, &blank, 150).await;
    pay(&mut alice, Destination::Public(bob.public_address()), 2 * unit).await;
    mine_privately(&client, &blank, 2 * REWARD_ANCHOR_INTERVAL).await;
    bob.sync(&client).await.unwrap();
    assert_eq!((bob.balance().private_spendable, bob.balance().public), (6 * unit, 2 * unit));
    // What he has read stands on the newest blocks, which may still leave the chain: no place yet
    assert_eq!(bob.place().err(), Some(NoPlace::NotNow));
    mine_privately(&client, &blank, 110).await;
    bob.sync(&client).await.unwrap();
    let place = bob.place().unwrap();
    let (name, secret, version, sealed) = (place.name, place.secret, place.version, place.sealed.clone());
    assert_eq!(name, bob.place_name());
    assert!(version > 0 && version <= bob.state.blue_score);
    assert_eq!(Wallet::leave_place(&client, place).await.unwrap(), version);

    // What the node takes and what it does not
    let other_secret = Hash::from_bytes([3; 32]);
    assert!(client.put_wallet_place(name, other_secret, version + 100, vec![1; 64]).await.is_err(), "not the secret of the name");
    assert!(client.put_wallet_place(name, secret, version + 100, vec![]).await.is_err(), "an empty place");
    assert!(client.put_wallet_place(name, secret, version + 100, vec![1; 300 * 1024]).await.is_err(), "over what a node keeps");
    // An older one, and the same again, leave the newest in its place
    assert_eq!(client.put_wallet_place(name, secret, version - 1, vec![1; 64]).await.unwrap().version, version);
    assert_eq!(client.put_wallet_place(name, secret, version, vec![1; 64]).await.unwrap().version, version);
    let kept = client.get_wallet_place(name).await.unwrap();
    assert_eq!((kept.version, &kept.place), (version, &sealed));

    // Bob is away. He is paid again, and the chain goes a long way on.
    pay(&mut alice, to_bob_privately.clone(), 3 * unit).await;
    mine_privately(&client, &blank, 180).await;
    pay(&mut alice, Destination::Public(bob.public_address()), unit).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;

    // His phrase is typed in elsewhere. The place opens for it, and for nobody else.
    let handed = Wallet::ask_for_place(&client, bob.place_name()).await.unwrap().expect("the node kept it");
    assert!(nobody.open_place(&handed).is_none());
    assert!(alice.open_place(&handed).is_none());
    let mut restored = open(&bob_phrase, State::default());
    let state = restored.open_place(&handed).expect("it opens for the phrase");
    assert_eq!(state.blue_score, version);
    assert!(Wallet::place_holds(&client, &state).await);
    // A place that stands on a block the node's chain does not have is not read on from
    assert!(!Wallet::place_holds(&client, &State { cursor: Some(Hash::from_bytes([5; 32])), ..State::default() }).await);
    restored.take_place(state.clone());
    assert_eq!((restored.balance().private, restored.balance().public), (6 * unit, 2 * unit));
    restored.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    same(&restored, &bob);
    assert_eq!((restored.balance().private_spendable, restored.balance().public), (9 * unit, 3 * unit));
    // A wallet that is further than the place has no use for it
    assert!(restored.open_place(&handed).is_none());

    // The same by passing over the blocks that hold nothing for it
    let mut passing = open(&bob_phrase, State::default());
    passing.take_place(state);
    passing.pass_over_rewards(true);
    assert_eq!(passing.place().err(), Some(NoPlace::NotNow), "it may lack block rewards, and nobody reads on from that");
    passing.sync(&client).await.unwrap();
    assert!(passing.passed_over() > 100, "{} leaves passed over", passing.passed_over());
    same(&passing, &bob);

    // It proves and spends: a coin of before the place and one of after it, in one payment
    let before = alice.balance().private;
    let plan = restored.plan(Source::Private, to_alice_privately, 8 * unit, feerate).unwrap();
    restored.send(&client, &plan).await.unwrap();
    assert_eq!(restored.private_pieces(), 0);
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut restored, &mut bob] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(alice.balance().private, before + 8 * unit);
    same(&restored, &bob);

    // The wallet that read on leaves a newer place, which takes the older one's, once what it
    // read stands deep enough. Before that it has none to leave: the node has the one it took.
    assert_eq!(restored.place().err(), Some(NoPlace::NotNow));
    mine_privately(&client, &blank, 110).await;
    restored.sync(&client).await.unwrap();
    let newer = restored.place().unwrap();
    assert!(newer.version > version);
    let newer_version = newer.version;
    assert_eq!(Wallet::leave_place(&client, newer).await.unwrap(), newer_version);
    assert_eq!(client.get_wallet_place(name).await.unwrap().version, newer_version);

    client.disconnect().await.unwrap();
    kaspad.shutdown();
    let _ = std::fs::remove_file(params_path);
}

/// Several nodes stand behind one address, and a wallet reaches whichever answers. A place left
/// with one is passed on to the others, and one asked for is looked for with the others too.
/// Each node's own address is among the ones it is given, as the name of them all stands for it
/// too. A node that is gone is done without.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn nodes_share_the_places_wallets_leave() {
    kaspa_core::log::try_init_logger("INFO");
    let mut args_of = [Args { wallet_places: true, ..args() }, Args { wallet_places: true, ..args() }];
    for args in &mut args_of {
        Daemon::fill_args_with_random_ports(args);
    }
    let json: Vec<String> = args_of
        .iter()
        .map(|args| match args.rpclisten_json.clone().unwrap() {
            WrpcNetAddress::Custom(address) => format!("127.0.0.1:{}", address.normalize(0).port),
            _ => panic!("the daemon was given a port"),
        })
        .collect();
    for args in &mut args_of {
        args.wallet_places_with = json.clone();
    }
    let [first_args, second_args] = args_of;
    let mut first = Daemon::with_manager(Arc::new(ClientManager::new(first_args)), 10);
    let mut second = Daemon::with_manager(Arc::new(ClientManager::new(second_args)), 10);
    let (at_first, at_second) = (first.start().await, second.start().await);

    // The nodes keep whatever is left under a name by who has its secret
    let secret = Hash::from_bytes([7; 32]);
    let name = kaspa_consensus_core::wallet_place::place_name(&secret);
    // What a node holds itself, asked the way another node asks: it then asks nobody on
    let held = async |node: &GrpcClient| {
        let request = WalletPlaceRequest { name, secret: None, version: 0, place: vec![], relay: 2 };
        node.wallet_place_call(None, request).await.unwrap()
    };
    assert!(held(&at_first).await.place.is_empty() && held(&at_second).await.place.is_empty());
    assert!(at_first.get_wallet_place(name).await.unwrap().place.is_empty());

    // Left with the first: the second has it a moment later
    assert_eq!(at_first.put_wallet_place(name, secret, 10, vec![1; 5000]).await.unwrap().version, 10);
    let began = Instant::now();
    while held(&at_second).await.version != 10 {
        assert!(began.elapsed() < Duration::from_secs(10), "the place was not passed on");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(held(&at_second).await.place, vec![1; 5000]);

    // Left with the second by a node that passes nothing on (as when the first was away): the
    // first does not have it, finds it when a wallet asks, and keeps it from then on
    let quietly = WalletPlaceRequest { name, secret: Some(secret), version: 20, place: vec![2; 9000], relay: 2 };
    assert_eq!(at_second.wallet_place_call(None, quietly).await.unwrap().version, 20);
    assert_eq!(held(&at_first).await.version, 10);
    let found = at_first.get_wallet_place(name).await.unwrap();
    assert_eq!((found.version, found.place), (20, vec![2; 9000]));
    assert_eq!(held(&at_first).await.version, 20);

    // The second is gone: the first answers with what it has, and still takes places
    at_second.disconnect().await.unwrap();
    second.shutdown();
    let began = Instant::now();
    assert_eq!(at_first.get_wallet_place(name).await.unwrap().version, 20);
    assert!(began.elapsed() < Duration::from_secs(3), "the answer waited {:?} for a node that is gone", began.elapsed());
    assert_eq!(at_first.put_wallet_place(name, secret, 30, vec![3; 100]).await.unwrap().version, 30);
    assert_eq!(at_first.get_wallet_place(name).await.unwrap().version, 30);

    at_first.disconnect().await.unwrap();
    first.shutdown();
}

/// A wallet that mined does not read every block either: it passes over the blocks that hold
/// rewards and nothing else, and takes the rewards of those from the node's book of them
/// (`kaspa_consensus_core::wallet_book`), each address held against its key. Held against a
/// wallet of the same phrase that reads every block, over a chain that pays a reward with every
/// block and then adds them up: the same funds to the coin, the same history, the same tree.
/// What it found it only counts, and makes into notes with the tree's nodes around them: the
/// same notes then, with paths that prove a payment.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_takes_its_rewards_from_the_book() {
    use kaspa_consensus_core::config::params::ForkActivation;
    kaspa_core::log::try_init_logger("INFO");
    const ADDED_UP_FROM: u64 = 420;
    const PAYOUT_EVERY: u64 = 30;
    let params_path = std::env::temp_dir().join(format!("dahba-book-{}.json", std::process::id()));
    let params = serde_json::json!({
        "public_rewards": false,
        "pooled_rewards_activation": ForkActivation::new(ADDED_UP_FROM),
        "reward_payout_interval": PAYOUT_EVERY,
    });
    std::fs::write(&params_path, params.to_string()).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut kaspad = Daemon::new_random_with_args(args, 10);
    let client = kaspad.start().await;

    let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Simnet, state).unwrap();
    let (dana_phrase, erin_phrase) = (new_phrase(12).unwrap(), new_phrase(12).unwrap());
    // Reads every block: what the chain holds for Dana
    let mut whole = open(&dana_phrase, State::default());
    let erin = open(&erin_phrase, State::default());
    let nobody = open(&new_phrase(12).unwrap(), State::default());
    let (dana_rewards, erin_rewards, blank) = (whole.reward_addresses(), erin.reward_addresses(), nobody.reward_addresses());

    // A reward with every block, to an address of its own: Dana's among Erin's and nobody's
    for _ in 0..4 {
        mine_privately(&client, &dana_rewards, 6).await;
        mine_privately(&client, &erin_rewards, 7).await;
        mine_privately(&client, &blank, 15).await;
    }
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    whole.sync(&client).await.unwrap();
    assert_eq!(whole.state.notes.len(), 24);
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    // She pays Erin out of them: a payment in the stretch spends coins of the stretch
    let reward = whole.balance().private / 24;
    let to_erin = whole.parse_destination(&erin.private_address()).unwrap();
    let plan = whole.plan(Source::Private, to_erin.clone(), 2 * reward + reward / 2, feerate).unwrap();
    whole.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    // The same address in several blocks, as a miner names one for an hour
    let kept = dana_rewards.next();
    mine(&client, &[], &kept, 9).await;
    mine_privately(&client, &erin_rewards, 30).await;
    // On into the blocks whose rewards are added up and paid every so often, one coin an address
    let now = client.get_block_dag_info().await.unwrap().virtual_daa_score;
    mine_privately(&client, &blank, ADDED_UP_FROM.saturating_sub(now) + 5).await;
    for _ in 0..3 {
        mine(&client, &[], &kept, 8).await;
        mine_privately(&client, &dana_rewards, 3).await;
        mine_privately(&client, &erin_rewards, PAYOUT_EVERY).await;
    }
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    whole.sync(&client).await.unwrap();
    assert_eq!(whole.passed_over(), 0);
    assert!(whole.state.notes.len() > 30, "{} notes", whole.state.notes.len());

    // The node reads the rewards of the chain it has when it is first asked for the book
    let nothing = kaspa_consensus_core::wallet_book::BookQuestion::Nodes { high: SIMNET_PARAMS.genesis.hash, level: 8, parts: Vec::new() };
    let nothing = kaspa_consensus_core::wallet_book::encode_question(&nothing);
    wait_for(50, 200, || async { client.get_wallet_book(nothing.clone()).await.is_ok() }, "the node has no book of rewards").await;

    let held = |wallet: &Wallet| -> HashSet<[u8; 32]> {
        wallet.state.notes.keys().chain(wallet.state.dormant.nullifiers()).copied().collect()
    };
    let lines = |wallet: &Wallet| {
        let mut lines: Vec<_> = wallet.state.activity.iter().map(|line| (line.daa_score, line.transaction_id, line.time, line.private)).collect();
        lines.sort_unstable();
        lines
    };
    let same = |one: &Wallet, other: &Wallet| {
        assert_eq!(one.state.cursor, other.state.cursor);
        assert_eq!((one.balance().private, one.balance().public), (other.balance().private, other.balance().public));
        assert_eq!((one.state.tree.size(), one.state.tree.anchored()), (other.state.tree.size(), other.state.tree.anchored()));
        assert_eq!(one.state.tree.root(), other.state.tree.root());
        assert_eq!(held(one), held(other));
        assert_eq!(lines(one), lines(other));
        assert_eq!(*one.state.payments, *other.state.payments);
        assert_eq!((one.state.blue_score, one.state.daa_score), (other.state.blue_score, other.state.daa_score));
    };
    let wake = async |wallet: &mut Wallet| {
        let mut woken = 0;
        while let Some(question) = wallet.wake_question() {
            let answer = Wallet::wake_ask(&client, &question).await.expect("the node gives what wakes them");
            let now = wallet.wake_apply(answer);
            assert!(now > 0, "nothing woken of {} counted", wallet.counted_only());
            woken += now;
        }
        woken
    };

    // The same phrase, its rewards taken from the book
    let mut booked = open(&dana_phrase, State::default());
    booked.read_rewards_from_book(true);
    booked.sync(&client).await.unwrap();
    let leaves = booked.state.tree.size();
    assert!(booked.passed_over() > 400 && booked.passed_over() < leaves, "{} of {leaves} leaves passed over", booked.passed_over());
    assert!(booked.mined());
    same(&booked, &whole);
    let counted = booked.counted_only();
    assert!(counted > 25, "{counted} counted of {}", held(&booked).len());
    let counted_coins: HashSet<[u8; 32]> = booked.state.dormant.nullifiers().copied().collect();
    // What it counts it cannot pay with yet; the rest it can
    assert!(booked.balance().private_spendable < whole.balance().private_spendable);

    // Woken: every coin a note, with the path the wallet that read every block has for it
    assert_eq!(wake(&mut booked).await, counted);
    assert_eq!(booked.counted_only(), 0);
    same(&booked, &whole);
    assert_eq!(booked.state.notes.keys().collect::<HashSet<_>>(), whole.state.notes.keys().collect::<HashSet<_>>());
    assert_eq!(booked.balance(), whole.balance());
    assert_eq!(booked.private_pieces(), whole.private_pieces());

    // It pays with as many of them as one payment takes
    let mut erin = erin;
    erin.sync(&client).await.unwrap();
    let before = erin.balance().private;
    // As much of an amount as one payment carries
    let carried = |wallet: &Wallet, amount: u64| match wallet.plan(Source::Private, to_erin.clone(), amount, feerate) {
        Err(dahba_wallet::Error::TooManyPieces { most, .. }) => dahba_wallet::parse_amount(&most).expect("an amount"),
        _ => amount,
    };
    let amount = carried(&booked, booked.balance().private_spendable);
    assert!(amount < booked.balance().private_spendable, "one payment takes every piece");
    let plan = booked.plan(Source::Private, to_erin.clone(), amount, feerate).unwrap();
    booked.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut erin, &mut booked, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(erin.balance().private, before + amount, "the payment proven with the paths from the node went through");
    let paid_with = counted_coins.iter().filter(|coin| !booked.state.notes.contains_key(*coin)).count();
    assert!(paid_with > 0, "none of the coins it had counted paid");
    same(&booked, &whole);
    assert_eq!(booked.balance(), whole.balance());

    // Away, and mined meanwhile. Opened again with what it had saved: the coins it held have
    // paths that ended at the old tree's edge, the new ones are counted and woken.
    mine(&client, &[], &dana_rewards.next(), PAYOUT_EVERY).await;
    mine_privately(&client, &erin_rewards, 2 * PAYOUT_EVERY).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    let mut reopened = open(&dana_phrase, booked.state.clone());
    reopened.read_rewards_from_book(true);
    reopened.sync(&client).await.unwrap();
    whole.sync(&client).await.unwrap();
    assert!(reopened.passed_over() > 0);
    same(&reopened, &whole);
    assert!(reopened.counted_only() > 0);
    wake(&mut reopened).await;
    assert_eq!(reopened.balance(), whole.balance());
    // Erin mined meanwhile
    erin.sync(&client).await.unwrap();
    let before = erin.balance().private;
    let amount = carried(&reopened, reopened.balance().private_spendable / 2);
    let plan = reopened.plan(Source::Private, to_erin.clone(), amount, feerate).unwrap();
    reopened.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut erin, &mut reopened, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(erin.balance().private, before + amount);
    same(&reopened, &whole);

    // The same phrase typed in anew, the whole chain a stretch it takes at once: its payments
    // first, and the rewards read from the book after, the newest first. Coins the payments
    // above spent are not counted again.
    let mut owing = open(&dana_phrase, State::default());
    owing.read_rewards_from_book(true);
    owing.owe_rewards_from(1);
    while owing.sync_step(&client).await.unwrap().1 {}
    assert_eq!(owing.state.cursor, whole.state.cursor);
    assert_eq!(owing.owed_part(), Some(0.0));
    assert!(!owing.mined() && owing.counted_only() == 0, "nothing of the book is read yet");
    assert!(owing.balance().private < whole.balance().private);
    // What it leaves with a node says which rewards it has yet to read: another wallet of the
    // phrase opens it and reads on where this one was
    let place = owing.place().unwrap_or_else(|why| panic!("a wallet that has rewards yet to find leaves a place too: {why:?}"));
    let mut placed = open(&dana_phrase, State::default());
    let state = placed.open_place(&place.sealed).expect("the phrase opens it");
    assert!(state.owed.0.is_some() && state.blue_score < owing.state.blue_score);
    placed.take_place(state);
    let mut slices = 0;
    while let Some(question) = owing.fill_question() {
        let answer = Wallet::fill_ask(&client, &question).await;
        assert!(!answer.is_nothing(), "the node gave nothing of its book");
        owing.fill_apply(answer);
        slices += 1;
        assert!(slices < 1000, "the book is never read to its end");
    }
    assert_eq!(owing.owed_part(), None);
    assert!(owing.mined() && owing.counted_only() > 0);
    assert_eq!(owing.balance().private, whole.balance().private);
    assert_eq!(lines(&owing), lines(&whole));
    // What it leaves now holds the coins it counts, and what makes each a coin to pay with
    let counting = owing.place().unwrap_or_else(|why| panic!("a wallet that counts coins leaves a place too: {why:?}"));
    let mut counted = open(&dana_phrase, State::default());
    let state = counted.open_place(&counting.sealed).expect("the phrase opens it");
    counted.take_place(state);
    wake(&mut owing).await;
    assert_eq!(owing.counted_only(), 0);
    same(&owing, &whole);
    assert_eq!(owing.balance(), whole.balance());
    // The wallets that read on from its places end where it does: the one that had every
    // reward yet to read, and the one that had them counted
    for (wallet, what) in [(&mut placed, "rewards to read"), (&mut counted, "coins counted")] {
        wallet.sync(&client).await.unwrap();
        assert_eq!(wallet.owed_part(), None, "{what}");
        assert_eq!(wallet.balance().private, whole.balance().private, "{what}");
        wake(wallet).await;
        assert_eq!(wallet.counted_only(), 0, "{what}");
        same(wallet, &whole);
        assert_eq!(wallet.balance(), whole.balance(), "{what}");
    }
    // And it follows the chain from there like any wallet that takes its rewards from the book
    mine(&client, &[], &dana_rewards.next(), 2 * PAYOUT_EVERY).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    for wallet in [&mut owing, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    wake(&mut owing).await;
    same(&owing, &whole);
    assert_eq!(owing.balance(), whole.balance());
    erin.sync(&client).await.unwrap();
    let before = erin.balance().private;
    let amount = carried(&owing, owing.balance().private_spendable / 3);
    let plan = owing.plan(Source::Private, to_erin.clone(), amount, feerate).unwrap();
    owing.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut erin, &mut owing, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(erin.balance().private, before + amount);
    same(&owing, &whole);

    // A phrase typed into an app that cannot know it mined: the wallet shown passes over and
    // shows the payments at once, the second one behind it takes the rewards from the book,
    // and what it finds shows in the balance before it is taken over
    let mut shown = open(&dana_phrase, State::default());
    let mut behind = shown.beside(shown.state.clone());
    shown.pass_over_rewards(true);
    shown.keep_spends(Some(Default::default()));
    shown.sync(&client).await.unwrap();
    assert!(!shown.mined());
    behind.read_rewards_from_book(true);
    behind.keep_up_with(&shown);
    behind.sync(&client).await.unwrap();
    assert!(behind.passed_over() > 0 && behind.mined());
    assert_eq!(shown.balance().private + shown.found_beside(&behind).unwrap(), whole.balance().private);
    shown.take_from(behind);
    shown.pass_over_rewards(false);
    shown.keep_spends(None);
    whole.sync(&client).await.unwrap();
    shown.sync(&client).await.unwrap();
    same(&shown, &whole);
    wake(&mut shown).await;
    assert_eq!(shown.balance(), whole.balance());

    // A phrase that never mined finds nothing in the book, and is where a wallet is that reads every block
    let mut never = open(&new_phrase(12).unwrap(), State::default());
    never.read_rewards_from_book(true);
    never.sync(&client).await.unwrap();
    assert!(never.passed_over() > 0 && !never.mined());
    assert_eq!((never.balance().private, never.counted_only()), (0, 0));
    assert_eq!((never.state.tree.size(), never.state.tree.root()), (whole.state.tree.size(), whole.state.tree.root()));
    assert!(never.wake_question().is_none());

    client.disconnect().await.unwrap();
    kaspad.shutdown();
    let _ = std::fs::remove_file(params_path);
}

/// The book over several chunks of chain: a chain of BOOK_BLOCKS blocks (default 40,000), each
/// with a reward to an address of its own, one in forty Dana's, and at the end rewards added
/// up. A wallet that reads every block against one that takes the chain at once and its
/// rewards from the book after, and one that takes a later stretch with its rewards. Slow
/// (the chain is mined first), so run by name:
/// `cargo test --release -p kaspa-testing-integration book_over_many_chunks -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "mines a long chain first, run by name"]
async fn book_over_many_chunks() {
    kaspa_core::log::try_init_logger("WARN");
    let blocks: u64 = std::env::var("BOOK_BLOCKS").ok().and_then(|blocks| blocks.parse().ok()).unwrap_or(40_000);
    const PAYOUT_EVERY: u64 = 600;
    let added_up_from = blocks - 3_000;
    let params_path = std::env::temp_dir().join(format!("dahba-book-chunks-{}.json", std::process::id()));
    let params = serde_json::json!({
        "public_rewards": false,
        "pooled_rewards_activation": kaspa_consensus_core::config::params::ForkActivation::new(added_up_from),
        "reward_payout_interval": PAYOUT_EVERY,
    });
    std::fs::write(&params_path, params.to_string()).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut kaspad = Daemon::new_random_with_args(args, 10);
    let client = kaspad.start().await;
    let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Simnet, state).unwrap();
    let (dana_phrase, erin_phrase) = (new_phrase(12).unwrap(), new_phrase(12).unwrap());
    let mut whole = open(&dana_phrase, State::default());
    let mut erin = open(&erin_phrase, State::default());
    let nobody = open(&new_phrase(12).unwrap(), State::default());
    let (dana_rewards, blank) = (whole.reward_addresses(), nobody.reward_addresses());
    let began = Instant::now();
    let at = || format!("{:7.1}s", began.elapsed().as_secs_f64());

    // Addresses made ahead, on all cores: making one is most of what a block costs here
    let mut mined = 0u64;
    let mut later: Option<State> = None;
    while mined < blocks {
        let batch = 4_000.min(blocks - mined);
        let (dana, others) = (dana_rewards.many(batch as usize / 40), blank.many(batch as usize));
        for (number, address) in others.iter().enumerate() {
            // Dana's come in runs and alone: some buckets of a chunk's list hold several, most none
            let own = (number % 40 == 7 || (number / 100) % 9 == 4 && number % 100 < 3).then(|| dana.get(number / 40)).flatten();
            mine(&client, &[], own.unwrap_or(address), 1).await;
        }
        mined += batch;
        println!("{} {mined} blocks", at());
        // A wallet that was open at two thirds of the chain, and comes back at its end
        if later.is_none() && mined >= blocks * 2 / 3 {
            let mut early = open(&dana_phrase, State::default());
            early.sync(&client).await.unwrap();
            later = Some(early.state.clone());
        }
    }
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    whole.sync(&client).await.unwrap();
    println!("{} every block read: {} notes, private {}", at(), whole.state.notes.len(), format_amount(whole.balance().private));
    // She pays Erin: coins of the stretch spent within it
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let to_erin = whole.parse_destination(&erin.private_address()).unwrap();
    for _ in 0..3 {
        let amount = whole.balance().private_spendable / 50;
        let plan = whole.plan(Source::Private, to_erin.clone(), amount, feerate).unwrap();
        whole.send(&client, &plan).await.unwrap();
        mine_privately(&client, &blank, 3).await;
        whole.sync(&client).await.unwrap();
    }
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    whole.sync(&client).await.unwrap();
    erin.sync(&client).await.unwrap();
    assert!(erin.balance().private > 0);

    let held = |wallet: &Wallet| -> HashSet<[u8; 32]> { wallet.state.notes.keys().chain(wallet.state.dormant.nullifiers()).copied().collect() };
    let lines = |wallet: &Wallet| {
        let mut lines: Vec<_> = wallet.state.activity.iter().map(|line| (line.daa_score, line.transaction_id, line.time, line.private)).collect();
        lines.sort_unstable();
        lines
    };
    let same = |one: &Wallet, other: &Wallet| {
        assert_eq!(one.state.cursor, other.state.cursor);
        assert_eq!((one.balance().private, one.balance().public), (other.balance().private, other.balance().public));
        assert_eq!((one.state.tree.size(), one.state.tree.root()), (other.state.tree.size(), other.state.tree.root()));
        assert_eq!(held(one), held(other));
        assert_eq!(lines(one), lines(other));
        assert_eq!(*one.state.payments, *other.state.payments);
    };

    // The whole chain at once, the rewards after, newest first
    let read = Instant::now();
    let mut owing = open(&dana_phrase, State::default());
    owing.read_rewards_from_book(true);
    owing.owe_rewards_from(1);
    while owing.sync_step(&client).await.unwrap().1 {}
    println!("{} payments in {:.2}s; owes {:?}", at(), read.elapsed().as_secs_f64(), owing.owed_part());
    assert_eq!(owing.state.cursor, whole.state.cursor);
    // The node reads the chain into its book when it is first asked: the wallet has its
    // payments meanwhile, and until the book is there it is told so
    let asked = Instant::now();
    let question = owing.fill_question().expect("it owes itself the rewards");
    // A node that is still reading the chain into its book says so, which is not the "no" of a
    // node without one: the wallet asks again and does not take the long way
    let says = Wallet::book_says(&client, SIMNET_PARAMS.genesis.hash).await;
    assert_ne!(says, dahba_wallet::BookSays::No, "a node with a book says that it has one");
    println!("{} the book at the first question: {says:?}, {}", at(), if Wallet::fill_ask(&client, &question).await.is_nothing() { "nothing given yet" } else { "given" });
    wait_for(50, 2400, || async { Wallet::book_answers(&client, SIMNET_PARAMS.genesis.hash).await }, "the node has no book of rewards").await;
    println!("{} the node made its book in {:.2}s", at(), asked.elapsed().as_secs_f64());
    let read = Instant::now();
    let (mut slices, mut parts) = (0, Vec::new());
    while let Some(question) = owing.fill_question() {
        let answer = Wallet::fill_ask(&client, &question).await;
        assert!(!answer.is_nothing(), "the node gave nothing of its book");
        owing.fill_apply(answer);
        slices += 1;
        parts.extend(owing.owed_part());
        assert!(slices < 100_000, "the book is never read to its end");
    }
    println!("{} the book in {slices} slices, {:.2}s: {} counted; parts {:?}", at(), read.elapsed().as_secs_f64(), owing.counted_only(), parts.iter().step_by(parts.len() / 12 + 1).collect::<Vec<_>>());
    assert!(parts.windows(2).all(|pair| pair[0] <= pair[1]), "the part read goes back: {parts:?}");
    assert_eq!(owing.balance().private, whole.balance().private);
    let woke = Instant::now();
    let mut woken = 0;
    while let Some(question) = owing.wake_question() {
        let answer = Wallet::wake_ask(&client, &question).await.expect("the node gives what wakes them");
        let now = owing.wake_apply(answer);
        assert!(now > 0, "nothing woken of {} counted", owing.counted_only());
        woken += now;
    }
    println!("{} {woken} woken in {:.2}s", at(), woke.elapsed().as_secs_f64());
    same(&owing, &whole);
    assert_eq!(owing.balance(), whole.balance());

    // Away since two thirds of the chain: the rest with its rewards at once
    let mut back = open(&dana_phrase, later.expect("kept at two thirds"));
    back.read_rewards_from_book(true);
    back.owe_rewards_from(u64::MAX);
    let read = Instant::now();
    back.sync(&client).await.unwrap();
    println!("{} back after a third of the chain in {:.2}s: {} leaves passed over", at(), read.elapsed().as_secs_f64(), back.passed_over());
    assert!(back.passed_over() > 0 && back.owed_part().is_none());
    assert_eq!(back.balance().private, whole.balance().private);
    while let Some(question) = back.wake_question() {
        let answer = Wallet::wake_ask(&client, &question).await.expect("the node gives what wakes them");
        assert!(back.wake_apply(answer) > 0);
    }
    same(&back, &whole);
    assert_eq!(back.balance(), whole.balance());

    // Both pay with coins they woke
    for wallet in [&mut owing, &mut back] {
        // The other one of the same phrase may have paid meanwhile
        wallet.sync(&client).await.unwrap();
        erin.sync(&client).await.unwrap();
        let before = erin.balance().private;
        let amount = wallet.balance().private_spendable / 100;
        let plan = wallet.plan(Source::Private, to_erin.clone(), amount, feerate).unwrap();
        wallet.send(&client, &plan).await.unwrap();
        mine_privately(&client, &blank, 3).await;
        erin.sync(&client).await.unwrap();
        assert_eq!(erin.balance().private, before + amount);
    }
    client.disconnect().await.unwrap();
    kaspad.shutdown();
    let _ = std::fs::remove_file(params_path);
}

/// Times a phrase typed in anew against a running node that has the book of block rewards. A
/// measurement, not a test:
/// `DAHBA_NODE=grpc://127.0.0.1:26110 DAHBA_PHRASE=... cargo test --release -p kaspa-testing-integration book_on_a_running_node -- --ignored --nocapture`
/// The phrase is read from the environment and never printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement, run by name against a running node"]
async fn book_on_a_running_node() {
    let (Ok(node), Ok(phrase)) = (std::env::var("DAHBA_NODE"), std::env::var("DAHBA_PHRASE")) else { panic!("DAHBA_NODE and DAHBA_PHRASE") };
    // The wallet port of a node (ws:// or wss://, what a browser wallet connects to), or its gRPC port
    if node.starts_with("ws") {
        use kaspa_wrpc_client::{
            KaspaRpcClient, WrpcEncoding,
            client::{ConnectOptions, ConnectStrategy},
        };
        let network = kaspa_consensus_core::network::NetworkId::new(NetworkType::Mainnet);
        let client = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(node.as_str()), None, Some(network), None).unwrap();
        let options = ConnectOptions { block_async_connect: true, strategy: ConnectStrategy::Fallback, ..Default::default() };
        client.connect(Some(options)).await.unwrap();
        time_a_phrase(&client, &phrase).await;
        let _ = client.disconnect().await;
        return;
    }
    let client = GrpcClient::connect_with_args(
        kaspa_rpc_core::notify::mode::NotificationMode::Direct,
        node,
        None,
        false,
        None,
        false,
        Some(500_000),
        Default::default(),
    )
    .await
    .unwrap();
    time_a_phrase(&client, &phrase).await;
}

/// What `book_on_a_running_node` times, against any node a wallet can ask
async fn time_a_phrase(client: &impl RpcApi, phrase: &str) {
    let node = client.get_server_info().await.unwrap();
    println!("the node: API {}.{}, synced {}", node.rpc_api_version, node.rpc_api_revision, node.is_synced);
    let began = Instant::now();
    let at = || format!("{:7.1}s", began.elapsed().as_secs_f64());
    let mut wallet = Wallet::new_without_tokens(phrase, NetworkType::Mainnet, State::default()).unwrap();
    wallet.read_rewards_from_book(true);
    // Every step is a question to the node and its answer applied: how long each took, how many
    // of them moved the wallet up the chain, and how far it was every few seconds
    let (mut steps, mut still, mut said, mut slowest) = (0, 0, Instant::now(), Duration::ZERO);
    let mut took = Vec::new();
    loop {
        let (was, asked) = (wallet.state.blue_score, Instant::now());
        let (_, more) = wallet.sync_step(client).await.unwrap();
        steps += 1;
        took.push(asked.elapsed());
        slowest = slowest.max(asked.elapsed());
        if wallet.state.blue_score == was {
            still += 1;
        }
        if said.elapsed() >= Duration::from_secs(5) {
            said = Instant::now();
            println!("{} step {steps}: blue score {}, {} leaves, {} steps stood still, slowest {:.2}s", at(), wallet.state.blue_score, wallet.state.tree.size(), still, slowest.as_secs_f64());
        }
        if !more {
            break;
        }
    }
    took.sort();
    let middle = took[took.len() / 2].as_secs_f64();
    println!(
        "{} payments read in {steps} steps ({still} stood still; a step took {middle:.3}s in the middle, {:.2}s at most): blue score {}, {} leaves, {} notes, owes {:?}",
        at(),
        slowest.as_secs_f64(),
        wallet.state.blue_score,
        wallet.state.tree.size(),
        wallet.state.notes.len(),
        wallet.owed_part()
    );
    let (mut slices, mut said, mut nothing) = (0, Instant::now(), 0);
    while let Some(question) = wallet.fill_question() {
        let answer = Wallet::fill_ask(client, &question).await;
        if answer.is_nothing() {
            nothing += 1;
            println!("{} the node gave nothing ({:?}); waiting", at(), Wallet::book_says(client, wallet.first_block()).await);
            // A node that is reading the chain into its book takes minutes; one without a book never answers
            if nothing >= 900 {
                println!("{} given up", at());
                return;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        nothing = 0;
        wallet.fill_apply(answer);
        slices += 1;
        if said.elapsed() >= Duration::from_secs(5) || wallet.fill_question().is_none() {
            said = Instant::now();
            let owed = wallet.state.owed.as_ref().map(|owed| (owed.read_from, owed.held, owed.addresses, owed.spent.len()));
            println!("{} slice {slices}: {} counted, {:?} of the book, {owed:?}", at(), wallet.counted_only(), wallet.owed_part());
        }
    }
    println!("{} book read: {} counted coins, {} mined lines, private {}", at(), wallet.counted_only(), wallet.state.activity.len(), format_amount(wallet.balance().private));
    // The chain went on meanwhile, and the block the wallet stood on may have left it: it reads
    // on before it asks for the tree around its coins, and again where the node gave nothing
    let (mut woken, mut failed) = (0, 0);
    while failed < 5 {
        let owed_before = wallet.state.owed.as_ref().map(|owed| (owed.read_from, owed.payments.len(), owed.spent.len()));
        let stood = wallet.state.blue_score;
        let mut read = 0;
        loop {
            let more = wallet.sync_step(client).await.unwrap().1;
            read += 1;
            let owed = wallet.state.owed.as_ref().map(|owed| (owed.read_from, owed.payments.len(), owed.spent.len()));
            if owed != owed_before || !more {
                let (now, back) = (wallet.state.blue_score, wallet.stepped_back().iter().map(|step| (step.from, step.to)).collect::<Vec<_>>());
                println!("{} read on, step {read}: blue score {stood} to {now}, owed {owed_before:?} to {owed:?}, stepped back {back:?}", at());
            }
            if !more {
                break;
            }
        }
        let Some(question) = wallet.wake_question() else { break };
        let now = match Wallet::wake_ask(client, &question).await {
            Some(answer) => wallet.wake_apply(answer),
            None => 0,
        };
        if now == 0 {
            failed += 1;
            println!("{} nothing woken of {} this time", at(), wallet.counted_only());
            continue;
        }
        woken += now;
    }
    let balance = wallet.balance();
    println!("{} woken {woken}: {} notes, {} counted, private {} of which {} can be paid with", at(), wallet.state.notes.len(), wallet.counted_only(), format_amount(balance.private), format_amount(balance.private_spendable));
    println!("{} the tree is the chain's: {:?}", at(), wallet.tree_is_the_chains_now(client).await);
    println!("state: {} bytes", bincode::serialize(&wallet.state).map(|bytes| bytes.len()).unwrap_or(0));
    // What of it is large, and whether a wallet of the phrase can leave it with a node
    fn size<T: serde::Serialize>(of: &T) -> usize {
        bincode::serialize(of).map(|bytes| bytes.len()).unwrap_or(0)
    }
    let state = &wallet.state;
    println!(
        "  of it: utxos {}, notes {} ({}), tree {}, activity {} ({}), keys {}, payments {} ({}), tokens {}, counted {}, owed {}, made {} ({})",
        size(&state.utxos),
        size(&state.notes),
        state.notes.len(),
        size(&state.tree),
        size(&state.activity),
        state.activity.len(),
        size(&state.hash_based_keys),
        size(&state.payments),
        state.payments.len(),
        size(&state.tokens),
        size(&state.dormant),
        size(&state.owed),
        size(&state.made),
        state.made.len()
    );
    // As a wallet that stays open: it reads on, finds again what a block that left the chain took
    // from it, and leaves its place once what it found stands deep enough
    let ready = Instant::now();
    let mut said = None;
    loop {
        while wallet.sync_step(client).await.unwrap().1 {}
        while let Some(question) = wallet.fill_question() {
            let answer = Wallet::fill_ask(client, &question).await;
            if answer.is_nothing() {
                break;
            }
            wallet.fill_apply(answer);
        }
        match wallet.place() {
            Ok(place) => {
                println!("{} it leaves a place of {} bytes, {:.1}s after its coins were ready", at(), place.sealed.len(), ready.elapsed().as_secs_f64());
                break;
            }
            Err(why) if ready.elapsed() > Duration::from_secs(180) => {
                println!("{} it leaves no place after three minutes: {why:?}", at());
                break;
            }
            Err(why) => {
                if said.as_ref() != Some(&why) {
                    println!("{} no place yet: {why:?}", at());
                    said = Some(why);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    let balance = wallet.balance();
    println!("{} in the end: {} notes, {} counted, owes {:?}, private {}", at(), wallet.state.notes.len(), wallet.counted_only(), wallet.owed_part(), format_amount(balance.private));
}

/// A wallet that no block reward can be for does not read the blocks that hold rewards and nothing
/// else. It asks the node for the others, and for what takes its tree past the rest
/// (`get_wallet_skip`). Held against a wallet of the same phrase that reads every block: the same
/// funds, the same history, the same tree, and it proves and spends, the coins it held before a
/// stretch it passed over as well as the ones paid to it within one.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_passes_over_blocks_that_hold_nothing_for_it() {
    kaspa_core::log::try_init_logger("INFO");
    let params_path = std::env::temp_dir().join(format!("dahba-passes-over-{}.json", std::process::id()));
    std::fs::write(&params_path, r#"{"public_rewards": false}"#).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut kaspad = Daemon::new_random_with_args(args, 10);
    let client = kaspad.start().await;

    // Tokens have trees of their own, which a wallet reads from their first block: a wallet that
    // follows them passes over nothing. The main network has none.
    let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Simnet, state).unwrap();
    let alice_phrase = new_phrase(12).unwrap();
    let bob_phrase = new_phrase(12).unwrap();
    let mut alice = open(&alice_phrase, State::default());
    // Bob's addresses. This one reads nothing.
    let bob = open(&bob_phrase, State::default());
    let nobody = open(&new_phrase(12).unwrap(), State::default());
    let (alice_rewards, blank) = (alice.reward_addresses(), nobody.reward_addresses());

    // Alice mines, and the chain goes on until it has recorded a tree root that covers her rewards
    mine_privately(&client, &alice_rewards, 8).await;
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    alice.sync(&client).await.unwrap();
    let unit = alice.balance().private_spendable / 40;
    assert!(unit > 0, "Alice has nothing to pay with");
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let pay = async |from: &mut Wallet, to: Destination, amount: u64| {
        let plan = from.plan(Source::Private, to, amount, feerate).unwrap();
        from.send(&client, &plan).await.unwrap();
        mine_privately(&client, &blank, 2).await;
        from.sync(&client).await.unwrap();
    };
    let to_bob_privately = alice.parse_destination(&bob.private_address()).unwrap();
    let to_alice_privately = bob.parse_destination(&alice.private_address()).unwrap();

    // Bob is paid three times, with long stretches of nothing but rewards between and after
    pay(&mut alice, to_bob_privately.clone(), 6 * unit).await;
    mine_privately(&client, &blank, 150).await;
    pay(&mut alice, Destination::Public(bob.public_address()), 2 * unit).await;
    mine_privately(&client, &blank, 150).await;
    pay(&mut alice, to_bob_privately.clone(), unit).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;

    let same = |one: &Wallet, other: &Wallet| {
        assert_eq!(one.state.cursor, other.state.cursor);
        assert_eq!(one.balance(), other.balance());
        assert_eq!((one.state.tree.size(), one.state.tree.anchored()), (other.state.tree.size(), other.state.tree.anchored()));
        assert_eq!(one.state.tree.root(), other.state.tree.root());
        assert_eq!(one.state.notes.keys().collect::<HashSet<_>>(), other.state.notes.keys().collect::<HashSet<_>>());
        assert_eq!(one.state.activity.len(), other.state.activity.len());
        assert_eq!(*one.state.payments, *other.state.payments);
        assert_eq!((one.state.blue_score, one.state.daa_score), (other.state.blue_score, other.state.daa_score));
    };

    // The same phrase, read block by block and read by passing over
    let mut whole = open(&bob_phrase, State::default());
    whole.sync(&client).await.unwrap();
    assert_eq!(whole.passed_over(), 0);
    let mut passing = open(&bob_phrase, State::default());
    passing.pass_over_rewards(true);
    passing.sync(&client).await.unwrap();
    let leaves = passing.state.tree.size();
    assert!(passing.passed_over() > 500 && passing.passed_over() < leaves, "{} of {leaves} leaves passed over", passing.passed_over());
    same(&passing, &whole);
    assert_eq!((passing.balance().private, passing.balance().public), (7 * unit, 2 * unit));
    assert_eq!(passing.balance().private_spendable, 7 * unit);
    assert_eq!(passing.private_pieces(), 2);

    // It proves and spends what it found on the way: more than either coin alone
    let before = alice.balance().private;
    let plan = passing.plan(Source::Private, to_alice_privately.clone(), 6 * unit + unit / 2, feerate).unwrap();
    let fee = plan.fee;
    passing.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut passing, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(alice.balance().private, before + 6 * unit + unit / 2);
    assert_eq!(passing.balance().private, unit / 2 - fee);
    same(&passing, &whole);

    // Bob is away. He is paid twice more, and the chain goes a long way on.
    pay(&mut alice, to_bob_privately.clone(), 3 * unit).await;
    mine_privately(&client, &blank, 180).await;
    pay(&mut alice, Destination::Public(bob.public_address()), unit).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;

    // His wallet is opened again with what it had saved. The coin it held before (the change of
    // its payment) has a path that ended at the old tree's edge: what the node gives brings it up
    // to the new one.
    let passed_before = passing.passed_over();
    let mut reopened = open(&bob_phrase, passing.state.clone());
    reopened.pass_over_rewards(true);
    reopened.sync(&client).await.unwrap();
    whole.sync(&client).await.unwrap();
    // Of some 490 new leaves: the last two anchor intervals are read block by block
    assert!(reopened.passed_over() > 250, "{} leaves passed over, {passed_before} the first time", reopened.passed_over());
    same(&reopened, &whole);
    assert_eq!(reopened.private_pieces(), 2);
    let held = reopened.balance().private_spendable;
    assert_eq!(held, 3 * unit + unit / 2 - fee);

    // Both coins in one payment: the old one and the new one
    let before = alice.balance().private;
    let plan = reopened.plan(Source::Private, to_alice_privately, 3 * unit + unit / 4, feerate).unwrap();
    reopened.send(&client, &plan).await.unwrap();
    assert_eq!(reopened.private_pieces(), 0, "the payment spends the coin of before the stretch and the one within it");
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut reopened, &mut whole] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(alice.balance().private, before + 3 * unit + unit / 4);
    same(&reopened, &whole);

    // A wallet that is level with the chain is told there is nothing to pass over, and reads on
    let mut level = open(&bob_phrase, reopened.state.clone());
    level.pass_over_rewards(true);
    mine_privately(&client, &blank, 3).await;
    level.sync(&client).await.unwrap();
    whole.sync(&client).await.unwrap();
    assert_eq!(level.passed_over(), 0);
    same(&level, &whole);

    // A phrase that mined in another app, restored in an app that cannot know: Carol's wallet
    // shows what she was paid at once, by passing over, and a second wallet of her phrase reads
    // every block behind it. What that one has read is taken over when it has caught up.
    let carol_phrase = new_phrase(12).unwrap();
    let carol = open(&carol_phrase, State::default());
    mine_privately(&client, &carol.reward_addresses(), 6).await;
    mine_privately(&client, &blank, 40).await;
    let to_carol = alice.parse_destination(&carol.private_address()).unwrap();
    pay(&mut alice, to_carol, 2 * unit).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;

    let mut shown = open(&carol_phrase, State::default());
    let mut behind = shown.beside(shown.state.clone());
    shown.pass_over_rewards(true);
    shown.sync(&client).await.unwrap();
    assert!(shown.passed_over() > 0);
    assert_eq!(shown.balance().private, 2 * unit, "the payment shows before the rewards are found");
    assert!(!shown.mined());
    // She hands out a new address and pays Alice while the second wallet is still reading
    let handed_out = shown.next_public_address().unwrap();
    let before = alice.balance().private;
    let plan = shown.plan(Source::Private, alice.parse_destination(&alice.private_address()).unwrap(), unit, feerate).unwrap();
    let fee = plan.fee;
    shown.send(&client, &plan).await.unwrap();
    assert_eq!(shown.balance().private_spendable, 0, "what the payment uses is put aside");

    behind.keep_up_with(&shown);
    behind.sync(&client).await.unwrap();
    assert!(behind.mined());
    assert_eq!(behind.passed_over(), 0);
    let rewards = behind.balance().private - 2 * unit;
    assert!(rewards > 0);
    shown.take_from(behind);
    shown.pass_over_rewards(false);
    assert!(shown.mined());
    assert_eq!(shown.public_address(), handed_out, "the address handed out meanwhile stays the one shown");
    assert_eq!(shown.balance().private, rewards + 2 * unit);
    assert_eq!(shown.balance().private_spendable, rewards, "the payment on its way still holds what it uses");

    mine_privately(&client, &blank, 2).await;
    alice.sync(&client).await.unwrap();
    shown.sync(&client).await.unwrap();
    assert_eq!(alice.balance().private, before + unit);
    assert_eq!(shown.balance().private, rewards + unit - fee);
    let mut carol = open(&carol_phrase, State::default());
    carol.sync(&client).await.unwrap();
    assert_eq!(carol.balance(), shown.balance());
    assert_eq!((carol.state.tree.size(), carol.state.tree.root()), (shown.state.tree.size(), shown.state.tree.root()));
    assert_eq!(carol.state.notes.keys().collect::<HashSet<_>>(), shown.state.notes.keys().collect::<HashSet<_>>());
    // And it spends a reward with what is left of the payment
    let before = alice.balance().private;
    let amount = rewards / 6 + unit / 4;
    let plan = shown.plan(Source::Private, alice.parse_destination(&alice.private_address()).unwrap(), amount, feerate).unwrap();
    shown.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    alice.sync(&client).await.unwrap();
    assert_eq!(alice.balance().private, before + amount);

    // A phrase that mined more than its app keeps notes for. Dave mined in an app that holds a
    // note for every block he found, and combined and paid out of them. Restored where few notes
    // are kept, his rewards past those are only counted: the wallet shown passes over, the second
    // one reads every block behind it, and what that one has found so far shows in the balance
    // as it goes, never more than the chain holds for him and all of it once it has caught up.
    let dave_phrase = new_phrase(12).unwrap();
    let mut dave = open(&dave_phrase, State::default());
    mine_privately(&client, &dave.reward_addresses(), 30).await;
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    dave.sync(&client).await.unwrap();
    assert_eq!(dave.state.notes.len(), 30);
    let plan = dave.plan_combine(feerate).unwrap();
    dave.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    dave.sync(&client).await.unwrap();
    let to_alice = alice.parse_destination(&alice.private_address()).unwrap();
    let third = dave.balance().private_spendable / 3;
    pay(&mut dave, to_alice.clone(), third).await;
    mine_privately(&client, &dave.reward_addresses(), 10).await;
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    dave.sync(&client).await.unwrap();
    let held = dave.balance().private;

    let mut shown = open(&dave_phrase, State::default());
    shown.keep_awake_at_most(Some(4));
    let mut behind = shown.beside(shown.state.clone());
    shown.pass_over_rewards(true);
    shown.keep_spends(Some(Default::default()));
    shown.sync(&client).await.unwrap();
    assert!(shown.passed_over() > 0);
    let at_once = shown.balance().private;
    assert!(at_once > 0 && at_once < held, "what he combined and got back shows at once: {at_once} of {held}");
    assert_eq!(shown.found_beside(&behind), Some(0));
    let mut found = 0;
    loop {
        behind.keep_up_with(&shown);
        let (_, more) = behind.sync_step(&client).await.unwrap();
        let now = shown.found_beside(&behind).unwrap();
        assert!(now >= found && at_once + now <= held, "{at_once} and {now} found, {found} before, of {held}");
        found = now;
        if !more {
            break;
        }
    }
    assert_eq!(at_once + found, held, "all of it once every block was read");
    // The coins he holds, each as a note or counted: never more notes than it keeps, but for
    // the ones his payments made
    let coins = |wallet: &Wallet| wallet.state.notes.keys().chain(wallet.state.dormant.nullifiers()).copied().collect::<HashSet<[u8; 32]>>();
    assert_eq!(coins(&behind), coins(&dave));
    assert!(behind.counted_only() > 0 && dave.counted_only() == 0, "{} coins counted", behind.counted_only());
    assert!(behind.state.notes.len() <= 6, "{} notes kept", behind.state.notes.len());
    assert_eq!(behind.balance().private, held);
    shown.take_from(behind);
    shown.pass_over_rewards(false);
    shown.keep_spends(None);
    assert_eq!(shown.found_beside(&dave), None);
    assert_eq!((shown.balance().private, shown.state.tree.root()), (held, dave.state.tree.root()));
    // What it can pay with is the notes it keeps
    assert!(shown.balance().private_spendable < held && shown.balance().private_spendable > 0);
    // It leaves a place like any wallet, with the coins it counts (see
    // `wallet_takes_its_rewards_from_the_book`): not yet, with nothing put aside that deep
    assert_eq!(shown.place().err(), Some(NoPlace::NotNow));

    // Dave combines and pays again in the other app, out of coins this one only counts, and
    // mines on. Both read on, and hold the same.
    let counted = shown.counted_only();
    let plan = dave.plan_combine(feerate).unwrap();
    dave.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    dave.sync(&client).await.unwrap();
    let quarter = dave.balance().private_spendable / 4;
    pay(&mut dave, to_alice.clone(), quarter).await;
    mine_privately(&client, &dave.reward_addresses(), 5).await;
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    dave.sync(&client).await.unwrap();
    shown.sync(&client).await.unwrap();
    assert_eq!((shown.balance().private, shown.state.tree.root()), (dave.balance().private, dave.state.tree.root()));
    assert_eq!(coins(&shown), coins(&dave));
    assert!(shown.counted_only() <= counted, "{} counted, {counted} before: the ones he spent are gone", shown.counted_only());
    // Saved and opened again, it still counts them
    let mut reopened_counting = open(&dave_phrase, bincode::deserialize(&bincode::serialize(&shown.state).unwrap()).unwrap());
    reopened_counting.keep_awake_at_most(Some(4));
    assert_eq!(reopened_counting.balance().private, dave.balance().private);
    // And it pays with a note it keeps: both see it leave
    alice.sync(&client).await.unwrap();
    let before = alice.balance().private;
    let amount = shown.balance().private_spendable / 2;
    let plan = shown.plan(Source::Private, to_alice, amount, feerate).unwrap();
    shown.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut shown, &mut dave, &mut reopened_counting] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(alice.balance().private, before + amount);
    assert_eq!(shown.balance().private, dave.balance().private);
    assert_eq!(reopened_counting.balance().private, dave.balance().private);

    // The app Dave mined in keeps few notes from now on as well. Opened there with what it saved,
    // his wallet turns the notes past them into counted coins: it holds the same, the notes worth
    // the most are the ones that stay, and it pays with them. The node takes the payment, so the
    // paths that stayed are whole. Then it reads on like the wallet that keeps every note.
    let mut turned = open(&dave_phrase, bincode::deserialize(&bincode::serialize(&dave.state).unwrap()).unwrap());
    let (notes, held) = (turned.state.notes.len(), turned.balance().private);
    assert!(notes > 3 && turned.counted_only() == 0, "{notes} notes");
    let mut worth: Vec<u64> = turned.state.notes.values().map(|note| note.value).collect();
    worth.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(turned.count_past(Some(3)), notes - 3);
    assert_eq!((turned.state.notes.len(), turned.counted_only(), turned.balance().private), (3, notes - 3, held));
    assert!(turned.state.notes.values().all(|note| note.value >= worth[2]), "the three worth the most stay");
    assert_eq!(turned.state.tree.root(), dave.state.tree.root());
    assert_eq!(coins(&turned), coins(&dave));
    alice.sync(&client).await.unwrap();
    let before = alice.balance().private;
    let amount = turned.balance().private_spendable / 2;
    assert!(amount > 0);
    let plan = turned.plan(Source::Private, alice.parse_destination(&alice.private_address()).unwrap(), amount, feerate).unwrap();
    turned.send(&client, &plan).await.unwrap();
    mine_privately(&client, &dave.reward_addresses(), 4).await;
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut turned, &mut dave] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!(alice.balance().private, before + amount);
    assert_eq!((turned.balance().private, turned.state.tree.root()), (dave.balance().private, dave.state.tree.root()));
    assert_eq!(coins(&turned), coins(&dave));

    // Since Bob looked last, others paid each other. Of a block that holds payments and no note
    // of his, his wallet adds no leaf: the node tells it the tree after the block, and with it
    // what the block made of the path of the coin he holds. The same for his phrase restored
    // now, which passes over those blocks and adds the leaves of the ones that hold his notes.
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    whole.sync(&client).await.unwrap();
    let before = reopened.passed_over();
    reopened.pass_over_rewards(true);
    reopened.sync(&client).await.unwrap();
    assert!(reopened.passed_over() > before);
    same(&reopened, &whole);
    assert_eq!(reopened.private_pieces(), 1);
    let mut restored = open(&bob_phrase, State::default());
    restored.pass_over_rewards(true);
    restored.sync(&client).await.unwrap();
    same(&restored, &whole);
    // Each pays with a coin whose path went through blocks it added no leaf of: the first with
    // that coin, the second with what the first got back
    for mut bob in [reopened, restored] {
        bob.sync(&client).await.unwrap();
        let before = alice.balance().private;
        let amount = bob.balance().private_spendable / 2;
        assert!(amount > 0);
        let plan = bob.plan(Source::Private, alice.parse_destination(&alice.private_address()).unwrap(), amount, feerate).unwrap();
        bob.send(&client, &plan).await.unwrap();
        mine_privately(&client, &blank, 2 * REWARD_ANCHOR_INTERVAL).await;
        alice.sync(&client).await.unwrap();
        assert_eq!(alice.balance().private, before + amount);
    }

    client.disconnect().await.unwrap();
    kaspad.shutdown();
    let _ = std::fs::remove_file(params_path);
}

/// Wallets on a node that joined late and has no block older than its pruning point. A wallet
/// that starts there takes the note commitment tree as it was at that block and its public funds
/// from the node's index; from then on it receives, proves and spends like a wallet that read the
/// chain from the first block. What it does not see is private funds paid before that block.
/// Fetches the notes a wallet lacks as the apps do: one part of the chain at a time
async fn fetch_memos(wallet: &mut Wallet, client: &GrpcClient) {
    for _ in 0..50 {
        let Some(question) = wallet.memo_question() else { return };
        let answer = Wallet::memo_ask(client, &question).await.expect("the node answers");
        wallet.memo_apply(answer);
    }
    panic!("the notes are still not all fetched");
}

/// A note on a private payment. Both sides read it as it comes, and nobody else. A wallet that
/// passed over the stretch it is in fetches it after, and so does one whose state an app of before
/// there were notes saved. None goes to a public address, and a note costs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_payment_notes() {
    kaspa_core::log::try_init_logger("INFO");
    let params_path = std::env::temp_dir().join(format!("dahba-payment-notes-{}.json", std::process::id()));
    std::fs::write(&params_path, r#"{"public_rewards": false}"#).unwrap();
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };
    let mut kaspad = Daemon::new_random_with_args(args, 10);
    let client = kaspad.start().await;

    let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Simnet, state).unwrap();
    let (alice_phrase, bob_phrase) = (new_phrase(12).unwrap(), new_phrase(12).unwrap());
    let mut alice = open(&alice_phrase, State::default());
    let mut bob = open(&bob_phrase, State::default());
    let mut carol = open(&new_phrase(12).unwrap(), State::default());
    let nobody = open(&new_phrase(12).unwrap(), State::default());
    let (alice_rewards, blank) = (alice.reward_addresses(), nobody.reward_addresses());
    mine_privately(&client, &alice_rewards, 8).await;
    mine_privately(&client, &blank, REWARD_ANCHOR_INTERVAL).await;
    alice.sync(&client).await.unwrap();
    let unit = alice.balance().private_spendable / 40;
    assert!(unit > 0, "Alice has nothing to pay with");
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;

    // Alice pays Bob privately with a note, and Carol without one
    let note = "for the pizza on friday 🍕";
    let to_bob = alice.parse_destination(&bob.private_address()).unwrap();
    let without = alice.plan(Source::Private, to_bob.clone(), 5 * unit, feerate).unwrap();
    let plan = alice.plan(Source::Private, to_bob.saying(note).unwrap(), 5 * unit, feerate).unwrap();
    assert_eq!(plan.fee, without.fee, "a note costs nothing");
    let said = alice.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    alice.sync(&client).await.unwrap();
    let plan = alice.plan(Source::Private, alice.parse_destination(&carol.private_address()).unwrap(), 2 * unit, feerate).unwrap();
    let unsaid = alice.send(&client, &plan).await.unwrap();
    mine_privately(&client, &blank, 2).await;
    for wallet in [&mut alice, &mut bob, &mut carol] {
        wallet.sync(&client).await.unwrap();
    }
    assert_eq!((bob.balance().private, carol.balance().private), (5 * unit, 2 * unit));
    assert_eq!((alice.state.memos.of(&said), bob.state.memos.of(&said)), (Some(note), Some(note)));
    assert_eq!((alice.state.memos.of(&unsaid), carol.state.memos.of(&unsaid)), (None, None));
    assert_eq!(carol.state.memos.of(&said), None, "nobody else reads it");
    assert!(!alice.state.memos.lacks_some() && !bob.state.memos.lacks_some());

    // None goes to a public address
    let public = alice.parse_destination(&bob.public_address().to_string()).unwrap();
    assert!(matches!(public.saying(note), Err(Error::MemoInPublic)));

    // The chain goes a long way on. Bob's phrase in a wallet that passes over it finds the payment
    // without its note, and fetches the note after.
    mine_privately(&client, &blank, 3 * REWARD_ANCHOR_INTERVAL).await;
    let mut passing = open(&bob_phrase, State::default());
    passing.pass_over_rewards(true);
    passing.sync(&client).await.unwrap();
    assert!(passing.passed_over() > 0);
    assert_eq!(passing.balance().private, 5 * unit);
    assert_eq!(passing.state.memos.of(&said), None, "passed over, a payment of coins comes without its note");
    assert!(passing.state.memos.lacks_some());
    fetch_memos(&mut passing, &client).await;
    assert_eq!(passing.state.memos.of(&said), Some(note));

    // What an app of before there were notes saved of either side: opened, its notes are fetched
    for (phrase, state) in [(&bob_phrase, &bob.state), (&alice_phrase, &alice.state)] {
        let mut before = state.clone();
        before.memos = Default::default();
        let mut opened = open(phrase, before);
        // An app reads on from it as soon as it is opened, and looks for the notes it lacks then
        opened.sync(&client).await.unwrap();
        assert!(opened.state.memos.of(&said).is_none() && opened.state.memos.lacks_some());
        fetch_memos(&mut opened, &client).await;
        assert_eq!((opened.state.memos.of(&said), opened.state.memos.of(&unsaid)), (Some(note), None));
    }
    let _ = std::fs::remove_file(&params_path);
}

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
