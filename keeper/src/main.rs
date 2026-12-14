//! The keeper's program: its wallet, the chain through a node, and a private door for the
//! program that holds the dollars on the other chains. See the library for what it never does.
//!
//! It answers over HTTP, to whoever sends the key in the header `x-keeper-key`, and to nobody else:
//!
//!   GET  /status           what it holds, what is out, the market, what is on its way
//!   POST /hand-out         `{"reference":"solana:<signature>:<n>","address":"dahba1q...","amount":"1500000","coins":"0"}`
//!                          amounts in the smallest unit, as text. 200 `{"done":true,"token_tx":...}` once all
//!                          of it is on the chain; 202 `{"done":false}` while it is on its way: ask again
//!                          with the same reference, as often as it takes.
//!   POST /address          `{"address":"..."}` whether the token can be handed to it, and how the wallet writes it
//!   GET  /requests         the token that came back with a note saying where dollars go out
//!   POST /requests/done    `{"id":"<transaction>"}` the dollars were paid: off the list
//!   POST /fees             has the market's fees paid out now, if any are owed
//!   GET  /moves            the market's moves read off the chain and not yet taken, oldest first: for its chart
//!   POST /moves/taken      `{"through":"<transaction>"}` forgets them up to and with that one
//!
//! Set by the environment:
//!   KEEPER_PHRASE         the wallet's seed phrase (a secret of the server)
//!   KEEPER_KEY            what a caller must send, 32 letters or more (a secret of the server)
//!   KEEPER_TOKEN          the token's id, as `launch` printed it
//!   KEEPER_NETWORK        testnet or mainnet (devnet: a network of one machine, for trying it)   testnet
//!   KEEPER_NODE           the node's wallet port                  ws://127.0.0.1:27210
//!   KEEPER_DIR            where it keeps what it read and wrote   /data/keeper
//!   KEEPER_LISTEN         where it answers                        127.0.0.1:8091
//!   KEEPER_MOST           the most of the token for one reference, in whole tokens     100000
//!   KEEPER_FEES_EVERY_HOURS   how often the market's fees are paid out                 24
//!   KEEPER_FEES_LEAST     the least fees worth a payout, in whole tokens               1
//!
//! `dahba-keeper address` prints the wallet's address and ends: where its coins are sent.
//! `dahba-keeper new-phrase <file>` writes a new seed phrase to a new file its owner alone reads.
//! `dahba-keeper launch <name> <ticker> <supply> <coins> <price> [go]` launches the token with a
//! market beside it: `supply` whole tokens of 6 decimals to the keeper, `coins` whole coins of the
//! keeper's into the market, which starts at `price` tokens a coin. Without `go` it says what it
//! would do and does nothing.

use dahba_keeper::{Ask, Keeper, Refusal, Step};
use dahba_wallet::{State, Wallet, format_amount, new_phrase, parse_amount};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use serde::Deserialize;
use std::{
    env, fs,
    io::Write,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::exit,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, sync::Mutex};

/// The token counts in millionths, as a dollar coin does everywhere
const DECIMALS: u8 = 6;
const UNIT: u64 = 1_000_000;
/// How often the chain is read while nobody asks. A request to pay out is seen, and seen to be
/// final, within this of when it is.
const READS_EVERY: Duration = Duration::from_secs(1);
/// How long one question about a hand-out waits for the chain before it says "on its way"
const ANSWERS_WITHIN: Duration = Duration::from_secs(25);
const LONGEST_QUESTION: usize = 2048;
/// The most moves of the market one answer lists
const MOST_MOVES: usize = 500;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0)
}

fn setting(name: &str, default: &str) -> String {
    env::var(name).ok().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| default.to_owned())
}

fn stop(why: &str) -> ! {
    eprintln!("{why}");
    exit(2)
}

fn number<T: std::str::FromStr>(name: &str, default: &str) -> T {
    setting(name, default).trim().parse().unwrap_or_else(|_| stop(&format!("{name} is not a number")))
}

/// Whole tokens as their smallest unit
fn tokens(whole: u64) -> u64 {
    whole.checked_mul(UNIT).unwrap_or_else(|| stop("That is more of the token than can be counted."))
}

