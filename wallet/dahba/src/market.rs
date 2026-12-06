//! A token's market in plain sums: what a buy or a sale gives, to the unit the rules of the token hold
//! a transaction to ([`crate::token`]). A wallet quotes with these and builds what they answer; a test
//! holds them to the script.
//!
//! A market holds T tokens and sits on A coins. F of the coins are fees owed, so R = A - F coins trade
//! against the tokens, and V virtual coins are counted on top: the price of the market is (R + V) / T.
//!
//! - **A trade** moves the market to T' and R' with T' * (R' + V) no less than T * (R + V), and leaves
//!   in the market a fee on the coins it moves: |R' - R| times the platform's part and the creator's.
//!   A buyer pays the fee on top of what trades; a seller gets what trades less the fee.
//! - **A payout** takes the fees out of the market, to the platform and to whoever launched the token,
//!   and trades nothing. Anyone may send one.
//!
//! The coins a token was launched on never leave the market. The sums alone would let them, for tokens
//! sold into a market that still holds the whole supply; but the supply is all the tokens there are,
//! so no more can come back to the market than left it.

use crate::token::{Descriptor, MAX_VIRTUAL_COINS, PLATFORM_FEE_BPS, TokenState};

/// A market as the chain holds it, with the terms its token was launched on
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Market {
    /// The tokens in the market, in the token's smallest unit
    pub tokens: u64,
    /// The coins the market's output sits on, in sompi: the ones that trade and the fees owed
    pub coins: u64,
    /// Of those coins, the fees owed to the platform and to whoever launched the token
    pub fees: u64,
    /// Coins the price counts on top of the ones that trade, in sompi
    pub virtual_coins: u64,
    /// The creator's part of every trade, in hundredths of a percent
    pub creator_fee_bps: u16,
}

/// What a buy or a sale does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trade {
    /// The market after it
    pub next: Market,
    /// The tokens the buyer gets, or the seller gives
    pub tokens: u64,
    /// The coins the buyer pays, fee and all, or the seller gets, the fee taken off, in sompi
    pub coins: u64,
    /// The fee the trade leaves in the market, in sompi
    pub fee: u64,
}

/// What paying the fees out does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Payout {
    /// The market after it
    pub next: Market,
    /// What the platform is paid, in sompi
    pub platform: u64,
    /// What whoever launched the token is paid, in sompi; nothing where they asked no fee
    pub creator: u64,
}

/// The terms a token is launched into its market on
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Terms {
    /// How many decimals the token counts in
    pub decimals: u8,
    /// How many there are, in the token's smallest unit. All of them start in the market.
    pub supply: u64,
    /// The coins the launch puts into the market, in sompi. They stay there for good.
    pub coins: u64,
    /// Coins the price counts on top of those, in sompi
    pub virtual_coins: u64,
    /// The creator's part of every trade, in hundredths of a percent
    pub creator_fee_bps: u16,
    /// The hash of more to know about the token (a picture, a few words); zeros for nothing
    pub extra: [u8; 32],
}

impl Terms {
    /// The coins every launch puts into its market, in sompi: one coin, what any holding sits on. They
    /// stay there for good. A launch puts in nothing else: the price runs on the curve alone.
    pub const SEED: u64 = 100_000_000;
    /// What the whole supply is worth at the start unless a launch says otherwise, in sompi
    pub const MARKET_CAP: u64 = 1_000 * Self::SEED;

    /// What a launch is on unless it says otherwise: a billion tokens of 8 decimals, all of them in
    /// the market, the whole supply worth 1,000 coins at the start. The price goes up four times for
    /// every time the coins the market counts double.
    pub const fn standard(creator_fee_bps: u16) -> Self {
        Self {
            decimals: 8,
            supply: 1_000_000_000 * Self::SEED,
            coins: Self::SEED,
            virtual_coins: Self::MARKET_CAP - Self::SEED,
            creator_fee_bps,
            extra: [0; 32],
        }
    }

