//! Tokens as the wallet knows them from the chain.
//!
//! The wallet reads every transaction of the chain, as it does for coins. Of tokens it keeps:
//!
//! - **its own public holdings**: the outputs of a token whose owner is one of its addresses;
//! - **the reserves of every token** (see [`crate::token`]): taking a token out of its private pool
//!   spends one, and anyone may;
//! - **the market of every token that has one**: a trade spends it, and anyone may. So a wallet knows
//!   every token that trades, and what it trades at, without asking anybody;
//! - **the private side of every token that has one**: the pool's note commitment tree, followed from
//!   the pool's first payment on, and the wallet's own notes in it.
//!
//! What a holding says is not on the chain in the clear: an output shows the hash of its script. The
//! transaction that makes a holding says the rest. A launch names the token in its payload, and every
//! later transaction hands the states of its outputs to the token's rules. The wallet works each
//! output's script out again from that and keeps only what comes to the hash the chain has, so nothing
//! a sender writes is believed beyond what the chain checked.

use crate::{
    Error, Reserved, Wallet,
    keys::{KeyPath, Keys},
    market::Market,
    state::{Added, OwnedNote},
    token::{Descriptor, TokenState, holding_spk, read_note, read_spend},
    tree::NoteTree,
};
use dahba_shielded::encoding::decode;
use kaspa_consensus_core::{
    config::params::ForkActivation,
    shielded::ShieldedPayload,
    tx::{ScriptPublicKey, Transaction, TransactionId, TransactionOutpoint},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcDataVerbosityLevel, RpcOptionalTransaction, RpcTransaction, api::rpc::RpcApi};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// How many lines of token history the wallet keeps
const ACTIVITY_KEPT: usize = 2_000;

/// The wallet's addresses as the holdings of a token name them ([`crate::token::owner_of`])
pub(crate) type Owners = HashMap<[u8; 32], KeyPath>;

/// A public holding the wallet keeps track of: one of its own, a reserve, or a market
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holding {
    pub token: Hash,
    pub state: TokenState,
    /// The coins it sits on, in sompi
    pub coins: u64,
    /// DAA score of the chain block that accepted it
    pub daa_score: u64,
    /// Which of the wallet's addresses owns it. A reserve has none, and neither has a market: they
    /// are the token's own.
    pub path: Option<KeyPath>,
}

impl Holding {
    /// How much it holds. The rules let no holding hold less than nothing.
    pub fn amount(&self) -> u64 {
        u64::try_from(self.state.amount).unwrap_or(0)
    }
}

/// A token's market: the output it is right now, that output as a holding, and its sums
pub type MarketAt = (TransactionOutpoint, Holding, Market);

/// The reserves of a token as the node has them, where the wallet's own read of the chain is behind
/// it: those the blocks still to read and the transactions waiting for one have spent, and those
/// they have made ([`Wallet::follow_market`])
#[derive(Clone, Debug, Default)]
pub(crate) struct NewerReserves {
    token: Hash,
    /// The block the wallet had read last when they were followed: once it reads another, they
    /// are of no more use
    cursor: Option<Hash>,
    spent: HashSet<TransactionOutpoint>,
    made: HashMap<TransactionOutpoint, Holding>,
}

