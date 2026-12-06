//! The Dahba wallet for browsers.
//!
//! The same wallet engine as the desktop app, built as WebAssembly. It runs in a web worker and
//! talks to a Dahba node over wRPC (a WebSocket). The page gives it two things: somewhere to keep
//! what it saves, and a way to say that something changed. It answers the same commands as the
//! desktop app's backend, with the same answers, so that the same screens run on both.
//!
//! What is saved is encrypted with the wallet's password before it leaves this code, and the seed
//! phrase is never sent anywhere.

#![cfg(target_arch = "wasm32")]

use async_lock::Mutex;
use dahba_wallet::{
    Destination, Line, MAX_SPENDS, Market, MarketMove, Pace, Plan, Source, State, Terms, TokenPlan, Unsealed, Vault, Wallet,
    format_amount, new_phrase, parse_amount,
    token::{Descriptor, PLATFORM_FEE_BPS},
};
use js_sys::{Date, Uint8Array};
use kaspa_consensus_core::{
    network::{NetworkId, NetworkType},
    tx::{Transaction, TransactionId},
};
use kaspa_hashes::Hash;
use kaspa_notify::{
    listener::ListenerId,
    scope::{Scope, VirtualDaaScoreChangedScope},
};
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::extract_script_pub_key_address;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use wasm_bindgen::prelude::*;
use web_time::Instant;
use workflow_core::task::sleep;

#[cfg(feature = "threads")]
pub use wasm_bindgen_rayon::init_thread_pool;

