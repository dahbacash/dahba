//! `dahba-signer` against a real node: the addresses it makes are a wallet's, the node lists the
//! coins paid to them, and what it signs from that list alone is taken by the node, to a public
//! address and to a private one. Run with `--release`:
//! `cargo test -p kaspa-testing-integration --release signer_through_a_node`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
};
use dahba_signer::{AddressKind, At, Coin, Signer, check_address};
use dahba_wallet::{Source, State, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType, tx::Transaction};
use kaspa_grpc_client::GrpcClient;
use kaspa_rpc_core::{RpcTransaction, api::rpc::RpcApi};

const COIN: u64 = SOMPI_PER_KASPA;

/// The coins the node lists at the signer's first `count` addresses and at its change address, as the signer takes them,
/// once the list is `as_expected`: the node's index of coins follows a new block a moment later
async fn listed(client: &GrpcClient, signer: &Signer, count: u32, as_expected: impl Fn(&[Coin]) -> bool) -> Vec<Coin> {
    let mut addresses = signer.addresses(0..count);
    addresses.push(signer.change_address());
    let at = |place: usize| if place == count as usize { At::Change } else { At::Number(place as u32) };
    let mut last = vec![];
    for _ in 0..200 {
        let coins: Vec<Coin> = client
            .get_utxos_by_addresses(addresses.clone())
            .await
            .unwrap()
            .iter()
            .map(|entry| Coin {
                transaction_id: entry.outpoint.transaction_id,
                index: entry.outpoint.index,
                amount: entry.utxo_entry.amount,
                at: at(addresses.iter().position(|own| Some(own) == entry.address.as_ref()).unwrap()),
            })
            .collect();
        if as_expected(&coins) {
            return coins;
        }
        last = coins;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the node did not come to list the coins that were expected, it lists {last:?}");
}

fn total(coins: &[Coin]) -> u64 {
    coins.iter().map(|coin| coin.amount).sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn signer_through_a_node() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);

    // Its addresses are the ones a wallet app of the same phrase shows
    let phrase = new_phrase(24).unwrap();
    let mut signer = Signer::open(&phrase, NetworkType::Simnet).unwrap();
    let mut app = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
    assert_eq!(signer.address(0), app.public_address());
    assert_eq!(signer.address(1), app.next_public_address().unwrap());
    assert_ne!(signer.address(3), signer.address(12));
    drop(app);

    // Two customers pay in, each to an address of their own: numbers 3 and 12
    let mut alice = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &alice.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    alice.sync(&client).await.unwrap();
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    for (index, amount) in [(3, 40 * COIN), (12, 25 * COIN), (3, 10 * COIN)] {
        let destination = alice.parse_destination(&signer.address(index).to_string()).unwrap();
        for plan in alice.plan_all(Source::Public, destination, amount, feerate).unwrap() {
            alice.send(&client, &plan).await.unwrap();
        }
        mine(&client, &[], &blank_address, 2).await;
        alice.sync(&client).await.unwrap();
    }

    // The node lists them, and nothing else is needed to pay out
    let coins = listed(&client, &signer, 20, |coins| coins.len() == 3).await;
    assert_eq!(total(&coins), 75 * COIN);
    assert_eq!(coins.iter().filter(|coin| coin.at == At::Number(3)).count(), 2);

    // A customer withdraws 60 to a public address: two coins are spent, the rest comes back as change
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let bobs = bob.public_address().to_string();
    assert_eq!(check_address(&bobs, NetworkType::Simnet), Ok(AddressKind::Public));
    assert!(check_address(&bobs, NetworkType::Mainnet).is_err(), "an address of another network");
    assert!(check_address("dahba1qnotanaddress", NetworkType::Mainnet).is_err());
    let signed = signer.pay(&coins, &bobs, 60 * COIN, feerate).unwrap();
    assert_eq!(signed.len(), 1);
    let paid = &signed[0];
    assert_eq!(paid.spends().len(), 2);
    assert_eq!(65 * COIN, 60 * COIN + paid.fee + paid.change);
    // What the program prints and reads back is the same transaction
    let written = serde_json::to_string(&RpcTransaction::from(&paid.transaction)).unwrap();
    let read: RpcTransaction = serde_json::from_str(&written).unwrap();
    assert_eq!(Transaction::try_from(read.clone()).unwrap().id(), paid.transaction.id());
    assert_eq!(client.submit_transaction(read, false).await.unwrap(), paid.transaction.id());
    mine(&client, &[], &blank_address, 2).await;
    bob.sync(&client).await.unwrap();
    assert_eq!(bob.balance().public, 60 * COIN);

    // The change is a coin at the change address, beside the one that was not spent
    let coins = listed(&client, &signer, 20, |coins| coins.len() == 2).await;
    assert_eq!(total(&coins), 15 * COIN - paid.fee);
    assert!(coins.iter().any(|coin| coin.at == At::Change && coin.amount == paid.change));
    assert_ne!(signer.change_address(), signer.address(0));

    // A withdrawal to a private address
    let private = bob.private_address();
    assert_eq!(check_address(&private, NetworkType::Simnet), Ok(AddressKind::Private));
    let signed = signer.pay(&coins, &private, 4 * COIN, feerate).unwrap();
    let spent = signed[0].spends()[0];
    for signed in &signed {
        client.submit_transaction((&signed.transaction).into(), false).await.unwrap();
    }
    mine(&client, &[], &blank_address, 2).await;
    bob.sync(&client).await.unwrap();
    assert_eq!(bob.balance().private, 4 * COIN);
    let left = listed(&client, &signer, 20, |coins| !coins.iter().any(|coin| (coin.transaction_id, coin.index) == (spent.transaction_id, spent.index))).await;
    assert_eq!(left.len(), 2);
    assert!(left.iter().all(|coin| coin.at == At::Change), "what is left is the change of the two payments");
    assert_eq!(total(&left), 11 * COIN - paid.fee - signed.iter().map(|signed| signed.fee).sum::<u64>());

    // More than there is, and a coin listed twice, are turned down
    assert!(signer.pay(&left, &bobs, 1_000 * COIN, feerate).is_err());
    let twice = [left[0].clone(), left[0].clone()];
    assert!(signer.pay(&twice, &bobs, COIN, feerate).is_err());
    // A coin that was spent: the signer signs what it is told, the node refuses it
    let again = signer.pay(&coins, &bobs, COIN, feerate).unwrap();
    assert!(client.submit_transaction((&again[0].transaction).into(), false).await.is_err());
}
