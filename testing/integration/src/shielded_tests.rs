//! Shielded transactions through real blocks.
//!
//! Creating the proofs takes minutes without optimizations, so run this with `--release`:
//! `cargo test -p kaspa-testing-integration --release shielded`

use dahba_shielded::{
    PoolHead, merkle_path,
    orchard::{
        Address, Anchor, Note,
        builder::{Builder, BundleType, UnauthorizedBundle},
        bundle::Flags,
        circuit::ProvingKey,
        keys::{FullViewingKey, Scope, SpendAuthorizingKey, SpendingKey},
        tree::MerklePath,
        value::NoteValue,
    },
    pool_version, rng, seal_transaction,
};
use kaspa_consensus::{consensus::test_consensus::TestConsensus, model::stores::virtual_state::VirtualStateStoreReader};
use kaspa_consensus_core::{
    api::{ConsensusApi, args::TransactionValidationArgs},
    block::{TemplateBuildMode, TemplateTransactionSelector},
    blockstatus::BlockStatus,
    coinbase::MinerData,
    config::{ConfigBuilder, params::MAINNET_PARAMS},
    constants::SOMPI_PER_KASPA,
    errors::{block::RuleError, coinbase::CoinbaseError, tx::TxRuleError},
    mass::{MassCalculator, units::GRAMS_PER_SHIELDED_ACTION},
    merkle::calc_hash_merkle_root,
    shielded::{ShieldedPayload, ShieldedTip, anchor_outpoint, nullifier_outpoint, payload_size},
    subnets::SUBNETWORK_ID_SHIELDED,
    tx::{
        MutableTransaction, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionId, TransactionInput, TransactionOutpoint,
        TransactionOutput, UtxoEntry,
    },
    utxo::utxo_view::UtxoView,
};
use kaspa_hashes::Hash;
use std::sync::{Arc, Mutex};

/// A script anyone can spend (a lone OP_TRUE), so that the test needs no transparent keys
fn open_script() -> ScriptPublicKey {
    ScriptPublicKey::from_vec(0, vec![0x51])
}

struct Chain {
    tc: TestConsensus,
    genesis: Hash,
}

impl Chain {
    async fn add_block(&self, hash: u64, parents: &[u64], txs: Vec<Transaction>) {
        let parents = parents.iter().map(|&parent| if parent == 0 { self.genesis } else { parent.into() }).collect();
        let block = self.tc.build_utxo_valid_block_with_parents(hash.into(), parents, MinerData::new(open_script(), vec![]), txs);
        let status = self.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
        assert!(matches!(status, BlockStatus::StatusUTXOValid | BlockStatus::StatusUTXOPendingVerification), "{status:?}");
    }

    /// Adds a block holding a transaction that no block builder would put in one, since the chain does
    /// not accept it. Such a block is kept, and kept out of the chain: nothing is built on it, and a
    /// later block may merge it.
    async fn add_block_holding(&self, hash: u64, parents: &[u64], unaccepted: Transaction) {
        let parents = parents.iter().map(|&parent| if parent == 0 { self.genesis } else { parent.into() }).collect();
        let mut block =
            self.tc.build_utxo_valid_block_with_parents(hash.into(), parents, MinerData::new(open_script(), vec![]), vec![]);
        block.transactions.push(unaccepted);
        block.header.hash_merkle_root = calc_hash_merkle_root(block.transactions.iter());
        let status = self.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
        assert_eq!(status, BlockStatus::StatusDisqualifiedFromChain);
    }

    /// The pool as of virtual
    fn tip(&self) -> ShieldedTip {
        self.tc.virtual_stores().read().state.get().unwrap().shielded_tip.clone()
    }

    fn utxo(&self, outpoint: &TransactionOutpoint) -> Option<UtxoEntry> {
        self.tc.virtual_stores().read().utxo_set.get(outpoint)
    }

    /// What a node answers when the transaction is submitted to its mempool
    fn mempool_verdict(&self, tx: &Transaction) -> Result<(), TxRuleError> {
        let mut mutable_tx = MutableTransaction::new(Arc::new(tx.clone()));
        self.tc.validate_mempool_transaction(&mut mutable_tx, &TransactionValidationArgs::default())
    }

    /// What a node answers when it looks again at a transaction that waits in its mempool
    fn second_look(&self, tx: &Transaction) -> Result<(), TxRuleError> {
        self.tc.populate_mempool_transaction(&mut MutableTransaction::new(Arc::new(tx.clone())))
    }
}

/// A shielded transaction that takes `coins` out of the pool, with zeroes where its proof and
/// signatures should be. Good for what happens before proofs are looked at, or without looking at them.
fn forged_tx(coins: u64) -> Transaction {
    let mut payload = vec![0; payload_size(2)];
    payload[0] = 2;
    payload[2..10].copy_from_slice(&((coins * SOMPI_PER_KASPA) as i64).to_le_bytes());
    payload[10..42].copy_from_slice(&dahba_shielded::empty_anchor());
    Transaction::new(0, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, payload)
}

/// A valid shielded transaction that moves nothing: it only adds a note of no value for `to`
fn empty_note_tx(proving_key: &ProvingKey, to: Address) -> Transaction {
    let anchor = Anchor::from_bytes(dahba_shielded::empty_anchor()).unwrap();
    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, anchor).unwrap();
    builder.add_output(None, to, NoteValue::from_raw(0), [0; 512]).unwrap();
    let mut tx = shielded_tx(vec![], vec![]);
    seal_transaction(&mut tx, builder.build::<i64>(rng()).unwrap().unwrap().0, proving_key, &[]).unwrap();
    tx
}

/// Offers a block builder its transactions once and notes which ones the builder turns down
struct Offer {
    transactions: Vec<Transaction>,
    rejected: Arc<Mutex<Vec<TransactionId>>>,
}

impl TemplateTransactionSelector for Offer {
    fn select_transactions(&mut self) -> Vec<Transaction> {
        std::mem::take(&mut self.transactions)
    }

    fn reject_selection(&mut self, tx_id: TransactionId) {
        self.rejected.lock().unwrap().push(tx_id);
    }

    fn is_successful(&self) -> bool {
        true
    }
}

fn shielded_tx(inputs: Vec<TransactionInput>, outputs: Vec<TransactionOutput>) -> Transaction {
    Transaction::new(0, inputs, outputs, 0, SUBNETWORK_ID_SHIELDED, 0, vec![])
}

pub(crate) fn address(seed: u8) -> (SpendingKey, FullViewingKey, Address) {
    let sk = SpendingKey::from_bytes([seed; 32]).unwrap();
    let fvk = FullViewingKey::from(&sk);
    let address = fvk.address_at(0u32, Scope::External);
    (sk, fvk, address)
}

