//! The reader of launched tokens' markets, as a program: a wallet that owns nothing follows the
//! chain through a node, every move of every market is written down, and an open door answers
//! from it. Nobody has to be asked twice: what changes is said on a line that stays open.
//!
//!   GET /health                     {"ok": whether the chain was read within the last minute}
//!   GET /tokens                     every launched token with its market, and what a day did to it
//!   GET /trades?token=<id>&most=50  a token's newest trades, newest first
//!   GET /chart/config | /chart/time | /chart/symbols?symbol=<id>
//!   GET /chart/history?symbol=<id>&resolution=1&from=..&to=..&countback=..
//!                                   the bars of a token's chart, in TradingView's "UDF" shape:
//!                                   coins for one whole token, volume in coins
//!   GET /live                       a line that stays open (text/event-stream): `token` with a
//!                                   token's row whenever it changes or is new, `trade` with
//!                                   every trade, `again` when what was said no longer holds
//!                                   (trades left the chain, or the line fell behind): the
//!                                   listener reads everything again
//!
//!   READER_NETWORK       mainnet or testnet (devnet: a network of one machine)      mainnet
//!   READER_NODE          the node's wallet port                  ws://127.0.0.1:27110
//!   READER_DIR           where it keeps what it read and wrote   /data/reader
//!   READER_LISTEN        where it answers                        0.0.0.0:8093
//!   READER_ASKER_HEADER  the header that names who asks, behind a proxy that sets it (none)
//!
//! Its wallet's phrase is made at the first start and kept in READER_DIR. Nothing is ever sent
//! to it and it sends nothing: it is only what reads the chain.

use dahba_reader::{Book, MOST_BARS, Move, RESOLUTIONS, Taken, is_launched, seconds_of};
use dahba_wallet::{
    Market, State, Wallet, format_amount, new_phrase,
    token::{Descriptor, PLATFORM_FEE_BPS, format_units},
};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body, Bytes, Frame, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_hashes::Hash;
use kaspa_txscript::extract_script_pub_key_address;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    convert::Infallible,
    env, fs,
    io::Write,
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    process::exit,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc},
};

/// How often the chain is read: a trade is on the page within this of when the node has it
const READS_EVERY: Duration = Duration::from_millis(500);
/// How often what the wallet read is written down. It can always be read off the chain again.
const SAVES_EVERY: Duration = Duration::from_secs(30);
/// A line nothing is said on is cut by what is in between: this often it says that it is there
const BEAT: Duration = Duration::from_secs(25);
/// The most open lines, in all and for one asker
const MOST_LINES: usize = 5_000;
const MOST_LINES_EACH: usize = 8;
/// The most trades one answer lists
const MOST_TRADES: usize = 500;

fn stop(why: &str) -> ! {
    eprintln!("{why}");
    exit(2)
}

fn setting(name: &str, default: &str) -> String {
    env::var(name).ok().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| default.to_owned())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

fn network() -> (NetworkType, NetworkId) {
    match setting("READER_NETWORK", "mainnet").to_lowercase().as_str() {
        "testnet" => (NetworkType::Testnet, NetworkId::with_suffix(NetworkType::Testnet, 10)),
        "mainnet" => (NetworkType::Mainnet, NetworkId::new(NetworkType::Mainnet)),
        "devnet" => (NetworkType::Devnet, NetworkId::new(NetworkType::Devnet)),
        _ => stop("READER_NETWORK is mainnet or testnet."),
    }
}

/// The phrase of the wallet that reads: made once, kept beside what it read
fn phrase(dir: &Path) -> String {
    let file = dir.join("phrase");
    if let Ok(phrase) = fs::read_to_string(&file) {
        return phrase.trim().to_owned();
    }
    let phrase = new_phrase(12).unwrap_or_else(|why| stop(&why.to_string()));
    let made = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file);
    let mut made = made.unwrap_or_else(|why| stop(&format!("{} could not be made: {why}", file.display())));
    if let Err(why) = made.write_all(phrase.as_bytes()).and_then(|()| made.sync_all()) {
        stop(&format!("{} could not be written: {why}", file.display()));
    }
    phrase
}