#[wasm_bindgen]
extern "C" {
    /// The browser's console, for a failure nothing else can report
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// What the page keeps for the wallet: its file (the seed phrase, encrypted) ...
const WALLET_KEY: &str = "wallet";
/// ... what it already read from the chain (encrypted too), one per network ...
const CACHE_KEY: &str = "cache-3";
/// ... and its settings
const SETTINGS_KEY: &str = "settings";

/// The page is told about changes with this event and then asks for the overview again
const CHANGED: &str = "wallet-changed";
const SEND_PROGRESS: &str = "send-progress";

/// The least time between two looks at the chain. Every look is a question over the network.
const SETTLE: Duration = Duration::from_millis(1000);
/// How long a new seed phrase waits for the node to say where the chain is
const NEWEST_WAIT: Duration = Duration::from_millis(1500);
/// The node tells of every block. Should that ever fail, the wallet still looks this often.
const FALLBACK: Duration = Duration::from_secs(5);
/// How many blocks behind the newest one the wallet reads while blocks arrive: three seconds'
/// worth. See `dahba_wallet::Pace`.
const STAYS_BEHIND: u64 = 30;
const CHAIN_IS_STILL_AFTER: Duration = Duration::from_secs(4);
/// A newest block this old by its own time, found when a wallet is opened, means the chain is
/// standing still
const TIP_IS_OLD_AFTER_MS: u64 = 60_000;
/// How far the node's newest block may be ahead of what the wallet last read up to before the
/// wallet counts as behind
const BEHIND_AFTER: u64 = 80;
/// While a wallet catches up, what it read so far is saved this often; and when it locks
const CACHE_INTERVAL: Duration = Duration::from_secs(10);
/// Once caught up, what it read is saved with every change, but not more often than this
const SAVE_AT_MOST_EVERY: Duration = Duration::from_secs(3);
/// How long the background combining waits for its last transaction to show up on the chain
const COMBINE_PATIENCE: Duration = Duration::from_secs(600);
/// A proof cannot be put aside for another, so a payment asked for during a combining waits for
/// it. After a payment was priced or sent, combining holds off this long: whoever pays once
/// often pays again.
const COMBINE_HOLDS_OFF: Duration = Duration::from_secs(60);
/// A browser wallet always has a password: what a page stores can be read by anyone who gets to the browser's files
const SHORTEST_PASSWORD: usize = 8;

/// How many times a trade is worked out again on a newer market when the one it was built on is
/// gone by the time the node hears of it
const TRADE_TRIES: usize = 4;

const LOCKED: &str = "The wallet is locked.";

type CommandResult<T> = Result<T, String>;

fn text(err: impl ToString) -> String {
    err.to_string()
}

fn js_text(err: JsValue) -> String {
    err.as_string().or_else(|| js_sys::Error::from(err).message().as_string()).unwrap_or_else(|| "The browser refused.".into())
}

#[wasm_bindgen]
extern "C" {
    /// What the page gives the wallet: storage, and a way to tell the screens something
    pub type Host;

    /// The bytes kept under a name, or `undefined`
    #[wasm_bindgen(method, catch)]
    async fn load(this: &Host, key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn save(this: &Host, key: &str, bytes: Uint8Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn remove(this: &Host, key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method)]
    fn emit(this: &Host, event: &str, payload: JsValue);
}

impl Host {
    async fn read(&self, key: &str) -> Option<Vec<u8>> {
        let value = self.load(key).await.ok()?;
        value.dyn_into::<Uint8Array>().ok().map(|bytes| bytes.to_vec())
    }

    async fn write(&self, key: &str, bytes: &[u8]) -> CommandResult<()> {
        self.save(key, Uint8Array::from(bytes)).await.map(|_| ()).map_err(js_text)
    }

    fn tell(&self, event: &str, payload: &impl Serialize) {
        self.emit(event, to_js(payload).unwrap_or(JsValue::NULL));
    }

    fn changed(&self) {
        self.emit(CHANGED, JsValue::NULL);
    }
}

fn to_js(value: &impl Serialize) -> CommandResult<JsValue> {
    value.serialize(&serde_wasm_bindgen::Serializer::json_compatible()).map_err(text)
}

struct Session {
    wallet: Wallet,
    vault: Vault,
    saved: Instant,
    /// The blue score of the node's newest block when the wallet last read all there was for it
    read_to: Option<u64>,
    pace: Pace,
}

impl Session {
    fn new(mut wallet: Wallet, vault: Vault) -> Self {
        wallet.stay_behind(STAYS_BEHIND);
        Self { wallet, vault, saved: Instant::now(), read_to: None, pace: Pace::new(STAYS_BEHIND, CHAIN_IS_STILL_AFTER) }
    }
}

#[derive(Serialize, Deserialize)]
struct WalletFile {
    phrase: String,
}

#[derive(Serialize)]
struct Status {
    has_wallet: bool,
    unlocked: bool,
    has_password: bool,
}

#[derive(Serialize)]
struct ActivityRow {
    id: String,
    kind: &'static str,
    #[serde(rename = "type")]
    name: &'static str,
    direction: &'static str,
    amount: String,
    private: bool,
    time: u64,
}

impl From<Line> for ActivityRow {
    fn from(line: Line) -> Self {
        Self {
            id: line.transaction_id.to_string(),
            kind: line.kind.words(),
            name: line.kind.name(),
            direction: line.kind.direction(),
            amount: format_amount(line.amount),
            private: line.private,
            time: line.time,
        }
    }
}

/// Lines of the wallet's history, newest first, and whether it holds more of the kinds asked for
#[derive(Serialize)]
struct Transactions {
    rows: Vec<ActivityRow>,
    more: bool,
}

/// The most lines one answer carries
const TRANSACTIONS_AT_MOST: usize = 2_000;
/// How many of the newest payments the overview carries, without mining rewards and the wallet's
/// own combinings. The screens see in them that a payment has landed; the list of transactions is
/// asked for by itself.
const RECENT_PAYMENTS: usize = 200;

fn history_rows(state: &State, kinds: &[String], limit: usize) -> Transactions {
    let (lines, more) = state.history_named(kinds, limit.clamp(1, TRANSACTIONS_AT_MOST));
    Transactions { rows: lines.into_iter().map(ActivityRow::from).collect(), more }
}

#[derive(Serialize)]
struct Overview {
    total: String,
    public: String,
    public_spendable: String,
    private: String,
    private_spendable: String,
    private_pieces: usize,
    pieces_per_payment: usize,
    auto_combine: bool,
    combining: bool,
    public_address: String,
    private_address: String,
    activity: Vec<ActivityRow>,
    network: &'static str,
    test: bool,
    blocks: u64,
    peers: usize,
    up_to_date: bool,
    /// How much of the chain the wallet has read, from 0 to 1. Not there while that is not known.
    read_part: Option<f64>,
}

#[derive(Serialize, Deserialize)]
struct Settings {
    auto_combine: bool,
}

#[derive(Clone, Serialize)]
struct SendProgress {
    done: usize,
    total: usize,
}

#[derive(Serialize)]
struct Combined {
    id: String,
    amount: String,
    fee: String,
}

#[derive(Serialize)]
struct Quote {
    transactions: usize,
    fee: String,
    total: String,
    to_private: bool,
}

/// One token that trades in a market, and what the wallet holds of it
#[derive(Serialize)]
struct TokenRow {
    id: String,
    name: String,
    ticker: String,
    decimals: u8,
    /// In whole tokens, as text, like every amount of the token here
    supply: String,
    /// The address that launched it, where the wallet knows it
    creator: Option<String>,
    /// Whether this wallet launched it
    mine: bool,
    /// What a trade leaves in the market for the creator and for the platform, in percent
    creator_fee: f64,
    platform_fee: f64,
    /// Coins for one whole token
    price: f64,
    /// The price of the whole supply, in coins
    market_cap: f64,
    /// The coins that trade in the market, the fees it owes, the tokens in it
    coins: String,
    fees: String,
    in_market: String,
    /// What the wallet holds of it in public
    held: String,
    /// The hash of more to know about the token; zeros for nothing
    extra: String,
}

#[derive(Serialize)]
struct TokensAnswer {
    /// Whether this network has tokens, and the wallet has read enough of the chain to show them
    on: bool,
    /// The network the wallet is on, as the wallet's own screens name it
    network: &'static str,
    /// The coins the wallet can trade with right now: its public balance
    coins: String,
    tokens: Vec<TokenRow>,
}

/// A trade as it would go through right now
#[derive(Serialize)]
struct TradeQuote {
    side: &'static str,
    ticker: String,
    /// Tokens bought or sold
    tokens: String,
    /// Coins paid into the market, its fee included, or got out of it, its fee taken off
    coins: String,
    /// The coins that buy the tokens, or that the tokens fetch: the above without the market's fee
    traded: String,
    /// The fee the trade leaves in the market
    market_fee: String,
    network_fee: String,
    /// The coin a new holding sits on, which comes back when the holding is sold: "1" where the
    /// trade makes a holding, "-1" where it ends one, else "0"
    under: String,
    /// What the wallet's coins go down by in all (a buy) or up by (a sale)
    total: String,
    /// Coins for one whole token in this trade, and in the market after it
    price: f64,
    price_after: f64,
}

#[derive(Serialize)]
struct Traded {
    id: String,
    tokens: String,
    coins: String,
}

/// What a launch costs
#[derive(Serialize)]
struct LaunchQuote {
    /// The coins that go into the market for good
    coins: String,
    network_fee: String,
    /// The creator's own first buy, where one was asked for: what it pays and what it gets
    buy: Option<TradeQuote>,
    /// What the wallet's coins go down by in all
    total: String,
    /// What the whole supply is worth at the start, in coins
    market_cap: f64,
    supply: String,
}

#[derive(Serialize)]
struct Launched {
    /// The token's id
    token: String,
    id: String,
}

#[derive(Serialize)]
struct PayoutQuote {
    ticker: String,
    platform: String,
    creator: String,
    network_fee: String,
}

/// What a command comes with. Every command uses a few of these.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Arguments {
    words: Option<usize>,
    phrase: Option<String>,
    password: Option<String>,
    from: Option<String>,
    to: Option<String>,
    amount: Option<String>,
    fee: Option<String>,
    on: Option<bool>,
    /// A token's id
    token: Option<String>,
    /// "buy" or "sell"
    side: Option<String>,
    /// The least a trade may bring for it to go out: tokens for a buy, coins for a sale
    least: Option<String>,
    name: Option<String>,
    ticker: Option<String>,
    /// The creator's part of every trade, in percent
    creator_fee: Option<String>,
    /// The hash of more to know about a token being launched, as 64 hex digits
    extra: Option<String>,
    /// What the whole supply of a token being launched is worth at the start, in coins
    market_cap: Option<String>,
    kinds: Option<Vec<String>>,
    limit: Option<usize>,
}

/// A fee in percent, with at most two decimals, as hundredths of a percent
fn parse_percent(text: &str) -> Option<u16> {
    let hundredths = parse_amount(text)?;
    (hundredths % 1_000_000 == 0).then(|| u16::try_from(hundredths / 1_000_000).ok()).flatten()
}

/// A network as the screens name it
fn network_name(network: NetworkType) -> &'static str {
    match network {
        NetworkType::Mainnet => "Mainnet",
        _ => "Testnet",
    }
}