fn phrase() -> String {
    let phrase = env::var("KEEPER_PHRASE").unwrap_or_default();
    if phrase.split_whitespace().count() < 12 {
        stop("KEEPER_PHRASE must hold the keeper wallet's seed phrase.");
    }
    phrase
}

fn network() -> (NetworkType, NetworkId) {
    match setting("KEEPER_NETWORK", "testnet").to_lowercase().as_str() {
        "testnet" => (NetworkType::Testnet, NetworkId::with_suffix(NetworkType::Testnet, 10)),
        "mainnet" => (NetworkType::Mainnet, NetworkId::new(NetworkType::Mainnet)),
        "devnet" => (NetworkType::Devnet, NetworkId::new(NetworkType::Devnet)),
        _ => stop("KEEPER_NETWORK is testnet or mainnet."),
    }
}

async fn node(network: NetworkId) -> KaspaRpcClient {
    let node = setting("KEEPER_NODE", "ws://127.0.0.1:27210");
    let rpc = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(node.as_str()), None, Some(network), None)
        .unwrap_or_else(|why| stop(&format!("KEEPER_NODE is not a node's address: {why}")));
    // The node may start after the keeper: the client goes on trying, and a question meanwhile fails
    let options = ConnectOptions { block_async_connect: false, strategy: ConnectStrategy::Retry, ..Default::default() };
    if let Err(why) = rpc.connect(Some(options)).await {
        stop(&format!("the connection to the node could not be set up: {why}"));
    }
    rpc
}

struct Shared {
    keeper: Mutex<Keeper>,
    rpc: KaspaRpcClient,
    key: String,
    network: NetworkType,
    fees_every: u64,
    fees_least: u64,
}

/// Whether two texts are the same, in a time that does not tell how much of them is
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |differs, (a, b)| differs | (a ^ b)) == 0
}

type Answer = Response<Full<Bytes>>;