/// One launched token as the door hands it out. Amounts are texts, in whole coins or tokens,
/// under the names a wallet gives a site for the same things.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Row {
    id: String,
    name: String,
    ticker: String,
    decimals: u8,
    supply: String,
    /// The address that launched it
    creator: Option<String>,
    /// What a trade leaves in the market for the creator and for the platform, in percent
    creator_fee: f64,
    platform_fee: f64,
    /// Coins for one whole token, and for the whole supply
    price: f64,
    market_cap: f64,
    /// The coins that trade in the market, the fees it owes, the tokens in it
    coins: String,
    fees: String,
    in_market: String,
    /// The hash of more to know about the token; zeros for nothing
    extra: String,
    /// When the reader first knew of it, in milliseconds since 1970: its launch, to the second,
    /// for a token launched while the reader ran
    launched: u64,
    /// The last day: the coins its trades moved, how many they were, and the price a day ago
    volume_day: String,
    trades_day: usize,
    price_day_ago: Option<f64>,
    /// When it last traded
    traded: Option<u64>,
}

/// What the door answers from: made anew whenever the chain was read and something changed
#[derive(Default)]
struct Shown {
    rows: Vec<Row>,
    /// How each token counts, for the amounts of its trades
    decimals: HashMap<String, u8>,
    daa_score: u64,
}

struct Shared {
    network: NetworkType,
    shown: RwLock<Shown>,
    book: Mutex<Book>,
    /// What is said on the open lines: an event whole, as it goes out
    says: broadcast::Sender<Arc<str>>,
    /// The open lines of each asker
    lines: Mutex<HashMap<String, usize>>,
    /// When the chain was last read, in milliseconds since 1970
    read_at: AtomicU64,
    asker_header: Option<String>,
}

fn percent(bps: u16) -> f64 {
    f64::from(bps) / 100.0
}

fn row(wallet: &Wallet, book: &Book, id: Hash, descriptor: &Descriptor, market: &Market, launched: u64, network: NetworkType) -> Row {
    let token = id.to_string();
    let price = market.price(descriptor.decimals);
    let supply = descriptor.supply as f64 / 10f64.powi(i32::from(descriptor.decimals));
    let creator = wallet.creator_script(id).and_then(|script| extract_script_pub_key_address(&script, network.into()).ok());
    let day = book.day(&token, now());
    Row {
        name: descriptor.name.clone(),
        ticker: descriptor.ticker.clone(),
        decimals: descriptor.decimals,
        supply: descriptor.format(descriptor.supply),
        creator: creator.map(|address| address.to_string()),
        creator_fee: percent(descriptor.creator_fee_bps),
        platform_fee: percent(PLATFORM_FEE_BPS),
        price,
        market_cap: price * supply,
        coins: format_amount(market.reserve()),
        fees: format_amount(market.fees),
        in_market: descriptor.format(market.tokens),
        extra: descriptor.extra.iter().map(|byte| format!("{byte:02x}")).collect(),
        launched,
        volume_day: format_amount(day.volume),
        trades_day: day.trades,
        price_day_ago: day.price_then,
        traded: book.trades(&token, 1).first().map(|trade| trade.time),
        id: token,
    }
}

fn trade_view(trade: &Move, decimals: u8) -> serde_json::Value {
    serde_json::json!({
        "id": trade.id, "token": trade.token, "time": trade.time, "side": trade.side,
        "tokens": format_units(trade.tokens, decimals), "coins": format_amount(trade.coins), "price": trade.price,
    })
}

fn event(name: &str, data: &serde_json::Value) -> Arc<str> {
    Arc::from(format!("event: {name}\ndata: {data}\n\n"))
}

/// When each token was first known, kept beside the book
struct Known {
    file: PathBuf,
    since: HashMap<String, u64>,
}

impl Known {
    fn open(dir: &Path) -> Self {
        let file = dir.join("tokens.json");
        let since = fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Self { file, since }
    }

    fn save(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.since) {
            let fresh = self.file.with_extension("json.new");
            if fs::write(&fresh, bytes).and_then(|()| fs::rename(&fresh, &self.file)).is_err() {
                eprintln!("{} could not be written", self.file.display());
            }
        }
    }
}

