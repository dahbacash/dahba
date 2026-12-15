//! Token payments: launching a token, and moving one from its public or its private side to a public
//! or a private address.
//!
//! A token moves in transactions the chain already knows how to check (see [`crate::token`] for the
//! rules of a token, and the node's `shielded` module for the private pools). What is the wallet's own
//! is how it fills them in:
//!
//! - **A public holding it makes sits on one coin** ([`CARRY`]). An output of the chain cannot hold
//!   nothing, and the fewer coins one holds the more it costs to make: the chain charges for the room
//!   an output takes in every node, four times over for one that is a token's (its record is twice
//!   as long, and counts as two of half the coins). At one coin that is 0.04 of a coin in fees at the
//!   lowest fee rate. The coin goes where the holding goes, and comes back to whoever turns the
//!   holding into something else.
//! - **Opening a holding takes coins at the address that owns it.** The rules ask for that, which is
//!   what lets an address of any kind own a token. The wallet spends its largest piece of coins there
//!   and sends the change back there, so the address stays ready. Where it has none there, it first
//!   pays some to that address out of its other funds ([`TokenPlan::first`]).
//! - **A payment out of the private side pays its fee from the wallet's private coins**, so it shows
//!   none of the wallet's public addresses.
//! - **The private side of a token is backed by one reserve** where the wallet can help it: it adds
//!   to the largest reserve there is, and opens one only when there is none.
//! - **A trade spends the token's market**, which is one output: of two trades built on the same
//!   market the chain takes one. The other is worked out again on the market the first one left, and
//!   sent again. What a buy brings goes onto the holding the wallet already has, where it can, so
//!   that what it has of a token stays in one piece and can be sold in one sale.
//! - **A trade paid out of the private balance brings what it brings into the private balance**, in
//!   the same transaction: a buy's tokens into the token's private side, a sale's coins into the
//!   private coins. The market and its price are public; who traded is not.

use dahba_shielded::{
    BundleToSeal, ProvenBundle, empty_anchor,
    orchard::{
        self, Anchor,
        builder::{Builder, UnauthorizedBundle},
        bundle::Flags,
        keys::{Scope, SpendAuthorizingKey},
        value::NoteValue,
    },
    pool_version, prove_bundle, rng,
};
use kaspa_consensus_core::{
    constants::{SOMPI_PER_KASPA, TX_VERSION_TOCCATA},
    mass::ComputeBudget,
    shielded::{COIN_POOL, payload_size},
    subnets::{SUBNETWORK_ID_NATIVE, SUBNETWORK_ID_SHIELDED_POOLS, SubnetworkId},
    tx::{
        CovenantBinding, ScriptPublicKey, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput,
        UtxoEntry,
    },
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::{extract_script_pub_key_address, pay_to_address_script};
use std::cmp::Reverse;
use web_time::Instant;

use crate::{
    Error, OwnedNote, Reserved, Utxo, Wallet, format_amount,
    market::{Market, Payout, Terms, Trade},
    memo::{self, Memo},
    send::{Destination, Plan, Source, Unsealed, build_error, bundle_of},
    token::{
        Descriptor, LAUNCH_OUTPUT, MARKET, Opened, TOKEN_INPUT_BUDGET, TokenState, holding_spk, note_payload, owner_of,
        platform_script, spend_script,
    },
    tokens::{Holding, MarketAt},
    tree::NoteTree,
};

/// The coins a public holding this wallet makes sits on, in sompi: one coin
pub const CARRY: u64 = SOMPI_PER_KASPA;

/// The coins a reserve this wallet opens sits on, in sompi. Nobody gets these back: the rules let
/// the coins under a token's reserves go up and never down. Fewer would cost more than they save,
/// and soon: every payment into or out of the private side makes the reserve anew, and pays for the
/// room it takes by how few coins it holds. At one coin that stays under what such a payment's proof
/// costs anyway, so it adds nothing to the fee.
pub const RESERVE_COINS: u64 = CARRY;

/// What the wallet leaves at the address that owns its tokens, beyond what a payment needs, when it
/// has to bring coins there first: enough for the next few payments to find coins waiting (one that
/// sends part of a holding takes a coin to go with it, and its fee). A wallet that does not have
/// that much to spare brings what the payment needs alone.
pub(crate) const FUEL: u64 = 5 * SOMPI_PER_KASPA;

/// The least that is brought to the address that owns a holding: a sale pays its fee out of what it
/// sells for and needs nothing there but a coin to open the holding with, which it gives back with
/// what it sold for. A tenth of a coin: small enough that a wallet with little more than the coin
/// that goes under tokens it makes public can still bring it, and large enough that the room it
/// takes adds next to nothing to the fee of the payment that brings it.
pub(crate) const OPENS: u64 = SOMPI_PER_KASPA / 10;

/// More coins than the fee of any token payment takes, and what it leaves as change: what a payment
/// is worked out on while the coins for it are still to come is this much over the coins the
/// payment itself takes (a buy takes whatever it pays the market)
const PLENTY: u64 = 1_000 * SOMPI_PER_KASPA;

/// How much less than the market gives at the press a trade proven ahead of it may bring, for its
/// proof to go into it as it was made, in hundredths of a percent of what the market gives. Past
/// that, what the market gives is worth the time a proof takes, and the trade is proven anew.
const TAKES_WHAT_WAS_PROVEN_WITHIN: u64 = 100;

/// Whether a trade the market lets bring `most` brings `taking` instead, the amount a proof made
/// ahead of the press says ([`TAKES_WHAT_WAS_PROVEN_WITHIN`])
fn takes_what_was_proven(taking: u64, most: u64) -> bool {
    taking < most && u128::from(most - taking) * 10_000 <= u128::from(most) * u128::from(TAKES_WHAT_WAS_PROVEN_WITHIN)
}

/// How many of its private notes of a token one payment spends at most
pub const MAX_TOKEN_SPENDS: usize = 5;

/// How many pieces of private coins a token payment spends at most for its fee. With the notes of the
/// token, an action each, that is what a block has room for (a test holds the two limits to the
/// network's).
const MAX_COIN_SPENDS: usize = 5;

/// What an input that spends coins commits to spend on its script for each signature operation, in a
/// transaction of the kind tokens move in, where that is counted in compute budget units
const BUDGET_PER_SIGNATURE_OPERATION: u16 = 10;

/// Where the coins of a payment come from while they are still to arrive
const COINS_TO_COME: TransactionOutpoint = TransactionOutpoint { transaction_id: Hash::from_bytes([0xff; 32]), index: u32::MAX };

/// A holding of a token that is still to come to the wallet's public side: what a forecast of the
/// payment after it is worked out on
const TOKENS_TO_COME: TransactionOutpoint = TransactionOutpoint { transaction_id: Hash::from_bytes([0xff; 32]), index: u32::MAX - 1 };

/// A second one beside it, for two that are brought together
const MORE_TOKENS_TO_COME: TransactionOutpoint = TransactionOutpoint { transaction_id: Hash::from_bytes([0xff; 32]), index: u32::MAX - 2 };

/// The private coins of a payment while they are still to come to the private balance
const NOTE_TO_COME: [u8; 32] = [0xff; 32];

/// The public side of a transaction: its inputs, its outputs, and the entries of what the inputs spend
type PublicParts = (Vec<TransactionInput>, Vec<TransactionOutput>, Vec<UtxoEntry>);

/// What a plan does in a token's market
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarketMove {
    /// Launches the token into its market
    Launch,
    /// Buys from it: the tokens come to the wallet
    Buy(Trade),
    /// Sells into it: the coins come to the wallet
    Sell(Trade),
    /// Pays its fees out, to the platform and to whoever launched the token
    Payout(Payout),
    /// Moves coins or tokens into or out of a market launched beside the supply, as its keeper:
    /// the market as the move leaves it
    Keeper(Market),
}

/// A token payment worked out but not yet built: what it spends and what it costs
#[derive(Clone, Debug)]
pub struct TokenPlan {
    pub token: Hash,
    pub descriptor: Descriptor,
    /// Which side of the token it is paid from. A launch pays the supply to the public side.
    pub source: Source,
    pub destination: Destination,
    /// In the token's smallest unit. For a trade, the tokens bought or sold.
    pub amount: u64,
    /// The fee of this transaction, in sompi. See `first` for what may come on top.
    pub fee: u64,
    /// Coins that leave the wallet besides the fee, to sit under the holdings this makes, in sompi.
    /// Negative for coins that come back to it from under the holdings it spends. For a trade that
    /// is the coins of the trade as well: what a buy pays, what a sale brings.
    pub coins: i64,
    /// What it does in the token's market, where it does anything there
    pub market: Option<MarketMove>,
    /// A payment of coins the wallet has to make before this one: to the address that owns the
    /// tokens, which has no coins to open them with. This plan is then a forecast, worked out as if
    /// those coins were there, and cannot be built. Once the first payment is on the chain the
    /// wallet plans again and gets the one it can build.
    pub first: Option<Plan>,
    launch: bool,
    /// Whether it moves the token's market as its keeper: the coins that open it are then at the
    /// address that launched the token
    keeper: bool,
    /// A few bytes for whoever is paid, in the open: only on a payment with no private side
    note: Vec<u8>,
    /// The token's holdings it spends: the wallet's own, then reserves
    holdings: Vec<(TransactionOutpoint, Holding)>,
    /// The holdings it makes, each with the coins it sits on
    outputs: Vec<(TokenState, u64)>,
    /// Coins it pays right after those: the fees of a market, to whom they are owed; or, where it
    /// makes private tokens public for the wallet to spend right after, the coin beside them that
    /// opens them ([`Wallet::plan_token_opening`])
    payments: Vec<(ScriptPublicKey, u64)>,
    /// The public coins it spends. Where it spends a holding of the wallet's, the first is at the
    /// address that owns that holding.
    utxos: Vec<(TransactionOutpoint, Utxo)>,
    /// Public coins that come back, and where to
    change: u64,
    change_script: Option<ScriptPublicKey>,
    /// The private notes of the token it spends, and what comes back of them
    token_notes: Vec<OwnedNote>,
    token_change: u64,
    /// The private coins it spends, and what comes back of them
    coin_notes: Vec<OwnedNote>,
    coin_change: u64,
    /// Whether the coins that come back from under the holdings it spends go into the private
    /// balance, as one note of `coin_change`, where they would else be public change: what a sale
    /// out of the private side sells for ([`Wallet::plan_sell_private`])
    coins_to_private: bool,
}

impl TokenPlan {
    fn new(token: Hash, descriptor: Descriptor, source: Source, destination: Destination, amount: u64) -> Self {
        Self {
            token,
            descriptor,
            source,
            destination,
            amount,
            fee: 0,
            coins: 0,
            market: None,
            first: None,
            launch: false,
            keeper: false,
            note: vec![],
            holdings: vec![],
            outputs: vec![],
            payments: vec![],
            utxos: vec![],
            change: 0,
            change_script: None,
            token_notes: vec![],
            token_change: 0,
            coin_notes: vec![],
            coin_change: 0,
            coins_to_private: false,
        }
    }

    /// Whether this launches the token
    pub fn is_launch(&self) -> bool {
        self.launch
    }

    /// What a trade brings into the private balance in its own transaction, which its proof says
    /// to the unit: the coins a sale out of the private side sells for, less the fee; the tokens a
    /// buy paid by private coins buys. `None` for every other payment.
    pub fn brings_privately(&self) -> Option<u64> {
        match (&self.market, &self.destination) {
            (Some(MarketMove::Sell(_)), _) if self.coins_to_private => Some(self.coin_change),
            (Some(MarketMove::Buy(_)), Destination::Private(_)) => Some(self.amount),
            _ => None,
        }
    }

    /// What the same trade takes once this one is proven ahead of its press: what this one brings
    /// into the private balance ([`TokenPlan::brings_privately`]), where it is a buy of `id` for
    /// `amount` coins in all, or a sale of `amount` of it, as `buy` says. The trade is then worked
    /// out to bring that, where the market gives as much, and the proof goes into it as it is.
    pub fn taken_by(&self, id: Hash, buy: bool, amount: u64) -> Option<u64> {
        let same = self.token == id
            && match self.market {
                Some(MarketMove::Buy(trade)) => buy && trade.coins == amount,
                Some(MarketMove::Sell(_)) => !buy && self.amount == amount,
                _ => false,
            };
        same.then(|| self.brings_privately()).flatten()
    }

    /// Whether the payment has a private side: its transaction then takes a proof, which is most
    /// of the time it takes to send
    pub fn is_proven(&self) -> bool {
        !self.bundles().is_empty()
    }

    /// How many proofs its transaction takes: one for each private side it has, of the token and
    /// of the coins that pay for it
    #[cfg(test)]
    pub(crate) fn proofs(&self) -> usize {
        self.bundles().len()
    }

    /// Whether `other` is the same payment out of the same holdings, coins and notes: a
    /// transaction built from the one is the transaction the other would build
    pub fn same_as(&self, other: &TokenPlan) -> bool {
        let same_destination = match (&self.destination, &other.destination) {
            (Destination::Public(one), Destination::Public(two)) => one == two,
            (Destination::Private(one), Destination::Private(two)) => one == two,
            _ => false,
        };
        let outpoints = |plan: &TokenPlan| -> Vec<TransactionOutpoint> {
            plan.holdings.iter().map(|(outpoint, _)| *outpoint).chain(plan.utxos.iter().map(|(outpoint, _)| *outpoint)).collect()
        };
        let notes = |plan: &TokenPlan| -> Vec<[u8; 32]> { plan.token_notes.iter().chain(&plan.coin_notes).map(|note| note.nullifier).collect() };
        same_destination
            && (self.token, self.source, self.amount, self.fee, self.coins) == (other.token, other.source, other.amount, other.fee, other.coins)
            && (self.change, self.token_change, self.coin_change) == (other.change, other.token_change, other.coin_change)
            && self.coins_to_private == other.coins_to_private
            && (self.market, self.launch, self.keeper) == (other.market, other.launch, other.keeper)
            && self.note == other.note
            && self.outputs == other.outputs
            && self.payments == other.payments
            && self.first.is_none()
            && other.first.is_none()
            && outpoints(self) == outpoints(other)
            && notes(self) == notes(other)
    }

    /// Whether `other` pays its coins out of the same private coins in the same way: the two then
    /// carry the same coins bundle ([`ProvenCoins`]), whomever they are to
    pub fn same_coins_as(&self, other: &TokenPlan) -> bool {
        let made_of = self.coins_made_of();
        made_of.is_some() && made_of == other.coins_made_of()
    }

    /// The coin it brings to the address its tokens come to in public, to open them there: beside
    /// tokens made public ([`Wallet::plan_token_opening`]). 0 for every other plan. It stays the
    /// wallet's.
    pub(crate) fn opening_coin(&self) -> u64 {
        match (self.source, &self.market) {
            (Source::Private, None) | (_, Some(MarketMove::Buy(_))) => {
                self.payments.iter().fold(0u64, |total, (_, coins)| total.saturating_add(*coins))
            }
            _ => 0,
        }
    }

    /// The fees of everything the payment takes: its own, and that of the payment before it
    pub fn fees(&self) -> u64 {
        self.fee.saturating_add(self.first.as_ref().map_or(0, |first| first.fee))
    }

    /// The coins under the holdings it makes and the coins it pays out, less the coins under the
    /// holdings it spends
    fn coins_under(&self) -> i64 {
        let under = |coins: u64| i64::try_from(coins).unwrap_or(i64::MAX);
        let made = self.outputs.iter().fold(0i64, |total, (_, coins)| total.saturating_add(under(*coins)));
        let paid = self.payments.iter().fold(0i64, |total, (_, coins)| total.saturating_add(under(*coins)));
        let spent = self.holdings.iter().fold(0i64, |total, (_, holding)| total.saturating_add(under(holding.coins)));
        made.saturating_add(paid).saturating_sub(spent)
    }

    /// Whether it spends a holding of the wallet's own, which coins of the owning address open
    fn opens_own(&self) -> bool {
        self.holdings.iter().any(|(_, holding)| holding.path.is_some())
    }

    /// What the payment takes out of the token's pool
    fn token_balance(&self) -> i64 {
        let amount = i64::try_from(self.amount).unwrap_or(i64::MAX);
        match (self.source, &self.destination) {
            (Source::Public, Destination::Private(_)) => amount.saturating_neg(),
            (Source::Private, Destination::Public(_)) => amount,
            _ => 0,
        }
    }

    /// What the payment takes out of the coin's pool: its fee, and the coins the holdings it makes
    /// sit on. Less than nothing where coins come back into the pool, as what a sale out of the
    /// private side sells for does, less its fee.
    fn coin_balance(&self) -> i64 {
        let fee = i64::try_from(self.fee).unwrap_or(i64::MAX);
        if self.coins_to_private { fee.saturating_add(self.coins) } else { fee.saturating_add(self.coins.max(0)) }
    }

    /// Whether it pays out of the private side of the token to a private address
    fn between_private(&self) -> bool {
        self.source == Source::Private && matches!(self.destination, Destination::Private(_))
    }

    /// The bundles of the payment's transaction, in the order its payload lists them: the pool, how
    /// many actions, and what it takes out of the pool. A bundle has an action for every note it
    /// spends, and no fewer than a bundle of its kind has ([`bundle_of`]); the notes it makes fit
    /// in those. The bundle of the coins is of one kind whoever is paid: it is proven before that
    /// is known ([`ProvenCoins`]).
    fn bundles(&self) -> Vec<(Hash, usize, i64)> {
        let mut bundles = Vec::new();
        if !self.coin_notes.is_empty() || self.coins_to_private {
            bundles.push((COIN_POOL, self.coin_notes.len().max(bundle_of(false).1), self.coin_balance()));
        }
        let to_private = matches!(self.destination, Destination::Private(_));
        if !self.launch && (self.source == Source::Private || to_private) {
            bundles.push((self.token, self.token_notes.len().max(bundle_of(self.between_private()).1), self.token_balance()));
        }
        bundles
    }

    /// What the bundle that pays this payment's coins is made of: the private coins it spends, what
    /// comes back of them, and what it takes out of the coin's pool. Nothing of whom the payment
    /// is to, and of its amount only what that does to the fee. For a sale whose coins go into the
    /// private balance: no coins it spends, and the note they make. `None` for a payment that has
    /// no private coins.
    fn coins_made_of(&self) -> Option<CoinsMadeOf> {
        (!self.coin_notes.is_empty() || self.coins_to_private).then(|| CoinsMadeOf {
            notes: self.coin_notes.iter().map(|note| note.nullifier).collect(),
            change: self.coin_change,
            takes_out: self.coin_balance(),
        })
    }

    /// What the bundle that takes this payment's tokens out of their private side is made of: the
    /// notes it spends, what comes back of them, and what it takes out of the token's pool.
    /// Nothing of where the tokens go from there: the address they are made public at, or the
    /// market they are sold into, and what that pays for them. For a buy whose tokens go into the
    /// private side: the note they make, and nothing of the market they come out of. `None` for
    /// every other payment (one to a private address makes a note for whoever is paid, which is
    /// the payment's own).
    fn tokens_made_of(&self) -> Option<TokensMadeOf> {
        let made_public = self.source == Source::Private && matches!(self.destination, Destination::Public(_));
        if made_public && !self.launch && !self.token_notes.is_empty() {
            return Some(TokensMadeOf {
                token: self.token,
                notes: self.token_notes.iter().map(|note| note.nullifier).collect(),
                change: self.token_change,
                takes_out: self.token_balance(),
                to: None,
            });
        }
        match (&self.destination, &self.market) {
            (Destination::Private(to), Some(MarketMove::Buy(_))) if self.token_notes.is_empty() => Some(TokensMadeOf {
                token: self.token,
                notes: vec![],
                change: 0,
                takes_out: self.token_balance(),
                to: Some((to.address.to_raw_address_bytes().to_vec(), to.memo.clone())),
            }),
            _ => None,
        }
    }

    /// Whether `other` takes the same tokens out of the private side in the same way: the two
    /// then carry the same tokens bundle ([`ProvenTokens`])
    pub fn same_tokens_as(&self, other: &TokenPlan) -> bool {
        let made_of = self.tokens_made_of();
        made_of.is_some() && made_of == other.tokens_made_of()
    }

    /// Whether every proof of its transaction can be made apart from the transaction itself, each
    /// by what its bundle is made of ([`ProvenCoins`], [`ProvenTokens`]): what is proven ahead
    /// then stays good when the rest changes, as a trade's market does between its price and the
    /// press. Not so for a payment whose token bundle makes a note for whoever is paid.
    pub fn proves_in_parts(&self) -> bool {
        let bundles = self.bundles();
        !bundles.is_empty() && bundles.iter().all(|(pool, _, _)| *pool == COIN_POOL || self.tokens_made_of().is_some())
    }

    /// What stands in for the payload while the fee is worked out: the same size, the amounts the
    /// chain weighs it by, and zeroes where proofs and signatures will be
    fn payload_stand_in(&self) -> Result<(SubnetworkId, Vec<u8>), Error> {
        let bundles = self.bundles();
        if bundles.is_empty() {
            return Ok((SUBNETWORK_ID_NATIVE, self.plain_payload()));
        }
        let mut payload = vec![u8::try_from(bundles.len()).map_err(|_| Error::TooLarge)?];
        for (pool, actions, balance) in bundles {
            let mut bundle = vec![0; payload_size(actions)];
            bundle[0] = u8::try_from(actions).map_err(|_| Error::TooLarge)?;
            bundle[2..10].copy_from_slice(&balance.to_le_bytes());
            payload.extend_from_slice(&pool.as_bytes());
            payload.extend_from_slice(&bundle);
        }
        Ok((SUBNETWORK_ID_SHIELDED_POOLS, payload))
    }

    /// The payload of a transaction with no private side: a launch says there what it launches, so
    /// that a wallet restored from its phrase knows the token it finds itself holding. A launch into
    /// a market says the creator's address too: it is the one the launch's change goes back to.
    fn plain_payload(&self) -> Vec<u8> {
        if self.launch {
            self.descriptor.to_launch_payload(self.change_script.as_ref())
        } else {
            note_payload(&self.note).unwrap_or_default()
        }
    }

    /// The note the payment carries; empty for none
    pub fn note(&self) -> &[u8] {
        &self.note
    }

    /// A launch is named after the first piece of coins it spends
    fn settle_launch(&mut self) {
        if let (true, Some((outpoint, _))) = (self.launch, self.utxos.first()) {
            self.descriptor.launch_outpoint = *outpoint;
            self.token = self.descriptor.id();
        }
    }
}

/// Why notes do not come to what a payment needs
enum Short {
    /// All of them together hold less
    NotEnough { available: u64 },
    /// As many as one payment spends hold less: this much
    InPieces { most: u64 },
}

/// What a bundle of private coins is made of. Two payments whose coins are made of the same carry
/// the same bundle, whatever else they do.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CoinsMadeOf {
    notes: Vec<[u8; 32]>,
    change: u64,
    takes_out: i64,
}

