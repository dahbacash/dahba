//! A token that can go private (see `toy_token.rs`), taken through its life twice: once in the script engine
//! alone, where the token's own rules are judged, and once through a node with real proofs, where the
//! chain's are.
//!
//! The story: Alice launches a million tokens and makes 400,000 of them private, with 100 coins. She pays
//! Bob 150,000 privately and takes the fee out of her private coins: that transaction names the token and
//! nothing else, no sender, no receiver, no amount. Bob takes 100,000 public without a public coin to his
//! name. In the end everybody takes the rest public, and the supply is what it was at the launch. Between
//! the steps, every way of cheating that the token's rules or the chain's are there to stop is tried on
//! the same holdings, and has to be refused for the reason named.
//!
//! Creating the proofs takes minutes without optimizations, so run this with `--release`:
//! `cargo test -p kaspa-testing-integration --release private_token`

use crate::{
    common::{
        daemon::Daemon,
        utils::{fetch_spendable_utxos, wait_for},
    },
    shielded_tests::{address, daemons},
    toy_token::{
        In, Out, Spend, TOKEN_INPUT_BUDGET, TokenState, Without, build_tx, build_tx_with, coin_spk, holding_spk, launch_tx,
        pool_token_rules, pool_token_rules_without, spendable,
    },
    toy_token_tests::{
        Actor, CARRY, COIN, FEE, SUPPLY, Stage, entries_of, holding, mine, mine_holding, outputs_at, refusal_names, run_scripts,
        story, token, with_change,
    },
};
use dahba_shielded::{
    PoolBundleToSeal, merkle_path,
    orchard::{
        Anchor, Note,
        builder::{Builder, BundleType, UnauthorizedBundle},
        bundle::Flags,
        circuit::ProvingKey,
        keys::{Scope, SpendAuthorizingKey},
        value::NoteValue,
    },
    pool_version, rng, seal_pools_transaction, seal_transaction,
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::{SIMNET_GENESIS, SIMNET_PARAMS};
use kaspa_consensus_core::{
    config::params::OverrideParams,
    constants::STORAGE_MASS_PARAMETER,
    mass::{ComputeBudget, MassCalculator},
    shielded::{COIN_POOL, payload_size, pool_bundles},
    subnets::{SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    tx::{ComputeCommit, Transaction, TransactionId, TransactionOutpoint, UtxoEntry},
};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

/// The two people of the story, on its private side
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Alice,
    Bob,
}

impl Who {
    /// The seed of the keys that hold this person's private coins and tokens
    fn seed(self) -> u8 {
        match self {
            Who::Alice => 7,
            Who::Bob => 9,
        }
    }
}

/// Something held privately: one note
#[derive(Clone, Debug)]
struct Held {
    who: Who,
    amount: u64,
    /// The pool the note is in
    pool: Hash,
    /// The note and its place among the notes of that pool. `None` when the story is told without proofs.
    real: Option<(Note, usize)>,
}

/// One bundle to write: the notes it spends and whom it pays, under the name of a pool. Nothing here says
/// that the notes are of that pool. Where they are not, that is the cheat.
#[derive(Clone)]
struct Moves {
    pool: Hash,
    spends: Vec<Held>,
    pays: Vec<(Who, u64)>,
}

impl Moves {
    fn in_pool(pool: Hash) -> Self {
        Self { pool, spends: vec![], pays: vec![] }
    }

    fn spend(mut self, held: &Held) -> Self {
        self.spends.push(held.clone());
        self
    }

    fn pay(mut self, who: Who, amount: u64) -> Self {
        self.pays.push((who, amount));
        self
    }

    /// What the bundle takes out of its pool: what it spends, less what it pays
    fn takes_out(&self) -> i64 {
        let spent: i64 = self.spends.iter().map(|held| held.amount as i64).sum();
        let paid: i64 = self.pays.iter().map(|(_, amount)| *amount as i64).sum();
        spent - paid
    }
}

/// How the private part is written into a transaction
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A list of bundles, each naming its pool
    List,
    /// One bundle and no name: the coin's pool, as a private payment was written before tokens had pools
    Lone,
}

/// The private side of the story: the notes of every pool as the chain took them, and what proofs are
/// made with
struct Private {
    /// Without it the private parts are written as outlines: the right size, the amounts a script reads
    /// and zeros for the rest. A script cannot tell an outline from the real thing. The chain can.
    proving_key: Option<ProvingKey>,
    trees: HashMap<Hash, Vec<[u8; 32]>>,
}

impl Private {
    fn real() -> Self {
        Self { proving_key: Some(ProvingKey::build(pool_version().circuit_version())), trees: HashMap::new() }
    }

    fn outlined() -> Self {
        Self { proving_key: None, trees: HashMap::new() }
    }

    /// Builds a transaction of token `id` with the private part `moves` (none: a transaction as public as
    /// any). Answers it with the notes it makes, which can be spent once the chain took it (see
    /// [`Self::took`]).
    fn write(&self, rules: &[u8], id: Hash, ins: &[In], outs: Vec<Out>, moves: &[Moves], form: Form) -> (Transaction, Vec<Held>) {
        if moves.is_empty() {
            return (build_tx(rules, id, ins.to_vec(), outs), vec![]);
        }
        let mut made = Vec::new();
        let tx = build_tx_with(rules, id, ins.to_vec(), outs, |tx| made = self.seal(tx, moves, form));
        (tx, made)
    }

