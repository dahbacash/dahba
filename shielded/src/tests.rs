#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashMap;

use kaspa_consensus_core::{
    shielded::{
        COIN_POOL, PoolBundle, ShieldedPayload, ShieldedTip, anchor_outpoint, marker_entry, nullifier_outpoint, payload_size,
        pool_anchor_outpoint, pool_bundles,
    },
    subnets::{SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    tx::Transaction,
    utxo::utxo_collection::UtxoCollection,
};
use kaspa_hashes::Hash;
use orchard::{
    builder::{Builder, BundleType},
    bundle::{BundleVersion, Flags},
    circuit::{ProvingKey, VerifyingKey},
    keys::{FullViewingKey, Scope, SpendAuthorizingKey, SpendingKey},
    value::NoteValue,
};

use crate::{
    BundleToSeal, PoolBundleToSeal, PoolError, PoolHead, ShieldedTxError, VerifyError, check_in_isolation, check_in_utxo_context,
    check_structure,
    encoding::{decode, encode},
    merkle_path, pool_version, prove_bundle, rng, seal_pools_transaction, seal_transaction,
    verify::ensure_pool_version,
};

fn full_viewing_key(seed: u8) -> (SpendingKey, FullViewingKey) {
    let sk = SpendingKey::from_bytes([seed; 32]).unwrap();
    let fvk = FullViewingKey::from(&sk);
    (sk, fvk)
}

/// A bundle as one for the coin's own pool
fn coin(payload: ShieldedPayload) -> PoolBundle {
    PoolBundle { pool: COIN_POOL, payload }
}

fn empty_tx() -> Transaction {
    Transaction::new(0, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, vec![])
}

/// What consensus does when it accepts a shielded transaction, on an in-memory UTXO set.
fn accept(tx: &Transaction, head: &mut PoolHead, utxos: &mut UtxoCollection) {
    let payload = ShieldedPayload::parse(&tx.payload).unwrap();
    check_in_utxo_context(&coin(payload), &*utxos).unwrap();
    head.apply(&payload).unwrap();
    for nullifier in payload.nullifiers() {
        utxos.insert(nullifier_outpoint(nullifier), marker_entry(0));
    }
}

#[test]
fn shield_then_spend_and_unshield() {
    let pk = ProvingKey::build(pool_version().circuit_version());
    let (alice_sk, alice_fvk) = full_viewing_key(7);
    let alice = alice_fvk.address_at(0u32, Scope::External);
    let bob = full_viewing_key(9).1.address_at(0u32, Scope::External);

    let mut utxos = UtxoCollection::new();
    let mut head = PoolHead::from_tip(&ShieldedTip::default()).unwrap();
    let empty_anchor = orchard::Anchor::from_bytes(head.root()).unwrap();
    assert_eq!(head.root(), crate::empty_anchor());

    // Shield 5000 to Alice: value enters the pool.
    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, empty_anchor).unwrap();
    builder.add_output(None, alice, NoteValue::from_raw(5000), [0; 512]).unwrap();
    let (unauthorized, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
    let note_index = meta.output_action_index(0).unwrap();
    let (note, _, _) = unauthorized.decrypt_output_with_key(note_index, &alice_fvk.to_ivk(Scope::External)).unwrap();
    let mut shield = empty_tx();
    seal_transaction(&mut shield, unauthorized, &pk, &[]).unwrap();

    assert_eq!(check_in_isolation(&shield), Ok(()));
    let payload = ShieldedPayload::parse(&shield.payload).unwrap();
    assert_eq!(payload.value_balance(), -5000);
    assert_eq!(encode(&decode(&payload).unwrap()), shield.payload, "the encoding round-trips");

    // The bundle is bound to its transaction: change anything and it no longer verifies.
    let mut tampered = shield.clone();
    tampered.lock_time = 1;
    assert_eq!(check_in_isolation(&tampered), Err(ShieldedTxError::Verify(VerifyError::Invalid)));
    let mut tampered = shield.clone();
    tampered.payload[2] ^= 1; // value balance
    assert_eq!(check_in_isolation(&tampered), Err(ShieldedTxError::Verify(VerifyError::Invalid)));

    accept(&shield, &mut head, &mut utxos);
    assert_eq!(head.to_tip().pool_balance, 5000);
    let tip = head.to_tip();
    assert_eq!(PoolHead::from_tip(&tip).unwrap().root(), head.root(), "the tip round-trips");
    assert_eq!(PoolHead::from_tip(&ShieldedTip { frontier: tip.frontier[1..].to_vec(), ..tip }).unwrap_err(), PoolError::CorruptTip);

    // Alice pays Bob 3000 inside the pool and takes 2000 out.
    let commitments: Vec<_> = payload.commitments().copied().collect();
    let path = merkle_path(&commitments, note_index).unwrap();
    let anchor = orchard::Anchor::from_bytes(head.root()).unwrap();
    assert_eq!(path.root(note.commitment().into()), anchor, "the pool's tree matches an independently built one");

    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
    builder.add_spend(alice_fvk, note, path).unwrap();
    builder.add_output(None, bob, NoteValue::from_raw(3000), [0; 512]).unwrap();
    let (unauthorized, _) = builder.build::<i64>(rng()).unwrap().unwrap();
    let mut spend = empty_tx();
    seal_transaction(&mut spend, unauthorized, &pk, &[SpendAuthorizingKey::from(&alice_sk)]).unwrap();

    let started = std::time::Instant::now();
    assert_eq!(check_in_isolation(&spend), Ok(()));
    eprintln!("stateless check of a 2-action shielded transaction: {:?}", started.elapsed());
    let payload = ShieldedPayload::parse(&spend.payload).unwrap();
    assert_eq!(payload.value_balance(), 2000);

    // The root is not an anchor until consensus records it.
    assert_eq!(check_in_utxo_context(&coin(payload), &utxos), Err(PoolError::UnknownAnchor));
    utxos.insert(anchor_outpoint(&head.root()), marker_entry(0));
    assert_eq!(check_in_utxo_context(&coin(payload), &utxos), Ok(()));

    // The pool never pays out more than it holds, even for a valid proof.
    let drained = PoolHead::from_tip(&ShieldedTip { pool_balance: 1999, ..head.to_tip() }).unwrap();
    assert_eq!(drained.balance_after(payload.value_balance()), Err(PoolError::PoolUnderflow));

    accept(&spend, &mut head, &mut utxos);
    assert_eq!(head.to_tip().pool_balance, 3000);

    // The same note cannot be spent again.
    assert_eq!(check_in_utxo_context(&coin(payload), &utxos), Err(PoolError::NullifierSpent));
}

/// What consensus does when it accepts a transaction that carries a list of bundles: each bundle
/// goes to its own pool, the nullifiers of all go into the one set, and the new tree root of every
/// pool that took a bundle becomes an anchor of that pool.
fn accept_list(tx: &Transaction, heads: &mut HashMap<Hash, PoolHead>, utxos: &mut UtxoCollection) {
    let bundles = pool_bundles(tx).unwrap();
    for bundle in bundles.iter() {
        check_in_utxo_context(bundle, &*utxos).unwrap();
    }
    for bundle in bundles.iter() {
        let head = heads.entry(bundle.pool).or_insert_with(|| PoolHead::from_tip(&ShieldedTip::default()).unwrap());
        head.apply(&bundle.payload).unwrap();
        utxos.insert(pool_anchor_outpoint(bundle.pool, &head.root()), marker_entry(0));
        for nullifier in bundle.payload.nullifiers() {
            utxos.insert(nullifier_outpoint(nullifier), marker_entry(0));
        }
    }
}

/// The check of every bundle of a transaction against the state of its pool
fn in_context(tx: &Transaction, utxos: &UtxoCollection) -> Result<(), PoolError> {
    pool_bundles(tx).unwrap().iter().try_for_each(|bundle| check_in_utxo_context(bundle, utxos))
}

fn list_tx() -> Transaction {
    Transaction::new(1, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED_POOLS, 0, vec![])
}

/// A token's pool runs on the very proofs of the coin's pool and is a pool of its own all the same.
/// Nothing in a note or a proof says which pool it is for: a note belongs where its commitment was
/// put in the tree, and is spent against a root that only that pool has had.
#[test]
fn a_token_pool_is_a_pool_of_its_own() {
    let pk = ProvingKey::build(pool_version().circuit_version());
    let (alice_sk, alice_fvk) = full_viewing_key(7);
    let alice = alice_fvk.address_at(0u32, Scope::External);
    let bob = full_viewing_key(9).1.address_at(0u32, Scope::External);
    let (token, other) = (Hash::from_bytes([5; 32]), Hash::from_bytes([9; 32]));
    let empty_anchor = orchard::Anchor::from_bytes(crate::empty_anchor()).unwrap();
    let mut utxos = UtxoCollection::new();
    let mut heads = HashMap::new();

    // One transaction pays 5000 of the token into the token's pool and 800 coins into the coin's,
    // both to Alice
    let pay_in = |amount| {
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, empty_anchor).unwrap();
        builder.add_output(None, alice, NoteValue::from_raw(amount), [0; 512]).unwrap();
        let (bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
        let index = meta.output_action_index(0).unwrap();
        let (note, _, _) = bundle.decrypt_output_with_key(index, &alice_fvk.to_ivk(Scope::External)).unwrap();
        (bundle, index, note)
    };
    let (token_bundle, token_note_index, token_note) = pay_in(5000);
    let (coin_bundle, _, _) = pay_in(800);
    let mut shield = list_tx();
    let to_seal = vec![
        // Given out of order: sealing puts the coin's bundle first
        PoolBundleToSeal { pool: token, bundle: token_bundle.into(), spend_keys: &[] },
        PoolBundleToSeal { pool: COIN_POOL, bundle: coin_bundle.into(), spend_keys: &[] },
    ];
    seal_pools_transaction(&mut shield, to_seal, &pk).unwrap();
    assert_eq!(check_in_isolation(&shield), Ok(()));
    let bundles = pool_bundles(&shield).unwrap();
    assert_eq!(
        bundles.iter().map(|bundle| (bundle.pool, bundle.payload.value_balance())).collect::<Vec<_>>(),
        [(COIN_POOL, -800), (token, -5000)]
    );

    // Every bundle signs the whole list and the pool each bundle is for. So the token's bundle
    // cannot be given another name,
    let token_name_at = 1 + 32 + payload_size(bundles[0].payload.action_count());
    let mut renamed = shield.clone();
    renamed.payload[token_name_at..token_name_at + 32].copy_from_slice(&other.as_bytes());
    assert_eq!(check_in_isolation(&renamed), Err(ShieldedTxError::Verify(VerifyError::Invalid)));
    // nor its amount changed,
    let mut tampered = shield.clone();
    tampered.payload[token_name_at + 32 + 2] ^= 1;
    assert_eq!(check_in_isolation(&tampered), Err(ShieldedTxError::Verify(VerifyError::Invalid)));
    // nor a bundle left out, nor one sent on its own as the coin's
    let mut coin_only = shield.clone();
    coin_only.payload.truncate(token_name_at);
    coin_only.payload[0] = 1;
    assert_eq!(pool_bundles(&coin_only).unwrap().len(), 1);
    assert_eq!(check_in_isolation(&coin_only), Err(ShieldedTxError::Verify(VerifyError::Invalid)));
    let mut alone = empty_tx();
    alone.payload = shield.payload[token_name_at + 32..].to_vec();
    assert_eq!(check_in_isolation(&alone), Err(ShieldedTxError::Verify(VerifyError::Invalid)));

    // A token is counted in whole numbers of its own, with no ceiling at the coin's supply. The one
    // number a script cannot hold is turned down.
    let mut huge = shield.clone();
    huge.payload[token_name_at + 32 + 2..][..8].copy_from_slice(&i64::MAX.to_le_bytes());
    assert!(check_structure(&huge).is_ok());
    huge.payload[token_name_at + 32 + 2..][..8].copy_from_slice(&i64::MIN.to_le_bytes());
    assert_eq!(check_structure(&huge).unwrap_err(), ShieldedTxError::ValueBalanceOutOfRange(i64::MIN));
    let mut too_many_coins = shield.clone();
    too_many_coins.payload[1 + 32 + 2..][..8].copy_from_slice(&i64::MAX.to_le_bytes());
    assert_eq!(check_structure(&too_many_coins).unwrap_err(), ShieldedTxError::ValueBalanceOutOfRange(i64::MAX));

    accept_list(&shield, &mut heads, &mut utxos);
    assert_eq!((heads[&COIN_POOL].to_tip().pool_balance, heads[&token].to_tip().pool_balance), (800, 5000));
    assert_ne!(heads[&COIN_POOL].root(), heads[&token].root());

    // Alice spends her token note: 3000 to Bob and 2000 back to herself, all within the pool
    let commitments: Vec<_> = bundles[1].payload.commitments().copied().collect();
    let path = merkle_path(&commitments, token_note_index).unwrap();
    let token_root = heads[&token].root();
    let spend = || {
        let anchor = orchard::Anchor::from_bytes(token_root).unwrap();
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
        builder.add_spend(alice_fvk.clone(), token_note, path.clone()).unwrap();
        builder.add_output(None, bob, NoteValue::from_raw(3000), [0; 512]).unwrap();
        builder.add_output(None, alice, NoteValue::from_raw(2000), [0; 512]).unwrap();
        builder.build::<i64>(rng()).unwrap().unwrap().0
    };
    let keys = [SpendAuthorizingKey::from(&alice_sk)];
    let spend_in = |pool: Hash| {
        let mut tx = list_tx();
        seal_pools_transaction(&mut tx, vec![PoolBundleToSeal { pool, bundle: spend().into(), spend_keys: &keys }], &pk).unwrap();
        tx
    };

    // In the token's own pool the spend is good
    let honest = spend_in(token);
    assert_eq!(check_in_isolation(&honest), Ok(()));
    assert_eq!(in_context(&honest, &utxos), Ok(()));

    // A bundle proven before its transaction is known goes into any transaction: the proof says
    // nothing of the transaction it is in, the signatures made at sealing do
    let ahead = prove_bundle(spend(), &pk).unwrap();
    for lock_time in [0, 7] {
        let mut tx = list_tx();
        tx.lock_time = lock_time;
        let to_seal = vec![PoolBundleToSeal { pool: token, bundle: BundleToSeal::Proven(ahead.clone()), spend_keys: &keys }];
        seal_pools_transaction(&mut tx, to_seal, &pk).unwrap();
        assert_eq!(check_in_isolation(&tx), Ok(()));
        assert_eq!(in_context(&tx, &utxos), Ok(()));
    }

    // The same note spent as another token, or as coins (in a list, or the older way). The proof
    // and the signatures are as good as before: what turns it down is the root, which is the
    // token's and no anchor of any other pool.
    let as_coins = {
        let mut tx = empty_tx();
        seal_transaction(&mut tx, spend(), &pk, &keys).unwrap();
        tx
    };
    for cheat in [spend_in(other), spend_in(COIN_POOL), as_coins] {
        assert_eq!(check_in_isolation(&cheat), Ok(()));
        assert_eq!(in_context(&cheat, &utxos), Err(PoolError::UnknownAnchor));
    }

    // The same note in two bundles of one transaction is turned down before any proof is looked at
    let mut twice = list_tx();
    let to_seal = vec![
        PoolBundleToSeal { pool: token, bundle: spend().into(), spend_keys: &keys },
        PoolBundleToSeal { pool: other, bundle: spend().into(), spend_keys: &keys },
    ];
    seal_pools_transaction(&mut twice, to_seal, &pk).unwrap();
    assert_eq!(check_structure(&twice).unwrap_err(), ShieldedTxError::DuplicateNullifier);

    // Once spent, a note is spent for every pool: the nullifiers are one set. A second spend is
    // turned down in its own pool, and would be in any other even if that pool had the same root.
    let other_spend = spend_in(other);
    accept_list(&honest, &mut heads, &mut utxos);
    assert_eq!(heads[&token].to_tip().pool_balance, 5000, "a payment within the pool");
    assert_eq!(in_context(&spend_in(token), &utxos), Err(PoolError::NullifierSpent));
    assert_eq!(in_context(&other_spend, &utxos), Err(PoolError::UnknownAnchor));
    utxos.insert(pool_anchor_outpoint(other, &token_root), marker_entry(0));
    assert_eq!(in_context(&other_spend, &utxos), Err(PoolError::NullifierSpent));
}

/// A block reward is a note consensus makes from public data, with no proof. Its owner spends it like
/// any other note, with an ordinary proof that every node accepts.
#[test]
fn a_block_reward_is_born_in_the_pool_and_spent_from_it() {
    use crate::reward::{reward_address, reward_commitment, reward_note, reward_script, template_only_script};
    use kaspa_hashes::Hash;

    let pk = ProvingKey::build(pool_version().circuit_version());
    let (miner_sk, miner_fvk) = full_viewing_key(7);
    let miner = miner_fvk.address_at(123u32, Scope::External);
    let bob = full_viewing_key(9).1.address_at(0u32, Scope::External);
    let script = reward_script(&miner);
    let coinbase_id = Hash::from_bytes([5; 32]);

    // The script is the address, and anything else is not one
    assert_eq!(reward_address(script.script()), Some(miner));
    assert_eq!(reward_address(&script.script()[1..]), None);
    assert_eq!(reward_address(&[0xff; 43]), None);
    assert_eq!(reward_commitment(coinbase_id, 0, &[0xff; 43], 9000), None);
    assert!(reward_address(template_only_script().script()).is_some());

    // Every node arrives at the same note, and no two rewards share one
    let note = reward_note(coinbase_id, 0, script.script(), 9000).unwrap();
    let commitment = reward_commitment(coinbase_id, 0, script.script(), 9000).unwrap();
    assert_eq!(reward_commitment(coinbase_id, 0, script.script(), 9000), Some(commitment));
    let others = [
        reward_note(coinbase_id, 1, script.script(), 9000).unwrap(),
        reward_note(Hash::from_bytes([6; 32]), 0, script.script(), 9000).unwrap(),
    ];
    for other in others {
        assert_ne!(other.rho(), note.rho());
        assert_ne!(other.nullifier(&miner_fvk), note.nullifier(&miner_fvk));
    }
    // The miner's wallet knows the address as its own, another wallet does not
    assert!(miner_fvk.to_ivk(Scope::External).diversifier_index(&miner).is_some());
    assert!(full_viewing_key(9).1.to_ivk(Scope::External).diversifier_index(&miner).is_none());

    // Two rewards enter the pool: its balance grows and the tree holds both
    let mut utxos = UtxoCollection::new();
    let mut head = PoolHead::from_tip(&ShieldedTip::default()).unwrap();
    assert!(head.add_reward(9000, &commitment));
    let second = reward_commitment(coinbase_id, 1, script.script(), 500).unwrap();
    assert!(head.add_reward(500, &second));
    assert_eq!(head.to_tip().pool_balance, 9500);
    assert!(!head.add_reward(1, &[0xff; 32]), "not a commitment");
    assert_eq!(head.to_tip().pool_balance, 9500);

    // The miner pays Bob 4000 out of the first reward and takes 5000 out of the pool
    let path = merkle_path(&[commitment, second], 0).unwrap();
    let anchor = orchard::Anchor::from_bytes(head.root()).unwrap();
    assert_eq!(path.root(note.commitment().into()), anchor);
    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
    builder.add_spend(miner_fvk, note, path).unwrap();
    builder.add_output(None, bob, NoteValue::from_raw(4000), [0; 512]).unwrap();
    let (unauthorized, _) = builder.build::<i64>(rng()).unwrap().unwrap();
    let mut spend = empty_tx();
    seal_transaction(&mut spend, unauthorized, &pk, &[SpendAuthorizingKey::from(&miner_sk)]).unwrap();
    assert_eq!(check_in_isolation(&spend), Ok(()));

    let payload = ShieldedPayload::parse(&spend.payload).unwrap();
    assert_eq!(payload.value_balance(), 5000);
    utxos.insert(anchor_outpoint(&head.root()), marker_entry(0));
    accept(&spend, &mut head, &mut utxos);
    assert_eq!(head.to_tip().pool_balance, 4500);
    assert_eq!(check_in_utxo_context(&coin(payload), &utxos), Err(PoolError::NullifierSpent));
}

/// Prints what it costs a miner to bring rewards together: the time to prove a transaction that
/// spends `n` reward notes into one. A measurement, not a test:
/// `cargo test --release -p dahba-shielded reward_spend_cost -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, run by name"]
fn reward_spend_cost() {
    use crate::reward::{reward_commitment, reward_note, reward_script};
    use kaspa_hashes::Hash;
    use std::time::Instant;

    let pk = ProvingKey::build(pool_version().circuit_version());
    let (miner_sk, miner_fvk) = full_viewing_key(7);
    let script = reward_script(&miner_fvk.address_at(1u32, Scope::External));
    let coinbase_id = Hash::from_bytes([5; 32]);
    let commitments: Vec<_> = (0..11).map(|index| reward_commitment(coinbase_id, index, script.script(), 1000).unwrap()).collect();
    let mut head = PoolHead::from_tip(&ShieldedTip::default()).unwrap();
    commitments.iter().for_each(|commitment| assert!(head.add_reward(1000, commitment)));
    let anchor = orchard::Anchor::from_bytes(head.root()).unwrap();

    let started = Instant::now();
    (0..1000).for_each(|index| {
        reward_commitment(coinbase_id, index, script.script(), 1000).unwrap();
    });
    println!("a node works out a reward's note commitment in {:.0} microseconds", started.elapsed().as_micros() as f64 / 1000.0);
    let ivk = miner_fvk.to_ivk(Scope::External);
    let address = crate::reward::reward_address(script.script()).unwrap();
    let started = Instant::now();
    (0..1000).for_each(|_| assert!(ivk.diversifier_index(&address).is_some()));
    println!("a wallet checks whether a reward is its own in {:.0} microseconds", started.elapsed().as_micros() as f64 / 1000.0);

    for count in [1usize, 2, 4, 8, 11] {
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
        for index in 0..count {
            let note = reward_note(coinbase_id, index as u32, script.script(), 1000).unwrap();
            builder.add_spend(miner_fvk.clone(), note, merkle_path(&commitments, index).unwrap()).unwrap();
        }
        builder
            .add_output(None, miner_fvk.address_at(2u32, Scope::External), NoteValue::from_raw(1000 * count as u64), [0; 512])
            .unwrap();
        let (unauthorized, _) = builder.build::<i64>(rng()).unwrap().unwrap();
        let actions = unauthorized.actions().len();
        let mut spend = empty_tx();
        let started = Instant::now();
        seal_transaction(&mut spend, unauthorized, &pk, &[SpendAuthorizingKey::from(&miner_sk)]).unwrap();
        let took = started.elapsed().as_secs_f64();
        assert_eq!(check_in_isolation(&spend), Ok(()));
        println!(
            "{count:>2} rewards into one ({actions:>2} actions, {} bytes): proven in {took:.2} s, {:.2} s a reward",
            spend.payload.len(),
            took / count as f64
        );
    }
}

#[test]
fn a_mining_key_makes_addresses_only_its_wallet_knows() {
    use crate::address::MiningKey;
    use kaspa_consensus_core::network::NetworkType;

    let viewing_key = full_viewing_key(7).1.to_ivk(Scope::External);
    let key = MiningKey::new(viewing_key.clone());
    let text = key.encode(NetworkType::Devnet);
    assert!(text.starts_with("dahbaminedev1") && !text.contains(':'));
    let (network, decoded) = MiningKey::decode(&text).unwrap();
    assert_eq!(network, NetworkType::Devnet);

    let (first, second) = (decoded.fresh_address(), decoded.fresh_address());
    assert_ne!(first, second);
    assert!(viewing_key.diversifier_index(&first).is_some() && viewing_key.diversifier_index(&second).is_some());

    // An address is not a mining key, nor is a mistyped one
    assert!(MiningKey::decode(&crate::address::encode_address(NetworkType::Devnet, &first)).is_none());
    assert!(MiningKey::decode(&text[..text.len() - 1]).is_none());
}

/// A bundle decoded from a payload always has this chain's pool version. The guard is for bundles
/// which reach verification some other way.
#[test]
fn pool_version_guard() {
    let recipient = full_viewing_key(7).1.address_at(0u32, Scope::External);
    let anchor = orchard::Anchor::from_bytes(crate::empty_anchor()).unwrap();
    for (version, expected) in [(BundleVersion::orchard_v2(), Err(VerifyError::WrongPoolVersion)), (pool_version(), Ok(()))] {
        let mut builder = Builder::new(BundleType::DEFAULT, version, Flags::SPENDS_DISABLED, anchor).unwrap();
        builder.add_output(None, recipient, NoteValue::from_raw(1), [0; 512]).unwrap();
        let (bundle, _) = builder.build::<i64>(rng()).unwrap().unwrap();
        assert_eq!(ensure_pool_version(&bundle), expected);
    }
}

#[test]
fn addresses_as_text() {
    use crate::address::{AddressError, decode_address, encode_address};
    use kaspa_consensus_core::network::NetworkType;

    let address = full_viewing_key(7).1.address_at(0u32, Scope::External);
    let text = encode_address(NetworkType::Mainnet, &address);
    assert_eq!(text, "dahba1zpz4jq5updwml9quttgcrf073azmx33s72wserwcmswvx4ensm6pdjejgye32mtj8h67vtgwkj6dasz");
    assert_eq!(decode_address(NetworkType::Mainnet, &text), Ok(address));
    assert_eq!(decode_address(NetworkType::Testnet, &text), Err(AddressError::WrongPrefix("dahbatest")));
    // The same text under another network's word does not pass for an address of that network
    assert_eq!(decode_address(NetworkType::Testnet, &text.replace("dahba1", "dahbatest1")), Err(AddressError::BadChecksum));
    // A public address is not a private one
    let public = kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet, kaspa_addresses::Version::PubKey, &[7; 32]);
    assert!(public.to_string().starts_with("dahba1q"));
    assert_eq!(decode_address(NetworkType::Mainnet, &public.to_string()), Err(AddressError::NotPrivate("dahba")));
    // Nor is the form with a colon read
    assert_eq!(decode_address(NetworkType::Mainnet, &text.replace("dahba1", "dahba:")), Err(AddressError::WrongPrefix("dahba")));

    // One wrong character is caught
    let mut mistyped = text.clone().into_bytes();
    let last = mistyped.len() - 1;
    mistyped[last] = if mistyped[last] == b'q' { b'p' } else { b'q' };
    assert_eq!(decode_address(NetworkType::Mainnet, &String::from_utf8(mistyped).unwrap()), Err(AddressError::BadChecksum));
    assert_eq!(decode_address(NetworkType::Mainnet, "dahba1b"), Err(AddressError::BadCharacter));
}