/// The bundle that pays the coins of a token's private payment (its fee, and the coins under what
/// it makes), built and not yet proven: see [`Wallet::prepare_coins`].
pub struct BuiltCoins {
    made_of: CoinsMadeOf,
    bundle: UnauthorizedBundle<i64>,
}

impl BuiltCoins {
    /// Proves it, which is the slow part and takes no wallet
    pub fn prove(self) -> Result<ProvenCoins, Error> {
        let bundle = prove_bundle(self.bundle, crate::proving_key()).map_err(build_error)?;
        Ok(ProvenCoins { made_of: self.made_of, bundle })
    }
}

/// The coins bundle of a token's private payment with its proof made. A payment of a token's
/// private side carries two bundles, each with a proof: one moves the token, one pays the coins.
/// The second does not depend on whom the payment is to, and hardly on how much it is, so a wallet
/// can prove it before either is known, and the payment then waits for one proof where it would
/// wait for two. It fits every payment that spends the same private coins in the same way
/// ([`Wallet::prepare_token_with`] takes it only then), and stays good for as long as those coins
/// are unspent: the root it is proven against stays one the chain knows.
#[derive(Clone)]
pub struct ProvenCoins {
    made_of: CoinsMadeOf,
    bundle: ProvenBundle,
}

impl ProvenCoins {
    /// Whether it is the coins bundle of `plan`
    pub fn fits(&self, plan: &TokenPlan) -> bool {
        plan.coins_made_of().as_ref() == Some(&self.made_of)
    }
}

/// What a bundle that takes tokens out of their private side is made of. Two payments whose tokens
/// are made of the same carry the same bundle, wherever the tokens go from there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TokensMadeOf {
    token: Hash,
    notes: Vec<[u8; 32]>,
    change: u64,
    takes_out: i64,
    /// For tokens a buy brings into the private side: the address of the note they make, and what
    /// that note says
    to: Option<(Vec<u8>, Option<Memo>)>,
}

/// The bundle that takes a payment's tokens out of their private side, built and not yet proven:
/// see [`Wallet::prepare_tokens`].
pub struct BuiltTokens {
    made_of: TokensMadeOf,
    bundle: UnauthorizedBundle<i64>,
}

impl BuiltTokens {
    /// Proves it, which is the slow part and takes no wallet
    pub fn prove(self) -> Result<ProvenTokens, Error> {
        let bundle = prove_bundle(self.bundle, crate::proving_key()).map_err(build_error)?;
        Ok(ProvenTokens { made_of: self.made_of, bundle })
    }
}

/// The tokens bundle of a payment out of a token's private side with its proof made. The proof
/// says which notes are spent and how much of the token leaves its pool, and nothing of the rest
/// of the transaction: so a sale straight out of the private side proves it as soon as its amount
/// is known, and where the market has moved by the time it is sent, or the fee has, the same proof
/// goes into the transaction as it is then. Only the signatures are made anew, which takes no
/// time. It fits every payment that takes the same notes out in the same way
/// ([`Wallet::prepare_token_with`] takes it only then), and stays good for as long as those notes
/// are unspent, as [`ProvenCoins`] does.
#[derive(Clone)]
pub struct ProvenTokens {
    made_of: TokensMadeOf,
    bundle: ProvenBundle,
}

impl ProvenTokens {
    /// Whether it is the tokens bundle of `plan`
    pub fn fits(&self, plan: &TokenPlan) -> bool {
        plan.tokens_made_of().as_ref() == Some(&self.made_of)
    }
}

/// The fewest of `notes`, largest first and no more than `limit`, that hold `needed`. Answers them
/// with what they hold.
fn pick_notes<'a>(notes: impl Iterator<Item = &'a OwnedNote>, needed: u64, limit: usize) -> Result<(Vec<OwnedNote>, u64), Short> {
    let mut notes: Vec<&OwnedNote> = notes.collect();
    notes.sort_by_key(|note| (Reverse(note.value), note.position));
    let available = notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
    if available < needed {
        return Err(Short::NotEnough { available });
    }
    let (mut picked, mut total) = (Vec::new(), 0u64);
    for note in notes.into_iter().take(limit) {
        if total >= needed && !picked.is_empty() {
            break;
        }
        total = total.saturating_add(note.value);
        picked.push(note.clone());
    }
    if total < needed {
        return Err(Short::InPieces { most: total });
    }
    Ok((picked, total))
}

/// The next step of bringing holdings of a token together so that one transaction can spend
/// `needed` of it out of `pieces` of them. `mine` is every holding, largest first: the address that
/// owns it and what it holds. Answers the address the step pays and which of `mine` it spends: two
/// of the address that holds most, or, where that address has one only, the largest of another.
/// `None` when nothing has to be brought together, or nothing can be.
pub(crate) fn gather_pick(mine: &[([u8; 32], u64)], needed: u64, pieces: usize) -> Option<([u8; 32], Vec<usize>)> {
    let mut owners: Vec<[u8; 32]> = mine.iter().map(|(owner, _)| *owner).collect();
    owners.sort_unstable();
    owners.dedup();
    // What the largest `count` holdings of an address hold together
    let held = |owner: &[u8; 32], count: usize| {
        mine.iter().filter(|(of, _)| of == owner).take(count).fold(0u64, |total, (_, amount)| total.saturating_add(*amount))
    };
    if needed == 0 || owners.iter().any(|owner| held(owner, pieces.max(1)) >= needed) {
        return None;
    }
    let home = owners.iter().copied().max_by_key(|owner| (held(owner, usize::MAX), *owner))?;
    let of_home = |home_is: bool| mine.iter().enumerate().filter(move |(_, (owner, _))| (*owner == home) == home_is).map(|(at, _)| at);
    let at_home: Vec<usize> = of_home(true).take(2).collect();
    let spent = if at_home.len() == 2 { at_home } else { of_home(false).take(1).collect() };
    (!spent.is_empty()).then_some((home, spent))
}