/// Follows the chain for good: reads it, writes every new move down, and says what changed
async fn follow(shared: Arc<Shared>, mut wallet: Wallet, rpc: KaspaRpcClient, dir: PathBuf) {
    let mut known = Known::open(&dir);
    let mut said = String::new();
    let mut saved = Instant::now();
    let mut unsaved = false;
    let mut first = true;
    loop {
        let read = wallet.sync(&rpc).await;
        let says = match &read {
            Ok(_) => "the chain is read".to_owned(),
            Err(why) => format!("the chain is not read: {why}"),
        };
        if says != said {
            println!("{says}");
            said = says;
        }
        if let Ok(changed) = read {
            shared.read_at.store(now(), Ordering::Relaxed);
            unsaved |= changed;
            // The moves the wallet kept go into the book, and out of the wallet
            let steps = wallet.steps().to_vec();
            let mut trades = Vec::new();
            // Moves that were written down left the chain: the pages read everything again
            let mut left = false;
            if !steps.is_empty() {
                let mut book = shared.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                for step in &steps {
                    let Some(one) = wallet
                        .token(step.token)
                        .and_then(|descriptor| Move::of(step, descriptor).map(|one| (one, descriptor.decimals)))
                    else {
                        continue;
                    };
                    match book.take(one.0.clone()) {
                        Ok(Taken::Known) => {}
                        Ok(Taken::Instead(count)) => {
                            println!("{count} moves of {} left the chain", one.0.token);
                            left = true;
                            trades.push(one);
                        }
                        Ok(Taken::Added) => trades.push(one),
                        Err(why) => eprintln!("a move could not be written down: {why}"),
                    }
                }
                drop(book);
                wallet.forget_steps(steps.len());
                unsaved = true;
            }
            if changed || first || !steps.is_empty() {
                first = false;
                let at = now();
                let mut fresh = Shown { daa_score: wallet.state.daa_score, ..Shown::default() };
                let mut new_known = false;
                {
                    let book = shared.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    for (id, descriptor, market) in wallet.markets().iter().filter(|(_, descriptor, _)| is_launched(descriptor)) {
                        let token = id.to_string();
                        let launched = *known.since.entry(token.clone()).or_insert_with(|| {
                            new_known = true;
                            book.first_at(&token).map_or(at, |first| first.min(at))
                        });
                        fresh.decimals.insert(token, descriptor.decimals);
                        fresh.rows.push(row(&wallet, &book, *id, descriptor, market, launched, shared.network));
                    }
                }
                if new_known {
                    known.save();
                }
                // Said: every row that is new or reads differently, then the trades
                {
                    let mut shown = shared.shown.write().unwrap_or_else(|poisoned| poisoned.into_inner());
                    for row in &fresh.rows {
                        if shown.rows.iter().find(|was| was.id == row.id) != Some(row) {
                            let _ = shared.says.send(event("token", &serde_json::to_value(row).unwrap_or_default()));
                        }
                    }
                    *shown = fresh;
                    for (trade, decimals) in &trades {
                        if trade.is_trade() {
                            let _ = shared.says.send(event("trade", &trade_view(trade, *decimals)));
                        }
                    }
                    if left {
                        let _ = shared.says.send(Arc::from("event: again\ndata: {}\n\n"));
                    }
                }
            }
            if unsaved && (saved.elapsed() >= SAVES_EVERY || !steps.is_empty()) {
                match bincode::serialize(&wallet.state) {
                    Ok(bytes) => {
                        let fresh = dir.join("wallet.state.new");
                        if let Err(why) = fs::write(&fresh, bytes).and_then(|()| fs::rename(&fresh, dir.join("wallet.state"))) {
                            eprintln!("what was read could not be written down: {why}");
                        }
                    }
                    Err(why) => eprintln!("what was read could not be written down: {why}"),
                }
                saved = Instant::now();
                unsaved = false;
            }
        }
        tokio::time::sleep(READS_EVERY).await;
    }
}

/// The body of an open line: whatever is put into its channel, for as long as the other side reads
struct Line {
    from: mpsc::Receiver<Bytes>,
}

impl Body for Line {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.from.poll_recv(context).map(|said| said.map(|bytes| Ok(Frame::data(bytes))))
    }
}

type Answer = Response<BoxBody<Bytes, Infallible>>;

fn open_to_all(response: &mut Answer) {
    response.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
}

fn answer(status: StatusCode, body: &serde_json::Value) -> Answer {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())).boxed());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    open_to_all(&mut response);
    response
}

fn refused(status: StatusCode, why: &str) -> Answer {
    answer(status, &serde_json::json!({ "error": why }))
}

/// What a question names after its `?`
fn asked(request: &Request<Incoming>, name: &str) -> Option<String> {
    request.uri().query()?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (key == name).then(|| value.to_owned())
    })
}

/// A token's id as the reader writes it, where that is what was given
fn token_of(text: &str) -> Option<String> {
    (text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))).then(|| text.to_owned())
}

impl Shared {
    fn tokens(&self) -> serde_json::Value {
        let shown = self.shown.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        serde_json::json!({
            "network": if self.network == NetworkType::Mainnet { "Mainnet" } else { "Testnet" },
            "daa_score": shown.daa_score,
            "tokens": shown.rows,
        })
    }

