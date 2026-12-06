//! The toy token of `toy_token.rs`, taken through its whole life twice: once in the script engine alone, and
//! once through a node, its mempool and real blocks.
//!
//! The story: Alice launches a million tokens, sends some to Bob, Bob sends some back, Alice joins her two
//! holdings into one, puts it up for sale, and Bob buys it in one transaction that Alice never signs. Between
//! the steps, every way of cheating that the rules are there to stop is tried on the same holdings and has
//! to be refused, for the reason named.

use crate::{
    common::{daemon::Daemon, utils::wait_for},
    toy_token::{
        In, Out, Spend, TokenState, Without, build_tx, coin_spk, holding_spk, launch_tx, spendable, token_rules, token_rules_without,
    },
};
use kaspa_addresses::{Address, Version};
use kaspa_alloc::init_allocator_with_default_settings;
use kaspa_consensus_core::{
    block::Block,
    constants::STORAGE_MASS_PARAMETER,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::MassCalculator,
    merkle::calc_hash_merkle_root,
    tx::{PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint, UtxoEntry},
};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::{
    EngineCtx, EngineFlags, TxScriptEngine, caches::Cache, covenants::CovenantsContext, extract_script_pub_key_address,
};
use kaspad_lib::args::Args;
use std::path::PathBuf;

pub(crate) const COIN: u64 = 100_000_000;
/// What every transaction of the story leaves to the miner
pub(crate) const FEE: u64 = COIN;
/// The coins a token output sits on
pub(crate) const CARRY: u64 = 10 * COIN;
/// What Alice asks for her holding
const PRICE: u64 = 500 * COIN;
pub(crate) const SUPPLY: i64 = 1_000_000;

#[derive(Clone)]
pub(crate) struct Actor {
    pub(crate) key: [u8; 32],
    pub(crate) public: [u8; 32],
    /// The one coin output the actor pays from; every transaction it pays for hands back the change
    pub(crate) coins: (TransactionOutpoint, UtxoEntry),
}

impl Actor {
    pub(crate) fn new(seed: u8, coins: impl FnOnce(&[u8; 32]) -> (TransactionOutpoint, UtxoEntry)) -> Self {
        let key = [seed; 32];
        let public = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &key).unwrap().x_only_public_key().0.serialize();
        let coins = coins(&public);
        Self { key, public, coins }
    }

    pub(crate) fn pays(&self) -> In {
        In::Coins { outpoint: self.coins.0, entry: self.coins.1.clone(), key: self.key }
    }

    pub(crate) fn spk(&self) -> ScriptPublicKey {
        coin_spk(&self.public)
    }
}

pub(crate) struct Step {
    pub(crate) name: &'static str,
    pub(crate) tx: Transaction,
    pub(crate) entries: Vec<UtxoEntry>,
    /// `None`: the chain takes it. `Some(reason)`: the chain refuses it, and its reason holds these words
    pub(crate) refused_for: Option<&'static str>,
}

/// A token holding as an input
pub(crate) fn holding(at: &(TransactionOutpoint, UtxoEntry), state: TokenState, spend: Spend) -> In {
    In::Token { outpoint: at.0, entry: at.1.clone(), state, spend }
}

pub(crate) fn token(state: TokenState, from_input: u16) -> Out {
    Out::Token { state, value: CARRY, from_input }
}

pub(crate) fn value_of(input: &In) -> u64 {
    match input {
        In::Token { entry, .. } | In::Coins { entry, .. } => entry.amount,
    }
}

pub(crate) fn entries_of(ins: &[In]) -> Vec<UtxoEntry> {
    ins.iter()
        .map(|i| match i {
            In::Token { entry, .. } | In::Coins { entry, .. } => entry.clone(),
        })
        .collect()
}