fn percent(bps: u16) -> f64 {
    f64::from(bps) / 100.0
}

fn token_id(text: &str) -> CommandResult<Hash> {
    text.parse().map_err(|_| "That is not a token.".to_string())
}

/// An amount of coins that may be less than nothing, as text
fn signed_amount(sompi: i64) -> String {
    format!("{}{}", if sompi < 0 { "-" } else { "" }, format_amount(sompi.unsigned_abs()))
}

impl TradeQuote {
    /// What a planned trade comes to. `None` for a plan that is no trade.
    fn of(plan: &TokenPlan) -> Option<Self> {
        let (side, trade) = match plan.market? {
            MarketMove::Buy(trade) => ("buy", trade),
            MarketMove::Sell(trade) => ("sell", trade),
            _ => return None,
        };
        let coins = i64::try_from(trade.coins).ok()?;
        let fees = i64::try_from(plan.fees()).ok()?;
        // What the plan moves besides the coins of the trade: the coin under a holding it makes or ends
        let (under, total) = match side {
            "buy" => (plan.coins.saturating_sub(coins), plan.coins.saturating_add(fees)),
            _ => (plan.coins.saturating_add(coins), plan.coins.saturating_neg().saturating_sub(fees)),
        };
        let decimals = plan.descriptor.decimals;
        let whole = trade.tokens as f64 / 10f64.powi(i32::from(decimals));
        Some(Self {
            side,
            ticker: plan.descriptor.ticker.clone(),
            tokens: plan.descriptor.format(trade.tokens),
            coins: format_amount(trade.coins),
            traded: format_amount(if side == "buy" {
                trade.coins.saturating_sub(trade.fee)
            } else {
                trade.coins.saturating_add(trade.fee)
            }),
            market_fee: format_amount(trade.fee),
            network_fee: format_amount(plan.fees()),
            under: signed_amount(under),
            total: signed_amount(total),
            price: if whole > 0.0 { trade.coins as f64 / 100_000_000.0 / whole } else { 0.0 },
            price_after: trade.next.price(decimals),
        })
    }
}

impl TokenRow {
    fn of(wallet: &Wallet, id: Hash, descriptor: &Descriptor, market: &Market, held: u64, network: NetworkType) -> Self {
        let price = market.price(descriptor.decimals);
        let supply = descriptor.supply as f64 / 10f64.powi(i32::from(descriptor.decimals));
        let creator = wallet.creator_script(id).and_then(|script| extract_script_pub_key_address(&script, network.into()).ok());
        Self {
            id: id.to_string(),
            name: descriptor.name.clone(),
            ticker: descriptor.ticker.clone(),
            decimals: descriptor.decimals,
            supply: descriptor.format(descriptor.supply),
            creator: creator.map(|address| address.to_string()),
            mine: wallet.is_own(&descriptor.creator),
            creator_fee: percent(descriptor.creator_fee_bps),
            platform_fee: percent(PLATFORM_FEE_BPS),
            price,
            market_cap: price * supply,
            coins: format_amount(market.reserve()),
            fees: format_amount(market.fees),
            in_market: descriptor.format(market.tokens),
            held: descriptor.format(held),
            extra: descriptor.extra.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }
}

/// The terms a launch asked for: the standard ones, with the creator's fee, the starting market cap
/// and the hash of the token's page where the launchpad named them
fn launch_terms(creator_fee: Option<&str>, market_cap: Option<&str>, extra: Option<&str>) -> CommandResult<Terms> {
    let creator_fee_bps = match creator_fee {
        Some(fee) => parse_percent(fee).ok_or("Enter the creator fee in percent, with at most 2 decimals.")?,
        None => 0,
    };
    let mut terms = Terms::standard(creator_fee_bps);
    if let Some(market_cap) = market_cap {
        terms = parse_amount(market_cap)
            .and_then(|market_cap| terms.starting_at(market_cap))
            .ok_or("That is not a market cap a token can start at.")?;
    }
    if let Some(extra) = extra {
        let bytes: Vec<u8> =
            (0..extra.len()).step_by(2).filter_map(|at| u8::from_str_radix(extra.get(at..at.saturating_add(2))?, 16).ok()).collect();
        terms.extra = bytes.try_into().ok().filter(|_| extra.len() == 64).ok_or("That is not the hash of a token's page.")?;
    }
    Ok(terms)
}

fn launch_quote(launch: &TokenPlan, buy: Option<&TokenPlan>) -> LaunchQuote {
    let fees = launch.fees().saturating_add(buy.map_or(0, TokenPlan::fees));
    let coins = launch.coins.saturating_add(buy.map_or(0, |buy| buy.coins));
    let descriptor = &launch.descriptor;
    let supply = descriptor.supply as f64 / 10f64.powi(i32::from(descriptor.decimals));
    LaunchQuote {
        coins: format_amount(descriptor.launch_coins),
        network_fee: format_amount(fees),
        buy: buy.and_then(TradeQuote::of),
        total: signed_amount(coins.saturating_add(i64::try_from(fees).unwrap_or(i64::MAX))),
        market_cap: Market::at_launch(descriptor).map_or(0.0, |market| market.price(descriptor.decimals) * supply),
        supply: descriptor.format(descriptor.supply),
    }
}

fn payout_quote(plan: &TokenPlan) -> Option<PayoutQuote> {
    let Some(MarketMove::Payout(payout)) = plan.market else { return None };
    Some(PayoutQuote {
        ticker: plan.descriptor.ticker.clone(),
        platform: format_amount(payout.platform),
        creator: format_amount(payout.creator),
        network_fee: format_amount(plan.fees()),
    })
}

fn total_of(plans: &[Plan]) -> (u64, u64) {
    plans.iter().fold((0u64, 0u64), |(fee, amount), plan| (fee.saturating_add(plan.fee), amount.saturating_add(plan.amount)))
}

fn network_of(name: &str) -> CommandResult<NetworkType> {
    match name {
        "mainnet" => Ok(NetworkType::Mainnet),
        "testnet" => Ok(NetworkType::Testnet),
        "devnet" => Ok(NetworkType::Devnet),
        "simnet" => Ok(NetworkType::Simnet),
        _ => Err(format!("There is no network called {name}.")),
    }
}

struct Inner {
    host: Host,
    rpc: KaspaRpcClient,
    network: NetworkType,
    /// Whether proofs are made on the processor's other cores, leaving this code free meanwhile
    threads: bool,
    session: Mutex<Option<Session>>,
    auto_combine: Cell<bool>,
    combining: Cell<bool>,
    /// The last background combining that was sent, and when: the next one waits for it to land
    last_combine: RefCell<Option<(Plan, Instant)>>,
    /// Told when a wallet was just opened, so that it is brought up to date at once
    opened: (async_channel::Sender<()>, async_channel::Receiver<()>),
    /// The node's block count as last heard, for when the node cannot be reached
    blocks: Cell<u64>,
    /// How far the node's chain reaches, as last heard: the screens are told from this, so that
    /// their questions never wait for the node
    newest: Cell<Option<u64>>,
    /// When a payment was last priced or sent
    paying: Cell<Option<Instant>>,
    /// The seed phrases made in this page, each with the node's newest block when it was made, once
    /// the node has said: a wallet made from one has nothing to read of before (see `Wallet::made_new`)
    made: RefCell<Vec<(String, Option<kaspa_rpc_core::RpcHash>)>>,
}

/// The wallet's backend. One per page.
#[wasm_bindgen]
pub struct Backend {
    inner: Rc<Inner>,
}

#[wasm_bindgen]
impl Backend {
    /// `network` is "mainnet", "testnet" or "devnet"; `url` the node's wRPC address (ws:// or wss://,
    /// Borsh encoding); `threads` whether the thread pool was started.
    #[wasm_bindgen(constructor)]
    pub fn new(host: Host, network: &str, url: &str, threads: bool) -> Result<Backend, JsValue> {
        // A panic stops the engine for good, and all a browser says of it is "unreachable". With
        // this its message is on the console.
        std::panic::set_hook(Box::new(|panic| console_error(&format!("The wallet engine stopped: {panic}"))));
        // The node's client swaps the page's timers for ones a browser does not slow down in a
        // background tab, and takes them from the page's `window`. This engine runs in a worker,
        // which has none: on a page that is not isolated from other sites the swap stopped the
        // engine at its first timer. A worker's own timers are what it keeps.
        workflow_core::task::disable_persistent_timer_overrides();
        let network = network_of(network)?;
        let network_id = match network {
            NetworkType::Testnet => NetworkId::with_suffix(network, 10),
            _ => NetworkId::new(network),
        };
        let rpc = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(url), None, Some(network_id), None).map_err(text)?;
        let inner = Rc::new(Inner {
            host,
            rpc,
            network,
            threads,
            session: Mutex::new(None),
            auto_combine: Cell::new(true),
            combining: Cell::new(false),
            last_combine: RefCell::new(None),
            opened: async_channel::unbounded(),
            blocks: Cell::new(0),
            newest: Cell::new(None),
            paying: Cell::new(None),
            made: RefCell::new(Vec::new()),
        });
        Ok(Backend { inner })
    }

