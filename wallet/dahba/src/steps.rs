//! A trade or a payment of a token from start to end, for whoever sees one balance and presses one
//! button.
//!
//! A trade spends one holding of the token and a payment two of one address, both opened by coins
//! of the address that owns them. A wallet that was paid several times holds several pieces, and
//! its coins may all be in its private balance: the trade then takes transactions before it, each
//! of which has to be in a block before the next is built. [`Wallet::next_trade_step`] and
//! [`Wallet::next_token_payment_step`] say what to send next, and are asked again once it has
//! landed; [`Wallet::forecast_trade`] and [`Wallet::forecast_token_payment`] say beforehand what
//! all of it comes to.
//!
//! A token has a private side too, and whoever holds it sees one balance of the token with two
//! parts. A payment says which part it is paid from ([`TokenFrom`]). A market and a note for
//! whoever is paid are public things. A sale takes the public part and makes as much of the
//! private part public first as the public one lacks; a payment with a note out of the private
//! part makes what it pays public first ([`TokenStep::Public`]). A payment may also come out of
//! both parts as one: out of the part it names first, and what that lacks out of the other, brought
//! over first ([`TokenFrom::Either`], [`TokenFrom::PrivateFirst`]). Nothing here knows one token
//! from another: every token that has the rules of [`crate::token`] goes the same way.

use crate::{
    CARRY, Destination, Error, MAX_TOKEN_SPENDS, MarketAt, MarketMove, Plan, RESERVE_COINS, Source, TokenPlan, Trade, Wallet,
    send::build_error,
    token::{Descriptor, note_payload, owner_of},
    token_send::{FUEL, OPENS, gather_pick},
};
use kaspa_consensus_core::tx::ScriptPublicKey;
use kaspa_hashes::Hash;
use kaspa_txscript::{extract_script_pub_key_address, pay_to_address_script};
use std::cmp::Reverse;

/// Which part of the wallet's balance of a token a payment is paid from
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenFrom {
    Public,
    Private,
    /// The public part, and for what that lacks the private part, made public first
    Either,
    /// The private part, and for what that lacks the public part, made private first. With a
    /// note, which is a public thing, what the private part holds of it is made public instead.
    PrivateFirst,
}

/// What a wallet sends next on the way to a trade or a payment of a token
#[derive(Clone, Debug)]
pub enum TokenStep {
    /// Coins to the address that owns the tokens, which has none to open them with
    Coins(Plan),
    /// Pieces of the token brought together, by a payment to the wallet itself
    Gather(TokenPlan),
    /// All that a payment out of the private part pays, made public first: a payment with a note
    /// is a public one. Once this is in a block the payment is asked for again as one out of the
    /// public part ([`TokenFrom::Public`]), and whoever asks is the one to remember that.
    Public(TokenPlan),
    /// The trade or the payment itself
    Last(TokenPlan),
}

/// What a trade or a payment of a token comes to, with everything it takes first
#[derive(Clone, Debug)]
pub struct Forecast {
    pub descriptor: Descriptor,
    /// The trade as the market would take it now. `None` for a payment.
    pub trade: Option<Trade>,
    /// How many transactions it takes in all
    pub transactions: usize,
    /// The network fees of all of them, in sompi. Those of the pieces brought together are taken
    /// to be what the first of them costs.
    pub fee: u64,
    /// Coins that go under the holdings it makes, in sompi; negative for coins that come back from
    /// under the holdings it ends. The coins of a trade itself are not in it.
    pub under: i64,
    /// What one of the wallet's two balances sends over to the other first, where the one the
    /// trade or the payment is made from is short. It is a transaction more and a wait for its
    /// block, and the form says so. For a trade made straight out of the private balance
    /// (`Wallet::trade_out_of_private`) it is what that balance pays in the trade's own
    /// transaction: nothing goes first, and `transactions` is one.
    pub brings: Option<Brought>,
}

/// What crosses from one of the wallet's two balances to the other before a trade or a payment
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Brought {
    /// The balance it comes out of
    pub from: Source,
    /// How much: in sompi for coins, in the token's smallest unit else
    pub amount: u64,
    /// Coins, for the fee or to open a holding; else the token itself
    pub coins: bool,
}

impl Brought {
    /// The coins a plan has sent first, where they come out of the private balance: the token's
    /// public side is at a public address, and coins that go there from another public address
    /// of the wallet cross nothing
    fn coins_of(first: Option<&Plan>) -> Option<Self> {
        first.filter(|first| first.source == Source::Private).map(|first| Brought { from: Source::Private, amount: first.amount, coins: true })
    }

    /// What a trade made straight out of the private balance takes out of it, in its own
    /// transaction: the tokens of a sale, the coins of a buy. `None` for a trade with no private
    /// side.
    fn in_trade(plan: &TokenPlan, trade: &Trade) -> Option<Self> {
        if !plan.is_proven() {
            return None;
        }
        let sale = matches!(plan.market, Some(MarketMove::Sell(_)));
        Some(Brought { from: Source::Private, amount: if sale { trade.tokens } else { trade.coins }, coins: !sale })
    }
}

impl Forecast {
    /// What is brought over first, for a form: how much, of what, out of which balance
    pub fn brought(&self) -> Option<(String, String, &'static str)> {
        let brought = self.brings?;
        let from = if brought.from == Source::Private { "private" } else { "public" };
        Some(match brought.coins {
            true => (crate::format_amount(brought.amount), "DAH".into(), from),
            false => (self.descriptor.format(brought.amount), self.descriptor.ticker.clone(), from),
        })
    }
}

/// What bringing pieces together comes to
struct Joined {
    /// How many transactions
    steps: usize,
    /// How many of them make one piece of two, which frees the coin under one
    merged: usize,
    /// The pieces as they are then: the address that owns each and what it holds, largest first
    pieces: Vec<([u8; 32], u64)>,
}

fn signed(coins: u64) -> i64 {
    i64::try_from(coins).unwrap_or(i64::MAX)
}

/// What the first payment of a plan is, and the plan where it has none
fn step_of(mut plan: TokenPlan, before_the_last: bool) -> TokenStep {
    match plan.first.take() {
        Some(first) => TokenStep::Coins(first),
        None if before_the_last => TokenStep::Gather(plan),
        None => TokenStep::Last(plan),
    }
}

/// Pieces of a token, each the address that owns it and what it holds, as bringing them together
/// leaves them for one transaction to spend `needed` out of `pieces` of them
fn joined_of(mut mine: Vec<([u8; 32], u64)>, needed: u64, pieces: usize) -> Joined {
    mine.sort_by_key(|(owner, amount)| (Reverse(*amount), *owner));
    let (mut steps, mut merged) = (0usize, 0usize);
    // Every step ends a piece or brings one home: there are never more than twice the pieces
    for _ in 0..mine.len().saturating_mul(2) {
        let Some((home, mut spent)) = gather_pick(&mine, needed, pieces) else { break };
        spent.sort_unstable_by_key(|at| Reverse(*at));
        let amount = spent.iter().fold(0u64, |total, at| total.saturating_add(mine.remove(*at).1));
        mine.push((home, amount));
        mine.sort_by_key(|(owner, amount)| (Reverse(*amount), *owner));
        steps = steps.saturating_add(1);
        merged = merged.saturating_add(usize::from(spent.len() > 1));
    }
    Joined { steps, merged, pieces: mine }
}

/// How many times private notes that hold `values`, largest first, are brought together before
/// one payment, which spends [`MAX_TOKEN_SPENDS`] of them, holds `needed`
fn merges_of(mut values: Vec<u64>, needed: u64) -> usize {
    let most = |values: &[u64]| values.iter().take(MAX_TOKEN_SPENDS).fold(0u64, |total, value| total.saturating_add(*value));
    let mut merges = 0usize;
    while most(&values) < needed && values.len() > MAX_TOKEN_SPENDS {
        let together = most(&values);
        values.drain(..MAX_TOKEN_SPENDS);
        values.push(together);
        values.sort_unstable_by_key(|value| Reverse(*value));
        merges = merges.saturating_add(1);
    }
    merges
}

/// What a part of the way comes to: how many transactions, their fees, and the coins that go
/// under what it makes
struct Part {
    transactions: usize,
    fee: u64,
    under: i64,
}

impl Wallet {
    /// The wallet's public holdings of a token that can be spent now: the address that owns each
    /// and what it holds
    fn public_pieces(&self, id: Hash) -> Vec<([u8; 32], u64)> {
        self.spendable_holdings(id).map(|(_, holding)| (holding.state.owner, holding.amount())).collect()
    }

    /// The wallet's public holdings of a token as bringing them together leaves them, for one
    /// transaction to spend `needed` out of `pieces` of them
    fn joined(&self, id: Hash, needed: u64, pieces: usize) -> Joined {
        joined_of(self.public_pieces(id), needed, pieces)
    }

    /// How much of `needed` the wallet's public holdings of a token lack, where its private ones
    /// hold that. `None` where the public ones hold it all.
    fn lacks_in_public(&self, id: Hash, needed: u64) -> Result<Option<u64>, Error> {
        let public = self.public_pieces(id).iter().fold(0u64, |total, (_, held)| total.saturating_add(*held));
        let Some(short) = needed.checked_sub(public).filter(|short| *short > 0) else { return Ok(None) };
        let private = self.token_note_values(id).iter().fold(0u64, |total, value| total.saturating_add(*value));
        if private < short {
            let descriptor = self.token(id).ok_or(Error::UnknownToken)?;
            let (ticker, needed, available) =
                (descriptor.ticker.clone(), descriptor.format(needed), descriptor.format(public.saturating_add(private)));
            return Err(Error::NotEnoughToken { ticker, needed, available });
        }
        Ok(Some(short))
    }