/// A bundle spending `note`, which sits in the tree at `path`, and paying `amount` to `to`
fn spend_bundle(fvk: &FullViewingKey, note: Note, path: &MerklePath, to: Address, amount: u64) -> UnauthorizedBundle<i64> {
    let anchor = path.root(note.commitment().into());
    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
    builder.add_spend(fvk.clone(), note, path.clone()).unwrap();
    builder.add_output(None, to, NoteValue::from_raw(amount), [0; 512]).unwrap();
    builder.build::<i64>(rng()).unwrap().unwrap().0
}

#[tokio::test]
async fn shielded_pool_through_blocks() {
    let config =
        ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().edit_consensus_params(|p| p.blockrate.coinbase_maturity = 0).build();
    let tc = TestConsensus::new(&config);
    let wait_handles = tc.init();
    let chain = Chain { tc, genesis: config.genesis.hash };
    let proving_key = ProvingKey::build(pool_version().circuit_version());
    let (alice_sk, alice_fvk, alice) = address(7);
    let (_, _, bob) = address(9);
    let fee = 10_000;

    // Three blocks, so that the coinbase of block 3 (paying the miner of block 2) can fund Alice
    chain.add_block(1, &[0], vec![]).await;
    chain.add_block(2, &[1], vec![]).await;
    chain.add_block(3, &[2], vec![]).await;
    let coinbase = chain.tc.get_block(3.into()).unwrap().transactions[0].clone();
    let funding = TransactionOutpoint::new(coinbase.id(), 0);
    let funds = coinbase.outputs[0].value;
    let funding_entry = chain.utxo(&funding).unwrap();
    assert!(funds > 10 * SOMPI_PER_KASPA);
    assert!(chain.tip().is_empty());

    // A transaction which every check but the pool's lets through (a block builder does not look at
    // proofs again, and this one takes five coins out of a pool that holds none) is left out of a
    // block. Mined, it would cost the miner the block.
    let refused = forged_tx(5);
    let rejected = Arc::new(Mutex::new(vec![]));
    let offer = Box::new(Offer { transactions: vec![refused.clone()], rejected: rejected.clone() });
    let template = chain.tc.build_block_template(MinerData::new(open_script(), vec![]), offer, TemplateBuildMode::Infallible).unwrap();
    assert_eq!(template.block.transactions.len(), 1, "only the coinbase");
    assert_eq!(*rejected.lock().unwrap(), vec![refused.id()]);

    // A block which declares more shielded actions than a block has room for is turned down for that,
    // before any of its proofs is looked at: all of them are bad here, and the answer does not say so
    let too_many = config.params.block_mass_limits.compute / (2 * GRAMS_PER_SHIELDED_ACTION) + 1;
    let crowd = (1..=too_many).map(forged_tx).collect();
    let block = chain.tc.build_block_with_parents_and_transactions(100.into(), vec![3.into()], crowd);
    let verdict = chain.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
    assert!(
        matches!(verdict, Err(RuleError::ExceedsComputeMassLimit(mass, _)) if mass == too_many * 2 * GRAMS_PER_SHIELDED_ACTION),
        "{verdict:?}"
    );

    // A miner cannot ask to be paid to the script version of the pool's records
    let mut block = chain.tc.build_block_with_parents_and_transactions(101.into(), vec![3.into()], vec![]);
    block.transactions[0].payload[16..18].copy_from_slice(&u16::MAX.to_le_bytes());
    block.transactions[0].finalize();
    block.header.hash_merkle_root = calc_hash_merkle_root(block.transactions.iter());
    let verdict = chain.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
    assert!(
        matches!(verdict, Err(RuleError::BadCoinbasePayload(CoinbaseError::PayloadScriptPublicKeyReservedVersion(u16::MAX)))),
        "{verdict:?}"
    );

    // Shield: the whole transparent output goes into the pool as one note for Alice
    let shielded = funds - fee;
    let anchor = Anchor::from_bytes(dahba_shielded::empty_anchor()).unwrap();
    let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, anchor).unwrap();
    builder.add_output(None, alice, NoteValue::from_raw(shielded), [0; 512]).unwrap();
    let (bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
    let note_index = meta.output_action_index(0).unwrap();
    let (note, _, _) = bundle.decrypt_output_with_key(note_index, &alice_fvk.to_ivk(Scope::External)).unwrap();
    let mut shield = shielded_tx(vec![TransactionInput::new(funding, vec![], 0, 0)], vec![]);
    seal_transaction(&mut shield, bundle, &proving_key, &[]).unwrap();
    let shield_payload = ShieldedPayload::parse(&shield.payload).unwrap();

    let verified = chain.tc.shielded_verifications();
    assert_eq!(chain.mempool_verdict(&shield), Ok(()));
    assert_eq!(chain.tc.shielded_verifications(), verified + 1);
    chain.add_block(4, &[3], vec![shield.clone()]).await;
    assert_eq!(chain.tc.shielded_verifications(), verified + 1, "a proof verified on arrival is not verified again in a block");
    assert_eq!(chain.tip().pool_balance, shielded);
    assert!(chain.utxo(&funding).is_none(), "the transparent output is spent");
    assert!(shield_payload.nullifiers().all(|nullifier| chain.utxo(&nullifier_outpoint(nullifier)).is_some()));
    let root = PoolHead::from_tip(&chain.tip()).unwrap().root();
    assert!(chain.utxo(&anchor_outpoint(&root)).is_some(), "the new root is an anchor");
    assert_eq!(chain.mempool_verdict(&shield), Err(TxRuleError::ShieldedNoteSpent), "no replay");
    // A copy with a broken proof gets the same answer: what the pool knows is asked first, so a
    // transaction replayed at a node does not cost it a proof check
    let mut replay = shield.clone();
    *replay.payload.last_mut().unwrap() ^= 1;
    replay.finalize();
    assert_eq!(chain.mempool_verdict(&replay), Err(TxRuleError::ShieldedNoteSpent));

    // Nobody can spend the pool's records, although they sit in the UTXO set
    let theft = Transaction::new(
        0,
        vec![TransactionInput::new(chain.tip().outpoint(), vec![], 0, 0)],
        vec![TransactionOutput::new(shielded - fee, open_script())],
        0,
        Default::default(),
        0,
        vec![],
    );
    assert_eq!(chain.mempool_verdict(&theft), Err(TxRuleError::ShieldedRecordSpend(0)));
    // The record of a spent note and the record of a tree root hold no coins. A transaction that names
    // one as its input gets the same answer, in whatever shape it comes: a node works out what a
    // transaction weighs from the coins of its inputs, and must not get that far with a record.
    let spent_note = shield_payload.nullifiers().next().unwrap();
    for outpoint in [nullifier_outpoint(spent_note), anchor_outpoint(&root)] {
        assert_eq!(chain.utxo(&outpoint).unwrap().amount, 0);
        for outputs in [vec![], vec![TransactionOutput::new(fee, open_script())]] {
            let theft =
                Transaction::new(0, vec![TransactionInput::new(outpoint, vec![], 0, 0)], outputs, 0, Default::default(), 0, vec![]);
            assert_eq!(chain.mempool_verdict(&theft), Err(TxRuleError::ShieldedRecordSpend(0)));
        }
    }

    // Alice spends her note twice, in two transactions which land in two parallel blocks:
    // one pays Bob privately and takes a coin out to a transparent output, the other pays Bob everything.
    let commitments: Vec<_> = shield_payload.commitments().copied().collect();
    let path = merkle_path(&commitments, note_index).unwrap();
    let unshielded = SOMPI_PER_KASPA;
    let spend_keys = [SpendAuthorizingKey::from(&alice_sk)];

    let mut spend_a = shielded_tx(vec![], vec![TransactionOutput::new(unshielded, open_script())]);
    let bundle = spend_bundle(&alice_fvk, note, &path, bob, shielded - unshielded - fee);
    seal_transaction(&mut spend_a, bundle, &proving_key, &spend_keys).unwrap();
    let storage_mass = MassCalculator::new_with_consensus_params(&config.params)
        .calc_contextual_masses(&PopulatedTransaction::new(&spend_a, vec![]))
        .unwrap()
        .storage_mass;
    spend_a.set_storage_mass(storage_mass);

    let mut spend_b = shielded_tx(vec![], vec![]);
    seal_transaction(&mut spend_b, spend_bundle(&alice_fvk, note, &path, bob, shielded - fee), &proving_key, &spend_keys).unwrap();

    assert_eq!(chain.mempool_verdict(&spend_a), Ok(()));
    assert_eq!(chain.mempool_verdict(&spend_b), Ok(()));
    assert_eq!(chain.second_look(&spend_a), Ok(()), "a payment that waits stays good");
    chain.add_block(5, &[4], vec![spend_a.clone()]).await;
    chain.add_block(6, &[4], vec![spend_b.clone()]).await;
    chain.add_block(7, &[5, 6], vec![]).await;

    // Exactly one of the two went through
    let unshielded_output = TransactionOutpoint::new(spend_a.id(), 0);
    match chain.tip().pool_balance {
        balance if balance == shielded - unshielded - fee => assert_eq!(chain.utxo(&unshielded_output).unwrap().amount, unshielded),
        balance if balance == shielded - fee => assert!(chain.utxo(&unshielded_output).is_none()),
        balance => panic!("the pool holds {balance} after a double spend of a {shielded} note"),
    }
    assert_eq!(chain.mempool_verdict(&spend_a), Err(TxRuleError::ShieldedNoteSpent));
    assert_eq!(chain.mempool_verdict(&spend_b), Err(TxRuleError::ShieldedNoteSpent));
    // A payment with no inputs that still waits in a mempool is found out at the next look
    assert_eq!(chain.second_look(&spend_a), Err(TxRuleError::ShieldedNoteSpent));
    assert_eq!(chain.second_look(&spend_b), Err(TxRuleError::ShieldedNoteSpent));

    // A longer chain from block 3 takes over, and on it the transparent output was spent elsewhere. A DAG
    // merges the losing branch rather than dropping it, but there the shield is now a double spend and
    // the spends prove against a root that never existed: everything shielded so far is undone.
    let conflict = Transaction::new(
        0,
        vec![TransactionInput::new(funding, vec![], 0, 0)],
        vec![TransactionOutput::new(funds - fee, open_script())],
        0,
        Default::default(),
        0,
        vec![],
    );
    let storage_mass = MassCalculator::new_with_consensus_params(&config.params)
        .calc_contextual_masses(&PopulatedTransaction::new(&conflict, vec![funding_entry]))
        .unwrap()
        .storage_mass;
    conflict.set_storage_mass(storage_mass);
    chain.add_block(20, &[3], vec![conflict.clone()]).await;
    for hash in 21..28 {
        chain.add_block(hash, &[hash - 1], vec![]).await;
    }
    assert_eq!(chain.utxo(&TransactionOutpoint::new(conflict.id(), 0)).unwrap().amount, funds - fee);
    assert!(chain.tip().is_empty(), "the pool is back to empty");
    assert!(shield_payload.nullifiers().all(|nullifier| chain.utxo(&nullifier_outpoint(nullifier)).is_none()));
    assert!(chain.utxo(&anchor_outpoint(&root)).is_none());
    assert!(chain.utxo(&unshielded_output).is_none());
    assert_eq!(chain.mempool_verdict(&shield), Err(TxRuleError::MissingTxOutpoints));
    assert!(matches!(chain.mempool_verdict(&spend_b), Err(TxRuleError::InvalidShielded(_))), "the pool is empty");

    // Transactions a node first sees inside a block have their proofs verified there, all together
    let (first, second, third) =
        (empty_note_tx(&proving_key, alice), empty_note_tx(&proving_key, bob), empty_note_tx(&proving_key, bob));
    let verified = chain.tc.shielded_verifications();
    chain.add_block(30, &[27], vec![first.clone(), second]).await;
    assert_eq!(chain.tc.shielded_verifications(), verified + 2);
    assert!(!chain.tip().is_empty() && chain.tip().pool_balance == 0, "two notes of no value are in the tree");

    // One bad proof among good ones fails the block, and the answer names the bad one
    let mut bad = first.clone();
    *bad.payload.last_mut().unwrap() ^= 1;
    bad.finalize();
    let block = chain.tc.build_block_with_parents_and_transactions(31.into(), vec![30.into()], vec![third.clone(), bad.clone()]);
    let verdict = chain.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
    assert!(
        matches!(&verdict, Err(RuleError::TxInIsolationValidationFailed(id, TxRuleError::InvalidShielded(_))) if *id == bad.id()),
        "{verdict:?}"
    );
    // The good one was verified on the way and is remembered
    let verified = chain.tc.shielded_verifications();
    chain.add_block(32, &[30], vec![third]).await;
    assert_eq!(chain.tc.shielded_verifications(), verified);

    chain.tc.shutdown(wait_handles);
}