    /// Connects to the node and keeps the wallet in step with the chain from then on
    pub async fn start(&self) -> Result<(), JsValue> {
        let inner = self.inner.clone();
        if let Some(settings) = inner.host.read(SETTINGS_KEY).await.and_then(|file| serde_json::from_slice::<Settings>(&file).ok()) {
            inner.auto_combine.set(settings.auto_combine);
        }
        // Keeps trying for as long as the page is open: a phone loses its connection all the time
        let options = ConnectOptions {
            block_async_connect: false,
            strategy: ConnectStrategy::Retry,
            connect_timeout: Some(Duration::from_secs(10)),
            retry_interval: Some(Duration::from_secs(2)),
            ..Default::default()
        };
        inner.rpc.connect(Some(options)).await.map_err(text)?;
        wasm_bindgen_futures::spawn_local({
            let inner = inner.clone();
            async move { inner.follow_chain().await }
        });
        wasm_bindgen_futures::spawn_local(async move { inner.combine_in_background().await });
        Ok(())
    }

    /// Answers a command of the screens. The names and the answers are the desktop app's.
    pub async fn invoke(&self, command: String, arguments: JsValue) -> Result<JsValue, JsValue> {
        let arguments: Arguments = if arguments.is_undefined() || arguments.is_null() {
            Arguments::default()
        } else {
            serde_wasm_bindgen::from_value(arguments)?
        };
        Ok(self.inner.command(&command, arguments).await?)
    }

    /// Builds the key private payments are proven with, which takes a while, once. Until it is
    /// built the first private payment waits for it.
    pub fn warm_up(&self) {
        dahba_wallet::warm_up();
    }
}