    /// The same terms with the whole supply worth `market_cap` sompi at the start: the launchpad's
    /// pick. `None` for a start no market can have.
    pub fn starting_at(self, market_cap: u64) -> Option<Self> {
        let virtual_coins = market_cap.checked_sub(self.coins).filter(|coins| *coins <= MAX_VIRTUAL_COINS)?;
        Some(Self { virtual_coins, ..self })
    }
}

/// `a * b / c`, rounded up
fn mul_div_up(a: u64, b: u64, c: u64) -> Option<u64> {
    let product = u128::from(a).checked_mul(u128::from(b))?;
    let (whole, left) = (product.checked_div(u128::from(c))?, product.checked_rem(u128::from(c))?);
    u64::try_from(whole).ok()?.checked_add(u64::from(left > 0))
}

impl Market {
    /// The market a token is launched into, for a token that has one
    pub fn at_launch(descriptor: &Descriptor) -> Option<Self> {
        descriptor.has_market().then_some(Self {
            tokens: descriptor.supply,
            coins: descriptor.launch_coins,
            fees: 0,
            virtual_coins: descriptor.virtual_coins,
            creator_fee_bps: descriptor.creator_fee_bps,
        })
    }

    /// The market that a holding in `state`, sitting on `coins`, is: for the market of a token that has one
    pub fn read(descriptor: &Descriptor, state: &TokenState, coins: u64) -> Option<Self> {
        if !descriptor.has_market() || !state.is_market() {
            return None;
        }
        let market = Self {
            tokens: u64::try_from(state.amount).ok()?,
            coins,
            fees: u64::try_from(state.price).ok()?,
            virtual_coins: descriptor.virtual_coins,
            creator_fee_bps: descriptor.creator_fee_bps,
        };
        (market.fees <= market.coins).then_some(market)
    }

    /// The state of the holding the market is
    pub fn state(&self) -> TokenState {
        TokenState::market(i64::try_from(self.tokens).unwrap_or(i64::MAX), i64::try_from(self.fees).unwrap_or(i64::MAX))
    }

    /// The coins that trade against the tokens, in sompi
    pub fn reserve(&self) -> u64 {
        self.coins.saturating_sub(self.fees)
    }

    /// What a trade leaves in the market, in hundredths of a percent of the coins it moves
    pub fn fee_bps(&self) -> u16 {
        PLATFORM_FEE_BPS.saturating_add(self.creator_fee_bps)
    }

    /// The least fee a trade that moves `coins` may leave in the market
    pub fn fee_on(&self, coins: u64) -> Option<u64> {
        mul_div_up(coins, u64::from(self.fee_bps()), 10_000)
    }

    /// What the price of the market stands on: the coins that trade and the virtual ones
    fn depth(&self) -> Option<u64> {
        self.reserve().checked_add(self.virtual_coins)
    }

    /// The fewest tokens the market may hold once `reserve` coins trade in it
    pub fn tokens_at(&self, reserve: u64) -> Option<u64> {
        mul_div_up(self.tokens, self.depth()?, reserve.checked_add(self.virtual_coins)?)
    }

    /// The fewest coins that may trade in the market once it holds `tokens`
    pub fn reserve_at(&self, tokens: u64) -> Option<u64> {
        // T' * (R' + V) is no less than T * (R + V) exactly where R' + V is no less than their
        // quotient rounded up. And no fewer than none trade.
        Some(mul_div_up(self.tokens, self.depth()?, tokens)?.saturating_sub(self.virtual_coins))
    }

    /// The market with other holdings, on the same terms
    fn with(&self, tokens: u64, reserve: u64, fees: u64) -> Option<Self> {
        Some(Self { tokens, coins: reserve.checked_add(fees)?, fees, ..*self })
    }

