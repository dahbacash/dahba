//! A token's market against a real node: a launch into a market with the creator's first buy on its
//! heels, buys and sales from two wallets, two trades built on the same market, and the fees paid
//! out. Run with `--release`:
//! `cargo test -p kaspa-testing-integration --release market_through_a_node`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
    wallet_token_tests::{coins, confirm, pay},
};
use dahba_wallet::{CARRY, Error, Market, MarketMove, State, Terms, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;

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