impl Inner {
    async fn command(self: &Rc<Self>, command: &str, a: Arguments) -> CommandResult<JsValue> {
        let missing = || format!("The command {command} came without what it needs.");
        match command {
            "status" => to_js(&self.status().await),
            "new_seed_phrase" => to_js(&self.new_seed_phrase(a.words.ok_or_else(missing)?).await?),
            "create_wallet" => to_js(&self.create_wallet(a.phrase.ok_or_else(missing)?, a.password.unwrap_or_default()).await?),
            "unlock" => to_js(&self.unlock(a.password.unwrap_or_default()).await?),
            "lock" => to_js(&self.lock().await),
            "seed_phrase" => to_js(&self.read_phrase(&a.password.unwrap_or_default()).await?.1),
            "overview" => to_js(&self.overview().await?),
            "transactions" => {
                let session = self.session.lock().await;
                let state = &session.as_ref().ok_or(LOCKED)?.wallet.state;
                to_js(&history_rows(state, &a.kinds.unwrap_or_default(), a.limit.ok_or_else(missing)?))
            }
            "new_public_address" => to_js(&self.new_public_address().await?),
            "new_private_address" => to_js(&self.new_private_address().await?),
            "quote" => to_js(&self.quote(a.from.ok_or_else(missing)?, a.to, a.amount.ok_or_else(missing)?).await?),
            "send" => {
                let fee = a.fee.ok_or_else(missing)?;
                to_js(&self.send(a.from.ok_or_else(missing)?, a.to, a.amount.ok_or_else(missing)?, fee).await?)
            }
            "combine" => to_js(&self.combine().await?),
            "set_auto_combine" => to_js(&self.set_auto_combine(a.on.ok_or_else(missing)?).await?),
            "mining_key" => to_js(&self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet.mining_key()),
            "tokens" => to_js(&self.tokens().await?),
            "trade_quote" => {
                let (token, side) = (token_id(&a.token.ok_or_else(missing)?)?, a.side.ok_or_else(missing)?);
                let plan = self.plan_trade(token, &side, &a.amount.ok_or_else(missing)?).await?;
                to_js(&TradeQuote::of(&plan).ok_or("That is no trade.")?)
            }
            "trade" => {
                let (token, side) = (token_id(&a.token.ok_or_else(missing)?)?, a.side.ok_or_else(missing)?);
                to_js(&self.trade(token, &side, &a.amount.ok_or_else(missing)?, a.least.as_deref()).await?)
            }
            "launch_quote" => {
                let (name, ticker) = (a.name.ok_or_else(missing)?, a.ticker.ok_or_else(missing)?);
                let terms = launch_terms(a.creator_fee.as_deref(), a.market_cap.as_deref(), a.extra.as_deref())?;
                let (launch, buy) = self.plan_launch(&name, &ticker, &terms, a.amount.as_deref()).await?;
                to_js(&launch_quote(&launch, buy.as_ref()))
            }
            "launch" => {
                let (name, ticker) = (a.name.ok_or_else(missing)?, a.ticker.ok_or_else(missing)?);
                let terms = launch_terms(a.creator_fee.as_deref(), a.market_cap.as_deref(), a.extra.as_deref())?;
                to_js(&self.launch(&name, &ticker, &terms, a.amount.as_deref()).await?)
            }
            "payout_quote" => {
                let plan = self.plan_payout(token_id(&a.token.ok_or_else(missing)?)?).await?;
                to_js(&payout_quote(&plan).ok_or("There are no fees to pay out yet.")?)
            }
            "payout" => {
                let plan = self.plan_payout(token_id(&a.token.ok_or_else(missing)?)?).await?;
                let id = self.send_token_plan(&plan).await?;
                self.host.changed();
                to_js(&id.to_string())
            }
            _ => Err(format!("The browser wallet has no command {command}.")),
        }
    }

    fn cache_key(&self) -> String {
        format!("{CACHE_KEY}-{}", self.network)
    }

    async fn save_cache(&self, session: &Session) {
        if let Ok(bytes) = bincode::serialize(&session.wallet.state) {
            let _ = self.host.write(&self.cache_key(), &session.vault.seal(&bytes)).await;
        }
    }

    async fn load_cache(&self, vault: &Vault) -> State {
        let file = self.host.read(&self.cache_key()).await;
        file.and_then(|file| vault.unseal(&file).ok()).and_then(|bytes| bincode::deserialize(&bytes).ok()).unwrap_or_default()
    }

    async fn status(&self) -> Status {
        let has_wallet = self.host.read(WALLET_KEY).await.is_some();
        Status { has_wallet, unlocked: self.session.lock().await.is_some(), has_password: true }
    }

    async fn open(&self, wallet: Wallet, vault: Vault) {
        *self.session.lock().await = Some(Session::new(wallet, vault));
        let _ = self.opened.0.try_send(());
    }

    /// Makes a seed phrase, and notes where the chain is as it is shown for the first time. A
    /// page that has just opened may not have reached the node yet: the phrase does not wait for
    /// that, and its place is noted as soon as the node is there (see `follow_chain`). A phrase
    /// without its place only costs the wallet the reading of the chain.
    async fn new_seed_phrase(&self, words: usize) -> CommandResult<String> {
        let phrase = new_phrase(words).map_err(text)?;
        self.made.borrow_mut().push((phrase.clone(), None));
        if self.rpc.is_connected() {
            futures::select_biased! {
                _ = futures::FutureExt::fuse(self.note_where_made()) => {},
                _ = futures::FutureExt::fuse(sleep(NEWEST_WAIT)) => {},
            };
        }
        Ok(phrase)
    }

    /// Notes the node's newest block for the phrases made here that have none yet
    async fn note_where_made(&self) {
        if self.made.borrow().iter().all(|made| made.1.is_some()) {
            return;
        }
        let Ok(newest) = self.rpc.get_sink().await else { return };
        for made in self.made.borrow_mut().iter_mut() {
            made.1.get_or_insert(newest.sink);
        }
    }

    /// Creates the wallet from a seed phrase (new or being restored) and unlocks it
    async fn create_wallet(&self, phrase: String, password: String) -> CommandResult<()> {
        if self.host.read(WALLET_KEY).await.is_some() {
            return Err("This browser already has a wallet.".into());
        }
        if password.chars().count() < SHORTEST_PASSWORD {
            return Err(format!("Use a password of at least {SHORTEST_PASSWORD} characters."));
        }
        let mut wallet = Wallet::new(&phrase, self.network, State::default()).map_err(text)?;
        // A phrase this page made itself: the wallet begins where the chain was then. Any other
        // phrase is one being restored, and reads everything.
        let made =
            self.made.borrow().iter().find(|(made, _)| made.split_whitespace().eq(phrase.split_whitespace())).and_then(|made| made.1);
        if let Some(newest) = made {
            wallet.made_new(newest);
        }
        let vault = Vault::create(&password);
        let file = serde_json::to_vec(&WalletFile { phrase }).map_err(text)?;
        self.host.write(WALLET_KEY, &vault.seal(&file)).await?;
        let _ = self.host.remove(&self.cache_key()).await;
        self.made.borrow_mut().clear();
        self.open(wallet, vault).await;
        Ok(())
    }

    /// Opens the wallet file. Only someone who knows the password gets the seed phrase out of it.
    async fn read_phrase(&self, password: &str) -> CommandResult<(Vault, String)> {
        let file = self.host.read(WALLET_KEY).await.ok_or("There is no wallet in this browser yet.")?;
        let (vault, contents) = Vault::open(password, &file).map_err(text)?;
        let WalletFile { phrase } = serde_json::from_slice(&contents).map_err(|_| "The wallet file is damaged.".to_string())?;
        Ok((vault, phrase))
    }