/// The pool of a token through real blocks: the switch that turns token pools on, the pool's records in
/// the UTXO set, the rule that ties a move in or out to an output of the token, a double spend in parallel
/// blocks, two moves in one block, and a reorganisation that undoes it all.
#[tokio::test]
async fn token_pool_through_blocks() {
    use dahba_shielded::{PoolBundleToSeal, seal_pools_transaction};
    use kaspa_consensus_core::{
        config::params::ForkActivation,
        constants::TX_VERSION_TOCCATA,
        mass::ComputeBudget,
        shielded::{COIN_POOL, TOKEN_POINTER_PARTS, pool_anchor_outpoint, pool_bundles, token_pointer_outpoint, token_tip_outpoint},
        subnets::{SUBNETWORK_ID_NATIVE, SUBNETWORK_ID_SHIELDED_POOLS},
        tx::CovenantBinding,
    };

    /// The UTXO set as of virtual
    struct Virtual<'a>(&'a Chain);
    impl UtxoView for Virtual<'_> {
        fn get(&self, outpoint: &TransactionOutpoint) -> Option<UtxoEntry> {
            self.0.utxo(outpoint)
        }
    }

    let proving_key = ProvingKey::build(pool_version().circuit_version());
    let (alice_sk, alice_fvk, alice) = address(7);
    let (bob_sk, bob_fvk, bob) = address(9);
    let fee = 10_000;
    let tx_of = |inputs, outputs| Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
    // A bundle that pays `amount` into a pool as one note for Alice; with it, where the note sits among the
    // bundle's own and the note
    let pay_in = |amount: u64| {
        let anchor = Anchor::from_bytes(dahba_shielded::empty_anchor()).unwrap();
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, anchor).unwrap();
        builder.add_output(None, alice, NoteValue::from_raw(amount), [0; 512]).unwrap();
        let (bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
        let index = meta.output_action_index(0).unwrap();
        let (note, _, _) = bundle.decrypt_output_with_key(index, &alice_fvk.to_ivk(Scope::External)).unwrap();
        (bundle, index, note)
    };
    // The note commitments a transaction adds to a pool, and what its bundle for that pool is
    let commitments_of = |tx: &Transaction, pool: Hash| -> Vec<[u8; 32]> {
        pool_bundles(tx).unwrap().iter().find(|bundle| bundle.pool == pool).unwrap().payload.commitments().copied().collect()
    };
    let moved_on = |head: &mut PoolHead, tx: &Transaction, pool: Hash| {
        head.apply(&pool_bundles(tx).unwrap().iter().find(|bundle| bundle.pool == pool).unwrap().payload).unwrap()
    };

    // A transaction with a list of bundles that is good in every way: it adds a note of no value to the
    // coin's pool
    let mut list_note = tx_of(vec![], vec![]);
    let to_seal = vec![PoolBundleToSeal { pool: COIN_POOL, bundle: pay_in(0).0.into(), spend_keys: &[] }];
    seal_pools_transaction(&mut list_note, to_seal, &proving_key).unwrap();

    // On the main network as it runs, such a transaction is none: a node turns it away, and a block
    // that holds one is invalid just as it was before the list had a meaning. No proof is looked at.
    {
        let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
        let tc = TestConsensus::new(&config);
        let wait_handles = tc.init();
        let chain = Chain { tc, genesis: config.genesis.hash };
        chain.add_block(1, &[0], vec![]).await;
        let verified = chain.tc.shielded_verifications();
        assert_eq!(chain.mempool_verdict(&list_note), Err(TxRuleError::SubnetworksDisabled(SUBNETWORK_ID_SHIELDED_POOLS)));
        let block = chain.tc.build_block_with_parents_and_transactions(2.into(), vec![1.into()], vec![list_note.clone()]);
        let verdict = chain.tc.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
        assert!(
            matches!(
                &verdict,
                Err(RuleError::TxInIsolationValidationFailed(id, TxRuleError::SubnetworksDisabled(subnetwork)))
                    if *id == list_note.id() && *subnetwork == SUBNETWORK_ID_SHIELDED_POOLS
            ),
            "{verdict:?}"
        );
        assert_eq!(chain.tc.shielded_verifications(), verified);
        chain.tc.shutdown(wait_handles);
    }

    // The same network with token pools switched on
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.blockrate.coinbase_maturity = 0;
            p.token_pools_activation = ForkActivation::always();
        })
        .build();
    let tc = TestConsensus::new(&config);
    let wait_handles = tc.init();
    let chain = Chain { tc, genesis: config.genesis.hash };
    let with_storage_mass = |tx: Transaction, entries: Vec<UtxoEntry>| {
        let masses =
            MassCalculator::new_with_consensus_params(&config.params).calc_contextual_masses(&PopulatedTransaction::new(&tx, entries));
        tx.set_storage_mass(masses.unwrap().storage_mass);
        tx
    };
    // What the UTXO set says the pool of a token is
    let token_pool = |token: Hash| -> Option<ShieldedTip> {
        let outpoint = token_tip_outpoint(token, &Virtual(&chain))?;
        ShieldedTip::from_token_utxo(token, &outpoint, &chain.utxo(&outpoint).expect("the pointer names a record"))
    };

    chain.add_block(1, &[0], vec![]).await;
    chain.add_block(2, &[1], vec![]).await;
    chain.add_block(3, &[2], vec![]).await;
    let coinbase = chain.tc.get_block(3.into()).unwrap().transactions[0].clone();
    let funding = TransactionOutpoint::new(coinbase.id(), 0);
    let funds = coinbase.outputs[0].value;
    let funding_entry = chain.utxo(&funding).unwrap();
    assert_eq!(chain.mempool_verdict(&list_note), Ok(()), "token pools are on");

    // The token: one output that anyone can spend. It has no rules of its own, so whatever holds from
    // here on is held by the chain alone.
    let carry = SOMPI_PER_KASPA;
    let input = |outpoint| TransactionInput::new_with_mass(outpoint, vec![], 0, ComputeBudget(0).into());
    let token = crate::toy_token::launch_id(funding, &[(0, TransactionOutput::new(carry, open_script()))]);
    let token_output = || TransactionOutput::with_covenant(carry, open_script(), Some(CovenantBinding::new(0, token)));
    let launch = with_storage_mass(
        tx_of(vec![input(funding)], vec![token_output(), TransactionOutput::new(funds - carry - fee, open_script())]),
        vec![funding_entry.clone()],
    );
    chain.add_block(4, &[3], vec![launch.clone()]).await;
    let (held, coins) = (TransactionOutpoint::new(launch.id(), 0), TransactionOutpoint::new(launch.id(), 1));
    let (held_entry, coins_entry) = (chain.utxo(&held).unwrap(), chain.utxo(&coins).unwrap());
    assert_eq!(held_entry.covenant_id, Some(token));
    assert!(token_pool(token).is_none());

    // Nobody can do anything in the pool before something was paid into it, not even add a note of no value
    let note_of_no_value = || {
        let mut tx = tx_of(vec![], vec![]);
        let to_seal = vec![PoolBundleToSeal { pool: token, bundle: pay_in(0).0.into(), spend_keys: &[] }];
        seal_pools_transaction(&mut tx, to_seal, &proving_key).unwrap();
        tx
    };
    assert!(matches!(chain.mempool_verdict(&note_of_no_value()), Err(TxRuleError::InvalidShielded(_))));

    // And nobody can pay into it without spending an output of the token: nothing of the token would
    // rule on the move.
    let pooled = 50 * SOMPI_PER_KASPA;
    let mut unruled = tx_of(vec![input(coins)], vec![TransactionOutput::new(coins_entry.amount - fee, open_script())]);
    let to_seal = vec![PoolBundleToSeal { pool: token, bundle: pay_in(5000).0.into(), spend_keys: &[] }];
    seal_pools_transaction(&mut unruled, to_seal, &proving_key).unwrap();
    let unruled = with_storage_mass(unruled, vec![coins_entry.clone()]);
    assert_eq!(chain.mempool_verdict(&unruled), Err(TxRuleError::TokenPoolMoveWithoutToken(token)));
    // A miner puts it in a block all the same. The block is kept out of the chain. The next block
    // merges it, with the coins the transaction spends still there, and the transaction changes nothing.
    chain.add_block_holding(5, &[4], unruled.clone()).await;
    chain.add_block(6, &[4], vec![]).await;
    chain.add_block(7, &[5, 6], vec![]).await;
    assert!(chain.tc.get_block(7.into()).unwrap().header.direct_parents().contains(&Hash::from(5u64)), "block 7 merges block 5");
    assert!(token_pool(token).is_none());
    assert!(chain.utxo(&coins).is_some() && chain.utxo(&TransactionOutpoint::new(unruled.id(), 0)).is_none());

    // Alice pays 5000 of the token and 50 coins into their pools, in one transaction that spends the
    // token's output
    let (token_bundle, token_index, token_note) = pay_in(5000);
    let (coin_bundle, coin_index, coin_note) = pay_in(pooled);
    let mut shield = tx_of(
        vec![input(held), input(coins)],
        vec![token_output(), TransactionOutput::new(coins_entry.amount - pooled - fee, open_script())],
    );
    let to_seal = vec![
        PoolBundleToSeal { pool: token, bundle: token_bundle.into(), spend_keys: &[] },
        PoolBundleToSeal { pool: COIN_POOL, bundle: coin_bundle.into(), spend_keys: &[] },
    ];
    seal_pools_transaction(&mut shield, to_seal, &proving_key).unwrap();
    let shield = with_storage_mass(shield, vec![held_entry, coins_entry]);
    assert_eq!(chain.mempool_verdict(&shield), Ok(()));
    chain.add_block(8, &[7], vec![shield.clone()]).await;
    let (held, coins) = (TransactionOutpoint::new(shield.id(), 0), TransactionOutpoint::new(shield.id(), 1));

    // The pool is in the UTXO set under the token's name: a tip record, the pointer to it, an anchor
    let opened = token_pool(token).expect("the token has a pool now");
    assert_eq!(opened.pool_balance, 5000);
    assert_eq!(chain.tip().pool_balance, pooled, "the coin's pool counts the coins and nothing of the token");
    let token_root = PoolHead::from_tip(&opened).unwrap().root();
    assert!(chain.utxo(&pool_anchor_outpoint(token, &token_root)).is_some(), "the new root is an anchor of the token's pool");
    assert!(chain.utxo(&anchor_outpoint(&token_root)).is_none(), "and of no other: not of the coin's pool");
    let another_token = Hash::from_bytes([0xab; 32]);
    assert!(chain.utxo(&pool_anchor_outpoint(another_token, &token_root)).is_none(), "nor of another token's");
    assert!((0..TOKEN_POINTER_PARTS).all(|part| chain.utxo(&token_pointer_outpoint(token, part)).is_some()));
    // The records hold no coins, and nobody can spend them
    let record = token_tip_outpoint(token, &Virtual(&chain)).unwrap();
    assert_eq!(chain.utxo(&record).unwrap().amount, 0);
    for outpoint in [record, token_pointer_outpoint(token, 0), pool_anchor_outpoint(token, &token_root)] {
        let theft = Transaction::new(0, vec![TransactionInput::new(outpoint, vec![], 0, 0)], vec![], 0, Default::default(), 0, vec![]);
        assert_eq!(chain.mempool_verdict(&theft), Err(TxRuleError::ShieldedRecordSpend(0)));
    }

    // Alice spends her token note twice, in two transactions which land in two parallel blocks. Each
    // pays Bob privately and takes its fee out of her private coins: it has no public side at all.
    let token_tree = commitments_of(&shield, token);
    let token_path = merkle_path(&token_tree, token_index).unwrap();
    let coin_path = merkle_path(&commitments_of(&shield, COIN_POOL), coin_index).unwrap();
    let alice_keys = [SpendAuthorizingKey::from(&alice_sk)];
    let pay_bob = |to_bob: u64| {
        let anchor = token_path.root(token_note.commitment().into());
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
        builder.add_spend(alice_fvk.clone(), token_note, token_path.clone()).unwrap();
        builder.add_output(None, bob, NoteValue::from_raw(to_bob), [0; 512]).unwrap();
        builder.add_output(None, alice, NoteValue::from_raw(5000 - to_bob), [0; 512]).unwrap();
        let (token_bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
        let index = meta.output_action_index(0).unwrap();
        let (note, _, _) = token_bundle.decrypt_output_with_key(index, &bob_fvk.to_ivk(Scope::External)).unwrap();
        let mut tx = tx_of(vec![], vec![]);
        let to_seal = vec![
            PoolBundleToSeal { pool: token, bundle: token_bundle.into(), spend_keys: &alice_keys },
            PoolBundleToSeal {
                pool: COIN_POOL,
                bundle: spend_bundle(&alice_fvk, coin_note, &coin_path, alice, pooled - fee).into(),
                spend_keys: &alice_keys,
            },
        ];
        seal_pools_transaction(&mut tx, to_seal, &proving_key).unwrap();
        (tx, index, note)
    };
    let (spend_a, bob_index_a, bob_note_a) = pay_bob(3000);
    let (spend_b, bob_index_b, bob_note_b) = pay_bob(4000);
    assert_eq!(chain.mempool_verdict(&spend_a), Ok(()));
    assert_eq!(chain.mempool_verdict(&spend_b), Ok(()));
    chain.add_block(9, &[8], vec![spend_a.clone()]).await;
    chain.add_block(10, &[8], vec![spend_b.clone()]).await;
    chain.add_block(11, &[9, 10], vec![]).await;

    // Exactly one of the two went through: the pool's tree took the notes of one and not of the other
    let paid = token_pool(token).unwrap();
    assert_eq!(paid.pool_balance, 5000, "a payment within the pool");
    assert_eq!(chain.tip().pool_balance, pooled - fee);
    let root_after = |tx: &Transaction| {
        let mut head = PoolHead::from_tip(&opened).unwrap();
        moved_on(&mut head, tx, token);
        head.root()
    };
    let root = PoolHead::from_tip(&paid).unwrap().root();
    let (won, bob_index, bob_note, bob_amount) = if root == root_after(&spend_a) {
        (&spend_a, bob_index_a, bob_note_a, 3000)
    } else {
        assert_eq!(root, root_after(&spend_b));
        (&spend_b, bob_index_b, bob_note_b, 4000)
    };
    assert!(chain.utxo(&record).is_none(), "one record holds the pool at any time: the one before is gone");
    assert_eq!(chain.mempool_verdict(&spend_a), Err(TxRuleError::ShieldedNoteSpent));
    assert_eq!(chain.mempool_verdict(&spend_b), Err(TxRuleError::ShieldedNoteSpent));

    // Bob takes his tokens out of the pool. Without an output of the token in the transaction the pool
    // pays nothing out, whatever the proof says.
    let bob_path = merkle_path(&[token_tree.clone(), commitments_of(won, token)].concat(), token_tree.len() + bob_index).unwrap();
    let bob_keys = [SpendAuthorizingKey::from(&bob_sk)];
    let (held_entry, coins_entry) = (chain.utxo(&held).unwrap(), chain.utxo(&coins).unwrap());
    let take_out = |with_token: bool| {
        let anchor = bob_path.root(bob_note.commitment().into());
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
        builder.add_spend(bob_fvk.clone(), bob_note, bob_path.clone()).unwrap();
        let bundle = builder.build::<i64>(rng()).unwrap().unwrap().0;
        let change = TransactionOutput::new(coins_entry.amount - fee, open_script());
        let (mut tx, entries) = if with_token {
            (tx_of(vec![input(held), input(coins)], vec![token_output(), change]), vec![held_entry.clone(), coins_entry.clone()])
        } else {
            (tx_of(vec![input(coins)], vec![change]), vec![coins_entry.clone()])
        };
        seal_pools_transaction(&mut tx, vec![PoolBundleToSeal { pool: token, bundle: bundle.into(), spend_keys: &bob_keys }], &proving_key).unwrap();
        with_storage_mass(tx, entries)
    };
    assert_eq!(chain.mempool_verdict(&take_out(false)), Err(TxRuleError::TokenPoolMoveWithoutToken(token)));
    let unshield = take_out(true);
    assert_eq!(pool_bundles(&unshield).unwrap()[0].payload.value_balance(), bob_amount);
    assert_eq!(chain.mempool_verdict(&unshield), Ok(()));

    // In the same block someone adds a note of no value to the token's pool, which is open now: a pool
    // can move more than once in a block, and the tree takes the notes in the block's order
    let note_tx = note_of_no_value();
    assert_eq!(chain.mempool_verdict(&note_tx), Ok(()));
    chain.add_block(12, &[11], vec![unshield.clone(), note_tx.clone()]).await;
    let left = token_pool(token).unwrap();
    assert_eq!(left.pool_balance, 5000 - bob_amount as u64);
    let mut head = PoolHead::from_tip(&paid).unwrap();
    moved_on(&mut head, &unshield, token);
    moved_on(&mut head, &note_tx, token);
    assert_eq!(PoolHead::from_tip(&left).unwrap().root(), head.root());
    assert!(chain.utxo(&pool_anchor_outpoint(token, &head.root())).is_some());
    assert!(chain.utxo(&pool_anchor_outpoint(token, &token_root)).is_some(), "an old root stays an anchor");
    // Taken once, it is not taken again. Its note is on record as spent, and what the pool has left does
    // not cover it, which is what a node finds first.
    assert!(
        pool_bundles(&unshield).unwrap()[0].payload.nullifiers().all(|nullifier| chain.utxo(&nullifier_outpoint(nullifier)).is_some())
    );
    let again = chain.mempool_verdict(&unshield);
    assert!(matches!(&again, Err(TxRuleError::InvalidShielded(reason)) if reason.contains("more out of the pool")), "{again:?}");
    assert_eq!(chain.tip().pool_balance, pooled - fee, "none of this moved the coin's pool");

    // A longer chain from block 3 takes over, on which the coins that launched the token went elsewhere.
    // There the token never was, and nothing of its pool is left: not a record, and no way in.
    let conflict = with_storage_mass(
        Transaction::new(
            0,
            vec![TransactionInput::new(funding, vec![], 0, 0)],
            vec![TransactionOutput::new(funds - fee, open_script())],
            0,
            Default::default(),
            0,
            vec![],
        ),
        vec![funding_entry],
    );
    chain.add_block(20, &[3], vec![conflict.clone()]).await;
    for hash in 21..32 {
        chain.add_block(hash, &[hash - 1], vec![]).await;
    }
    assert_eq!(chain.utxo(&TransactionOutpoint::new(conflict.id(), 0)).unwrap().amount, funds - fee);
    assert!(token_pool(token).is_none());
    assert!((0..TOKEN_POINTER_PARTS).all(|part| chain.utxo(&token_pointer_outpoint(token, part)).is_none()));
    for root in [token_root, root, head.root()] {
        assert!(chain.utxo(&pool_anchor_outpoint(token, &root)).is_none());
    }
    assert!(chain.utxo(&held).is_none() && chain.tip().is_empty());
    assert_eq!(chain.mempool_verdict(&shield), Err(TxRuleError::MissingTxOutpoints));
    assert!(matches!(chain.mempool_verdict(&note_tx), Err(TxRuleError::InvalidShielded(_))), "the pool was never opened");

    chain.tc.shutdown(wait_handles);
}

