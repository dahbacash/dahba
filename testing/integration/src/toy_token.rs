//! A toy token, written in the script the chain already runs. Nothing here is a rule of the chain: it is a
//! script anyone could publish, and the tests beside it show that the chain keeps it honest.
//!
//! How it works:
//!
//! - **The token is a covenant id.** The chain tracks which outputs descend from the launch transaction
//!   (`TransactionOutput::covenant`), and nobody can put that id on an output except by spending one that
//!   carries it. The id commits to the launch outputs, so the first supply is fixed with it.
//! - **A holding is one output.** Its script is `<amount> <price> <owner> <the rules>`, behind a script hash.
//!   Amount and price are 8 bytes each, the owner is a 32-byte Schnorr key. Price 0 means not for sale.
//! - **The rules, run by every token input of a transaction:**
//!   1. *Who may spend.* Either the owner signs, or (price above 0) the output at this input's own position
//!      pays the owner at least the price in coins.
//!   2. *Nothing is made or lost.* The token inputs of the transaction (one or two) and its token outputs
//!      (one or two) hold the same total, every output holds more than zero, and every output is again
//!      `<amount> <price> <owner> <the same rules>`.
//!
//! The spender hands the script what it cannot see by itself (the states of the outputs and of the other
//! token input); the script rebuilds each script hash from them and compares with the transaction.
//!
//! **A token that can go private** ([`pool_token_rules`]) is the same token with one more idea. The chain
//! keeps a private pool for every token, named by the token's id, and tells a script how much of the token
//! a transaction moves into or out of that pool (`OpCovPoolBalance`). What the chain does not know is what
//! a public holding is; that is the script's part:
//!
//! - **A reserve** is a holding whose owner is the token itself (the owner field holds the token's id). It
//!   stands for the tokens that are private right now. Anyone may spend a reserve, no signature asked,
//!   because the rules below leave nothing to take.
//! - **The reserves move with the pool.** What the reserves of a transaction hold going in, less what they
//!   hold going out, is exactly what the transaction takes out of the pool. Making tokens private moves
//!   them from a holding into a reserve; taking them public moves them back out, and only the owner of
//!   private tokens can make the pool pay.
//! - **The coins a reserve sits on stay with the reserves.** A reserve may be left holding no tokens, but
//!   never fewer coins.
//!
//! So at any time the reserves hold what the pool holds, and the public holdings and the reserves together
//! are the supply.

use kaspa_consensus_core::{
    constants::TX_VERSION_TOCCATA,
    hashing::{covenant_id::covenant_id, sighash_type::SIG_HASH_ALL},
    mass::ComputeBudget,
    sign::sign_input,
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{
        CovenantBinding, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionInput, TransactionOutpoint, TransactionOutput,
        UtxoEntry,
    },
};
use kaspa_hashes::Hash;
use kaspa_txscript::{
    opcodes::codes::*,
    pay_to_script_hash_script,
    script_builder::{ScriptBuilder, ScriptBuilderResult},
};

/// What a v1 input commits to spend on its script: a signature check is 10 units, a unit is 10,000 script units
pub const COIN_INPUT_BUDGET: u16 = 10;
/// A token input: one signature check. The rest of what its script does, by the plain rules or by those of
/// a token that can go private, fits in the script work every input is given for free (the tests measure it).
pub const TOKEN_INPUT_BUDGET: u16 = 10;

/// What one token output holds
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenState {
    pub amount: i64,
    /// Coins (in the smallest unit) the owner asks for the whole holding; 0 = not for sale
    pub price: i64,
    /// The owner's Schnorr public key
    pub owner: [u8; 32],
}

impl TokenState {
    pub fn new(amount: i64, owner: [u8; 32]) -> Self {
        Self { amount, price: 0, owner }
    }

    pub fn for_sale(self, price: i64) -> Self {
        Self { price, ..self }
    }

    /// A reserve of token `id`: a holding whose owner is the token itself
    pub fn reserve(amount: i64, id: Hash) -> Self {
        Self::new(amount, id.as_bytes())
    }
}