impl Wallet {
    /// The script of the wallet's address that the holdings of a token name as `owner`
    fn owner_script(&self, owner: &[u8; 32]) -> Option<ScriptPublicKey> {
        self.scripts.keys().find(|script| owner_of(script) == *owner).cloned()
    }

    /// Works out the launch of a token: `supply` of it, in its smallest unit, all held by the wallet's
    /// current public address. No more can ever be made.
    pub fn plan_token_launch(&self, name: &str, ticker: &str, decimals: u8, supply: u64, feerate: f64) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let address = self.public_address();
        let owner_script = pay_to_address_script(&address);
        let descriptor = Descriptor {
            launch_outpoint: COINS_TO_COME,
            launch_coins: CARRY,
            supply,
            launch_owner: owner_of(&owner_script),
            decimals,
            ticker: ticker.to_owned(),
            name: name.to_owned(),
            extra: [0; 32],
            creator: [0; 32],
            creator_fee_bps: 0,
            virtual_coins: 0,
            virtual_tokens: 0,
            pool_coins: 0,
        };
        descriptor.check()?;
        let mut plan = TokenPlan::new(descriptor.id(), descriptor, Source::Public, Destination::Public(address), supply);
        plan.launch = true;
        plan.outputs = plan.descriptor.launch_states();
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &owner_script, feerate)?;
        Ok(plan)
    }

    /// Works out the launch of a token with a market beside its supply: `supply` of it, in its
    /// smallest unit, all held by the wallet's current public address, and a market that holds
    /// `pool_coins` (in sompi) and none of the token. The market sells those coins for the token, and
    /// starts at a price of `virtual_tokens` (in the token's smallest unit) for all of them: no coin
    /// in it ever sells for less. Nobody can take the coins back out but by paying the token in.
    ///
    /// This is the launch of a token that stands for something kept elsewhere (a dollar coin on
    /// another chain): whoever keeps it holds the supply and hands tokens out as it comes in. The
    /// wallet's address is the token's creator, and asks no part of the market's fees.
    pub fn plan_pool_launch(
        &self,
        name: &str,
        ticker: &str,
        decimals: u8,
        supply: u64,
        pool_coins: u64,
        virtual_tokens: u64,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let address = self.public_address();
        let owner_script = pay_to_address_script(&address);
        let descriptor = Descriptor {
            launch_outpoint: COINS_TO_COME,
            launch_coins: CARRY,
            supply,
            launch_owner: owner_of(&owner_script),
            decimals,
            ticker: ticker.to_owned(),
            name: name.to_owned(),
            extra: [0; 32],
            creator: owner_of(&owner_script),
            creator_fee_bps: 0,
            virtual_coins: 0,
            virtual_tokens,
            pool_coins,
        };
        descriptor.check()?;
        if self.is_dust(pool_coins) {
            return Err(Error::TradeTooSmall);
        }
        let mut plan = TokenPlan::new(descriptor.id(), descriptor, Source::Public, Destination::Public(address), supply);
        plan.launch = true;
        plan.market = Some(MarketMove::Launch);
        plan.outputs = plan.descriptor.launch_states();
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &owner_script, feerate)?;
        Ok(plan)
    }

    /// Works out the launch of a token into a market of its own: the whole supply goes there, with
    /// the coins of `terms`, and trades against coins from then on. The wallet's current public
    /// address is the token's creator: its part of the market's fees is paid there.
    pub fn plan_market_launch(&self, name: &str, ticker: &str, terms: &Terms, feerate: f64) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let address = self.public_address();
        let creator_script = pay_to_address_script(&address);
        let descriptor = Descriptor {
            launch_outpoint: COINS_TO_COME,
            launch_coins: terms.coins,
            supply: terms.supply,
            launch_owner: MARKET,
            decimals: terms.decimals,
            ticker: ticker.to_owned(),
            name: name.to_owned(),
            extra: terms.extra,
            creator: owner_of(&creator_script),
            creator_fee_bps: terms.creator_fee_bps,
            virtual_coins: terms.virtual_coins,
            virtual_tokens: 0,
            pool_coins: 0,
        };
        descriptor.check()?;
        if self.is_dust(terms.coins) {
            return Err(Error::TradeTooSmall);
        }
        let mut plan = TokenPlan::new(descriptor.id(), descriptor, Source::Public, Destination::Public(address), 0);
        plan.launch = true;
        plan.market = Some(MarketMove::Launch);
        plan.outputs = plan.descriptor.launch_states();
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &creator_script, feerate)?;
        Ok(plan)
    }

    /// Works out the creator's own first buy, for `coins` in all: a transaction that spends the
    /// market straight out of `launch`, before the launch is on the chain. Sent right after the
    /// launch, it is in the market before anyone else can be. It is paid from what the launch gives
    /// back and from the coins the launch leaves alone.
    ///
    /// [`Wallet::has_landed_token`] of this plan says nothing until the launch itself has landed.
    pub fn plan_first_buy(&self, launch: &TokenPlan, coins: u64, feerate: f64) -> Result<TokenPlan, Error> {
        let market = Market::at_launch(&launch.descriptor).filter(|_| launch.launch).ok_or(Error::NoMarket)?;
        let launched_in = self.prepare_token(launch)?.transaction.id();
        // Where the launch makes the market, and what it makes it as
        let market_output = launch.descriptor.market_output().ok_or(Error::NoMarket)?;
        let made = launch.descriptor.launch_states();
        let (state, under) = usize::try_from(market_output).ok().and_then(|index| made.get(index).copied()).ok_or(Error::NoMarket)?;
        let holding = Holding { token: launch.token, state, coins: under, daa_score: self.state.daa_score, path: None };
        // What the launch gives back comes right after the holdings it makes
        let back_output = u32::try_from(made.len()).map_err(|_| Error::TooLarge)?;
        let mut from = Vec::new();
        if let (true, Some(script)) = (launch.change > 0, &launch.change_script) {
            let path = *self.scripts.get(script).ok_or(Error::Build("change at an address of another wallet".into()))?;
            let back = Utxo {
                amount: launch.change,
                script_public_key: script.clone(),
                daa_score: self.state.daa_score,
                is_coinbase: false,
                path,
            };
            from.push((TransactionOutpoint::new(launched_in, back_output), back));
        }
        from.extend(
            self.spendable_utxos().into_iter().filter(|(outpoint, _)| !launch.utxos.iter().any(|(spent, _)| spent == outpoint)),
        );
        let at = (TransactionOutpoint::new(launched_in, market_output), holding, market);
        self.plan_buy_at(launch.token, launch.descriptor.clone(), at, coins, Some(&from), feerate)
    }

    /// The market a trade is worked out on: `at` where the caller has a newer one than the wallet's
    /// last block had ([`Wallet::newest_market`]), else that one
    pub(crate) fn market_to_trade(&self, id: Hash, at: Option<&MarketAt>) -> Result<(Descriptor, MarketAt), Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        let at = at.filter(|(_, holding, _)| holding.token == id).cloned().or_else(|| self.market(id)).ok_or(Error::NoMarket)?;
        Ok((descriptor, at))
    }

    /// Works out a buy in a token's market that pays `coins` in all, the market's fee included: the
    /// most tokens they buy on the market `at`, or on the market as of the wallet's last block
    pub fn plan_buy(&self, id: Hash, coins: u64, at: Option<&MarketAt>, feerate: f64) -> Result<TokenPlan, Error> {
        let (descriptor, at) = self.market_to_trade(id, at)?;
        self.plan_buy_at(id, descriptor, at, coins, None, feerate)
    }

    /// A buy from the market `at`. `from` are the coins to pay with, where they are not simply the
    /// wallet's own as the chain has them.
    fn plan_buy_at(
        &self,
        id: Hash,
        descriptor: Descriptor,
        at: (TransactionOutpoint, Holding, Market),
        coins: u64,
        from: Option<&[(TransactionOutpoint, Utxo)]>,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if coins == 0 {
            return Err(Error::ZeroAmount);
        }
        let (outpoint, holding, market) = at;
        // A market that holds none of the token has none to give for any coins: said as what it is,
        // not as too little paid
        let trade = market.buy(coins).ok_or_else(|| match market.trading() {
            0 => Error::MarketHoldsNone(descriptor.ticker.clone()),
            _ => Error::TradeTooSmall,
        })?;
        let bought = i64::try_from(trade.tokens).map_err(|_| Error::TooLarge)?;
        // What is bought goes onto the largest holding the wallet has of the token, where there are
        // coins at its address to open it with: one piece is one sale later. Else it is a holding
        // of its own, at the wallet's current address.
        let spendable = if from.is_some() { vec![] } else { self.spendable_utxos() };
        let mut mine: Vec<(TransactionOutpoint, Holding, ScriptPublicKey)> = self
            .spendable_holdings(id)
            .filter_map(|(outpoint, holding)| Some((*outpoint, holding.clone(), self.owner_script(&holding.state.owner)?)))
            .filter(|(_, _, script)| spendable.iter().any(|(_, utxo)| utxo.script_public_key == *script))
            .collect();
        mine.sort_by_key(|(outpoint, holding, _)| (holding.state.amount, outpoint.transaction_id.as_bytes(), outpoint.index));
        let mine = mine.pop();
        let owner_script =
            mine.as_ref().map_or_else(|| pay_to_address_script(&self.public_address()), |(_, _, script)| script.clone());
        let address = extract_script_pub_key_address(&owner_script, self.keys.network.into()).map_err(build_error)?;
        let held = mine.as_ref().map_or(0, |(_, holding, _)| holding.state.amount);

        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(address), trade.tokens);
        plan.market = Some(MarketMove::Buy(trade));
        plan.holdings = vec![(outpoint, holding)];
        plan.holdings.extend(mine.map(|(outpoint, holding, _)| (outpoint, holding)));
        let holds = TokenState::new(held.checked_add(bought).ok_or(Error::TooLarge)?, owner_of(&owner_script));
        plan.outputs = vec![(trade.next.state(), trade.next.coins), (holds, CARRY)];
        plan.coins = plan.coins_under();
        match from {
            Some(coins) => {
                plan.change_script = Some(owner_script);
                self.fund_from(&mut plan, coins, feerate)?;
            }
            None => self.fund_public(&mut plan, &owner_script, feerate)?,
        }
        Ok(plan)
    }

    /// Works out a sale of `tokens` into the token's market: the most coins they sell for on the
    /// market `at`, or on the market as of the wallet's last block. The coins come to the address
    /// that held the tokens.
    pub fn plan_sell(&self, id: Hash, tokens: u64, at: Option<&MarketAt>, feerate: f64) -> Result<TokenPlan, Error> {
        let (descriptor, (outpoint, holding, market)) = self.market_to_trade(id, at)?;
        if tokens == 0 {
            return Err(Error::ZeroAmount);
        }
        let sold = i64::try_from(tokens).map_err(|_| Error::TooLarge)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(self.public_address()), tokens);
        // The market and one holding are all a transaction of a token spends: the sale comes out of
        // one of the wallet's holdings that holds it
        let mine = self.pick_holdings(&plan, false)?;
        let (owner, held) = mine.first().map(|(_, holding)| (holding.state.owner, holding.state.amount)).ok_or(Error::UnknownToken)?;
        let trade = market.sell(tokens).ok_or(Error::TradeTooSmall)?;
        let owner_script = self.owner_script(&owner).ok_or(Error::Build("a holding of no address of this wallet".into()))?;
        plan.destination =
            Destination::Public(extract_script_pub_key_address(&owner_script, self.keys.network.into()).map_err(build_error)?);
        plan.market = Some(MarketMove::Sell(trade));
        plan.holdings = vec![(outpoint, holding)];
        plan.holdings.extend(mine);
        plan.outputs = vec![(trade.next.state(), trade.next.coins)];
        if held > sold {
            plan.outputs.push((TokenState::new(held.saturating_sub(sold), owner), CARRY));
        }
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &owner_script, feerate)?;
        Ok(plan)
    }

    /// Works out a sale of `tokens` straight out of the private side of the token into its market,
    /// in one transaction. The tokens leave the token's pool, which one of its reserves answers
    /// for, and go into the market; the coins they sell for go into the wallet's private balance,
    /// less the fee, which they pay. The wallet spends no coins for it, and no address of its own
    /// is in it: it is one transaction with two proofs, one of the tokens that leave the private
    /// side and one of the coins that come into it. Making the tokens public first and selling
    /// them after was two transactions, each waiting for its block, and left what they sold for
    /// at a public address.
    ///
    /// The chain holds it to the same rules: a reserve gives up exactly what leaves the pool, the
    /// market takes it at its price, and the transaction is signed by the notes it spends.
    ///
    /// `taking`: what a proof made before the press puts into the private balance
    /// ([`TokenPlan::brings_privately`]). Where the market still gives that much, and no more than
    /// a little over it ([`TAKES_WHAT_WAS_PROVEN_WITHIN`]), the sale brings that and leaves the
    /// rest in the market, and the proof goes as it was made.
    ///
    /// An error where it does not go this way: the notes one payment spends do not hold `tokens`,
    /// no one reserve does, or they sell for no more than the fee. The sale then goes as it did
    /// ([`Wallet::next_trade_step`]).
    pub fn plan_sell_private(&self, id: Hash, tokens: u64, at: Option<&MarketAt>, taking: Option<u64>, feerate: f64) -> Result<TokenPlan, Error> {
        let (descriptor, (outpoint, holding, market)) = self.market_to_trade(id, at)?;
        if tokens == 0 {
            return Err(Error::ZeroAmount);
        }
        let sold = i64::try_from(tokens).map_err(|_| Error::TooLarge)?;
        let most = market.sell(tokens).ok_or(Error::TradeTooSmall)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Private, Destination::Public(self.public_address()), tokens);
        plan.coins_to_private = true;
        self.take_token_notes(&mut plan, 0)?;
        // A transaction of a token spends two of its holdings at most: the market, and one reserve
        let reserve = self
            .spendable_reserves(id)
            .filter(|(_, reserve)| reserve.state.amount >= sold)
            .max_by_key(|(outpoint, reserve)| (reserve.state.amount, Reverse(outpoint.transaction_id.as_bytes()), Reverse(outpoint.index)))
            .map(|(outpoint, reserve)| (*outpoint, reserve.clone()));
        let Some((reserve_at, reserve)) = reserve else {
            let most = self.spendable_reserves(id).map(|(_, reserve)| reserve.state.amount).max().unwrap_or(0);
            let most = plan.descriptor.format(u64::try_from(most).unwrap_or(0));
            return Err(Error::ReserveInPieces { ticker: plan.descriptor.ticker.clone(), most });
        };
        let left = (TokenState::reserve(reserve.state.amount.saturating_sub(sold), id), reserve.coins);
        plan.holdings = vec![(outpoint, holding), (reserve_at, reserve)];
        // The fee is of what the transaction is made of, not of its amounts: what the most the
        // sale brings is worked out on is what bringing less is too. Asked again on the market as
        // that leaves it, in case the room its outputs take says otherwise.
        let mut trade = most;
        for _ in 0..4 {
            // The market goes on as the first of the token's outputs
            plan.market = Some(MarketMove::Sell(trade));
            plan.outputs = vec![(trade.next.state(), trade.next.coins), left];
            plan.coins = plan.coins_under();
            let fee = (self.token_fee_mass(&plan)? as f64 * feerate).ceil() as u64;
            let brings = trade.coins.checked_sub(fee).filter(|brings| *brings > 0).ok_or(Error::TradeTooSmall)?;
            if fee == plan.fee && brings == plan.coin_change {
                return Ok(plan);
            }
            (plan.fee, plan.coin_change) = (fee, brings);
            let wanted = taking.filter(|taking| takes_what_was_proven(*taking, most.coins.saturating_sub(fee)));
            match wanted.and_then(|taking| market.sell_taking(tokens, taking.saturating_add(fee))) {
                Some(taken) => trade = taken,
                None if trade == most => return Ok(plan),
                None => trade = most,
            }
        }
        // The fee would not settle on the share that was proven: the most it sells for, proven anew
        plan.market = Some(MarketMove::Sell(most));
        plan.outputs = vec![(most.next.state(), most.next.coins), left];
        plan.coins = plan.coins_under();
        let fee = (self.token_fee_mass(&plan)? as f64 * feerate).ceil() as u64;
        plan.coin_change = most.coins.checked_sub(fee).filter(|brings| *brings > 0).ok_or(Error::TradeTooSmall)?;
        plan.fee = fee;
        Ok(plan)
    }

    /// Works out a buy in a token's market paid straight out of the private coins, in one
    /// transaction: they pay the market and the fee, and the tokens go into the token's private
    /// side, to the wallet's private address. The largest of the token's reserves answers for
    /// them; where the token has none, the buy opens its first, on [`RESERVE_COINS`] of the
    /// private coins. Two proofs, one of the coins that leave the private balance and one of the
    /// tokens that come into the private side, and no address of the wallet's in it. Bringing the
    /// coins to a public address first was a transaction more and a block to wait for, and left
    /// what was bought at that address.
    ///
    /// `taking`: how many tokens a proof made before the press puts into the private side
    /// ([`TokenPlan::brings_privately`]). Where the market still gives that many for the coins, and
    /// no more than a few over ([`TAKES_WHAT_WAS_PROVEN_WITHIN`]), the buy takes that many and
    /// leaves the rest in the market, and the proof goes as it was made.
    ///
    /// An error where the private coins do not hold it in the notes one payment spends: the buy
    /// then goes as it did ([`Wallet::next_trade_step`]).
    pub fn plan_buy_private(&self, id: Hash, coins: u64, at: Option<&MarketAt>, taking: Option<u64>, feerate: f64) -> Result<TokenPlan, Error> {
        let (descriptor, (outpoint, holding, market)) = self.market_to_trade(id, at)?;
        if coins == 0 {
            return Err(Error::ZeroAmount);
        }
        let most = market.buy(coins).ok_or_else(|| match market.trading() {
            0 => Error::MarketHoldsNone(descriptor.ticker.clone()),
            _ => Error::TradeTooSmall,
        })?;
        let trade = taking.filter(|taking| takes_what_was_proven(*taking, most.tokens)).and_then(|taking| market.buy_taking(coins, taking)).unwrap_or(most);
        let bought = i64::try_from(trade.tokens).map_err(|_| Error::TooLarge)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, self.own_destination(Source::Public), trade.tokens);
        plan.market = Some(MarketMove::Buy(trade));
        // What is bought is added to the token's largest reserve, as a payment into the private
        // side is, and makes the token's first where it has none
        let reserve = self
            .spendable_reserves(id)
            .max_by_key(|(outpoint, reserve)| (reserve.state.amount, Reverse(outpoint.transaction_id.as_bytes()), Reverse(outpoint.index)))
            .map(|(outpoint, reserve)| (*outpoint, reserve.clone()));
        let (reserved, under) = reserve.as_ref().map_or((0, RESERVE_COINS), |(_, reserve)| (reserve.state.amount, reserve.coins));
        plan.holdings = vec![(outpoint, holding)];
        plan.holdings.extend(reserve);
        // The market goes on as the first of the token's outputs
        plan.outputs = vec![
            (trade.next.state(), trade.next.coins),
            (TokenState::reserve(reserved.checked_add(bought).ok_or(Error::TooLarge)?, id), under),
        ];
        plan.coins = plan.coins_under();
        let notes: Vec<OwnedNote> = self.spendable_notes().cloned().collect();
        self.fund_private_from(&mut plan, &notes, feerate)?;
        Ok(plan)
    }

    /// Works out paying the fees of a token's market out: to the platform and to whoever launched
    /// the token. Anyone may; whoever does pays the transaction's fee. The fees of a market launched
    /// beside the supply are tokens, all the platform's: they become a holding at its address, on a
    /// coin of whoever pays them out.
    pub fn plan_payout(&self, id: Hash, at: Option<&MarketAt>, feerate: f64) -> Result<TokenPlan, Error> {
        let (descriptor, (outpoint, holding, market)) = self.market_to_trade(id, at)?;
        let payout = market.payout().ok_or(Error::NoFeesOwed)?;
        let mut payments = vec![];
        let mut outputs = vec![(payout.next.state(), payout.next.coins)];
        if market.fees_in_tokens() {
            let paid = i64::try_from(payout.platform).map_err(|_| Error::TooLarge)?;
            outputs.push((TokenState::new(paid, owner_of(&platform_script())), CARRY));
        } else {
            payments.push((platform_script(), payout.platform));
            if payout.creator > 0 {
                // The creator is this wallet, or the launch said where to pay
                let known = || self.state.tokens.creators.get(&id).cloned();
                let creator = self.owner_script(&descriptor.creator).or_else(known).ok_or(Error::UnknownCreator)?;
                payments.push((creator, payout.creator));
            }
            if payments.iter().any(|(_, coins)| self.is_dust(*coins)) {
                return Err(Error::FeesTooSmall);
            }
        }
        let address = self.public_address();
        let own_script = pay_to_address_script(&address);
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(address), 0);
        plan.market = Some(MarketMove::Payout(payout));
        plan.holdings = vec![(outpoint, holding)];
        plan.outputs = outputs;
        plan.payments = payments;
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &own_script, feerate)?;
        Ok(plan)
    }

    /// Works out a move of a market launched beside its supply by the wallet that launched it, its
    /// keeper: `coins` (in sompi) go into the market, or come out of it where they are less than
    /// nothing, and `tokens_out` of the tokens that trade in it come out. Nothing is traded and no
    /// fee is left: the keeper put the market's coins there and may take them back, and the tokens
    /// paid in for them. The fees owed stay in it, for the platform. What comes out goes to the
    /// address that launched the token. No other wallet can, and no other kind of market has a keeper.
    pub fn plan_pool_move(
        &self,
        id: Hash,
        coins: i64,
        tokens_out: u64,
        at: Option<&MarketAt>,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        let (descriptor, (outpoint, holding, market)) = self.market_to_trade(id, at)?;
        let keeper_script = self.owner_script(&descriptor.creator).filter(|_| descriptor.virtual_tokens > 0).ok_or(Error::NoKeeper)?;
        if coins == 0 && tokens_out == 0 {
            return Err(Error::ZeroAmount);
        }
        // The fees owed stay owed, and they are tokens of the market's that do not trade
        let trading = market.trading().checked_sub(tokens_out).ok_or(Error::TradeTooSmall)?;
        let tokens = trading.checked_add(market.fees).ok_or(Error::TooLarge)?;
        let reserve = if coins >= 0 {
            market.coins.checked_add(coins.unsigned_abs()).ok_or(Error::TooLarge)?
        } else {
            market.coins.checked_sub(coins.unsigned_abs()).ok_or(Error::TradeTooSmall)?
        };
        // The market goes on as an output of its own, so it keeps the one coin any holding sits on
        let next = Market { tokens, coins: reserve, ..market };
        if next.coins < CARRY {
            return Err(Error::TradeTooSmall);
        }
        let address = extract_script_pub_key_address(&keeper_script, self.keys.network.into()).map_err(build_error)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(address), tokens_out);
        plan.keeper = true;
        plan.market = Some(MarketMove::Keeper(next));
        plan.holdings = vec![(outpoint, holding)];
        plan.outputs = vec![(next.state(), next.coins)];
        if tokens_out > 0 {
            let out = i64::try_from(tokens_out).map_err(|_| Error::TooLarge)?;
            plan.outputs.push((TokenState::new(out, plan.descriptor.creator), CARRY));
        }
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &keeper_script, feerate)?;
        Ok(plan)
    }

    /// The keeper's move that leaves the price where it is: `tokens_out` of the tokens that trade
    /// come out of the market, and with them the share of its coins that keeps one priced in the
    /// other as it was ([`Market::coins_beside`]). The market is as it was, only shallower.
    pub fn plan_pool_level(&self, id: Hash, tokens_out: u64, at: Option<&MarketAt>, feerate: f64) -> Result<TokenPlan, Error> {
        let (_, (_, _, market)) = self.market_to_trade(id, at)?;
        let coins = market.coins_beside(tokens_out).ok_or(Error::TradeTooSmall)?;
        let coins = i64::try_from(coins).map_err(|_| Error::TooLarge)?;
        self.plan_pool_move(id, coins.saturating_neg(), tokens_out, at, feerate)
    }

    /// Works out a payment of a token: which holdings or notes it spends, and the fee at `feerate`
    /// sompi per gram of mass. `amount` is in the token's smallest unit.
    pub fn plan_token(
        &self,
        id: Hash,
        source: Source,
        destination: Destination,
        amount: u64,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        self.plan_token_with(id, source, destination, amount, &[], feerate)
    }

    /// Works out a public payment of a token that carries `note`: up to [`MAX_NOTE_LEN`] bytes
    /// for whoever is paid, which anyone can read. It is paid out of the wallet's public holdings.
    /// The keeper of a token that stands for something kept elsewhere reads there where to pay
    /// that something out.
    pub fn plan_token_noted(
        &self,
        id: Hash,
        to: kaspa_addresses::Address,
        amount: u64,
        note: &[u8],
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if note_payload(note).is_none() {
            return Err(Error::BadNote);
        }
        self.plan_token_with(id, Source::Public, Destination::Public(to), amount, note, feerate)
    }

    fn plan_token_with(
        &self,
        id: Hash,
        source: Source,
        destination: Destination,
        amount: u64,
        note: &[u8],
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let sent = i64::try_from(amount).map_err(|_| Error::TooLarge)?;
        let mut plan = TokenPlan::new(id, descriptor, source, destination, amount);
        plan.note = note.to_vec();
        match source {
            Source::Public => {
                let to_private = matches!(plan.destination, Destination::Private(_));
                // A payment into the private side spends the token's reserve as well, and two
                // holdings are all one transaction of a token spends
                plan.holdings = self.pick_holdings(&plan, !to_private)?;
                let held = plan.holdings.iter().fold(0i64, |total, (_, holding)| total.saturating_add(holding.state.amount));
                let owner = plan.holdings.first().map(|(_, holding)| holding.state.owner).ok_or(Error::UnknownToken)?;
                match &plan.destination {
                    Destination::Public(address) => {
                        plan.outputs.push((TokenState::new(sent, owner_of(&pay_to_address_script(address))), CARRY));
                    }
                    // What goes private is added to the token's reserve
                    Destination::Private(_) => {
                        let reserve = self
                            .spendable_reserves(id)
                            .max_by_key(|(outpoint, holding)| {
                                (holding.state.amount, outpoint.transaction_id.as_bytes(), outpoint.index)
                            })
                            .map(|(outpoint, holding)| (*outpoint, holding.clone()));
                        let (reserved, coins) =
                            reserve.as_ref().map_or((0, RESERVE_COINS), |(_, reserve)| (reserve.state.amount, reserve.coins));
                        plan.outputs.push((TokenState::reserve(reserved.checked_add(sent).ok_or(Error::TooLarge)?, id), coins));
                        plan.holdings.extend(reserve);
                    }
                }
                // What the payment leaves of the holdings stays with the address that had them
                if held > sent {
                    plan.outputs.push((TokenState::new(held.saturating_sub(sent), owner), CARRY));
                }
                plan.coins = plan.coins_under();
                let owner_script = self.owner_script(&owner).ok_or(Error::Build("a holding of no address of this wallet".into()))?;
                self.fund_public(&mut plan, &owner_script, feerate)?;
            }
            Source::Private => self.spend_private(&mut plan, 0, feerate)?,
        }
        Ok(plan)
    }

    /// Picks the notes and the reserves a payment out of the private side spends, and finds its
    /// coins. `came`: as much more of the token as will have come to the private side out of the
    /// wallet's public one by then, in one note, with the token's reserve that much larger; the
    /// plan is then a forecast and cannot be built.
    fn spend_private(&self, plan: &mut TokenPlan, came: u64, feerate: f64) -> Result<(), Error> {
        self.take_private_tokens(plan, came)?;
        self.fund_private(plan, feerate)
    }

    /// The notes a payment out of the private side of a token spends, and what comes back of
    /// them. `came`: as for `spend_private`.
    fn take_token_notes(&self, plan: &mut TokenPlan, came: u64) -> Result<(), Error> {
        let (id, amount) = (plan.token, plan.amount);
        let ticker = plan.descriptor.ticker.clone();
        let to_come = (came > 0)
            .then(|| OwnedNote { recipient: vec![], value: came, rho: [0; 32], rseed: [0; 32], position: u64::MAX, nullifier: NOTE_TO_COME });
        let picked = pick_notes(self.spendable_token_notes(id).chain(to_come.iter()), amount, MAX_TOKEN_SPENDS);
        let (notes, total) = picked.map_err(|short| match short {
            Short::NotEnough { available } => Error::NotEnoughToken {
                ticker: ticker.clone(),
                needed: plan.descriptor.format(amount),
                available: plan.descriptor.format(available),
            },
            Short::InPieces { most } => Error::TokenInPieces { ticker: ticker.clone(), most: plan.descriptor.format(most) },
        })?;
        plan.token_notes = notes;
        plan.token_change = total.saturating_sub(amount);
        Ok(())
    }

    /// All of a payment out of the private side of a token but its coins: the notes it spends,
    /// and where it pays to a public address, the reserves that comes out of and the holding it
    /// makes there. `came`: as for `spend_private`.
    fn take_private_tokens(&self, plan: &mut TokenPlan, came: u64) -> Result<(), Error> {
        let (id, amount) = (plan.token, plan.amount);
        let sent = i64::try_from(amount).map_err(|_| Error::TooLarge)?;
        let ticker = plan.descriptor.ticker.clone();
        self.take_token_notes(plan, came)?;
        // What comes out of the private side comes out of the token's reserves: the largest,
        // or the two largest where one does not hold enough
        if let Destination::Public(address) = &plan.destination {
            let mut reserves: Vec<(TransactionOutpoint, Holding)> =
                self.spendable_reserves(id).map(|(outpoint, holding)| (*outpoint, holding.clone())).collect();
            reserves.sort_by_key(|(outpoint, holding)| (Reverse(holding.state.amount), outpoint.transaction_id.as_bytes(), outpoint.index));
            // What comes over goes into the largest reserve, or makes the token's first
            if let Ok(came @ 1..) = i64::try_from(came) {
                match reserves.first_mut() {
                    Some((_, reserve)) => reserve.state.amount = reserve.state.amount.saturating_add(came),
                    None => {
                        let state = TokenState::reserve(came, id);
                        reserves.push((TOKENS_TO_COME, Holding { token: id, state, coins: RESERVE_COINS, daa_score: 0, path: None }));
                    }
                }
            }
            let one_holds_it = reserves.first().is_some_and(|(_, reserve)| reserve.state.amount >= sent);
            reserves.truncate(if one_holds_it { 1 } else { 2 });
            let reserved = reserves.iter().fold(0i64, |total, (_, reserve)| total.saturating_add(reserve.state.amount));
            if reserved < sent {
                let most = plan.descriptor.format(u64::try_from(reserved).unwrap_or(0));
                return Err(Error::ReserveInPieces { ticker, most });
            }
            let coins = reserves.iter().fold(0u64, |total, (_, reserve)| total.saturating_add(reserve.coins));
            plan.outputs.push((TokenState::reserve(reserved.saturating_sub(sent), id), coins));
            plan.outputs.push((TokenState::new(sent, owner_of(&pay_to_address_script(address))), CARRY));
            plan.holdings = reserves;
        }
        plan.coins = plan.coins_under();
        Ok(())
    }

    /// A payment that makes `amount` of a token public at the wallet's own address `home`, with a
    /// coin of `opens` beside it there, out of the private coins that pay its fee. What is made
    /// public is spent right after, by a trade or a payment its owner opens with a coin of that
    /// address (`Opened::ByOwner`): with the coin in the same payment, that one need not wait for
    /// a payment of its own that brings it, which out of the private balance is one proof more and
    /// one block more.
    pub(crate) fn plan_token_opening(
        &self,
        id: Hash,
        home: kaspa_addresses::Address,
        amount: u64,
        opens: u64,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let mut plan = TokenPlan::new(id, descriptor, Source::Private, Destination::Public(home.clone()), amount);
        // Out of the private coins with the fee and the coins under the holding: `spend_private`
        // counts it in the plan's coins
        plan.payments.push((pay_to_address_script(&home), opens));
        self.spend_private(&mut plan, 0, feerate)?;
        Ok(plan)
    }

    /// A payment that makes `amount` of a token public at the wallet's own address `home`, its fee
    /// and the coin under the holding it makes paid by the coins at `home`, which keeps their
    /// change. It has no coins bundle: one proof, where paying out of the private coins takes two,
    /// and none to wait for where those are short. What is made public there is spent right after
    /// by that address's owner, opened by that change, so the coins say of it nothing that the
    /// trade or the payment after it does not. An error where the address does not hold enough to
    /// pay it and keep a coin that opens it ([`OPENS`]).
    pub(crate) fn plan_token_paid_at_home(
        &self,
        id: Hash,
        home: &ScriptPublicKey,
        amount: u64,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let address = extract_script_pub_key_address(home, self.keys.network.into()).map_err(build_error)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Private, Destination::Public(address), amount);
        self.take_private_tokens(&mut plan, 0)?;
        plan.change_script = Some(home.clone());
        let coins: Vec<(TransactionOutpoint, Utxo)> =
            self.spendable_utxos().into_iter().filter(|(_, utxo)| utxo.script_public_key == *home).collect();
        self.fund_from(&mut plan, &coins, feerate)?;
        if plan.change < OPENS {
            let takes = i128::from(plan.fee).saturating_add(i128::from(plan.coins)).max(0);
            let needed = u64::try_from(takes).unwrap_or(u64::MAX).saturating_add(OPENS);
            let available = coins.iter().fold(0u64, |total, (_, utxo)| total.saturating_add(utxo.amount));
            return Err(Error::InsufficientFunds { needed: format_amount(needed), available: format_amount(available) });
        }
        Ok(plan)
    }

    /// Whether a spend its owner opens at `owner` (a trade, a payment) would wait for a coin to
    /// come there out of the private balance: the address has none, and the public balance has
    /// none to bring, without a proof
    pub(crate) fn coin_comes_private(&self, owner: &ScriptPublicKey, feerate: f64) -> bool {
        if self.spendable_utxos().iter().any(|(_, utxo)| utxo.script_public_key == *owner) {
            return false;
        }
        let Ok(address) = extract_script_pub_key_address(owner, self.keys.network.into()) else { return false };
        matches!(self.plan(Source::Public, Destination::Public(address), OPENS, feerate), Err(Error::InsufficientFunds { .. }))
    }

    /// A payment out of the private side as it will be once `came` more of the token has come
    /// there out of the wallet's public side. Only a forecast: what it will cost, and whether
    /// coins have to come to the private balance first.
    pub(crate) fn plan_once_private(&self, id: Hash, destination: Destination, amount: u64, came: u64, feerate: f64) -> Result<TokenPlan, Error> {
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let mut plan = TokenPlan::new(id, descriptor, Source::Private, destination, amount);
        self.spend_private(&mut plan, came, feerate)?;
        Ok(plan)
    }

    /// Works out the next step of bringing the wallet's public holdings of a token together, so
    /// that one transaction can spend `needed` of it: a trade spends one holding (`pieces` 1), a
    /// payment two of one address (`pieces` 2). A wallet that was paid several times holds several
    /// pieces, and whoever owns it sees one balance: what spends more than a piece asks this first.
    ///
    /// A step pays the wallet itself. Two holdings of the address that holds most become one; where
    /// that address has one only, the largest holding of another address is moved to it. `None`
    /// when nothing has to be brought together. Once a step is in a block the question is asked
    /// again: a wallet with many pieces needs several, one after the other.
    pub fn plan_token_gather(&self, id: Hash, needed: u64, pieces: usize, feerate: f64) -> Result<Option<TokenPlan>, Error> {
        if !self.tokens_on() {
            return Err(Error::TokensOff);
        }
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        let mut mine: Vec<(TransactionOutpoint, Holding)> =
            self.spendable_holdings(id).map(|(outpoint, holding)| (*outpoint, holding.clone())).collect();
        // Largest first, and in the same order every time
        mine.sort_by_key(|(outpoint, holding)| (Reverse(holding.amount()), outpoint.transaction_id.as_bytes(), outpoint.index));
        let available = mine.iter().fold(0u64, |total, (_, holding)| total.saturating_add(holding.amount()));
        if available < needed {
            let (ticker, needed, available) = (descriptor.ticker.clone(), descriptor.format(needed), descriptor.format(available));
            return Err(Error::NotEnoughToken { ticker, needed, available });
        }
        let pieces_held: Vec<([u8; 32], u64)> = mine.iter().map(|(_, holding)| (holding.state.owner, holding.amount())).collect();
        let Some((home, picked)) = gather_pick(&pieces_held, needed, pieces) else { return Ok(None) };
        let spent: Vec<(TransactionOutpoint, Holding)> = picked.iter().filter_map(|at| mine.get(*at).cloned()).collect();
        let from = spent.first().map(|(_, holding)| holding.state.owner).ok_or(Error::UnknownToken)?;
        let amount = spent.iter().fold(0u64, |total, (_, holding)| total.saturating_add(holding.amount()));
        let no_address = || Error::Build("a holding of no address of this wallet".into());
        let home_script = self.owner_script(&home).ok_or_else(no_address)?;
        let to = extract_script_pub_key_address(&home_script, self.keys.network.into()).map_err(build_error)?;
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(to), amount);
        plan.holdings = spent;
        plan.outputs.push((TokenState::new(i64::try_from(amount).map_err(|_| Error::TooLarge)?, home), CARRY));
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, &self.owner_script(&from).ok_or_else(no_address)?, feerate)?;
        Ok(Some(plan))
    }

    /// Picks the wallet's public holdings a payment spends: the smallest one that holds the amount,
    /// or, with `two`, two of one address that hold it together
    fn pick_holdings(&self, plan: &TokenPlan, two: bool) -> Result<Vec<(TransactionOutpoint, Holding)>, Error> {
        let mut mine: Vec<(TransactionOutpoint, Holding)> =
            self.spendable_holdings(plan.token).map(|(outpoint, holding)| (*outpoint, holding.clone())).collect();
        mine.sort_by_key(|(outpoint, holding)| (holding.state.amount, outpoint.transaction_id.as_bytes(), outpoint.index));
        let ticker = plan.descriptor.ticker.clone();
        let available = mine.iter().fold(0u64, |total, (_, holding)| total.saturating_add(holding.amount()));
        if available < plan.amount {
            let (needed, available) = (plan.descriptor.format(plan.amount), plan.descriptor.format(available));
            return Err(Error::NotEnoughToken { ticker, needed, available });
        }
        if let Some(one) = mine.iter().find(|(_, holding)| holding.amount() >= plan.amount) {
            return Ok(vec![one.clone()]);
        }
        let mut most = mine.last().map_or(0, |(_, holding)| holding.amount());
        if two {
            // One piece of coins at an address opens every holding of that address, so the two are
            // of one address: its two largest
            let mut owners: Vec<[u8; 32]> = mine.iter().map(|(_, holding)| holding.state.owner).collect();
            owners.sort_unstable();
            owners.dedup();
            let mut best: Option<(u64, Vec<(TransactionOutpoint, Holding)>)> = None;
            for owner in owners {
                let pair: Vec<_> = mine.iter().rev().filter(|(_, holding)| holding.state.owner == owner).take(2).cloned().collect();
                let held = pair.iter().fold(0u64, |total, (_, holding)| total.saturating_add(holding.amount()));
                most = most.max(held);
                if pair.len() == 2 && held >= plan.amount && best.as_ref().is_none_or(|(least, _)| held < *least) {
                    best = Some((held, pair));
                }
            }
            if let Some((_, pair)) = best {
                return Ok(pair);
            }
        }
        Err(Error::TokenInPieces { ticker, most: plan.descriptor.format(most) })
    }

    /// The wallet's public coins that can be spent now, largest first
    fn spendable_utxos(&self) -> Vec<(TransactionOutpoint, Utxo)> {
        let mut utxos: Vec<(TransactionOutpoint, Utxo)> = self
            .state
            .utxos
            .iter()
            .filter(|(outpoint, utxo)| self.is_mature(utxo) && !self.is_reserved(Reserved::Utxo(**outpoint)))
            .map(|(outpoint, utxo)| (*outpoint, utxo.clone()))
            .collect();
        utxos.sort_by_key(|(outpoint, utxo)| (Reverse(utxo.amount), outpoint.transaction_id.as_bytes(), outpoint.index));
        utxos
    }

    /// Finds the public coins for a payment whose public side is settled, and its fee. `owner` is the
    /// address that owns the holdings it spends (for a launch, the one that will own the supply):
    /// coins of it open those holdings, and the change goes back to it.
    fn fund_public(&self, plan: &mut TokenPlan, owner: &ScriptPublicKey, feerate: f64) -> Result<(), Error> {
        plan.change_script = Some(owner.clone());
        let mut coins = self.spendable_utxos();
        if plan.opens_own() || plan.keeper {
            // The largest piece at the owning address comes first
            match coins.iter().position(|(_, utxo)| utxo.script_public_key == *owner) {
                Some(at) => {
                    let opens = coins.remove(at);
                    coins.insert(0, opens);
                }
                None => return self.fund_once_coins_came(plan, owner, feerate),
            }
        }
        match self.fund_from(plan, &coins, feerate) {
            Err(Error::InsufficientFunds { .. }) => self.fund_once_coins_came(plan, owner, feerate),
            funded => funded,
        }
    }

    /// Spends as many of `coins`, in their order, as the payment and its fee take. The first is
    /// spent whatever it holds: it opens the holdings, or names the launch.
    fn fund_from(&self, plan: &mut TokenPlan, coins: &[(TransactionOutpoint, Utxo)], feerate: f64) -> Result<(), Error> {
        let available = coins.iter().fold(0u64, |total, (_, utxo)| total.saturating_add(utxo.amount));
        // The fee depends on the size, which depends on what is spent, which depends on the fee.
        // The fee only ever goes up here, so this settles in a few rounds.
        for _ in 0..16 {
            // Less than nothing where the holdings spent give back more coins than the fee
            let needed = i128::from(plan.fee).saturating_add(i128::from(plan.coins));
            let mut total = 0u64;
            plan.utxos.clear();
            for coins in coins {
                if !plan.utxos.is_empty() && i128::from(total) >= needed {
                    break;
                }
                total = total.saturating_add(coins.1.amount);
                plan.utxos.push(coins.clone());
            }
            let change = i128::from(total).saturating_sub(needed);
            if plan.utxos.is_empty() || change < 0 {
                let needed = u64::try_from(needed).unwrap_or(0);
                return Err(Error::InsufficientFunds { needed: format_amount(needed), available: format_amount(available) });
            }
            plan.change = u64::try_from(change).map_err(|_| Error::TooLarge)?;
            plan.settle_launch();
            // Change too small to be worth an output goes to the miners with the fee: a small output
            // is charged for the room it takes in every node, more the smaller it is
            let carrying = self.params.storage_mass_parameter.checked_div(plan.change).map(|mass| mass as f64 * feerate);
            if carrying.is_some_and(|carrying| carrying >= plan.change as f64) || (plan.change > 0 && self.is_dust(plan.change)) {
                plan.fee = plan.fee.saturating_add(std::mem::take(&mut plan.change));
            }
            let fee = (self.token_fee_mass(plan)? as f64 * feerate).ceil() as u64;
            if fee <= plan.fee {
                return Ok(());
            }
            // What went to the miners as change counts toward the fee the next round asks for
            plan.fee = fee;
        }
        Err(Error::TooLarge)
    }

    /// Works the payment out as it will be once coins for it have come to the owning address, and
    /// the payment that brings them there (`TokenPlan::first`): out of the wallet's public funds
    /// where those are enough, else out of its private ones. Where neither side holds it alone, the
    /// private side brings what the public coins lack, and the payment spends both.
    fn fund_once_coins_came(&self, plan: &mut TokenPlan, owner: &ScriptPublicKey, feerate: f64) -> Result<(), Error> {
        let path = *self.scripts.get(owner).ok_or(Error::Build("coins asked to an address of another wallet".into()))?;
        let address = extract_script_pub_key_address(owner, self.keys.network.into()).map_err(build_error)?;
        let to_come =
            |amount: u64| [(COINS_TO_COME, Utxo { amount, script_public_key: owner.clone(), daa_score: 0, is_coinbase: false, path })];
        // What the payment takes, worked out on plenty of coins. Then again on what the wallet
        // brings: that, and something for the payments after it where the wallet has it to spare.
        plan.fee = 0;
        let plenty = u64::try_from(plan.coins.max(0)).unwrap_or(0).saturating_add(PLENTY);
        self.fund_from(plan, &to_come(plenty), feerate)?;
        let fee = plan.fee;
        let takes = u64::try_from(i128::from(fee).saturating_add(i128::from(plan.coins)).max(0)).map_err(|_| Error::TooLarge)?;
        let mut least = 0;
        for fuel in [FUEL, 0] {
            // Never less than a coin that opens the holding: a sale takes nothing more
            let brought = takes.saturating_add(fuel).max(OPENS);
            least = brought;
            plan.fee = 0;
            self.fund_from(plan, &to_come(brought), feerate)?;
            let destination = Destination::Public(address.clone());
            let first = match self.plan(Source::Public, destination.clone(), brought, feerate) {
                Err(Error::InsufficientFunds { .. }) => self.plan(Source::Private, destination, brought, feerate),
                first => first,
            };
            match first {
                Err(Error::InsufficientFunds { .. }) => continue,
                first => {
                    plan.first = Some(first?);
                    return Ok(());
                }
            }
        }
        // In neither balance alone. The public coins pay what they hold and the private side
        // brings the rest: the payment then spends what came and every public coin.
        let own = self.spendable_utxos();
        let have = own.iter().fold(0u64, |total, (_, utxo)| total.saturating_add(utxo.amount));
        if have > 0 {
            for fuel in [FUEL, 0] {
                // The fee grows with the coins spent: begin at the fee of one, and ask again with
                // what it came to
                let mut fee = fee;
                for _ in 0..8 {
                    let takes = u64::try_from(i128::from(fee).saturating_add(i128::from(plan.coins)).max(0)).map_err(|_| Error::TooLarge)?;
                    // (An amount too small to be an output is not brought: a coin is)
                    let Some(lacks) = takes.saturating_add(fuel).checked_sub(have).map(|lacks| lacks.max(CARRY)) else { break };
                    let mut coins = to_come(lacks).to_vec();
                    coins.extend(own.iter().cloned());
                    plan.fee = 0;
                    match self.fund_from(plan, &coins, feerate) {
                        Ok(()) => match self.plan(Source::Private, Destination::Public(address.clone()), lacks, feerate) {
                            Err(Error::InsufficientFunds { .. }) => break,
                            first => {
                                plan.first = Some(first?);
                                return Ok(());
                            }
                        },
                        Err(Error::InsufficientFunds { .. }) if plan.fee > fee => fee = plan.fee,
                        Err(Error::InsufficientFunds { .. }) => break,
                        Err(err) => return Err(err),
                    }
                }
            }
        }
        // Not in the two together: say what the least of it takes
        let balance = self.balance();
        let available = balance.public_spendable.saturating_add(balance.private_spendable);
        Err(Error::InsufficientFunds { needed: format_amount(least), available: format_amount(available) })
    }

    /// Finds the private coins for a payment out of the private side, and its fee. A wallet whose
    /// private coins do not hold that brings coins over from its public balance first
    /// (`TokenPlan::first`), as a public payment brings coins to the address of its holding.
    fn fund_private(&self, plan: &mut TokenPlan, feerate: f64) -> Result<(), Error> {
        let notes: Vec<OwnedNote> = self.spendable_notes().cloned().collect();
        match self.fund_private_from(plan, &notes, feerate) {
            Err(short @ Error::NotEnoughPrivateCoins { .. }) => self.fund_once_private_coins_came(plan, feerate).map_err(|_| short),
            funded => funded,
        }
    }

    /// Spends the fewest of `notes` that hold the payment's fee and the coins its holdings sit on
    fn fund_private_from(&self, plan: &mut TokenPlan, notes: &[OwnedNote], feerate: f64) -> Result<(), Error> {
        let under = u64::try_from(plan.coins).unwrap_or(0);
        for _ in 0..16 {
            let needed = plan.fee.checked_add(under).ok_or(Error::TooLarge)?;
            let (notes, total) = pick_notes(notes.iter(), needed, MAX_COIN_SPENDS).map_err(|short| match short {
                Short::NotEnough { available } => {
                    Error::NotEnoughPrivateCoins { needed: format_amount(needed), available: format_amount(available) }
                }
                Short::InPieces { .. } => Error::PrivateCoinsInPieces,
            })?;
            plan.coin_notes = notes;
            plan.coin_change = total.saturating_sub(needed);
            let fee = (self.token_fee_mass(plan)? as f64 * feerate).ceil() as u64;
            if fee <= plan.fee {
                return Ok(());
            }
            plan.fee = fee;
        }
        Err(Error::TooLarge)
    }

    /// Works the payment out as it will be once coins for it have come to the private balance, and
    /// the payment that brings them there out of the public one (`TokenPlan::first`): what the
    /// payment takes, and something for the payments after it where the wallet has it to spare.
    /// The plan is then a forecast and cannot be built.
    fn fund_once_private_coins_came(&self, plan: &mut TokenPlan, feerate: f64) -> Result<(), Error> {
        let to_come =
            |value: u64| [OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position: u64::MAX, nullifier: NOTE_TO_COME }];
        let under = u64::try_from(plan.coins).unwrap_or(0);
        plan.fee = 0;
        self.fund_private_from(plan, &to_come(PLENTY), feerate)?;
        let takes = plan.fee.checked_add(under).ok_or(Error::TooLarge)?;
        for fuel in [FUEL, 0] {
            let brought = takes.saturating_add(fuel);
            plan.fee = 0;
            self.fund_private_from(plan, &to_come(brought), feerate)?;
            match self.plan(Source::Public, self.own_destination(Source::Public), brought, feerate) {
                Err(Error::InsufficientFunds { .. }) => continue,
                first => {
                    plan.first = Some(first?);
                    return Ok(());
                }
            }
        }
        Err(Error::InsufficientFunds { needed: format_amount(takes), available: format_amount(self.balance().public_spendable) })
    }

    /// A payment out of one public holding the wallet does not have yet: `held` of the token at
    /// its address `owner_script`, as making private tokens public leaves it. It sells `amount`
    /// into the market (`sale`), or pays it to another address with `note`, or to the private
    /// address `to_private`. Only a forecast: what
    /// the payment after the making public will cost, and whether coins have to come to that
    /// address first. `coin`: a coin that comes to that address with the tokens, which opens them
    /// ([`Wallet::plan_token_opening`]); none came where it is 0.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan_once_public(
        &self,
        id: Hash,
        owner_script: &ScriptPublicKey,
        held: u64,
        amount: u64,
        sale: Option<(&MarketAt, Trade)>,
        to_private: Option<&Destination>,
        note: &[u8],
        coin: u64,
        feerate: f64,
    ) -> Result<TokenPlan, Error> {
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        let path = *self.scripts.get(owner_script).ok_or(Error::Build("a holding at an address of another wallet".into()))?;
        let owner = owner_of(owner_script);
        let address = extract_script_pub_key_address(owner_script, self.keys.network.into()).map_err(build_error)?;
        let (held, sent) = (i64::try_from(held).map_err(|_| Error::TooLarge)?, i64::try_from(amount).map_err(|_| Error::TooLarge)?);
        let destination = to_private.cloned().unwrap_or(Destination::Public(address));
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, destination, amount);
        plan.note = note.to_vec();
        let to_come = Holding { token: id, state: TokenState::new(held, owner), coins: CARRY, daa_score: 0, path: Some(path) };
        match sale {
            Some(((outpoint, market, _), trade)) => {
                plan.market = Some(MarketMove::Sell(trade));
                plan.holdings = vec![(*outpoint, market.clone()), (TOKENS_TO_COME, to_come)];
                plan.outputs = vec![(trade.next.state(), trade.next.coins)];
            }
            // What goes private is added to the token's reserve, as in `plan_token_with`
            None if to_private.is_some() => {
                let reserve = self
                    .spendable_reserves(id)
                    .max_by_key(|(outpoint, holding)| (holding.state.amount, outpoint.transaction_id.as_bytes(), outpoint.index))
                    .map(|(outpoint, holding)| (*outpoint, holding.clone()));
                let (reserved, coins) = reserve.as_ref().map_or((0, RESERVE_COINS), |(_, reserve)| (reserve.state.amount, reserve.coins));
                plan.outputs = vec![(TokenState::reserve(reserved.checked_add(sent).ok_or(Error::TooLarge)?, id), coins)];
                plan.holdings = vec![(TOKENS_TO_COME, to_come)];
                plan.holdings.extend(reserve);
            }
            None => {
                plan.holdings = vec![(TOKENS_TO_COME, to_come)];
                // Whoever is paid is another address: as large as any
                plan.outputs = vec![(TokenState::new(sent, [0; 32]), CARRY)];
            }
        }
        if held > sent {
            plan.outputs.push((TokenState::new(held.saturating_sub(sent), owner), CARRY));
        }
        plan.coins = plan.coins_under();
        if coin == 0 {
            self.fund_public(&mut plan, owner_script, feerate)?;
            return Ok(plan);
        }
        // The coin that came with the tokens opens them, ahead of the wallet's other public coins
        plan.change_script = Some(owner_script.clone());
        let came = Utxo { amount: coin, script_public_key: owner_script.clone(), daa_score: 0, is_coinbase: false, path };
        let mut coins = vec![(COINS_TO_COME, came)];
        coins.extend(self.spendable_utxos());
        self.fund_from(&mut plan, &coins, feerate)?;
        Ok(plan)
    }

    /// Two public holdings the wallet does not have yet, of its address `owner_script`, made one:
    /// what bringing pieces together costs once tokens were made public. Only a forecast.
    pub(crate) fn plan_join_once_public(&self, id: Hash, owner_script: &ScriptPublicKey, held: u64, feerate: f64) -> Result<TokenPlan, Error> {
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        let path = *self.scripts.get(owner_script).ok_or(Error::Build("a holding at an address of another wallet".into()))?;
        let owner = owner_of(owner_script);
        let address = extract_script_pub_key_address(owner_script, self.keys.network.into()).map_err(build_error)?;
        let all = i64::try_from(held).map_err(|_| Error::TooLarge)?;
        let half = all / 2;
        let to_come =
            |amount: i64| Holding { token: id, state: TokenState::new(amount, owner), coins: CARRY, daa_score: 0, path: Some(path) };
        let mut plan = TokenPlan::new(id, descriptor, Source::Public, Destination::Public(address), held);
        plan.holdings = vec![(TOKENS_TO_COME, to_come(all.saturating_sub(half))), (MORE_TOKENS_TO_COME, to_come(half))];
        plan.outputs = vec![(TokenState::new(all, owner), CARRY)];
        plan.coins = plan.coins_under();
        self.fund_public(&mut plan, owner_script, feerate)?;
        Ok(plan)
    }

    /// What the wallet's private notes of a token that can be spent now hold, largest first
    pub(crate) fn token_note_values(&self, id: Hash) -> Vec<u64> {
        let mut values: Vec<u64> = self.spendable_token_notes(id).map(|note| note.value).collect();
        values.sort_unstable_by_key(|value| Reverse(*value));
        values
    }

    /// The public parts of the plan's transaction, and the entries of what it spends. With `stand_in`
    /// every input that takes signatures carries zeroes as long as they will be; without, nothing yet.
    fn token_parts(&self, plan: &TokenPlan, stand_in: bool) -> Result<PublicParts, Error> {
        let tail = plan.descriptor.tail();
        // A script says a state's amount and price in as few bytes as they take. The stand-in says
        // them in the most they can take, so the fee is of what the transaction is made of and not
        // of its amounts: a payment proven ahead of its press pays the same fee once a market it
        // trades in has moved, and its proof of the coins that pay that fee is still its own.
        let widest = |state: TokenState| if stand_in { TokenState { amount: i64::MAX, price: i64::MAX, ..state } } else { state };
        let states: Vec<TokenState> = plan.outputs.iter().map(|(state, _)| widest(*state)).collect();
        let (mut inputs, mut entries) = (Vec::new(), Vec::new());

        // The token's holdings first. What opens one of the wallet's own is the coins right after
        // them, which are of the address that owns it.
        let opened_by = u16::try_from(plan.holdings.len()).map_err(|_| Error::TooLarge)?;
        for (index, (outpoint, holding)) in plan.holdings.iter().enumerate() {
            let other = plan.holdings.iter().enumerate().find(|(other, _)| *other != index).map(|(_, (_, other))| widest(other.state));
            let opened = match holding.path {
                None if holding.state.is_market() && plan.keeper => {
                    let opens = plan.utxos.first().map(|(_, utxo)| owner_of(&utxo.script_public_key));
                    if opens != Some(plan.descriptor.creator) {
                        return Err(Error::Build("the coins beside the market are not its keeper's".into()));
                    }
                    Opened::Keeper { input: opened_by }
                }
                None if holding.state.is_market() => Opened::Market,
                None => Opened::Reserve,
                Some(_) => {
                    let opens = plan.utxos.first().map(|(_, utxo)| owner_of(&utxo.script_public_key));
                    if opens != Some(holding.state.owner) {
                        return Err(Error::Build("the coins beside a holding are not its owner's".into()));
                    }
                    Opened::ByOwner { input: opened_by }
                }
            };
            let script = spend_script(&states, other, opened, &holding.state, &tail);
            inputs.push(TransactionInput::new_with_mass(*outpoint, script, 0, ComputeBudget(TOKEN_INPUT_BUDGET).into()));
            let script_public_key = holding_spk(&holding.state, &tail);
            entries.push(UtxoEntry::new(holding.coins, script_public_key, holding.daa_score, false, Some(plan.token)));
        }
        for (outpoint, utxo) in &plan.utxos {
            let (length, signature_operations) = self.signature_cost(utxo);
            let budget = u16::from(signature_operations).saturating_mul(BUDGET_PER_SIGNATURE_OPERATION);
            let script = vec![0; if stand_in { length } else { 0 }];
            inputs.push(TransactionInput::new_with_mass(*outpoint, script, 0, ComputeBudget(budget).into()));
            entries.push(UtxoEntry::new(utxo.amount, utxo.script_public_key.clone(), utxo.daa_score, utxo.is_coinbase, None));
        }

        // The chain knows an output as a token's by the input it names: a holding of the same token
        // or, at a launch, the coins the token is named after. Either is the first input.
        let binding = Some(CovenantBinding::new(0, plan.token));
        let mut outputs: Vec<TransactionOutput> = plan
            .outputs
            .iter()
            .map(|(state, coins)| TransactionOutput::with_covenant(*coins, holding_spk(state, &tail), binding))
            .collect();
        // A market's fees are paid right after the market: that is where its rules look for them
        outputs.extend(plan.payments.iter().map(|(script, coins)| TransactionOutput::new(*coins, script.clone())));
        if plan.change > 0 {
            let script = plan.change_script.clone().ok_or(Error::Build("change with nowhere to go".into()))?;
            outputs.push(TransactionOutput::new(plan.change, script));
        }
        Ok((inputs, outputs, entries))
    }

    /// The mass the fee is charged on, measured on a stand-in of the final transaction
    fn token_fee_mass(&self, plan: &TokenPlan) -> Result<u64, Error> {
        let (inputs, outputs, entries) = self.token_parts(plan, true)?;
        let (subnetwork_id, payload) = plan.payload_stand_in()?;
        let stand_in = Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, subnetwork_id, 0, payload);
        self.mass_of(&stand_in, entries)
    }

    /// One bundle before its proof: it spends `notes`, proven in `tree`, and makes a note for each of
    /// `outputs`. Answers it with the key that signs for the notes spent.
    fn pool_bundle(
        &self,
        tree: &NoteTree,
        notes: &[OwnedNote],
        outputs: &[(Scope, orchard::Address, u64, [u8; 512])],
        takes_out: i64,
        between_private: bool,
    ) -> Result<(UnauthorizedBundle<i64>, Vec<SpendAuthorizingKey>), Error> {
        let viewing_key = &self.keys.viewing_key;
        let damaged = || Error::Build("a stored note is damaged".into());
        // The tree as of the newest anchor. A plan only holds notes it covers.
        let paths = notes
            .iter()
            .map(|note| tree.witness(note.position))
            .collect::<Option<Vec<_>>>()
            .ok_or(Error::Build("the tree has no path for a note".into()))?;
        // Every path leads to the same root: that anchor's
        let (flags, anchor) = match (notes.first(), paths.first()) {
            (Some(note), Some(path)) => {
                (pool_version().default_flags(), path.root(note.to_note().ok_or_else(damaged)?.commitment().into()))
            }
            _ => (Flags::SPENDS_DISABLED, Option::from(Anchor::from_bytes(empty_anchor())).expect("the empty root is valid")),
        };
        let mut builder = Builder::new(bundle_of(between_private).0, pool_version(), flags, anchor).map_err(build_error)?;
        for (note, path) in notes.iter().zip(paths) {
            builder.add_spend(viewing_key.clone(), note.to_note().ok_or_else(damaged)?, path).map_err(build_error)?;
        }
        // With the outgoing viewing key the seed phrase can decrypt what was sent
        for (scope, address, value, memo) in outputs {
            builder.add_output(Some(viewing_key.to_ovk(*scope)), *address, NoteValue::from_raw(*value), *memo).map_err(build_error)?;
        }
        let (bundle, _) = builder.build::<i64>(rng()).map_err(build_error)?.ok_or(Error::Build("empty bundle".into()))?;
        if *bundle.value_balance() != takes_out {
            return Err(Error::Build("a bundle does not move what the payment says".into()));
        }
        // One key signs for every note of this wallet
        let spend_keys = notes.first().map(|_| SpendAuthorizingKey::from(&self.keys.spending_key)).into_iter().collect();
        Ok((bundle, spend_keys))
    }

    /// The bundle that pays the plan's coins out of the private balance, to be proven ahead of the
    /// rest ([`BuiltCoins::prove`]). `None` for a plan that spends no private coins, or that cannot
    /// be built yet.
    pub fn prepare_coins(&self, plan: &TokenPlan) -> Result<Option<BuiltCoins>, Error> {
        let Some(made_of) = plan.coins_made_of() else { return Ok(None) };
        if plan.first.is_some() || plan.coin_notes.iter().any(|note| note.nullifier == NOTE_TO_COME) {
            return Ok(None);
        }
        let (bundle, _) = self.coins_bundle(plan)?;
        Ok(Some(BuiltCoins { made_of, bundle }))
    }

    /// The bundle of the plan's private coins: it spends them, and makes a note of what comes back
    fn coins_bundle(&self, plan: &TokenPlan) -> Result<(UnauthorizedBundle<i64>, Vec<SpendAuthorizingKey>), Error> {
        let change = (plan.coin_change > 0).then(|| (Scope::Internal, self.keys.private_change_address(), plan.coin_change, memo::of_coins(None)));
        self.pool_bundle(&self.state.tree, &plan.coin_notes, change.as_slice(), plan.coin_balance(), false)
    }

    /// The bundle that takes the plan's tokens out of their private side, to be proven ahead of
    /// the rest ([`BuiltTokens::prove`]). `None` for a plan that has none such
    /// (`TokenPlan::tokens_made_of`), or that cannot be built yet.
    pub fn prepare_tokens(&self, plan: &TokenPlan) -> Result<Option<BuiltTokens>, Error> {
        let Some(made_of) = plan.tokens_made_of() else { return Ok(None) };
        if plan.first.is_some() || plan.token_notes.iter().any(|note| note.nullifier == NOTE_TO_COME) {
            return Ok(None);
        }
        let (bundle, _) = self.tokens_bundle(plan)?;
        Ok(Some(BuiltTokens { made_of, bundle }))
    }

    /// The bundle of the plan's token: it spends the plan's notes of it, makes a note for whoever
    /// is paid privately and one of what comes back, and takes out of the token's pool, or puts
    /// into it, what the plan moves between the two sides
    fn tokens_bundle(&self, plan: &TokenPlan) -> Result<(UnauthorizedBundle<i64>, Vec<SpendAuthorizingKey>), Error> {
        // Every note of a token says what the token is: whoever is paid shows its name and
        // knows its rules without having seen its public side. Only the payment has words.
        let mut notes = Vec::new();
        if let Destination::Private(to) = &plan.destination {
            notes.push((Scope::External, to.address, plan.amount, memo::of_token(&plan.descriptor, to.memo.as_ref())));
        }
        if plan.token_change > 0 {
            notes.push((Scope::Internal, self.keys.private_change_address(), plan.token_change, memo::of_token(&plan.descriptor, None)));
        }
        // A payment into the private side spends no note, and so needs no tree
        let no_tree = NoteTree::default();
        let tree = self.state.tokens.pools.get(&plan.token).map_or(&no_tree, |pool| &pool.tree);
        self.pool_bundle(tree, &plan.token_notes, &notes, plan.token_balance(), plan.between_private())
    }

    /// Builds the plan's transaction up to the slow part: what is left is the privacy proofs and the
    /// signatures, which [`Unsealed::seal`] does without the wallet
    pub fn prepare_token(&self, plan: &TokenPlan) -> Result<Unsealed, Error> {
        self.prepare_token_with(plan, None, None)
    }

    /// [`Wallet::prepare_token`] with the bundles proven ahead, where there are any and they are
    /// this plan's: the coins bundle, and the bundle that takes its tokens out of the private
    /// side. Sealing then makes a proof less for each. One that is another payment's is left out.
    pub fn prepare_token_with(&self, plan: &TokenPlan, coins: Option<&ProvenCoins>, tokens: Option<&ProvenTokens>) -> Result<Unsealed, Error> {
        if plan.first.is_some()
            || plan.utxos.iter().any(|(outpoint, _)| *outpoint == COINS_TO_COME)
            || plan.holdings.iter().any(|(outpoint, _)| *outpoint == TOKENS_TO_COME)
            || plan.coin_notes.iter().any(|note| note.nullifier == NOTE_TO_COME)
        {
            return Err(Error::Build("the coins for this payment have not come yet".into()));
        }
        let (inputs, outputs, entries) = self.token_parts(plan, false)?;
        let transaction = Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, plan.plain_payload());
        let mut unsealed = Unsealed { transaction, bundle: None, pools: vec![], signing: None };

        for (pool, actions, _) in plan.bundles() {
            // One key signs for every note of this wallet
            let signs = || vec![SpendAuthorizingKey::from(&self.keys.spending_key)];
            let (bundle, keys): (BundleToSeal, _) = if pool == COIN_POOL {
                match coins.filter(|coins| coins.fits(plan)) {
                    Some(coins) => (BundleToSeal::Proven(coins.bundle.clone()), signs()),
                    None => {
                        let (bundle, keys) = self.coins_bundle(plan)?;
                        (bundle.into(), keys)
                    }
                }
            } else {
                match tokens.filter(|tokens| tokens.fits(plan)) {
                    Some(tokens) => (BundleToSeal::Proven(tokens.bundle.clone()), signs()),
                    None => {
                        let (bundle, keys) = self.tokens_bundle(plan)?;
                        (bundle.into(), keys)
                    }
                }
            };
            // The fee was worked out on a bundle of this many actions
            if bundle.actions() != actions {
                return Err(Error::Build("a bundle is not the size its fee was worked out on".into()));
            }
            unsealed.pools.push((pool, bundle, keys));
        }

        if !plan.utxos.is_empty() {
            // A holding is opened by its script alone; the coins beside it sign for the whole transaction
            let keys = plan.holdings.iter().map(|_| None).chain(plan.utxos.iter().map(|(_, utxo)| Some(self.input_keys(utxo))));
            unsealed.signing = Some((keys.collect(), entries));
        }
        Ok(unsealed)
    }

    /// Builds, proves and signs the plan's transaction
    pub fn build_token(&self, plan: &TokenPlan) -> Result<Transaction, Error> {
        self.prepare_token(plan)?.seal(None)
    }

    /// Sets what a plan spends aside, as a payment that was handed to the node does, until it shows
    /// up on the chain
    pub fn reserve_token(&mut self, plan: &TokenPlan) {
        let now = Instant::now();
        let outpoints = plan.holdings.iter().map(|(outpoint, _)| outpoint).chain(plan.utxos.iter().map(|(outpoint, _)| outpoint));
        self.reserved.extend(outpoints.map(|outpoint| (Reserved::Utxo(*outpoint), now)));
        let notes = plan.token_notes.iter().chain(&plan.coin_notes);
        self.reserved.extend(notes.map(|note| (Reserved::Note(note.nullifier), now)));
    }

    /// Frees what a plan spends, for a payment that did not go out after all
    pub fn release_token(&mut self, plan: &TokenPlan) {
        for outpoint in plan.holdings.iter().map(|(outpoint, _)| outpoint).chain(plan.utxos.iter().map(|(outpoint, _)| outpoint)) {
            self.reserved.remove(&Reserved::Utxo(*outpoint));
        }
        for note in plan.token_notes.iter().chain(&plan.coin_notes) {
            self.reserved.remove(&Reserved::Note(note.nullifier));
        }
    }

    /// Whether the plan's payment is on the chain: what it spends of the wallet's own is gone. A
    /// reserve is not the wallet's own, and tells nothing: anyone may have spent it.
    pub fn has_landed_token(&self, plan: &TokenPlan) -> bool {
        let tokens = &self.state.tokens;
        let notes_of_token = tokens.pools.get(&plan.token).map(|pool| &pool.notes);
        plan.holdings.iter().filter(|(_, holding)| holding.path.is_some()).all(|(outpoint, _)| !tokens.holdings.contains_key(outpoint))
            && plan.utxos.iter().all(|(outpoint, _)| !self.state.utxos.contains_key(outpoint))
            && plan.token_notes.iter().all(|note| !notes_of_token.is_some_and(|notes| notes.contains_key(&note.nullifier)))
            && plan.coin_notes.iter().all(|note| !self.state.notes.contains_key(&note.nullifier))
    }

    /// Builds the plan's transaction and hands it to the node. What it spends is set aside until the
    /// payment shows up on the chain.
    pub async fn send_token(&mut self, rpc: &impl RpcApi, plan: &TokenPlan) -> Result<TransactionId, Error> {
        let transaction = self.build_token(plan)?;
        let id = rpc.submit_transaction((&transaction).into(), false).await?;
        self.reserve_token(plan);
        Ok(id)
    }
}