pub(crate) mod daemons {
    use super::address;
    use crate::common::{
        daemon::Daemon,
        utils::{fetch_spendable_utxos, wait_for},
    };
    use dahba_shielded::{
        merkle_path,
        orchard::{
            Anchor, Note,
            builder::{Builder, BundleType},
            bundle::Flags,
            circuit::ProvingKey,
            keys::{Scope, SpendAuthorizingKey},
            value::NoteValue,
        },
        pool_version, rng, seal_transaction,
    };
    use kaspa_addresses::{Address, Version};
    use kaspa_consensus::params::{SIMNET_GENESIS, SIMNET_PARAMS};
    use kaspa_consensus_core::{
        config::params::OverrideParams,
        constants::{SOMPI_PER_KASPA, TX_VERSION_TOCCATA},
        header::Header,
        mass::ComputeBudget,
        shielded::ShieldedPayload,
        sign::sign_with_multiple_v2,
        subnets::SUBNETWORK_ID_SHIELDED,
        tx::{MutableTransaction, Transaction, TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry},
    };
    use kaspa_grpc_client::GrpcClient;
    use kaspa_hashes::Hash;
    use kaspa_rpc_core::api::rpc::RpcApi;
    use kaspa_txscript::pay_to_address_script;
    use kaspad_lib::args::Args;
    use rand::thread_rng;
    use std::{path::PathBuf, time::Duration};