    /// The address of the wallet that tokens made public come to: the one that holds most of the
    /// token already, where they are one piece with the rest after one joining; else one that has
    /// coins, which open the holding; else the current one.
    fn home_script(&self, id: Hash) -> ScriptPublicKey {
        let pieces = self.public_pieces(id);
        let held = |owner: &[u8; 32]| pieces.iter().filter(|(of, _)| of == owner).fold(0u64, |total, (_, held)| total.saturating_add(*held));
        if let Some(script) = pieces.iter().map(|(owner, _)| *owner).max_by_key(|owner| (held(owner), *owner)).and_then(|owner| {
            self.scripts.keys().find(|script| owner_of(script) == owner).cloned()
        }) {
            return script;
        }
        let with_coins = self
            .state
            .utxos
            .iter()
            .filter(|(_, utxo)| self.scripts.get(&utxo.script_public_key).is_some_and(|path| !path.change))
            .max_by_key(|(outpoint, utxo)| (utxo.amount, outpoint.transaction_id.as_bytes(), outpoint.index))
            .map(|(_, utxo)| utxo.script_public_key.clone());
        with_coins.unwrap_or_else(|| pay_to_address_script(&self.public_address()))
    }

    /// The wallet's own private address
    fn own_private(&self) -> Destination {
        self.own_destination(Source::Public)
    }

    /// How much of `needed` the wallet's private notes of a token lack, where its public holdings
    /// hold that. `None` where the private ones hold it all.
    fn lacks_in_private(&self, id: Hash, needed: u64) -> Result<Option<u64>, Error> {
        let private = self.token_note_values(id).iter().fold(0u64, |total, value| total.saturating_add(*value));
        let Some(short) = needed.checked_sub(private).filter(|short| *short > 0) else { return Ok(None) };
        let public = self.public_pieces(id).iter().fold(0u64, |total, (_, held)| total.saturating_add(*held));
        if public < short {
            let descriptor = self.token(id).ok_or(Error::UnknownToken)?;
            let (ticker, needed, available) =
                (descriptor.ticker.clone(), descriptor.format(needed), descriptor.format(public.saturating_add(private)));
            return Err(Error::NotEnoughToken { ticker, needed, available });
        }
        Ok(Some(short))
    }

    /// Where a token goes that is moved out of one part of the wallet's balance into the other:
    /// out of the public part to its private address, out of the private part to the public
    /// address that holds most of the token already
    pub fn own_token_destination(&self, id: Hash, from: Source) -> Destination {
        match from {
            Source::Public => self.own_private(),
            Source::Private => match extract_script_pub_key_address(&self.home_script(id), self.keys.network.into()) {
                Ok(address) => Destination::Public(address),
                Err(_) => self.own_destination(Source::Private),
            },
        }
    }

    /// What to send next toward a payment of `amount` out of the private side of a token. A wallet
    /// whose notes of it are in more pieces than one payment spends pays itself first, so that
    /// they are fewer; one with no private coins for the fee brings coins over first. With
    /// `in_parts`, tokens that are made public for the wallet itself come out in as much as the
    /// token's reserves give at once, and the rest the next time this is asked.
    fn private_step(&self, id: Hash, to: &Destination, amount: u64, feerate: f64, last: bool, in_parts: bool) -> Result<TokenStep, Error> {
        match self.plan_token(id, Source::Private, to.clone(), amount, feerate) {
            Err(Error::TokenInPieces { .. }) => {
                let most = self.token_note_values(id).iter().take(MAX_TOKEN_SPENDS).fold(0u64, |total, value| total.saturating_add(*value));
                Ok(step_of(self.plan_token(id, Source::Private, self.own_private(), most, feerate)?, true))
            }
            Err(Error::ReserveInPieces { ticker, most }) if in_parts => {
                let mut reserves: Vec<u64> = self.spendable_reserves(id).map(|(_, reserve)| reserve.amount()).collect();
                reserves.sort_unstable_by_key(|held| Reverse(*held));
                let part = reserves.iter().take(2).fold(0u64, |total, held| total.saturating_add(*held)).min(amount);
                if part == 0 {
                    return Err(Error::ReserveInPieces { ticker, most });
                }
                Ok(step_of(self.plan_token(id, Source::Private, to.clone(), part, feerate)?, true))
            }
            plan => Ok(step_of(plan?, !last)),
        }
    }