/// The rules with one of their checks taken out. Only the tests use anything but `Nothing`: a check that can
/// be taken out without a cheat getting through is a check nobody has seen work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Without {
    Nothing,
    /// The owner's signature
    OwnerSignature,
    /// "A holding with price 0 is not for sale"
    ForSale,
    /// "The buyer pays at least the price"
    Price,
    /// "The price is paid to the owner"
    Payee,
    /// "Every token output holds more than zero"
    PositiveAmounts,
    /// "What goes out is what came in"
    EqualTotals,
    /// "The reserves move by what the transaction moves out of the token's pool" (a token that can go private)
    ReserveMatchesPool,
    /// "The coins the reserves sit on do not go down" (a token that can go private)
    ReserveCoins,
}

/// A number as the script's `OpNum2Bin` writes it into 8 bytes: little endian, the sign in the top bit
fn num8(value: i64) -> [u8; 8] {
    let mut bytes = value.unsigned_abs().to_le_bytes();
    if value < 0 {
        bytes[7] |= 0x80;
    }
    bytes
}

const P2SH_PREFIX: [u8; 4] = [0, 0, OpBlake2b, OpData32];
const P2SH_SUFFIX: [u8; 1] = [OpEqual];
const P2PK_PREFIX: [u8; 3] = [0, 0, OpData32];
const P2PK_SUFFIX: [u8; 1] = [OpCheckSig];

/// Pushes the covenant id of the output this input spends (zeros when it carries none)
fn own_id(b: &mut ScriptBuilder) -> ScriptBuilderResult<()> {
    b.add_op(OpTxInputIndex)?.add_op(OpInputCovenantId)?;
    Ok(())
}

/// Pushes the rules themselves: the last `rules_len` bytes of this input's signature script, which ends with
/// the script being run
fn own_rules(b: &mut ScriptBuilder, rules_len: i64) -> ScriptBuilderResult<()> {
    b.add_op(OpTxInputIndex)?
        .add_op(OpTxInputIndex)?
        .add_op(OpTxInputScriptSigLen)?
        .add_op(OpDup)?
        .add_i64(rules_len)?
        .add_op(OpSub)?
        .add_op(OpSwap)?
        .add_op(OpTxInputScriptSigSubstr)?;
    Ok(())
}

/// `[amount, price, owner]` -> `[the script public key of a holding in that state]`
fn state_to_spk(b: &mut ScriptBuilder, rules_len: i64) -> ScriptBuilderResult<()> {
    // The owner is exactly 32 bytes, so the state can only ever be three plain pushes
    b.add_op(OpSize)?.add_i64(32)?.add_op(OpEqualVerify)?;
    b.add_data(&[OpData32])?.add_op(OpSwap)?.add_op(OpCat)?;
    // The price is not negative
    b.add_op(OpSwap)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?.add_op(OpVerify)?;
    b.add_i64(8)?.add_op(OpNum2Bin)?.add_data(&[OpData8])?.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?;
    b.add_i64(8)?.add_op(OpNum2Bin)?.add_data(&[OpData8])?.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?.add_op(OpCat)?;
    own_rules(b, rules_len)?;
    b.add_op(OpCat)?.add_op(OpBlake2b)?;
    b.add_data(&P2SH_PREFIX)?.add_op(OpSwap)?.add_op(OpCat)?.add_data(&P2SH_SUFFIX)?.add_op(OpCat)?;
    Ok(())
}

/// A check, or what leaves the stack the same without checking
fn check(without: Without, taken_out: Without, check: u8, instead: u8) -> u8 {
    if without == taken_out { instead } else { check }
}

/// `[signature, when the owner spends] [amount price owner] [flag]` -> `[amount price owner]`: the owner
/// signs (flag 1), or the holding is for sale and the buyer pays (flag 0)
fn who_may_spend(b: &mut ScriptBuilder, without: Without) -> ScriptBuilderResult<()> {
    b.add_op(OpIf)?;
    {
        // The owner signs
        b.add_op(OpDup)?.add_i64(4)?.add_op(OpRoll)?.add_op(OpSwap)?.add_op(check(
            without,
            Without::OwnerSignature,
            OpCheckSigVerify,
            Op2Drop,
        ))?;
    }
    b.add_op(OpElse)?;
    {
        // Or the holding is for sale and the output at this input's position pays the owner the price
        b.add_op(OpOver)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThan)?.add_op(check(
            without,
            Without::ForSale,
            OpVerify,
            OpDrop,
        ))?;
        b.add_op(OpTxInputIndex)?.add_op(OpTxOutputAmount)?.add_op(OpSwap)?.add_op(OpGreaterThanOrEqual)?;
        b.add_op(check(without, Without::Price, OpVerify, OpDrop))?;
        b.add_op(OpDup)?.add_data(&P2PK_PREFIX)?.add_op(OpSwap)?.add_op(OpCat)?.add_data(&P2PK_SUFFIX)?.add_op(OpCat)?;
        b.add_op(OpTxInputIndex)?.add_op(OpTxOutputSpk)?.add_op(check(without, Without::Payee, OpEqualVerify, Op2Drop))?;
    }
    b.add_op(OpEndIf)?;
    Ok(())
}