    const FEE: u64 = SOMPI_PER_KASPA;
    const UNSHIELDED: u64 = 5 * SOMPI_PER_KASPA;

    pub(crate) fn args() -> Args {
        Args {
            simnet: true,
            unsafe_rpc: true,
            enable_unsynced_mining: true,
            disable_upnp: true,
            utxoindex: true,
            ..Default::default()
        }
    }

    fn new_address(daemon: &Daemon) -> (secp256k1::SecretKey, Address) {
        let (secret_key, public_key) = secp256k1::generate_keypair(&mut thread_rng());
        (secret_key, Address::new(daemon.network.into(), Version::PubKey, &public_key.x_only_public_key().0.serialize()))
    }

    /// Mines `count` blocks on `miner`, one at a time, waits until every node is on the last one and returns it
    pub(crate) async fn mine(miner: &GrpcClient, others: &[&GrpcClient], pay_address: &Address, count: u64) -> Hash {
        let mut last = Default::default();
        for _ in 0..count {
            let template = miner.get_block_template(pay_address.clone(), vec![]).await.unwrap();
            let header: Header = (&template.block.header).try_into().unwrap();
            miner.submit_block(template.block, false).await.unwrap();
            for client in [miner].into_iter().chain(others.iter().copied()) {
                let mut waited = 0;
                while client.get_block_dag_info().await.unwrap().sink != header.hash {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    waited += 1;
                    assert!(waited < 5000, "a node did not reach the mined block");
                }
            }
            last = header.hash;
        }
        last
    }