    async fn unlock(&self, password: String) -> CommandResult<()> {
        let (vault, phrase) = self.read_phrase(&password).await?;
        let wallet = Wallet::new(&phrase, self.network, self.load_cache(&vault).await).map_err(text)?;
        self.open(wallet, vault).await;
        Ok(())
    }

    async fn lock(&self) {
        if let Some(session) = self.session.lock().await.take() {
            self.save_cache(&session).await;
        }
    }

    async fn overview(&self) -> CommandResult<Overview> {
        // The balances show whether or not the node can be reached; only "up to date" needs it.
        // What the node said is what the reading of the chain heard last: a screen that asked the
        // node itself here waited as long as the node took, with the balances already known.
        let newest = self.newest.get().filter(|_| self.rpc.is_connected());
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let wallet = &session.wallet;
        let balance = wallet.balance();
        let up_to_date = match (newest, session.read_to) {
            (Some(newest), Some(read_to)) => newest.saturating_sub(read_to) <= BEHIND_AFTER,
            _ => false,
        };
        Ok(Overview {
            total: format_amount(balance.public.saturating_add(balance.private)),
            public: format_amount(balance.public),
            public_spendable: format_amount(balance.public_spendable),
            private: format_amount(balance.private),
            private_spendable: format_amount(balance.private_spendable),
            private_pieces: wallet.private_pieces(),
            pieces_per_payment: MAX_SPENDS,
            // Without threads nothing is combined in the background, and the switch says so
            auto_combine: self.threads && self.auto_combine.get(),
            combining: self.combining.get(),
            public_address: wallet.public_address().to_string(),
            private_address: wallet.private_address(),
            activity: wallet.state.recent_payments(RECENT_PAYMENTS).into_iter().map(ActivityRow::from).collect(),
            network: network_name(self.network),
            test: false,
            blocks: self.blocks.get(),
            peers: 0,
            up_to_date,
            read_part: newest.filter(|newest| *newest > 0).map(|newest| (wallet.state.blue_score as f64 / newest as f64).min(1.0)),
        })
    }

    async fn new_public_address(&self) -> CommandResult<String> {
        let mut session = self.session.lock().await;
        let session = session.as_mut().ok_or(LOCKED)?;
        let address = session.wallet.next_public_address().map_err(text)?.to_string();
        self.save_cache(session).await;
        Ok(address)
    }

    async fn new_private_address(&self) -> CommandResult<String> {
        let mut session = self.session.lock().await;
        let session = session.as_mut().ok_or(LOCKED)?;
        let address = session.wallet.next_private_address();
        self.save_cache(session).await;
        Ok(address)
    }

    async fn feerate(&self) -> CommandResult<f64> {
        Ok(self.rpc.get_fee_estimate().await.map_err(text)?.priority_bucket.feerate)
    }

    /// Works out a payment, as one transaction or as several. No address means the wallet's own other balance.
    async fn plan(&self, from: &str, to: Option<&str>, amount: &str) -> CommandResult<Vec<Plan>> {
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let destination = match to {
            Some(address) => wallet.parse_destination(address).map_err(text)?,
            None => wallet.own_destination(source),
        };
        wallet.plan_all(source, destination, amount, feerate).map_err(text)
    }

    async fn quote(&self, from: String, to: Option<String>, amount: String) -> CommandResult<Quote> {
        let plans = self.plan(&from, to.as_deref(), &amount).await?;
        let (fee, amount) = total_of(&plans);
        Ok(Quote {
            transactions: plans.len(),
            fee: format_amount(fee),
            total: format_amount(amount.saturating_add(fee)),
            to_private: plans.iter().any(|plan| matches!(plan.destination, Destination::Private(_))),
        })
    }

    /// Proves and signs. With threads the proof is made on the other cores and this code goes on
    /// following the chain meanwhile; without them everything waits for it.
    async fn seal(&self, unsealed: Unsealed) -> CommandResult<Transaction> {
        if self.threads {
            let (sender, sealed) = async_channel::bounded(1);
            rayon::spawn(move || {
                let _ = sender.try_send(unsealed.seal(None));
            });
            return sealed.recv().await.map_err(text)?.map_err(text);
        }
        // Lets what was said so far reach the screen before the wait
        sleep(Duration::from_millis(30)).await;
        unsealed.seal(None).map_err(text)
    }