/// The position of a launch's output that is the token's first holding: its first, as the wallet
/// builds it
const _: () = assert!(LAUNCH_OUTPUT == 0);

/// What the tests of other files read of a plan. They sit here, below the code: a reader put
/// among it moves every line under it, and the engine carries those lines in what it says when
/// it stops, so an engine built after would be another file for a change that is in no engine
#[cfg(test)]
impl TokenPlan {
    /// The holdings of the token it spends, in the order it spends them
    pub(crate) fn spent_holdings(&self) -> Vec<TransactionOutpoint> {
        self.holdings.iter().map(|(outpoint, _)| *outpoint).collect()
    }

    /// The holdings of the token it makes, each with the coins it sits on
    pub(crate) fn made_holdings(&self) -> &[(TokenState, u64)] {
        &self.outputs
    }

    /// Its public coins: how many of the wallet's it spends, what comes back, and where to
    pub(crate) fn public_coins(&self) -> (usize, u64, Option<&ScriptPublicKey>) {
        (self.utxos.len(), self.change, self.change_script.as_ref())
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::State;
    use kaspa_consensus_core::network::NetworkType;

    const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";

    fn note(value: u64, position: u64) -> OwnedNote {
        let mut nullifier = [0; 32];
        nullifier[..8].copy_from_slice(&position.to_le_bytes());
        OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position, nullifier }
    }

