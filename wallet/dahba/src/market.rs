//! A token's market in plain sums: what a buy or a sale gives, to the unit the rules of the token hold
//! a transaction to ([`crate::token`]). A wallet quotes with these and builds what they answer; a test
//! holds them to the script.
//!
//! A market holds T tokens and sits on A coins. F of the coins are fees owed, so R = A - F coins trade
//! against the tokens. V virtual coins are counted on top of the coins and W virtual tokens on top of
//! the tokens: the price of the market is (R + V) / (T + W). A token launched into its market has
//! virtual coins and no virtual tokens; a market launched beside the supply starts with coins and no
//! tokens, and has virtual tokens.
//!
//! - **A trade** moves the market to T' and R' with (T' + W) * (R' + V) no less than (T + W) * (R + V), and leaves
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
    /// The fees owed to the platform and to whoever launched the token: of those coins, or, for a
    /// market launched beside the supply, of those tokens ([`Market::fees_in_tokens`])
    pub fees: u64,
    /// Coins the price counts on top of the ones that trade, in sompi
    pub virtual_coins: u64,
    /// Tokens the price counts on top of the ones in the market, in the token's smallest unit
    pub virtual_tokens: u64,
    /// The creator's part of every trade, in hundredths of a percent
    pub creator_fee_bps: u16,
}

/// What a buy or a sale does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trade {
    /// The market after it
    pub next: Market,
    /// The tokens the buyer gets, or the seller gives: the fee taken off or included where the
    /// fees are in tokens
    pub tokens: u64,
    /// The coins the buyer pays or the seller gets, in sompi: fee and all, or the fee taken off,
    /// where the fees are in coins
    pub coins: u64,
    /// The fee the trade leaves in the market: in sompi, or in the token's smallest unit where the
    /// fees are in tokens
    pub fee: u64,
}