/// Prints what checking shielded transactions costs a node, one at a time and in batches. A
/// measurement, not a test: run it by name, with `RAYON_NUM_THREADS` set to the number of processor
/// cores to measure for:
/// `RAYON_NUM_THREADS=4 cargo test --release -p dahba-shielded verification_cost -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, run by name"]
fn verification_cost() {
    use crate::{verify_batch, verify_bundle, verifying_key};
    use kaspa_consensus_core::hashing::tx::shielded_sighash;
    use std::time::{Duration, Instant};

    let pk = ProvingKey::build(pool_version().circuit_version());
    let recipient = full_viewing_key(7).1.address_at(0u32, Scope::External);
    let anchor = orchard::Anchor::from_bytes(crate::empty_anchor()).unwrap();
    // Two different two-action transactions, the usual size of a private payment
    let bundles: Vec<_> = [5000, 7000]
        .into_iter()
        .map(|amount| {
            let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, anchor).unwrap();
            builder.add_output(None, recipient, NoteValue::from_raw(amount), [0; 512]).unwrap();
            let mut tx = empty_tx();
            seal_transaction(&mut tx, builder.build::<i64>(rng()).unwrap().unwrap().0, &pk, &[]).unwrap();
            let payload = ShieldedPayload::parse(&tx.payload).unwrap();
            (decode(&payload).unwrap(), shielded_sighash(&tx, &[coin(payload)]).as_bytes())
        })
        .collect();
    verifying_key();

    let best = |run: &dyn Fn()| -> Duration {
        (0..5)
            .map(|_| {
                let start = Instant::now();
                run();
                start.elapsed()
            })
            .min()
            .unwrap()
    };
    let threads = std::env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "all".into());
    let one = best(&|| verify_bundle(&bundles[0].0, bundles[0].1).unwrap());
    println!("cores: {threads}; one transaction alone: {:.1} ms", one.as_secs_f64() * 1000.0);
    for count in [2usize, 4, 8, 10, 16, 26] {
        let batch = best(&|| verify_batch((0..count).map(|i| (&bundles[i % 2].0, bundles[i % 2].1))).unwrap());
        println!(
            "cores: {threads}; {count:>2} at once: {:>6.1} ms in all, {:.1} ms each",
            batch.as_secs_f64() * 1000.0,
            batch.as_secs_f64() * 1000.0 / count as f64
        );
    }
}