/// Adds the payer's change as the last output: everything that came in, less what the outputs take and the fee
pub(crate) fn with_change(ins: &[In], mut outs: Vec<Out>, payer: &Actor) -> Vec<Out> {
    let spent: u64 = outs
        .iter()
        .map(|o| match o {
            Out::Token { value, .. } | Out::Coins { value, .. } => *value,
        })
        .sum();
    outs.push(Out::Coins { spk: payer.spk(), value: ins.iter().map(value_of).sum::<u64>() - spent - FEE });
    outs
}

pub(crate) struct Story {
    pub(crate) steps: Vec<Step>,
    pub(crate) id: Hash,
    /// What must be in the UTXO set at the end: (transaction, output index, the state it holds)
    pub(crate) holdings: Vec<(Transaction, u32, TokenState)>,
    /// Where Alice was paid for the sale
    pub(crate) payment: (Transaction, u32),
}

/// Writes every transaction of the story, the refused ones too, from the two coin outputs it starts with
pub(crate) fn story(rules: &[u8], mut alice: Actor, mut bob: Actor) -> Story {
    let mut steps = Vec::new();
    let nobody = Hash::default();

    macro_rules! step {
        ($name:expr, $id:expr, $ins:expr, $outs:expr, $payer:expr, $refused:expr) => {{
            let ins: Vec<In> = $ins;
            let outs = with_change(&ins, $outs, &$payer);
            let tx = build_tx(rules, $id, ins.clone(), outs);
            steps.push(Step { name: $name, tx: tx.clone(), entries: entries_of(&ins), refused_for: $refused });
            tx
        }};
    }
    // The payer's change is the last output of a transaction it paid for
    macro_rules! paid {
        ($actor:ident, $tx:expr) => {
            $actor.coins = spendable(&$tx, $tx.outputs.len() as u32 - 1)
        };
    }

    // Alice launches the token: a million, all hers
    let alice_all = TokenState::new(SUPPLY, alice.public);
    let (launch, id) = {
        let ins = vec![alice.pays()];
        let outs = with_change(&ins, vec![token(alice_all, 0)], &alice);
        let (tx, id) = launch_tx(rules, ins.clone(), outs);
        steps.push(Step { name: "Alice launches a million tokens", tx: tx.clone(), entries: entries_of(&ins), refused_for: None });
        (tx, id)
    };
    assert_ne!(id, nobody);
    paid!(alice, launch);
    let alice_holding = spendable(&launch, 0);

    // Bob cannot make tokens of the same id out of coins
    step!(
        "Bob puts the token's id on an output of his own",
        id,
        vec![bob.pays()],
        vec![token(TokenState::new(SUPPLY, bob.public), 0)],
        bob,
        Some("covenant")
    );
    // Alice cannot send out more than she holds
    step!(
        "Alice sends out more than she holds",
        id,
        vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()],
        vec![token(TokenState::new(250_000, bob.public), 0), token(TokenState::new(SUPPLY, alice.public), 0)],
        alice,
        Some("false stack entry")
    );
    // Nor hide the same thing behind a holding of less than nothing
    step!(
        "Alice balances a bigger holding with a negative one",
        id,
        vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()],
        vec![token(TokenState::new(SUPPLY + 5, alice.public), 0), token(TokenState::new(-5, bob.public), 0)],
        alice,
        Some("verification failed")
    );
    // Bob cannot move Alice's tokens with his own signature
    step!(
        "Bob signs for Alice's tokens",
        id,
        vec![holding(&alice_holding, alice_all, Spend::Signed(bob.key)), bob.pays()],
        vec![token(TokenState::new(SUPPLY, bob.public), 0)],
        bob,
        Some("verification failed")
    );
    // Nor buy what is not for sale
    step!(
        "Bob buys tokens that are not for sale",
        id,
        vec![holding(&alice_holding, alice_all, Spend::Bought), bob.pays()],
        vec![Out::Coins { spk: alice.spk(), value: PRICE }, token(TokenState::new(SUPPLY, bob.public), 0)],
        bob,
        Some("verification failed")
    );

    // Alice sends Bob 250,000 and keeps 750,000
    let (bob_250, alice_750) = (TokenState::new(250_000, bob.public), TokenState::new(750_000, alice.public));
    let send = step!(
        "Alice sends Bob 250,000 and keeps 750,000",
        id,
        vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()],
        vec![token(bob_250, 0), token(alice_750, 0)],
        alice,
        None
    );
    paid!(alice, send);
    let (bob_holding, alice_holding) = (spendable(&send, 0), spendable(&send, 1));

    // Bob sends 50,000 back
    let (alice_50, bob_200) = (TokenState::new(50_000, alice.public), TokenState::new(200_000, bob.public));
    let back = step!(
        "Bob sends 50,000 back and keeps 200,000",
        id,
        vec![holding(&bob_holding, bob_250, Spend::Signed(bob.key)), bob.pays()],
        vec![token(alice_50, 0), token(bob_200, 0)],
        bob,
        None
    );
    paid!(bob, back);
    let (alice_second, bob_holding) = (spendable(&back, 0), spendable(&back, 1));

    // Bob pays coins into an output that looks like a holding of a million. Anyone can pay any script, so the
    // chain takes it; it carries no token id.
    let look_alike_state = TokenState::new(SUPPLY, bob.public);
    let look_alike_tx = {
        let ins = vec![bob.pays()];
        let outs = with_change(&ins, vec![Out::Coins { spk: holding_spk(&look_alike_state, rules), value: CARRY }], &bob);
        let tx = build_tx(rules, id, ins.clone(), outs);
        steps.push(Step {
            name: "Bob pays coins into a look-alike of a holding",
            tx: tx.clone(),
            entries: entries_of(&ins),
            refused_for: None,
        });
        tx
    };
    paid!(bob, look_alike_tx);
    let look_alike = spendable(&look_alike_tx, 0);
    assert_eq!(look_alike.1.covenant_id, None);
    // ...and it counts for nothing beside a real one
    step!(
        "Bob joins the look-alike with his real holding",
        id,
        vec![
            holding(&bob_holding, bob_200, Spend::Signed(bob.key)),
            holding(&look_alike, look_alike_state, Spend::Signed(bob.key)),
            bob.pays()
        ],
        vec![token(TokenState::new(SUPPLY + 200_000, bob.public), 0)],
        bob,
        Some("false stack entry")
    );

    // Alice joins her two holdings into one of 800,000
    let alice_800 = TokenState::new(800_000, alice.public);
    let join = step!(
        "Alice joins 750,000 and 50,000 into 800,000",
        id,
        vec![
            holding(&alice_holding, alice_750, Spend::Signed(alice.key)),
            holding(&alice_second, alice_50, Spend::Signed(alice.key)),
            alice.pays()
        ],
        vec![token(alice_800, 0)],
        alice,
        None
    );
    paid!(alice, join);
    let alice_holding = spendable(&join, 0);

    // Alice puts the 800,000 up for sale at 500 coins
    let on_sale = alice_800.for_sale(PRICE as i64);
    let list = step!(
        "Alice puts 800,000 up for sale at 500 coins",
        id,
        vec![holding(&alice_holding, alice_800, Spend::Signed(alice.key)), alice.pays()],
        vec![token(on_sale, 0)],
        alice,
        None
    );
    paid!(alice, list);
    let offer = spendable(&list, 0);

    // Bob cannot take it for less
    let bob_800 = TokenState::new(800_000, bob.public);
    step!(
        "Bob takes the offer for less than the price",
        id,
        vec![holding(&offer, on_sale, Spend::Bought), bob.pays()],
        vec![Out::Coins { spk: alice.spk(), value: PRICE - 1 }, token(bob_800, 0)],
        bob,
        Some("verification failed")
    );
    // Nor by paying the price to himself
    step!(
        "Bob takes the offer and pays himself",
        id,
        vec![holding(&offer, on_sale, Spend::Bought), bob.pays()],
        vec![Out::Coins { spk: bob.spk(), value: PRICE }, token(bob_800, 0)],
        bob,
        Some("verification failed")
    );
    // Nor take more tokens than the offer holds
    step!(
        "Bob pays the price and takes more than was offered",
        id,
        vec![holding(&offer, on_sale, Spend::Bought), bob.pays()],
        vec![Out::Coins { spk: alice.spk(), value: PRICE }, token(TokenState::new(900_000, bob.public), 0)],
        bob,
        Some("false stack entry")
    );

    // Bob buys: tokens to him and coins to Alice in one transaction, signed by Bob alone
    let buy = step!(
        "Bob buys the 800,000 for 500 coins, in one transaction",
        id,
        vec![holding(&offer, on_sale, Spend::Bought), bob.pays()],
        vec![Out::Coins { spk: alice.spk(), value: PRICE }, token(bob_800, 0)],
        bob,
        None
    );

    Story { steps, id, holdings: vec![(back, 1, bob_200), (buy.clone(), 1, bob_800)], payment: (buy, 0) }
}