    /// The heaviest payment of a token: out of the private side to a public address, with change on
    /// both private sides, out of two reserves
    fn heaviest(wallet: &Wallet, token_notes: usize, coin_notes: usize) -> TokenPlan {
        let descriptor = crate::token::tests::descriptor();
        let id = descriptor.id();
        let mut plan = TokenPlan::new(id, descriptor, Source::Private, wallet.own_destination(Source::Private), 1_000);
        let reserve = |index: u32| {
            let outpoint = TransactionOutpoint::new(Hash::from_u64_word(5), index);
            (outpoint, Holding { token: id, state: TokenState::reserve(600, id), coins: RESERVE_COINS, daa_score: 0, path: None })
        };
        plan.holdings = vec![reserve(0), reserve(1)];
        plan.outputs = vec![(TokenState::reserve(200, id), 2 * RESERVE_COINS), (TokenState::new(1_000, [7; 32]), CARRY)];
        plan.coins = plan.coins_under();
        plan.token_notes = (0..token_notes as u64).map(|position| note(300, position)).collect();
        plan.token_change = 1;
        plan.coin_notes = (0..coin_notes as u64).map(|position| note(COIN, position)).collect();
        plan.coin_change = 1;
        plan
    }

    const COIN: u64 = SOMPI_PER_KASPA;

