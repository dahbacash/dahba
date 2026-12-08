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

use crate::{
    CARRY, Destination, Error, MarketAt, MarketMove, Plan, Source, TokenPlan, Trade, Wallet,
    token::{Descriptor, note_payload},
    token_send::gather_pick,
};
use kaspa_addresses::Address;
use kaspa_hashes::Hash;
use std::cmp::Reverse;

/// What a wallet sends next on the way to a trade or a payment of a token
#[derive(Clone, Debug)]
pub enum TokenStep {
    /// Coins to the address that owns the tokens, which has none to open them with
    Coins(Plan),
    /// Pieces of the token brought together, by a payment to the wallet itself
    Gather(TokenPlan),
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
fn step_of(mut plan: TokenPlan, gather: bool) -> TokenStep {
    match plan.first.take() {
        Some(first) => TokenStep::Coins(first),
        None if gather => TokenStep::Gather(plan),
        None => TokenStep::Last(plan),
    }
}

impl Wallet {
    /// The wallet's public holdings of a token as bringing them together leaves them, for one
    /// transaction to spend `needed` out of `pieces` of them
    fn joined(&self, id: Hash, needed: u64, pieces: usize) -> Joined {
        let mut mine: Vec<([u8; 32], u64)> = {
            let mut held: Vec<_> = self.spendable_holdings(id).collect();
            held.sort_by_key(|(outpoint, holding)| (Reverse(holding.amount()), outpoint.transaction_id.as_bytes(), outpoint.index));
            held.into_iter().map(|(_, holding)| (holding.state.owner, holding.amount())).collect()
        };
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

    /// What to send next toward a trade in a token's market: a buy that pays `amount` coins in all,
    /// or a sale of `amount` of the token. Asked again once what it answered is in a block, until
    /// it answers the trade itself.
    pub fn next_trade_step(&self, id: Hash, buy: bool, amount: u64, at: Option<&MarketAt>, feerate: f64) -> Result<TokenStep, Error> {
        if buy {
            return Ok(step_of(self.plan_buy(id, amount, at, feerate)?, false));
        }
        match self.plan_token_gather(id, amount, 1, feerate)? {
            Some(gather) => Ok(step_of(gather, true)),
            None => Ok(step_of(self.plan_sell(id, amount, at, feerate)?, false)),
        }
    }

    /// What a trade comes to, with the coins that have to come first and the pieces that have to
    /// be brought together
    pub fn forecast_trade(&self, id: Hash, buy: bool, amount: u64, at: Option<&MarketAt>, feerate: f64) -> Result<Forecast, Error> {
        let of_plan = |plan: TokenPlan| {
            let (Some(MarketMove::Buy(trade)) | Some(MarketMove::Sell(trade))) = plan.market else { return Err(Error::NoMarket) };
            let traded = if buy { signed(trade.coins) } else { signed(trade.coins).saturating_neg() };
            Ok(Forecast {
                trade: Some(trade),
                transactions: 1usize.saturating_add(usize::from(plan.first.is_some())),
                fee: plan.fees(),
                under: plan.coins.saturating_sub(traded),
                descriptor: plan.descriptor,
            })
        };
        if buy {
            return of_plan(self.plan_buy(id, amount, at, feerate)?);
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
        }
    }

    /// A public payment of a token as one transaction would make it now: with `note` where there
    /// is one
    fn plan_token_payment(&self, id: Hash, to: &Address, amount: u64, note: &[u8], feerate: f64) -> Result<TokenPlan, Error> {
        if note.is_empty() {
            self.plan_token(id, Source::Public, Destination::Public(to.clone()), amount, feerate)
        } else {
            self.plan_token_noted(id, to.clone(), amount, note, feerate)
        }
    }

    /// What to send next toward a public payment of `amount` of a token to `to`, which carries
    /// `note` where that is not empty. Asked again once what it answered is in a block, until it
    /// answers the payment itself.
    pub fn next_token_payment_step(&self, id: Hash, to: &Address, amount: u64, note: &[u8], feerate: f64) -> Result<TokenStep, Error> {
        if !note.is_empty() && note_payload(note).is_none() {
            return Err(Error::BadNote);
        }
        match self.plan_token_gather(id, amount, 2, feerate)? {
            Some(gather) => Ok(step_of(gather, true)),
            None => Ok(step_of(self.plan_token_payment(id, to, amount, note, feerate)?, false)),
        }
    }

    /// What a public payment of a token comes to, with the coins that have to come first and the
    /// pieces that have to be brought together
    pub fn forecast_token_payment(&self, id: Hash, to: &Address, amount: u64, note: &[u8], feerate: f64) -> Result<Forecast, Error> {
        if !note.is_empty() && note_payload(note).is_none() {
            return Err(Error::BadNote);
        }
        let Some(gather) = self.plan_token_gather(id, amount, 2, feerate)? else {
            let plan = self.plan_token_payment(id, to, amount, note, feerate)?;
            return Ok(Forecast {
                trade: None,
                transactions: 1usize.saturating_add(usize::from(plan.first.is_some())),
                fee: plan.fees(),
                under: plan.coins,
                descriptor: plan.descriptor,
            });
        };
        let joined = self.joined(id, amount, 2);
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
        let descriptor = gather.descriptor.clone();
        Ok(self.after_joining(descriptor, None, &gather, &joined, 1i64.saturating_sub(ended)))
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