/// Runs every input's script as the chain does: the same engine, the same covenant bookkeeping, and no more
/// script work than the input committed to
fn run_in_engine(tx: &Transaction, entries: &[UtxoEntry]) -> Result<(), String> {
    run_scripts(tx, entries, false).map(|_| ())
}

/// [`run_in_engine`] on a chain where token pools are on or off. Answers the most script work one input took.
pub(crate) fn run_scripts(tx: &Transaction, entries: &[UtxoEntry], token_pools: bool) -> Result<u64, String> {
    let populated = PopulatedTransaction::new(tx, entries.to_vec());
    let covenants = CovenantsContext::from_tx(&populated).map_err(|e| format!("covenants error: {e}"))?;
    let sig_cache = Cache::new(10_000);
    let reused = SigHashReusedValuesUnsync::new();
    let mut most = 0;
    for (i, input) in tx.inputs.iter().enumerate() {
        let ctx = EngineCtx::new(&sig_cache).with_reused(&reused).with_covenants_ctx(&covenants).with_token_pools(token_pools);
        let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &populated,
            input,
            i,
            &entries[i],
            ctx,
            EngineFlags::default(),
            input.compute_commit.allowed_script_units(),
        );
        vm.execute().map_err(|e| format!("input {i}: {e}"))?;
        most = most.max(vm.used_script_units().0);
    }
    Ok(most)
}