    /// The most notes a token payment spends is what the network's limits come to, on every network
    #[test]
    fn a_block_has_room_for_the_heaviest_token_payment() {
        for network in [NetworkType::Mainnet, NetworkType::Testnet, NetworkType::Simnet, NetworkType::Devnet] {
            let wallet = Wallet::new(PHRASE, network, State::default()).unwrap();
            let plan = heaviest(&wallet, MAX_TOKEN_SPENDS, MAX_COIN_SPENDS);
            assert_eq!(plan.coins, CARRY as i64);
            let mass = wallet.token_fee_mass(&plan).unwrap();
            let limit = wallet.params.block_mass_limits.compute;
            assert!(mass > limit * 4 / 5 && mass <= limit, "{mass} of {limit}");
            // One more of each is more than a block takes
            let more = heaviest(&wallet, MAX_TOKEN_SPENDS + 1, MAX_COIN_SPENDS + 1);
            assert!(matches!(wallet.token_fee_mass(&more), Err(Error::TooLarge)));
        }
    }

    #[test]
    fn a_payment_spends_the_fewest_notes_that_hold_it() {
        let notes = [note(5, 0), note(40, 1), note(10, 2), note(40, 3), note(1, 4)];
        let values = |picked: Result<(Vec<OwnedNote>, u64), Short>| {
            picked.ok().map(|(notes, total)| (notes.iter().map(|note| note.position).collect::<Vec<_>>(), total))
        };
        // Largest first, the earlier of two alike before the later
        assert_eq!(values(pick_notes(notes.iter(), 40, 5)), Some((vec![1], 40)));
        assert_eq!(values(pick_notes(notes.iter(), 41, 5)), Some((vec![1, 3], 80)));
        assert_eq!(values(pick_notes(notes.iter(), 96, 5)), Some((vec![1, 3, 2, 0, 4], 96)));
        // Something is spent even where nothing is needed: a bundle that pays a fee of nothing still spends
        assert_eq!(values(pick_notes(notes.iter(), 0, 5)), Some((vec![1], 40)));
        assert_eq!(values(pick_notes([].iter(), 0, 5)), Some((vec![], 0)));
        // More than there is, and more than one payment's worth of notes holds
        assert!(matches!(pick_notes(notes.iter(), 97, 5), Err(Short::NotEnough { available: 96 })));
        assert!(matches!(pick_notes(notes.iter(), 91, 3), Err(Short::InPieces { most: 90 })));
    }