fn answer(status: StatusCode, body: &serde_json::Value) -> Answer {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn refused(why: &Refusal) -> Answer {
    let status = match why {
        Refusal::Bad(_) | Refusal::TooMuch => StatusCode::BAD_REQUEST,
        Refusal::Conflict => StatusCode::CONFLICT,
        Refusal::Wallet(_) | Refusal::Node(_) | Refusal::Disk(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    if status == StatusCode::SERVICE_UNAVAILABLE {
        eprintln!("refused: {why}");
    }
    answer(status, &serde_json::json!({ "error": why.to_string() }))
}

impl Shared {
    async fn status(&self) -> serde_json::Value {
        let keeper = self.keeper.lock().await;
        let balance = keeper.wallet.balance();
        let market = keeper.wallet.market(keeper.token).map(|(_, _, market)| {
            serde_json::json!({
                "coins": market.coins.to_string(),
                "tokens": market.trading().to_string(),
                "fees_owed": market.fees.to_string(),
                // Of the token, for one coin
                "price": if market.price(DECIMALS) > 0.0 { 1.0 / market.price(DECIMALS) } else { 0.0 },
            })
        });
        let on_its_way = keeper.book.in_flight.as_ref().map(|flight| {
            serde_json::json!({ "part": format!("{:?}", flight.part), "id": flight.id, "taken": flight.taken, "seconds": now().saturating_sub(flight.handed_at) })
        });
        serde_json::json!({
            "network": if self.network == NetworkType::Mainnet { "Mainnet" } else { "Testnet" },
            "read": keeper.read,
            "daa_score": keeper.wallet.state.daa_score,
            "address": keeper.wallet.public_address().to_string(),
            "token": keeper.token.to_string(),
            "terms": keeper.wallet.token(keeper.token).map(|descriptor| serde_json::json!({
                "ticker": descriptor.ticker, "decimals": descriptor.decimals, "supply": descriptor.supply.to_string(),
                "virtual_tokens": descriptor.virtual_tokens.to_string(), "virtual_coins": descriptor.virtual_coins.to_string(),
            })),
            "coins": format_amount(balance.public),
            "held": keeper.held().to_string(),
            "out": keeper.out().map(|out| out.to_string()),
            "market": market,
            "on_its_way": on_its_way,
            "handed_out": keeper.book.handed.len(),
            "requests": keeper.requests().len(),
            "fees_paid_at": keeper.book.fees_paid_at,
            // The token is handed to a private address as well as to a public one
            "hands_to_private": true,
        })
    }

    /// One hand-out, asked until it is done or the caller has waited long enough
    async fn hand_out(&self, ask: &Ask) -> Answer {
        let started = tokio::time::Instant::now();
        loop {
            let step = self.keeper.lock().await.hand_out(&self.rpc, ask, now()).await;
            match step {
                Ok(Step::Done(handed)) => {
                    return answer(
                        StatusCode::OK,
                        &serde_json::json!({ "done": true, "address": handed.address, "amount": handed.amount.to_string(),
                            "coins": handed.coins.to_string(), "token_tx": handed.token_tx, "coins_tx": handed.coins_tx }),
                    );
                }
                Ok(Step::Wait) if started.elapsed() >= ANSWERS_WITHIN => {
                    return answer(StatusCode::ACCEPTED, &serde_json::json!({ "done": false }));
                }
                Ok(Step::Wait) => tokio::time::sleep(Duration::from_secs(1)).await,
                Err(why) => return refused(&why),
            }
        }
    }
}

async fn question<T: for<'a> Deserialize<'a>>(request: Request<Incoming>) -> Option<T> {
    let body = Limited::new(request.into_body(), LONGEST_QUESTION).collect().await.ok()?;
    serde_json::from_slice(&body.to_bytes()).ok()
}

async fn serve(shared: Arc<Shared>, request: Request<Incoming>) -> Result<Answer, std::convert::Infallible> {
    let says = |status: StatusCode, error: &str| answer(status, &serde_json::json!({ "error": error }));
    let key = request.headers().get("x-keeper-key").map(|value| value.as_bytes().to_vec()).unwrap_or_default();
    if !same(&key, shared.key.as_bytes()) {
        return Ok(says(StatusCode::NOT_FOUND, "There is nothing here."));
    }
    let path = request.uri().path().trim_end_matches('/').to_owned();
    Ok(match (request.method().clone(), path.as_str()) {
        (Method::GET, "" | "/status") => answer(StatusCode::OK, &shared.status().await),
        (Method::POST, "/hand-out") => {
            #[derive(Deserialize)]
            struct Asked {
                reference: String,
                address: String,
                amount: String,
                #[serde(default)]
                coins: String,
            }
            let Some(asked) = question::<Asked>(request).await else {
                return Ok(says(StatusCode::BAD_REQUEST, "Send a reference, an address and an amount."));
            };
            let coins = if asked.coins.is_empty() { Some(0) } else { asked.coins.parse::<u64>().ok() };
            let (Ok(amount), Some(coins)) = (asked.amount.parse::<u64>(), coins) else {
                return Ok(says(StatusCode::BAD_REQUEST, "Amounts are whole numbers of the smallest unit, as text."));
            };
            shared.hand_out(&Ask { reference: asked.reference, address: asked.address, amount, coins }).await
        }
        (Method::POST, "/address") => {
            #[derive(Deserialize)]
            struct Asked {
                address: String,
            }
            let Some(asked) = question::<Asked>(request).await else {
                return Ok(says(StatusCode::BAD_REQUEST, "Send an address."));
            };
            let address = shared.keeper.lock().await.address(&asked.address);
            answer(StatusCode::OK, &serde_json::json!({ "ok": address.is_some(), "address": address }))
        }
        (Method::GET, "/requests") => {
            let keeper = shared.keeper.lock().await;
            answer(StatusCode::OK, &serde_json::json!({ "daa_score": keeper.wallet.state.daa_score, "requests": keeper.requests() }))
        }
        (Method::POST, "/requests/done") => {
            #[derive(Deserialize)]
            struct Asked {
                id: String,
            }
            let Some(asked) = question::<Asked>(request).await else {
                return Ok(says(StatusCode::BAD_REQUEST, "Send the id of the request."));
            };
            let was_there = shared.keeper.lock().await.dealt_with(&asked.id);
            answer(StatusCode::OK, &serde_json::json!({ "was_listed": was_there }))
        }
        (Method::GET, "/moves") => {
            let keeper = shared.keeper.lock().await;
            answer(StatusCode::OK, &serde_json::json!({ "moves": keeper.steps(MOST_MOVES) }))
        }
        (Method::POST, "/moves/taken") => {
            #[derive(Deserialize)]
            struct Asked {
                through: String,
            }
            let Some(asked) = question::<Asked>(request).await else {
                return Ok(says(StatusCode::BAD_REQUEST, "Send the id of the last move taken."));
            };
            let forgotten = shared.keeper.lock().await.steps_taken(&asked.through);
            answer(StatusCode::OK, &serde_json::json!({ "forgotten": forgotten }))
        }
        (Method::POST, "/fees") => match shared.keeper.lock().await.pay_fees(&shared.rpc, 1, now()).await {
            Ok(sent) => answer(StatusCode::OK, &serde_json::json!({ "sent": sent.map(|fees| fees.to_string()) })),
            Err(why) => refused(&why),
        },
        _ => says(StatusCode::NOT_FOUND, "There is nothing here."),
    })
}

/// Launches the token and its market, or says what it would
async fn launch(arguments: &[String]) {
    let [name, ticker, supply, coins, price, rest @ ..] = arguments else {
        stop("dahba-keeper launch <name> <ticker> <supply> <coins> <price> [go]");
    };
    let supply = tokens(supply.parse().unwrap_or_else(|_| stop("<supply> is whole tokens.")));
    let pool_coins = parse_amount(coins).filter(|sompi| *sompi > 0).unwrap_or_else(|| stop("<coins> is an amount of coins."));
    let price: f64 = price.parse().ok().filter(|price| *price > 0.0).unwrap_or_else(|| stop("<price> is tokens for one coin."));
    // The tokens the market counts that are not there: what its coins come to at the price
    let counted = (pool_coins as f64 / 100_000_000.0 * price * UNIT as f64).round();
    if !(1.0..9.0e18).contains(&counted) {
        stop("That price and those coins come to nothing, or to more than can be counted.");
    }
    let virtual_tokens = counted as u64;
    let (kind, id) = network();
    let mut wallet = Wallet::new(&phrase(), kind, State::default()).unwrap_or_else(|why| stop(&why.to_string()));
    // No block reward is the keeper's (see `Keeper::open`): it reads the blocks that hold a payment
    wallet.pass_over_rewards(true);
    println!("network: {id}");
    println!("the keeper's address: {}", wallet.public_address());
    println!("{name} ({ticker}), {DECIMALS} decimals: {} to the keeper", supply / UNIT);
    println!("the market: {} coins, counted as worth {} {ticker}", format_amount(pool_coins), virtual_tokens as f64 / UNIT as f64);
    println!("it starts at {:.9} {ticker} a coin", virtual_tokens as f64 / UNIT as f64 / (pool_coins as f64 / 100_000_000.0));
    if rest.first().map(String::as_str) != Some("go") {
        println!("Nothing was sent. The same with `go` at the end launches it.");
        return;
    }
    let rpc = node(id).await;
    let read = async |wallet: &mut Wallet| {
        while let Err(why) = wallet.sync(&rpc).await {
            eprintln!("the node does not answer: {why}");
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    };
    read(&mut wallet).await;
    println!("the keeper has {} coins", format_amount(wallet.balance().public));
    loop {
        let feerate = rpc.get_fee_estimate().await.unwrap_or_else(|why| stop(&why.to_string())).priority_bucket.feerate;
        let plan = wallet
            .plan_pool_launch(name, ticker, DECIMALS, supply, pool_coins, virtual_tokens, feerate)
            .unwrap_or_else(|why| stop(&why.to_string()));
        // Coins may have to move to where the launch needs them first
        let sent = match &plan.first {
            Some(first) => wallet.send(&rpc, first).await.map(|id| (id, false)),
            None => wallet.send_token(&rpc, &plan).await.map(|id| (id, true)),
        };
        let (sent, is_launch) = sent.unwrap_or_else(|why| stop(&format!("the node did not take it: {why}")));
        println!("sent {sent}");
        let landed = |wallet: &Wallet| match &plan.first {
            Some(first) => wallet.has_landed(first),
            None => wallet.has_landed_token(&plan),
        };
        while !landed(&wallet) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            read(&mut wallet).await;
        }
        if is_launch {
            println!("launched. KEEPER_TOKEN={}", plan.token);
            return;
        }
    }
}

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("new-phrase") => {
            let Some(file) = arguments.get(1) else { stop("dahba-keeper new-phrase <file>") };
            let phrase = new_phrase(24).unwrap_or_else(|why| stop(&why.to_string()));
            let made = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file);
            let mut made = made.unwrap_or_else(|why| stop(&format!("a new file, nothing is written over: {why}")));
            if let Err(why) = made.write_all(phrase.as_bytes()).and_then(|()| made.sync_all()) {
                stop(&format!("the file could not be written: {why}"));
            }
            let wallet = Wallet::new(&phrase, network().0, State::default()).unwrap_or_else(|why| stop(&why.to_string()));
            println!("{}", wallet.public_address());
            return;
        }
        Some("address") => {
            let wallet = Wallet::new(&phrase(), network().0, State::default()).unwrap_or_else(|why| stop(&why.to_string()));
            println!("{}", wallet.public_address());
            return;
        }
        Some("launch") => return launch(arguments.get(1..).unwrap_or_default()).await,
        Some(other) => stop(&format!("dahba-keeper [address | new-phrase <file> | launch ...], not {other}")),
        None => {}
    }

    let key = env::var("KEEPER_KEY").unwrap_or_default();
    if key.len() < 32 {
        stop("KEEPER_KEY must be 32 letters or more.");
    }
    let token: Hash = setting("KEEPER_TOKEN", "").parse().unwrap_or_else(|_| stop("KEEPER_TOKEN must be the token's id."));
    let (kind, id) = network();
    let dir = PathBuf::from(setting("KEEPER_DIR", "/data/keeper"));
    let listen: SocketAddr =
        setting("KEEPER_LISTEN", "127.0.0.1:8091").parse().unwrap_or_else(|_| stop("KEEPER_LISTEN is an address and a port."));
    let most = tokens(number::<u64>("KEEPER_MOST", "100000"));
    let fees_every = number::<u64>("KEEPER_FEES_EVERY_HOURS", "24").max(1).saturating_mul(3600);
    let fees_least = tokens(number::<u64>("KEEPER_FEES_LEAST", "1"));
    let keeper = Keeper::open(&phrase(), kind, token, most, &dir).unwrap_or_else(|why| stop(&why.to_string()));
    println!("the keeper's address: {}; the token: {token}; on {id}", keeper.wallet.public_address());
    let rpc = node(id).await;
    let shared = Arc::new(Shared { keeper: Mutex::new(keeper), rpc, key, network: kind, fees_every, fees_least });

    // Follows the chain while nobody asks: settles what is on its way, and has the fees paid out
    // when it is time
    tokio::spawn({
        let shared = shared.clone();
        async move {
            let mut said = String::new();
            loop {
                {
                    let mut keeper = shared.keeper.lock().await;
                    let at = now();
                    let settled = keeper.settle(&shared.rpc, at).await;
                    let says = match &settled {
                        Ok(_) => format!("the chain is read: {} requests listed", keeper.requests().len()),
                        Err(why) => format!("not settled: {why}"),
                    };
                    if says != said {
                        println!("{says}");
                        said = says;
                    }
                    let due = at.saturating_sub(keeper.book.fees_paid_at) >= shared.fees_every;
                    if matches!(settled, Ok(true)) && due {
                        match keeper.pay_fees(&shared.rpc, shared.fees_least, at).await {
                            Ok(Some(fees)) => println!("the market's fees are on their way to the platform: {fees}"),
                            Ok(None) => {}
                            Err(why) => eprintln!("the fees were not paid out: {why}"),
                        }
                    }
                }
                tokio::time::sleep(READS_EVERY).await;
            }
        }
    });

    let listener = TcpListener::bind(listen).await.unwrap_or_else(|why| stop(&format!("KEEPER_LISTEN is not free: {why}")));
    println!("answering on {listen}");
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let shared = shared.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| serve(shared.clone(), request));
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}