/// Notes read many at a time (`scan`) are the ones each key reads one by one, whatever key they
/// were sent to and wherever they are among the outputs of others
#[test]
fn notes_are_found_many_at_a_time() {
    use crate::{
        reward::{reward_note, reward_script},
        scan,
    };
    use kaspa_hashes::Hash;
    use orchard::{
        note::ExtractedNoteCommitment,
        note_encryption::{IronwoodDomain, IronwoodNoteEncryption},
    };
    use zcash_note_encryption::Domain;

    let (_, ours) = full_viewing_key(1);
    let (_, theirs) = full_viewing_key(2);
    // Who each output pays: this wallet at an address it gave out, this wallet's own change, and
    // somebody else
    let paid = [
        theirs.address_at(0u32, Scope::External),
        ours.address_at(5u32, Scope::External),
        theirs.address_at(1u32, Scope::External),
        ours.address_at(0u32, Scope::Internal),
        theirs.address_at(0u32, Scope::Internal),
        ours.address_at(0u32, Scope::External),
    ];
    // Of each output: nullifier, note commitment, ephemeral key, the start of the ciphertext
    let parts: Vec<([u8; 32], [u8; 32], [u8; 32], [u8; scan::NOTE_SIZE])> = paid
        .iter()
        .enumerate()
        .map(|(index, address)| {
            // A note as the pool makes them, bound to a nullifier as an action's is
            let note =
                reward_note(Hash::from_u64_word(9), index as u32, reward_script(address).script(), 1000 + index as u64).unwrap();
            let sealed = IronwoodNoteEncryption::new(None, note, [0; 512]);
            let ciphertext = sealed.encrypt_note_plaintext();
            (
                note.rho().to_bytes(),
                ExtractedNoteCommitment::from(note.commitment()).to_bytes(),
                IronwoodDomain::epk_bytes(sealed.epk()).0,
                ciphertext.0[..scan::NOTE_SIZE].try_into().unwrap(),
            )
        })
        .collect();
    let outputs: Vec<scan::Output> =
        parts.iter().map(|(nullifier, cmx, epk, note)| scan::output(nullifier, cmx, epk, note).unwrap()).collect();

    let keys = [ours.to_ivk(Scope::External), ours.to_ivk(Scope::Internal)];
    let found = scan::read(&keys, &outputs);
    assert_eq!(found.len(), outputs.len());
    for (index, found) in found.iter().enumerate() {
        match found {
            Some((note, address)) => {
                assert!([1, 3, 5].contains(&index), "output {index} is somebody else's");
                assert_eq!(*address, paid[index]);
                assert_eq!(note.value().inner(), 1000 + index as u64);
                assert_eq!(ExtractedNoteCommitment::from(note.commitment()).to_bytes(), parts[index].1);
            }
            None => assert!([0, 2, 4].contains(&index), "output {index} is this wallet's"),
        }
    }
    // One key reads what was sent to it and not the wallet's other notes
    let received = scan::read(&keys[..1], &outputs);
    assert_eq!(received.iter().map(Option::is_some).collect::<Vec<_>>(), [false, true, false, false, false, true]);
    let change = scan::read(&keys[1..], &outputs);
    assert_eq!(change.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, false, true, false, false]);
    assert!(scan::read(&[], &outputs).iter().all(Option::is_none));
    assert!(scan::read(&keys, &[]).is_empty());
    // A note whose commitment is another's is nobody's
    let wrong = scan::output(&parts[1].0, &parts[0].1, &parts[1].2, &parts[1].3).unwrap();
    assert!(scan::read(&keys, &[wrong])[0].is_none());
    // Bytes that are no nullifier or no commitment are no output
    assert!(scan::output(&[0xff; 32], &parts[1].1, &parts[1].2, &parts[1].3).is_none());
    assert!(scan::output(&parts[1].0, &[0xff; 32], &parts[1].2, &parts[1].3).is_none());
}