fn rules_with_len(rules_len: i64, without: Without) -> ScriptBuilderResult<Vec<u8>> {
    let mut b = ScriptBuilder::new();
    let check = |taken_out: Without, checked: u8, instead: u8| check(without, taken_out, checked, instead);
    // Stack: [output 2: amount price owner] [output 1: amount price owner] [other input: amount price owner]
    //        [signature, when the owner spends] [flag] [own amount] [own price] [own owner]

    // 1. Who may spend
    b.add_i64(3)?.add_op(OpRoll)?;
    who_may_spend(&mut b, without)?;
    b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpToAltStack)?;

    // 2a. What comes in: this input, and the other token input when there is one
    own_id(&mut b)?;
    b.add_op(OpCovInputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?.add_i64(2)?.add_op(OpPick)?.add_op(OpToAltStack)?;
        state_to_spk(&mut b, rules_len)?;
        // The other input's position: the two positions added, less this one
        own_id(&mut b)?;
        b.add_i64(0)?.add_op(OpCovInputIdx)?;
        own_id(&mut b)?;
        b.add_i64(1)?.add_op(OpCovInputIdx)?;
        b.add_op(OpAdd)?.add_op(OpTxInputIndex)?.add_op(OpSub)?;
        b.add_op(OpTxInputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpFromAltStack)?.add_op(OpFromAltStack)?.add_op(OpAdd)?;
    }
    b.add_op(OpElse)?;
    {
        b.add_i64(1)?.add_op(OpEqualVerify)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpFromAltStack)?;
    }
    b.add_op(OpEndIf)?;
    b.add_op(OpToAltStack)?;

    // 2b. What goes out: one token output, or two
    b.add_i64(2)?.add_op(OpPick)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThan)?;
    b.add_op(check(Without::PositiveAmounts, OpVerify, OpDrop))?.add_op(OpToAltStack)?;
    state_to_spk(&mut b, rules_len)?;
    own_id(&mut b)?;
    b.add_i64(0)?.add_op(OpCovOutputIdx)?.add_op(OpTxOutputSpk)?.add_op(OpEqualVerify)?;
    own_id(&mut b)?;
    b.add_op(OpCovOutputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?;
        b.add_i64(2)?.add_op(OpPick)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThan)?;
        b.add_op(check(Without::PositiveAmounts, OpVerify, OpDrop))?.add_op(OpToAltStack)?;
        state_to_spk(&mut b, rules_len)?;
        own_id(&mut b)?;
        b.add_i64(1)?.add_op(OpCovOutputIdx)?.add_op(OpTxOutputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpFromAltStack)?.add_op(OpFromAltStack)?.add_op(OpAdd)?;
    }
    b.add_op(OpElse)?;
    {
        b.add_i64(1)?.add_op(OpEqualVerify)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpFromAltStack)?;
    }
    b.add_op(OpEndIf)?;

    // 2c. In equals out
    b.add_op(OpFromAltStack)?;
    if without == Without::EqualTotals {
        b.add_op(Op2Drop)?.add_op(OpTrue)?;
    } else {
        b.add_op(OpNumEqual)?;
    }
    Ok(b.drain())
}

/// The token's rules. They name their own length (to read themselves out of the signature script), which
/// takes the same three bytes for any length from 128 to 32,767.
pub fn token_rules() -> Vec<u8> {
    token_rules_without(Without::Nothing)
}

pub fn token_rules_without(without: Without) -> Vec<u8> {
    let draft = rules_with_len(1000, without).expect("the rules build");
    let rules = rules_with_len(draft.len() as i64, without).expect("the rules build");
    assert_eq!(rules.len(), draft.len());
    assert!((128..=32_767).contains(&rules.len()));
    rules
}