    fn decimals(&self, token: &str) -> Option<u8> {
        self.shown.read().unwrap_or_else(|poisoned| poisoned.into_inner()).decimals.get(token).copied()
    }

    fn symbol(&self, token: &str) -> Option<serde_json::Value> {
        let shown = self.shown.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        let row = shown.rows.iter().find(|row| row.id == token)?;
        let names: Vec<&str> = RESOLUTIONS.iter().map(|(name, _)| *name).collect();
        Some(serde_json::json!({
            "name": format!("{}/DAH", row.ticker), "ticker": row.id, "description": row.name,
            "type": "crypto", "format": "price", "session": "24x7", "timezone": "Etc/UTC",
            "exchange": "Purity", "listed_exchange": "Purity",
            // A token is a small part of a coin: twelve places
            "minmov": 1, "pricescale": 1_000_000_000_000u64,
            "has_intraday": true, "has_daily": true, "has_weekly_and_monthly": false,
            "supported_resolutions": names, "volume_precision": 2, "data_status": "streaming",
        }))
    }

    /// An open line for this asker, where there is room for one
    fn line(self: &Arc<Self>, asker: String) -> Answer {
        {
            let mut lines = self.lines.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let all: usize = lines.values().sum();
            let theirs = lines.entry(asker.clone()).or_insert(0);
            if all >= MOST_LINES || *theirs >= MOST_LINES_EACH {
                return refused(StatusCode::TOO_MANY_REQUESTS, "Too many open lines.");
            }
            *theirs = theirs.saturating_add(1);
        }
        let (to, from) = mpsc::channel::<Bytes>(64);
        let mut says = self.says.subscribe();
        let shared = self.clone();
        tokio::spawn(async move {
            // The page asks again two seconds after a line broke
            let mut open = to.send(Bytes::from_static(b"retry: 2000\n\n")).await.is_ok();
            while open {
                let next = tokio::time::timeout(BEAT, says.recv()).await;
                let bytes = match next {
                    Ok(Ok(said)) => Bytes::copy_from_slice(said.as_bytes()),
                    // It fell behind what was said: the page reads everything again
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => Bytes::from_static(b"event: again\ndata: {}\n\n"),
                    Ok(Err(broadcast::error::RecvError::Closed)) => break,
                    Err(_) => Bytes::from_static(b": still here\n\n"),
                };
                open = to.send(bytes).await.is_ok();
            }
            let mut lines = shared.lines.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match lines.get_mut(&asker) {
                Some(theirs) if *theirs > 1 => *theirs = theirs.saturating_sub(1),
                _ => {
                    lines.remove(&asker);
                }
            }
        });
        let mut response = Response::new(Line { from }.boxed());
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        open_to_all(&mut response);
        response
    }
}