    /// Writes the private part into `tx`, whose inputs and outputs are final
    fn seal(&self, tx: &mut Transaction, moves: &[Moves], form: Form) -> Vec<Held> {
        let made = match &self.proving_key {
            None => Self::outline(tx, moves, form),
            Some(proving_key) => {
                let (mut made, mut bundles, mut keys) = (Vec::new(), Vec::new(), Vec::new());
                for part in moves {
                    let (bundle, notes, signers) = self.bundle(part);
                    made.extend(notes);
                    bundles.push((part.pool, bundle));
                    keys.push(signers);
                }
                match form {
                    Form::Lone => {
                        assert_eq!(bundles.len(), 1, "a lone bundle");
                        seal_transaction(tx, bundles.pop().unwrap().1, proving_key, &keys[0]).unwrap();
                    }
                    Form::List => {
                        let to_seal = bundles
                            .into_iter()
                            .zip(&keys)
                            .map(|((pool, bundle), keys)| PoolBundleToSeal { pool, bundle: bundle.into(), spend_keys: keys })
                            .collect();
                        seal_pools_transaction(tx, to_seal, proving_key).unwrap();
                    }
                }
                made
            }
        };
        // Told with proofs or without, a bundle says the same amount, and that is all a script reads of it
        let written = pool_bundles(tx).unwrap();
        for part in moves {
            assert!(form == Form::List || part.pool == COIN_POOL, "a lone bundle is the coin pool's");
            let bundle = written.iter().find(|bundle| bundle.pool == part.pool).unwrap();
            assert_eq!(bundle.payload.value_balance(), part.takes_out());
        }
        made
    }

    /// The bundle of `moves` before its proof, the notes it makes (each with its place among the bundle's
    /// own) and the keys that sign for what it spends
    fn bundle(&self, moves: &Moves) -> (UnauthorizedBundle<i64>, Vec<Held>, Vec<SpendAuthorizingKey>) {
        // A note to spend, and the way from it up to the root of the tree it is in
        let placed = |held: &Held| {
            let (note, place) = held.real.expect("the story is told with proofs");
            (note, merkle_path(&self.trees[&held.pool], place).expect("the note is in its tree"))
        };
        let (anchor, flags) = match moves.spends.first() {
            Some(first) => {
                let (note, path) = placed(first);
                (path.root(note.commitment().into()), pool_version().default_flags())
            }
            None => (Anchor::from_bytes(dahba_shielded::empty_anchor()).unwrap(), Flags::SPENDS_DISABLED),
        };
        let mut builder = Builder::new(BundleType::DEFAULT, pool_version(), flags, anchor).unwrap();
        for held in &moves.spends {
            let (note, path) = placed(held);
            builder.add_spend(address(held.who.seed()).1, note, path).unwrap();
        }
        for (who, amount) in &moves.pays {
            builder.add_output(None, address(who.seed()).2, NoteValue::from_raw(*amount), [0; 512]).unwrap();
        }
        let (bundle, meta) = builder.build::<i64>(rng()).unwrap().unwrap();
        let made = moves
            .pays
            .iter()
            .enumerate()
            .map(|(nth, &(who, amount))| {
                let index = meta.output_action_index(nth).unwrap();
                let (note, _, _) = bundle.decrypt_output_with_key(index, &address(who.seed()).1.to_ivk(Scope::External)).unwrap();
                Held { who, amount, pool: moves.pool, real: Some((note, index)) }
            })
            .collect();
        let mut signers: Vec<Who> = moves.spends.iter().map(|held| held.who).collect();
        signers.dedup();
        let keys = signers.into_iter().map(|who| SpendAuthorizingKey::from(&address(who.seed()).0)).collect();
        (bundle, made, keys)
    }

    /// The private part without proofs: what the chain would see of it, less everything that takes a
    /// proof to make
    fn outline(tx: &mut Transaction, moves: &[Moves], form: Form) -> Vec<Held> {
        let outline_of = |part: &Moves| {
            let actions = part.spends.len().max(part.pays.len()).max(2);
            let mut payload = vec![0; payload_size(actions)];
            payload[0] = actions as u8;
            payload[2..10].copy_from_slice(&part.takes_out().to_le_bytes());
            payload
        };
        match form {
            Form::Lone => {
                tx.subnetwork_id = SUBNETWORK_ID_SHIELDED;
                tx.payload = outline_of(&moves[0]);
            }
            Form::List => {
                let mut sorted: Vec<&Moves> = moves.iter().collect();
                sorted.sort_by_key(|part| part.pool.as_bytes());
                tx.subnetwork_id = SUBNETWORK_ID_SHIELDED_POOLS;
                tx.payload = vec![sorted.len() as u8];
                for part in sorted {
                    tx.payload.extend_from_slice(&part.pool.as_bytes());
                    tx.payload.extend(outline_of(part));
                }
            }
        }
        tx.finalize();
        moves
            .iter()
            .flat_map(|part| part.pays.iter().map(|&(who, amount)| Held { who, amount, pool: part.pool, real: None }))
            .collect()
    }