    /// A buy that pays `coins` in all, the fee included: the most tokens they buy
    pub fn buy(&self, coins: u64) -> Option<Trade> {
        // The most that can trade and still leave its fee: moved + moved * rate / 10,000, rounded
        // up, is no more than what is paid. The rest of what is paid is the fee.
        let rate = u128::from(self.fee_bps());
        let moved = u128::from(coins).checked_mul(10_000)?.checked_div(rate.checked_add(10_000)?)?;
        let moved = u64::try_from(moved).ok()?;
        let fee = coins.checked_sub(moved)?;
        let reserve = self.reserve().checked_add(moved)?;
        let left = self.tokens_at(reserve)?;
        let tokens = self.tokens.checked_sub(left)?;
        if moved == 0 || tokens == 0 {
            return None;
        }
        Some(Trade { next: self.with(left, reserve, self.fees.checked_add(fee)?)?, tokens, coins, fee })
    }

    /// A sale of `tokens`: the most coins they sell for
    pub fn sell(&self, tokens: u64) -> Option<Trade> {
        let held = self.tokens.checked_add(tokens)?;
        if i64::try_from(held).is_err() {
            return None;
        }
        let reserve = self.reserve_at(held)?;
        let moved = self.reserve().checked_sub(reserve)?;
        let fee = self.fee_on(moved)?;
        let coins = moved.checked_sub(fee)?;
        if tokens == 0 || coins == 0 {
            return None;
        }
        Some(Trade { next: self.with(held, reserve, self.fees.checked_add(fee)?)?, tokens, coins, fee })
    }

    /// The fees owed, paid out: the creator's share of the whole fee rounded down to the creator, the
    /// rest to the platform
    pub fn payout(&self) -> Option<Payout> {
        if self.fees == 0 {
            return None;
        }
        let creator_bps = u128::from(self.creator_fee_bps);
        let creator = u128::from(self.fees).checked_mul(creator_bps)?.checked_div(u128::from(self.fee_bps()))?;
        let creator = u64::try_from(creator).ok()?;
        Some(Payout { next: self.with(self.tokens, self.reserve(), 0)?, platform: self.fees.checked_sub(creator)?, creator })
    }

    /// Whether the rules let a transaction leave this market as `next`, as far as the market's own sums
    /// go: the script's checks, in the script's order. Whom a payout pays is for the transaction.
    pub fn takes(&self, next: &Market) -> bool {
        let fits = || -> Option<bool> {
            if next.fees > next.coins || next.tokens < self.tokens_at(next.reserve())? {
                return Some(false);
            }
            Some(if next.fees >= self.fees {
                next.fees.checked_sub(self.fees)? >= self.fee_on(next.reserve().abs_diff(self.reserve()))?
            } else {
                next.reserve() == self.reserve()
            })
        };
        fits().unwrap_or(false)
    }