    /// What a payment of `amount` out of the private side of a token comes to
    fn private_part(&self, id: Hash, to: &Destination, amount: u64, feerate: f64) -> Result<Part, Error> {
        let under = if matches!(to, Destination::Public(_)) { signed(CARRY) } else { 0 };
        let merges = merges_of(self.token_note_values(id), amount);
        // The first of them is what each is taken to cost: the payment itself where nothing is
        // brought together before it
        let plan = match self.private_step(id, to, amount, feerate, true, false)? {
            TokenStep::Coins(first) => {
                // Asked again as the step itself would be, to have the plan the coins are for
                let plan = match self.plan_token(id, Source::Private, to.clone(), amount, feerate) {
                    Err(Error::TokenInPieces { .. }) => {
                        let most =
                            self.token_note_values(id).iter().take(MAX_TOKEN_SPENDS).fold(0u64, |total, value| total.saturating_add(*value));
                        self.plan_token(id, Source::Private, self.own_private(), most, feerate)?
                    }
                    plan => plan?,
                };
                (plan.fee, Some(first.fee))
            }
            TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan) => (plan.fee, None),
        };
        let (each, first) = plan;
        let payments = merges.saturating_add(1);
        Ok(Part {
            transactions: payments.saturating_add(usize::from(first.is_some())),
            fee: each.saturating_mul(u64::try_from(payments).unwrap_or(u64::MAX)).saturating_add(first.unwrap_or(0)),
            under,
        })
    }

    /// What a payment of `amount` out of the private side of a token comes to once `came` more of
    /// the token has come there out of the public side, in one note
    fn private_part_once_came(&self, id: Hash, to: &Destination, amount: u64, came: u64, feerate: f64) -> Result<Part, Error> {
        let under = if matches!(to, Destination::Public(_)) { signed(CARRY) } else { 0 };
        let mut values = self.token_note_values(id);
        values.push(came);
        values.sort_unstable_by_key(|value| Reverse(*value));
        let most = values.iter().take(MAX_TOKEN_SPENDS).fold(0u64, |total, value| total.saturating_add(*value));
        let merges = merges_of(values, amount);
        // Each payment is taken to cost what the first of them does: the payment itself where
        // nothing is brought together before it
        let plan = match self.plan_once_private(id, to.clone(), amount, came, feerate) {
            Err(Error::TokenInPieces { .. }) => self.plan_once_private(id, self.own_private(), most, came, feerate)?,
            plan => plan?,
        };
        let payments = merges.saturating_add(1);
        let first = plan.first.as_ref().map(|first| first.fee);
        Ok(Part {
            transactions: payments.saturating_add(usize::from(first.is_some())),
            fee: plan.fee.saturating_mul(u64::try_from(payments).unwrap_or(u64::MAX)).saturating_add(first.unwrap_or(0)),
            under,
        })
    }

    /// The step that brings `short` of a token over to the private part of the wallet's balance,
    /// out of the public one: pieces brought together first where one does not hold it
    fn make_private_step(&self, id: Hash, short: u64, feerate: f64) -> Result<TokenStep, Error> {
        match self.plan_token_gather(id, short, 1, feerate)? {
            Some(gather) => Ok(step_of(gather, true)),
            None => Ok(step_of(self.plan_token(id, Source::Public, self.own_private(), short, feerate)?, true)),
        }
    }

    /// What to send next toward a trade in a token's market: a buy that pays `amount` coins in all,
    /// or a sale of `amount` of the token. Asked again once what it answered is in a block, until
    /// it answers the trade itself.
    ///
    /// A trade the public side does not hold goes straight out of the private one where that
    /// holds all of it, in the one transaction that is the trade, and what it brings goes into the
    /// private balance in that transaction too (`trade_out_of_private`). Else a sale comes out of
    /// the public side, and what that lacks of it is made public first.
    pub fn next_trade_step(&self, id: Hash, buy: bool, amount: u64, at: Option<&MarketAt>, feerate: f64) -> Result<TokenStep, Error> {
        self.next_trade_step_taking(id, buy, amount, at, None, feerate)
    }

    /// [`Wallet::next_trade_step`] for a trade proven ahead of its press: `taking` is what that
    /// proof brings into the private balance ([`TokenPlan::taken_by`]). A trade straight out of
    /// the private balance then brings that, where the market gives as much, and the proof goes
    /// into it as it was made.
    pub fn next_trade_step_taking(
        &self,
        id: Hash,
        buy: bool,
        amount: u64,
        at: Option<&MarketAt>,
        taking: Option<u64>,
        feerate: f64,
    ) -> Result<TokenStep, Error> {
        if let Some(plan) = self.trade_out_of_private(id, buy, amount, at, taking, feerate)? {
            return Ok(TokenStep::Last(plan));
        }
        if buy {
            return Ok(step_of(self.plan_buy(id, amount, at, feerate)?, false));
        }
        if let Some(short) = self.lacks_in_public(id, amount)? {
            return self.make_public_step(id, short, feerate);
        }
        match self.plan_token_gather(id, amount, 1, feerate)? {
            Some(gather) => Ok(step_of(gather, true)),
            None => Ok(step_of(self.plan_sell(id, amount, at, feerate)?, false)),
        }
    }

    /// The trade as one transaction straight out of the private balance, where the public one
    /// does not hold it and the private one holds all of it: a sale of private tokens into the
    /// market ([`Wallet::plan_sell_private`]), its coins into the private balance; a buy paid by
    /// private coins ([`Wallet::plan_buy_private`]), its tokens into the private side. `None`
    /// where the public balance holds the trade, which then takes no proof at all, and where the
    /// private one does not hold it in one payment: the trade then goes by the steps it went by
    /// before. An error of the trade itself (no market, too small a trade) is said by those steps
    /// too, and is left to them. `taking`: as for [`Wallet::next_trade_step_taking`].
    fn trade_out_of_private(
        &self,
        id: Hash,
        buy: bool,
        amount: u64,
        at: Option<&MarketAt>,
        taking: Option<u64>,
        feerate: f64,
    ) -> Result<Option<TokenPlan>, Error> {
        if buy {
            // A buy the public coins pay as they are, or after a payment between two public
            // addresses of the wallet, crosses nothing
            let public = self.plan_buy(id, amount, at, feerate);
            let crosses = match &public {
                Ok(plan) => plan.first.as_ref().is_some_and(|first| first.source == Source::Private),
                Err(Error::InsufficientFunds { .. }) => true,
                Err(_) => false,
            };
            return Ok(if crosses { self.plan_buy_private(id, amount, at, taking, feerate).ok() } else { None });
        }
        match self.lacks_in_public(id, amount) {
            Ok(Some(_)) => Ok(self.plan_sell_private(id, amount, at, taking, feerate).ok()),
            _ => Ok(None),
        }
    }

    /// The step that makes `short` of a token public, to the wallet's own address: in one payment
    /// that waits for no other where that goes (`make_public_at_once`)
    fn make_public_step(&self, id: Hash, short: u64, feerate: f64) -> Result<TokenStep, Error> {
        if let Some(plan) = self.make_public_at_once(id, short, feerate) {
            return Ok(TokenStep::Gather(plan));
        }
        let home = extract_script_pub_key_address(&self.home_script(id), self.keys.network.into()).map_err(build_error)?;
        self.private_step(id, &Destination::Public(home), short, feerate, false, true)
    }

    /// `short` of a token made public at its home address for the wallet to spend there right
    /// after, with the coin that opens it there in the same payment: where that coin would else
    /// come out of the private balance in a payment of its own, that is a proof less and a block
    /// less to wait for. The coin is [`FUEL`] where the private coins have that to spare, for what
    /// comes after, as a payment of its own would bring; else [`OPENS`]. `None` where the address
    /// has a coin or the public balance brings one, and where it does not go in one payment (the
    /// notes are in pieces, the private coins are short): the steps are then as they were.
    fn make_public_with_coin(&self, id: Hash, short: u64, feerate: f64) -> Option<TokenPlan> {
        let home = self.home_script(id);
        if !self.coin_comes_private(&home, feerate) {
            return None;
        }
        let address = extract_script_pub_key_address(&home, self.keys.network.into()).ok()?;
        [FUEL, OPENS].into_iter().find_map(|opens| {
            self.plan_token_opening(id, address.clone(), short, opens, feerate).ok().filter(|plan| plan.first.is_none())
        })
    }

    /// `short` of a token made public at its home address in one payment that waits for no other,
    /// with as few proofs as it can: paid by the coins at that address where it has enough
    /// ([`Wallet::plan_token_paid_at_home`]), one proof; else out of the private coins with the coin
    /// that opens it beside it (`make_public_with_coin`), two. `None` where neither goes: the steps
    /// are then as they were, the coins or the pieces it waits for first.
    fn make_public_at_once(&self, id: Hash, short: u64, feerate: f64) -> Option<TokenPlan> {
        let home = self.home_script(id);
        self.plan_token_paid_at_home(id, &home, short, feerate).ok().or_else(|| self.make_public_with_coin(id, short, feerate))
    }

    /// What a trade comes to, with the coins that have to come first, the tokens that have to be
    /// made public and the pieces that have to be brought together
    pub fn forecast_trade(&self, id: Hash, buy: bool, amount: u64, at: Option<&MarketAt>, feerate: f64) -> Result<Forecast, Error> {
        let of_plan = |plan: TokenPlan| {
            let (Some(MarketMove::Buy(trade)) | Some(MarketMove::Sell(trade))) = plan.market else { return Err(Error::NoMarket) };
            let traded = if buy { signed(trade.coins) } else { signed(trade.coins).saturating_neg() };
            Ok(Forecast {
                trade: Some(trade),
                transactions: 1usize.saturating_add(usize::from(plan.first.is_some())),
                fee: plan.fees(),
                // The coin that comes beside what is bought is no coin under it: it stays the wallet's
                under: plan.coins.saturating_sub(traded).saturating_sub(signed(plan.opening_coin())),
                brings: Brought::coins_of(plan.first.as_ref()).or_else(|| Brought::in_trade(&plan, &trade)),
                descriptor: plan.descriptor,
            })
        };
        if let Some(plan) = self.trade_out_of_private(id, buy, amount, at, None, feerate)? {
            return of_plan(plan);
        }
        if buy {
            return of_plan(self.plan_buy(id, amount, at, feerate)?);
        }
        if let Some(short) = self.lacks_in_public(id, amount)? {
            let (descriptor, market_at) = self.market_to_trade(id, at)?;
            let trade = market_at.2.sell(amount).ok_or(Error::TradeTooSmall)?;
            return self.forecast_once_public(descriptor, short, amount, 1, Some((&market_at, trade)), None, &[], feerate);
        }
        let Some(gather) = self.plan_token_gather(id, amount, 1, feerate)? else {
            return of_plan(self.plan_sell(id, amount, at, feerate)?);
        };
        let (descriptor, (_, _, market)) = self.market_to_trade(id, at)?;
        let trade = market.sell(amount).ok_or(Error::TradeTooSmall)?;
        let joined = self.joined(id, amount, 1);
        // The sale comes out of the smallest piece that holds it, and ends a piece it empties
        let ends = joined.pieces.iter().map(|(_, held)| *held).filter(|held| *held >= amount).min() == Some(amount);
        Ok(self.after_joining(descriptor, Some(trade), &gather, &joined, i64::from(ends).saturating_neg()))
    }

    /// What a sale or a payment out of the public side of `amount` comes to where `short` of it is
    /// made public first: the making public, the pieces brought together after it, and the sale
    /// or the payment itself, which spends `pieces` holdings. `to_private`: the private address a
    /// payment goes to, where it goes to one.
    #[allow(clippy::too_many_arguments)]
    fn forecast_once_public(
        &self,
        descriptor: Descriptor,
        short: u64,
        amount: u64,
        pieces: usize,
        sale: Option<(&MarketAt, Trade)>,
        to_private: Option<&Destination>,
        note: &[u8],
        feerate: f64,
    ) -> Result<Forecast, Error> {
        let id = descriptor.id();
        let home = self.home_script(id);
        let address = extract_script_pub_key_address(&home, self.keys.network.into()).map_err(build_error)?;
        // Made public in one payment where that goes (`make_public_step`), with the coin that
        // opens it there where that would else come out of the private balance on its own
        let at_once = self.make_public_at_once(id, short, feerate);
        let made = match &at_once {
            Some(plan) => Part { transactions: 1, fee: plan.fee, under: signed(CARRY) },
            None => self.private_part(id, &Destination::Public(address), short, feerate)?,
        };
        let coin = at_once.as_ref().map_or(0, TokenPlan::opening_coin);
        let mut mine = self.public_pieces(id);
        mine.push((owner_of(&home), short));
        let joined = joined_of(mine, amount, pieces);
        // What the last one spends: the smallest piece that holds it, or all of two
        let held = joined.pieces.iter().map(|(_, held)| *held).filter(|held| *held >= amount).min().unwrap_or(amount);
        let trade = sale.map(|(_, trade)| trade);
        let last = self.plan_once_public(id, &home, held, amount, sale, to_private, note, coin, feerate)?;
        let ended = i64::from(held == amount);
        // A sale makes no holding, and neither does a payment to a private address: what it pays
        // goes into the token's reserve, which is there
        let made_by_last = if sale.is_some() || to_private.is_some() { 0 } else { 1 };
        let payments = joined.steps.saturating_add(1);
        // Bringing two pieces together costs more than a sale or a payment does: each such step
        // is taken to cost what two made one cost
        let join = if joined.steps > 0 { Some(self.plan_join_once_public(id, &home, amount, feerate)?) } else { None };
        let joins = join.as_ref().map_or(0, |join| join.fee.saturating_mul(u64::try_from(joined.steps).unwrap_or(u64::MAX)));
        // No coins come first where the one that opens them came with the tokens
        let first = if coin > 0 { None } else { join.as_ref().and_then(|join| join.first.as_ref()).or(last.first.as_ref()) };
        let holdings = 1i64.saturating_sub(ended).saturating_sub(i64::try_from(joined.merged).unwrap_or(i64::MAX)).saturating_add(made_by_last);
        Ok(Forecast {
            descriptor,
            trade,
            transactions: made.transactions.saturating_add(payments).saturating_add(usize::from(first.is_some())),
            fee: made.fee.saturating_add(joins).saturating_add(last.fee).saturating_add(first.map_or(0, |first| first.fee)),
            under: holdings.saturating_mul(signed(CARRY)),
            brings: Some(Brought { from: Source::Private, amount: short, coins: false }),
        })
    }

    /// A forecast of what comes after pieces were brought together: `last` is how many holdings
    /// the trade or payment itself makes, less those it ends
    fn after_joining(&self, descriptor: Descriptor, trade: Option<Trade>, gather: &TokenPlan, joined: &Joined, last: i64) -> Forecast {
        let transactions = joined.steps.saturating_add(1);
        let fee = gather.fee.saturating_mul(u64::try_from(transactions).unwrap_or(u64::MAX));
        let first = gather.first.as_ref();
        let pieces = last.saturating_sub(i64::try_from(joined.merged).unwrap_or(i64::MAX));
        Forecast {
            descriptor,
            trade,
            transactions: transactions.saturating_add(usize::from(first.is_some())),
            fee: fee.saturating_add(first.map_or(0, |first| first.fee)),
            under: pieces.saturating_mul(signed(CARRY)),
            brings: Brought::coins_of(first),
        }
    }

    /// A payment out of the public side of a token as one transaction would make it now: with
    /// `note` where there is one
    fn plan_token_payment(&self, id: Hash, to: &Destination, amount: u64, note: &[u8], feerate: f64) -> Result<TokenPlan, Error> {
        match to {
            Destination::Public(address) if !note.is_empty() => self.plan_token_noted(id, address.clone(), amount, note, feerate),
            to => self.plan_token(id, Source::Public, to.clone(), amount, feerate),
        }
    }

    /// Which part a payment really comes out of, and whether it can be made at all: a note is for
    /// a payment to a public address
    fn settled_from(&self, id: Hash, from: TokenFrom, to: &Destination, amount: u64, note: &[u8]) -> Result<TokenFrom, Error> {
        if !note.is_empty() && (note_payload(note).is_none() || matches!(to, Destination::Private(_))) {
            return Err(Error::BadNote);
        }
        Ok(match (from, to) {
            // To a private address out of whichever part holds it: the private one where it does
            // and both parts as one where neither holds it alone
            (TokenFrom::Either, Destination::Private(_)) => {
                let private = self.token_note_values(id).iter().fold(0u64, |total, value| total.saturating_add(*value));
                if private >= amount { TokenFrom::Private } else { TokenFrom::Either }
            }
            // With a note all of it ends public: what the private part holds of it is made
            // public, and the rest is public already
            (TokenFrom::PrivateFirst, _) if !note.is_empty() => {
                let private = self.token_note_values(id).iter().fold(0u64, |total, value| total.saturating_add(*value));
                if private >= amount { TokenFrom::Private } else { TokenFrom::Either }
            }
            (from, _) => from,
        })
    }

    /// How many holdings a payment out of the public side to `to` spends: two of one address to a
    /// public address, one to a private address, where the token's reserve is the other
    fn pieces_to(to: &Destination) -> usize {
        if matches!(to, Destination::Public(_)) { 2 } else { 1 }
    }

    /// What to send next toward a payment of `amount` of a token to `to`, out of the part of the
    /// wallet's balance `from` names, which carries `note` where that is not empty. Asked again
    /// once what it answered is in a block, until it answers the payment itself.
    pub fn next_token_payment_step(
        &self,
        id: Hash,
        from: TokenFrom,
        to: &Destination,
        amount: u64,
        note: &[u8],
        feerate: f64,
    ) -> Result<TokenStep, Error> {
        match self.settled_from(id, from, to, amount, note)? {
            // With a note: all of it made public first, to the wallet itself
            TokenFrom::Private if !note.is_empty() => {
                if let Some(made) = self.make_public_at_once(id, amount, feerate) {
                    return Ok(TokenStep::Public(made));
                }
                let own = self.own_token_destination(id, Source::Private);
                return Ok(match self.private_step(id, &own, amount, feerate, true, false)? {
                    TokenStep::Last(made) => TokenStep::Public(made),
                    before => before,
                });
            }
            TokenFrom::Private => return self.private_step(id, to, amount, feerate, true, false),
            TokenFrom::PrivateFirst => {
                return match self.lacks_in_private(id, amount)? {
                    Some(short) => self.make_private_step(id, short, feerate),
                    None => self.private_step(id, to, amount, feerate, true, false),
                };
            }
            TokenFrom::Either => {
                if let Some(short) = self.lacks_in_public(id, amount)? {
                    return self.make_public_step(id, short, feerate);
                }
            }
            TokenFrom::Public => {}
        }
        match self.plan_token_gather(id, amount, Self::pieces_to(to), feerate)? {
            Some(gather) => Ok(step_of(gather, true)),
            None => Ok(step_of(self.plan_token_payment(id, to, amount, note, feerate)?, false)),
        }
    }

    /// What a payment of a token comes to, with the coins that have to come first, the tokens
    /// that have to be made public and the pieces that have to be brought together
    pub fn forecast_token_payment(
        &self,
        id: Hash,
        from: TokenFrom,
        to: &Destination,
        amount: u64,
        note: &[u8],
        feerate: f64,
    ) -> Result<Forecast, Error> {
        let descriptor = self.token(id).ok_or(Error::UnknownToken)?.clone();
        let pieces = Self::pieces_to(to);
        let to_private = Some(to).filter(|to| matches!(to, Destination::Private(_)));
        let settled = self.settled_from(id, from, to, amount, note)?;
        // Out of the private part where that holds it all
        let settled = match settled {
            TokenFrom::PrivateFirst if self.lacks_in_private(id, amount)?.is_none() => TokenFrom::Private,
            settled => settled,
        };
        match settled {
            // All of it is made public because a note is a public thing, and not because a balance
            // is short: nothing is said to be brought over
            TokenFrom::Private if !note.is_empty() => {
                let forecast = self.forecast_once_public(descriptor, amount, amount, pieces, None, None, note, feerate)?;
                return Ok(Forecast { brings: None, ..forecast });
            }
            TokenFrom::Private => {
                let part = self.private_part(id, to, amount, feerate)?;
                return Ok(Forecast { descriptor, trade: None, transactions: part.transactions, fee: part.fee, under: part.under, brings: None });
            }
            // What the private part lacks comes over first, as a payment of the wallet to its own
            // private address, and then all of it is paid out of the private part
            TokenFrom::PrivateFirst => {
                let short = self.lacks_in_private(id, amount)?.unwrap_or(0);
                let brought = self.forecast_token_payment(id, TokenFrom::Public, &self.own_private(), short, &[], feerate)?;
                let part = self.private_part_once_came(id, to, amount, short, feerate)?;
                return Ok(Forecast {
                    descriptor,
                    trade: None,
                    transactions: brought.transactions.saturating_add(part.transactions),
                    fee: brought.fee.saturating_add(part.fee),
                    under: brought.under.saturating_add(part.under),
                    brings: Some(Brought { from: Source::Public, amount: short, coins: false }),
                });
            }
            TokenFrom::Either => {
                if let Some(short) = self.lacks_in_public(id, amount)? {
                    return self.forecast_once_public(descriptor, short, amount, pieces, None, to_private, note, feerate);
                }
            }
            TokenFrom::Public => {}
        }
        // A payment to a private address makes no holding but the token's reserve, which is
        // there already unless this is the first of the token that goes private
        let to_private = to_private.is_some();
        let opens = to_private && self.spendable_reserves(id).next().is_none();
        let Some(gather) = self.plan_token_gather(id, amount, pieces, feerate)? else {
            let plan = self.plan_token_payment(id, to, amount, note, feerate)?;
            return Ok(Forecast {
                trade: None,
                transactions: 1usize.saturating_add(usize::from(plan.first.is_some())),
                fee: plan.fees(),
                under: plan.coins,
                brings: Brought::coins_of(plan.first.as_ref()),
                descriptor: plan.descriptor,
            });
        };
        let joined = self.joined(id, amount, pieces);
        // The payment makes a holding for whoever is paid. It comes out of the smallest piece that
        // holds it, which it ends where it empties it; else out of two of one address, and what
        // they hold over it stays as one piece.
        let single = joined.pieces.iter().map(|(_, held)| *held).filter(|held| *held >= amount).min();
        let ended = match single {
            Some(held) => i64::from(held == amount),
            None => {
                let two_of = |owner: &[u8; 32]| {
                    let of_owner = joined.pieces.iter().filter(|(of, _)| of == owner).take(2);
                    of_owner.fold(0u64, |total, (_, held)| total.saturating_add(*held))
                };
                let most = joined.pieces.iter().map(|(owner, _)| two_of(owner)).max().unwrap_or(0);
                if most == amount { 2 } else { 1 }
            }
        };
        let made = i64::from(!to_private);
        let mut forecast = self.after_joining(descriptor, None, &gather, &joined, made.saturating_sub(ended));
        if opens {
            forecast.under = forecast.under.saturating_add(signed(RESERVE_COINS));
        }
        // A payment to a private address carries a proof, and costs more than bringing pieces
        // together does: its fee is what one like it costs now out of the largest piece, with
        // something of the piece left over, as the most it can come to
        if to_private {
            let largest = self.public_pieces(id).iter().map(|(_, held)| *held).max().unwrap_or(0);
            let sample = if largest > 1 { largest.saturating_sub(1) } else { largest };
            if let Ok(like) = self.plan_token(id, Source::Public, to.clone(), sample.min(amount), feerate) {
                forecast.fee = forecast.fee.saturating_sub(gather.fee).saturating_add(like.fee);
            }
        }
        Ok(forecast)
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    const A: [u8; 32] = [1; 32];
    const B: [u8; 32] = [2; 32];

    /// The steps `gather_pick` takes on pieces until one transaction can spend `needed`
    fn steps(mut mine: Vec<([u8; 32], u64)>, needed: u64, pieces: usize) -> (usize, Vec<([u8; 32], u64)>) {
        let mut steps = 0;
        mine.sort_by_key(|(owner, amount)| (Reverse(*amount), *owner));
        while let Some((home, mut spent)) = gather_pick(&mine, needed, pieces) {
            spent.sort_unstable_by_key(|at| Reverse(*at));
            let amount = spent.iter().map(|at| mine.remove(*at).1).sum();
            mine.push((home, amount));
            mine.sort_by_key(|(owner, amount)| (Reverse(*amount), *owner));
            steps += 1;
            assert!(steps < 100, "bringing pieces together ends");
        }
        (steps, mine)
    }

    use crate::{
        OwnedNote, State,
        state::Utxo,
        token::TokenState,
        token_send::{FUEL, OPENS},
        tokens::{Holding, TokenPool},
    };
    use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType, tx::TransactionOutpoint};

    const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";

    /// A wallet with 60 of a token in one public holding, 40 of it in one private note, and coins
    /// in both balances
    fn two_parts() -> (Wallet, Hash) {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.state.tokens.followed = true;
        let descriptor = crate::token::tests::descriptor();
        let id = descriptor.id();
        wallet.state.tokens.known.insert(id, descriptor);
        let owner_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&owner_script];
        let holding = Holding { token: id, state: TokenState::new(60, owner_of(&owner_script)), coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), holding);
        let reserve = Holding { token: id, state: TokenState::reserve(40, id), coins: RESERVE_COINS, daa_score: 0, path: None };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(2), 0), reserve);
        let coins = Utxo { amount: 50 * SOMPI_PER_KASPA, script_public_key: owner_script, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(3), 0), coins);

        let note = |value: u64, position: u64, mark: u8| {
            let mut nullifier = [mark; 32];
            nullifier[..8].copy_from_slice(&position.to_le_bytes());
            OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position, nullifier }
        };
        let mut leaf = [0; 32];
        leaf[8] = 1;
        let mut pool = TokenPool { followed: true, ..TokenPool::default() };
        let position = pool.tree.append(&leaf, true).unwrap();
        pool.tree.set_anchor();
        let held = note(40, position, 1);
        pool.notes.insert(held.nullifier, held);
        wallet.state.tokens.pools.insert(id, pool);
        let position = wallet.state.tree.append(&leaf, true).unwrap();
        wallet.state.tree.set_anchor();
        let private_coins = note(50 * SOMPI_PER_KASPA, position, 2);
        wallet.state.notes.insert(private_coins.nullifier, private_coins);
        (wallet, id)
    }

    /// Another wallet's public address
    fn someone() -> Destination {
        let other = "letter advice cage absurd amount doctor acoustic avoid letter advice cage above";
        Destination::Public(Wallet::new(other, NetworkType::Simnet, State::default()).unwrap().public_address())
    }

    #[test]
    fn a_private_payment_of_more_than_the_private_part_brings_the_rest_over_first() {
        let (wallet, id) = two_parts();
        let to = someone();
        // What the private part holds is paid out of it, with nothing before it
        let step = wallet.next_token_payment_step(id, TokenFrom::PrivateFirst, &to, 40, &[], 1.0).unwrap();
        assert!(matches!(&step, TokenStep::Last(plan) if plan.source == Source::Private && plan.amount == 40), "{step:?}");
        let alone = wallet.forecast_token_payment(id, TokenFrom::PrivateFirst, &to, 40, &[], 1.0).unwrap();
        let strict = wallet.forecast_token_payment(id, TokenFrom::Private, &to, 40, &[], 1.0).unwrap();
        assert_eq!((alone.transactions, alone.fee, alone.under), (strict.transactions, strict.fee, strict.under));
        assert_eq!(alone.brings, None, "nothing is brought over for what the private part holds");

        // 70 of it: the 30 the private part lacks go to the wallet's own private address first
        let step = wallet.next_token_payment_step(id, TokenFrom::PrivateFirst, &to, 70, &[], 1.0).unwrap();
        let TokenStep::Gather(brings) = step else { panic!("{step:?}") };
        assert_eq!((brings.source, brings.amount), (Source::Public, 30));
        assert!(matches!(&brings.destination, Destination::Private(_)));
        assert!(wallet.prepare_token(&brings).is_ok(), "the first step is one that can be built");
        let forecast = wallet.forecast_token_payment(id, TokenFrom::PrivateFirst, &to, 70, &[], 1.0).unwrap();
        assert_eq!(forecast.transactions, 2);
        // and the form can say so: 30 of the token, out of the public balance
        assert_eq!(forecast.brings, Some(Brought { from: Source::Public, amount: 30, coins: false }));
        assert_eq!(forecast.brought(), Some((wallet.token(id).unwrap().format(30), wallet.token(id).unwrap().ticker.clone(), "public")));
        // The payment after it is priced as one out of two notes: no less than the one out of one
        assert!(forecast.fee >= brings.fee + strict.fee, "{} against {} and {}", forecast.fee, brings.fee, strict.fee);
        assert!(forecast.fee < brings.fee + 2 * strict.fee, "{} against {} and {}", forecast.fee, brings.fee, strict.fee);
        // One more public holding: whoever is paid has it. What is left of the public one stays one.
        assert_eq!(forecast.under, CARRY as i64);

        // The private part alone says no to it, and both say no to more than they hold together
        assert!(matches!(wallet.next_token_payment_step(id, TokenFrom::Private, &to, 70, &[], 1.0), Err(Error::NotEnoughToken { .. })));
        for ask in [TokenFrom::PrivateFirst, TokenFrom::Either] {
            let Err(Error::NotEnoughToken { available, .. }) = wallet.next_token_payment_step(id, ask, &to, 101, &[], 1.0) else {
                panic!("more than both parts hold")
            };
            assert_eq!(available, wallet.token(id).unwrap().format(100));
            assert!(matches!(wallet.forecast_token_payment(id, ask, &to, 101, &[], 1.0), Err(Error::NotEnoughToken { .. })));
        }
    }

    #[test]
    fn a_public_payment_to_a_private_address_takes_what_the_public_part_lacks_out_of_the_private() {
        let (wallet, id) = two_parts();
        let other = "letter advice cage absurd amount doctor acoustic avoid letter advice cage above";
        let to = Wallet::new(other, NetworkType::Simnet, State::default()).unwrap().own_private();
        // What the public part holds goes out of it
        let step = wallet.next_token_payment_step(id, TokenFrom::Either, &to, 50, &[], 1.0).unwrap();
        assert!(matches!(&step, TokenStep::Last(plan) if plan.source == Source::Public && plan.amount == 50), "{step:?}");
        // 70: 10 are made public first, to the address that holds the 60
        let step = wallet.next_token_payment_step(id, TokenFrom::Either, &to, 70, &[], 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.source, made.amount), (Source::Private, 10));
        assert!(matches!(&made.destination, Destination::Public(address) if *address == wallet.public_address()));
        let forecast = wallet.forecast_token_payment(id, TokenFrom::Either, &to, 70, &[], 1.0).unwrap();
        // Made public, the two pieces made one, and the payment
        assert_eq!(forecast.transactions, 3);
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: 10, coins: false }));
        let direct = wallet.forecast_token_payment(id, TokenFrom::Either, &to, 50, &[], 1.0).unwrap();
        assert_eq!(direct.brings, None);
        assert!(forecast.fee > made.fee + direct.fee, "the last one carries a proof: {} against {} and {}", forecast.fee, made.fee, direct.fee);
        // All of what the private part holds, to a private address, stays private
        let step = wallet.next_token_payment_step(id, TokenFrom::Either, &to, 40, &[], 1.0).unwrap();
        assert!(matches!(&step, TokenStep::Last(plan) if plan.source == Source::Private), "{step:?}");
    }

    #[test]
    fn a_noted_payment_private_first_makes_public_what_the_public_part_lacks() {
        let (wallet, id) = two_parts();
        let (to, note) = (someone(), b"solana:So11111111111111111111111111111111111111112");
        // The private part holds it: all of it is made public for it
        let step = wallet.next_token_payment_step(id, TokenFrom::PrivateFirst, &to, 40, note, 1.0).unwrap();
        assert!(matches!(&step, TokenStep::Public(plan) if plan.source == Source::Private && plan.amount == 40), "{step:?}");
        // It does not: the public part pays, and what that lacks is made public
        let step = wallet.next_token_payment_step(id, TokenFrom::PrivateFirst, &to, 70, note, 1.0).unwrap();
        assert!(matches!(&step, TokenStep::Gather(plan) if plan.source == Source::Private && plan.amount == 10), "{step:?}");
        assert!(wallet.forecast_token_payment(id, TokenFrom::PrivateFirst, &to, 70, note, 1.0).is_ok());
    }

    /// One dollar of [`crate::token::tests::pooled`], in its smallest unit
    const DOLLAR: u64 = 1_000_000;
    const COIN: u64 = SOMPI_PER_KASPA;

    /// A private note of `value` at the next place of `tree`, which is then what spends are proven
    /// against
    fn private_note(tree: &mut crate::tree::NoteTree, value: u64, mark: u8) -> OwnedNote {
        let mut leaf = [0; 32];
        leaf[8] = mark;
        let position = tree.append(&leaf, true).unwrap();
        tree.set_anchor();
        let mut nullifier = [mark; 32];
        nullifier[..8].copy_from_slice(&position.to_le_bytes());
        OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position, nullifier }
    }

    /// A wallet as a first deposit of dollars to its private address leaves it: 40 dollars private,
    /// and the 2 coins the desk gives with a first deposit, private too. Nothing public.
    fn first_private_deposit() -> (Wallet, Hash) {
        private_deposit(&[40])
    }

    /// That wallet where the token's reserve is in three pieces, of 15, 15 and 10 dollars: no one
    /// of them holds a sale of 20. A sale spends the market and one reserve and no more, so this
    /// one does not go straight out of the private balance: the dollars are made public first, out
    /// of two reserves, and sold after.
    fn reserve_in_pieces() -> (Wallet, Hash) {
        private_deposit(&[15, 15, 10])
    }

    /// Where the pieces of [`reserve_in_pieces`] are, largest first
    fn piece_of_the_reserve(index: u32) -> TransactionOutpoint {
        TransactionOutpoint::new(Hash::from_u64_word(2), index)
    }

    /// The reserve of [`reserve_in_pieces`] once `made_public` came out of its two largest pieces:
    /// they are one, on the coins of both, with what they held over it
    fn spend_two_pieces(wallet: &mut Wallet, id: Hash, made_public: u64) {
        for spent in 0..2 {
            wallet.state.tokens.holdings.remove(&piece_of_the_reserve(spent)).expect("a piece of the reserve");
        }
        let left = TokenState::reserve((30 * DOLLAR - made_public) as i64, id);
        let reserve = Holding { token: id, state: left, coins: 2 * RESERVE_COINS, daa_score: 0, path: None };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(5), 0), reserve);
    }

    /// A wallet that holds 40 dollars and 2 coins, all private, and nothing public. `reserves`:
    /// the pieces the token's reserve is in, in dollars.
    fn private_deposit(reserves: &[u64]) -> (Wallet, Hash) {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.state.tokens.followed = true;
        let descriptor = crate::token::tests::pooled();
        let id = descriptor.id();
        let market =
            Holding { token: id, state: TokenState::market((1_000_000 * DOLLAR) as i64, 0), coins: descriptor.pool_coins, daa_score: 0, path: None };
        wallet.state.tokens.known.insert(id, descriptor);
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), market);
        for (index, dollars) in reserves.iter().enumerate() {
            let state = TokenState::reserve((dollars * DOLLAR) as i64, id);
            let reserve = Holding { token: id, state, coins: RESERVE_COINS, daa_score: 0, path: None };
            wallet.state.tokens.holdings.insert(piece_of_the_reserve(index as u32), reserve);
        }
        let mut pool = TokenPool { followed: true, ..TokenPool::default() };
        let dollars = private_note(&mut pool.tree, 40 * DOLLAR, 1);
        pool.notes.insert(dollars.nullifier, dollars);
        wallet.state.tokens.pools.insert(id, pool);
        let gift = private_note(&mut wallet.state.tree, 2 * COIN, 2);
        wallet.state.notes.insert(gift.nullifier, gift);
        assert!(wallet.tokens_on());
        (wallet, id)
    }

    /// A sale of dollars that are all private goes straight out of them, in one transaction: the
    /// sale itself. The dollars leave the token's reserve for the market, and what they sell for
    /// goes into the wallet's private balance less the fee, which it pays. No coin of the
    /// wallet's goes into it, public or private, and no address of its own is in it. Two proofs,
    /// one of the dollars and one of the coins that come into the private balance: making the
    /// dollars public first was a transaction more with a block to wait for, and left what they
    /// sold for at a public address.
    #[test]
    fn a_sale_of_private_dollars_is_the_one_transaction_of_the_sale() {
        let (mut wallet, id) = first_private_deposit();
        let sold = 20 * DOLLAR;
        let forecast = wallet.forecast_trade(id, false, sold, None, 1.0).unwrap();
        assert_eq!((forecast.transactions, forecast.under), (1, 0));
        // The form can say which balance pays the dollars
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: sold, coins: false }));
        assert_eq!(forecast.brought(), Some((wallet.token(id).unwrap().format(sold), wallet.token(id).unwrap().ticker.clone(), "private")));

        let step = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap();
        let TokenStep::Last(sale) = step else { panic!("{step:?}") };
        let Some(MarketMove::Sell(trade)) = sale.market else { panic!("a sale: {:?}", sale.market) };
        assert!(trade.coins > 1_000 * COIN, "{}", trade.coins);
        assert_eq!((Some(trade), sale.fee), (forecast.trade, forecast.fee), "the forecast is what goes");
        assert!(sale.first.is_none());
        assert_eq!((sale.source, sale.amount, sale.proofs()), (Source::Private, sold, 2));
        // Each proof is of its own side alone: they can be made before the market is known
        assert!(sale.proves_in_parts());
        // It spends the market and the reserve, and makes both again: the reserve 20 dollars less
        let market_at = TransactionOutpoint::new(Hash::from_u64_word(1), 0);
        assert_eq!(sale.spent_holdings(), [market_at, piece_of_the_reserve(0)]);
        let left = TokenState::reserve((40 * DOLLAR - sold) as i64, id);
        assert_eq!(sale.made_holdings(), [(trade.next.state(), trade.next.coins), (left, RESERVE_COINS)]);
        // What the dollars sell for goes into the private balance, less the fee: one note of it,
        // and nothing public. No coin of the wallet's goes into it, public or private: the 2
        // coins of the deposit stay as they are.
        let home_script = pay_to_address_script(&wallet.public_address());
        assert_eq!(sale.coins, -(trade.coins as i64));
        assert_eq!(sale.public_coins(), (0, 0, None));
        assert_eq!(sale.brings_privately(), Some(trade.coins - sale.fee));
        // (Built for real, with its proofs, in the node test `trades_out_of_the_private_balance_through_a_node`)
        wallet.reserve_token(&sale);
        assert_eq!(wallet.balance().private_spendable, 2 * COIN);
        wallet.release_token(&sale);

        // Coins at the wallet's address change nothing of it: the sale still spends none
        let path = wallet.scripts[&home_script];
        let utxo = Utxo { amount: 3 * COIN, script_public_key: home_script, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), utxo);
        let TokenStep::Last(beside) = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap() else { panic!("the sale itself") };
        assert!(beside.same_as(&sale));

        // All of the private dollars: the reserve is left with none, and stays
        let TokenStep::Last(all) = wallet.next_trade_step(id, false, 40 * DOLLAR, None, 1.0).unwrap() else { panic!("the sale itself") };
        assert_eq!(all.made_holdings().get(1), Some(&(TokenState::reserve(0, id), RESERVE_COINS)));
        // More than there is, is said of both parts together, as ever
        assert!(matches!(wallet.next_trade_step(id, false, 41 * DOLLAR, None, 1.0), Err(Error::NotEnoughToken { .. })));
        assert!(matches!(wallet.forecast_trade(id, false, 41 * DOLLAR, None, 1.0), Err(Error::NotEnoughToken { .. })));
    }

    /// What the public part holds is sold out of it, with no proof. More than that is sold straight
    /// out of the private part where that holds all of it, and what is public stays where it is:
    /// one transaction either way. Only what neither part holds alone goes by the steps, the
    /// public part's lack made public first.
    #[test]
    fn a_sale_of_more_than_the_public_dollars_comes_out_of_the_private_ones_alone() {
        let (mut wallet, id) = first_private_deposit();
        let owner_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&owner_script];
        let held = TokenState::new(10 * DOLLAR as i64, owner_of(&owner_script));
        let holding = Holding { token: id, state: held, coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(8), 0), holding);
        let coins = Utxo { amount: 3 * COIN, script_public_key: owner_script, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), coins);

        let TokenStep::Last(public) = wallet.next_trade_step(id, false, 10 * DOLLAR, None, 1.0).unwrap() else { panic!("the sale itself") };
        assert_eq!((public.source, public.proofs()), (Source::Public, 0));
        assert_eq!(wallet.forecast_trade(id, false, 10 * DOLLAR, None, 1.0).unwrap().brings, None);

        let forecast = wallet.forecast_trade(id, false, 30 * DOLLAR, None, 1.0).unwrap();
        assert_eq!(forecast.transactions, 1);
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: 30 * DOLLAR, coins: false }));
        let TokenStep::Last(private) = wallet.next_trade_step(id, false, 30 * DOLLAR, None, 1.0).unwrap() else { panic!("the sale itself") };
        assert_eq!((private.source, private.amount, private.proofs()), (Source::Private, 30 * DOLLAR, 2));
        assert!(private.brings_privately().is_some(), "what it sells for goes into the private balance");
        let market_at = TransactionOutpoint::new(Hash::from_u64_word(1), 0);
        assert_eq!(private.spent_holdings(), [market_at, piece_of_the_reserve(0)], "the public dollars are not spent");

        // 45 of the 50: the private part holds 40, so 35 are made public first, and then sold
        // with the 10
        let step = wallet.next_trade_step(id, false, 45 * DOLLAR, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.source, made.amount), (Source::Private, 35 * DOLLAR));
        assert!(made.market.is_none());
        let forecast = wallet.forecast_trade(id, false, 45 * DOLLAR, None, 1.0).unwrap();
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: 35 * DOLLAR, coins: false }));
        assert!(forecast.transactions > 1);
    }

    /// A buy by a wallet whose coins are all private is paid straight out of them, in one
    /// transaction: the market and the fee. What is bought goes into the token's private side, to
    /// the wallet's private address, and the token's reserve answers for it. Two proofs, one of
    /// the coins that leave the private balance and one of the tokens that come into the private
    /// side, and no address of the wallet's in it. Bringing the coins to a public address first
    /// was a transaction more and a block to wait for, and left what was bought at that address.
    #[test]
    fn a_buy_paid_by_private_coins_is_the_one_transaction_of_the_buy() {
        let (mut wallet, id) = first_private_deposit();
        let paid = COIN / 2;
        let forecast = wallet.forecast_trade(id, true, paid, None, 1.0).unwrap();
        let step = wallet.next_trade_step(id, true, paid, None, 1.0).unwrap();
        let TokenStep::Last(buy) = step else { panic!("{step:?}") };
        let Some(MarketMove::Buy(trade)) = buy.market else { panic!("a buy: {:?}", buy.market) };
        assert!(buy.first.is_none());
        assert_eq!((buy.proofs(), buy.opening_coin(), buy.coins), (2, 0, trade.coins as i64));
        assert!(buy.public_coins().0 == 0 && buy.proves_in_parts());
        assert_eq!((forecast.transactions, forecast.fee, forecast.under), (1, buy.fee, 0));
        // The form can say which balance pays the coins
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: trade.coins, coins: true }));
        assert_eq!(forecast.brought(), Some((crate::format_amount(trade.coins), "DAH".into(), "private")));
        // What is bought goes to the wallet's private address, and the token's reserve holds it
        assert!(matches!((&buy.destination, wallet.own_private()), (Destination::Private(to), Destination::Private(own)) if *to == own));
        assert_eq!((buy.amount, buy.brings_privately()), (trade.tokens, Some(trade.tokens)));
        let market_at = TransactionOutpoint::new(Hash::from_u64_word(1), 0);
        assert_eq!(buy.spent_holdings(), [market_at, piece_of_the_reserve(0)]);
        let reserve = TokenState::reserve((40 * DOLLAR + trade.tokens) as i64, id);
        assert_eq!(buy.made_holdings(), [(trade.next.state(), trade.next.coins), (reserve, RESERVE_COINS)]);
        assert_eq!(buy.public_coins(), (0, 0, None), "no coin of the wallet's, public or to come back public");

        // With coins to spare it is the same: nothing comes to a public address beside it
        let spare = private_note(&mut wallet.state.tree, 20 * COIN, 7);
        wallet.state.notes.insert(spare.nullifier, spare);
        let TokenStep::Last(spared) = wallet.next_trade_step(id, true, paid, None, 1.0).unwrap() else { panic!("the buy itself") };
        assert_eq!((spared.proofs(), spared.opening_coin(), spared.coins), (2, 0, trade.coins as i64));
        assert_eq!(wallet.forecast_trade(id, true, paid, None, 1.0).unwrap().under, 0);

        // Coins at the wallet's address that hold the buy pay it, as ever: no proof
        let owner_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&owner_script];
        let coins = Utxo { amount: 3 * COIN, script_public_key: owner_script, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), coins);
        let TokenStep::Last(public) = wallet.next_trade_step(id, true, paid, None, 1.0).unwrap() else { panic!("the buy itself") };
        assert_eq!((public.proofs(), public.public_coins().0), (0, 1));
        assert_eq!(public.brings_privately(), None);
        assert_eq!(wallet.forecast_trade(id, true, paid, None, 1.0).unwrap().brings, None);
    }

    /// The first buy of a token's private side opens the token's first reserve, on a coin of the
    /// private coins that stays under it for good: the forecast says so
    #[test]
    fn a_private_buy_of_a_token_with_no_reserve_opens_one() {
        let (wallet, id) = private_deposit(&[]);
        let paid = COIN / 2;
        let TokenStep::Last(buy) = wallet.next_trade_step(id, true, paid, None, 1.0).unwrap() else { panic!("the buy itself") };
        let Some(MarketMove::Buy(trade)) = buy.market else { panic!("a buy") };
        assert_eq!(buy.spent_holdings(), [TransactionOutpoint::new(Hash::from_u64_word(1), 0)]);
        assert_eq!(buy.made_holdings()[1], (TokenState::reserve(trade.tokens as i64, id), RESERVE_COINS));
        assert_eq!(buy.coins, (trade.coins + RESERVE_COINS) as i64);
        assert_eq!(wallet.forecast_trade(id, true, paid, None, 1.0).unwrap().under, RESERVE_COINS as i64);
    }

    /// A trade proven ahead of its press brings what its proof says where the market gives at
    /// least that by then, and no more than 1% over it: the proof fits the trade as it is at the
    /// press, and the rest stays in the market. Where the market gives less, or more than that
    /// over it, the trade is the most it gives, proven anew.
    #[test]
    fn a_trade_proven_ahead_brings_what_its_proof_says() {
        let (wallet, id) = first_private_deposit();
        // The market as another trade left it before the press: `by` dollars sold into it, or
        // coins paid into it for dollars where that is less than nothing
        let moved = |by: i64| {
            let (outpoint, holding, market) = wallet.market(id).unwrap();
            let next = if by > 0 { market.sell(by as u64).unwrap().next } else { market.buy(by.unsigned_abs()).unwrap().next };
            (outpoint, Holding { state: next.state(), coins: next.coins, ..holding }, next)
        };
        let step = |buy: bool, amount: u64, at: Option<&MarketAt>, taking: Option<u64>| match wallet.next_trade_step_taking(id, buy, amount, at, taking, 1.0).unwrap() {
            TokenStep::Last(plan) => plan,
            step => panic!("{step:?}"),
        };
        let most = |buy: bool, amount: u64, at: &MarketAt| step(buy, amount, Some(at), None).brings_privately().unwrap();
        let within = |taking: u64, most: u64| taking < most && (most - taking) * 100 <= most;

        // A sale of 20 dollars, proven: the coins it puts into the private balance
        let sold = 20 * DOLLAR;
        let ahead = step(false, sold, None, None);
        let brings = ahead.taken_by(id, false, sold).expect("what the proof brings");
        assert_eq!(Some(brings), ahead.brings_privately());
        assert_eq!(ahead.taken_by(id, false, sold + 1), None, "another sale is not this one");
        assert_eq!(ahead.taken_by(id, true, sold), None);
        // Someone bought before the press: the dollars sell for a little more now, and the sale
        // brings what was proven, the same coins bundle and the same dollars bundle
        let dearer = moved(-(100_000 * COIN as i64));
        assert!(within(brings, most(false, sold, &dearer)));
        let pressed = step(false, sold, Some(&dearer), Some(brings));
        assert_eq!(pressed.brings_privately(), Some(brings));
        assert!(pressed.same_coins_as(&ahead) && pressed.same_tokens_as(&ahead));
        let Some(MarketMove::Sell(trade)) = pressed.market else { panic!("a sale") };
        assert!(dearer.2.takes(&trade.next));
        assert_eq!(trade.coins, brings + pressed.fee);
        // Much more: that is worth a proof, and the sale is the most it gives
        let much_dearer = moved(-50_000_000 * COIN as i64);
        let pressed = step(false, sold, Some(&much_dearer), Some(brings));
        assert!(!within(brings, most(false, sold, &much_dearer)));
        assert_eq!(pressed.brings_privately(), Some(most(false, sold, &much_dearer)));
        assert!(!pressed.same_coins_as(&ahead) && pressed.same_tokens_as(&ahead));
        // Someone sold before it: they sell for less, and the sale is the most it gives
        let cheaper = moved(1_000 * DOLLAR as i64);
        let pressed = step(false, sold, Some(&cheaper), Some(brings));
        assert!(pressed.brings_privately().unwrap() < brings);
        assert!(!pressed.same_coins_as(&ahead) && pressed.same_tokens_as(&ahead));

        // A buy for half a coin, proven: the dollars it puts into the private side
        let paid = COIN / 2;
        let ahead = step(true, paid, None, None);
        let bought = ahead.taken_by(id, true, paid).expect("what the proof brings");
        assert_eq!(ahead.taken_by(id, true, paid + 1), None);
        // Dollars are a little cheaper at the press: the buy takes what was proven, and pays the same
        assert!(within(bought, most(true, paid, &cheaper)));
        let pressed = step(true, paid, Some(&cheaper), Some(bought));
        assert_eq!(pressed.brings_privately(), Some(bought));
        assert!(pressed.same_coins_as(&ahead) && pressed.same_tokens_as(&ahead));
        let Some(MarketMove::Buy(trade)) = pressed.market else { panic!("a buy") };
        assert!(cheaper.2.takes(&trade.next));
        assert_eq!(trade.coins, paid);
        // Much cheaper: the most they buy now, proven anew
        let much_cheaper = moved(100_000 * DOLLAR as i64);
        let pressed = step(true, paid, Some(&much_cheaper), Some(bought));
        assert!(!within(bought, most(true, paid, &much_cheaper)));
        assert_eq!(pressed.brings_privately(), Some(most(true, paid, &much_cheaper)));
        assert!(pressed.same_coins_as(&ahead) && !pressed.same_tokens_as(&ahead));
        // Dearer: the most they buy now, proven anew
        let pressed = step(true, paid, Some(&much_dearer), Some(bought));
        assert!(pressed.brings_privately().unwrap() < bought);
        assert!(pressed.same_coins_as(&ahead) && !pressed.same_tokens_as(&ahead));
    }

    /// A sale that does not go straight out of the private balance, here because no one piece of
    /// the token's reserve holds it, goes by two transactions. A sale pays its fee out of what it
    /// sells for, so the coin that opens the holding it sells out of is all that has to come before
    /// it: the dollars are made public with one small coin beside them at their address, out of the
    /// private coins that pay the fee, and the sale goes out once that is in a block. The coin does
    /// not come in a payment of its own: out of the private balance that would be another proof
    /// and another block to wait for. A wallet with no more than the 2 coins a first deposit
    /// gives, all private like its dollars, still swaps this way.
    #[test]
    fn a_sale_no_one_reserve_holds_brings_the_coin_that_opens_with_the_dollars() {
        let (mut wallet, id) = reserve_in_pieces();
        let sold = 20 * DOLLAR;
        assert!(matches!(wallet.plan_sell_private(id, sold, None, None, 1.0), Err(Error::ReserveInPieces { .. })));
        let forecast = wallet.forecast_trade(id, false, sold, None, 1.0).unwrap();
        assert_eq!(forecast.transactions, 2, "made public with the coin that opens, the sale");
        assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: sold, coins: false }));
        let trade = forecast.trade.unwrap();
        assert!(trade.coins > 1_000 * COIN, "{}", trade.coins);

        // 1. The 20 dollars are made public, to the wallet's address: a coin goes under them, and
        // the least coin that opens them beside them (the gift has no 5 to spare)
        let step = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.source, made.amount, made.coins), (Source::Private, sold, (CARRY + OPENS) as i64));
        assert_eq!(made.opening_coin(), OPENS);
        // Out of the two largest pieces of the reserve, which hold it together
        assert_eq!(made.spent_holdings(), [piece_of_the_reserve(0), piece_of_the_reserve(1)]);
        let Destination::Public(home) = made.destination.clone() else { panic!("made public") };
        let home_script = pay_to_address_script(&home);
        let path = wallet.scripts[&home_script];
        assert!(made.first.is_none(), "the gift pays for it");
        // (Built for real, with its proofs, in the node test `keeper_through_a_node`)
        let coins_left = 2 * COIN - CARRY - OPENS - made.fee;
        // The forecast said what it costs
        let sale_fee = forecast.fee.checked_sub(made.fee).expect("the forecast holds what the first costs");
        assert!(sale_fee > 0 && sale_fee < made.fee, "{sale_fee} of {}", forecast.fee);

        // Once it is in a block: a holding of 20 at that address with the coin beside it, 20 left
        // private, the coin change. The two pieces of the reserve it spent are one, with what
        // they held over the 20.
        wallet.state.notes.clear();
        let change = private_note(&mut wallet.state.tree, coins_left, 3);
        wallet.state.notes.insert(change.nullifier, change);
        let pool = wallet.state.tokens.pools.get_mut(&id).unwrap();
        pool.notes.clear();
        let rest = private_note(&mut pool.tree, 40 * DOLLAR - sold, 4);
        pool.notes.insert(rest.nullifier, rest);
        spend_two_pieces(&mut wallet, id, sold);
        let holding = Holding { token: id, state: TokenState::new(sold as i64, owner_of(&home_script)), coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(5), 1), holding);
        let utxo = Utxo { amount: OPENS, script_public_key: home_script.clone(), daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(5), 2), utxo);

        // 2. The sale, which can be built, and gives back the coin with what it sold for
        let step = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap();
        let TokenStep::Last(sale) = step else { panic!("{step:?}") };
        assert!(sale.first.is_none());
        assert!(matches!(sale.market, Some(MarketMove::Sell(trade)) if trade.coins > 1_000 * COIN));
        let built = wallet.prepare_token(&sale).unwrap().transaction;
        assert_eq!(built.inputs.len(), 3, "the market, the dollars and the coin that opens them");
        assert_eq!(built.inputs[2].previous_outpoint, TransactionOutpoint::new(Hash::from_u64_word(5), 2));
        // The coin comes back, with what the dollars sold for and the coin that was under them
        let back = built.outputs.last().unwrap();
        assert_eq!(back.script_public_key, home_script);
        assert_eq!(back.value as i64, OPENS as i64 - sale.coins - sale.fee as i64);
        assert!(back.value > OPENS + CARRY + 1_000 * COIN);
        assert_eq!(sale.fee, sale_fee, "the forecast's sale is the one that goes");
    }

    /// Where the private coins have some to spare, the coin that comes with what is made public
    /// carries some for the payments after it, as a payment of its own would
    #[test]
    fn dollars_made_public_with_coins_to_spare_bring_fuel_beside_them() {
        let (mut wallet, id) = reserve_in_pieces();
        let spare = private_note(&mut wallet.state.tree, 20 * COIN, 7);
        wallet.state.notes.insert(spare.nullifier, spare);
        assert_eq!(wallet.forecast_trade(id, false, 20 * DOLLAR, None, 1.0).unwrap().transactions, 2);
        let step = wallet.next_trade_step(id, false, 20 * DOLLAR, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!(made.opening_coin(), FUEL);
    }

    /// A wallet whose address has coins makes its dollars public with them, where a sale has them
    /// made public first: their fee and the coin under them out of that address, which keeps the
    /// change to open them with. One proof, for the dollars, and none for coins: their private side
    /// is not touched, and no coin comes out of it.
    #[test]
    fn dollars_made_public_are_paid_by_the_coins_at_their_address() {
        let (mut wallet, id) = reserve_in_pieces();
        let home_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&home_script];
        let utxo = Utxo { amount: 3 * COIN, script_public_key: home_script.clone(), daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), utxo);
        let step = wallet.next_trade_step(id, false, 20 * DOLLAR, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.opening_coin(), made.coins, made.proofs()), (0, CARRY as i64, 1));
        assert!(made.first.is_none());
        let private_coins = wallet.balance().private_spendable;
        wallet.reserve_token(&made);
        assert_eq!(wallet.balance().public_spendable, 0, "the coin at the address pays");
        assert_eq!(wallet.balance().private_spendable, private_coins, "and no private coin");
        wallet.release_token(&made);
        assert_eq!(wallet.forecast_trade(id, false, 20 * DOLLAR, None, 1.0).unwrap().transactions, 2, "made public, the sale");
    }

    /// The swap after a first one that went by two transactions, as a wallet holds it then: what
    /// the first sold for is public, at the address the dollars were made public at, and the
    /// private coins that are left do not hold the coin that goes under a holding. Those dollars
    /// are made public with the coins at that address, one proof and one block, and the sale is
    /// opened by their change: two transactions. Out of the private coins it would be three:
    /// public coins into the private balance first, each of the three a block to wait for, two of
    /// them with proofs.
    #[test]
    fn a_second_sale_of_private_dollars_is_paid_by_what_the_first_sold_for() {
        let (mut wallet, id) = reserve_in_pieces();
        wallet.state.notes.clear();
        let left = private_note(&mut wallet.state.tree, COIN / 2, 3);
        wallet.state.notes.insert(left.nullifier, left);
        let home_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&home_script];
        let sold_for = Utxo { amount: 150_000 * COIN, script_public_key: home_script.clone(), daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), sold_for);
        let sold = 20 * DOLLAR;
        let forecast = wallet.forecast_trade(id, false, sold, None, 1.0).unwrap();
        assert_eq!(forecast.transactions, 2, "made public, the sale");

        // 1. Made public, paid by what the first sale brought
        let step = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.source, made.amount, made.coins, made.proofs()), (Source::Private, sold, CARRY as i64, 1));
        let to_the_coins = matches!(&made.destination, Destination::Public(to) if *to == wallet.public_address());
        assert!(to_the_coins, "to the address the coins are at");
        assert!(forecast.fee > made.fee, "the forecast holds what the first costs");
        let change = 150_000 * COIN - CARRY - made.fee;

        // Once it is in a block: a holding of 20 at that address, the change beside it
        wallet.state.utxos.clear();
        let utxo = Utxo { amount: change, script_public_key: home_script.clone(), daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(5), 2), utxo);
        let pool = wallet.state.tokens.pools.get_mut(&id).unwrap();
        pool.notes.clear();
        let rest = private_note(&mut pool.tree, 40 * DOLLAR - sold, 4);
        pool.notes.insert(rest.nullifier, rest);
        spend_two_pieces(&mut wallet, id, sold);
        let made_public = TokenState::new(sold as i64, owner_of(&home_script));
        let holding = Holding { token: id, state: made_public, coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(5), 1), holding);

        // 2. The sale, opened by that change
        let step = wallet.next_trade_step(id, false, sold, None, 1.0).unwrap();
        let TokenStep::Last(sale) = step else { panic!("{step:?}") };
        assert!(sale.first.is_none());
        let built = wallet.prepare_token(&sale).unwrap().transaction;
        assert_eq!(built.inputs.len(), 3, "the market, the dollars and the coin that opens them");
        assert_eq!(built.inputs[2].previous_outpoint, TransactionOutpoint::new(Hash::from_u64_word(5), 2));
        assert_eq!(forecast.fee, made.fee + sale.fee, "the forecast is what goes");
    }

    /// Where the coins at the address would not keep one that opens what is made public, the
    /// dollars are made public as they were: out of the private coins
    #[test]
    fn dollars_made_public_are_paid_privately_where_their_address_holds_too_little() {
        let (mut wallet, id) = reserve_in_pieces();
        let home_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&home_script];
        let utxo = Utxo { amount: CARRY + OPENS / 2, script_public_key: home_script.clone(), daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(9), 0), utxo);
        let step = wallet.next_trade_step(id, false, 20 * DOLLAR, None, 1.0).unwrap();
        let TokenStep::Gather(made) = step else { panic!("{step:?}") };
        assert_eq!((made.opening_coin(), made.coins, made.proofs()), (0, CARRY as i64, 2));
    }

    /// Where the wallet has coins to spare, what opens a holding for a sale carries some for the
    /// payments after it, as it does for every other payment of a token
    #[test]
    fn a_sale_with_coins_to_spare_brings_fuel_with_the_coin_that_opens() {
        let (mut wallet, id) = first_private_deposit();
        let spare = private_note(&mut wallet.state.tree, 20 * COIN, 7);
        wallet.state.notes.insert(spare.nullifier, spare);
        let owner_script = pay_to_address_script(&wallet.public_address());
        let path = wallet.scripts[&owner_script];
        let holding = Holding { token: id, state: TokenState::new(30 * DOLLAR as i64, owner_of(&owner_script)), coins: CARRY, daa_score: 0, path: Some(path) };
        wallet.state.tokens.holdings.insert(TransactionOutpoint::new(Hash::from_u64_word(8), 0), holding);
        let step = wallet.next_trade_step(id, false, 20 * DOLLAR, None, 1.0).unwrap();
        let TokenStep::Coins(opens) = step else { panic!("{step:?}") };
        assert_eq!((opens.source, opens.amount), (Source::Private, FUEL));
    }

    #[test]
    fn one_piece_that_holds_it_takes_nothing() {
        assert_eq!(steps(vec![(A, 20), (A, 5)], 20, 1).0, 0);
        assert_eq!(steps(vec![(A, 20), (A, 5)], 25, 2).0, 0);
        assert_eq!(steps(vec![(A, 20), (B, 5)], 0, 1).0, 0);
    }

    #[test]
    fn pieces_of_one_address_become_one() {
        let (taken, left) = steps(vec![(A, 20), (A, 5), (A, 3)], 28, 1);
        assert_eq!((taken, left), (2, vec![(A, 28)]));
        // A payment spends two: one joining is enough
        let (taken, left) = steps(vec![(A, 20), (A, 5), (A, 3)], 28, 2);
        assert_eq!((taken, left), (1, vec![(A, 25), (A, 3)]));
    }

    #[test]
    fn a_piece_of_another_address_comes_home_first() {
        let (taken, left) = steps(vec![(A, 20), (B, 5)], 25, 1);
        assert_eq!((taken, left), (2, vec![(A, 25)]));
        let (taken, left) = steps(vec![(A, 20), (B, 5)], 25, 2);
        assert_eq!((taken, left), (1, vec![(A, 20), (A, 5)]));
    }

    #[test]
    fn more_than_there_is_ends_too() {
        let (_, left) = steps(vec![(A, 20), (B, 5), (A, 1)], 100, 1);
        assert_eq!(left, vec![(A, 26)]);
    }
}