    pub(crate) async fn connect(client: &GrpcClient, to: &Daemon) {
        client.add_peer(format!("127.0.0.1:{}", to.p2p_port).try_into().unwrap(), true).await.unwrap();
        wait_for(
            50,
            100,
            || async { client.get_connected_peer_info().await.unwrap().peer_info.len() == 1 },
            "the nodes did not connect",
        )
        .await;
    }

    async fn wait_for_mempool(client: &GrpcClient, tx: &Transaction, message: &'static str) {
        let id = tx.id();
        wait_for(50, 100, || async { client.get_mempool_entry(id, false, false).await.is_ok() }, message).await;
    }

    async fn wait_for_balance(clients: &[&GrpcClient], address: &Address, balance: u64) {
        for client in clients {
            wait_for(
                50,
                100,
                || async { client.get_balance_by_address(address.clone()).await.unwrap() == balance },
                "the unshielded coins did not arrive",
            )
            .await;
        }
    }

    /// Alice's side of the story: she shields a transparent output into one note, and later spends that
    /// note to pay Bob privately while taking [`UNSHIELDED`] out to a transparent address.
    struct Alice {
        proving_key: ProvingKey,
        /// The note she holds, where it sits among the commitments of the shielding transaction, and those
        note: Option<(Note, usize, Vec<[u8; 32]>)>,
        shielded: u64,
    }