/// Numbers that follow from a seed, for a test that needs the same ones every time
struct Seeded(u64);

impl rand::rand_core::TryRng for Seeded {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok((self.try_next_u64()? >> 32) as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Ok(z ^ (z >> 31))
    }

    fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), Self::Error> {
        for chunk in bytes.chunks_mut(8) {
            let next = self.try_next_u64()?.to_le_bytes();
            chunk.copy_from_slice(&next[..chunk.len()]);
        }
        Ok(())
    }
}

impl rand::rand_core::TryCryptoRng for Seeded {}

/// The proofs are made by a copy of the proof library that is kept in this repository, with two
/// changes to how fast it works (`vendor/halo2_proofs/DAHBA.md`). What it makes is the published
/// library's proof, byte for byte: from the same random numbers, these are the proofs the
/// published one made (0.4.1, before the copy was taken), told by their fingerprints.
#[test]
fn a_proof_is_the_published_library_s_byte_for_byte() {
    let pk = ProvingKey::build(pool_version().circuit_version());
    let vk = VerifyingKey::build(pool_version().circuit_version());
    let to = full_viewing_key(7).1.address_at(0u32, Scope::External);
    let published = [
        (BundleType::UNPADDED, 1, "ec972488c5dcfb99727396cafcce228426fa1184818d9024eceaa3174d8da69b"),
        (BundleType::DEFAULT, 2, "c803a984167261117617259506bb3864948e8420ee35a9c03dd0fbaf9da604ce"),
    ];
    for (kind, actions, published) in published {
        let mut builder = Builder::new(kind, pool_version(), Flags::SPENDS_DISABLED, orchard::Anchor::empty_tree()).unwrap();
        builder.add_output(None, to, NoteValue::from_raw(5000), [0; 512]).unwrap();
        let (bundle, _) = builder.build::<i64>(Seeded(1)).unwrap().unwrap();
        assert_eq!(bundle.actions().len(), actions);
        let bundle = bundle.create_proof(&pk, Seeded(2)).unwrap().apply_signatures(Seeded(3), [0; 32], &[]).unwrap();
        bundle.verify_proof(&vk).expect("the proof holds");
        let proof = bundle.authorization().proof().as_ref();
        let print = blake2b_simd::Params::new().hash_length(32).hash(proof).to_hex();
        assert_eq!(print.as_str(), published, "a proof of {actions} action(s), {} bytes", proof.len());
    }
}
