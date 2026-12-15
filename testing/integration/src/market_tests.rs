//! A token's market against a real node: a launch into a market with the creator's first buy on its
//! heels, buys and sales from two wallets, two trades built on the same market, and the fees paid
//! out. And a market launched beside its supply, as a token that stands for dollars kept elsewhere
//! has: its keeper hands tokens out, and the market sells its coins for them. Run with `--release`:
//! `cargo test -p kaspa-testing-integration --release through_a_node`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
    wallet_token_tests::{coins, confirm, pay},
};
use dahba_wallet::token::{TokenState, holding_spk, owner_of, platform_script};
use dahba_wallet::{Brought, CARRY, Destination, Error, Market, MarketMove, Source, State, Terms, TokenStep, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType, shielded::declared_actions};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::extract_script_pub_key_address;

const COIN: u64 = SOMPI_PER_KASPA;

/// What a wallet holds of a token in public, and in how many holdings
fn held(wallet: &Wallet, id: Hash) -> (u64, usize) {
    let holdings = wallet.state.tokens.holdings.values().filter(|holding| holding.token == id && holding.path.is_some());
    holdings.fold((0, 0), |(total, pieces), holding| (total + holding.amount(), pieces + 1))
}

/// The market of a token as a wallet has it
fn market(wallet: &Wallet, id: Hash) -> Market {
    wallet.market(id).expect("a token with a market").2
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn market_through_a_node() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);

    let mut alice = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &alice.public_address(), 10).await;
    mine(&client, &[], &bob.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert!(alice.tokens_on() && bob.tokens_on());
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    println!("alice has {} coins, bob {}", coins(&alice) / COIN, coins(&bob) / COIN);

    // A billion tokens on 5 coins, priced as if 50 were there; 2% of every trade to whoever launches
    let terms = Terms { coins: 5 * COIN, virtual_coins: 45 * COIN, ..Terms::standard(200) };
    assert!(matches!(
        alice.plan_market_launch("Gem", "GEM", &Terms { creator_fee_bps: 301, ..terms }, feerate),
        Err(Error::BadMarketTerms)
    ));
    assert!(matches!(alice.plan_market_launch("Gem", "gem", &terms, feerate), Err(Error::BadTicker)));

    // Alice launches, and buys for 3 coins in a transaction that spends the launch before it is on
    // the chain. Both go out together.
    let before = coins(&alice);
    let launch = alice.plan_market_launch("Gem", "GEM", &terms, feerate).unwrap();
    assert!(launch.is_launch() && launch.market == Some(MarketMove::Launch) && launch.first.is_none());
    assert_eq!((launch.amount, launch.coins), (0, 5 * COIN as i64));
    let id = launch.token;
    let first = alice.plan_first_buy(&launch, 3 * COIN, feerate).unwrap();
    let launched = Market::at_launch(&launch.descriptor).unwrap();
    let bought = launched.buy(3 * COIN).unwrap();
    assert_eq!(first.market, Some(MarketMove::Buy(bought)));
    assert_eq!((first.amount, first.coins), (bought.tokens, (3 * COIN + CARRY) as i64));
    alice.send_token(&client, &launch).await.unwrap();
    alice.send_token(&client, &first).await.unwrap();
    // The launch gets into the next block. The buy waits for the launch to be on the chain, and
    // gets into the block after: nothing else can spend the market in between, the node has the buy already.
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert!(alice.has_landed_token(&launch));
    assert_eq!((held(&alice, id), alice.market(id).map(|at| at.2)), ((0, 0), Some(launched)));
    assert!(matches!(bob.plan_buy(id, COIN, None, feerate).map(|plan| bob.build_token(&plan)), Ok(Ok(_))));
    let sniped = bob.plan_buy(id, COIN, None, feerate).unwrap();
    assert!(matches!(bob.send_token(&client, &sniped).await, Err(Error::Node(_))), "the creator's buy is first in line");
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert!(alice.has_landed_token(&launch) && alice.has_landed_token(&first));
    assert_eq!(coins(&alice), before - launch.fee - first.fee - 8 * COIN - CARRY);
    assert_eq!(held(&alice, id), (bought.tokens, 1));
    assert_eq!(market(&alice, id), bought.next);
    // About 3% of what traded is owed in fees, and the rest is in the market with the 5 it began on
    assert_eq!(bought.next.reserve() + bought.next.fees, 8 * COIN);
    assert!(bought.fee > 8 * COIN / 100 && bought.fee < 9 * COIN / 100, "{}", bought.fee);

    // Bob holds none of it, and his wallet knows the token and its market all the same
    assert_eq!(held(&bob, id), (0, 0));
    let token = bob.token(id).expect("a token that trades is known to every wallet").clone();
    assert_eq!((token.name.as_str(), token.ticker.as_str(), token.supply, token.creator_fee_bps), ("Gem", "GEM", terms.supply, 200));
    assert_eq!(token.id(), id);
    assert_eq!(bob.markets(), vec![(id, token.clone(), bought.next)]);
    assert!(bob.token_balances().is_empty());

    // Bob buys for 2 coins: one more coin goes under the holding he gets
    let pool = market(&bob, id);
    let buy = pay(&client, &blank_address, &mut bob, |bob| bob.plan_buy(id, 2 * COIN, None, feerate)).await;
    let Some(MarketMove::Buy(trade)) = buy.market else { panic!("a buy") };
    assert_eq!(trade, pool.buy(2 * COIN).unwrap());
    assert_eq!((buy.amount, buy.coins), (trade.tokens, (2 * COIN + CARRY) as i64));
    assert_eq!(held(&bob, id), (trade.tokens, 1));
    alice.sync(&client).await.unwrap();
    assert_eq!((market(&bob, id), market(&alice, id)), (trade.next, trade.next));
    let line = bob.state.tokens.activity.last().unwrap();
    assert_eq!((line.token, line.public, line.launch), (id, trade.tokens as i64, false));

    // He buys again, for 1: it goes onto the holding he has, so no coin goes under anything
    let again = pay(&client, &blank_address, &mut bob, |bob| bob.plan_buy(id, COIN, None, feerate)).await;
    assert_eq!(again.coins, COIN as i64);
    assert_eq!(held(&bob, id), (trade.tokens + again.amount, 1));
    alice.sync(&client).await.unwrap();

    // Two trades on the same market: Alice sells a third of hers while Bob buys. The node takes the
    // first it hears of and refuses the other, which is worked out again on the market the first left.
    let pool = market(&alice, id);
    let sale = alice.plan_sell(id, bought.tokens / 3, None, feerate).unwrap();
    let Some(MarketMove::Sell(sold)) = sale.market else { panic!("a sale") };
    assert_eq!(sold, pool.sell(bought.tokens / 3).unwrap());
    // What the sale brings is the coins of the trade; the coin under her holding stays under what she keeps
    assert_eq!(sale.coins, -(sold.coins as i64));
    let late = bob.plan_buy(id, COIN, None, feerate).unwrap();
    let before = (coins(&alice), coins(&bob));
    alice.send_token(&client, &sale).await.unwrap();
    let refused = bob.send_token(&client, &late).await;
    assert!(matches!(refused, Err(Error::Node(_))), "{refused:?}");
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert_eq!(coins(&alice), before.0 - sale.fee + sold.coins);
    assert_eq!(coins(&bob), before.1, "a trade the node refused cost nothing");
    assert_eq!(held(&alice, id), (bought.tokens - bought.tokens / 3, 1));
    assert_eq!(market(&bob, id), sold.next);
    let retried = pay(&client, &blank_address, &mut bob, |bob| bob.plan_buy(id, COIN, None, feerate)).await;
    assert!(retried.amount > late.amount, "the sale before it made the token cheaper");
    alice.sync(&client).await.unwrap();

    // A wallet does not have to wait for the chain to trade on the newest market. Bob buys; before
    // any block has it, Alice asks the node for the market as his buy leaves it and sells on that.
    // Both are on the chain two blocks apart, in the order they were sent.
    let ahead = bob.plan_buy(id, COIN, None, feerate).unwrap();
    let Some(MarketMove::Buy(bobs_buy)) = ahead.market else { panic!("a buy") };
    bob.send_token(&client, &ahead).await.unwrap();
    assert_eq!(market(&alice, id), market(&bob, id), "neither wallet has read anything new");
    let newest = alice.newest_market(&client, id).await.unwrap().expect("a market");
    assert_eq!(newest.2, bobs_buy.next);
    assert_ne!(newest.0, alice.market(id).unwrap().0);
    let (alices, _) = held(&alice, id);
    let behind = alice.plan_sell(id, alices / 2, Some(&newest), feerate).unwrap();
    let Some(MarketMove::Sell(alices_sale)) = behind.market else { panic!("a sale") };
    assert_eq!(alices_sale, bobs_buy.next.sell(alices / 2).unwrap());
    alice.send_token(&client, &behind).await.unwrap();
    // The node now knows of both, and says so
    assert_eq!(bob.newest_market(&client, id).await.unwrap().map(|at| at.2), Some(alices_sale.next));
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert!(bob.has_landed_token(&ahead) && alice.has_landed_token(&behind));
    assert_eq!((market(&alice, id), market(&bob, id)), (alices_sale.next, alices_sale.next));
    assert_eq!(alice.newest_market(&client, id).await.unwrap().map(|at| at.0), alice.market(id).map(|at| at.0));

    // What no wallet can trade
    let (bobs, _) = held(&bob, id);
    assert!(matches!(bob.plan_sell(id, bobs + 1, None, feerate), Err(Error::NotEnoughToken { .. })));
    assert!(matches!(bob.plan_sell(id, 0, None, feerate), Err(Error::ZeroAmount)));
    assert!(matches!(bob.plan_buy(id, 1, None, feerate), Err(Error::TradeTooSmall)));
    assert!(matches!(bob.plan_buy(Hash::from_u64_word(1), COIN, None, feerate), Err(Error::UnknownToken)));

    // Bob sells all he has: the coins of the trade come back, and the coin his holding sat on
    let pool = market(&bob, id);
    let out = pay(&client, &blank_address, &mut bob, |bob| bob.plan_sell(id, bobs, None, feerate)).await;
    let Some(MarketMove::Sell(sold)) = out.market else { panic!("a sale") };
    assert_eq!(sold, pool.sell(bobs).unwrap());
    assert_eq!(out.coins, -((sold.coins + CARRY) as i64));
    assert_eq!(held(&bob, id), (0, 0));
    assert!(bob.token_balances().is_empty());
    alice.sync(&client).await.unwrap();

    // The fees: 3% of every trade so far. Bob has them paid out, though none are his: a third to the
    // platform, two thirds to Alice, who launched the token. His wallet read her address off the launch.
    let pool = market(&bob, id);
    let owed = pool.payout().unwrap();
    assert_eq!(owed.platform + owed.creator, pool.fees);
    assert!(owed.creator > owed.platform && owed.creator <= 2 * owed.platform, "{owed:?}");
    let alices = coins(&alice);
    let paid = pay(&client, &blank_address, &mut bob, |bob| bob.plan_payout(id, None, feerate)).await;
    assert_eq!(paid.market, Some(MarketMove::Payout(owed)));
    assert_eq!(paid.coins, 0, "what is paid out comes out of the market, not out of whoever sends it");
    alice.sync(&client).await.unwrap();
    assert_eq!(coins(&alice), alices + owed.creator);
    assert_eq!(market(&alice, id), owed.next);
    assert_eq!((owed.next.fees, owed.next.reserve(), owed.next.tokens), (0, pool.reserve(), pool.tokens));
    assert!(matches!(bob.plan_payout(id, None, feerate), Err(Error::NoFeesOwed)));

    // Alice sells the rest. The coins the token was launched on are still in the market, with a
    // little more: every trade rounds its way.
    let (alices, _) = held(&alice, id);
    pay(&client, &blank_address, &mut alice, |alice| alice.plan_sell(id, alices, None, feerate)).await;
    let last = market(&alice, id);
    assert_eq!(last.tokens, terms.supply);
    assert!(last.reserve() >= terms.coins && last.reserve() < terms.coins + 100, "{}", last.reserve());

    // A wallet that reads the chain from its first block finds the same market, and whom to pay
    let mut carol = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    carol.sync(&client).await.unwrap();
    assert_eq!(carol.markets(), vec![(id, token, last)]);
    assert_eq!(carol.state.tokens.creators.get(&id), bob.state.tokens.creators.get(&id));
    assert!(carol.state.tokens.creators.contains_key(&id));
}