/// What paying the fees out does
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Payout {
    /// The market after it
    pub next: Market,
    /// What the platform is paid: in sompi, or in the token's smallest unit where the fees are in tokens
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
    /// The market a token is launched with, for a token that has one: the whole supply on the
    /// launch's coins, or no tokens on the coins of a market launched beside the supply
    pub fn at_launch(descriptor: &Descriptor) -> Option<Self> {
        let index = usize::try_from(descriptor.market_output()?).ok()?;
        let (state, coins) = descriptor.launch_states().get(index).copied()?;
        Self::read(descriptor, &state, coins)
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
            virtual_tokens: descriptor.virtual_tokens,
            creator_fee_bps: descriptor.creator_fee_bps,
        };
        (market.fees <= if market.fees_in_tokens() { market.tokens } else { market.coins }).then_some(market)
    }

    /// The state of the holding the market is
    pub fn state(&self) -> TokenState {
        TokenState::market(i64::try_from(self.tokens).unwrap_or(i64::MAX), i64::try_from(self.fees).unwrap_or(i64::MAX))
    }

    /// Whether the fees the market owes are tokens of it, and its fee is on the tokens a trade
    /// moves: so it is for a market launched beside the supply, the one that counts virtual tokens.
    /// Any other market's fees are coins.
    pub fn fees_in_tokens(&self) -> bool {
        self.virtual_tokens > 0
    }

    /// The coins that trade against the tokens, in sompi
    pub fn reserve(&self) -> u64 {
        if self.fees_in_tokens() { self.coins } else { self.coins.saturating_sub(self.fees) }
    }

    /// The tokens that trade against the coins, in the token's smallest unit
    pub fn trading(&self) -> u64 {
        if self.fees_in_tokens() { self.tokens.saturating_sub(self.fees) } else { self.tokens }
    }

    /// What a trade leaves in the market, in hundredths of a percent of what it moves
    pub fn fee_bps(&self) -> u16 {
        PLATFORM_FEE_BPS.saturating_add(self.creator_fee_bps)
    }

    /// The least fee a trade that moves `amount` may leave in the market: of coins, or of tokens
    /// where the fees are in tokens
    pub fn fee_on(&self, amount: u64) -> Option<u64> {
        mul_div_up(amount, u64::from(self.fee_bps()), 10_000)
    }

    /// The most of `paid` that can trade and still leave its fee: moved + moved * rate / 10,000,
    /// rounded up, is no more than what is paid. The rest of what is paid is the fee.
    fn moved_of(&self, paid: u64) -> Option<u64> {
        let rate = u128::from(self.fee_bps());
        u64::try_from(u128::from(paid).checked_mul(10_000)?.checked_div(rate.checked_add(10_000)?)?).ok()
    }

    /// What the price of the market stands on: the coins that trade and the virtual ones
    fn depth(&self) -> Option<u64> {
        self.reserve().checked_add(self.virtual_coins)
    }

    /// The tokens the price counts: the ones that trade and the virtual ones
    fn counted(&self) -> Option<u64> {
        self.trading().checked_add(self.virtual_tokens)
    }

    /// The fewest tokens that may trade in the market once `reserve` coins trade in it
    pub fn tokens_at(&self, reserve: u64) -> Option<u64> {
        // T' + W is no less than the quotient rounded up, and T' is no less than nothing
        let counted = mul_div_up(self.counted()?, self.depth()?, reserve.checked_add(self.virtual_coins)?)?;
        Some(counted.saturating_sub(self.virtual_tokens))
    }

    /// The fewest coins that may trade in the market once `tokens` trade in it
    pub fn reserve_at(&self, tokens: u64) -> Option<u64> {
        // (T' + W) * (R' + V) is no less than (T + W) * (R + V) exactly where R' + V is no less
        // than their quotient rounded up. And no fewer than none trade.
        let depth = mul_div_up(self.counted()?, self.depth()?, tokens.checked_add(self.virtual_tokens)?)?;
        Some(depth.saturating_sub(self.virtual_coins))
    }

    /// The market with `trading` tokens and `reserve` coins that trade and `fees` owed, on the same terms
    fn with(&self, trading: u64, reserve: u64, fees: u64) -> Option<Self> {
        Some(if self.fees_in_tokens() {
            Self { tokens: trading.checked_add(fees)?, coins: reserve, fees, ..*self }
        } else {
            Self { tokens: trading, coins: reserve.checked_add(fees)?, fees, ..*self }
        })
    }

    /// A buy that pays `coins` in all: the most tokens they buy. Where the fees are coins, the fee
    /// is part of what is paid; where they are tokens, it comes off the tokens bought. Where the buy
    /// takes every token that trades, it pays no more than they cost: a market with virtual tokens
    /// can be emptied of its own, and coins paid past that would buy nothing.
    pub fn buy(&self, coins: u64) -> Option<Trade> {
        let in_tokens = self.fees_in_tokens();
        let moved = if in_tokens { coins } else { self.moved_of(coins)? };
        let mut paid = coins;
        let mut reserve = self.reserve().checked_add(moved)?;
        let left = self.tokens_at(reserve)?;
        let taken = self.trading().checked_sub(left)?;
        if moved == 0 || taken == 0 {
            return None;
        }
        if left == 0 {
            // The fewest coins that empty it, and the fee on those where the fee is in coins
            let enough = self.reserve_at(0)?;
            if enough < reserve {
                reserve = enough;
                let moved = reserve.checked_sub(self.reserve())?;
                paid = if in_tokens { moved } else { moved.checked_add(self.fee_on(moved)?)? };
            }
        }
        let (fee, tokens) = if in_tokens {
            let fee = self.fee_on(taken)?;
            (fee, taken.checked_sub(fee)?)
        } else {
            (paid.checked_sub(reserve.checked_sub(self.reserve())?)?, taken)
        };
        if tokens == 0 {
            return None;
        }
        Some(Trade { next: self.with(left, reserve, self.fees.checked_add(fee)?)?, tokens, coins: paid, fee })
    }

    /// A sale of `tokens`: the most coins they sell for. Where the fees are tokens, the fee is
    /// part of the tokens given; where they are coins, it comes off the coins the sale brings.
    pub fn sell(&self, tokens: u64) -> Option<Trade> {
        let in_tokens = self.fees_in_tokens();
        let moved = if in_tokens { self.moved_of(tokens)? } else { tokens };
        let trading = self.trading().checked_add(moved)?;
        if i64::try_from(self.tokens.checked_add(tokens)?).is_err() {
            return None;
        }
        let reserve = self.reserve_at(trading)?;
        let out = self.reserve().checked_sub(reserve)?;
        let (fee, coins) = if in_tokens {
            (tokens.checked_sub(moved)?, out)
        } else {
            let fee = self.fee_on(out)?;
            (fee, out.checked_sub(fee)?)
        };
        if moved == 0 || coins == 0 {
            return None;
        }
        Some(Trade { next: self.with(trading, reserve, self.fees.checked_add(fee)?)?, tokens, coins, fee })
    }

    /// The buy [`Market::buy`] makes of `coins`, with the buyer taking `tokens` of what it buys and
    /// leaving the rest in the market. A buy proven before its press says in its proof how many
    /// tokens come to the buyer. By the press the market may give more, and that proof still goes
    /// with what it says. Where the fees are tokens, the fee is the least the rules ask of what
    /// leaves. `None` where the coins do not buy that many.
    pub fn buy_taking(&self, coins: u64, tokens: u64) -> Option<Trade> {
        let most = self.buy(coins)?;
        if tokens == most.tokens {
            return Some(most);
        }
        if tokens == 0 || tokens > most.tokens {
            return None;
        }
        let in_tokens = self.fees_in_tokens();
        let fee = if in_tokens { self.least_fee_giving(tokens)? } else { most.fee };
        let leaves = if in_tokens { tokens.checked_add(fee)? } else { tokens };
        let next = self.with(self.trading().checked_sub(leaves)?, most.next.reserve(), self.fees.checked_add(fee)?)?;
        self.takes(&next).then_some(Trade { next, tokens, coins: most.coins, fee })
    }

    /// The sale [`Market::sell`] makes of `tokens`, with the seller taking `coins` of what it brings
    /// and leaving the rest in the market: for a sale proven before its press, as for
    /// [`Market::buy_taking`]. Where the fees are coins, the fee is the least the rules ask of what
    /// leaves. `None` where the tokens do not sell for that much.
    pub fn sell_taking(&self, tokens: u64, coins: u64) -> Option<Trade> {
        let most = self.sell(tokens)?;
        if coins == most.coins {
            return Some(most);
        }
        if coins == 0 || coins > most.coins {
            return None;
        }
        let (out, fee) = if self.fees_in_tokens() {
            (coins, most.fee)
        } else {
            let out = self.least_out_giving(coins)?;
            (out, out.checked_sub(coins)?)
        };
        let next = self.with(most.next.trading(), self.reserve().checked_sub(out)?, self.fees.checked_add(fee)?)?;
        self.takes(&next).then_some(Trade { next, tokens, coins, fee })
    }

    /// The least fee, in tokens, that a trade giving `tokens` may leave: the fee is on what leaves
    /// what trades, which is those tokens and the fee itself
    fn least_fee_giving(&self, tokens: u64) -> Option<u64> {
        let mut fee = self.fee_on(tokens)?;
        // Each round asks for no less than the one before, and settles in two or three
        for _ in 0..64 {
            let needed = self.fee_on(tokens.checked_add(fee)?)?;
            if needed <= fee {
                return Some(fee);
            }
            fee = needed;
        }
        None
    }

    /// The fewest coins that can leave what trades for the seller to get `coins`, the fee on them
    /// left in the market
    fn least_out_giving(&self, coins: u64) -> Option<u64> {
        let mut out = coins;
        for _ in 0..64 {
            let needed = coins.checked_add(self.fee_on(out)?)?;
            if needed <= out {
                return Some(out);
            }
            out = needed;
        }
        None
    }

    /// The fees owed, paid out. Fees in coins: the creator's share of the whole fee rounded down to
    /// the creator, the rest to the platform. Fees in tokens are all the platform's.
    pub fn payout(&self) -> Option<Payout> {
        if self.fees == 0 {
            return None;
        }
        let next = self.with(self.trading(), self.reserve(), 0)?;
        if self.fees_in_tokens() {
            return Some(Payout { next, platform: self.fees, creator: 0 });
        }
        let creator_bps = u128::from(self.creator_fee_bps);
        let creator = u128::from(self.fees).checked_mul(creator_bps)?.checked_div(u128::from(self.fee_bps()))?;
        let creator = u64::try_from(creator).ok()?;
        Some(Payout { next, platform: self.fees.checked_sub(creator)?, creator })
    }

    /// Whether the rules let a transaction leave this market as `next`, as far as the market's own sums
    /// go: the script's checks, in the script's order. Whom a payout pays is for the transaction.
    pub fn takes(&self, next: &Market) -> bool {
        let fits = || -> Option<bool> {
            let held = if next.fees_in_tokens() { next.tokens } else { next.coins };
            if next.fees > held || next.trading() < self.tokens_at(next.reserve())? {
                return Some(false);
            }
            let moved =
                if self.fees_in_tokens() { next.trading().abs_diff(self.trading()) } else { next.reserve().abs_diff(self.reserve()) };
            Some(if next.fees >= self.fees { next.fees.checked_sub(self.fees)? >= self.fee_on(moved)? } else { moved == 0 })
        };
        fits().unwrap_or(false)
    }

    /// The coins that go with `tokens_out` of the tokens that trade, for the price to stay where it
    /// is once both are out of the market: the same share of what its price stands on as those
    /// tokens are of the tokens its price counts. Rounded down, which leaves a coin no dearer.
    pub fn coins_beside(&self, tokens_out: u64) -> Option<u64> {
        if tokens_out > self.trading() {
            return None;
        }
        let coins = u128::from(self.depth()?).checked_mul(u128::from(tokens_out))?.checked_div(u128::from(self.counted()?))?;
        Some(u64::try_from(coins).ok()?.min(self.reserve()))
    }

    /// The price of one whole token in whole coins, for a token that counts in `decimals`. For
    /// showing: sums are done in whole units.
    pub fn price(&self, decimals: u8) -> f64 {
        let depth = self.reserve() as f64 + self.virtual_coins as f64;
        let counted = self.trading() as f64 + self.virtual_tokens as f64;
        let unit = 10f64.powi(i32::from(decimals));
        if counted == 0.0 { 0.0 } else { depth / counted * unit / 100_000_000.0 }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    const COIN: u64 = 100_000_000;

    /// A billion tokens of 8 decimals on one coin, priced as if 3,000 more were there, 2% to the creator
    fn launched() -> Market {
        Market {
            tokens: 100_000_000_000_000_000,
            coins: COIN,
            fees: 0,
            virtual_coins: 3_000 * COIN,
            virtual_tokens: 0,
            creator_fee_bps: 200,
        }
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

    /// 500 million coins and no tokens, priced as if 50,000 tokens of 6 decimals were there: a coin
    /// starts at 0.0001 of the token
    fn beside_the_supply() -> Market {
        Market { tokens: 0, coins: 500_000_000 * COIN, fees: 0, virtual_coins: 0, virtual_tokens: 50_000_000_000, creator_fee_bps: 0 }
    }

    #[test]
    fn a_market_beside_the_supply_sells_its_coins_and_never_for_less_than_it_started_at() {
        const TOKEN: u64 = 1_000_000;
        let market = beside_the_supply();
        // A token buys 10,000 coins at the start: the price of a token in coins
        assert!((market.price(6) - 10_000.0).abs() < 1e-6);
        // Nothing to buy with coins while no tokens are in it
        assert_eq!(market.buy(1_000 * COIN), None);
        assert_eq!(market.tokens_at(market.reserve() + 1_000 * COIN), Some(0));

        // 20,918 tokens paid in, of which 1% of what trades is the fee: 20,710.9 trade, 0.41 of
        // the virtual tokens, and the price of a coin doubles, about
        let paid_in = market.sell(20_918 * TOKEN).expect("coins for tokens");
        assert!(market.takes(&paid_in.next));
        let coin_price = |market: &Market| 1.0 / market.price(6);
        assert!((coin_price(&paid_in.next) / coin_price(&market) - 2.0).abs() < 0.001);
        // The fee is tokens, and stays in the market owed to the platform: it does not trade. All
        // the coins that leave what trades are the buyer's.
        let traded = paid_in.next.trading();
        assert_eq!((paid_in.next.tokens, paid_in.next.fees), (20_918 * TOKEN, paid_in.fee));
        assert_eq!((traded + paid_in.fee, paid_in.fee), (20_918 * TOKEN, market.fee_on(traded).unwrap()));
        assert!(paid_in.fee > 207 * TOKEN && paid_in.fee < 208 * TOKEN, "{}", paid_in.fee);
        assert_eq!(paid_in.coins, market.coins - paid_in.next.coins);
        let paid_per_coin = 20_918.0 / (paid_in.coins as f64 / COIN as f64);
        assert!(paid_per_coin > 0.0001 && paid_per_coin < 0.0002 * 1.011, "{paid_per_coin}");

        // The coins sold straight back: fewer tokens come out than went in, by the two fees
        let market = paid_in.next;
        let back = market.buy(paid_in.coins).expect("tokens for coins");
        assert!(market.takes(&back.next));
        assert!(back.tokens < 20_918 * TOKEN * 99 / 100 && back.tokens > 20_918 * TOKEN * 97 / 100, "{}", back.tokens);
        assert_eq!(back.fee, market.fee_on(back.tokens + back.fee).unwrap());
        assert_eq!((back.next.fees, back.next.coins), (market.fees + back.fee, market.coins + paid_in.coins));
        // However many coins come in, no more tokens leave than trade in it: the price of a coin
        // does not go under the one it started at
        // and a buy that would take them all pays what they cost and no more
        let flooded = market.buy(400_000_000 * COIN).expect("tokens for coins");
        assert!(market.takes(&flooded.next));
        assert_eq!((flooded.tokens + flooded.fee, flooded.next.trading()), (market.trading(), 0));
        assert_eq!(flooded.next.tokens, flooded.next.fees);
        assert!(flooded.coins < 400_000_000 * COIN && flooded.coins == flooded.next.coins - market.coins);
        assert!(!market.takes(&Market { coins: flooded.next.coins - 1, ..flooded.next }));
        assert!(coin_price(&flooded.next) >= coin_price(&beside_the_supply()) * 0.999_999);
        // The coins it started with are all back
        assert!(flooded.next.reserve() >= beside_the_supply().reserve());
        assert_eq!(flooded.next.buy(COIN), None);
        // Taking the tokens that trade out and leaving the coins as they were is no trade, and
        // the tokens owed as fees are nobody's to take but the platform's
        assert!(!market.takes(&Market { tokens: market.fees, ..market }));
        assert!(!market.takes(&Market { tokens: market.tokens - 1, ..market }));
        assert!(!market.takes(&Market { tokens: 0, ..market }));

        // The fees paid out: all of them to the platform, in tokens, and what trades is as it was
        let payout = market.payout().expect("fees to pay out");
        assert_eq!((payout.platform, payout.creator), (market.fees, 0));
        assert_eq!((payout.next.fees, payout.next.tokens, payout.next.coins), (0, market.trading(), market.coins));
        assert!(market.takes(&payout.next) && payout.next.payout().is_none());
        // Nothing of what trades leaves with them
        assert!(!market.takes(&Market { tokens: payout.next.tokens - 1, ..payout.next }));

        // Tokens taken out with their share of the coins leave the price where it is
        let some = market.trading() / 3;
        let beside = market.coins_beside(some).expect("their share of the coins");
        let shallower = Market { tokens: market.tokens - some, coins: market.coins - beside, ..market };
        assert!((shallower.price(6) / market.price(6) - 1.0).abs() < 1e-9);
        assert!(beside > 0 && beside < market.coins / 3, "{beside} of {}", market.coins);
        assert_eq!(market.coins_beside(market.trading() + 1), None);
    }

    /// A trade proven before its press takes what its proof says, where the market gives at least
    /// that by then: the rest stays in the market, the fee is the least the rules ask, and one
    /// unit more to the trader is one too many
    #[test]
    fn a_trade_can_take_less_than_the_most_and_leave_the_rest() {
        const TOKEN: u64 = 1_000_000;
        // A market whose fees are coins, and one whose fees are tokens, both with tokens to buy
        let coins_fee = launched().buy(50 * COIN).unwrap().next;
        let tokens_fee = beside_the_supply().sell(20_918 * TOKEN).unwrap().next;
        for (market, paid, sold) in [(coins_fee, 7 * COIN, 1_000_000 * COIN), (tokens_fee, 3_000 * COIN, 900 * TOKEN)] {
            let most = market.buy(paid).unwrap();
            assert_eq!(market.buy_taking(paid, most.tokens), Some(most));
            for tokens in [most.tokens - 1, most.tokens * 99 / 100, most.tokens / 2, 1] {
                let taken = market.buy_taking(paid, tokens).unwrap_or_else(|| panic!("{tokens} of {}", most.tokens));
                assert!(market.takes(&taken.next));
                assert_eq!((taken.tokens, taken.coins), (tokens, most.coins));
                assert_eq!(taken.next.tokens, market.tokens - tokens, "what is not taken stays in the market");
                assert_eq!(taken.next.coins, most.next.coins);
                assert!(taken.fee <= most.fee);
                // Where the fee is tokens, one less of it is too little
                if market.fees_in_tokens() {
                    let cheap = Market { fees: taken.next.fees - 1, tokens: taken.next.tokens - 1, ..taken.next };
                    assert!(!market.takes(&cheap));
                }
            }
            assert_eq!(market.buy_taking(paid, most.tokens + 1), None);
            assert_eq!(market.buy_taking(paid, 0), None);

            let most = market.sell(sold).unwrap();
            assert_eq!(market.sell_taking(sold, most.coins), Some(most));
            for coins in [most.coins - 1, most.coins * 99 / 100, most.coins / 2, 1] {
                let taken = market.sell_taking(sold, coins).unwrap_or_else(|| panic!("{coins} of {}", most.coins));
                assert!(market.takes(&taken.next));
                assert_eq!((taken.tokens, taken.coins), (sold, coins));
                assert_eq!(taken.next.coins, market.coins - coins, "the seller gets what it takes");
                assert_eq!(taken.next.tokens, most.next.tokens);
                assert!(taken.next.reserve() >= most.next.reserve(), "and the rest stays in the market");
                // Where the fee is coins, one less of it is too little
                if !market.fees_in_tokens() {
                    let cheap = Market { fees: taken.next.fees - 1, ..taken.next };
                    assert!(!market.takes(&cheap));
                }
            }
            assert_eq!(market.sell_taking(sold, most.coins + 1), None);
            assert_eq!(market.sell_taking(sold, 0), None);
        }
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