pub(crate) fn refusal_names(reason: &str, wanted: &str) -> bool {
    reason.to_lowercase().contains(&wanted.to_lowercase())
}

/// The story in the script engine alone
#[test]
fn toy_token_in_the_script_engine() {
    let rules = token_rules();
    println!("the token's rules are a script of {} bytes", rules.len());
    let coins = |n: u64| {
        move |public: &[u8; 32]| {
            (TransactionOutpoint::new(Hash::from_u64_word(n), 0), UtxoEntry::new(1_000_000 * COIN, coin_spk(public), 0, false, None))
        }
    };
    let story = story(&rules, Actor::new(1, coins(1)), Actor::new(2, coins(2)));

    let (mut taken, mut refused) = (0, 0);
    for step in &story.steps {
        let result = run_in_engine(&step.tx, &step.entries);
        match (step.refused_for, result) {
            (None, Ok(())) => {
                taken += 1;
                println!("taken    {}", step.name)
            }
            (Some(wanted), Err(reason)) => {
                assert!(refusal_names(&reason, wanted), "{}: refused, but for another reason: {reason}", step.name);
                refused += 1;
                println!("refused  {} ({reason})", step.name)
            }
            (None, Err(reason)) => panic!("{}: refused: {reason}", step.name),
            (Some(_), Ok(())) => panic!("{}: taken, and it breaks the token's rules", step.name),
        }
    }
    assert_eq!((taken, refused), (7, 9));

    // The supply at the end is the supply at the launch
    assert_eq!(story.holdings.iter().map(|(_, _, state)| state.amount).sum::<i64>(), SUPPLY);

    // What the honest transactions weigh; a fee is paid by weight. The look-alike is an ordinary payment
    // (one input, two outputs) and is the yardstick.
    let calculator = MassCalculator::new(1, 10, STORAGE_MASS_PARAMETER);
    for step in story.steps.iter().filter(|step| step.refused_for.is_none()) {
        let masses = calculator.calc_non_contextual_masses(&step.tx);
        println!("weight {:>5} (bytes x 4: {:>5})  {}", masses.compute_mass, masses.transient_mass, step.name);
    }
}