    /// The price of one whole token in whole coins, for a token that counts in `decimals`. For
    /// showing: sums are done in whole units.
    pub fn price(&self, decimals: u8) -> f64 {
        let depth = self.reserve() as f64 + self.virtual_coins as f64;
        let unit = 10f64.powi(i32::from(decimals));
        if self.tokens == 0 { 0.0 } else { depth / self.tokens as f64 * unit / 100_000_000.0 }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    const COIN: u64 = 100_000_000;

    /// A billion tokens of 8 decimals on one coin, priced as if 3,000 more were there, 2% to the creator
    fn launched() -> Market {
        Market { tokens: 100_000_000_000_000_000, coins: COIN, fees: 0, virtual_coins: 3_000 * COIN, creator_fee_bps: 200 }
    }

    #[test]
    fn a_trade_is_the_most_the_rules_take() {
        let market = launched();
        let bought = market.buy(50 * COIN).expect("a buy");
        assert!(market.takes(&bought.next));
        assert_eq!(bought.next.coins, market.coins + 50 * COIN);
        assert!(bought.fee >= market.fee_on(bought.next.reserve() - market.reserve()).unwrap());
        // 3% of what trades: 50 coins pay for 48.54 and a fee of 1.46
        assert_eq!((bought.fee, bought.next.reserve()), (145_631_068, COIN + 4_854_368_932));
        // One token more to the buyer is one too many
        assert!(!market.takes(&Market { tokens: bought.next.tokens - 1, ..bought.next }));
        // and so is one sompi less of fee
        let least = market.fee_on(bought.next.reserve() - market.reserve()).unwrap();
        let cheap = Market { fees: market.fees + least - 1, coins: bought.next.reserve() + market.fees + least - 1, ..bought.next };
        assert!(!market.takes(&cheap));

        let market = bought.next;
        let sold = market.sell(bought.tokens / 2).expect("a sale");
        assert!(market.takes(&sold.next));
        assert_eq!(sold.coins + sold.fee, market.reserve() - sold.next.reserve());
        assert_eq!(sold.fee, market.fee_on(market.reserve() - sold.next.reserve()).unwrap());
        // One sompi more to the seller is one too many
        assert!(!market.takes(&Market { coins: sold.next.coins - 1, ..sold.next }));

        // Whoever buys and sells straight back gets less than they paid, by the two fees and no more
        // than a few sompi of rounding
        let back = market.sell(bought.tokens).expect("a sale");
        assert!(back.coins < 50 * COIN);
        let lost = 50 * COIN - back.coins;
        assert!(lost - bought.fee - back.fee <= 2, "{lost} lost for fees of {} and {}", bought.fee, back.fee);
        // and the coins the token was launched on are still there
        assert!(back.next.reserve() >= launched().reserve());
        assert_eq!(back.next.tokens, launched().tokens);
    }

    #[test]
    fn a_launch_runs_on_the_curve_alone() {
        // One coin goes in, the one any holding sits on; the rest of what the price counts is virtual
        let terms = Terms::standard(100);
        assert_eq!((terms.coins, terms.supply, terms.decimals), (COIN, 100_000_000_000_000_000, 8));
        assert_eq!(terms.coins + terms.virtual_coins, 1_000 * COIN);
        // The launchpad picks what the supply is worth at the start, and nothing else moves
        let dear = terms.starting_at(250_000 * COIN).expect("a start");
        assert_eq!((dear.coins, dear.virtual_coins), (COIN, 249_999 * COIN));
        assert_eq!(Terms { virtual_coins: terms.virtual_coins, ..dear }, terms);
        assert_eq!(terms.starting_at(COIN).map(|terms| terms.virtual_coins), Some(0));
        assert_eq!(terms.starting_at(COIN - 1), None);
        assert!(terms.starting_at(MAX_VIRTUAL_COINS + COIN).is_some());
        assert_eq!(terms.starting_at(MAX_VIRTUAL_COINS + COIN + 1), None);
    }

    #[test]
    fn a_payout_splits_the_fees_by_the_two_parts() {
        let market = launched().buy(50 * COIN).unwrap().next;
        let paid = market.payout().expect("fees to pay out");
        assert!(market.takes(&paid.next));
        assert_eq!(paid.platform + paid.creator, market.fees);
        // 1% and 2% of every trade: a third and two thirds
        assert_eq!((paid.creator, paid.platform), (97_087_378, 48_543_690));
        assert_eq!((paid.next.fees, paid.next.reserve(), paid.next.tokens), (0, market.reserve(), market.tokens));
        assert_eq!(paid.next.payout(), None);
        // No creator fee: all of it is the platform's
        let plain = Market { creator_fee_bps: 0, ..market }.payout().unwrap();
        assert_eq!((plain.creator, plain.platform), (0, market.fees));
        // A payout that also takes coins out is not one
        assert!(!market.takes(&Market { coins: paid.next.coins - 1, ..paid.next }));
    }

    #[test]
    fn nothing_is_too_small_or_too_large_to_answer() {
        let market = launched();
        assert_eq!(market.buy(0), None);
        assert_eq!(market.sell(0), None);
        assert_eq!(market.payout(), None);
        // The whole supply cannot be bought: the price runs away first
        let all = market.buy(u64::MAX / 2).map(|trade| trade.next.tokens);
        assert!(all.is_none_or(|left| left > 0));
        assert!((market.price(8) - 0.000003001).abs() < 1e-12);
        // A sale too small to bring a sompi back is none
        let market = market.buy(50 * COIN).unwrap().next;
        assert_eq!(market.sell(1), None);
    }
}
