//! The wallet engine's tokens against a real node. Run with `--release` (it creates proofs):
//! `cargo test -p kaspa-testing-integration --release wallet_tokens`

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, mine},
    wallet_tests::mine_privately,
};
use dahba_wallet::{CARRY, Destination, Error, RESERVE_COINS, Source, State, TokenPlan, Wallet, new_phrase};
use kaspa_addresses::{Address, Version};
use kaspa_consensus::params::SIMNET_PARAMS;
use kaspa_consensus_core::{
    constants::SOMPI_PER_KASPA,
    network::NetworkType,
    shielded::REWARD_ANCHOR_INTERVAL,
    wallet_place::{CHAIN_PLACES_DIR, chain_place_name},
};
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::collections::HashMap;

const COIN: u64 = SOMPI_PER_KASPA;
/// One whole token of a token that counts in 8 decimals
const TOKEN: u64 = 100_000_000;

/// Mines two blocks (the second accepts what the first carries) and brings the wallets up to date
pub(crate) async fn confirm(client: &GrpcClient, blank_address: &Address, wallets: &mut [&mut Wallet]) {
    mine(client, &[], blank_address, 2).await;
    for wallet in wallets {
        wallet.sync(client).await.unwrap();
    }
}

/// What a wallet holds of a token, in whole tokens: in public, in private
fn held(wallet: &Wallet, id: Hash) -> (u64, u64) {
    wallet.token_balances().into_iter().find(|balance| balance.id == id).map_or((0, 0), |balance| {
        assert_eq!(balance.private, balance.private_spendable, "a note of a token can be spent as soon as it is on the chain");
        assert_eq!(balance.public, balance.public_spendable);
        (balance.public / TOKEN, balance.private / TOKEN)
    })
}

/// What the reserves of a token hold together as a wallet sees them, in whole tokens
fn reserved(wallet: &Wallet, id: Hash) -> u64 {
    wallet
        .state
        .tokens
        .holdings
        .values()
        .filter(|holding| holding.state.is_reserve_of(id))
        .map(|holding| holding.amount())
        .sum::<u64>()
        / TOKEN
}

/// What a wallet has of coins on both sides together
pub(crate) fn coins(wallet: &Wallet) -> u64 {
    wallet.balance().public + wallet.balance().private
}

/// Sends a token payment the way an app does: first the coins it says have to come, if any, then the
/// payment itself, worked out again once they have. Answers the plan that went out. Checks that the
/// wallet is out of pocket by what the plans said: their fees, and the coins under the tokens.
pub(crate) async fn pay(
    client: &GrpcClient,
    blank_address: &Address,
    wallet: &mut Wallet,
    plan: impl Fn(&Wallet) -> Result<TokenPlan, Error>,
) -> TokenPlan {
    let before = coins(wallet);
    let mut forecast: Option<TokenPlan> = None;
    loop {
        let planned = plan(wallet).unwrap();
        let Some(first) = planned.first.clone() else {
            // The forecast said what this would cost before the coins for it had come
            if let Some(forecast) = &forecast {
                assert_eq!((planned.fee, planned.coins), (forecast.fee, forecast.coins));
            }
            wallet.send_token(client, &planned).await.unwrap();
            assert!(!wallet.has_landed_token(&planned));
            confirm(client, blank_address, &mut [wallet]).await;
            assert!(wallet.has_landed_token(&planned));
            let fees = forecast.map_or(planned.fee, |forecast| forecast.fees());
            assert_eq!(coins(wallet) as i64, before as i64 - fees as i64 - planned.coins);
            return planned;
        };
        assert!(forecast.is_none(), "one payment of coins is enough");
        assert!(matches!(wallet.prepare_token(&planned), Err(Error::Build(_))), "a forecast is not a payment");
        assert_eq!(planned.fees(), planned.fee + first.fee);
        forecast = Some(planned);
        wallet.send(client, &first).await.unwrap();
        confirm(client, blank_address, &mut [wallet]).await;
        assert!(wallet.has_landed(&first));
    }
}

