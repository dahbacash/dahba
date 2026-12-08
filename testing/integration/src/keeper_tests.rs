//! The keeper of a token launched beside its supply, against a real node: it hands the token
//! out once for a reference however often it is asked and wherever it stops in between, lists
//! what comes back with a note, and has the market's fees paid out. Run with `--release`:
//! `cargo test -p kaspa-testing-integration --release keeper_through_a_node`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
    wallet_token_tests::{coins, confirm, pay},
};
use dahba_keeper::{Ask, Keeper, Part, Refusal, Step, read_back};
use dahba_wallet::{Source, State, TokenStep, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;

const COIN: u64 = SOMPI_PER_KASPA;
const TOKEN: u64 = 1_000_000;

/// What a wallet holds of a token in public
fn held(wallet: &Wallet, id: Hash) -> u64 {
    wallet.token_balances().into_iter().find(|balance| balance.id == id).map_or(0, |balance| balance.public)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn keeper_through_a_node() {
    kaspa_core::log::try_init_logger("INFO");
    let mut kaspad = Daemon::new_random_with_args(args(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);
    let dir = tempfile::tempdir().unwrap();

    // The keeper's wallet launches the token, as the keeper's own command does
    let phrase = new_phrase(24).unwrap();
    let mut launcher = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &launcher.public_address(), 10).await;
    mine(&client, &[], &bob.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    launcher.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let (supply, start) = (1_000_000_000 * TOKEN, 100 * TOKEN);
    let pool_coins = coins(&launcher) / 2 / COIN * COIN;
    let launch = pay(&client, &blank_address, &mut launcher, |launcher| {
        launcher.plan_pool_launch("USD Coin", "USDC", 6, supply, pool_coins, start, feerate)
    })
    .await;
    let id = launch.token;
    drop(launcher);

    let open = || Keeper::open(&phrase, NetworkType::Simnet, id, 1_000 * TOKEN, dir.path()).unwrap();
    let block = || mine(&client, &[], &blank_address, 2);
    let mut keeper = open();
    assert!(keeper.settle(&client, 1).await.unwrap());
    assert_eq!((keeper.held(), keeper.out()), (supply, Some(0)));

    // Dollars came in elsewhere: 50 of the token to Bob, and 5 coins for his first network fees.
    // What is asked that makes no sense is refused before anything is written down.
    let bobs = bob.public_address().to_string();
    let ask = Ask {
        reference: "solana:4sGjMW1sUnHzSxGspuhpqLDx6wiyjNtZ:0".into(),
        address: bobs.clone(),
        amount: 50 * TOKEN,
        coins: 5 * COIN,
    };
    assert!(matches!(keeper.hand_out(&client, &(Ask { amount: 0, ..ask.clone() }), 2).await, Err(Refusal::Bad(_))));
    assert!(matches!(keeper.hand_out(&client, &(Ask { amount: 1_001 * TOKEN, ..ask.clone() }), 2).await, Err(Refusal::TooMuch)));
    assert!(matches!(
        keeper.hand_out(&client, &(Ask { address: "dahba:nobody".into(), ..ask.clone() }), 2).await,
        Err(Refusal::Bad(_))
    ));
    assert!(matches!(keeper.hand_out(&client, &(Ask { reference: String::new(), ..ask.clone() }), 2).await, Err(Refusal::Bad(_))));
    let own = keeper.wallet.public_address().to_string();
    assert!(matches!(keeper.hand_out(&client, &(Ask { address: own, ..ask.clone() }), 2).await, Err(Refusal::Bad(_))));
    assert!(keeper.book.handed.is_empty() && keeper.book.in_flight.is_none());
    // Which addresses the token can be handed to, as whoever takes dollars in asks first
    assert_eq!(keeper.address(&format!("  {bobs} ")), Some(bobs.clone()));
    assert_eq!(keeper.address(&keeper.wallet.public_address().to_string()), None);
    assert_eq!(keeper.address("7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU"), None);

    // The token first. Asked again before a block has it: the same transaction is on its way,
    // and no other is sent.
    assert_eq!(keeper.hand_out(&client, &ask, 3).await.unwrap(), Step::Wait);
    let first = keeper.book.in_flight.clone().expect("a transaction on its way");
    assert_eq!((first.part, first.taken, first.reference.as_deref()), (Part::Token, true, Some(ask.reference.as_str())));
    assert_eq!(read_back(&first.transaction).expect("the transaction as it was written down").id().to_string(), first.id);
    assert_eq!(keeper.hand_out(&client, &ask, 4).await.unwrap(), Step::Wait);
    assert_eq!(keeper.book.in_flight.as_ref().map(|flight| flight.id.clone()), Some(first.id.clone()));
    // The same reference with another amount or address is another question, and refused
    assert!(matches!(keeper.hand_out(&client, &Ask { amount: 51 * TOKEN, ..ask.clone() }, 4).await, Err(Refusal::Conflict)));
    assert!(matches!(keeper.hand_out(&client, &Ask { coins: 0, ..ask.clone() }, 4).await, Err(Refusal::Conflict)));
    // And another reference waits its turn: one transaction at a time
    let second = Ask { reference: "base:0x9f2c:17".into(), address: bobs.clone(), amount: 20 * TOKEN, coins: 0 };
    assert_eq!(keeper.hand_out(&client, &second, 4).await.unwrap(), Step::Wait);
    assert_eq!(keeper.book.in_flight.as_ref().map(|flight| flight.id.clone()), Some(first.id.clone()));

    // A block has it: the coins go next, then it is done
    block().await;
    assert_eq!(keeper.hand_out(&client, &ask, 5).await.unwrap(), Step::Wait);
    let coins_sent = keeper.book.in_flight.clone().expect("the coins on their way");
    assert_eq!(coins_sent.part, Part::Coins);
    assert_eq!(keeper.book.handed[&ask.reference].token_tx, Some(first.id.clone()));
    block().await;
    let Step::Done(done) = keeper.hand_out(&client, &ask, 6).await.unwrap() else { panic!("done") };
    assert_eq!((done.token_tx, done.coins_tx), (Some(first.id.clone()), Some(coins_sent.id.clone())));
    let before = coins(&bob);
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&bob, id), coins(&bob)), (50 * TOKEN, before + 5 * COIN));
    // Asked once more, a day later: the same answer, and nothing is sent
    assert!(matches!(keeper.hand_out(&client, &ask, 90_000).await.unwrap(), Step::Done(_)));
    assert!(keeper.book.in_flight.is_none());

    // The keeper stops right after it sent the second one, and starts again from its folder:
    // the transaction it wrote down is the one it goes on with
    assert_eq!(keeper.hand_out(&client, &second, 90_001).await.unwrap(), Step::Wait);
    let sent = keeper.book.in_flight.clone().expect("the second on its way");
    drop(keeper);
    let mut keeper = open();
    assert_eq!(keeper.book.in_flight.as_ref().map(|flight| flight.id.clone()), Some(sent.id.clone()));
    // As if the node had never taken it: it is handed the same one again, and says it has it
    keeper.book.in_flight.as_mut().unwrap().taken = false;
    assert_eq!(keeper.hand_out(&client, &second, 90_002).await.unwrap(), Step::Wait);
    assert_eq!(keeper.book.in_flight.as_ref().map(|flight| flight.id.clone()), Some(sent.id.clone()));
    block().await;
    let Step::Done(done) = keeper.hand_out(&client, &second, 90_003).await.unwrap() else { panic!("done") };
    assert_eq!((done.token_tx, done.coins_tx), (Some(sent.id.clone()), None));
    bob.sync(&client).await.unwrap();
    assert_eq!(held(&bob, id), 70 * TOKEN);
    assert_eq!((keeper.held(), keeper.out()), (supply - 70 * TOKEN, Some(70 * TOKEN)));

    // Bob takes dollars out: 30 of the token back to the keeper, with where they go. The keeper
    // lists it until it is told the dollars were paid, and a keeper that starts again still knows.
    let to_keeper = keeper.wallet.public_address();
    let note = b"solana:7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU";
    let out =
        pay(&client, &blank_address, &mut bob, |bob| bob.plan_token_noted(id, to_keeper.clone(), 30 * TOKEN, note, feerate)).await;
    assert!(keeper.requests().is_empty());
    assert!(keeper.settle(&client, 90_004).await.unwrap());
    let requests = keeper.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!((requests[0].amount, requests[0].note.as_bytes()), (30 * TOKEN, &note[..]));
    assert_eq!(out.note(), note);
    assert_eq!(keeper.out(), Some(40 * TOKEN));
    block().await;
    keeper.settle(&client, 90_005).await.unwrap();
    assert!(keeper.requests()[0].blocks_since > requests[0].blocks_since);
    drop(keeper);
    let mut keeper = open();
    assert_eq!(keeper.requests().len(), 1);
    let request = keeper.requests()[0].id.clone();
    assert!(keeper.dealt_with(&request) && !keeper.dealt_with(&request) && !keeper.dealt_with("not a transaction"));
    drop(keeper);
    let mut keeper = open();
    assert!(keeper.requests().is_empty());

    // Bob trades in the market: its fees are owed in the token. The keeper has them paid out.
    assert_eq!(keeper.pay_fees(&client, 1, 90_006).await.unwrap(), None);
    // (His 40 are two pieces of 20, and a trade spends one piece: a wallet joins them first.)
    assert!(matches!(bob.plan_sell(id, 30 * TOKEN, None, feerate), Err(dahba_wallet::Error::TokenInPieces { .. })));
    let trade = pay(&client, &blank_address, &mut bob, |bob| bob.plan_sell(id, 15 * TOKEN, None, feerate)).await;
    assert!(trade.coins < 0);
    // Less than it is worth sending for: left owed
    assert_eq!(keeper.pay_fees(&client, TOKEN, 90_007).await.unwrap(), None);
    assert_eq!(keeper.pay_fees(&client, 1, 90_008).await.unwrap(), Some(148_515));
    assert_eq!(keeper.book.in_flight.as_ref().map(|flight| flight.part), Some(Part::Fees));
    // While it is on its way nothing else goes, a second payout neither
    assert_eq!(keeper.pay_fees(&client, 1, 90_009).await.unwrap(), None);
    block().await;
    assert!(keeper.settle(&client, 90_010).await.unwrap());
    assert_eq!(keeper.book.fees_paid_at, 90_010);
    assert_eq!(keeper.wallet.market(id).map(|at| (at.2.fees, at.2.tokens)), Some((0, 15 * TOKEN - 148_515)));
    assert_eq!(keeper.pay_fees(&client, 1, 90_011).await.unwrap(), None);
    // The market's moves, for its chart: Bob's trade, with the block's time, then the payout.
    // Taken once, they are forgotten.
    let moves = keeper.steps(10);
    assert_eq!(moves.len(), 2);
    let (traded, paid_out) = (&moves[0], &moves[1]);
    assert_eq!((traded.tokens_before.as_str(), traded.fees_before.as_str()), ("0", "0"));
    assert_eq!((traded.tokens_after.clone(), traded.fees_after.as_str()), ((15 * TOKEN - 148_515).to_string(), "148515"));
    assert_eq!(traded.coins_before, pool_coins.to_string());
    assert_eq!(traded.coins_after.parse::<u64>().unwrap(), pool_coins - trade.coins.unsigned_abs());
    assert!(traded.time > 1_600_000_000_000 && paid_out.time >= traded.time && paid_out.daa_score > traded.daa_score);
    assert_eq!((paid_out.tokens_after.clone(), paid_out.fees_after.as_str()), (traded.tokens_after.clone(), "0"));
    assert_eq!(paid_out.coins_after, traded.coins_after);
    assert_eq!((keeper.steps(1).len(), keeper.steps_taken("nothing"), keeper.steps_taken(&traded.id)), (1, 0, 1));
    assert_eq!(keeper.steps(10), vec![paid_out.clone()]);
    drop(keeper);
    let mut keeper = open();
    assert_eq!((keeper.steps(10).len(), keeper.steps_taken(&paid_out.id), keeper.steps(10).len()), (1, 1, 0));
    // All of the token that is not the keeper's: Bob's 25, the market's, and the platform's fees
    assert_eq!(keeper.out(), Some(40 * TOKEN));

    // Bob's 25 are two pieces, 20 and 5, and he sees one balance. A payment spends two pieces of
    // an address, so it needs nothing first; a trade spends one, so the two are brought together.
    bob.sync(&client).await.unwrap();
    assert_eq!(held(&bob, id), 25 * TOKEN);
    assert!(matches!(bob.plan_sell(id, 25 * TOKEN, None, feerate), Err(dahba_wallet::Error::TokenInPieces { .. })));
    assert!(bob.plan_token_gather(id, 25 * TOKEN, 2, feerate).unwrap().is_none());
    assert!(bob.plan_token_gather(id, 20 * TOKEN, 1, feerate).unwrap().is_none());
    assert!(matches!(bob.plan_token_gather(id, 26 * TOKEN, 1, feerate), Err(dahba_wallet::Error::NotEnoughToken { .. })));
    let pieces =
        |bob: &Wallet| bob.state.tokens.holdings.values().filter(|holding| holding.token == id && holding.path.is_some()).count();
    assert_eq!(pieces(&bob), 2);
    // What a wallet's screens do at one press: they ask what all of it comes to, and send what is
    // next, each once the one before it is in a block, until that is the trade itself
    let forecast = bob.forecast_trade(id, false, 25 * TOKEN, None, feerate).unwrap();
    assert_eq!((forecast.transactions, forecast.under), (2, -2 * dahba_wallet::CARRY as i64));
    let before = coins(&bob);
    let (mut sent, mut fees) = (0, 0);
    let all = loop {
        sent += 1;
        match bob.next_trade_step(id, false, 25 * TOKEN, None, feerate).unwrap() {
            TokenStep::Coins(_) => panic!("Bob has coins at the address of his tokens"),
            TokenStep::Gather(joined) => {
                bob.send_token(&client, &joined).await.unwrap();
                confirm(&client, &blank_address, &mut [&mut bob]).await;
                assert_eq!(joined.coins, -(dahba_wallet::CARRY as i64));
                assert_eq!((held(&bob, id), pieces(&bob)), (25 * TOKEN, 1));
                assert!(bob.plan_token_gather(id, 25 * TOKEN, 1, feerate).unwrap().is_none());
                fees += joined.fee;
            }
            // And now all of it trades at once
            TokenStep::Last(sale) => {
                bob.send_token(&client, &sale).await.unwrap();
                confirm(&client, &blank_address, &mut [&mut bob]).await;
                fees += sale.fee;
                break sale;
            }
        }
    };
    assert_eq!(sent, forecast.transactions);
    assert!(all.coins < 0);
    assert_eq!(held(&bob, id), 0);
    // He got what the forecast said: the coins of the sale, and the coin from under each piece
    let trade = forecast.trade.unwrap();
    assert_eq!(coins(&bob) as i64, before as i64 + trade.coins as i64 - forecast.under - fees as i64);
    assert!(fees <= forecast.fee, "the forecast's fees are what it takes at most: {fees} of {}", forecast.fee);

    // The other way, from his private balance: his public coins move there first, so that the
    // tokens' address has none. One press again: the coins come, then the buy.
    let all_public = bob.balance().public_spendable;
    let fee_of_moving = COIN;
    let moved = bob.plan(Source::Public, bob.own_destination(Source::Public), all_public - fee_of_moving, feerate).unwrap();
    bob.send(&client, &moved).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    let forecast = bob.forecast_trade(id, true, 10 * COIN, None, feerate).unwrap();
    assert_eq!((forecast.transactions, forecast.under), (2, dahba_wallet::CARRY as i64));
    let mut steps = vec![];
    let bought = loop {
        match bob.next_trade_step(id, true, 10 * COIN, None, feerate).unwrap() {
            TokenStep::Coins(first) => {
                steps.push("coins");
                assert!(steps.len() == 1, "one payment of coins is enough");
                bob.send(&client, &first).await.unwrap();
                confirm(&client, &blank_address, &mut [&mut bob]).await;
                assert!(bob.has_landed(&first));
            }
            TokenStep::Gather(_) => panic!("a buy brings nothing together"),
            TokenStep::Last(buy) => {
                steps.push("trade");
                bob.send_token(&client, &buy).await.unwrap();
                confirm(&client, &blank_address, &mut [&mut bob]).await;
                break buy;
            }
        }
    };
    assert_eq!(steps, ["coins", "trade"]);
    assert_eq!(held(&bob, id), bought.amount);
    assert_eq!(Some(bought.amount), forecast.trade.map(|trade| trade.tokens));

    // Dollars paid on with a note, as a wallet sends them to be paid out elsewhere
    let to = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap().public_address();
    let half = bought.amount / 2;
    let forecast = bob.forecast_token_payment(id, &to, half, b"solana:So11111111111111111111111111111111111111112", feerate).unwrap();
    assert_eq!((forecast.transactions, forecast.under), (1, dahba_wallet::CARRY as i64));
    let TokenStep::Last(payment) =
        bob.next_token_payment_step(id, &to, half, b"solana:So11111111111111111111111111111111111111112", feerate).unwrap()
    else {
        panic!("one piece pays it")
    };
    assert_eq!((payment.fee, payment.coins), (forecast.fee, forecast.under));
    bob.send_token(&client, &payment).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    assert_eq!(held(&bob, id), bought.amount - half);
    assert!(matches!(bob.next_token_payment_step(id, &to, 1, &[b'x'; 200], feerate), Err(dahba_wallet::Error::BadNote)));
}