    /// A wallet with no coins at the address that owns its tokens is told what the payment will cost
    /// and which payment has to come first, and cannot build the forecast
    #[test]
    fn a_holding_with_no_coins_beside_it_asks_for_coins_first() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.state.tokens.followed = true;
        let owner_script = pay_to_address_script(&wallet.public_address());
        let mut descriptor = crate::token::tests::descriptor();
        descriptor.launch_owner = owner_of(&owner_script);
        let id = descriptor.id();
        let path = wallet.scripts[&owner_script];
        let holding = Holding { token: id, state: descriptor.launch_state(), coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.known.insert(id, descriptor.clone());
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), holding);
        let to = Destination::Public(wallet.public_address());

        // Nothing to bring: the wallet has no coins at all
        assert!(matches!(wallet.plan_token(id, Source::Public, to.clone(), 10, 0.0), Err(Error::InsufficientFunds { .. })));

        // Coins at another of its addresses do not open the holding. They are what it brings over.
        let elsewhere = wallet.scripts.iter().find(|(_, other)| other.change).map(|(script, other)| (script.clone(), *other)).unwrap();
        let utxo = Utxo { amount: 50 * COIN, script_public_key: elsewhere.0, daa_score: 0, is_coinbase: false, path: elsewhere.1 };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(2), 0), utxo);
        let forecast = wallet.plan_token(id, Source::Public, to.clone(), 10, 1.0).unwrap();
        let first = forecast.first.clone().expect("coins have to come first");
        assert_eq!(first.source, Source::Public);
        assert!(matches!(&first.destination, Destination::Public(address) if *address == wallet.public_address()));
        // What it brings pays for the payment and leaves coins at the address for the next few
        assert_eq!(forecast.coins, CARRY as i64, "part of a holding sent: one more holding, one more coin");
        assert_eq!(forecast.change, first.amount - forecast.fee - CARRY);
        assert!(forecast.change >= FUEL && forecast.change < FUEL + COIN / 100, "{}", forecast.change);
        assert!(FUEL >= 4 * (CARRY + forecast.fee), "what is left pays for the next few payments");
        assert!(matches!(wallet.prepare_token(&forecast), Err(Error::Build(_))));

        // A wallet without that much to spare brings what the payment needs alone
        let spare = wallet.state.utxos.values_mut().next().unwrap();
        spare.amount = 2 * COIN;
        let tight = wallet.plan_token(id, Source::Public, to.clone(), 10, 1.0).unwrap();
        let brought = tight.first.as_ref().expect("coins have to come first").amount;
        assert_eq!((tight.coins, tight.change), (forecast.coins, 0));
        assert_eq!(brought, CARRY + tight.fee);
        // The fee is a hair above the other's: what would be left is too little to keep, and goes with it
        assert!(tight.fee >= forecast.fee && tight.fee < forecast.fee + COIN / 1000, "{} against {}", tight.fee, forecast.fee);
        wallet.state.utxos.values_mut().next().unwrap().amount = 50 * COIN;

        // With coins there, the same payment costs what was forecast and can be built
        let utxo = Utxo { amount: first.amount, script_public_key: owner_script, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(3), 0), utxo);
        let plan = wallet.plan_token(id, Source::Public, to, 10, 1.0).unwrap();
        assert!(plan.first.is_none());
        assert_eq!((plan.fee, plan.coins), (forecast.fee, forecast.coins));
        // The larger piece elsewhere is left alone: the piece at the owning address is enough
        assert_eq!(plan.utxos.len(), 1);
        assert_eq!(plan.change, forecast.change);
        let unsealed = wallet.prepare_token(&plan).unwrap();
        assert_eq!((unsealed.transaction.inputs.len(), unsealed.transaction.outputs.len()), (2, 3));
        assert!(unsealed.pools.is_empty() && unsealed.bundle.is_none());
    }

    /// A buy whose coins are all in the private balance is worked out whatever it pays: the coins
    /// come to the wallet's public address first, as many as the buy and its fee take
    #[test]
    fn a_buy_of_any_size_is_worked_out_while_its_coins_are_still_to_come() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.state.tokens.followed = true;
        let descriptor = crate::token::tests::pooled();
        let id = descriptor.id();
        let market = Holding {
            token: id,
            state: TokenState::market(1_000_000 * 1_000_000, 0),
            coins: descriptor.pool_coins,
            daa_score: 0,
            path: None,
        };
        wallet.state.tokens.known.insert(id, descriptor);
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), market);
        assert!(wallet.tokens_on());

        // Nothing public, 220,000 coins private
        let mut leaf = [0; 32];
        leaf[8] = 1;
        let position = wallet.state.tree.append(&leaf, true).unwrap();
        wallet.state.tree.set_anchor();
        let held = OwnedNote { value: 220_000 * COIN, ..note(0, position) };
        wallet.state.notes.insert(held.nullifier, held);
        let balance = wallet.balance();
        assert_eq!((balance.public_spendable, balance.private_spendable), (0, 220_000 * COIN));

        // A little, about as much as the wallet used to work a payment out on, and far more
        for coins in [10 * COIN, 999 * COIN, 1_000 * COIN, 2_000 * COIN, 200_000 * COIN] {
            let plan = wallet.plan_buy(id, coins, None, 1.0).unwrap_or_else(|err| panic!("a buy for {coins}: {err}"));
            let first = plan.first.as_ref().expect("coins have to come first");
            assert_eq!(first.source, Source::Private);
            assert!(matches!(&first.destination, Destination::Public(address) if *address == wallet.public_address()));
            // What comes pays the market, sits under the dollars, pays the fee, and leaves some
            assert_eq!(plan.coins, (coins + CARRY) as i64);
            assert_eq!(first.amount, coins + CARRY + plan.fee + plan.change);
            assert!(plan.change.abs_diff(FUEL) < COIN / 100, "{}", plan.change);
        }
        // More than the wallet holds says what it holds
        let short = wallet.plan_buy(id, 230_000 * COIN, None, 1.0).unwrap_err();
        assert!(matches!(&short, Error::InsufficientFunds { available, .. } if available == "220000"), "{short}");
    }

    /// A buy for more than either balance holds alone is paid out of both: the public coins pay
    /// what they hold, and the private side brings the rest to them first
    #[test]
    fn a_buy_for_more_than_either_balance_holds_is_paid_out_of_both() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.state.tokens.followed = true;
        let descriptor = crate::token::tests::pooled();
        let id = descriptor.id();
        let market = Holding {
            token: id,
            state: TokenState::market(1_000_000 * 1_000_000, 0),
            coins: descriptor.pool_coins,
            daa_score: 0,
            path: None,
        };
        wallet.state.tokens.known.insert(id, descriptor);
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), market);

        // 150,000 coins private, and 70,000 public in two pieces at two of its addresses
        let mut leaf = [0; 32];
        leaf[8] = 1;
        let position = wallet.state.tree.append(&leaf, true).unwrap();
        wallet.state.tree.set_anchor();
        let held = OwnedNote { value: 150_000 * COIN, ..note(0, position) };
        wallet.state.notes.insert(held.nullifier, held);
        let owner_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&owner_script];
        let elsewhere = wallet.scripts.iter().find(|(_, other)| other.change).map(|(script, other)| (script.clone(), *other)).unwrap();
        let piece = |amount: u64, script: &ScriptPublicKey, path| Utxo {
            amount,
            script_public_key: script.clone(),
            daa_score: 0,
            is_coinbase: false,
            path,
        };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(2), 0), piece(50_000 * COIN, &owner_script, path));
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(3), 0), piece(20_000 * COIN, &elsewhere.0, elsewhere.1));
        let balance = wallet.balance();
        assert_eq!((balance.public_spendable, balance.private_spendable), (70_000 * COIN, 150_000 * COIN));

        // What one side holds comes out of that side, as before
        assert!(wallet.plan_buy(id, 60_000 * COIN, None, 1.0).unwrap().first.is_none());
        let private = wallet.plan_buy(id, 140_000 * COIN, None, 1.0).unwrap();
        assert_eq!(private.first.as_ref().map(|first| (first.source, first.amount > 140_000 * COIN)), Some((Source::Private, true)));

        // More than either holds: both public pieces, and the rest brought out of the private side
        for (coins, spare) in [(200_000 * COIN, FUEL), (219_990 * COIN, FUEL), (219_998 * COIN, 0)] {
            let plan = wallet.plan_buy(id, coins, None, 1.0).unwrap_or_else(|err| panic!("a buy for {coins}: {err}"));
            let first = plan.first.as_ref().expect("coins have to come first");
            assert_eq!(first.source, Source::Private);
            assert!(matches!(&first.destination, Destination::Public(address) if *address == wallet.public_address()));
            assert_eq!(plan.utxos.len(), 3, "what came and the two public pieces");
            assert_eq!(plan.utxos[0].0, COINS_TO_COME);
            assert_eq!(plan.coins, (coins + CARRY) as i64);
            // What came and the public coins pay the market, the coin under the dollars and the fee
            assert_eq!(first.amount + 70_000 * COIN, coins + CARRY + plan.fee + plan.change);
            assert!(plan.change.abs_diff(spare) < COIN / 100, "{} left of a buy for {coins}", plan.change);
            assert!(first.amount + first.fee <= 150_000 * COIN);

            // Once they came, the same buy is the forecast one and can be built
            let mut after = Wallet::new(PHRASE, NetworkType::Simnet, wallet.state.clone()).unwrap();
            after.state.notes.clear();
            after.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(4), 0), piece(first.amount, &owner_script, path));
            let buy = after.plan_buy(id, coins, None, 1.0).unwrap();
            assert!(buy.first.is_none());
            assert_eq!((buy.fee, buy.coins, buy.change, buy.utxos.len()), (plan.fee, plan.coins, plan.change, 3));
            after.prepare_token(&buy).unwrap();
        }

        // More than the two hold says what they hold together
        let short = wallet.plan_buy(id, 220_000 * COIN, None, 1.0).unwrap_err();
        assert!(matches!(&short, Error::InsufficientFunds { available, .. } if available == "220000"), "{short}");
    }
}
