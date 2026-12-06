//! How fast payments are: measured on one machine, against a real node that finds ten blocks a
//! second. Prints the numbers; run it with
//! `cargo test --release -p kaspa-testing-integration speed -- --nocapture`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
};
use dahba_shielded::{check_in_isolation, encoding::decode, verify_batch, verifying_key};
use dahba_wallet::{Destination, Source, State, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{
    constants::SOMPI_PER_KASPA,
    hashing::tx::shielded_sighash,
    mass::{ContextualMasses, Mass, MassCalculator},
    network::NetworkType,
    shielded::pool_bundles,
    tx::Transaction,
};
use kaspa_grpc_client::GrpcClient;
use kaspa_rpc_core::api::rpc::RpcApi;
use std::time::{Duration, Instant};

const COIN: u64 = SOMPI_PER_KASPA;
/// The time between blocks on every Dahba network
const BLOCK_TIME: Duration = Duration::from_millis(100);

/// Plans and sends a payment. Returns when it was started and how long the sender's machine worked
/// on it (for a private payment that is mostly the proof).
async fn send(client: &GrpcClient, sender: &mut Wallet, source: Source, destination: Destination, amount: u64) -> (Instant, Duration) {
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let start = Instant::now();
    let plan = sender.plan(source, destination, amount, feerate).unwrap();
    sender.send(client, &plan).await.unwrap();
    (start, start.elapsed())
}

/// Keeps reading the chain with `wallet` until `seen` holds, and returns the time since `since`
async fn until(client: &GrpcClient, wallet: &mut Wallet, since: Instant, seen: impl Fn(&Wallet) -> bool) -> Duration {
    loop {
        wallet.sync(client).await.unwrap();
        if seen(wallet) {
            return since.elapsed();
        }
        assert!(since.elapsed() < Duration::from_secs(60), "the payment did not show up");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// How many transactions like this one fit in a block
fn per_block(transaction: &Transaction) -> u64 {
    let calculator = MassCalculator::new_with_consensus_params(&SIMNET_PARAMS);
    let limits = SIMNET_PARAMS.block_mass_limits;
    // Storage mass depends on the inputs spent; for ordinary payments it is far below the other two
    let mass =
        Mass::new(calculator.calc_non_contextual_masses(transaction), ContextualMasses::new(0)).normalized_max(&limits.cofactors());
    limits.reference() / mass
}

fn millis(durations: &[Duration]) -> String {
    let all: Vec<_> = durations.iter().map(|duration| duration.as_millis().to_string()).collect();
    let mean = durations.iter().sum::<Duration>().as_millis() / durations.len() as u128;
    format!("{mean} ms on average ({} ms)", all.join(", "))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn payment_speed() {
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);
    let mut alice = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();

    mine(&client, &[], &alice.public_address(), 8).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    // As the app does when it starts
    dahba_wallet::warm_up();
    verifying_key();

    // From here on a block every tenth of a second, like the real network
    let miner = kaspad.new_client().await;
    let miner_address = blank_address.clone();
    let mining = tokio::spawn(async move {
        loop {
            let tick = Instant::now();
            let template = miner.get_block_template(miner_address.clone(), vec![]).await.unwrap();
            miner.submit_block(template.block, false).await.unwrap();
            tokio::time::sleep(BLOCK_TIME.saturating_sub(tick.elapsed())).await;
        }
    });

    // Public payments
    let (mut public_made, mut public_wait) = (vec![], vec![]);
    for round in 1..=5 {
        let (start, made) = send(&client, &mut alice, Source::Public, Destination::Public(bob.public_address()), 3 * COIN).await;
        let seen = until(&client, &mut bob, start, |bob| bob.balance().public == round * 3 * COIN).await;
        public_made.push(made);
        public_wait.push(seen.saturating_sub(made));
        alice.sync(&client).await.unwrap();
    }

    // Alice moves coins into her private balance, pays Bob privately, and Bob takes some back out
    let (mut private_made, mut private_wait) = (vec![], vec![]);
    let to_private = alice.own_destination(Source::Public);
    let (start, made) = send(&client, &mut alice, Source::Public, to_private, 100 * COIN).await;
    let seen = until(&client, &mut alice, start, |alice| alice.balance().private == 100 * COIN).await;
    private_made.push(made);
    private_wait.push(seen.saturating_sub(made));
    for round in 1..=3 {
        let destination = alice.parse_destination(&bob.private_address()).unwrap();
        let (start, made) = send(&client, &mut alice, Source::Private, destination, 10 * COIN).await;
        let seen = until(&client, &mut bob, start, |bob| bob.balance().private == round * 10 * COIN).await;
        private_made.push(made);
        private_wait.push(seen.saturating_sub(made));
        // Her change comes back as a new note, which the next payment spends
        until(&client, &mut alice, start, |alice| alice.balance().private_spendable > 0).await;
    }
    let to_public = bob.own_destination(Source::Private);
    let before = bob.balance().public;
    let (start, made) = send(&client, &mut bob, Source::Private, to_public, 5 * COIN).await;
    let seen = until(&client, &mut bob, start, |bob| bob.balance().public == before + 5 * COIN).await;
    private_made.push(made);
    private_wait.push(seen.saturating_sub(made));
    mining.abort();

    // What a node spends on checking a private payment, one at a time and several at once
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let private: Vec<Transaction> = (1..=4)
        .map(|coins| {
            let destination = alice.parse_destination(&bob.private_address()).unwrap();
            alice.build(&alice.plan(Source::Private, destination, coins * COIN, feerate).unwrap()).unwrap()
        })
        .collect();
    let public = alice.build(&alice.plan(Source::Public, Destination::Public(bob.public_address()), COIN, feerate).unwrap()).unwrap();
    let singly: Vec<Duration> = private
        .iter()
        .map(|transaction| {
            let start = Instant::now();
            check_in_isolation(transaction).unwrap();
            start.elapsed()
        })
        .collect();
    let bundles: Vec<_> = private
        .iter()
        .map(|transaction| {
            let bundles = pool_bundles(transaction).unwrap();
            (decode(&bundles[0].payload).unwrap(), shielded_sighash(transaction, &bundles).as_bytes())
        })
        .collect();
    let start = Instant::now();
    verify_batch(bundles.iter().map(|(bundle, sighash)| (bundle, *sighash))).unwrap();
    let together = start.elapsed() / private.len() as u32;

    let (public_per_block, private_per_block) = (per_block(&public), per_block(&private[0]));
    let blocks_per_second = 1000 / BLOCK_TIME.as_millis() as u64;
    println!();
    println!("== Payment speed, one machine, a block every {} ms ==", BLOCK_TIME.as_millis());
    println!("Public payment");
    println!("  made and handed to the node in      {}", millis(&public_made));
    println!("  then seen by the receiver after     {}", millis(&public_wait));
    println!("  room for {public_per_block} a block, {} a second", public_per_block * blocks_per_second);
    println!("Private payment (in, private to private three times, out)");
    println!("  made, proof included, in            {}", millis(&private_made));
    println!("  then seen by the receiver after     {}", millis(&private_wait));
    println!("  room for {private_per_block} a block, {} a second", private_per_block * blocks_per_second);
    println!("  a node checks one in                {}", millis(&singly));
    println!("  and four at once in                 {} ms each", together.as_millis());
    println!();

    // Generous limits: this is a record of the numbers, and a guard against a gross slowdown
    assert!(public_wait.iter().all(|wait| *wait < Duration::from_secs(3)), "{public_wait:?}");
    assert!(private_wait.iter().all(|wait| *wait < Duration::from_secs(3)), "{private_wait:?}");
    assert!(private_made.iter().all(|made| *made < Duration::from_secs(30)), "{private_made:?}");
    // A public payment is from a quantum-safe address: two signatures and a script, 8,247 bytes. Its
    // size sets its weight, 16,494 grams, and 30 of them fill a block.
    assert!(public_per_block >= 30 && private_per_block >= 5);

    client.disconnect().await.unwrap();
    kaspad.shutdown();
}
