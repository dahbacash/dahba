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
use dahba_wallet::{Destination, Kind, Source, State, TokenFrom, TokenPlan, TokenStep, Wallet, new_phrase};
use kaspa_grpc_client::GrpcClient;
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{constants::SOMPI_PER_KASPA, network::NetworkType, shielded::declared_actions};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;

const COIN: u64 = SOMPI_PER_KASPA;
const TOKEN: u64 = 1_000_000;

/// What a wallet holds of a token in public
fn held(wallet: &Wallet, id: Hash) -> u64 {
    wallet.token_balances().into_iter().find(|balance| balance.id == id).map_or(0, |balance| balance.public)
}

/// What a wallet holds of a token in private
fn held_privately(wallet: &Wallet, id: Hash) -> u64 {
    wallet.token_balances().into_iter().find(|balance| balance.id == id).map_or(0, |balance| balance.private)
}

/// What a wallet's screens do at one press: they send what is next, each once the one before it
/// is in a block, until that is the trade or the payment itself. Answers which steps went out,
/// their fees together, and the last one.
async fn press(
    client: &GrpcClient,
    blank_address: &Address,
    wallet: &mut Wallet,
    next: impl Fn(&Wallet, bool) -> TokenStep,
) -> (Vec<&'static str>, u64, TokenPlan) {
    let (mut steps, mut fees) = (vec![], 0u64);
    // Whether what a payment out of the private part pays was made public for it
    let mut made_public = false;
    loop {
        assert!(steps.len() < 12, "the way to a payment ends: {steps:?}");
        match next(wallet, made_public) {
            TokenStep::Public(made) => {
                steps.push("public");
                fees += made.fee;
                wallet.send_token(client, &made).await.unwrap();
                confirm(client, blank_address, &mut [wallet]).await;
                assert!(wallet.has_landed_token(&made));
                made_public = true;
            }
            TokenStep::Coins(first) => {
                steps.push("coins");
                fees += first.fee;
                wallet.send(client, &first).await.unwrap();
                confirm(client, blank_address, &mut [wallet]).await;
                assert!(wallet.has_landed(&first));
            }
            TokenStep::Gather(before) => {
                steps.push("before");
                fees += before.fee;
                wallet.send_token(client, &before).await.unwrap();
                confirm(client, blank_address, &mut [wallet]).await;
                assert!(wallet.has_landed_token(&before));
            }
            TokenStep::Last(last) => {
                steps.push("last");
                fees += last.fee;
                wallet.send_token(client, &last).await.unwrap();
                confirm(client, blank_address, &mut [wallet]).await;
                assert!(wallet.has_landed_token(&last));
                return (steps, fees, last);
            }
        }
    }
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
    let bobs_phrase = new_phrase(24).unwrap();
    let mut bob = Wallet::new(&bobs_phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut carol = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    mine(&client, &[], &launcher.public_address(), 10).await;
    mine(&client, &[], &bob.public_address(), 10).await;
    mine(&client, &[], &carol.public_address(), 3).await;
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
    // What it had not written down yet it reads off the chain again, as it does at each start
    keeper.settle(&client, 90_005).await.unwrap();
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
            TokenStep::Public(_) => panic!("a sale makes public what it lacks as a step like any other"),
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
    // tokens' address has none. The private coins pay the buy straight, in the one transaction
    // that is the buy, and what it buys goes into his private balance: the coins coming to that
    // address first was a transaction more, a block to wait for, and left what he bought there.
    // The token has no private side yet: the buy opens its first reserve, on a coin that stays
    // under it.
    let all_public = bob.balance().public_spendable;
    let fee_of_moving = COIN;
    let moved = bob.plan(Source::Public, bob.own_destination(Source::Public), all_public - fee_of_moving, feerate).unwrap();
    bob.send(&client, &moved).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    let forecast = bob.forecast_trade(id, true, 10 * COIN, None, feerate).unwrap();
    assert_eq!((forecast.transactions, forecast.under), (1, dahba_wallet::CARRY as i64));
    let before = coins(&bob);
    let (steps, fees, bought) =
        press(&client, &blank_address, &mut bob, |bob, _| bob.next_trade_step(id, true, 10 * COIN, None, feerate).unwrap()).await;
    assert_eq!(steps, ["last"]);
    assert!(bought.is_proven() && bought.brings_privately() == Some(bought.amount), "paid by private coins, and what is bought is private");
    assert_eq!(fees, forecast.fee);
    // He paid what the forecast said: the coins of the buy, the fee, and the coin that opens the
    // token's private side
    let trade = forecast.trade.unwrap();
    assert_eq!(coins(&bob) as i64, before as i64 - trade.coins as i64 - forecast.under - fees as i64);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, bought.amount));
    assert_eq!(Some(bought.amount), forecast.trade.map(|trade| trade.tokens));
    // He makes them public, to pay them on from there
    let own_public = bob.own_token_destination(id, Source::Private);
    let (steps, _, _) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Private, &own_public, bought.amount, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps, ["last"]);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (bought.amount, 0));

    // Dollars paid on with a note, as a wallet sends them to be paid out elsewhere: one piece pays
    // it, with the coins it takes brought to its address first where they are not there
    let to = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap().public_address();
    let half = bought.amount / 2;
    let to = Destination::Public(to);
    let forecast =
        bob.forecast_token_payment(id, TokenFrom::Either, &to, half, b"solana:So11111111111111111111111111111111111111112", feerate).unwrap();
    assert_eq!(forecast.under, dahba_wallet::CARRY as i64);
    let (steps, fees, payment) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Either, &to, half, b"solana:So11111111111111111111111111111111111111112", feerate)
            .unwrap()
    })
    .await;
    assert_eq!(steps.len(), forecast.transactions, "{steps:?}");
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!((payment.amount, payment.coins), (half, forecast.under));
    assert_eq!(held(&bob, id), bought.amount - half);
    assert!(matches!(
        bob.next_token_payment_step(id, TokenFrom::Either, &to, 1, &[b'x'; 200], feerate),
        Err(dahba_wallet::Error::BadNote)
    ));

    // The private side of the dollars. A hundred more come to Bob, and he moves all he holds into
    // his private balance.
    const NOTE: &[u8] = b"solana:So11111111111111111111111111111111111111112";
    let third = Ask { reference: "base:0x9f2c:18".into(), address: bobs.clone(), amount: 100 * TOKEN, coins: 0 };
    assert_eq!(keeper.hand_out(&client, &third, 90_020).await.unwrap(), Step::Wait);
    block().await;
    assert!(matches!(keeper.hand_out(&client, &third, 90_021).await.unwrap(), Step::Done(_)));
    bob.sync(&client).await.unwrap();
    let all = held(&bob, id);
    assert!(all > 4 * TOKEN && held_privately(&bob, id) == 0, "{all}");
    let own_private = bob.own_token_destination(id, Source::Public);
    assert!(matches!(own_private, Destination::Private(_)));
    let forecast = bob.forecast_token_payment(id, TokenFrom::Public, &own_private, all, &[], feerate).unwrap();
    let before = coins(&bob);
    let (steps, fees, _) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Public, &own_private, all, &[], feerate).unwrap()
    })
    .await;
    assert_eq!((steps.len(), held(&bob, id), held_privately(&bob, id)), (forecast.transactions, 0, all));
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!(coins(&bob) as i64, before as i64 - fees as i64 - forecast.under, "the coins under it are what the forecast said");
    // A note is for a public payment, and nothing goes to a private address with one
    assert!(matches!(
        bob.next_token_payment_step(id, TokenFrom::Private, &own_private, TOKEN, NOTE, feerate),
        Err(dahba_wallet::Error::BadNote)
    ));
    // More than both parts hold is said of both together
    match bob.forecast_trade(id, false, all + 1, None, feerate) {
        Err(dahba_wallet::Error::NotEnoughToken { available, .. }) => assert_eq!(available, bob.token(id).unwrap().format(all)),
        other => panic!("more than there is: {other:?}"),
    }

    // Privately to Carol, who holds no token and no private coins
    let a_fifth = all / 5;
    let to_carol = bob.parse_destination(&carol.private_address()).unwrap();
    let forecast = bob.forecast_token_payment(id, TokenFrom::Private, &to_carol, a_fifth, &[], feerate).unwrap();
    assert_eq!((forecast.transactions, forecast.under), (1, 0));
    // The coins of it are proven before Carol's address or the amount is known, as a Send form
    // does when it opens: on a payment of the smallest amount to Bob's own private address. The
    // payment to Carol spends the same private coins in the same way, so it takes that bundle as
    // it is and has one proof left to make. The node takes it like any other.
    let TokenStep::Last(stand_in) = bob.next_token_payment_step(id, TokenFrom::PrivateFirst, &own_private, 1, &[], feerate).unwrap() else {
        panic!("a payment out of the private part alone is one transaction")
    };
    let coins_ahead = bob.prepare_coins(&stand_in).unwrap().expect("its fee is paid in private coins").prove().unwrap();
    let TokenStep::Last(sent) = bob.next_token_payment_step(id, TokenFrom::Private, &to_carol, a_fifth, &[], feerate).unwrap() else {
        panic!("a payment out of the private part alone is one transaction")
    };
    assert!(coins_ahead.fits(&sent) && sent.same_coins_as(&stand_in), "the same coins pay for a private payment to anyone");
    assert!(!sent.same_as(&stand_in));
    let transaction = bob.prepare_token_with(&sent, Some(&coins_ahead), None).unwrap().seal(None).unwrap();
    // One action pays the fee out of one note of coins. The payment itself is two, as one between
    // private addresses always is: Carol's note and what comes back.
    assert_eq!(declared_actions(&transaction), 3);
    client.submit_transaction((&transaction).into(), false).await.unwrap();
    bob.reserve_token(&sent);
    confirm(&client, &blank_address, &mut [&mut bob]).await;
    assert!(bob.has_landed_token(&sent));
    assert_eq!(sent.fee, forecast.fee);
    assert_eq!(sent.source, Source::Private);
    // Those coins are spent now: the bundle is no later payment's
    let TokenStep::Last(later) = bob.next_token_payment_step(id, TokenFrom::Private, &to_carol, 1, &[], feerate).unwrap() else {
        panic!("a payment out of the private part alone is one transaction")
    };
    assert!(!coins_ahead.fits(&later));
    carol.sync(&client).await.unwrap();
    assert_eq!((held(&carol, id), held_privately(&carol, id)), (0, a_fifth));
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, all - a_fifth));

    // Carol pays half of it back the same way. Her coins are all public: coins come to her
    // private balance first, and the forecast said so.
    assert_eq!(carol.balance().private, 0);
    let to_bob = carol.parse_destination(&bob.private_address()).unwrap();
    let back = a_fifth / 2;
    let forecast = carol.forecast_token_payment(id, TokenFrom::Private, &to_bob, back, &[], feerate).unwrap();
    assert_eq!(forecast.transactions, 2);
    let (steps, fees, _) = press(&client, &blank_address, &mut carol, |carol, _| {
        carol.next_token_payment_step(id, TokenFrom::Private, &to_bob, back, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps, ["coins", "last"]);
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!(held_privately(&carol, id), a_fifth - back);
    // What came with the coins is there for her next payments
    assert!(carol.balance().private_spendable > 0);
    bob.sync(&client).await.unwrap();
    let private = all - a_fifth + back;
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, private));

    // A sale out of a balance that is all private goes straight out of it: one transaction, the
    // sale itself, with no holding of his in between. It pays its fee out of what it sells for,
    // and the rest goes into his private balance.
    let sold = private / 4;
    let forecast = bob.forecast_trade(id, false, sold, None, feerate).unwrap();
    let before = coins(&bob);
    let (steps, fees, sale) =
        press(&client, &blank_address, &mut bob, |bob, _| bob.next_trade_step(id, false, sold, None, feerate).unwrap()).await;
    assert_eq!(steps, ["last"]);
    assert_eq!((forecast.transactions, forecast.under), (1, 0));
    assert!(sale.market.is_some() && sale.source == Source::Private);
    assert_eq!(fees, forecast.fee);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, private - sold));
    let trade = forecast.trade.unwrap();
    assert_eq!(coins(&bob) as i64, before as i64 + trade.coins as i64 - forecast.under - fees as i64);
    assert_eq!(sale.brings_privately(), Some(trade.coins - fees));
    let private = private - sold;

    // Paid out elsewhere from the private balance: made public, then paid to the keeper with
    // the note, which the keeper reads
    let out = private / 3;
    let forecast = bob.forecast_token_payment(id, TokenFrom::Private, &to, out, NOTE, feerate).unwrap();
    let (steps, fees, noted) = press(&client, &blank_address, &mut bob, |bob, made_public| {
        let from = if made_public { TokenFrom::Public } else { TokenFrom::Private };
        bob.next_token_payment_step(id, from, &to, out, NOTE, feerate).unwrap()
    })
    .await;
    assert!(steps.contains(&"public"), "{steps:?}");
    assert_eq!(steps.len(), forecast.transactions, "{steps:?}");
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!((noted.note(), noted.amount), (NOTE, out));
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, private - out));
    let private = private - out;

    // With half of it public, a sale of more than either part holds takes the rest of what it
    // needs from the private part: that is made public first, the two pieces are made one, and
    // then all of it is sold. (A sale the private part holds alone goes straight out of it, as
    // above, and leaves what is public where it is: `trades_out_of_the_private_balance_through_a_node`.)
    let some = private / 2;
    let own_public = bob.own_token_destination(id, Source::Private);
    let (steps, _, _) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Private, &own_public, some, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps, ["last"]);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (some, private - some));
    let both = some + (private - some) / 2;
    assert!(both > private - some, "more than the private part holds alone");
    let forecast = bob.forecast_trade(id, false, both, None, feerate).unwrap();
    let (steps, fees, _) =
        press(&client, &blank_address, &mut bob, |bob, _| bob.next_trade_step(id, false, both, None, feerate).unwrap()).await;
    assert_eq!(steps.first(), Some(&"before"), "what the public part lacks is made public first");
    assert_eq!(steps.len(), forecast.transactions, "{steps:?}");
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, private - both));
    let private = private - both;

    // One balance, paid privately. Bob has a third of it public again, and pays Carol's private
    // address more than his private part holds: what that lacks comes over from the public part
    // first, and then all of it is paid out of the private part.
    let sixth = private / 6;
    let (steps, _, _) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Private, &own_public, 2 * sixth, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps, ["last"]);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (2 * sixth, private - 2 * sixth));
    let more = private - sixth;
    assert!(matches!(
        bob.next_token_payment_step(id, TokenFrom::Private, &to_carol, more, &[], feerate),
        Err(dahba_wallet::Error::NotEnoughToken { .. })
    ));
    let forecast = bob.forecast_token_payment(id, TokenFrom::PrivateFirst, &to_carol, more, &[], feerate).unwrap();
    let before = coins(&bob);
    carol.sync(&client).await.unwrap();
    let carols = held_privately(&carol, id);
    let (steps, fees, sent) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::PrivateFirst, &to_carol, more, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps.len(), forecast.transactions, "{steps:?}");
    assert_eq!(steps.first(), Some(&"before"), "what the private part lacks comes over first");
    assert_eq!((sent.source, sent.amount), (Source::Private, more));
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!(coins(&bob) as i64, before as i64 - fees as i64 - forecast.under, "the coins under it are what the forecast said");
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (sixth, 0));
    carol.sync(&client).await.unwrap();
    assert_eq!(held_privately(&carol, id), carols + more);

    // And paid publicly to a private address, out of both parts as one. Carol pays a sixth back
    // privately, so that neither of Bob's parts holds what he then pays: the public part pays,
    // and what it lacks is made public first.
    let (steps, _, _) = press(&client, &blank_address, &mut carol, |carol, _| {
        carol.next_token_payment_step(id, TokenFrom::Private, &to_bob, sixth, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps.last(), Some(&"last"));
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (sixth, sixth));
    let half_more = sixth + sixth / 2;
    let forecast = bob.forecast_token_payment(id, TokenFrom::Either, &to_carol, half_more, &[], feerate).unwrap();
    let before = coins(&bob);
    let (steps, fees, sent) = press(&client, &blank_address, &mut bob, |bob, _| {
        bob.next_token_payment_step(id, TokenFrom::Either, &to_carol, half_more, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(steps.len(), forecast.transactions, "{steps:?}");
    assert_eq!((sent.source, sent.amount), (Source::Public, half_more));
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!(coins(&bob) as i64, before as i64 - fees as i64 - forecast.under, "the coins under it are what the forecast said");
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, sixth - sixth / 2));

    // A wallet restored from Bob's phrase finds both parts, and the keeper's count of what is
    // out is not moved by any of it going private
    let mut restored = Wallet::new(&bobs_phrase, NetworkType::Simnet, State::default()).unwrap();
    restored.sync(&client).await.unwrap();
    assert_eq!((held(&restored, id), held_privately(&restored, id)), (held(&bob, id), held_privately(&bob, id)));
    assert!(held_privately(&restored, id) > 0);

    // Dollars paid in elsewhere for a private address. Dave holds nothing at all, and what came in
    // for his private address is handed to it: the token into its private side, where the chain
    // names no receiver, and then the coins. The token's reserve, which the payment adds to, is
    // anyone's to spend, and the keeper writes that down.
    let mut dave = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let daves = dave.private_address();
    assert_eq!(keeper.address(&format!(" {daves} ")), Some(daves.clone()));
    let keepers_private = keeper.wallet.private_address();
    assert_eq!(keeper.address(&keepers_private), None);
    let fourth = Ask { reference: "solana:9aE4kq:0".into(), address: daves.clone(), amount: 40 * TOKEN, coins: 5 * COIN };
    assert!(matches!(keeper.hand_out(&client, &Ask { address: keepers_private, ..fourth.clone() }, 90_100).await, Err(Refusal::Bad(_))));
    // Asked until it is done, a block after each transaction: which went out, and the last answer
    async fn hand_out_whole(keeper: &mut Keeper, client: &GrpcClient, blank_address: &Address, ask: &Ask, from: u64) -> (Vec<dahba_keeper::InFlight>, dahba_keeper::Handed) {
        let mut sent: Vec<dahba_keeper::InFlight> = vec![];
        for now in from..from + 12 {
            if let Step::Done(done) = keeper.hand_out(client, ask, now).await.unwrap() {
                return (sent, done);
            }
            if let Some(flight) = keeper.book.in_flight.clone().filter(|flight| sent.last().is_none_or(|last| last.id != flight.id)) {
                sent.push(flight);
            }
            mine(client, &[], blank_address, 2).await;
        }
        panic!("a hand-out ends: {:?}", sent.iter().map(|flight| flight.part).collect::<Vec<_>>());
    }
    // Counted once the keeper has read what came back to it above
    assert!(keeper.settle(&client, 90_100).await.unwrap());
    let (held_before, out_before) = (keeper.held(), keeper.out().unwrap());
    let (sent, done) = hand_out_whole(&mut keeper, &client, &blank_address, &fourth, 90_101).await;
    let token_sent = sent.iter().find(|flight| flight.part == Part::Token).expect("the token went out");
    assert!(!token_sent.others.is_empty(), "a payment into the private side spends the token's reserve");
    assert!(sent.iter().any(|flight| flight.part == Part::Coins));
    assert_eq!(done.address, daves);
    assert_eq!(done.token_tx, Some(token_sent.id.clone()));
    assert!(done.coins_tx.is_some());
    dave.sync(&client).await.unwrap();
    assert_eq!((held(&dave, id), held_privately(&dave, id)), (0, 40 * TOKEN));
    assert_eq!((dave.balance().public, dave.balance().private), (0, 5 * COIN));
    assert_eq!((keeper.held(), keeper.out().unwrap()), (held_before - 40 * TOKEN, out_before + 40 * TOKEN));
    // Asked again: the same answer, and nothing more is sent
    assert!(matches!(keeper.hand_out(&client, &fourth, 90_120).await.unwrap(), Step::Done(_)));
    assert!(keeper.book.in_flight.is_none());
    // What was handed to him is his to pay with: a quarter of it to Bob, privately
    let to_bob = dave.parse_destination(&bob.private_address()).unwrap();
    let bobs_private = held_privately(&bob, id);
    press(&client, &blank_address, &mut dave, |dave, _| {
        dave.next_token_payment_step(id, TokenFrom::Private, &to_bob, 10 * TOKEN, &[], feerate).unwrap()
    })
    .await;
    assert_eq!(held_privately(&dave, id), 30 * TOKEN);
    bob.sync(&client).await.unwrap();
    assert_eq!(held_privately(&bob, id), bobs_private + 10 * TOKEN);

    // Somebody else moves the token's reserve first. Bob's move into his private balance is with
    // the node when the keeper hands out to Dave's private address again: both spend the reserve,
    // the node keeps Bob's, and the keeper's can never be valid. It is dropped once the chain
    // shows that, the hand-out goes out anew on the reserve as it is then, and Dave is paid once.
    let fifth = Ask { reference: "base:0x9f2c:19".into(), address: bob.public_address().to_string(), amount: 10 * TOKEN, coins: 0 };
    hand_out_whole(&mut keeper, &client, &blank_address, &fifth, 90_130).await;
    bob.sync(&client).await.unwrap();
    let bobs_public = held(&bob, id);
    assert!(bobs_public >= 10 * TOKEN);
    let bobs_move = bob.plan_token(id, Source::Public, bob.own_token_destination(id, Source::Public), bobs_public, feerate).unwrap();
    assert!(bobs_move.first.is_none(), "Bob has the coins for it where it needs them");
    bob.send_token(&client, &bobs_move).await.unwrap();
    let sixth = Ask { reference: "solana:9aE4kq:1".into(), address: daves.clone(), amount: 7 * TOKEN, coins: 0 };
    assert_eq!(keeper.hand_out(&client, &sixth, 90_150).await.unwrap(), Step::Wait);
    let lost = keeper.book.in_flight.clone().expect("written down");
    assert!(!lost.taken, "the node has Bob's, which spends the same reserve");
    mine(&client, &[], &blank_address, 2).await;
    assert_eq!(keeper.hand_out(&client, &sixth, 90_151).await.unwrap(), Step::Wait);
    let anew = keeper.book.in_flight.clone().expect("sent anew");
    assert!(anew.id != lost.id && anew.taken && anew.part == Part::Token);
    let (_, done) = hand_out_whole(&mut keeper, &client, &blank_address, &sixth, 90_152).await;
    assert_eq!(done.token_tx, Some(anew.id));
    dave.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert_eq!(held_privately(&dave, id), 37 * TOKEN);
    assert_eq!((held(&bob, id), held_privately(&bob, id)), (0, bobs_private + 10 * TOKEN + bobs_public));
    assert_eq!(keeper.out().unwrap(), out_before + 57 * TOKEN);

    // A first deposit for a private address, with the 2 coins that come with a first deposit and
    // no other: Erin swaps half of her dollars for coins at one press, in one transaction. The
    // dollars are sold straight out of her private balance, the sale pays its fee out of what it
    // sells for, and the rest goes into her private balance beside her 2 coins, which are not
    // touched. (Making the dollars public first was a transaction more, with a block to wait for
    // and a proof for the coins that paid for it, and left what they sold for public.)
    let mut erin = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let first = Ask { reference: "solana:7kQe2x:0".into(), address: erin.private_address(), amount: 40 * TOKEN, coins: 2 * COIN };
    hand_out_whole(&mut keeper, &client, &blank_address, &first, 90_200).await;
    erin.sync(&client).await.unwrap();
    assert_eq!((held(&erin, id), held_privately(&erin, id)), (0, 40 * TOKEN));
    assert_eq!((erin.balance().public, erin.balance().private), (0, 2 * COIN));
    let forecast = erin.forecast_trade(id, false, 20 * TOKEN, None, feerate).unwrap();
    let (steps, fees, sale) =
        press(&client, &blank_address, &mut erin, |erin, _| erin.next_trade_step(id, false, 20 * TOKEN, None, feerate).unwrap()).await;
    assert_eq!(steps, ["last"]);
    assert_eq!((forecast.transactions, forecast.under), (1, 0));
    assert!(sale.market.is_some());
    assert_eq!(fees, forecast.fee);
    assert_eq!((held(&erin, id), held_privately(&erin, id)), (0, 20 * TOKEN));
    let trade = forecast.trade.unwrap();
    assert_eq!((erin.balance().public, erin.balance().private), (0, 2 * COIN + trade.coins - fees));

    // Her second swap, as a wallet holds it after a first: what that sold for is private too. It
    // goes the same way, and spends none of her coins either.
    let (before, private) = (coins(&erin), erin.balance().private);
    let forecast = erin.forecast_trade(id, false, 10 * TOKEN, None, feerate).unwrap();
    let (steps, fees, sale) =
        press(&client, &blank_address, &mut erin, |erin, _| erin.next_trade_step(id, false, 10 * TOKEN, None, feerate).unwrap()).await;
    assert_eq!(steps, ["last"]);
    assert_eq!((forecast.transactions, forecast.under), (1, 0));
    assert!(sale.market.is_some());
    assert_eq!(fees, forecast.fee);
    assert_eq!((held(&erin, id), held_privately(&erin, id)), (0, 10 * TOKEN));
    let trade = forecast.trade.unwrap();
    assert_eq!((erin.balance().public, erin.balance().private), (0, private + trade.coins - fees), "no coin of hers paid for it");
    assert_eq!(coins(&erin) as i64, before as i64 + trade.coins as i64 - forecast.under - fees as i64);

    // A sale that does not go straight out of the private balance goes by the steps it went by
    // before. Frank has a first deposit at his private address, 40 dollars and the 2 coins, and
    // 10 dollars more at his public one, with no coin there. He sells 45, which neither part
    // holds alone: the 35 the public part lacks are made public with a small coin beside them at
    // their address, which opens them, out of what the 2 coins leave; the two pieces are made
    // one; then the sale goes out. The coin coming in a payment of its own was one more, with a
    // proof of its own and a block more to wait for. (A wallet once asked for a payment of no
    // coins at all for that coin.)
    let mut frank = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let private = Ask { reference: "solana:5tGh1p:0".into(), address: frank.private_address(), amount: 40 * TOKEN, coins: 2 * COIN };
    hand_out_whole(&mut keeper, &client, &blank_address, &private, 90_300).await;
    let public = Ask { reference: "solana:5tGh1p:1".into(), address: frank.public_address().to_string(), amount: 10 * TOKEN, coins: 0 };
    hand_out_whole(&mut keeper, &client, &blank_address, &public, 90_320).await;
    frank.sync(&client).await.unwrap();
    assert_eq!((held(&frank, id), held_privately(&frank, id)), (10 * TOKEN, 40 * TOKEN));
    assert_eq!((frank.balance().public, frank.balance().private), (0, 2 * COIN));
    let forecast = frank.forecast_trade(id, false, 45 * TOKEN, None, feerate).unwrap();
    let before = coins(&frank);
    let (steps, fees, sale) =
        press(&client, &blank_address, &mut frank, |frank, _| frank.next_trade_step(id, false, 45 * TOKEN, None, feerate).unwrap()).await;
    assert_eq!(steps, ["before", "before", "last"]);
    assert_eq!(steps.len(), forecast.transactions);
    assert!(sale.market.is_some() && !sale.is_proven());
    assert!(fees <= forecast.fee, "{fees} of {}", forecast.fee);
    assert_eq!((held(&frank, id), held_privately(&frank, id)), (0, 5 * TOKEN));
    let trade = forecast.trade.unwrap();
    assert_eq!(coins(&frank) as i64, before as i64 + trade.coins as i64 - forecast.under - fees as i64);

    // What was done with the token is in the wallet's list, each line in the token: what came
    // in, what was paid, and what was moved between its two parts
    let of_token = |wallet: &Wallet| -> Vec<Kind> {
        wallet.state.history(&[], 2000).0.iter().filter(|line| line.token == Some(id)).map(|line| line.kind).collect()
    };
    let bobs = of_token(&bob);
    for kind in [Kind::Received, Kind::ReceivedPrivately, Kind::Sent, Kind::SentPrivately, Kind::MovedToPrivate] {
        assert!(bobs.contains(&kind), "{kind:?} is not among {bobs:?}");
    }
    let (lines, _) = bob.state.history(&[], 2000);
    let listed: std::collections::HashSet<_> = lines.iter().filter(|line| line.token.is_some()).map(|line| line.transaction_id).collect();
    assert!(
        lines.iter().all(|line| line.token.is_some() || line.kind == Kind::Mined || !listed.contains(&line.transaction_id)),
        "a transaction of the token is not listed a second time as one of coins"
    );
    let carols = of_token(&carol);
    assert!(carols.contains(&Kind::ReceivedPrivately) && carols.contains(&Kind::SentPrivately), "{carols:?}");
}