/// Every check of the rules is seen to matter: with that one check taken out, the cheats it is there to stop
/// are taken, and no others. (The first cheat, putting the token's id on an output out of nowhere, is refused
/// by the chain before any script runs. The look-alike is stopped twice over: its own script finds no token
/// id on it, and the real holding's script finds more going out than came in.)
#[test]
fn toy_token_every_check_matters() {
    let stops: [(Without, &[&str]); 7] = [
        (Without::Nothing, &[]),
        (Without::OwnerSignature, &["Bob signs for Alice's tokens"]),
        (Without::ForSale, &["Bob buys tokens that are not for sale"]),
        (Without::Price, &["Bob takes the offer for less than the price"]),
        (Without::Payee, &["Bob takes the offer and pays himself"]),
        (Without::PositiveAmounts, &["Alice balances a bigger holding with a negative one"]),
        (Without::EqualTotals, &["Alice sends out more than she holds", "Bob pays the price and takes more than was offered"]),
    ];
    let coins = |n: u64| {
        move |public: &[u8; 32]| {
            (TransactionOutpoint::new(Hash::from_u64_word(n), 0), UtxoEntry::new(1_000_000 * COIN, coin_spk(public), 0, false, None))
        }
    };
    for (without, gets_through) in stops {
        let rules = token_rules_without(without);
        let story = story(&rules, Actor::new(1, coins(1)), Actor::new(2, coins(2)));
        let mut cheats_taken = Vec::new();
        for step in &story.steps {
            match (step.refused_for, run_in_engine(&step.tx, &step.entries)) {
                (None, Err(reason)) => panic!("without {without:?}, {}: refused: {reason}", step.name),
                (Some(_), Ok(())) => cheats_taken.push(step.name),
                _ => {}
            }
        }
        assert_eq!(cheats_taken, gets_through, "without {without:?}");
        println!("without {without:?}: {} cheat(s) get through: {cheats_taken:?}", cheats_taken.len());
    }
}

pub(crate) async fn outputs_at(
    client: &GrpcClient,
    spk: &ScriptPublicKey,
    prefix: kaspa_addresses::Prefix,
) -> Vec<(TransactionOutpoint, UtxoEntry)> {
    let address = extract_script_pub_key_address(spk, prefix).unwrap();
    client
        .get_utxos_by_addresses(vec![address])
        .await
        .unwrap()
        .into_iter()
        .map(|e| (TransactionOutpoint::from(e.outpoint), UtxoEntry::from(e.utxo_entry)))
        .collect()
}

pub(crate) async fn mine(client: &GrpcClient, to: &Address) {
    let template = client.get_block_template(to.clone(), vec![]).await.unwrap();
    client.submit_block(template.block, false).await.unwrap();
}