async fn serve(shared: Arc<Shared>, peer: SocketAddr, request: Request<Incoming>) -> Result<Answer, Infallible> {
    if request.method() == Method::OPTIONS {
        let mut response = Response::new(Full::new(Bytes::new()).boxed());
        *response.status_mut() = StatusCode::NO_CONTENT;
        let headers = response.headers_mut();
        headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET"));
        headers.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("86400"));
        open_to_all(&mut response);
        return Ok(response);
    }
    if request.method() != Method::GET {
        return Ok(refused(StatusCode::METHOD_NOT_ALLOWED, "Nothing is here."));
    }
    let token = |name: &str| asked(&request, name).as_deref().and_then(token_of);
    let number = |name: &str| asked(&request, name).and_then(|text| text.parse::<u64>().ok());
    Ok(match request.uri().path() {
        "/health" => {
            let ok = now().saturating_sub(shared.read_at.load(Ordering::Relaxed)) < 60_000;
            answer(if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE }, &serde_json::json!({ "ok": ok }))
        }
        "/tokens" => answer(StatusCode::OK, &shared.tokens()),
        "/trades" => match token("token").and_then(|token| shared.decimals(&token).map(|decimals| (token, decimals))) {
            Some((token, decimals)) => {
                let most = number("most").map_or(50, |most| usize::try_from(most).unwrap_or(MOST_TRADES)).clamp(1, MOST_TRADES);
                let book = shared.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let trades: Vec<serde_json::Value> =
                    book.trades(&token, most).into_iter().map(|trade| trade_view(trade, decimals)).collect();
                answer(StatusCode::OK, &serde_json::json!({ "trades": trades }))
            }
            None => refused(StatusCode::NOT_FOUND, "No token by that id trades here."),
        },
        "/chart/config" => answer(
            StatusCode::OK,
            &serde_json::json!({
                "supported_resolutions": RESOLUTIONS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                "supports_search": false, "supports_group_request": false, "supports_marks": false,
                "supports_timescale_marks": false, "supports_time": true,
            }),
        ),
        "/chart/time" => answer(StatusCode::OK, &serde_json::json!(now() / 1000)),
        "/chart/symbols" => match token("symbol").and_then(|token| shared.symbol(&token)) {
            Some(symbol) => answer(StatusCode::OK, &symbol),
            None => refused(StatusCode::NOT_FOUND, "No token by that id trades here."),
        },
        "/chart/history" => {
            let seconds = asked(&request, "resolution").as_deref().and_then(seconds_of);
            match (token("symbol"), seconds) {
                (Some(token), Some(seconds)) => {
                    let countback =
                        number("countback").filter(|count| *count > 0).map(|count| usize::try_from(count).unwrap_or(MOST_BARS));
                    let book = shared.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let bars = book.bars(&token, seconds, number("from").unwrap_or(0), number("to").unwrap_or(0), countback);
                    answer(StatusCode::OK, &serde_json::to_value(bars).unwrap_or_default())
                }
                _ => answer(StatusCode::OK, &serde_json::json!({ "s": "no_data" })),
            }
        }
        "/live" => {
            let named =
                shared.asker_header.as_deref().and_then(|name| request.headers().get(name)).and_then(|value| value.to_str().ok());
            shared.line(named.map_or_else(|| peer.ip().to_string(), str::to_owned))
        }
        _ => refused(StatusCode::NOT_FOUND, "Nothing is here."),
    })
}

#[tokio::main]
async fn main() {
    let (kind, id) = network();
    let dir = PathBuf::from(setting("READER_DIR", "/data/reader"));
    let listen: SocketAddr =
        setting("READER_LISTEN", "0.0.0.0:8093").parse().unwrap_or_else(|_| stop("READER_LISTEN is an address and a port."));
    fs::create_dir_all(&dir).unwrap_or_else(|why| stop(&format!("READER_DIR cannot be used: {why}")));
    let mut book = Book::open(&dir).unwrap_or_else(|why| stop(&format!("the book does not open: {why}")));
    let state = fs::read(dir.join("wallet.state")).ok().and_then(|bytes| bincode::deserialize::<State>(&bytes).ok());
    if state.is_none() && !book.is_empty() {
        // The chain is read from its start again: every move comes again, in its order
        println!("what was read is gone: the book is written anew from the chain");
        book.clear().unwrap_or_else(|why| stop(&format!("the book could not be emptied: {why}")));
    }
    let mut wallet = Wallet::new(&phrase(&dir), kind, state.unwrap_or_default()).unwrap_or_else(|why| stop(&why.to_string()));
    // Nothing is this wallet's own: it passes over the blocks that hold rewards and nothing else,
    // and it is told to keep the moves of every market
    wallet.pass_over_rewards(true);
    wallet.keep_steps();

    let node = setting("READER_NODE", "ws://127.0.0.1:27110");
    let rpc = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(node.as_str()), None, Some(id), None)
        .unwrap_or_else(|why| stop(&format!("READER_NODE is not a node's address: {why}")));
    // The node may start after the reader: the client goes on trying, and a question meanwhile fails
    let options = ConnectOptions { block_async_connect: false, strategy: ConnectStrategy::Retry, ..Default::default() };
    if let Err(why) = rpc.connect(Some(options)).await {
        stop(&format!("the connection to the node could not be set up: {why}"));
    }

    let (says, _) = broadcast::channel(1024);
    let shared = Arc::new(Shared {
        network: kind,
        shown: RwLock::new(Shown::default()),
        book: Mutex::new(book),
        says,
        lines: Mutex::new(HashMap::new()),
        read_at: AtomicU64::new(0),
        asker_header: env::var("READER_ASKER_HEADER").ok().filter(|name| !name.is_empty()),
    });
    println!("reading {id} through {node}");
    tokio::spawn(follow(shared.clone(), wallet, rpc, dir));

    let listener = TcpListener::bind(listen).await.unwrap_or_else(|why| stop(&format!("READER_LISTEN is not free: {why}")));
    println!("answering on {listen}");
    loop {
        let Ok((stream, peer)) = listener.accept().await else { continue };
        let shared = shared.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| serve(shared.clone(), peer, request));
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
        });
    }
}