/// `[amount price owner coins]` -> `[amount price owner]`, and the three running totals on the other stack
/// (all tokens, tokens in reserves, coins under reserves; each what came in less what goes out) moved by
/// this holding, which sits on `coins`. A reserve is a holding whose owner is the token itself.
fn tally(b: &mut ScriptBuilder, comes_in: bool) -> ScriptBuilderResult<()> {
    // `[total, part]` -> `[total + part]` for what comes in, `[total - part]` for what goes out
    let onto_total = |b: &mut ScriptBuilder| b.add_op(if comes_in { OpAdd } else { OpSub }).map(|_| ());
    // The same with the total on top: `[part, total]`
    let under_total = |b: &mut ScriptBuilder| {
        if !comes_in {
            b.add_op(OpSwap)?;
        }
        onto_total(b)
    };
    b.add_op(OpOver)?;
    own_id(b)?;
    b.add_op(OpEqual)?; // 1 for a reserve, 0 for any other holding
    b.add_op(OpTuck)?.add_op(OpMul)?.add_op(OpFromAltStack)?;
    under_total(b)?; // coins under reserves
    b.add_op(OpSwap)?.add_i64(4)?.add_op(OpPick)?.add_op(OpMul)?.add_op(OpFromAltStack)?;
    under_total(b)?; // tokens in reserves
    b.add_op(OpFromAltStack)?.add_i64(5)?.add_op(OpPick)?;
    onto_total(b)?; // all tokens
    b.add_op(OpToAltStack)?.add_op(OpToAltStack)?.add_op(OpToAltStack)?;
    Ok(())
}

fn pool_rules_with_len(rules_len: i64, without: Without) -> ScriptBuilderResult<Vec<u8>> {
    let mut b = ScriptBuilder::new();
    let check = |taken_out: Without, checked: u8, instead: u8| check(without, taken_out, checked, instead);
    // The stack is that of the plain rules. On the other stack, three running totals start at nothing:
    // all tokens, tokens in reserves, coins under reserves.
    for _ in 0..3 {
        b.add_i64(0)?.add_op(OpToAltStack)?;
    }

    // 1. Who may spend. Anyone, if this is a reserve: what follows leaves nothing to take from one.
    b.add_i64(3)?.add_op(OpRoll)?;
    b.add_op(OpOver)?;
    own_id(&mut b)?;
    b.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    b.add_op(OpDrop)?;
    b.add_op(OpElse)?;
    who_may_spend(&mut b, without)?;
    b.add_op(OpEndIf)?;
    b.add_op(OpTxInputIndex)?.add_op(OpTxInputAmount)?;
    tally(&mut b, true)?;
    b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;

    // 2a. What comes in besides: the other token input, when there is one
    own_id(&mut b)?;
    b.add_op(OpCovInputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?.add_op(Op3Dup)?;
        state_to_spk(&mut b, rules_len)?;
        // The other input's position: the two positions added, less this one
        own_id(&mut b)?;
        b.add_i64(0)?.add_op(OpCovInputIdx)?;
        own_id(&mut b)?;
        b.add_i64(1)?.add_op(OpCovInputIdx)?;
        b.add_op(OpAdd)?.add_op(OpTxInputIndex)?.add_op(OpSub)?;
        b.add_op(OpTuck)?.add_op(OpTxInputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpTxInputAmount)?;
        tally(&mut b, true)?;
    }
    b.add_op(OpElse)?;
    b.add_i64(1)?.add_op(OpEqualVerify)?;
    b.add_op(OpEndIf)?;
    b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;

    // 2b. What goes out: one token output, or two. None holds less than nothing; a reserve may hold nothing.
    let goes_out = |b: &mut ScriptBuilder, nth: i64| -> ScriptBuilderResult<()> {
        b.add_i64(2)?.add_op(OpPick)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?;
        b.add_op(check(Without::PositiveAmounts, OpVerify, OpDrop))?;
        b.add_op(Op3Dup)?;
        state_to_spk(b, rules_len)?;
        own_id(b)?;
        b.add_i64(nth)?.add_op(OpCovOutputIdx)?;
        b.add_op(OpTuck)?.add_op(OpTxOutputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpTxOutputAmount)?;
        tally(b, false)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;
        Ok(())
    };
    goes_out(&mut b, 0)?;
    own_id(&mut b)?;
    b.add_op(OpCovOutputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?;
        goes_out(&mut b, 1)?;
    }
    b.add_op(OpElse)?;
    {
        b.add_i64(1)?.add_op(OpEqualVerify)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;
    }
    b.add_op(OpEndIf)?;

    // 2c. No coins left the reserves,
    b.add_op(OpFromAltStack)?.add_i64(0)?.add_op(OpLessThanOrEqual)?;
    b.add_op(check(Without::ReserveCoins, OpVerify, OpDrop))?;
    // the reserves gave up exactly what this transaction takes out of the token's pool,
    b.add_op(OpFromAltStack)?;
    own_id(&mut b)?;
    b.add_op(OpCovPoolBalance)?;
    b.add_op(check(Without::ReserveMatchesPool, OpNumEqualVerify, Op2Drop))?;
    // and in equals out
    b.add_op(OpFromAltStack)?;
    if without == Without::EqualTotals {
        b.add_op(OpDrop)?.add_op(OpTrue)?;
    } else {
        b.add_i64(0)?.add_op(OpNumEqual)?;
    }
    Ok(b.drain())
}