/// What a transaction spends and makes, as far as following a market goes: read the same from a
/// transaction of the chain and from one still waiting for a block
struct Moves<'a> {
    id: TransactionId,
    /// What each input spends, and its signature script
    inputs: Vec<(TransactionOutpoint, &'a [u8])>,
    /// What each output holds, its script, and the token it is bound to
    outputs: Vec<(u64, &'a ScriptPublicKey, Option<Hash>)>,
}

impl<'a> Moves<'a> {
    fn of_chain(transaction: &'a RpcOptionalTransaction) -> Option<Self> {
        let inputs = transaction.inputs.iter().map(|input| {
            let outpoint = input.previous_outpoint.as_ref()?;
            Some((TransactionOutpoint::new(outpoint.transaction_id?, outpoint.index?), input.signature_script.as_deref()?))
        });
        let outputs = transaction.outputs.iter().map(|output| {
            let token = output.covenant.as_ref().and_then(|binding| binding.0.as_ref()).map(|binding| binding.0.covenant_id);
            Some((output.value?, output.script_public_key.as_ref()?, token))
        });
        Some(Self {
            id: transaction.verbose_data.as_ref()?.transaction_id?,
            inputs: inputs.collect::<Option<_>>()?,
            outputs: outputs.collect::<Option<_>>()?,
        })
    }

    fn of_waiting(transaction: &'a RpcTransaction) -> Option<Self> {
        let id = match &transaction.verbose_data {
            Some(verbose) => verbose.transaction_id,
            None => Transaction::try_from(transaction.clone()).ok()?.id(),
        };
        let inputs = transaction.inputs.iter().map(|input| {
            let outpoint = TransactionOutpoint::new(input.previous_outpoint.transaction_id, input.previous_outpoint.index);
            (outpoint, input.signature_script.as_slice())
        });
        let outputs = transaction
            .outputs
            .iter()
            .map(|output| (output.value, &output.script_public_key, output.covenant.as_ref().map(|binding| binding.0.covenant_id)));
        Some(Self { id, inputs: inputs.collect(), outputs: outputs.collect() })
    }

    /// The market this transaction leaves, if it spends the market `at`: the first output of the
    /// token, as the rules have it, where that output is the holding the transaction says it is
    fn market_after(&self, at: &MarketAt, descriptor: &Descriptor, daa_score: u64) -> Option<MarketAt> {
        let token = at.1.token;
        let (_, script) = self.inputs.iter().find(|(outpoint, _)| *outpoint == at.0)?;
        let of_token: Vec<usize> = (0..self.outputs.len()).filter(|&index| self.outputs[index].2 == Some(token)).collect();
        let spend = read_spend(script, of_token.len())?;
        let (index, state) = (*of_token.first()?, *spend.outputs.first()?);
        let (coins, script_public_key, _) = self.outputs.get(index)?;
        if spend.descriptor != *descriptor || **script_public_key != holding_spk(&state, &descriptor.tail()) {
            return None;
        }
        let outpoint = TransactionOutpoint::new(self.id, u32::try_from(index).ok()?);
        let holding = Holding { token, state, coins: *coins, daa_score, path: None };
        Some((outpoint, holding, Market::read(descriptor, &state, *coins)?))
    }

    /// Follows the reserves of a token through this transaction: every outpoint it spends may be
    /// one, and each output of the token that is a reserve, as the token's rules were handed it
    /// and as its script hash says, is one
    fn follow_reserves(&self, newer: &mut NewerReserves, descriptor: &Descriptor, daa_score: u64) {
        let token = newer.token;
        newer.spent.extend(self.inputs.iter().map(|(outpoint, _)| *outpoint));
        let of_token: Vec<usize> = (0..self.outputs.len()).filter(|&index| self.outputs[index].2 == Some(token)).collect();
        if of_token.is_empty() {
            return;
        }
        // Every input that spends a holding of the token hands its rules the same states
        let Some(spend) = self.inputs.iter().find_map(|(_, script)| read_spend(script, of_token.len()).filter(|spend| spend.descriptor == *descriptor))
        else {
            return;
        };
        let tail = descriptor.tail();
        for (index, state) in of_token.into_iter().zip(spend.outputs) {
            let (Some((coins, script_public_key, _)), Ok(at)) = (self.outputs.get(index), u32::try_from(index)) else { continue };
            if state.is_reserve_of(token) && **script_public_key == holding_spk(&state, &tail) {
                newer.made.insert(TransactionOutpoint::new(self.id, at), Holding { token, state, coins: *coins, daa_score, path: None });
            }
        }
    }
}

/// The private side of one token as the wallet follows it
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TokenPool {
    /// Whether the wallet has seen every note of the pool. Only then is its tree the chain's, and
    /// only then can it prove a spend.
    pub followed: bool,
    /// The pool's note commitment tree (see `State::tree`)
    pub tree: NoteTree,
    /// The wallet's unspent notes of the token, by the nullifier that spending them reveals
    pub notes: HashMap<[u8; 32], OwnedNote>,
}

/// One line of the wallet's history with a token
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenActivity {
    pub transaction_id: TransactionId,
    /// Milliseconds since the Unix epoch, from the accepting block
    pub time: u64,
    pub daa_score: u64,
    pub token: Hash,
    /// Change of the wallet's public holdings of the token, in the token's smallest unit
    pub public: i64,
    /// Change of its private holdings
    pub private: i64,
    /// Whether this is the token's launch: what came to the wallet is all there will ever be of it
    pub launch: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tokens {
    /// Whether tokens were looked for in every block the wallet has read, from the first one. Not so
    /// for what a wallet saved before it knew of tokens, nor for one that began after the first block.
    pub followed: bool,
    /// The tokens the wallet keeps something of, by id
    pub known: HashMap<Hash, Descriptor>,
    /// The wallet's own unspent holdings, every unspent reserve, and every market
    pub holdings: HashMap<TransactionOutpoint, Holding>,
    /// The private side of tokens, by id
    pub pools: HashMap<Hash, TokenPool>,
    /// The newest lines of the wallet's history with tokens, oldest first
    pub activity: Vec<TokenActivity>,
    /// The script of the address that launched a token into its market, by id, where the launch
    /// said it (see [`Descriptor::to_launch_payload`]): where the creator's part of the fees is paid
    pub creators: Added<HashMap<Hash, ScriptPublicKey>>,
    /// The payments of tokens that came to the wallet with a note, oldest first, for a wallet that
    /// keeps them (`keeps_noted`): the keeper of a token that stands for something kept elsewhere
    /// reads there where to pay it out, and forgets each once it has ([`Wallet::forget_noted`])
    pub noted: Added<Vec<Noted>>,
    /// Every move of a token's market the wallet read off the chain, oldest first, for a wallet
    /// that keeps them (`keeps_steps`): what a chart of the market is drawn from. Whoever draws it
    /// takes them and has them forgotten ([`Wallet::forget_steps`]).
    pub steps: Added<Vec<MarketStep>>,
    /// Whether payments with a note are kept. Not for a wallet that is nobody's keeper: nothing
    /// would ever take them off the list. Not saved; the keeper says so at every start.
    #[serde(skip)]
    pub keeps_noted: bool,
    /// Whether the moves of markets are kept. Not saved, and for the same reason.
    #[serde(skip)]
    pub keeps_steps: bool,
}

/// One move of a token's market as the chain has it: a trade, a payout of its fees, or its
/// keeper putting in or taking out
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketStep {
    pub transaction_id: TransactionId,
    pub daa_score: u64,
    /// The time of the block that took the transaction, in milliseconds since 1970
    pub time: u64,
    pub token: Hash,
    /// The market before and after: the tokens it holds, the fees it owes, the coins it sits on
    pub before: (i64, i64, u64),
    pub after: (i64, i64, u64),
}

/// A payment of a token that came to the wallet with a note
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub transaction_id: TransactionId,
    pub daa_score: u64,
    pub token: Hash,
    /// What came to the wallet, in the token's smallest unit
    pub amount: u64,
    pub note: Vec<u8>,
}

/// How one transaction changed what the wallet holds of each token: public, private, and whether
/// the transaction launched the token
#[derive(Default)]
pub(crate) struct Moved(HashMap<Hash, (i64, i64, bool)>);

impl Moved {
    fn public(&mut self, token: Hash, change: i64) {
        let entry = self.0.entry(token).or_default();
        entry.0 = entry.0.saturating_add(change);
    }

    fn private(&mut self, token: Hash, change: i64) {
        let entry = self.0.entry(token).or_default();
        entry.1 = entry.1.saturating_add(change);
    }

    fn launched(&mut self, token: Hash) {
        self.0.entry(token).or_default().2 = true;
    }

    /// Whether a token moved privately, or into the private side of another wallet: a payment
    /// that may have a note with it
    pub(crate) fn may_say(&self) -> bool {
        self.0.values().any(|(public, private, _)| crate::memo::token_may_say(*public, *private))
    }
}

/// What the transaction says its outputs of token `id` hold, kept only if every one of those outputs
/// is then the holding it is said to be. `outputs` are their positions, in order. The last of the
/// answer says whether the transaction is the token's launch.
fn read_outputs(transaction: &RpcOptionalTransaction, id: Hash, outputs: &[usize]) -> Option<(Descriptor, Vec<TokenState>, bool)> {
    // A launch says what it launches in its payload, and makes its holdings out of coins alone: the
    // supply, and the market of a token launched with one beside it
    let launch = transaction.payload.as_deref().and_then(Descriptor::from_marked_bytes).map(|descriptor| {
        let states: Vec<TokenState> = descriptor.launch_states().into_iter().map(|(state, _)| state).collect();
        let spends_launch_coins = transaction.inputs.iter().any(|input| {
            input.previous_outpoint.as_ref().is_some_and(|outpoint| {
                outpoint.transaction_id == Some(descriptor.launch_outpoint.transaction_id)
                    && outpoint.index == Some(descriptor.launch_outpoint.index)
            })
        });
        (descriptor, states, spends_launch_coins)
    });
    // Any other transaction of a token spends a holding of it, and says there what it makes
    let spends = transaction
        .inputs
        .iter()
        .filter_map(|input| read_spend(input.signature_script.as_deref()?, outputs.len()))
        .map(|spend| (spend.descriptor, spend.outputs, false));
    launch.into_iter().chain(spends).find(|(descriptor, states, _)| {
        if states.len() != outputs.len() || descriptor.id() != id {
            return false;
        }
        let tail = descriptor.tail();
        outputs.iter().zip(states).all(|(&index, state)| {
            transaction.outputs.get(index).and_then(|output| output.script_public_key.as_ref()) == Some(&holding_spk(state, &tail))
        })
    })
}

impl Tokens {
    /// The public side of one accepted transaction: the holdings it spends and the ones it makes.
    /// Returns the highest receive address of the wallet it gave a holding to, or `None` if the node's
    /// answer lacks a field.
    pub(crate) fn apply_public(
        &mut self,
        transaction: &RpcOptionalTransaction,
        transaction_id: TransactionId,
        daa_score: u64,
        time: u64,
        owners: &Owners,
        moved: &mut Moved,
    ) -> Option<Option<u32>> {
        // The tokens the wallet itself pays in this transaction: what comes back of those is no payment to it
        let mut pays: Vec<Hash> = Vec::new();
        // The markets it spends, as they were
        let mut markets: Vec<(Hash, TokenState, u64)> = Vec::new();
        if !self.holdings.is_empty() {
            for input in &transaction.inputs {
                let outpoint = input.previous_outpoint.as_ref()?;
                let outpoint = TransactionOutpoint::new(outpoint.transaction_id?, outpoint.index?);
                let Some(holding) = self.holdings.remove(&outpoint) else { continue };
                if holding.path.is_some() {
                    moved.public(holding.token, holding.state.amount.saturating_neg());
                    pays.push(holding.token);
                } else if holding.state.is_market() {
                    markets.push((holding.token, holding.state, holding.coins));
                }
            }
        }
        let note = transaction.payload.as_deref().and_then(read_note).filter(|_| self.keeps_noted);

        // The outputs the chain knows as a token's, by token and in their order
        let mut bound: Vec<(Hash, Vec<usize>)> = Vec::new();
        for (index, output) in transaction.outputs.iter().enumerate() {
            let Some(id) = output.covenant.as_ref().and_then(|binding| binding.0.as_ref()).map(|binding| binding.0.covenant_id) else {
                continue;
            };
            match bound.iter_mut().find(|(token, _)| *token == id) {
                Some((_, outputs)) => outputs.push(index),
                None => bound.push((id, vec![index])),
            }
        }

        let mut paid = None;
        for (id, outputs) in bound {
            // A token under other rules than the wallet's, or a launch that does not say what it launches
            let Some((descriptor, states, launch)) = read_outputs(transaction, id, &outputs) else { continue };
            let mut came = 0u64;
            for (index, state) in outputs.into_iter().zip(states) {
                let path = owners.get(&state.owner).copied();
                let market = descriptor.has_market() && state.is_market();
                if path.is_none() && !state.is_reserve_of(id) && !market {
                    continue;
                }
                if market && launch {
                    let said = transaction.payload.as_deref().and_then(|payload| descriptor.creator_script(payload));
                    if let Some(script) = said {
                        self.creators.insert(id, script);
                    }
                }
                let coins = transaction.outputs.get(index)?.value?;
                let outpoint = TransactionOutpoint::new(transaction_id, u32::try_from(index).ok()?);
                self.known.entry(id).or_insert_with(|| descriptor.clone());
                self.holdings.insert(outpoint, Holding { token: id, state, coins, daa_score, path });
                if let (true, true, Some((_, was, on))) = (market, self.keeps_steps, markets.iter().find(|(token, ..)| *token == id)) {
                    let (before, after) = ((was.amount, was.price, *on), (state.amount, state.price, coins));
                    self.steps.push(MarketStep { transaction_id, daa_score, time, token: id, before, after });
                }
                if let Some(path) = path {
                    came = came.saturating_add(u64::try_from(state.amount).unwrap_or(0));
                    moved.public(id, state.amount);
                    if launch {
                        moved.launched(id);
                    }
                    if !path.change {
                        paid = paid.max(Some(path.index));
                    }
                }
            }
            // A payment from somebody else that says something to whoever it pays
            if let (Some(note), true, false) = (note, came > 0, pays.contains(&id))
                && !self.noted.iter().any(|noted| noted.transaction_id == transaction_id && noted.token == id)
            {
                self.noted.push(Noted { transaction_id, daa_score, token: id, amount: came, note: note.to_vec() });
            }
        }
        Some(paid)
    }

    /// One bundle of an accepted transaction for the pool of token `id`. Returns whether the wallet
    /// follows that pool, or `None` if the node's answer cannot be read. `from_the_start` says the
    /// wallet has read the chain from its first block.
    pub(crate) fn apply_bundle(
        &mut self,
        id: Hash,
        payload: &ShieldedPayload,
        keys: &Keys,
        from_the_start: bool,
        moved: &mut Moved,
    ) -> Option<bool> {
        // A pool takes its first bundle from a transaction that pays into it out of a public holding,
        // and that transaction leaves a reserve, which made the token known just now. A pool the
        // wallet meets in any other way is one of a token under other rules, or one with notes the
        // wallet never saw: it cannot follow either.
        let known = self.known.contains_key(&id);
        let pool = self.pools.entry(id).or_insert_with(|| TokenPool { followed: known && from_the_start, ..Default::default() });
        if !pool.followed {
            return Some(false);
        }
        let bundle = decode(payload).ok()?;
        for nullifier in payload.nullifiers() {
            if let Some(note) = pool.notes.remove(nullifier) {
                pool.tree.forget(note.position);
                moved.private(id, 0i64.checked_sub_unsigned(note.value)?);
            }
        }
        // Every output is a leaf, and the wallet's own are kept track of from here on
        let mut own: HashMap<usize, _> = bundle
            .decrypt_outputs_with_keys(&keys.incoming_viewing_keys())
            .into_iter()
            .map(|(action, _, note, recipient, _)| (action, (note, recipient)))
            .collect();
        for (action, commitment) in payload.commitments().enumerate() {
            let own = own.remove(&action);
            let position = pool.tree.append(commitment, own.is_some())?;
            if let Some((note, recipient)) = own {
                let (value, nullifier) = (note.value().inner(), note.nullifier(&keys.viewing_key).to_bytes());
                let recipient = recipient.to_raw_address_bytes().to_vec();
                let (rho, rseed) = (note.rho().to_bytes(), *note.rseed().as_bytes());
                pool.notes.insert(nullifier, OwnedNote { recipient, value, rho, rseed, position, nullifier });
                moved.private(id, 0i64.checked_add_unsigned(value)?);
            }
        }
        Some(true)
    }

    /// Makes the trees of these pools, as they are now, the ones spends are proven against
    pub(crate) fn set_anchors(&mut self, pools: &HashSet<Hash>) {
        for id in pools {
            if let Some(pool) = self.pools.get_mut(id) {
                pool.tree.set_anchor();
            }
        }
    }

    /// Writes what one transaction changed into the wallet's history with tokens
    pub(crate) fn record(&mut self, moved: Moved, transaction_id: TransactionId, time: u64, daa_score: u64) {
        for (token, (public, private, launch)) in moved.0 {
            if public != 0 || private != 0 {
                self.activity.push(TokenActivity { transaction_id, time, daa_score, token, public, private, launch });
            }
        }
        if self.activity.len() > ACTIVITY_KEPT.saturating_mul(2) {
            self.activity.drain(..self.activity.len().saturating_sub(ACTIVITY_KEPT));
        }
    }
}

/// What the wallet holds of one token
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenBalance {
    pub id: Hash,
    pub descriptor: Descriptor,
    /// In the token's smallest unit, as all four are
    pub public: u64,
    /// The part of `public` that is not already in a payment
    pub public_spendable: u64,
    pub private: u64,
    /// The part of `private` that can be spent now: not just received, not already in a payment
    pub private_spendable: u64,
    /// The coins the wallet's public holdings of the token sit on, in sompi. They go where the
    /// holdings go.
    pub coins: u64,
}

impl Wallet {
    /// Whether this network has tokens at all, now or from a block it has set
    pub(crate) fn follows_tokens(&self) -> bool {
        self.params.token_pools_activation != ForkActivation::never()
    }

    /// Whether the wallet can show and move tokens: the network has them by the wallet's last block,
    /// and the wallet has looked for them in every block from the first
    pub fn tokens_on(&self) -> bool {
        self.params.token_pools_activation.is_active(self.state.daa_score) && self.state.tokens.followed && !self.state.partial
    }

    /// What a token is, for one the wallet keeps something of
    pub fn token(&self, id: Hash) -> Option<&Descriptor> {
        self.state.tokens.known.get(&id)
    }

    /// The market of a token as the node has it right now: the one the wallet last read, followed
    /// through the blocks the wallet has yet to read and through the transactions still waiting for
    /// a block. A wallet reads the chain a little behind its newest block, and a market moves with
    /// every trade: a trade built on this one is built on the newest there is, and can be in the
    /// same block as the trade before it.
    pub async fn newest_market(&self, rpc: &impl RpcApi, id: Hash) -> Result<Option<MarketAt>, Error> {
        Ok(self.newest(rpc, id).await?.map(|(at, _)| at))
    }

    /// [`Wallet::newest_market`], and the token's reserves followed the same way, which the wallet
    /// keeps for the trade or the payment it works out next. A trade out of the private balance or
    /// into it spends one of the token's reserves beside the market, and anyone may: two such
    /// trades a moment apart, by this wallet or by any other, are then built on the newest reserve
    /// as on the newest market, and the second does not wait for the wallet to read the first.
    /// Kept until the wallet reads another block, which then has them or is followed anew.
    pub async fn follow_market(&mut self, rpc: &impl RpcApi, id: Hash) -> Result<Option<MarketAt>, Error> {
        let Some((at, newer)) = self.newest(rpc, id).await? else { return Ok(None) };
        self.newer = Some(newer);
        Ok(Some(at))
    }

    /// The market and the reserves of a token as the node has them right now
    async fn newest(&self, rpc: &impl RpcApi, id: Hash) -> Result<Option<(MarketAt, NewerReserves)>, Error> {
        let (Some(mut at), Some(descriptor)) = (self.market(id), self.token(id)) else { return Ok(None) };
        let daa_score = self.state.daa_score;
        let mut newer = NewerReserves { token: id, cursor: self.state.cursor, ..NewerReserves::default() };
        let start = self.state.cursor.unwrap_or(self.params.genesis.hash);
        let chain = rpc.get_virtual_chain_from_block_v2(start, Some(RpcDataVerbosityLevel::Full), None).await?;
        if chain.removed_chain_block_hashes.is_empty() {
            let accepted = chain.chain_block_accepted_transactions.iter().flat_map(|block| block.accepted_transactions.iter());
            for moves in accepted.filter_map(Moves::of_chain) {
                if let Some(next) = moves.market_after(&at, descriptor, daa_score) {
                    at = next;
                }
                moves.follow_reserves(&mut newer, descriptor, daa_score);
            }
        }
        // Those waiting come in no order: each is looked at again for as long as one moved the market
        let waiting = rpc.get_mempool_entries(false, false).await?;
        let waiting: Vec<Moves> = waiting.iter().filter_map(|entry| Moves::of_waiting(&entry.transaction)).collect();
        for _ in 0..waiting.len() {
            let Some(next) = waiting.iter().find_map(|moves| moves.market_after(&at, descriptor, daa_score)) else { break };
            at = next;
        }
        // What a reserve is spent by, and what makes one, says the same in any order
        for moves in &waiting {
            moves.follow_reserves(&mut newer, descriptor, daa_score);
        }
        newer.made.retain(|outpoint, _| !newer.spent.contains(outpoint));
        Ok(Some((at, newer)))
    }

    /// The market of a token as of the wallet's last block: where it is, and what it holds
    pub fn market(&self, id: Hash) -> Option<MarketAt> {
        let descriptor = self.token(id)?;
        self.state.tokens.holdings.iter().filter(|(_, holding)| holding.token == id).find_map(|(outpoint, holding)| {
            Some((*outpoint, holding.clone(), Market::read(descriptor, &holding.state, holding.coins)?))
        })
    }

    /// Whether an owner a holding names is one of this wallet's addresses
    pub fn is_own(&self, owner: &[u8; 32]) -> bool {
        self.owners.contains_key(owner)
    }

    /// Keeps the payments of tokens that come to the wallet with a note from here on
    /// ([`Wallet::noted`]). For the keeper of a token alone, which takes each off the list once it
    /// has done what the note asks: said again at every start, before the chain is read.
    pub fn keep_noted(&mut self) {
        self.keeps.0 = true;
        self.state.tokens.keeps_noted = true;
    }

    /// The payments of tokens that came to the wallet with a note and were not forgotten yet,
    /// oldest first
    pub fn noted(&self) -> &[Noted] {
        &self.state.tokens.noted
    }

    /// Keeps every move of a market the wallet reads off the chain from here on
    pub fn keep_steps(&mut self) {
        self.keeps.1 = true;
        self.state.tokens.keeps_steps = true;
    }

    /// The moves of markets that were kept and not yet forgotten, oldest first
    pub fn steps(&self) -> &[MarketStep] {
        &self.state.tokens.steps
    }

    /// Forgets the oldest `count` of the moves that were kept: whoever draws from them has them
    pub fn forget_steps(&mut self, count: usize) {
        let steps = &mut self.state.tokens.steps;
        let count = count.min(steps.len());
        steps.drain(..count);
    }

    /// Takes the payment of `token` in `transaction_id` off the list of those that came with a note
    pub fn forget_noted(&mut self, transaction_id: TransactionId, token: Hash) {
        self.state.tokens.noted.retain(|noted| noted.transaction_id != transaction_id || noted.token != token);
    }

    /// The script of the address that launched a token into its market, where the wallet knows it:
    /// from the launch, or because the address is its own
    pub fn creator_script(&self, id: Hash) -> Option<ScriptPublicKey> {
        let creator = self.token(id)?.creator;
        let own = || self.scripts.keys().find(|script| crate::token::owner_of(script) == creator).cloned();
        self.state.tokens.creators.get(&id).cloned().or_else(own)
    }

    /// Every token that trades in a market, with its market, by ticker
    pub fn markets(&self) -> Vec<(Hash, Descriptor, Market)> {
        let tokens = &self.state.tokens;
        let mut markets: Vec<(Hash, Descriptor, Market)> = tokens
            .holdings
            .values()
            .filter_map(|holding| {
                let descriptor = tokens.known.get(&holding.token)?;
                Some((holding.token, descriptor.clone(), Market::read(descriptor, &holding.state, holding.coins)?))
            })
            .collect();
        markets.sort_by(|a, b| (&a.1.ticker, a.0.as_bytes()).cmp(&(&b.1.ticker, b.0.as_bytes())));
        markets
    }

    /// The wallet's own public holdings of a token that are not in a payment already
    pub(crate) fn spendable_holdings(&self, id: Hash) -> impl Iterator<Item = (&TransactionOutpoint, &Holding)> {
        self.state.tokens.holdings.iter().filter(move |(outpoint, holding)| {
            holding.token == id && holding.path.is_some() && holding.state.amount > 0 && !self.is_reserved(Reserved::Utxo(**outpoint))
        })
    }

    /// The reserves of a token that no payment of this wallet is spending already: as of the
    /// wallet's last block, or as the node had them when the token's market was last followed
    /// ([`Wallet::follow_market`]) where the wallet has read no block since
    pub(crate) fn spendable_reserves(&self, id: Hash) -> impl Iterator<Item = (&TransactionOutpoint, &Holding)> {
        let newer = self.newer.as_ref().filter(|newer| newer.token == id && newer.cursor == self.state.cursor);
        let read = self.state.tokens.holdings.iter().filter(move |(outpoint, holding)| {
            holding.token == id && holding.state.is_reserve_of(id) && !newer.is_some_and(|newer| newer.spent.contains(*outpoint))
        });
        let holdings = &self.state.tokens.holdings;
        let made = newer.into_iter().flat_map(|newer| newer.made.iter()).filter(move |(outpoint, _)| !holdings.contains_key(*outpoint));
        read.chain(made).filter(move |(outpoint, _)| !self.is_reserved(Reserved::Utxo(**outpoint)))
    }

    /// The wallet's private notes of a token that can be spent now: covered by an anchor of the
    /// token's pool, and not in a payment already
    pub(crate) fn spendable_token_notes(&self, id: Hash) -> impl Iterator<Item = &OwnedNote> {
        let pool = self.state.tokens.pools.get(&id).filter(|pool| pool.followed);
        let anchored = pool.map_or(0, |pool| pool.tree.anchored());
        pool.into_iter()
            .flat_map(|pool| pool.notes.values())
            .filter(move |note| note.position < anchored && !self.is_reserved(Reserved::Note(note.nullifier)))
    }

    /// What the wallet holds of every token it holds any of, by ticker
    pub fn token_balances(&self) -> Vec<TokenBalance> {
        let tokens = &self.state.tokens;
        let mut balances: HashMap<Hash, TokenBalance> = HashMap::new();
        // The line of a token, for one the wallet knows
        fn of<'a>(balances: &'a mut HashMap<Hash, TokenBalance>, tokens: &Tokens, id: Hash) -> Option<&'a mut TokenBalance> {
            let descriptor = tokens.known.get(&id)?;
            Some(balances.entry(id).or_insert_with(|| TokenBalance {
                id,
                descriptor: descriptor.clone(),
                public: 0,
                public_spendable: 0,
                private: 0,
                private_spendable: 0,
                coins: 0,
            }))
        }
        for (outpoint, holding) in tokens.holdings.iter().filter(|(_, holding)| holding.path.is_some() && holding.state.amount > 0) {
            let Some(balance) = of(&mut balances, tokens, holding.token) else { continue };
            balance.public = balance.public.saturating_add(holding.amount());
            balance.coins = balance.coins.saturating_add(holding.coins);
            if !self.is_reserved(Reserved::Utxo(*outpoint)) {
                balance.public_spendable = balance.public_spendable.saturating_add(holding.amount());
            }
        }
        for (id, pool) in tokens.pools.iter().filter(|(_, pool)| pool.followed && !pool.notes.is_empty()) {
            let Some(balance) = of(&mut balances, tokens, *id) else { continue };
            balance.private = pool.notes.values().fold(0u64, |total, note| total.saturating_add(note.value));
            balance.private_spendable = self.spendable_token_notes(*id).fold(0u64, |total, note| total.saturating_add(note.value));
        }
        let mut balances: Vec<TokenBalance> = balances.into_values().collect();
        balances.sort_by(|a, b| (&a.descriptor.ticker, a.id.as_bytes()).cmp(&(&b.descriptor.ticker, b.id.as_bytes())));
        balances
    }
}