/// A token that stands for dollars kept elsewhere, against a real node: its keeper launches it with a
/// market of coins beside the supply, hands tokens out, and the market sells its coins for them and
/// buys them back, never under the price it started at.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn pool_through_a_node() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);
    const TOKEN: u64 = 1_000_000;

    let mut keeper = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &keeper.public_address(), 10).await;
    mine(&client, &[], &bob.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    // The keeper keeps the payments that come to it with a note: they say where to pay dollars out
    keeper.keep_noted();
    keeper.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;

    // A billion tokens of 6 decimals to the keeper, and half the keeper's coins in a market that
    // starts at 100 tokens for all of them
    let (supply, start) = (1_000_000_000 * TOKEN, 100 * TOKEN);
    let pool_coins = coins(&keeper) / 2 / COIN * COIN;
    println!("the keeper has {} coins and puts {} in the market", coins(&keeper) / COIN, pool_coins / COIN);
    assert!(matches!(keeper.plan_pool_launch("USD Coin", "USDC", 6, supply, pool_coins, 0, feerate), Err(Error::BadMarketTerms)));
    let launch = pay(&client, &blank_address, &mut keeper, |keeper| {
        keeper.plan_pool_launch("USD Coin", "USDC", 6, supply, pool_coins, start, feerate)
    })
    .await;
    assert!(launch.is_launch() && launch.market == Some(MarketMove::Launch));
    assert_eq!((launch.amount, launch.coins), (supply, (CARRY + pool_coins) as i64));
    let id = launch.token;
    bob.sync(&client).await.unwrap();
    let launched = Market::at_launch(&launch.descriptor).unwrap();
    assert_eq!((launched.tokens, launched.coins, launched.fees), (0, pool_coins, 0));
    assert_eq!((held(&keeper, id), held(&bob, id)), ((supply, 1), (0, 0)));
    assert_eq!((market(&keeper, id), market(&bob, id)), (launched, launched));
    // No tokens are in it, so coins buy nothing there yet, and the wallet says that this is why
    assert!(matches!(bob.plan_buy(id, COIN, None, feerate), Err(Error::MarketHoldsNone(ticker)) if ticker == "USDC"));

    // Dollars came in elsewhere: the keeper hands Bob 50 tokens
    let to_bob = Destination::Public(bob.public_address());
    pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_token(id, Source::Public, to_bob.clone(), 50 * TOKEN, feerate))
        .await;
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&keeper, id), held(&bob, id)), ((supply - 50 * TOKEN, 1), (50 * TOKEN, 1)));

    // Bob pays 30 of them into the market for coins. The fee is tokens: 1% of the tokens that
    // trade stays in the market, owed to the platform, and does not trade. So 29.70297 trade beside
    // the 100 it counts, and that share of its coins is Bob's, with no fee on the coins.
    let pool = market(&bob, id);
    assert!(pool.fees_in_tokens());
    let bought = pay(&client, &blank_address, &mut bob, |bob| bob.plan_sell(id, 30 * TOKEN, None, feerate)).await;
    let Some(MarketMove::Sell(trade)) = bought.market else { panic!("a sale of tokens") };
    assert_eq!(trade, pool.sell(30 * TOKEN).unwrap());
    assert_eq!(bought.coins, -(trade.coins as i64));
    let traded = trade.next.trading();
    assert_eq!((trade.fee, traded), (297_030, 30 * TOKEN - 297_030));
    assert_eq!((trade.fee, trade.next.fees), (pool.fee_on(traded).unwrap(), trade.fee));
    let moved = pool.coins - trade.next.coins;
    let share = u128::from(pool_coins) * u128::from(traded) / u128::from(start + traded);
    assert!(moved.abs_diff(share as u64) <= 1, "{moved} of {pool_coins}");
    assert_eq!((trade.coins, trade.next.reserve()), (moved, trade.next.coins));
    assert_eq!((held(&bob, id), market(&bob, id)), ((20 * TOKEN, 1), trade.next));
    assert_eq!(trade.next.tokens, 30 * TOKEN);

    // He sells a tenth of those coins back: the tokens go onto the holding he has
    let pool = market(&bob, id);
    let back = pay(&client, &blank_address, &mut bob, |bob| bob.plan_buy(id, trade.coins / 10, None, feerate)).await;
    let Some(MarketMove::Buy(sold_back)) = back.market else { panic!("a buy of tokens") };
    assert_eq!(sold_back, pool.buy(trade.coins / 10).unwrap());
    // A coin is dearer now than the ones he bought were on average, so a tenth of them is worth
    // more than a tenth of his 30 tokens, the fee of 1% of the tokens taken off
    assert!(sold_back.tokens > 3 * TOKEN && sold_back.tokens < 4 * TOKEN, "{}", sold_back.tokens);
    assert_eq!(sold_back.fee, pool.fee_on(sold_back.tokens + sold_back.fee).unwrap());
    assert_eq!((sold_back.next.fees, sold_back.next.coins), (pool.fees + sold_back.fee, pool.coins + trade.coins / 10));
    assert_eq!(held(&bob, id), (20 * TOKEN + sold_back.tokens, 1));

    // And then offers far more coins than the market has tokens for. He pays what the tokens in it
    // cost and no more, and the market is back at the coins it started with: nobody gets a token
    // out of it that was not paid in, so its coins never sell under the price they started at.
    let pool = market(&bob, id);
    let offer = coins(&bob) / 2;
    let all = pay(&client, &blank_address, &mut bob, |bob| bob.plan_buy(id, offer, None, feerate)).await;
    let Some(MarketMove::Buy(emptied)) = all.market else { panic!("a buy of tokens") };
    assert_eq!((emptied.tokens + emptied.fee, emptied.next.trading()), (pool.trading(), 0));
    assert!(emptied.coins < offer && all.coins == emptied.coins as i64, "{} of {offer}", emptied.coins);
    let last = market(&bob, id);
    assert_eq!(last, emptied.next);
    // Every trade rounds the market's way, by less than the smallest unit of the token is worth in coins
    let unit = pool_coins / start;
    assert!(last.reserve() >= pool_coins && last.reserve() < pool_coins + 3 * unit, "{} of {pool_coins}", last.reserve());
    // All that is left in it of the token is the fees of the three trades: about 1% of the 30
    // tokens going in and 1% of them coming out. Bob has the rest.
    let fees = last.fees;
    assert_eq!((last.tokens, last.coins), (fees, last.reserve()));
    assert!(fees > 590_000 && fees < 600_000, "{fees}");
    assert_eq!(held(&bob, id), (50 * TOKEN - fees, 1));
    assert!(matches!(bob.plan_buy(id, COIN, None, feerate), Err(Error::MarketHoldsNone(_))));

    // Bob gives 30 tokens back to the keeper, and says in the payment where the dollars go: a note
    // anyone can read. The keeper's wallet keeps it with what came; Bob's, which is nobody's
    // keeper, keeps nothing of what stays with him.
    let to_keeper = keeper.public_address();
    let note = b"solana:7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU";
    assert!(matches!(bob.plan_token_noted(id, to_keeper.clone(), TOKEN, &[], feerate), Err(Error::BadNote)));
    assert!(matches!(bob.plan_token_noted(id, to_keeper.clone(), TOKEN, &[7; 97], feerate), Err(Error::BadNote)));
    bob.keep_noted();
    let out =
        pay(&client, &blank_address, &mut bob, |bob| bob.plan_token_noted(id, to_keeper.clone(), 30 * TOKEN, note, feerate)).await;
    assert_eq!(out.note(), note);
    keeper.sync(&client).await.unwrap();
    assert_eq!((held(&keeper, id).0, held(&bob, id)), (supply - 20 * TOKEN, (20 * TOKEN - fees, 1)));
    let noted = keeper.noted().to_vec();
    assert_eq!(noted.len(), 1);
    assert_eq!((noted[0].token, noted[0].amount, noted[0].note.as_slice()), (id, 30 * TOKEN, &note[..]));
    assert!(bob.noted().is_empty(), "what stays with the payer is no payment to the payer");
    // What the keeper paid out itself earlier, with no note, is not on the list; and the list is
    // the keeper's to shorten once the dollars are paid
    keeper.forget_noted(noted[0].transaction_id, id);
    assert!(keeper.noted().is_empty());
    // The rest goes back with no note
    let to_keeper = Destination::Public(keeper.public_address());
    let rest = 20 * TOKEN - fees;
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Public, to_keeper.clone(), rest, feerate)).await;
    keeper.sync(&client).await.unwrap();
    assert_eq!((held(&keeper, id).0, held(&bob, id)), (supply - fees, (0, 0)));
    assert!(keeper.noted().is_empty());

    // The fees of the three trades are all the platform's, in tokens: anyone has them paid out,
    // and they leave the market as a holding at the platform's address, on a coin of whoever does.
    // The coins of the market stay as they are.
    let owed = last.payout().unwrap();
    assert_eq!((owed.creator, owed.platform), (0, fees));
    assert_eq!((owed.next.tokens, owed.next.fees, owed.next.coins), (0, 0, last.coins));
    let paid = pay(&client, &blank_address, &mut bob, |bob| bob.plan_payout(id, None, feerate)).await;
    assert_eq!(paid.market, Some(MarketMove::Payout(owed)));
    assert_eq!((paid.coins, paid.amount), (CARRY as i64, 0));
    // The chain has that holding: the fees, owned by the platform's address
    let theirs = TokenState::new(fees as i64, owner_of(&platform_script()));
    let holding = extract_script_pub_key_address(&holding_spk(&theirs, &launch.descriptor.tail()), kaspad.network.into()).unwrap();
    let at_platform = client.get_utxos_by_addresses(vec![holding]).await.unwrap();
    assert_eq!(at_platform.len(), 1, "one holding of the fees for the platform");
    assert_eq!((at_platform[0].utxo_entry.amount, at_platform[0].utxo_entry.covenant_id), (CARRY, Some(id)));
    keeper.sync(&client).await.unwrap();
    assert_eq!((market(&keeper, id), market(&bob, id)), (owed.next, owed.next));
    assert!(matches!(bob.plan_payout(id, None, feerate), Err(Error::NoFeesOwed)));

    // Bob pays 10 tokens in once more, so that the market holds tokens as well as coins
    let to_bob = Destination::Public(bob.public_address());
    pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_token(id, Source::Public, to_bob.clone(), 10 * TOKEN, feerate))
        .await;
    bob.sync(&client).await.unwrap();
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_sell(id, 10 * TOKEN, None, feerate)).await;
    keeper.sync(&client).await.unwrap();
    let pool = market(&keeper, id);
    assert_eq!(pool.tokens, 10 * TOKEN);

    // The keeper takes half the coins and all the tokens that trade out of the market: they were
    // the keeper's to put in. Nothing is traded, no fee is left, and the fees owed stay owed: they
    // are tokens in the market that are not the keeper's to take.
    assert_eq!((pool.fees, pool.trading()), (99_010, 10 * TOKEN - 99_010));
    assert!(matches!(bob.plan_pool_move(id, -(COIN as i64), 0, None, feerate), Err(Error::NoKeeper)));
    assert!(matches!(keeper.plan_pool_move(id, 0, 0, None, feerate), Err(Error::ZeroAmount)));
    assert!(matches!(keeper.plan_pool_move(id, 0, pool.trading() + 1, None, feerate), Err(Error::TradeTooSmall)));
    // First a take-out that leaves the price where it is: half the tokens that trade, and the
    // same share of the coins as those are of the tokens the price counts
    let some = pool.trading() / 2;
    let level = pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_pool_level(id, some, None, feerate)).await;
    let Some(MarketMove::Keeper(shallower)) = level.market else { panic!("a keeper's move") };
    assert_eq!((shallower.trading(), shallower.fees), (pool.trading() - some, pool.fees));
    assert_eq!(pool.coins - shallower.coins, pool.coins_beside(some).unwrap());
    assert!((shallower.price(6) / pool.price(6) - 1.0).abs() < 1e-9);
    assert!(matches!(keeper.plan_pool_level(id, shallower.trading() + 1, None, feerate), Err(Error::TradeTooSmall)));
    assert!(matches!(bob.plan_pool_level(id, 1, None, feerate), Err(Error::NoKeeper)));
    let pool = market(&keeper, id);
    assert_eq!(pool, shallower);
    let half = (pool.coins / 2) as i64;
    let before = (coins(&keeper), held(&keeper, id).0);
    let taken =
        pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_pool_move(id, -half, pool.trading(), None, feerate)).await;
    let left = Market { tokens: pool.fees, coins: pool.coins - half as u64, ..pool };
    assert_eq!(taken.market, Some(MarketMove::Keeper(left)));
    assert_eq!((left.fees, left.trading(), left.reserve()), (pool.fees, 0, pool.coins - half as u64));
    assert_eq!(taken.coins, CARRY as i64 - half);
    assert_eq!(coins(&keeper), before.0 + half as u64 - CARRY - taken.fee);
    assert_eq!(held(&keeper, id).0, before.1 + pool.trading());
    bob.sync(&client).await.unwrap();
    assert_eq!((market(&keeper, id), market(&bob, id)), (left, left));
    // And puts some back
    let back =
        pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_pool_move(id, 1_000 * COIN as i64, 0, None, feerate)).await;
    let fuller = Market { coins: left.coins + 1_000 * COIN, ..left };
    assert_eq!(back.market, Some(MarketMove::Keeper(fuller)));
    // The fees that stayed owed through both moves are paid out like any
    bob.sync(&client).await.unwrap();
    let paid = pay(&client, &blank_address, &mut bob, |bob| bob.plan_payout(id, None, feerate)).await;
    let Some(MarketMove::Payout(owed)) = paid.market else { panic!("a payout") };
    assert_eq!((owed.platform, owed.next), (pool.fees, Market { tokens: 0, fees: 0, ..fuller }));
    keeper.sync(&client).await.unwrap();

    // Whoever launched a token into its market is no keeper: the coins in it are the buyers'
    let terms = Terms { coins: 5 * COIN, virtual_coins: 45 * COIN, ..Terms::standard(0) };
    let gem = pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_market_launch("Gem", "GEM", &terms, feerate)).await;
    assert!(matches!(keeper.plan_pool_move(gem.token, -(COIN as i64), 0, None, feerate), Err(Error::NoKeeper)));

    // A wallet that reads the chain from its first block finds the token and the same market
    let last = market(&keeper, id);
    let mut carol = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    carol.sync(&client).await.unwrap();
    assert_eq!(carol.market(id).map(|at| at.2), Some(last));
    assert_eq!(carol.token(id), Some(&launch.descriptor));
}