    impl Alice {
        fn new() -> Self {
            Self { proving_key: ProvingKey::build(pool_version().circuit_version()), note: None, shielded: 0 }
        }

        /// A transparent, signed input, with its whole value going into the pool as a note for Alice
        fn shield(
            &mut self,
            funding: TransactionOutpoint,
            funding_entry: UtxoEntry,
            funding_key: &secp256k1::SecretKey,
        ) -> Transaction {
            let (_, fvk, alice) = address(7);
            self.shielded = funding_entry.amount - FEE;
            let anchor = Anchor::from_bytes(dahba_shielded::empty_anchor()).unwrap();
            let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), Flags::SPENDS_DISABLED, anchor).unwrap();
            builder.add_output(None, alice, NoteValue::from_raw(self.shielded), [0; 512]).unwrap();
            let (bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
            let note_index = meta.output_action_index(0).unwrap();
            let (note, _, _) = bundle.decrypt_output_with_key(note_index, &fvk.to_ivk(Scope::External)).unwrap();

            let input = TransactionInput {
                previous_outpoint: funding,
                signature_script: vec![],
                sequence: 0,
                compute_commit: ComputeBudget(0).into(),
            };
            let mut tx = Transaction::new(TX_VERSION_TOCCATA, vec![input], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, vec![]);
            seal_transaction(&mut tx, bundle, &self.proving_key, &[]).unwrap();
            // The transparent signature covers the sealed payload, so it comes second
            let mut tx =
                sign_with_multiple_v2(MutableTransaction::with_entries(tx, vec![funding_entry]), &[funding_key.secret_bytes()])
                    .unwrap()
                    .tx;
            tx.inputs[0].compute_commit = ComputeBudget(300).into();

            let commitments = ShieldedPayload::parse(&tx.payload).unwrap().commitments().copied().collect();
            self.note = Some((note, note_index, commitments));
            tx
        }