    /// Builds one transaction of a payment and hands it to the node
    async fn send_plan(&self, plan: &Plan) -> CommandResult<TransactionId> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare(plan).map_err(text)?;
            wallet.reserve(plan);
            unsealed
        };
        let sent = match self.seal(unsealed).await {
            Ok(transaction) => self.rpc.submit_transaction((&transaction).into(), false).await.map_err(text),
            Err(err) => Err(err),
        };
        if sent.is_err()
            && let Some(session) = self.session.lock().await.as_mut()
        {
            session.wallet.release(plan);
        }
        sent
    }

    /// Sends a payment and returns the id of its first transaction. `fee` is the fee the screen
    /// showed: the payment is not sent if it would now cost more.
    async fn send(&self, from: String, to: Option<String>, amount: String, fee: String) -> CommandResult<String> {
        let plans = self.plan(&from, to.as_deref(), &amount).await?;
        if parse_amount(&fee).is_none_or(|shown| total_of(&plans).0 > shown) {
            return Err("The network fee went up. Check the new fee and send again.".into());
        }
        let mut first = None;
        for (done, plan) in plans.iter().enumerate() {
            let id = self.send_plan(plan).await.map_err(|err| match done {
                0 => err,
                done => format!("{done} of {} transactions were sent, then: {err}", plans.len()),
            })?;
            first.get_or_insert(id);
            self.host.tell(SEND_PROGRESS, &SendProgress { done: done.saturating_add(1), total: plans.len() });
        }
        self.host.changed();
        Ok(first.map(|id| id.to_string()).unwrap_or_default())
    }

    /// Every token that trades, and what the wallet holds of each
    async fn tokens(&self) -> CommandResult<TokensAnswer> {
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let balances = wallet.token_balances();
        let held = |id: Hash| balances.iter().find(|balance| balance.id == id).map_or(0, |balance| balance.public);
        let markets = wallet.markets();
        let tokens =
            markets.iter().map(|(id, descriptor, market)| TokenRow::of(wallet, *id, descriptor, market, held(*id), self.network));
        let coins = format_amount(wallet.balance().public_spendable);
        Ok(TokensAnswer { on: wallet.tokens_on(), network: network_name(self.network), coins, tokens: tokens.collect() })
    }

    /// Works out a trade on the market as the node has it this moment. A buy's amount is in coins,
    /// all it pays; a sale's is in tokens.
    async fn plan_trade(&self, token: Hash, side: &str, amount: &str) -> CommandResult<TokenPlan> {
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let newest = wallet.newest_market(&self.rpc, token).await.map_err(text)?;
        let plan = match side {
            "buy" => {
                let coins = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
                wallet.plan_buy(token, coins, newest.as_ref(), feerate)
            }
            "sell" => {
                let tokens =
                    wallet.token(token).and_then(|descriptor| descriptor.parse(amount)).ok_or("Enter an amount of the token.")?;
                wallet.plan_sell(token, tokens, newest.as_ref(), feerate)
            }
            _ => return Err("Choose to buy or to sell.".into()),
        }
        .map_err(text)?;
        // A trade is one transaction. Where coins would have to come to the tokens' address first,
        // that is a payment of its own, for the wallet's own screens.
        match plan.first {
            Some(_) => Err("Move coins to your public balance first, then trade.".into()),
            None => Ok(plan),
        }
    }

    /// Builds a token's transaction and hands it to the node
    async fn send_token_plan(&self, plan: &TokenPlan) -> CommandResult<TransactionId> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare_token(plan).map_err(text)?;
            wallet.reserve_token(plan);
            unsealed
        };
        let sent = match self.seal(unsealed).await {
            Ok(transaction) => self.rpc.submit_transaction((&transaction).into(), false).await.map_err(text),
            Err(err) => Err(err),
        };
        if sent.is_err()
            && let Some(session) = self.session.lock().await.as_mut()
        {
            session.wallet.release_token(plan);
        }
        sent
    }

    /// Trades. A market is one output, so of two trades built on the same one the node takes the
    /// first: a trade it refuses is worked out again on the market as it is then, and goes out for
    /// as long as it brings at least `least` (tokens for a buy, coins for a sale).
    async fn trade(&self, token: Hash, side: &str, amount: &str, least: Option<&str>) -> CommandResult<Traded> {
        let mut refused = String::new();
        for _ in 0..TRADE_TRIES {
            let plan = self.plan_trade(token, side, amount).await?;
            let Some(MarketMove::Buy(trade) | MarketMove::Sell(trade)) = plan.market else { return Err("That is no trade.".into()) };
            let brings = if side == "buy" { trade.tokens } else { trade.coins };
            let least = match (least, side) {
                (None, _) => 0,
                (Some(least), "buy") => plan.descriptor.parse(least).ok_or("Enter an amount of the token.")?,
                (Some(least), _) => parse_amount(least).ok_or("Enter an amount, with at most 8 decimals.")?,
            };
            if brings < least {
                return Err("The price moved past your limit. Nothing was traded.".into());
            }
            match self.send_token_plan(&plan).await {
                Ok(id) => {
                    self.host.changed();
                    let (tokens, coins) = (plan.descriptor.format(trade.tokens), format_amount(trade.coins));
                    return Ok(Traded { id: id.to_string(), tokens, coins });
                }
                Err(err) => refused = err,
            }
        }
        Err(format!("The trade did not go through: {refused}"))
    }

    /// Works out a launch into a market on `terms`, and the creator's own first buy for
    /// `buy` coins where one is asked for
    async fn plan_launch(
        &self,
        name: &str,
        ticker: &str,
        terms: &Terms,
        buy: Option<&str>,
    ) -> CommandResult<(TokenPlan, Option<TokenPlan>)> {
        let buy = match buy.map(str::trim).filter(|buy| !buy.is_empty() && parse_amount(buy) != Some(0)) {
            Some(buy) => Some(parse_amount(buy).ok_or("Enter an amount, with at most 8 decimals.")?),
            None => None,
        };
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let launch = wallet.plan_market_launch(name.trim(), ticker.trim(), terms, feerate).map_err(text)?;
        if launch.first.is_some() {
            return Err("Move coins to your public balance first, then launch.".into());
        }
        let first = buy.map(|coins| wallet.plan_first_buy(&launch, coins, feerate)).transpose().map_err(text)?;
        Ok((launch, first))
    }

    /// Launches, and sends the creator's first buy right behind the launch where one was asked for
    async fn launch(&self, name: &str, ticker: &str, terms: &Terms, buy: Option<&str>) -> CommandResult<Launched> {
        let (launch, first) = self.plan_launch(name, ticker, terms, buy).await?;
        let id = self.send_token_plan(&launch).await?;
        let mut answer = Ok(Launched { token: launch.token.to_string(), id: id.to_string() });
        if let Some(first) = first
            && let Err(err) = self.send_token_plan(&first).await
        {
            answer = Err(format!("The token is launched, but your first buy did not go through: {err}"));
        }
        self.host.changed();
        answer
    }

    async fn plan_payout(&self, token: Hash) -> CommandResult<TokenPlan> {
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let newest = wallet.newest_market(&self.rpc, token).await.map_err(text)?;
        let plan = wallet.plan_payout(token, newest.as_ref(), feerate).map_err(text)?;
        match plan.first {
            Some(_) => Err("Move coins to your public balance first.".into()),
            None => Ok(plan),
        }
    }

    async fn plan_combine(&self) -> CommandResult<Plan> {
        let feerate = self.feerate().await?;
        self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet.plan_combine(feerate).map_err(text)
    }

    async fn combine(&self) -> CommandResult<Combined> {
        let plan = self.plan_combine().await?;
        let id = self.send_plan(&plan).await?;
        self.host.changed();
        Ok(Combined { id: id.to_string(), amount: format_amount(plan.amount), fee: format_amount(plan.fee) })
    }

    async fn set_auto_combine(&self, on: bool) -> CommandResult<()> {
        if on && !self.threads {
            return Err("This browser can only combine when asked.".into());
        }
        self.auto_combine.set(on);
        if let Ok(file) = serde_json::to_vec(&Settings { auto_combine: on }) {
            let _ = self.host.write(SETTINGS_KEY, &file).await;
        }
        self.host.changed();
        Ok(())
    }

    /// One step of combining in the background, as in the desktop app. Only with threads: without
    /// them a proof stops the whole wallet for its length, which is for the user to start.
    async fn combine_step(&self) -> bool {
        if !self.threads || !self.auto_combine.get() || !self.rpc.is_connected() {
            return false;
        }
        if self.paying.get().is_some_and(|at| at.elapsed() < COMBINE_HOLDS_OFF) {
            return false;
        }
        {
            let session = self.session.lock().await;
            let Some(session) = session.as_ref() else { return false };
            let waiting = self
                .last_combine
                .borrow()
                .as_ref()
                .is_some_and(|(plan, since)| !session.wallet.has_landed(plan) && since.elapsed() < COMBINE_PATIENCE);
            if waiting || session.wallet.private_pieces() <= MAX_SPENDS {
                return false;
            }
        }
        let Ok(plan) = self.plan_combine().await else { return false };
        self.combining.set(true);
        self.host.changed();
        let sent = self.send_plan(&plan).await;
        self.combining.set(false);
        *self.last_combine.borrow_mut() = Some((plan, Instant::now()));
        sent.is_ok()
    }

    async fn combine_in_background(&self) {
        loop {
            sleep(FALLBACK).await;
            while self.combine_step().await {
                self.host.changed();
            }
        }
    }

    /// Whether the node's newest block was made long ago, going by the time written in it
    async fn tip_is_old(&self) -> bool {
        let Ok(sink) = self.rpc.get_sink().await else { return false };
        let Ok(block) = self.rpc.get_block(sink.sink, false).await else { return false };
        (Date::now() as u64).saturating_sub(block.header.timestamp) >= TIP_IS_OLD_AFTER_MS
    }

    /// Brings the unlocked wallet up to date with the chain. Returns whether anything changed.
    /// A wallet with much to read (one restored from its seed phrase) reads it in steps: between
    /// them the screens can ask for the balances so far, and what was read is saved now and then.
    async fn sync(&self) -> bool {
        let mut changed = false;
        let mut told = Instant::now();
        // The node is asked with the wallet let go, here and at every step: a screen asks the same
        // wallet for the balances, and its question must not wait for an answer of the node's
        let Ok(newest) = self.rpc.get_sink_blue_score().await else { return changed };
        self.newest.set(Some(newest));
        if let Ok(info) = self.rpc.get_block_dag_info().await {
            self.blocks.set(info.block_count);
        }
        // Whether the chain stands still, asked once and only for a wallet that has no pace yet
        let mut still = None;
        let mut paced = false;
        loop {
            let question = {
                let mut held = self.session.lock().await;
                let Some(session) = held.as_mut() else { return changed };
                if !paced {
                    if session.pace.is_new() {
                        match still {
                            None => {
                                drop(held);
                                still = Some(self.tip_is_old().await);
                                continue;
                            }
                            Some(true) => session.pace.found_still(newest),
                            Some(false) => {}
                        }
                    }
                    session.wallet.stay_behind(session.pace.at(newest, Instant::now()));
                    paced = true;
                }
                // A wallet made new begins where the chain was when its phrase was made, once,
                // before it asks what to read. A node that cannot say is asked again at the next block.
                if session.wallet.begins_where_made() {
                    if session.wallet.begin_where_made(&self.rpc).await.is_err() {
                        return changed;
                    }
                    // Saved at once: a page refreshed before the next save would know nothing of
                    // where this wallet began, and read the whole chain
                    self.save_cache(session).await;
                    session.saved = Instant::now();
                    changed = true;
                    continue;
                }
                session.wallet.sync_question()
            };
            let answer = Wallet::sync_ask(&self.rpc, &question).await;
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return changed };
            // Locked and opened again meanwhile, or started over: the answer is to a question this
            // wallet no longer asks
            if !session.wallet.asks(&question) {
                paced = false;
                continue;
            }
            let more = match session.wallet.sync_apply(&self.rpc, answer).await {
                Ok((read, more)) => {
                    changed |= read;
                    more
                }
                // The wallet may have started over before it failed, so the screen is told
                Err(_) => return true,
            };
            if !more {
                // The first time a wallet has read everything, the screen stops saying "Syncing"
                changed |= session.read_to.is_none();
                session.read_to = Some(newest);
            }
            if changed && (!more || session.saved.elapsed() >= CACHE_INTERVAL) && session.saved.elapsed() >= SAVE_AT_MOST_EVERY {
                self.save_cache(session).await;
                session.saved = Instant::now();
            }
            if !more {
                return changed;
            }
            if told.elapsed() >= SETTLE {
                self.host.changed();
                told = Instant::now();
            }
        }
    }

    /// Keeps the unlocked wallet in step with the chain for as long as the page is open
    async fn follow_chain(&self) {
        let blocks = self.rpc.notification_channel_receiver();
        let mut listening = false;
        let mut was_behind = false;
        loop {
            if !self.rpc.is_connected() {
                listening = false;
                sleep(Duration::from_millis(500)).await;
                continue;
            }
            self.note_where_made().await;
            // After every new connection the node is asked again to tell of new blocks
            if !listening {
                let scope = Scope::VirtualDaaScoreChanged(VirtualDaaScoreChangedScope {});
                listening = self.rpc.start_notify(ListenerId::default(), scope).await.is_ok();
            }
            let changed = self.sync().await;
            // The screen shows "Syncing" by `up_to_date`, which changes without the balances changing
            let behind = self.overview().await.is_ok_and(|overview| !overview.up_to_date);
            if changed || behind != was_behind {
                self.host.changed();
            }
            was_behind = behind;
            sleep(SETTLE).await;
            while blocks.try_recv().is_ok() {}
            // Wait for a block, a wallet being opened, or the fallback time
            futures::select_biased! {
                _ = futures::FutureExt::fuse(blocks.recv()) => {},
                _ = futures::FutureExt::fuse(self.opened.1.recv()) => {},
                _ = futures::FutureExt::fuse(sleep(FALLBACK)) => {},
            }
        }
    }
}