    /// The chain took `tx`: its notes are among the notes of their pools now. Answers the notes it made,
    /// each with its place there.
    fn took<const N: usize>(&mut self, tx: &Transaction, mut made: Vec<Held>) -> [Held; N] {
        for bundle in pool_bundles(tx).unwrap().iter() {
            let tree = self.trees.entry(bundle.pool).or_default();
            for held in made.iter_mut().filter(|held| held.pool == bundle.pool) {
                if let Some((_, place)) = &mut held.real {
                    *place += tree.len();
                }
            }
            tree.extend(bundle.payload.commitments().copied());
        }
        made.try_into().unwrap_or_else(|made: Vec<Held>| panic!("the transaction made {} notes", made.len()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// The chain takes it
    Taken,
    /// The token's script refuses it, and its reason holds these words
    Script(&'static str),
    /// The token's script has nothing against it: what is wrong is out of a script's sight. The chain
    /// refuses it, and its reason holds these words.
    Chain(&'static str),
}

struct PrivateStep {
    name: &'static str,
    tx: Transaction,
    entries: Vec<UtxoEntry>,
    verdict: Verdict,
    /// Another transaction that spends the same private tokens, for a node to turn away while this one
    /// waits to be mined
    rival: Option<Transaction>,
}

struct PrivateStory {
    steps: Vec<PrivateStep>,
    /// What must be in the UTXO set at the end: (transaction, output index, the state it holds, its token)
    holdings: Vec<(Transaction, u32, TokenState, Hash)>,
    /// The coins that are private at the end
    private_coins: u64,
}

/// Writes the story down, step by step
struct Teller<'a> {
    rules: &'a [u8],
    private: Private,
    steps: Vec<PrivateStep>,
}

impl Teller<'_> {
    fn file(&mut self, name: &'static str, verdict: Verdict, tx: &Transaction, ins: &[In]) {
        self.steps.push(PrivateStep { name, tx: tx.clone(), entries: entries_of(ins), verdict, rival: None });
    }

    /// Writes a transaction of token `id` and files it as the next step
    fn step(
        &mut self,
        name: &'static str,
        verdict: Verdict,
        id: Hash,
        ins: Vec<In>,
        outs: Vec<Out>,
        moves: Vec<Moves>,
    ) -> (Transaction, Vec<Held>) {
        let (tx, made) = self.private.write(self.rules, id, &ins, outs, &moves, Form::List);
        self.file(name, verdict, &tx, &ins);
        (tx, made)
    }
}

/// Takes `pooled` coins off the payer's change (the last output), for a private part that takes them in
fn less(mut outs: Vec<Out>, pooled: u64) -> Vec<Out> {
    match outs.last_mut() {
        Some(Out::Coins { value, .. }) => *value -= pooled,
        _ => panic!("the payer's change comes last"),
    }
    outs
}

/// The payer's change: the last output of a transaction it paid for
fn change_of(tx: &Transaction) -> (TransactionOutpoint, UtxoEntry) {
    spendable(tx, tx.outputs.len() as u32 - 1)
}

const LAUNCH: &str = "Alice launches a million tokens";
const KEEPS_PUBLIC: &str = "Alice makes 400,000 private and keeps all her public tokens";
const NO_TOKEN_SPENT: &str = "Alice makes 400,000 private in a transaction that spends none of the token";
const LOCKS_LESS: &str = "Alice locks 100,000 and makes 400,000 private";
const SHIELD: &str = "Alice makes 400,000 tokens and 100 coins private";
const EMPTIES_RESERVE: &str = "Bob empties the reserve with no private tokens to show for it";
const TAKES_RESERVE_COINS: &str = "Bob takes the coins the reserve sits on";
const LOCKS_FOR_NOTHING: &str = "Alice locks 100,000 in a reserve and makes nothing private";
const PRIVATE_PAYMENT: &str = "Alice pays Bob 150,000 privately, the fee out of her private coins";
const TOKENS_AS_COINS: &str = "Bob spends his private tokens as coins";
const TOKENS_AS_COINS_LISTED: &str = "Bob spends his private tokens as coins, in a list";
const NO_SUCH_TOKEN: &str = "Bob moves his private tokens under a name that is no token's";
const COINS_AS_TOKENS: &str = "Bob takes the reserve's tokens public with private coins";
const BOBS_LAUNCH: &str = "Bob launches a token of his own";
const BOBS_SHIELD: &str = "Bob makes 250,000 of his own token private";
const OTHER_TOKEN: &str = "Bob takes Alice's token public with private tokens of his own";
const BOB_OUT: &str = "Bob takes 100,000 public, paid for with private coins alone";
const TAKES_MORE: &str = "Bob takes 200,000 public with 50,000 private tokens";
const SPENDS_AGAIN: &str = "Bob spends again the private tokens he took public";
const ALICE_OUT: &str = "Alice takes her 250,000 public and joins them with her 600,000";
const LAST_OUT: &str = "Bob takes his last 50,000 public, and the reserve holds nothing";

/// Writes every transaction of the story, the refused ones too, from the two coin outputs it starts with
fn private_story(rules: &[u8], mut alice: Actor, mut bob: Actor, private: Private) -> PrivateStory {
    let mut teller = Teller { rules, private, steps: Vec::new() };
    let refused_by_script = Verdict::Script("verification failed");

    // Alice launches the token: a million, all hers and all public
    let alice_all = TokenState::new(SUPPLY, alice.public);
    let ins = vec![alice.pays()];
    let (launch, id) = launch_tx(rules, ins.clone(), with_change(&ins, vec![token(alice_all, 0)], &alice));
    teller.file(LAUNCH, Verdict::Taken, &launch, &ins);
    alice.coins = change_of(&launch);
    let alice_holding = spendable(&launch, 0);

    // She cannot make private tokens out of nothing: what goes private has to leave her public holding
    let ins = vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()];
    teller.step(
        KEEPS_PUBLIC,
        refused_by_script,
        id,
        ins.clone(),
        with_change(&ins, vec![token(alice_all, 0)], &alice),
        vec![Moves::in_pool(id).pay(Who::Alice, 400_000)],
    );
    // Nor by leaving the token out of the transaction, so that none of its rules run. That one is the
    // chain's to refuse.
    let ins = vec![alice.pays()];
    teller.step(
        NO_TOKEN_SPENT,
        Verdict::Chain("without spending an output of that token"),
        id,
        ins.clone(),
        with_change(&ins, vec![], &alice),
        vec![Moves::in_pool(id).pay(Who::Alice, 400_000)],
    );
    // Nor more of them than she locks away
    let ins = vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()];
    teller.step(
        LOCKS_LESS,
        refused_by_script,
        id,
        ins.clone(),
        with_change(&ins, vec![token(TokenState::reserve(100_000, id), 0), token(TokenState::new(900_000, alice.public), 0)], &alice),
        vec![Moves::in_pool(id).pay(Who::Alice, 400_000)],
    );

    // Alice makes 400,000 tokens private, and 100 coins with them. On the public side the tokens move out
    // of her holding into a reserve, which stands for what is private.
    let (reserve_400, alice_600) = (TokenState::reserve(400_000, id), TokenState::new(600_000, alice.public));
    let pooled = 100 * COIN;
    let ins = vec![holding(&alice_holding, alice_all, Spend::Signed(alice.key)), alice.pays()];
    let (shield, made) = teller.step(
        SHIELD,
        Verdict::Taken,
        id,
        ins.clone(),
        less(with_change(&ins, vec![token(reserve_400, 0), token(alice_600, 0)], &alice), pooled),
        vec![Moves::in_pool(id).pay(Who::Alice, 400_000), Moves::in_pool(COIN_POOL).pay(Who::Alice, pooled)],
    );
    alice.coins = change_of(&shield);
    let [alice_tokens, alice_coins] = teller.private.took(&shield, made);
    let (reserve, alice_holding) = (spendable(&shield, 0), spendable(&shield, 1));

    // The reserve asks nobody for a signature, and there is nothing in it for Bob. Tokens leave it only
    // as the pool pays out,
    let ins = vec![holding(&reserve, reserve_400, Spend::Reserve), bob.pays()];
    teller.step(
        EMPTIES_RESERVE,
        refused_by_script,
        id,
        ins.clone(),
        with_change(&ins, vec![token(TokenState::reserve(0, id), 0), token(TokenState::new(400_000, bob.public), 0)], &bob),
        vec![],
    );
    // and the coins it sits on stay under it
    let ins = vec![holding(&reserve, reserve_400, Spend::Reserve), bob.pays()];
    teller.step(
        TAKES_RESERVE_COINS,
        refused_by_script,
        id,
        ins.clone(),
        with_change(&ins, vec![Out::Token { state: reserve_400, value: CARRY / 10, from_input: 0 }], &bob),
        vec![],
    );
    // Nor do tokens go into a reserve without becoming private: they would be lost there
    let ins = vec![holding(&alice_holding, alice_600, Spend::Signed(alice.key)), alice.pays()];
    teller.step(
        LOCKS_FOR_NOTHING,
        refused_by_script,
        id,
        ins.clone(),
        with_change(&ins, vec![token(TokenState::reserve(100_000, id), 0), token(TokenState::new(500_000, alice.public), 0)], &alice),
        vec![],
    );

    // Alice pays Bob 150,000 privately. The fee comes out of her private coins, so the transaction has no
    // public side at all. It names the token, and neither of the two, nor an amount.
    let payment = || {
        vec![
            Moves::in_pool(id).spend(&alice_tokens).pay(Who::Bob, 150_000).pay(Who::Alice, 250_000),
            Moves::in_pool(COIN_POOL).spend(&alice_coins).pay(Who::Bob, 40 * COIN).pay(Who::Alice, pooled - 40 * COIN - FEE),
        ]
    };
    let (rival, _) = teller.private.write(rules, id, &[], vec![], &payment(), Form::List);
    let (pay, made) = teller.step(PRIVATE_PAYMENT, Verdict::Taken, id, vec![], vec![], payment());
    teller.steps.last_mut().unwrap().rival = Some(rival);
    let [bob_tokens, alice_tokens, bob_coins, alice_coins] = teller.private.took(&pay, made);

    // Bob's private tokens are tokens. He cannot spend them as coins: not in the way a private payment
    // was written before tokens had pools, and not in a list.
    let as_coins = [Moves::in_pool(COIN_POOL).spend(&bob_tokens)];
    let (lone, _) = teller.private.write(rules, id, &[], vec![], &as_coins, Form::Lone);
    teller.file(TOKENS_AS_COINS, Verdict::Chain("anchor"), &lone, &[]);
    teller.step(TOKENS_AS_COINS_LISTED, Verdict::Chain("anchor"), id, vec![], vec![], as_coins.to_vec());
    // Nor move them under a name that is no token's, to see what a pool nobody opened makes of them
    let no_token = Hash::from_bytes([0xab; 32]);
    teller.step(
        NO_SUCH_TOKEN,
        Verdict::Chain("nothing was paid into"),
        id,
        vec![],
        vec![],
        vec![Moves::in_pool(no_token).spend(&bob_tokens).pay(Who::Bob, 150_000)],
    );
    // And private coins are no tokens. Bob's 40 coins are four billion of the coin's smallest unit, and
    // the reserve holds 400,000 tokens. He writes his coins into the token's pool and has it pay out.
    // The token's rules see a pool that pays what the reserve gives up, and agree. The chain does not:
    // the coins are no notes of that pool.
    let ins = vec![holding(&reserve, reserve_400, Spend::Reserve), bob.pays()];
    teller.step(
        COINS_AS_TOKENS,
        Verdict::Chain("anchor"),
        id,
        ins.clone(),
        with_change(&ins, vec![token(TokenState::reserve(0, id), 0), token(TokenState::new(400_000, bob.public), 0)], &bob),
        vec![Moves::in_pool(id).spend(&bob_coins).pay(Who::Bob, 40 * COIN - 400_000)],
    );

    // Bob launches a token of his own, by the same rules, and makes 250,000 of it private
    let bob_all = TokenState::new(SUPPLY, bob.public);
    let ins = vec![bob.pays()];
    let (bobs_launch, bobs) = launch_tx(rules, ins.clone(), with_change(&ins, vec![token(bob_all, 0)], &bob));
    teller.file(BOBS_LAUNCH, Verdict::Taken, &bobs_launch, &ins);
    bob.coins = change_of(&bobs_launch);
    assert_ne!(bobs, id);
    let (bobs_reserve, bobs_kept) = (TokenState::reserve(250_000, bobs), TokenState::new(750_000, bob.public));
    let ins = vec![holding(&spendable(&bobs_launch, 0), bob_all, Spend::Signed(bob.key)), bob.pays()];
    let (bobs_shield, made) = teller.step(
        BOBS_SHIELD,
        Verdict::Taken,
        bobs,
        ins.clone(),
        with_change(&ins, vec![token(bobs_reserve, 0), token(bobs_kept, 0)], &bob),
        vec![Moves::in_pool(bobs).pay(Who::Bob, 250_000)],
    );
    bob.coins = change_of(&bobs_shield);
    let [bobs_own] = teller.private.took(&bobs_shield, made);
    // They are worth nothing in Alice's token. Anyone can launch a token and hold it privately, and no
    // pool takes the notes of another.
    let ins = vec![holding(&reserve, reserve_400, Spend::Reserve), bob.pays()];
    teller.step(
        OTHER_TOKEN,
        Verdict::Chain("anchor"),
        id,
        ins.clone(),
        with_change(&ins, vec![token(TokenState::reserve(150_000, id), 0), token(TokenState::new(250_000, bob.public), 0)], &bob),
        vec![Moves::in_pool(id).spend(&bobs_own)],
    );

    // Bob takes 100,000 public. No public coin of his is in this transaction: the fee and the coins his
    // new holding sits on come out of his private coins. The reserve gives up what the pool pays out.
    let (reserve_300, bob_100) = (TokenState::reserve(300_000, id), TokenState::new(100_000, bob.public));
    let (bob_out, made) = teller.step(
        BOB_OUT,
        Verdict::Taken,
        id,
        vec![holding(&reserve, reserve_400, Spend::Reserve)],
        vec![token(reserve_300, 0), token(bob_100, 0)],
        vec![
            Moves::in_pool(id).spend(&bob_tokens).pay(Who::Bob, 50_000),
            Moves::in_pool(COIN_POOL).spend(&bob_coins).pay(Who::Bob, 40 * COIN - FEE - CARRY),
        ],
    );
    let [bob_last_tokens, bob_coins] = teller.private.took(&bob_out, made);
    let reserve = spendable(&bob_out, 0);

    // He cannot take out more than he holds privately,
    teller.step(
        TAKES_MORE,
        refused_by_script,
        id,
        vec![holding(&reserve, reserve_300, Spend::Reserve)],
        vec![token(TokenState::reserve(100_000, id), 0), token(TokenState::new(200_000, bob.public), 0)],
        vec![
            Moves::in_pool(id).spend(&bob_last_tokens),
            Moves::in_pool(COIN_POOL).spend(&bob_coins).pay(Who::Bob, bob_coins.amount - FEE - CARRY),
        ],
    );
    // nor take out again what he already took
    teller.step(
        SPENDS_AGAIN,
        Verdict::Chain("already spent"),
        id,
        vec![holding(&reserve, reserve_300, Spend::Reserve)],
        vec![token(TokenState::reserve(200_000, id), 0), token(TokenState::new(100_000, bob.public), 0)],
        vec![
            Moves::in_pool(id).spend(&bob_tokens).pay(Who::Bob, 50_000),
            Moves::in_pool(COIN_POOL).spend(&bob_coins).pay(Who::Bob, bob_coins.amount - FEE - CARRY),
        ],
    );

    // Alice takes her 250,000 public and joins them with the 600,000 she kept, in one transaction
    let (reserve_50, alice_850) = (TokenState::reserve(50_000, id), TokenState::new(850_000, alice.public));
    let ins = vec![
        holding(&reserve, reserve_300, Spend::Reserve),
        holding(&alice_holding, alice_600, Spend::Signed(alice.key)),
        alice.pays(),
    ];
    let (alice_out, made) = teller.step(
        ALICE_OUT,
        Verdict::Taken,
        id,
        ins.clone(),
        with_change(&ins, vec![token(reserve_50, 0), token(alice_850, 0)], &alice),
        vec![Moves::in_pool(id).spend(&alice_tokens)],
    );
    let []: [Held; 0] = teller.private.took(&alice_out, made);
    let reserve = spendable(&alice_out, 0);

    // Bob takes his last 50,000 public. Nothing of the token is private any more, and the reserve stays
    // behind holding nothing.
    let (reserve_0, bob_50) = (TokenState::reserve(0, id), TokenState::new(50_000, bob.public));
    let ins = vec![holding(&reserve, reserve_50, Spend::Reserve), bob.pays()];
    let (last_out, made) = teller.step(
        LAST_OUT,
        Verdict::Taken,
        id,
        ins.clone(),
        with_change(&ins, vec![token(reserve_0, 0), token(bob_50, 0)], &bob),
        vec![Moves::in_pool(id).spend(&bob_last_tokens)],
    );
    let []: [Held; 0] = teller.private.took(&last_out, made);

    PrivateStory {
        steps: teller.steps,
        holdings: vec![
            (alice_out, 1, alice_850, id),
            (bob_out, 1, bob_100, id),
            (last_out.clone(), 1, bob_50, id),
            (last_out, 0, reserve_0, id),
            (bobs_shield.clone(), 0, bobs_reserve, bobs),
            (bobs_shield, 1, bobs_kept, bobs),
        ],
        private_coins: alice_coins.amount + bob_coins.amount,
    }
}

/// A coin output for the script engine to believe in
fn engine_coins(n: u64) -> impl FnOnce(&[u8; 32]) -> (TransactionOutpoint, UtxoEntry) {
    move |public| {
        (TransactionOutpoint::new(Hash::from_u64_word(n), 0), UtxoEntry::new(1_000_000 * COIN, coin_spk(public), 0, false, None))
    }
}

/// The token's own rules, in the script engine alone
#[test]
fn private_token_in_the_script_engine() {
    let rules = pool_token_rules();
    println!("the rules of a token that can go private are a script of {} bytes", rules.len());
    // The most script work one input of an honest step takes
    let mut most = 0;

    // Whatever the plain token does, this one does: the plain token's story, taken and refused for the
    // same reasons
    let plain = story(&rules, Actor::new(1, engine_coins(1)), Actor::new(2, engine_coins(2)));
    let (mut taken, mut refused) = (0, 0);
    for step in &plain.steps {
        match (step.refused_for, run_scripts(&step.tx, &step.entries, true)) {
            (None, Ok(units)) => {
                taken += 1;
                most = most.max(units);
            }
            (Some(wanted), Err(reason)) => {
                assert!(refusal_names(&reason, wanted), "{}: refused, but for another reason: {reason}", step.name);
                refused += 1;
            }
            (None, Err(reason)) => panic!("{}: refused: {reason}", step.name),
            (Some(_), Ok(_)) => panic!("{}: taken, and it breaks the token's rules", step.name),
        }
    }
    assert_eq!((taken, refused), (7, 9));

    // The private story, told without proofs: of the private part of a transaction a script reads only
    // how much it moves
    let told = private_story(&rules, Actor::new(1, engine_coins(1)), Actor::new(2, engine_coins(2)), Private::outlined());
    let (mut taken, mut refused, mut left_to_the_chain) = (0, 0, 0);
    for step in &told.steps {
        match (step.verdict, run_scripts(&step.tx, &step.entries, true)) {
            (Verdict::Taken, Ok(units)) => {
                taken += 1;
                most = most.max(units);
                println!("taken    {}", step.name)
            }
            (Verdict::Script(wanted), Err(reason)) => {
                assert!(refusal_names(&reason, wanted), "{}: refused, but for another reason: {reason}", step.name);
                refused += 1;
                println!("refused  {} ({reason})", step.name)
            }
            (Verdict::Chain(_), Ok(_)) => {
                left_to_the_chain += 1;
                println!("no say   {} (the chain's to refuse)", step.name)
            }
            (Verdict::Taken, Err(reason)) => panic!("{}: refused: {reason}", step.name),
            (Verdict::Script(_), Ok(_)) => panic!("{}: taken, and it breaks the token's rules", step.name),
            (Verdict::Chain(_), Err(reason)) => panic!("{}: the script refuses what only the chain can judge: {reason}", step.name),
        }
    }
    assert_eq!((taken, refused, left_to_the_chain), (8, 6, 7));

    // The supply of each token at the end is its supply at the launch, with nothing of the first one private
    let mut supplies: HashMap<Hash, i64> = HashMap::new();
    for (_, _, state, token) in &told.holdings {
        *supplies.entry(*token).or_default() += state.amount;
    }
    assert_eq!(supplies.len(), 2);
    assert!(supplies.values().all(|supply| *supply == SUPPLY), "{supplies:?}");
    assert_eq!(told.private_coins, 88 * COIN);

    // Where token pools are not on, these rules do not run at all: the chain does not know the word they
    // ask the pool with
    let shield = told.steps.iter().find(|step| step.name == SHIELD).unwrap();
    let reason = run_scripts(&shield.tx, &shield.entries, false).unwrap_err();
    assert!(refusal_names(&reason, "invalid opcode"), "{reason}");

    // What a token input commits to spend on its script is the least that covers the heaviest honest step
    let needed = (0..=u16::MAX)
        .find(|budget| ComputeCommit::from(ComputeBudget(*budget)).allowed_script_units().0 >= most)
        .expect("some budget covers it");
    println!("the heaviest honest input takes {most} script units: a budget of {needed}");
    assert_eq!(needed, TOKEN_INPUT_BUDGET, "what the story's transactions commit to is not the least that covers them");

    // What the honest transactions weigh; a fee is paid by weight
    let calculator = MassCalculator::new(1, 10, STORAGE_MASS_PARAMETER);
    for step in told.steps.iter().filter(|step| step.verdict == Verdict::Taken) {
        let masses = calculator.calc_non_contextual_masses(&step.tx);
        println!("weight {:>6} (bytes x 4: {:>6})  {}", masses.compute_mass, masses.transient_mass, step.name);
    }
}

/// Every check of the rules is seen to matter: with that one check taken out, the cheats it is there to
/// stop are taken, and no others. The cheats that a script cannot see stay the chain's to refuse whatever
/// is taken out of the script.
#[test]
fn private_token_every_check_matters() {
    let stops: [(Without, &[&str]); 9] = [
        (Without::Nothing, &[]),
        (Without::OwnerSignature, &["Bob signs for Alice's tokens"]),
        (Without::ForSale, &["Bob buys tokens that are not for sale"]),
        (Without::Price, &["Bob takes the offer for less than the price"]),
        (Without::Payee, &["Bob takes the offer and pays himself"]),
        (Without::PositiveAmounts, &["Alice balances a bigger holding with a negative one"]),
        (Without::EqualTotals, &["Alice sends out more than she holds", "Bob pays the price and takes more than was offered"]),
        (Without::ReserveMatchesPool, &[KEEPS_PUBLIC, LOCKS_LESS, EMPTIES_RESERVE, LOCKS_FOR_NOTHING, TAKES_MORE]),
        (Without::ReserveCoins, &[TAKES_RESERVE_COINS]),
    ];
    for (without, gets_through) in stops {
        let rules = pool_token_rules_without(without);
        let mut cheats_taken = Vec::new();
        let plain = story(&rules, Actor::new(1, engine_coins(1)), Actor::new(2, engine_coins(2)));
        for step in &plain.steps {
            match (step.refused_for, run_scripts(&step.tx, &step.entries, true)) {
                (None, Err(reason)) => panic!("without {without:?}, {}: refused: {reason}", step.name),
                (Some(_), Ok(_)) => cheats_taken.push(step.name),
                _ => {}
            }
        }
        let told = private_story(&rules, Actor::new(1, engine_coins(1)), Actor::new(2, engine_coins(2)), Private::outlined());
        for step in &told.steps {
            match (step.verdict, run_scripts(&step.tx, &step.entries, true)) {
                (Verdict::Taken | Verdict::Chain(_), Err(reason)) => panic!("without {without:?}, {}: refused: {reason}", step.name),
                (Verdict::Script(_), Ok(_)) => cheats_taken.push(step.name),
                _ => {}
            }
        }
        assert_eq!(cheats_taken, gets_through, "without {without:?}");
        println!("without {without:?}: {} cheat(s) get through: {cheats_taken:?}", cheats_taken.len());
    }
}

/// The ids of the transactions the chain accepted since the block `since`
async fn accepted_since(client: &GrpcClient, since: Hash) -> HashSet<TransactionId> {
    let chain = client.get_virtual_chain_from_block(since, true, None).await.unwrap();
    chain.accepted_transaction_ids.into_iter().flat_map(|block| block.accepted_transaction_ids).collect()
}

/// The story through a node and real blocks, every proof a real one. An honest transaction goes in at the
/// node's door or, every second one, straight into a block, and the chain has to accept it either way. A
/// cheat is tried both ways: the door has to refuse it for the reason named, and mined into a block it has
/// to change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn private_token_through_a_node() {
    let Stage { mut node, client, prefix, alice, bob, miner_address } = Stage::set().await;
    let since = client.get_block_dag_info().await.unwrap().pruning_point_hash;