/// The rules of a token that can go private: those of [`token_rules`], and the reserve that keeps the
/// public side in step with the token's private pool. They run only on a chain where token pools are on.
pub fn pool_token_rules() -> Vec<u8> {
    pool_token_rules_without(Without::Nothing)
}

pub fn pool_token_rules_without(without: Without) -> Vec<u8> {
    let draft = pool_rules_with_len(1000, without).expect("the rules build");
    let rules = pool_rules_with_len(draft.len() as i64, without).expect("the rules build");
    assert_eq!(rules.len(), draft.len());
    assert!((128..=32_767).contains(&rules.len()));
    rules
}

/// The whole script of one holding: its state, then the rules
pub fn holding_script(state: &TokenState, rules: &[u8]) -> Vec<u8> {
    let mut b = ScriptBuilder::new();
    b.add_data(&num8(state.amount)).unwrap().add_data(&num8(state.price)).unwrap().add_data(&state.owner).unwrap();
    let mut script = b.drain();
    assert_eq!(script.len(), 51);
    script.extend_from_slice(rules);
    script
}

pub fn holding_spk(state: &TokenState, rules: &[u8]) -> ScriptPublicKey {
    pay_to_script_hash_script(&holding_script(state, rules))
}

/// The script public key of an ordinary public address
pub fn coin_spk(owner: &[u8; 32]) -> ScriptPublicKey {
    let mut b = ScriptBuilder::new();
    b.add_data(owner).unwrap().add_op(OpCheckSig).unwrap();
    ScriptPublicKey::new(0, b.drain().into())
}

/// How a token input is opened
#[derive(Clone, Copy)]
pub enum Spend {
    /// With this secret key (the rules want the owner's)
    Signed([u8; 32]),
    /// By paying the owner the price
    Bought,
    /// By nobody in particular: a reserve asks no one
    Reserve,
}

#[derive(Clone)]
pub enum In {
    Token { outpoint: TransactionOutpoint, entry: UtxoEntry, state: TokenState, spend: Spend },
    Coins { outpoint: TransactionOutpoint, entry: UtxoEntry, key: [u8; 32] },
}

#[derive(Clone)]
pub enum Out {
    /// A token output; `from_input` is the token input it names as its origin
    Token {
        state: TokenState,
        value: u64,
        from_input: u16,
    },
    Coins {
        spk: ScriptPublicKey,
        value: u64,
    },
}

/// The id a token gets when `outputs` of a transaction spending `first_input` launch it
pub fn launch_id(first_input: TransactionOutpoint, outputs: &[(u32, TransactionOutput)]) -> Hash {
    covenant_id(first_input, outputs.iter().map(|(i, o)| (*i, o)))
}

/// The transaction that launches a token: every `Out::Token` is a first holding, bound to input 0
pub fn launch_tx(rules: &[u8], coins: Vec<In>, outs: Vec<Out>) -> (Transaction, Hash) {
    let first_outpoint = match &coins[0] {
        In::Coins { outpoint, .. } => *outpoint,
        In::Token { .. } => panic!("a launch spends coins"),
    };
    let plain: Vec<TransactionOutput> = outs.iter().map(|o| plain_output(o, rules)).collect();
    let launched: Vec<(u32, TransactionOutput)> =
        outs.iter().enumerate().filter(|(_, o)| matches!(o, Out::Token { .. })).map(|(i, _)| (i as u32, plain[i].clone())).collect();
    let id = launch_id(first_outpoint, &launched);
    (build_tx(rules, id, coins, outs), id)
}

fn plain_output(out: &Out, rules: &[u8]) -> TransactionOutput {
    match out {
        Out::Token { state, value, .. } => TransactionOutput::new(*value, holding_spk(state, rules)),
        Out::Coins { spk, value } => TransactionOutput::new(*value, spk.clone()),
    }
}