/// A miner that does not ask the node's opinion: builds the next block with `tx` in it and hands it in.
/// Answers whether the node took the block. (A block may hold a transaction the chain does not accept; the
/// transaction then changes nothing.)
pub(crate) async fn mine_holding(client: &GrpcClient, to: &Address, tx: &Transaction, entries: &[UtxoEntry]) -> bool {
    let tx = tx.clone();
    let storage_mass = MassCalculator::new(1, 10, STORAGE_MASS_PARAMETER)
        .calc_contextual_masses(&PopulatedTransaction::new(&tx, entries.to_vec()))
        .unwrap()
        .storage_mass;
    tx.set_storage_mass(storage_mass);
    let block = Block::try_from(client.get_block_template(to.clone(), vec![]).await.unwrap().block).unwrap();
    let mut transactions = block.transactions.as_ref().clone();
    transactions.push(tx);
    let mut header = block.header.as_ref().clone();
    header.hash_merkle_root = calc_hash_merkle_root(transactions.iter());
    header.finalize();
    client.submit_block((&Block::new(header, transactions)).into(), false).await.is_ok_and(|answer| answer.report.is_success())
}

/// Waits until output 0 of `tx` is in the node's UTXO set
async fn landed(client: &GrpcClient, tx: &Transaction, prefix: kaspa_addresses::Prefix) {
    let first = TransactionOutpoint::new(tx.id(), 0);
    let spk = tx.outputs[0].script_public_key.clone();
    let check = client.clone();
    wait_for(
        50,
        200,
        move || {
            let (client, spk) = (check.clone(), spk.clone());
            Box::pin(async move { outputs_at(&client, &spk, prefix).await.iter().any(|(outpoint, _)| *outpoint == first) })
        },
        "a transaction of the story did not reach the UTXO set",
    )
    .await;
}

/// A node of a local network of its own, with Alice and Bob each holding the reward of one block
pub(crate) struct Stage {
    pub(crate) node: Daemon,
    pub(crate) client: GrpcClient,
    pub(crate) prefix: kaspa_addresses::Prefix,
    pub(crate) alice: Actor,
    pub(crate) bob: Actor,
    /// Where the blocks of the story pay their rewards
    pub(crate) miner_address: Address,
}

impl Stage {
    pub(crate) async fn set() -> Self {
        init_allocator_with_default_settings();
        kaspa_core::log::try_init_logger("INFO");

        // A local network that needs no proof of work and lets a reward be spent at once
        let params = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/compute_budget_relay_test_params.json");
        let args = Args {
            simnet: true,
            unsafe_rpc: true,
            enable_unsynced_mining: true,
            disable_upnp: true,
            disable_dns_seeding: true,
            utxoindex: true,
            outbound_target: 0,
            override_params_file: Some(params.to_string_lossy().to_string()),
            ..Default::default()
        };
        let mut node = Daemon::new_random_with_args(args, 10);
        let client = node.start().await;
        let prefix: kaspa_addresses::Prefix = node.network.into();

        // Alice and Bob each mine one block for coins; a third key mines the rest
        let address_of = |public: &[u8; 32]| Address::new(prefix, Version::PubKey, public);
        let none_yet =
            |public: &[u8; 32]| (TransactionOutpoint::new(Hash::default(), 0), UtxoEntry::new(0, coin_spk(public), 0, false, None));
        let (alice, bob, miner) = (Actor::new(1, none_yet), Actor::new(2, none_yet), Actor::new(3, none_yet));
        let miner_address = address_of(&miner.public);
        mine(&client, &address_of(&alice.public)).await;
        mine(&client, &address_of(&bob.public)).await;
        for _ in 0..3 {
            mine(&client, &miner_address).await;
        }
        let mut funded = Vec::new();
        for actor in [alice, bob] {
            let spk = actor.spk();
            let check = client.clone();
            let check_spk = spk.clone();
            wait_for(
                50,
                100,
                move || {
                    let (client, spk) = (check.clone(), check_spk.clone());
                    Box::pin(async move { !outputs_at(&client, &spk, prefix).await.is_empty() })
                },
                "a mined reward did not show up",
            )
            .await;
            let coins = outputs_at(&client, &spk, prefix).await.remove(0);
            funded.push(Actor { coins, ..actor });
        }
        let bob = funded.pop().unwrap();
        let alice = funded.pop().unwrap();
        Self { node, client, prefix, alice, bob, miner_address }
    }
}