        /// A transaction with no transparent input at all: the note pays Bob, the fee and `to`
        fn pay(&self, to: &Address) -> Transaction {
            let (sk, fvk, _) = address(7);
            let (_, _, bob) = address(9);
            let (note, note_index, commitments) = self.note.as_ref().unwrap();
            let path = merkle_path(commitments, *note_index).unwrap();
            let anchor = path.root(note.commitment().into());
            let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), pool_version().default_flags(), anchor).unwrap();
            builder.add_spend(fvk, *note, path).unwrap();
            builder.add_output(None, bob, NoteValue::from_raw(self.shielded - UNSHIELDED - FEE), [0; 512]).unwrap();
            let (bundle, _) = builder.build::<i64>(rng()).unwrap().unwrap();
            let output = TransactionOutput::new(UNSHIELDED, pay_to_address_script(to));
            let mut tx = Transaction::new(TX_VERSION_TOCCATA, vec![], vec![output], 0, SUBNETWORK_ID_SHIELDED, 0, vec![]);
            seal_transaction(&mut tx, bundle, &self.proving_key, &[SpendAuthorizingKey::from(&sk)]).unwrap();
            tx
        }
    }

    /// Two real nodes. Shielded transactions are submitted over RPC, relayed peer to peer, mined, and
    /// checked on the node which only ever heard of them over the network.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn shielded_transactions_between_nodes() {
        kaspa_core::log::try_init_logger("INFO");
        let mut kaspad1 = Daemon::new_random_with_args(args(), 10);
        let mut kaspad2 = Daemon::new_random_with_args(args(), 10);
        let client1 = kaspad1.start().await;
        let client2 = kaspad2.start().await;
        connect(&client2, &kaspad1).await;

        let (miner_sk, miner_address) = new_address(&kaspad1);
        let (_, user_address) = new_address(&kaspad1);
        let blank_address = Address::new(kaspad1.network.into(), Version::PubKey, &[0; 32]);
        let mut alice = Alice::new();

        // Give the miner a mature coinbase output
        let coinbase_maturity = SIMNET_PARAMS.coinbase_maturity();
        mine(&client1, &[&client2], &miner_address, 3).await;
        mine(&client1, &[&client2], &blank_address, coinbase_maturity).await;
        let (funding, funding_entry) = fetch_spendable_utxos(&client1, miner_address.clone(), coinbase_maturity).await.remove(0);

        let shield = alice.shield(funding, funding_entry, &miner_sk);
        client1.submit_transaction((&shield).into(), false).await.unwrap();
        wait_for_mempool(&client2, &shield, "the shielding transaction was not relayed").await;
        mine(&client1, &[&client2], &blank_address, 2).await;
        wait_for(
            50,
            100,
            || async {
                let utxos = client2.get_utxos_by_addresses(vec![miner_address.clone()]).await.unwrap();
                utxos.into_iter().all(|utxo| TransactionOutpoint::from(utxo.outpoint) != funding)
            },
            "the shielded output is still unspent on the second node",
        )
        .await;

        // The private payment goes in through the node that did not see the first transaction submitted
        let payment = alice.pay(&user_address);
        client2.submit_transaction((&payment).into(), false).await.unwrap();
        wait_for_mempool(&client1, &payment, "the private payment was not relayed").await;

        // While that payment waits to be mined, another one spending the same note is a double spend
        // to both mempools, like two transactions spending one output
        let rival = alice.pay(&miner_address);
        assert_ne!(rival.id(), payment.id());
        for client in [&client1, &client2] {
            let refusal = client.submit_transaction((&rival).into(), false).await.unwrap_err().to_string();
            assert!(refusal.contains("already spent by transaction") && refusal.contains("in the mempool"), "{refusal}");
        }

        mine(&client1, &[&client2], &blank_address, 2).await;
        wait_for_balance(&[&client1, &client2], &user_address, UNSHIELDED).await;

        // The note is spent: neither node takes the payment again
        for client in [&client1, &client2] {
            assert!(client.submit_transaction((&payment).into(), false).await.is_err());
        }

        client1.disconnect().await.unwrap();
        client2.disconnect().await.unwrap();
        kaspad1.shutdown();
        kaspad2.shutdown();
    }

    /// A node that joins late does not replay history: it downloads the UTXO set of the pruning point.
    /// The pool's records come with it, and the node carries on validating and mining shielded
    /// transactions from there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn shielded_pool_survives_pruning_sync() {
        kaspa_core::log::try_init_logger("INFO");
        // A network that prunes after a few hundred blocks
        let params_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
        let overrides: OverrideParams = serde_json::from_str(&std::fs::read_to_string(&params_path).unwrap()).unwrap();
        let params = SIMNET_PARAMS.override_params(overrides);
        let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..args() };

        let mut kaspad1 = Daemon::new_random_with_args(args.clone(), 10);
        let client1 = kaspad1.start().await;
        let (miner_sk, miner_address) = new_address(&kaspad1);
        let (_, user_address) = new_address(&kaspad1);
        let blank_address = Address::new(kaspad1.network.into(), Version::PubKey, &[0; 32]);
        let mut alice = Alice::new();

        // Shield on the first node, alone
        mine(&client1, &[], &miner_address, 3).await;
        mine(&client1, &[], &blank_address, params.coinbase_maturity()).await;
        let (funding, funding_entry) =
            fetch_spendable_utxos(&client1, miner_address.clone(), params.coinbase_maturity()).await.remove(0);
        let shield = alice.shield(funding, funding_entry, &miner_sk);
        client1.submit_transaction((&shield).into(), false).await.unwrap();
        wait_for_mempool(&client1, &shield, "the shielding transaction was not accepted").await;

        // The spend of that note is prepared now and held back
        let payment = alice.pay(&user_address);

        // ...while the shielding transaction is buried far below the pruning point
        mine(&client1, &[], &blank_address, params.pruning_depth() + 2 * params.finality_depth() + 50).await;
        let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
        assert_ne!(pruning_point, SIMNET_GENESIS.hash, "the pruning point did not move");

        // A second node joins now
        let mut kaspad2 = Daemon::new_random_with_args(args, 10);
        let client2 = kaspad2.start().await;
        connect(&client2, &kaspad1).await;
        let target = client1.get_block_dag_info().await.unwrap().sink;
        wait_for(100, 200, || async { client2.get_block_dag_info().await.unwrap().sink == target }, "the second node did not sync")
            .await;
        assert_eq!(client2.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);

        // It never saw the shielding transaction, yet takes a spend of that note and mines it, and the
        // first node accepts those blocks: the two agree on the pool, which is part of the UTXO commitment
        // in every header.
        client2.submit_transaction((&payment).into(), false).await.unwrap();
        mine(&client2, &[&client1], &blank_address, 2).await;
        wait_for_balance(&[&client1, &client2], &user_address, UNSHIELDED).await;
        for client in [&client1, &client2] {
            assert!(client.submit_transaction((&payment).into(), false).await.is_err());
        }

        client1.disconnect().await.unwrap();
        client2.disconnect().await.unwrap();
        kaspad1.shutdown();
        kaspad2.shutdown();
    }
}