/// Builds and signs a transaction of token `id`. It writes what it is asked to: a transaction that breaks
/// the token's rules is built all the same, and it is the chain that refuses it.
pub fn build_tx(rules: &[u8], id: Hash, ins: Vec<In>, outs: Vec<Out>) -> Transaction {
    build_tx_with(rules, id, ins, outs, |_| {})
}

/// [`build_tx`] for a transaction with a private part. `seal` is handed the transaction once its inputs and
/// outputs are final and writes the private part into it; the public inputs are signed after that, since
/// the signatures of each side cover the other.
pub fn build_tx_with(rules: &[u8], id: Hash, ins: Vec<In>, outs: Vec<Out>, seal: impl FnOnce(&mut Transaction)) -> Transaction {
    let outputs: Vec<TransactionOutput> = outs
        .iter()
        .map(|o| {
            let mut output = plain_output(o, rules);
            if let Out::Token { from_input, .. } = o {
                output.covenant = Some(CovenantBinding { authorizing_input: *from_input, covenant_id: id });
            }
            output
        })
        .collect();
    let inputs: Vec<TransactionInput> = ins
        .iter()
        .map(|i| match i {
            In::Token { outpoint, .. } => {
                TransactionInput::new_with_mass(*outpoint, vec![], 0, ComputeBudget(TOKEN_INPUT_BUDGET).into())
            }
            In::Coins { outpoint, .. } => {
                TransactionInput::new_with_mass(*outpoint, vec![], 0, ComputeBudget(COIN_INPUT_BUDGET).into())
            }
        })
        .collect();
    let mut tx = Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
    seal(&mut tx);

    let entries: Vec<UtxoEntry> = ins
        .iter()
        .map(|i| match i {
            In::Token { entry, .. } | In::Coins { entry, .. } => entry.clone(),
        })
        .collect();
    let out_states: Vec<TokenState> = outs
        .iter()
        .filter_map(|o| match o {
            Out::Token { state, .. } => Some(*state),
            Out::Coins { .. } => None,
        })
        .collect();
    let token_ins: Vec<(usize, TokenState)> = ins
        .iter()
        .enumerate()
        .filter_map(|(i, input)| match input {
            In::Token { state, .. } => Some((i, *state)),
            In::Coins { .. } => None,
        })
        .collect();

    // A signature covers the outputs and what is spent, not the signature scripts, so sign first
    let signature_scripts: Vec<Vec<u8>> = {
        let populated = PopulatedTransaction::new(&tx, entries.clone());
        ins.iter()
            .enumerate()
            .map(|(i, input)| match input {
                In::Coins { key, .. } => sign_input(&populated, i, key, SIG_HASH_ALL),
                In::Token { state, spend, .. } => {
                    let other = token_ins.iter().find(|(j, _)| *j != i).map(|(_, s)| *s);
                    let nobody = TokenState::new(0, [0u8; 32]);
                    let mut b = ScriptBuilder::new();
                    for state in
                        [out_states.get(1).unwrap_or(&nobody), out_states.first().unwrap_or(&nobody), &other.unwrap_or(nobody)]
                    {
                        b.add_i64(state.amount).unwrap().add_i64(state.price).unwrap().add_data(&state.owner).unwrap();
                    }
                    let mut script = b.drain();
                    if let Spend::Signed(key) = spend {
                        script.extend(sign_input(&populated, i, key, SIG_HASH_ALL));
                    }
                    script.extend(
                        ScriptBuilder::new()
                            .add_i64(matches!(spend, Spend::Signed(_)) as i64)
                            .unwrap()
                            .add_data(&holding_script(state, rules))
                            .unwrap()
                            .drain(),
                    );
                    script
                }
            })
            .collect()
    };
    for (input, script) in tx.inputs.iter_mut().zip(signature_scripts) {
        input.signature_script = script;
    }
    tx.finalize();
    tx
}

/// The output `index` of `tx` as the next transaction spends it
pub fn spendable(tx: &Transaction, index: u32) -> (TransactionOutpoint, UtxoEntry) {
    let output = &tx.outputs[index as usize];
    (
        TransactionOutpoint::new(tx.id(), index),
        UtxoEntry::new(output.value, output.script_public_key.clone(), 0, false, output.covenant.map(|c| c.covenant_id)),
    )
}