/// The story through a node and real blocks. An honest transaction goes in at the node's door or, every
/// second one, straight into a block; either way it has to show up in what the node holds. A cheat is tried
/// both ways: the door has to refuse it for the reason named, and mined into a block it has to change
/// nothing, which the next honest step proves by spending the very outputs the cheat went for.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn toy_token_through_a_node() {
    let Stage { mut node, client, prefix, alice, bob, miner_address } = Stage::set().await;
    let (alice_spk, bob_public) = (alice.spk(), bob.public);

    let rules = token_rules();
    let story = story(&rules, alice, bob);

    let mut honest = 0;
    for step in &story.steps {
        match step.refused_for {
            None => {
                honest += 1;
                if honest % 2 == 1 {
                    if let Err(reason) = client.submit_transaction((&step.tx).into(), false).await {
                        panic!("{}: refused: {reason}", step.name)
                    }
                    mine(&client, &miner_address).await;
                    landed(&client, &step.tx, prefix).await;
                    println!("taken    {} (at the door, then mined)", step.name);
                } else {
                    assert!(mine_holding(&client, &miner_address, &step.tx, &step.entries).await, "{}: block refused", step.name);
                    mine(&client, &miner_address).await;
                    landed(&client, &step.tx, prefix).await;
                    println!("taken    {} (mined straight into a block)", step.name);
                }
            }
            Some(wanted) => {
                match client.submit_transaction((&step.tx).into(), false).await {
                    Ok(_) => panic!("{}: taken, and it breaks the token's rules", step.name),
                    Err(reason) => {
                        let reason = reason.to_string();
                        assert!(refusal_names(&reason, wanted), "{}: refused, but for another reason: {reason}", step.name);
                        println!("refused  {} ({reason})", step.name);
                    }
                }
                let block_taken = mine_holding(&client, &miner_address, &step.tx, &step.entries).await;
                mine(&client, &miner_address).await;
                println!("         mined into a block all the same: {}", if block_taken { "block taken" } else { "block refused" });
            }
        }
    }

    // No output of a cheat exists, though each of them sat in a block a miner handed in
    for step in story.steps.iter().filter(|step| step.refused_for.is_some()) {
        for (index, output) in step.tx.outputs.iter().enumerate() {
            let outpoint = TransactionOutpoint::new(step.tx.id(), index as u32);
            let there = outputs_at(&client, &output.script_public_key, prefix).await;
            assert!(there.iter().all(|(o, _)| *o != outpoint), "{}: output {index} exists", step.name);
        }
    }

    // What the node holds at the end. Each holding is where the story left it, and the node names the token on it.
    let mut supply = 0;
    for (tx, index, state) in &story.holdings {
        let at = outputs_at(&client, &holding_spk(state, &rules), prefix).await;
        let outpoint = TransactionOutpoint::new(tx.id(), *index);
        let (_, entry) = at.iter().find(|(o, _)| *o == outpoint).expect("a holding of the story is in the UTXO set");
        assert_eq!(entry.covenant_id, Some(story.id), "the node names the token on the holding");
        supply += state.amount;
    }
    assert_eq!(supply, SUPPLY);
    // The look-alike is still there, and the node names no token on it
    let look_alike = outputs_at(&client, &holding_spk(&TokenState::new(SUPPLY, bob_public), &rules), prefix).await;
    assert_eq!(look_alike.len(), 1);
    assert_eq!(look_alike[0].1.covenant_id, None);
    // Alice was paid the price, by the transaction that moved the tokens
    let (buy, index) = &story.payment;
    let paid = outputs_at(&client, &alice_spk, prefix).await;
    let payment = TransactionOutpoint::new(buy.id(), *index);
    assert_eq!(paid.iter().find(|(o, _)| *o == payment).expect("Alice's payment is in the UTXO set").1.amount, PRICE);

    client.disconnect().await.unwrap();
    node.shutdown();
}