    let rules = pool_token_rules();
    let told = private_story(&rules, alice, bob, Private::real());

    let mut honest = 0;
    for step in &told.steps {
        match step.verdict {
            Verdict::Taken => {
                honest += 1;
                let at_the_door = honest % 2 == 1;
                if at_the_door {
                    if let Err(reason) = client.submit_transaction((&step.tx).into(), false).await {
                        panic!("{}: refused: {reason}", step.name)
                    }
                    // While it waits to be mined, a second spend of the same private tokens is turned away
                    if let Some(rival) = &step.rival {
                        assert_ne!(rival.id(), step.tx.id());
                        let reason = client.submit_transaction(rival.into(), false).await.unwrap_err().to_string();
                        assert!(
                            refusal_names(&reason, "in the mempool"),
                            "{}: the rival was refused for another reason: {reason}",
                            step.name
                        );
                        println!("refused  a second spend of the same private tokens, while the first waits ({reason})");
                    }
                    mine(&client, &miner_address).await;
                } else {
                    assert!(mine_holding(&client, &miner_address, &step.tx, &step.entries).await, "{}: block refused", step.name);
                }
                // The next block is the one that accepts it
                mine(&client, &miner_address).await;
                let id = step.tx.id();
                wait_for(
                    50,
                    200,
                    || async { accepted_since(&client, since).await.contains(&id) },
                    "the chain did not accept an honest step",
                )
                .await;
                println!(
                    "taken    {} ({})",
                    step.name,
                    if at_the_door { "at the door, then mined" } else { "mined straight into a block" }
                );
            }
            Verdict::Script(wanted) | Verdict::Chain(wanted) => {
                match client.submit_transaction((&step.tx).into(), false).await {
                    Ok(_) => panic!("{}: taken, and it breaks the rules", step.name),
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
    mine(&client, &miner_address).await;

    // The chain accepted every honest step and no cheat, though each cheat sat in a block a miner handed in
    let accepted = accepted_since(&client, since).await;
    for step in &told.steps {
        assert_eq!(accepted.contains(&step.tx.id()), step.verdict == Verdict::Taken, "{}", step.name);
    }
    // And no output of a cheat exists
    for step in told.steps.iter().filter(|step| step.verdict != Verdict::Taken) {
        for (index, output) in step.tx.outputs.iter().enumerate() {
            let outpoint = TransactionOutpoint::new(step.tx.id(), index as u32);
            let there = outputs_at(&client, &output.script_public_key, prefix).await;
            assert!(there.iter().all(|(o, _)| *o != outpoint), "{}: output {index} exists", step.name);
        }
    }

    // What the node holds at the end. Each holding and each reserve is where the story left it, the node
    // names its token on it, and each token's supply is what it was at its launch.
    let mut supplies: HashMap<Hash, i64> = HashMap::new();
    for (tx, index, state, token) in &told.holdings {
        let at = outputs_at(&client, &holding_spk(state, &rules), prefix).await;
        let outpoint = TransactionOutpoint::new(tx.id(), *index);
        let (_, entry) = at.iter().find(|(o, _)| *o == outpoint).expect("a holding of the story is in the UTXO set");
        assert_eq!(entry.covenant_id, Some(*token), "the node names the token on the holding");
        *supplies.entry(*token).or_default() += state.amount;
    }
    assert!(supplies.len() == 2 && supplies.values().all(|supply| *supply == SUPPLY), "{supplies:?}");
    // The coin's pool holds the coins the two still hold privately, and not one unit of a token
    assert_eq!(client.get_shielded_frontier(None).await.unwrap().pool_balance, told.private_coins);

    client.disconnect().await.unwrap();
    node.shutdown();
}

/// A node that joins late downloads the UTXO set of the pruning point and no history. The pool of a token
/// lives in that set: its head, the pointer to it, the roots it has had. So the late node takes a move
/// out of a pool it never saw anything go into, mines it, and the first node agrees.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn private_tokens_survive_pruning_sync() {
    kaspa_core::log::try_init_logger("INFO");
    // A network that prunes after a few hundred blocks
    let params_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/params/seqcommit_sync_test_params.json");
    let overrides: OverrideParams = serde_json::from_str(&std::fs::read_to_string(&params_path).unwrap()).unwrap();
    let params = SIMNET_PARAMS.override_params(overrides);
    let args = Args { override_params_file: Some(params_path.to_string_lossy().to_string()), ..daemons::args() };

    let mut kaspad1 = Daemon::new_random_with_args(args.clone(), 10);
    let client1 = kaspad1.start().await;
    let prefix: kaspa_addresses::Prefix = kaspad1.network.into();
    let blank_address = Address::new(prefix, Version::PubKey, &[0; 32]);

    // Alice mines a block for coins and waits until she may spend them
    let none_yet =
        |public: &[u8; 32]| (TransactionOutpoint::new(Hash::default(), 0), UtxoEntry::new(0, coin_spk(public), 0, false, None));
    let mut alice = Actor::new(1, none_yet);
    let alice_address = Address::new(prefix, Version::PubKey, &alice.public);
    daemons::mine(&client1, &[], &alice_address, 1).await;
    daemons::mine(&client1, &[], &blank_address, params.coinbase_maturity() + 3).await;
    alice.coins = fetch_spendable_utxos(&client1, alice_address, params.coinbase_maturity()).await.remove(0);

    // On the first node, alone: she launches the token and makes 400,000 of it private, with 100 coins
    let rules = pool_token_rules();
    let mut private = Private::real();
    let all = TokenState::new(SUPPLY, alice.public);
    let ins = vec![alice.pays()];
    let (launch, id) = launch_tx(&rules, ins.clone(), with_change(&ins, vec![token(all, 0)], &alice));
    client1.submit_transaction((&launch).into(), false).await.unwrap();
    daemons::mine(&client1, &[], &blank_address, 2).await;
    alice.coins = change_of(&launch);

    let (reserve_400, kept) = (TokenState::reserve(400_000, id), TokenState::new(600_000, alice.public));
    let pooled = 100 * COIN;
    let ins = vec![holding(&spendable(&launch, 0), all, Spend::Signed(alice.key)), alice.pays()];
    let outs = less(with_change(&ins, vec![token(reserve_400, 0), token(kept, 0)], &alice), pooled);
    let moves = [Moves::in_pool(id).pay(Who::Alice, 400_000), Moves::in_pool(COIN_POOL).pay(Who::Alice, pooled)];
    let (shield, made) = private.write(&rules, id, &ins, outs, &moves, Form::List);
    client1.submit_transaction((&shield).into(), false).await.unwrap();
    daemons::mine(&client1, &[], &blank_address, 2).await;
    let [tokens, coins] = private.took(&shield, made);
    let reserve = spendable(&shield, 0);

    // The move out is written now and held back: 100,000 tokens to a public holding, the fee and the
    // coins under that holding out of her private coins
    let (reserve_300, out) = (TokenState::reserve(300_000, id), TokenState::new(100_000, alice.public));
    let moves = [
        Moves::in_pool(id).spend(&tokens).pay(Who::Alice, 300_000),
        Moves::in_pool(COIN_POOL).spend(&coins).pay(Who::Alice, pooled - FEE - CARRY),
    ];
    let ins = [holding(&reserve, reserve_400, Spend::Reserve)];
    let (unshield, _) = private.write(&rules, id, &ins, vec![token(reserve_300, 0), token(out, 0)], &moves, Form::List);

    // ...while what it spends is buried far below the pruning point
    daemons::mine(&client1, &[], &blank_address, params.pruning_depth() + 2 * params.finality_depth() + 50).await;
    let pruning_point = client1.get_block_dag_info().await.unwrap().pruning_point_hash;
    assert_ne!(pruning_point, SIMNET_GENESIS.hash, "the pruning point did not move");

    // A second node joins now
    let mut kaspad2 = Daemon::new_random_with_args(args, 10);
    let client2 = kaspad2.start().await;
    daemons::connect(&client2, &kaspad1).await;
    let target = client1.get_block_dag_info().await.unwrap().sink;
    wait_for(100, 200, || async { client2.get_block_dag_info().await.unwrap().sink == target }, "the second node did not sync").await;
    assert_eq!(client2.get_block_dag_info().await.unwrap().pruning_point_hash, pruning_point);

    // It never saw the tokens go private. It takes the move out all the same and mines it, and the first
    // node accepts those blocks: the two agree on the token's pool, which is part of the UTXO commitment
    // in every header.
    client2.submit_transaction((&unshield).into(), false).await.unwrap();
    daemons::mine(&client2, &[&client1], &blank_address, 2).await;
    let (landed, left) = (TransactionOutpoint::new(unshield.id(), 1), TransactionOutpoint::new(unshield.id(), 0));
    for client in [&client1, &client2] {
        wait_for(
            50,
            100,
            || async {
                let public = outputs_at(client, &holding_spk(&out, &rules), prefix).await;
                let reserve = outputs_at(client, &holding_spk(&reserve_300, &rules), prefix).await;
                public.iter().any(|(outpoint, entry)| *outpoint == landed && entry.covenant_id == Some(id))
                    && reserve.iter().any(|(outpoint, entry)| *outpoint == left && entry.covenant_id == Some(id))
            },
            "the tokens taken public did not arrive",
        )
        .await;
        // The private tokens are spent: neither node takes the move again
        assert!(client.submit_transaction((&unshield).into(), false).await.is_err());
    }
    // And on the coin's pool, which paid for it
    let (pool1, pool2) = (client1.get_shielded_frontier(None).await.unwrap(), client2.get_shielded_frontier(None).await.unwrap());
    assert_eq!(pool1.pool_balance, pooled - FEE - CARRY);
    assert_eq!((pool1.pool_balance, &pool1.frontier), (pool2.pool_balance, &pool2.frontier));

    client1.disconnect().await.unwrap();
    client2.disconnect().await.unwrap();
    kaspad1.shutdown();
    kaspad2.shutdown();
}