/// A trade straight out of the private balance is the one transaction of the trade, and what it
/// brings goes into the private balance in that transaction: private tokens sold into the market
/// for private coins, and private coins paying a buy whose tokens go into the private side, with
/// no address of the wallet's in it. Each of its two proofs is of its own side alone, so one made
/// before the market moved goes into the trade as the market is after, the trade bringing what
/// was proven. And a second trade worked out before the first is in a block spends the market and
/// the reserve the first one makes.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn trades_out_of_the_private_balance_through_a_node() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);
    const TOKEN: u64 = 1_000_000;

    let mut keeper = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let mut carol = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &keeper.public_address(), 10).await;
    mine(&client, &[], &bob.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    keeper.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let tokens = |wallet: &Wallet, id: Hash| {
        wallet.token_balances().into_iter().find(|balance| balance.id == id).map_or((0, 0), |balance| (balance.public, balance.private))
    };
    let reserves = |wallet: &Wallet, id: Hash| -> (u64, usize) {
        let reserves = wallet.state.tokens.holdings.values().filter(|holding| holding.state.is_reserve_of(id));
        reserves.fold((0, 0), |(total, count), holding| (total + holding.amount(), count + 1))
    };
    let last = |step: Result<TokenStep, Error>| match step? {
        TokenStep::Last(plan) => Ok(plan),
        _ => panic!("the trade itself, with nothing before it"),
    };
    // Whether a trade that brings `taking` where the market gives `most` takes a proof made for
    // `taking`: the market gives no more than 1% over it
    let within = |taking: Option<u64>, most: Option<u64>| matches!((taking, most), (Some(taking), Some(most)) if taking < most && (most - taking) * 100 <= most);

    // Dollars: a token with its market beside its supply. The keeper hands Bob 50, and Bob makes
    // 40 of them private.
    let (supply, start) = (1_000_000_000 * TOKEN, 100 * TOKEN);
    let pool_coins = coins(&keeper) / 2 / COIN * COIN;
    let launch = pay(&client, &blank_address, &mut keeper, |keeper| {
        keeper.plan_pool_launch("USD Coin", "USDC", 6, supply, pool_coins, start, feerate)
    })
    .await;
    let id = launch.token;
    let to_bob = Destination::Public(bob.public_address());
    pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_token(id, Source::Public, to_bob.clone(), 50 * TOKEN, feerate))
        .await;
    bob.sync(&client).await.unwrap();
    pay(&client, &blank_address, &mut bob, |bob| {
        bob.plan_token(id, Source::Public, bob.own_destination(Source::Public), 40 * TOKEN, feerate)
    })
    .await;
    assert_eq!((tokens(&bob, id), reserves(&bob, id)), ((10 * TOKEN, 40 * TOKEN), (40 * TOKEN, 1)));

    // What the public side holds is sold out of it as ever: no proof
    let public = last(bob.next_trade_step(id, false, 5 * TOKEN, None, feerate)).unwrap();
    assert!(!public.is_proven() && public.source == Source::Public);
    assert_eq!(public.brings_privately(), None);

    // More than it holds, and the private side holds all of it: sold straight out of there, and
    // what it sells for goes into the private balance. The price says one transaction, and that
    // the private balance pays the tokens.
    let forecast = bob.forecast_trade(id, false, 30 * TOKEN, None, feerate).unwrap();
    assert_eq!(forecast.transactions, 1);
    assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: 30 * TOKEN, coins: false }));
    let pool = market(&bob, id);
    let (public_coins, private_coins) = (bob.balance().public, bob.balance().private);
    let sold = pay(&client, &blank_address, &mut bob, |bob| last(bob.next_trade_step(id, false, 30 * TOKEN, None, feerate))).await;
    assert!(sold.is_proven() && sold.source == Source::Private && sold.first.is_none());
    assert_eq!((forecast.fee, forecast.under), (sold.fee, 0));
    let Some(MarketMove::Sell(trade)) = sold.market else { panic!("a sale of tokens") };
    assert_eq!(trade, pool.sell(30 * TOKEN).unwrap());
    // (`pay` has checked the coins: what the sale brought, less the fee, and nothing else.) They
    // are in his private balance; his public one is as it was.
    assert_eq!(sold.coins, -(trade.coins as i64));
    assert_eq!(sold.brings_privately(), Some(trade.coins - sold.fee));
    assert_eq!((bob.balance().public, bob.balance().private), (public_coins, private_coins + trade.coins - sold.fee));
    assert_eq!((tokens(&bob, id), reserves(&bob, id), market(&bob, id)), ((10 * TOKEN, 10 * TOKEN), (10 * TOKEN, 1), trade.next));
    // His list says a trade: tokens out of the private balance, coins in
    let line = bob.state.tokens.activity.last().unwrap();
    assert_eq!((line.public, line.private), (0, -((30 * TOKEN) as i64)));
    keeper.sync(&client).await.unwrap();
    assert_eq!((market(&keeper, id), reserves(&keeper, id)), (trade.next, (10 * TOKEN, 1)));

    // Both proofs are made as soon as the amount is known. The keeper buys meanwhile, and the
    // market moves: the tokens fetch a little more, and the sale is worked out again on the
    // market as it is to bring what was proven. Both proofs go into it as they were made.
    let early = bob.plan_sell_private(id, 5 * TOKEN, None, None, feerate).unwrap();
    let proven = bob.prepare_tokens(&early).unwrap().expect("a sale out of private notes has a tokens bundle").prove().unwrap();
    let coins_proven = bob.prepare_coins(&early).unwrap().expect("what it sells for goes into the private coins").prove().unwrap();
    assert!(bob.prepare_tokens(&public).unwrap().is_none() && bob.prepare_coins(&public).unwrap().is_none(), "a sale out of the public side has none");
    let nudge = market(&keeper, id).coins / 400;
    pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_buy(id, nudge, None, feerate)).await;
    bob.sync(&client).await.unwrap();
    let taking = early.taken_by(id, false, 5 * TOKEN);
    let most = bob.plan_sell_private(id, 5 * TOKEN, None, None, feerate).unwrap();
    assert!(within(taking, most.brings_privately()), "{taking:?} of {:?}", most.brings_privately());
    let late = bob.plan_sell_private(id, 5 * TOKEN, None, taking, feerate).unwrap();
    assert_eq!(late.brings_privately(), taking);
    assert!(!early.same_as(&late) && early.same_tokens_as(&late) && proven.fits(&late));
    assert!(early.same_coins_as(&late) && coins_proven.fits(&late));
    // The one worked out on the market as it was is refused: that market is spent
    let stale = bob.prepare_token_with(&early, Some(&coins_proven), Some(&proven)).unwrap().seal(None).unwrap();
    assert!(client.submit_transaction((&stale).into(), false).await.is_err());
    let before = coins(&bob);
    let transaction = bob.prepare_token_with(&late, Some(&coins_proven), Some(&proven)).unwrap().seal(None).unwrap();
    // One note holds the sale, and what is left of it comes back in the same action; the coins
    // are one note: one action of each
    assert_eq!(declared_actions(&transaction), 2);
    client.submit_transaction((&transaction).into(), false).await.unwrap();
    bob.reserve_token(&late);
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    assert!(bob.has_landed_token(&late));
    let Some(MarketMove::Sell(second)) = late.market else { panic!("a sale of tokens") };
    assert_eq!(coins(&bob), before + second.coins - late.fee);
    assert_eq!(second.coins - late.fee, taking.unwrap());
    assert_eq!((tokens(&bob, id), reserves(&bob, id), market(&bob, id)), ((10 * TOKEN, 5 * TOKEN), (5 * TOKEN, 1), second.next));
    // One proven for another amount is not this sale's, and is left out: the sale proves its own
    let other = bob.plan_sell_private(id, 2 * TOKEN, None, None, feerate).unwrap();
    assert!(!proven.fits(&other) && !late.same_tokens_as(&other));

    // More than the private side holds alone goes by the steps it went by before: what the
    // public side lacks is made public first
    assert_eq!(tokens(&bob, id), (10 * TOKEN, 5 * TOKEN));
    assert!(matches!(bob.plan_sell_private(id, 12 * TOKEN, None, None, feerate), Err(Error::NotEnoughToken { .. })));
    let step = bob.next_trade_step(id, false, 12 * TOKEN, None, feerate).unwrap();
    assert!(matches!(&step, TokenStep::Gather(plan) | TokenStep::Public(plan) if plan.market.is_none()), "made public first");

    // Carol has private coins and nothing else, in two payments. Her buy is paid straight out of
    // them, and what it buys goes into her private balance: one transaction, where bringing the
    // coins to her address first was two, and left what she bought there.
    let offer = trade.coins / 10;
    let to_carol = bob.parse_destination(&carol.private_address()).unwrap();
    for _ in 0..2 {
        let paid = bob.plan(Source::Public, to_carol.clone(), 3 * offer, feerate).unwrap();
        bob.send(&client, &paid).await.unwrap();
        confirm(&client, &blank_address, &mut [&mut bob]).await;
    }
    for _ in 0..20 {
        confirm(&client, &blank_address, &mut [&mut bob, &mut carol]).await;
        if carol.balance().private_spendable == 6 * offer {
            break;
        }
    }
    assert_eq!((carol.balance().public, carol.balance().private_spendable, tokens(&carol, id)), (0, 6 * offer, (0, 0)));
    let pool = market(&carol, id);
    let forecast = carol.forecast_trade(id, true, offer, None, feerate).unwrap();
    let buy = last(carol.next_trade_step(id, true, offer, None, feerate)).unwrap();
    assert!(buy.is_proven() && buy.first.is_none());
    let Some(MarketMove::Buy(bought)) = buy.market else { panic!("a buy of tokens") };
    assert_eq!(bought, pool.buy(offer).unwrap());
    // Bob's reserve answers for what she buys: no coin goes under anything
    assert_eq!((forecast.transactions, forecast.fee, forecast.under), (1, buy.fee, 0));
    assert_eq!(forecast.brings, Some(Brought { from: Source::Private, amount: bought.coins, coins: true }));
    assert_eq!((buy.brings_privately(), buy.coins), (Some(bought.tokens), bought.coins as i64));
    // One note pays it and one note is what she buys: one action of each
    assert_eq!(declared_actions(&carol.build_token(&buy).unwrap()), 2);
    carol.send_token(&client, &buy).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut carol]).await;
    assert!(carol.has_landed_token(&buy));
    // What she bought is in her private balance, and the reserve holds it. Her private coins paid
    // the trade and the fee, and nothing of hers is public.
    assert_eq!((tokens(&carol, id), market(&carol, id), reserves(&carol, id)), ((0, bought.tokens), bought.next, (5 * TOKEN + bought.tokens, 1)));
    assert_eq!((carol.balance().public, carol.balance().private), (0, 6 * offer - bought.coins - buy.fee));

    // Her next buy is proven while she reads its price. The keeper sells meanwhile: the market
    // gives a little more for her coins, and the buy takes what was proven, so both proofs go
    // into it as they were made.
    let early = last(carol.next_trade_step(id, true, offer, None, feerate)).unwrap();
    let coins_proven = carol.prepare_coins(&early).unwrap().expect("private coins pay it").prove().unwrap();
    let tokens_proven = carol.prepare_tokens(&early).unwrap().expect("its tokens go into the private side").prove().unwrap();
    keeper.sync(&client).await.unwrap();
    let nudge = market(&keeper, id).trading() / 400;
    pay(&client, &blank_address, &mut keeper, |keeper| keeper.plan_sell(id, nudge, None, feerate)).await;
    carol.sync(&client).await.unwrap();
    let taking = early.taken_by(id, true, offer);
    let most = last(carol.next_trade_step(id, true, offer, None, feerate)).unwrap();
    assert!(within(taking, most.brings_privately()), "{taking:?} of {:?}", most.brings_privately());
    let late = last(carol.next_trade_step_taking(id, true, offer, None, taking, feerate)).unwrap();
    assert_eq!(late.brings_privately(), taking);
    assert!(!early.same_as(&late) && late.same_coins_as(&early) && late.same_tokens_as(&early));
    assert!(coins_proven.fits(&late) && tokens_proven.fits(&late));
    let transaction = carol.prepare_token_with(&late, Some(&coins_proven), Some(&tokens_proven)).unwrap().seal(None).unwrap();
    client.submit_transaction((&transaction).into(), false).await.unwrap();
    carol.reserve_token(&late);
    confirm(&client, &blank_address, &mut [&mut carol]).await;
    assert!(carol.has_landed_token(&late));
    let Some(MarketMove::Buy(second)) = late.market else { panic!("a buy of tokens") };
    assert_eq!((second.tokens, second.coins), (taking.unwrap(), offer));
    let held = bought.tokens + second.tokens;
    assert_eq!((tokens(&carol, id), market(&carol, id)), ((0, held), second.next));

    // Two more of her buys back to back, the second worked out before the first is in a block: it
    // spends the market and the reserve the first one makes, which the wallet reads off the node
    // with the market. On what it has read of the chain alone it would open a reserve of its own,
    // on a coin of hers that stays there.
    let at = carol.follow_market(&client, id).await.unwrap();
    let one = last(carol.next_trade_step(id, true, offer, at.as_ref(), feerate)).unwrap();
    carol.send_token(&client, &one).await.unwrap();
    let Some(MarketMove::Buy(first)) = one.market else { panic!("a buy of tokens") };
    let at = carol.follow_market(&client, id).await.unwrap();
    assert_eq!(at.as_ref().map(|at| at.2), Some(first.next), "the market as the first one leaves it");
    assert_eq!(carol.forecast_trade(id, true, offer, at.as_ref(), feerate).unwrap().under, 0, "no reserve of its own");
    let two = last(carol.next_trade_step(id, true, offer, at.as_ref(), feerate)).unwrap();
    let Some(MarketMove::Buy(then)) = two.market else { panic!("a buy of tokens") };
    assert_eq!((two.coins, then), (then.coins as i64, first.next.buy(offer).unwrap()));
    carol.send_token(&client, &two).await.unwrap();
    // The first gets into the next block, and the second into the one after: it waits for the
    // first to be on the chain
    confirm(&client, &blank_address, &mut [&mut carol]).await;
    assert!(carol.has_landed_token(&one));
    confirm(&client, &blank_address, &mut [&mut carol]).await;
    assert!(carol.has_landed_token(&two));
    let held = held + first.tokens + then.tokens;
    assert_eq!((tokens(&carol, id), market(&carol, id), reserves(&carol, id)), ((0, held), then.next, (5 * TOKEN + held, 1)));

    // All she bought she sells straight out of her private balance, and the coins go into it
    let private = carol.balance().private;
    let back = pay(&client, &blank_address, &mut carol, |carol| last(carol.next_trade_step(id, false, held, None, feerate))).await;
    assert!(back.is_proven() && back.brings_privately().is_some());
    let Some(MarketMove::Sell(sale)) = back.market else { panic!("a sale of tokens") };
    assert_eq!((tokens(&carol, id), carol.balance().public, carol.balance().private), ((0, 0), 0, private + sale.coins - back.fee));

    // A buy the public coins pay is paid by them, as ever
    let public = last(bob.next_trade_step(id, true, offer, None, feerate)).unwrap();
    assert!(!public.is_proven());
    assert_eq!(public.brings_privately(), None);
}