/// A token from its launch to both of its sides and back, through a node: every transaction the
/// wallet builds for a token is one the chain takes, and every wallet reads the same of it
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn wallet_tokens() {
    kaspa_core::log::try_init_logger("INFO");
    // In a folder of the test's own: the chain's places are files beside the node (see Dave, below)
    let appdir = tempfile::tempdir().unwrap();
    let mut kaspad = Daemon::new_in_dir(Args { wallet_places: true, ..args() }, appdir.path(), 10);
    let client = kaspad.start().await;
    let blank_address = Address::new(kaspad.network.into(), Version::PubKey, &[0; 32]);

    let alice_phrase = new_phrase(24).unwrap();
    let bob_phrase = new_phrase(24).unwrap();
    let mut alice = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    let mut bob = Wallet::new(&bob_phrase, NetworkType::Simnet, State::default()).unwrap();
    assert!(!alice.tokens_on(), "a wallet that has read nothing of the chain shows no tokens");
    assert!(matches!(alice.plan_token_launch("Test Token", "TEST", 8, TOKEN, 0.0), Err(Error::TokensOff)));

    // Alice mines, and makes some of her coins private
    mine(&client, &[], &alice.public_address(), 10).await;
    mine(&client, &[], &blank_address, SIMNET_PARAMS.coinbase_maturity() + 5).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert!(alice.tokens_on() && bob.tokens_on());
    assert!(alice.token_balances().is_empty());
    let feerate = client.get_fee_estimate().await.unwrap().priority_bucket.feerate;
    let plan = alice.plan(Source::Public, alice.own_destination(Source::Public), 60 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice]).await;
    // Bob has private coins and nothing else
    let plan = alice.plan(Source::Private, bob.parse_destination(&bob.private_address()).unwrap(), 30 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut bob]).await;
    assert_eq!((bob.balance().public, bob.balance().private), (0, 30 * COIN));

    // What is no token
    let supply = 1_000_000 * TOKEN;
    assert!(matches!(alice.plan_token_launch("", "TEST", 8, supply, feerate), Err(Error::BadTokenName)));
    assert!(matches!(alice.plan_token_launch(" Test", "TEST", 8, supply, feerate), Err(Error::BadTokenName)));
    assert!(matches!(alice.plan_token_launch("Test Token", "test", 8, supply, feerate), Err(Error::BadTicker)));
    assert!(matches!(alice.plan_token_launch("Test Token", "TEST", 8, 0, feerate), Err(Error::BadSupply)));
    assert!(matches!(alice.plan_token_launch("Test Token", "TEST", 8, u64::MAX, feerate), Err(Error::BadSupply)));
    assert!(matches!(alice.plan_token_launch("Test Token", "TEST", 19, supply, feerate), Err(Error::BadDecimals)));

    // Alice launches a million tokens. They sit on one coin, at her public address.
    let public_coins = alice.balance().public;
    let launch =
        pay(&client, &blank_address, &mut alice, |alice| alice.plan_token_launch("Test Token", "TEST", 8, supply, feerate)).await;
    let id = launch.token;
    assert!(launch.is_launch() && launch.coins == CARRY as i64);
    assert_eq!(held(&alice, id), (1_000_000, 0));
    assert_eq!(alice.balance().public, public_coins - launch.fee - CARRY);
    let token = alice.token(id).unwrap().clone();
    assert_eq!((token.name.as_str(), token.ticker.as_str(), token.decimals, token.supply), ("Test Token", "TEST", 8, supply));
    assert_eq!(token.id(), id);
    assert_eq!(alice.token_balances()[0].coins, CARRY);
    let line = alice.state.tokens.activity.last().unwrap();
    assert_eq!((line.token, line.public, line.private, line.launch), (id, supply as i64, 0, true), "her history says she made it");
    bob.sync(&client).await.unwrap();
    assert!(bob.token_balances().is_empty() && bob.token(id).is_none(), "a token is nothing to a wallet that holds none");

    // Public to public: 250,000 to Bob's address. The coins at her address open her holding, and one
    // more coin goes with what Bob gets.
    let public_coins = alice.balance().public;
    let to_bob = Destination::Public(bob.public_address());
    let sent = pay(&client, &blank_address, &mut alice, |alice| {
        alice.plan_token(id, Source::Public, to_bob.clone(), 250_000 * TOKEN, feerate)
    })
    .await;
    let public_fee = sent.fee;
    assert!(sent.first.is_none() && sent.coins == CARRY as i64);
    assert_eq!(alice.balance().public, public_coins - sent.fee - CARRY);
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((750_000, 0), (250_000, 0)));
    assert_eq!(bob.token(id), Some(&token), "Bob's wallet learned what the token is from the payment alone");
    let line = bob.state.tokens.activity.last().unwrap();
    assert_eq!((line.token, line.public, line.private, line.launch), (id, (250_000 * TOKEN) as i64, 0, false));

    // Bob sends 50,000 back. He has no public coins, so his wallet first brings some to the address
    // that owns his tokens, out of his private ones.
    let to_alice = Destination::Public(alice.public_address());
    let forecast = bob.plan_token(id, Source::Public, to_alice.clone(), 50_000 * TOKEN, feerate).unwrap();
    assert_eq!(forecast.first.as_ref().map(|first| first.source), Some(Source::Private));
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Public, to_alice.clone(), 50_000 * TOKEN, feerate)).await;
    alice.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((800_000, 0), (200_000, 0)));
    // What the payment left of the coins he brought is at his address, for the next few
    assert!(bob.balance().public >= 5 * COIN && bob.balance().public < 6 * COIN, "{}", bob.balance().public);

    // Alice holds 800,000 in two holdings now. A payment of more than either spends both.
    let sent = pay(&client, &blank_address, &mut alice, |alice| {
        alice.plan_token(id, Source::Public, to_bob.clone(), 780_000 * TOKEN, feerate)
    })
    .await;
    // Two holdings went in and two came out, so no coin went under any
    assert_eq!(sent.coins, 0);
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((20_000, 0), (980_000, 0)));

    // What a wallet cannot pay
    let short = alice.plan_token(id, Source::Public, to_bob.clone(), 20_001 * TOKEN, feerate);
    assert!(matches!(short, Err(Error::NotEnoughToken { needed, available, .. }) if needed == "20001" && available == "20000"));
    assert!(matches!(alice.plan_token(id, Source::Public, to_bob.clone(), 0, feerate), Err(Error::ZeroAmount)));
    let own_private = |wallet: &Wallet| wallet.own_destination(Source::Public);
    let own_public = |wallet: &Wallet| wallet.own_destination(Source::Private);
    assert!(matches!(alice.plan_token(id, Source::Private, own_public(&alice), TOKEN, feerate), Err(Error::NotEnoughToken { .. })));
    assert!(matches!(alice.plan_token(Hash::from_u64_word(1), Source::Public, to_bob.clone(), 1, feerate), Err(Error::UnknownToken)));
    // Bob's 980,000 are 200,000 and 780,000. Making tokens private spends one holding.
    let in_pieces = bob.plan_token(id, Source::Public, own_private(&bob), 900_000 * TOKEN, feerate);
    assert!(matches!(&in_pieces, Err(Error::TokenInPieces { most, .. }) if most == "780000"), "{:?}", in_pieces.err());

    // Public to private: Bob makes 300,000 private. The token gets its reserve, which holds what its
    // private side holds, and its pool.
    assert_eq!(reserved(&bob, id), 0);
    let shielded =
        pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Public, own_private(bob), 300_000 * TOKEN, feerate))
            .await;
    let shield_fee = shielded.fee;
    // The reserve sits on coins of its own, which nobody gets back
    assert_eq!(shielded.coins, RESERVE_COINS as i64);
    alice.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((20_000, 0), (680_000, 300_000)));
    assert_eq!((reserved(&alice, id), reserved(&bob, id)), (300_000, 300_000));
    let line = bob.state.tokens.activity.last().unwrap();
    assert_eq!((line.public, line.private), (-((300_000 * TOKEN) as i64), (300_000 * TOKEN) as i64));

    // Private to private: 120,000 to Alice's private address, with a note. Nothing public is spent
    // or made, and the fee comes out of Bob's private coins. Both of them read the note.
    let (public_coins, private_coins) = (bob.balance().public, bob.balance().private);
    let to_alice_private = bob.parse_destination(&alice.private_address()).unwrap();
    let rent = "rent, december 🏠";
    let sent = pay(&client, &blank_address, &mut bob, |bob| {
        bob.plan_token(id, Source::Private, to_alice_private.clone().saying(rent).unwrap(), 120_000 * TOKEN, feerate)
    })
    .await;
    let private_fee = sent.fee;
    assert_eq!(sent.coins, 0);
    assert_eq!((bob.balance().public, bob.balance().private), (public_coins, private_coins - sent.fee));
    alice.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((20_000, 120_000), (680_000, 180_000)));
    assert_eq!(reserved(&alice, id), 300_000);
    let rent_paid = bob.state.tokens.activity.last().unwrap().transaction_id;
    assert_eq!((bob.state.memos.of(&rent_paid), alice.state.memos.of(&rent_paid)), (Some(rent), Some(rent)));

    // Private to public: Alice makes 100,000 public, at her own address. They come out of the
    // reserve, and the coin they sit on and the fee come out of her private coins.
    let (public_coins, private_coins) = (alice.balance().public, alice.balance().private);
    let unshielded = pay(&client, &blank_address, &mut alice, |alice| {
        alice.plan_token(id, Source::Private, own_public(alice), 100_000 * TOKEN, feerate)
    })
    .await;
    let unshield_fee = unshielded.fee;
    assert_eq!(unshielded.coins, CARRY as i64);
    assert_eq!((alice.balance().public, alice.balance().private), (public_coins, private_coins - unshielded.fee - CARRY));
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((120_000, 20_000), (680_000, 180_000)));
    assert_eq!((reserved(&alice, id), reserved(&bob, id)), (200_000, 200_000));

    // Public tokens straight to someone's private address, with a note: Alice's 20,000 to Bob. The
    // reserve that is there grows; no second one is opened, and the coin her holding sat on comes
    // back to her. None goes to a public address.
    let to_bob_private = alice.parse_destination(&bob.private_address()).unwrap();
    let thanks = "thanks for the help";
    let sent = pay(&client, &blank_address, &mut alice, |alice| {
        alice.plan_token(id, Source::Public, to_bob_private.clone().saying(thanks).unwrap(), 20_000 * TOKEN, feerate)
    })
    .await;
    assert_eq!(sent.coins, -(CARRY as i64));
    bob.sync(&client).await.unwrap();
    let thanks_paid = alice.state.tokens.activity.last().unwrap().transaction_id;
    assert_eq!((alice.state.memos.of(&thanks_paid), bob.state.memos.of(&thanks_paid)), (Some(thanks), Some(thanks)));
    assert!(matches!(to_alice.clone().saying(thanks), Err(Error::MemoInPublic)));
    assert_eq!((held(&alice, id), held(&bob, id)), ((100_000, 20_000), (680_000, 200_000)));
    assert_eq!(reserved(&bob, id), 220_000);
    assert_eq!(bob.state.tokens.holdings.values().filter(|holding| holding.state.is_reserve_of(id)).count(), 1);

    // And private tokens straight to someone's public address: 50,000 of Bob's to Alice
    let sent =
        pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Private, to_alice.clone(), 50_000 * TOKEN, feerate))
            .await;
    assert_eq!(sent.coins, CARRY as i64);
    alice.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((150_000, 20_000), (680_000, 150_000)));
    // Nothing was made and nothing lost: the two sides are the supply, and the reserve is the private side
    assert_eq!((reserved(&alice, id), reserved(&bob, id)), (170_000, 170_000));

    // A wallet restored from its phrase finds all of it, and so does one that opens what it saved
    for (phrase, wallet) in [(&alice_phrase, &alice), (&bob_phrase, &bob)] {
        let mut restored = Wallet::new(phrase, NetworkType::Simnet, State::default()).unwrap();
        restored.sync(&client).await.unwrap();
        assert_eq!(held(&restored, id), held(wallet, id));
        assert_eq!(restored.token(id), Some(&token));
        assert_eq!(restored.balance(), wallet.balance());
        assert_eq!(restored.state.tokens.activity, wallet.state.tokens.activity);

        let saved = bincode::serialize(&wallet.state).unwrap();
        let mut reopened = Wallet::new(phrase, NetworkType::Simnet, bincode::deserialize(&saved).unwrap()).unwrap();
        assert!(reopened.tokens_on());
        assert_eq!(reopened.state.cursor, wallet.state.cursor, "what was saved is kept, not read again");
        assert_eq!(held(&reopened, id), held(wallet, id));
        assert!(!reopened.sync(&client).await.unwrap());
    }

    // Bob launches a token of his own, which counts in whole tokens. Alice's wallet has no part in it.
    let bobs = pay(&client, &blank_address, &mut bob, |bob| bob.plan_token_launch("Bob's", "BOB", 0, 21, feerate)).await;
    assert_ne!(bobs.token, id);
    assert_eq!(
        bob.token_balances().iter().map(|balance| (balance.descriptor.ticker.as_str(), balance.public)).collect::<Vec<_>>(),
        [("BOB", 21), ("TEST", 680_000 * TOKEN)]
    );
    alice.sync(&client).await.unwrap();
    assert_eq!(alice.token_balances().len(), 1);
    // He sends 5 of them to Alice privately in one step
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(bobs.token, Source::Public, to_alice_private.clone(), 5, feerate))
        .await;
    alice.sync(&client).await.unwrap();
    let alices: Vec<_> =
        alice.token_balances().into_iter().map(|balance| (balance.descriptor.ticker, balance.public, balance.private)).collect();
    assert_eq!(alices, [("BOB".to_string(), 0, 5), ("TEST".to_string(), 150_000 * TOKEN, 20_000 * TOKEN)]);

    // A long stretch of blocks that hold a reward and nothing else, as the real networks have.
    // Carol's phrase is made in the middle of it.
    let nobody = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    let rewards = nobody.reward_addresses();
    mine_privately(&client, &rewards, 6 * REWARD_ANCHOR_INTERVAL).await;
    let made_at = client.get_block_dag_info().await.unwrap().sink;
    mine_privately(&client, &rewards, 3 * REWARD_ANCHOR_INTERVAL).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    // What every wallet knows of tokens whoever it is: the tokens, their reserves and markets, and
    // the tree of each one's private side
    let of_all = |wallet: &Wallet| {
        let tokens = &wallet.state.tokens;
        let holdings: HashMap<_, _> =
            tokens.holdings.iter().filter(|(_, holding)| holding.path.is_none()).map(|(at, holding)| (*at, holding.clone())).collect();
        let mut trees: Vec<_> = tokens.pools.iter().map(|(id, pool)| (*id, pool.followed, pool.tree.size(), pool.tree.root())).collect();
        trees.sort();
        (tokens.known.clone(), holdings, trees)
    };

    // Alice's phrase read by passing over those blocks finds what she has, to the last note
    let mut passing = Wallet::new(&alice_phrase, NetworkType::Simnet, State::default()).unwrap();
    passing.pass_over_rewards(true);
    passing.sync(&client).await.unwrap();
    assert!(passing.passed_over() > 5 * REWARD_ANCHOR_INTERVAL, "{} leaves passed over", passing.passed_over());
    assert!(passing.tokens_on());
    assert_eq!(passing.state.cursor, alice.state.cursor);
    assert_eq!(passing.balance(), alice.balance());
    assert_eq!((held(&passing, id), held(&passing, bobs.token)), (held(&alice, id), held(&alice, bobs.token)));
    assert_eq!(passing.state.tokens.activity, alice.state.tokens.activity);
    // A payment of a token comes whole when it is passed over, and its note with it
    assert_eq!((passing.state.memos.of(&rent_paid), passing.state.memos.of(&thanks_paid)), (Some(rent), Some(thanks)));
    assert_eq!((passing.state.tree.size(), passing.state.tree.root()), (alice.state.tree.size(), alice.state.tree.root()));
    assert_eq!(of_all(&passing), of_all(&alice));
    // And spends a private note of a token it found that way
    pay(&client, &blank_address, &mut passing, |passing| {
        passing.plan_token(id, Source::Private, to_bob_private.clone(), 5_000 * TOKEN, feerate)
    })
    .await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert_eq!((held(&alice, id), held(&bob, id)), ((150_000, 15_000), (680_000, 155_000)));

    // Carol's wallet is made new. Nothing of before can be hers, and she is left under the block
    // she was made at without reading the rewards of before: with every token as the others have it.
    let mut carol = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    carol.made_new(made_at);
    assert!(carol.passes_to_where_made() && !carol.begins_where_made());
    carol.sync(&client).await.unwrap();
    assert!(!carol.passes_to_where_made() && carol.tokens_on());
    assert!(carol.passed_over() > 3 * REWARD_ANCHOR_INTERVAL, "{} leaves passed over", carol.passed_over());
    // The blocks since she was made she read one by one
    assert!(carol.passed_over() < 6 * REWARD_ANCHOR_INTERVAL + 400, "{} leaves passed over", carol.passed_over());
    assert_eq!(carol.state.cursor, alice.state.cursor);
    assert_eq!((carol.state.tree.size(), carol.state.tree.root()), (alice.state.tree.size(), alice.state.tree.root()));
    assert_eq!(of_all(&carol), of_all(&alice));
    assert_eq!((carol.token(id), carol.balance().public, carol.token_balances().len()), (Some(&token), 0, 0));
    // She is paid coins and tokens, on both sides, and pays tokens on from both: her trees are the chain's
    let plan = alice.plan(Source::Public, Destination::Public(carol.public_address()), alice.balance().public / 4, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut carol]).await;
    let to_carol = Destination::Public(carol.public_address());
    let to_carol_private = alice.parse_destination(&carol.private_address()).unwrap();
    // A private payment of a token pays its fee out of private coins
    let plan = alice.plan(Source::Private, to_carol_private.clone(), 2 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut carol]).await;
    assert_eq!(carol.balance().private, 2 * COIN);
    pay(&client, &blank_address, &mut alice, |alice| alice.plan_token(id, Source::Public, to_carol.clone(), 1_000 * TOKEN, feerate)).await;
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Private, to_carol_private.clone(), 2_000 * TOKEN, feerate))
        .await;
    carol.sync(&client).await.unwrap();
    assert_eq!(held(&carol, id), (1_000, 2_000));
    pay(&client, &blank_address, &mut carol, |carol| carol.plan_token(id, Source::Private, to_bob_private.clone(), 500 * TOKEN, feerate))
        .await;
    pay(&client, &blank_address, &mut carol, |carol| carol.plan_token(id, Source::Public, to_alice.clone(), 400 * TOKEN, feerate)).await;
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert_eq!(held(&carol, id), (600, 1_500));
    assert_eq!((held(&alice, id), held(&bob, id)), ((149_400, 15_000), (680_000, 153_500)));
    assert_eq!(of_all(&carol), of_all(&alice));

    // Dave's wallet is made new on a node that hands out the chain's places: what a wallet that
    // owns nothing has read up to a block, left in the node's folder by a program beside it
    // (`dahba-placer`). He begins at the newest one under the block he was made at and passes
    // over nothing: what a new wallet costs no longer grows with the chain.
    let chain_places = appdir.path().join(kaspad.network.to_prefixed()).join("wallet-places").join(CHAIN_PLACES_DIR);
    let mut placer = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    placer.pass_over_rewards(true);
    // No place yet: a wallet made now is handed none, and passes over the chain as Carol did
    let before_any = client.get_block_dag_info().await.unwrap().sink;
    assert!(Wallet::ask_for_chain_place(&client, before_any).await.is_none());
    placer.sync(&client).await.unwrap();
    assert_eq!(placer.state.cursor, alice.state.cursor);
    let left = placer.chain_place().expect("it owns nothing");
    dahba_placer::leave(&chain_places, &left).unwrap();
    // Nor is a wallet made before that place: it would stand past where it was made
    assert!(Wallet::ask_for_chain_place(&client, before_any).await.is_none());
    // Anybody may ask for the newest; nobody can write one through the node
    let newest = client.get_wallet_place_under(chain_place_name(), 0).await.unwrap();
    assert_eq!((newest.version, &newest.place), (left.blue_score, &left.bytes));
    let secret = Hash::from_bytes([9; 32]);
    assert!(client.put_wallet_place(chain_place_name(), secret, u64::MAX, vec![1; 64]).await.is_err());

    mine_privately(&client, &rewards, 40).await;
    let made_at = client.get_block_dag_info().await.unwrap().sink;
    mine_privately(&client, &rewards, 20).await;
    let mut dave = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, State::default()).unwrap();
    dave.made_new(made_at);
    let made = dave.made_block().expect("made new on a network with tokens");
    let (place, under) = Wallet::ask_for_chain_place(&client, made).await.expect("the node hands out the place under his block");
    assert_eq!(place, left.bytes);
    assert!(dave.take_chain_place(&place, made, under));
    assert!(!dave.passes_to_where_made() && dave.tokens_on());
    assert_eq!(dave.state.cursor, Some(left.cursor));
    dave.sync(&client).await.unwrap();
    alice.sync(&client).await.unwrap();
    bob.sync(&client).await.unwrap();
    assert_eq!(dave.passed_over(), 0);
    assert_eq!(dave.state.cursor, alice.state.cursor);
    assert_eq!((dave.state.tree.size(), dave.state.tree.root()), (alice.state.tree.size(), alice.state.tree.root()));
    assert_eq!(of_all(&dave), of_all(&alice));
    assert_eq!((dave.token(id), dave.balance().public, dave.token_balances().len()), (Some(&token), 0, 0));
    // He is paid coins and tokens on both sides and pays them on: his trees prove
    let plan = alice.plan(Source::Public, Destination::Public(dave.public_address()), alice.balance().public / 4, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut dave]).await;
    let to_dave = Destination::Public(dave.public_address());
    let to_dave_private = alice.parse_destination(&dave.private_address()).unwrap();
    let plan = alice.plan(Source::Private, to_dave_private.clone(), 2 * COIN, feerate).unwrap();
    alice.send(&client, &plan).await.unwrap();
    confirm(&client, &blank_address, &mut [&mut alice, &mut dave]).await;
    assert_eq!(dave.balance().private, 2 * COIN);
    pay(&client, &blank_address, &mut alice, |alice| alice.plan_token(id, Source::Public, to_dave.clone(), 1_000 * TOKEN, feerate)).await;
    pay(&client, &blank_address, &mut bob, |bob| bob.plan_token(id, Source::Private, to_dave_private.clone(), 2_000 * TOKEN, feerate))
        .await;
    dave.sync(&client).await.unwrap();
    assert_eq!(held(&dave, id), (1_000, 2_000));
    pay(&client, &blank_address, &mut dave, |dave| dave.plan_token(id, Source::Private, to_bob_private.clone(), 500 * TOKEN, feerate))
        .await;
    pay(&client, &blank_address, &mut dave, |dave| dave.plan_token(id, Source::Public, to_alice.clone(), 400 * TOKEN, feerate)).await;
    alice.sync(&client).await.unwrap();
    assert_eq!(held(&dave, id), (600, 1_500));
    assert_eq!(of_all(&dave), of_all(&alice));
    // And the program beside the node goes on from the place it left, with another phrase
    let state = Wallet::chain_place_state(NetworkType::Simnet, &dahba_placer::newest(&chain_places).unwrap().1).unwrap();
    let mut placer = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Simnet, state).unwrap();
    placer.pass_over_rewards(true);
    placer.sync(&client).await.unwrap();
    assert_eq!(placer.state.cursor, alice.state.cursor);
    assert_eq!(of_all(&placer), of_all(&alice));
    assert!(placer.chain_place().is_some_and(|place| place.blue_score > left.blue_score));

    println!(
        "token fees at {feerate} a gram: launch {}, public {public_fee}, make private {shield_fee}, private {private_fee}, make public {unshield_fee}",
        launch.fee
    );
    client.disconnect().await.unwrap();
    kaspad.shutdown();
}
