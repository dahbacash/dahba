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
    BookSays, Destination, FEE_WENT_UP, Forecast, FromBoth, Handed, Line, MAX_SPENDS, Market, MarketMove, NO_ANSWER, NoPlace, Pace, Plan, ProvenCoins, ProvenTokens,
    Saved, Source, State, Terms, TokenFrom, TokenPlan, TokenStep, Unsealed, Vault, Wallet,
    between_saves, rest_after_combining, rest_after_refusals,
    format_amount, new_phrase, only_brought, parse_amount, sent_in_part,
    token::{Descriptor, PLATFORM_FEE_BPS},
};
use js_sys::{Date, Uint8Array};
use kaspa_consensus_core::{
    network::{NetworkId, NetworkType},
    tx::{Transaction, TransactionId},
};
use kaspa_hashes::Hash;
use kaspa_notify::{
    connection::ChannelType,
    listener::ListenerId,
    scope::{Scope, VirtualDaaScoreChangedScope},
};
use kaspa_rpc_core::{Notification, api::rpc::RpcApi, notify::connection::ChannelConnection};
use kaspa_txscript::extract_script_pub_key_address;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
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
/// How long the making of a wallet waits for the node to say where the chain is, for a phrase
/// made in this page before the node was reached. Without the answer the wallet reads the whole chain.
const MADE_WAIT: Duration = Duration::from_secs(8);
/// The node tells of every block. Should that ever fail, the wallet still looks this often.
const FALLBACK: Duration = Duration::from_secs(5);
/// How many blocks behind the newest one the wallet reads while blocks arrive, on the main network
/// and the test network: three seconds' worth. See `dahba_wallet::Pace`.
const STAYS_BEHIND: u64 = 30;

/// How far behind the newest block a wallet of `network` reads: `STAYS_BEHIND` where many miners
/// make the blocks, none on a network of one's own, as the desktop app does
/// (`MAIN_NETWORK_STAYS_BEHIND`). There one miner makes every block and none changes places: a
/// wallet thirty behind only waited, at every step of a payment of several, for thirty more blocks
/// before it read the one before it.
fn stays_behind(network: NetworkType) -> u64 {
    if matches!(network, NetworkType::Mainnet | NetworkType::Testnet) { STAYS_BEHIND } else { 0 }
}
/// For how long after a payment was last priced or sent the node is asked to tell what the
/// chain takes in (see `dahba_wallet::Handed`): a form is priced before it is sent, so the node
/// tells by the time the payment goes, and for as long as one that went is waited for
const HEARS_OF_PAYMENTS_FOR: Duration = Duration::from_secs(90);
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
/// A wallet this far behind the newest block (five minutes of blocks, about a second of
/// reading in a browser) shows its payments first: it asks the node for its place, passes over
/// the blocks that hold block rewards and nothing else, and a second wallet of the same phrase
/// looks at every reward behind it (see [`Check`]). It was an hour of blocks until a wallet
/// that had been closed for fifty minutes read for eight seconds before it showed anything.
const PASSES_OVER_FROM: u64 = 3_000;
/// The same on the dev network, whose chains are short: the tests that run there restore a
/// phrase over a few hundred blocks, and take the way a restored phrase takes on the main one
const PASSES_OVER_FROM_DEV: u64 = 200;

/// How far behind the newest block a wallet of this network takes its mined coins from the
/// node's book, or has a second wallet look for them
fn passes_over_from(network: NetworkType) -> u64 {
    match network {
        NetworkType::Devnet => PASSES_OVER_FROM_DEV,
        _ => PASSES_OVER_FROM,
    }
}
/// What that second wallet has read is saved under this name for as long as it reads. While the
/// file is there, what is under `CACHE_KEY` may lack block rewards.
const CHECK_KEY: &str = "check-1";
/// ... and, beside it, the nullifiers of the payments the wallet on screen has applied since
/// that second wallet began (see `Session::spends`)
const SPENDS_KEY: &str = "spends-1";
/// A state of the wallet from deep in the chain, saved beside what the wallet has read (see
/// `Engine::keep_settled`): what a wallet goes back to when the newest blocks it had read left
/// the chain and it has nothing put aside, which is every wallet in a page that was just loaded.
/// Without it that wallet read the chain from its first block: on the main network the block a
/// wallet has read to leaves the chain every few seconds, so one reload in two ended there.
const SETTLED_KEY: &str = "settled-1";
/// How far under where the wallet has read to that state stands at the least: a minute of the
/// main network's blocks. The deepest change of the chain measured there was 407 blocks.
const SETTLED_UNDER: u64 = 600;
/// The least time between two savings of it
const SETTLED_INTERVAL: Duration = Duration::from_secs(60);
/// The node's newest block when this browser made the wallet's phrase, for a wallet made here
/// (see `dahba_wallet::Wallet::was_made_at`)
const MADE_KEY: &str = "made-1";
/// How often a wallet that went back to nothing asks the node anew where to begin before it has
/// read all there is once: a place that does not hold is not asked for for ever
const BEGINS_ANEW_AT_MOST: u8 = 3;
/// How many notes the wallet keeps before a mined coin of its own is only counted (see
/// `dahba_wallet::Dormant`). A note with its path is some 350 bytes saved and about twice that
/// in memory, the engine has 2 GB, and all of it is written whole at every save: a wallet with
/// several hundred thousand notes stops getting anywhere. This many are 7 MB. Coins past them are in the balance and
/// are not paid from here.
const AWAKE_AT_MOST: usize = 20_000;
/// While the second wallet reads, the first looks at the chain this often
const LOOKS_EVERY: Duration = Duration::from_secs(2);

/// After how long a node that gave nothing to make counted coins ready with is asked again
const WAKES_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// How long what the node said of its book of block rewards is taken for true
const BOOK_ASKED_EVERY: Duration = Duration::from_secs(30);
/// A node that said its book is behind for the moment is asked again this soon, this many
/// times, before the wallet goes on without it: a block that came, or another wallet's
/// question, holds the book for a fraction of a second
const BOOK_ASKED_AGAIN: Duration = Duration::from_millis(400);
const BOOK_ASKED_TIMES: u32 = 4;
/// ... and then again after this long, where it reads the chain into its book
const BOOK_ASKED_EVERY_BEHIND: Duration = Duration::from_secs(5);
/// How many times in a row a node gives nothing to make counted coins ready with before it is
/// left alone for [`WAKES_AGAIN_AFTER`]: the block the wallet stood on may have left the chain
const WAKES_TRIED: u32 = 3;

/// After how long without anything from the book a wallet that owes itself rewards finds them
/// by reading every block
const BOOK_SILENT_AT_MOST: Duration = Duration::from_secs(600);
/// How long the wallet waits to ask again for notes it lacks, where the node gave nothing
const MEMOS_AGAIN_AFTER: Duration = Duration::from_secs(30);
/// and after how many questions in that time
const BOOK_ASKED_AT_LEAST: u32 = 30;
/// An open wallet leaves its place with the node (see `dahba_wallet::Place`) again once it has
/// read this much further than the one it left: five minutes of blocks. A wallet restored from
/// its phrase elsewhere reads on from that place, so this is how far it then has to read at most
/// for a wallet that was open a moment ago.
const PLACE_EVERY: u64 = 3_000;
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
/// How long a swap or a payment of a token waits for one of its transactions to be in a block
/// before it gives up on the ones after it
const STEP_PATIENCE: Duration = Duration::from_secs(180);
/// How often it looks whether the wallet has read that block
const STEP_LOOKS_EVERY: Duration = Duration::from_millis(250);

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

/// How many cores the browser says the processor has. The engine's own threads are fewer: one
/// core is left to the page, and there are eight at most.
fn processor_cores() -> usize {
    let navigator = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("navigator")).ok();
    let cores = navigator.and_then(|navigator| js_sys::Reflect::get(&navigator, &JsValue::from_str("hardwareConcurrency")).ok());
    cores.and_then(|cores| cores.as_f64()).map_or(1, |cores| cores as usize).max(rayon::current_num_threads())
}

fn to_js(value: &impl Serialize) -> CommandResult<JsValue> {
    value.serialize(&serde_wasm_bindgen::Serializer::json_compatible()).map_err(text)
}

struct Session {
    wallet: Wallet,
    vault: Vault,
    saved: Instant,
    /// What the last save cost: how long it took and how many bytes it wrote
    save_cost: (Duration, usize),
    /// The blue score of the node's newest block when the wallet last read all there was for it
    read_to: Option<u64>,
    pace: Pace,
    check: Option<Check>,
    place: Kept,
    /// The settled state that is saved (see `SETTLED_KEY`), as the wallet reads it back
    settled: Settled,
    /// The one this session saved: the blue score it stands at, when, and what the saving cost
    settled_saved: Option<(u64, Instant, (Duration, usize))>,
}

/// The settled state that is saved, unsealed. The wallet reads it when it has to go back and
/// has nothing put aside, so it is held here: what a page stores cannot be read on the spot.
type Settled = Arc<std::sync::Mutex<Option<Saved>>>;

/// What this session did about the wallet's place at the node
#[derive(Default)]
struct Kept {
    /// The node was asked for the place since the wallet was opened
    looked: bool,
    /// The node was asked for the chain's place, for a wallet made new
    looked_chain: bool,
    /// The wallet was made in this session: it has left no place to find
    made_here: bool,
    /// How often the wallet went back to nothing and asked anew where to begin, since it last
    /// read all there was
    began_anew: u8,
    /// The version of the place the node holds, after this wallet last left one
    left: Option<u64>,
    /// Nothing is left any more: the node keeps no places, or the wallet holds more than one may
    none: bool,
}

/// A second wallet of the same phrase, which reads every block while the one on screen passes
/// over block rewards.
///
/// No app can know that a phrase has never mined: it may mine in another app right now. So the
/// wallet on screen is only ever ahead, never alone. It shows the payments within seconds; this
/// one reads on from where the wallet stood before it passed over anything, the way every wallet
/// read before, and what it has read is taken over when it has caught up. Until then a wallet
/// that mined shows its payments without its rewards, and the screen says that it is looking.
///
/// What it has found so far shows in the balance as it goes (`Wallet::found_beside`): the wallet
/// on screen keeps the nullifiers of the payments it applies meanwhile, so that a coin found
/// here and spent further up the chain is not counted.
struct Check {
    wallet: Wallet,
    saved: Instant,
    /// What the last save of it cost: how long it took, and how many bytes
    save_cost: (Duration, usize),
}

/// What is saved of the nullifiers the wallet on screen keeps for its second wallet
#[derive(Serialize, Deserialize)]
enum Spends {
    Kept(Vec<[u8; 32]>),
    /// More than a wallet keeps: nothing found shows before the second wallet has caught up
    TooMany,
}

impl Session {
    fn new(mut wallet: Wallet, vault: Vault, check: Option<Wallet>, settled: Option<Saved>, made_here: bool) -> Self {
        let behind = stays_behind(wallet.network());
        wallet.stay_behind(behind);
        // With a second wallet reading behind it, this one passes over
        wallet.pass_over_rewards(check.is_some());
        // A stretch long enough to pass over is taken at once, with its payments, where the node
        // has the book of block rewards: the rewards are read from it after (`Backend::find_rewards`)
        wallet.owe_rewards_from(passes_over_from(wallet.network()));
        let settled: Settled = Arc::new(std::sync::Mutex::new(settled));
        let read = settled.clone();
        wallet.go_back_to_saved(Box::new(move || read.lock().ok().and_then(|settled| settled.clone())));
        Self {
            wallet,
            vault,
            saved: Instant::now(),
            save_cost: Default::default(),
            read_to: None,
            pace: Pace::new(behind, CHAIN_IS_STILL_AFTER),
            check: check.map(|wallet| Check { wallet, saved: Instant::now(), save_cost: Default::default() }),
            place: Kept { made_here, ..Kept::default() },
            settled,
            settled_saved: None,
        }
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
    /// Whether a wallet can be put in the place of the one that is here (`create_wallet` with
    /// `replace`): what the screens offer under a password that was forgotten. An engine before
    /// 0.2.25 does not say.
    replaces: bool,
    /// Whether a private payment can carry a note, and the history shows it (`memo`). An engine
    /// before 0.2.70 does not say: it would send the payment without it.
    memos: bool,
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
    /// The ticker of the token the amount is of. Not there for the coin.
    #[serde(skip_serializing_if = "Option::is_none")]
    asset: Option<String>,
    /// For a swap: what was paid for what came, which is the amount
    #[serde(skip_serializing_if = "Option::is_none")]
    paid: Option<Paid>,
    /// The note that went with a private payment, for its two sides alone
    #[serde(skip_serializing_if = "Option::is_none")]
    memo: Option<String>,
}

/// What a swap paid: an amount, and the ticker of the token it is of where it is not the coin
#[derive(Serialize)]
struct Paid {
    amount: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    asset: Option<String>,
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
            asset: None,
            paid: None,
            memo: None,
        }
    }
}

impl ActivityRow {
    /// A line of the whole history, which may be one of a token: its amounts as the wallet's
    /// state writes them, and the note that went with it
    fn of(state: &State, line: Line) -> Self {
        let shown = state.shown(&line);
        let paid = shown.paid.map(|(amount, asset)| Paid { amount, asset });
        let memo = state.memos.of(&line.transaction_id).map(str::to_owned);
        Self { amount: shown.amount, asset: shown.asset, paid, memo, ..Self::from(line) }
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
    Transactions { rows: lines.into_iter().map(|line| ActivityRow::of(state, line)).collect(), more }
}

#[derive(Serialize)]
struct Overview {
    total: String,
    public: String,
    public_spendable: String,
    private: String,
    private_spendable: String,
    private_pieces: usize,
    /// How many mined coins the wallet only counts (see `AWAKE_AT_MOST`): in the private
    /// balance, and not paid from this browser
    counted_only: usize,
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
    /// While block rewards are still being looked for behind the wallet (see [`Check`]): how
    /// much of the chain that has covered, from 0 to 1
    checking_part: Option<f64>,
    /// The payments this page sent that the chain has taken in, as the node told: they are
    /// done, a moment before `activity` shows them (see `dahba_wallet::Handed`)
    landed: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Settings {
    /// Whether the wallet combines pieces by itself. On until it is switched off, as in the
    /// desktop app: what was kept as `auto_combine` up to 0.2.15 is not read.
    #[serde(default = "on", rename = "combine_by_itself")]
    auto_combine: bool,
}

fn on() -> bool {
    true
}

/// A payment proven before its form is sent (see `Inner::prove_ahead`)
struct Ahead {
    /// What the form said: from where, to whom, how much
    key: String,
    plans: Vec<Plan>,
    /// The transactions proven so far, in the order of the plans
    sealed: RefCell<Vec<Transaction>>,
    /// False once another payment took its place: no more of it is proven
    wanted: Cell<bool>,
    /// No more comes: all of it is proven, or it was given up
    ended: Cell<bool>,
}

/// A transaction of a token proven before its form is sent (see `Inner::token_prove_ahead`)
struct TokenAhead {
    plan: TokenPlan,
    sealed: RefCell<Option<Transaction>>,
    /// False once another took its place
    wanted: Cell<bool>,
    /// No more comes: it is proven, or it was given up
    ended: Cell<bool>,
}

/// The coins bundle of a token's private payment, proven before its form is filled in (see
/// `Inner::token_coins_ahead`)
struct CoinsAhead {
    /// The payment it was built on. Every payment that spends the same private coins takes it.
    plan: TokenPlan,
    proven: RefCell<Option<ProvenCoins>>,
    /// No more comes: it is proven, or it was given up
    ended: Cell<bool>,
    /// How often the node turned down a trade that carried it
    refused: Cell<u8>,
}

/// What a payment a person pressed waited for, in milliseconds
#[derive(Clone, Copy, Default)]
struct Waited {
    /// For proofs, and for the key they are made with: made at the press, or on their way since
    /// before it
    proofs: u64,
    /// For the block of one transaction, before the next could go
    blocks: u64,
}

/// How long the parts of a private payment take in this browser: what a slow one is looked into
/// by (`Inner::took`). Times alone. Nothing of what was paid, how much, or to whom.
#[derive(Serialize)]
struct Took {
    /// What the last payment waited for after the press: proofs, and blocks between its transactions
    proofs: u64,
    blocks: u64,
    /// How long the key took to build, once it is built
    key: Option<u64>,
    /// How long the last proof of one bundle took to make, whenever that was
    proof: Option<u64>,
    /// How long each of the engine's cores took over the same piece of work, all at once
    cores: Vec<u32>,
}

/// How long the key took to build, a proof of one bundle took to make, and each core took over
/// `core_work`: in milliseconds, 0 for not yet. Written on the cores that do the work.
static KEY_TOOK: AtomicU64 = AtomicU64::new(0);
static PROOF_TOOK: AtomicU64 = AtomicU64::new(0);
static CORES_TOOK: [AtomicU32; CORES_AT_MOST] = [const { AtomicU32::new(0) }; CORES_AT_MOST];
/// No engine runs on more cores than this (`app/web/worker.ts`)
const CORES_AT_MOST: usize = 16;

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Times a piece of work on a core that does it, into `took`. At least 1: 0 is "not yet".
fn timed<T>(took: &AtomicU64, work: impl FnOnce() -> T) -> T {
    let began = Date::now();
    let done = work();
    took.store(((Date::now() - began) as u64).max(1), Ordering::Relaxed);
    done
}

/// The same piece of work on every core of the engine at once, timed on each: which of them are
/// slow ones while all are busy. A phone has fast cores and slow ones, and a proof is cut into
/// as many pieces as there are cores. About a twentieth of a second on a fast core.
fn time_cores() {
    rayon::broadcast(|core| {
        let began = Date::now();
        // Eight sums that do not wait on each other, as the multiplications of a proof do not
        let mut sums = [0x9e37_79b9_7f4a_7c15u64, 3, 5, 7, 11, 13, 17, 19];
        for round in 0..CORE_WORK_ROUNDS {
            for sum in &mut sums {
                *sum = sum.wrapping_mul(*sum | 1).rotate_left(23) ^ round;
            }
        }
        std::hint::black_box(sums);
        if let Some(took) = CORES_TOOK.get(core.index()) {
            took.store(((Date::now() - began) as u32).max(1), Ordering::Relaxed);
        }
    });
}

const CORE_WORK_ROUNDS: u64 = 12_000_000;

/// The bundle that takes a payment's tokens out of their private side, proven as soon as the
/// payment is known (see `Inner::prove_tokens_bundle_ahead`)
struct TokensAhead {
    /// The payment it was built on. Every payment that takes the same notes out in the same way
    /// takes it: a sale on the market as it is at the press, when it was proven a moment before.
    plan: TokenPlan,
    proven: RefCell<Option<ProvenTokens>>,
    /// No more comes: it is proven, or it was given up
    ended: Cell<bool>,
    /// How often the node turned down a transaction that carried it
    refused: Cell<u8>,
}

/// How many transactions one question about what the node holds is of, at most
const MOST_ASKED_OF: usize = 20;

impl Ahead {
    /// Whether it is of the one payment `plan`: the coins a trade or a payment of a token waits for
    fn is_of(&self, plan: &Plan) -> bool {
        self.plans.len() == 1 && self.plans.iter().all(|one| one.same_as(plan))
    }
}

fn ahead_key(from: &str, to: Option<&str>, memo: Option<&str>, amount: &str) -> String {
    format!("{from}\n{}\n{amount}\n{}", to.unwrap_or_default().trim(), memo.unwrap_or_default())
}

#[derive(Clone, Default, Serialize)]
struct SendProgress {
    done: usize,
    total: usize,
    /// How much of a payment of coins is with the node so far, for one that goes as several
    /// transactions: where it stops part of the way, the screens know what is left to send
    #[serde(skip_serializing_if = "Option::is_none")]
    paid: Option<String>,
    /// The first transaction of the payment itself
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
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
    /// How much the wallet's other balance sends over first, where the one paid from does not
    /// hold all of it: the form says so, since that is a transaction more and a wait for its block
    #[serde(skip_serializing_if = "Option::is_none")]
    brings: Option<String>,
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
    /// What the wallet holds of it: its public and its private part together
    held: String,
    /// The two parts of that
    public: String,
    private: String,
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
    /// Its private coins: a buy the public balance does not hold is paid out of these where they
    /// hold it, and what it buys goes into the private balance
    private_coins: String,
    /// The wallet's first public address: every app that holds the phrase names the same one
    /// where an address has to stay the same, as for what is paid in from other networks
    first_address: String,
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
    /// trade makes a holding, "-1" where it ends one, else "0". Where the trade is `private`, the
    /// coin that opens the token's private side, which stays there for good: "1" for the first
    /// buy of the token paid out of a private balance, else "0".
    under: String,
    /// What the wallet's coins go down by in all (a buy) or up by (a sale)
    total: String,
    /// Coins for one whole token in this trade, and in the market after it
    price: f64,
    price_after: f64,
    /// Whether it is paid out of the private balance and what it brings goes into the private
    /// balance, in the one transaction: who traded is not on the chain
    private: bool,
}

#[derive(Serialize)]
struct Traded {
    id: String,
    tokens: String,
    coins: String,
}

/// A swap as the wallet's own screens show it: a trade, with everything the wallet does before
/// it by itself
#[derive(Serialize)]
struct SwapQuote {
    side: &'static str,
    ticker: String,
    /// Tokens got (a buy) or given (a sale)
    tokens: String,
    /// Coins paid (a buy) or got (a sale)
    coins: String,
    /// The fee the trade leaves in the market, and whether that is tokens and not coins
    market_fee: String,
    fee_in_tokens: bool,
    /// The network fees of every transaction it takes, and how many those are
    network_fee: String,
    transactions: usize,
    /// Coins that go under the holding it makes; with a minus, coins that come back from under
    /// the holdings it ends
    under: String,
    /// Coins for one whole token: in the market now, in this trade, and in the market after it
    price_now: f64,
    price: f64,
    price_after: f64,
    /// What the wallet's other balance sends over first, where the one this is made from is short
    #[serde(skip_serializing_if = "Option::is_none")]
    brings: Option<Brings>,
}

/// What one of the wallet's balances sends over to the other before a trade or a payment of a
/// token: the form says it, since it is a transaction more and a wait for its block
#[derive(Serialize)]
struct Brings {
    amount: String,
    ticker: String,
    /// "public" or "private": the balance it comes out of
    from: &'static str,
}

fn brings_of(forecast: &Forecast) -> Option<Brings> {
    forecast.brought().map(|(amount, ticker, from)| Brings { amount, ticker, from })
}

/// A payment of a token as the wallet's own screens show it
#[derive(Serialize)]
struct TokenQuote {
    ticker: String,
    network_fee: String,
    transactions: usize,
    /// Coins that go with the payment, under the holding it makes
    under: String,
    /// What the wallet's other balance sends over first, where the one this is made from is short
    #[serde(skip_serializing_if = "Option::is_none")]
    brings: Option<Brings>,
}

/// What the wallet was asked to do with a token, from the first transaction of it to the last
enum Intent {
    Trade { token: Hash, buy: bool, amount: u64 },
    Pay { token: Hash, from: TokenFrom, to: Destination, amount: u64, note: Vec<u8> },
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
    /// With `create_wallet`: the wallet takes the place of the one this browser has
    replace: Option<bool>,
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
    /// A few words that go with a payment of a token, in the open
    note: Option<String>,
    /// A note that goes with a private payment, sealed for its two sides
    memo: Option<String>,
    /// With `token_coins_ahead`: the payment is to an address that is not typed yet
    unaddressed: Option<bool>,
    /// The ids of transactions
    ids: Option<Vec<String>>,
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
            private: plan.brings_privately().is_some(),
        })
    }
}

impl TokenRow {
    fn of(wallet: &Wallet, id: Hash, descriptor: &Descriptor, market: &Market, held: (u64, u64), network: NetworkType) -> Self {
        let (public, private) = held;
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
            held: descriptor.format(public.saturating_add(private)),
            public: descriptor.format(public),
            private: descriptor.format(private),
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

/// A payment worked out for the screens: what leaves at once, and where the wallet's other balance
/// has to send something over first, the payment that is worked out once that has come
struct Paying {
    both: FromBoth,
    /// From where, to whom and how much, for a payment to an address
    then: Option<(Source, Destination, u64)>,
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
    /// The payment the open form is of, proven while the form is still read (see [`Ahead`])
    ahead: RefCell<Option<Rc<Ahead>>>,
    /// The same for the first transaction of a token's payment that takes a proof
    token_ahead: RefCell<Option<Rc<TokenAhead>>>,
    coins_ahead: RefCell<Option<Rc<CoinsAhead>>>,
    tokens_ahead: RefCell<Option<Rc<TokensAhead>>>,
    /// Closed once the proving key is built on the other cores; none before that is asked for (see `key`)
    key_built: RefCell<Option<async_channel::Receiver<()>>>,
    /// A payment is being sent: nothing is proven ahead meanwhile, least of all that payment again
    sending: Cell<bool>,
    /// What the payment being sent, or the last one, waited for
    waited: Cell<Waited>,
    /// Until when the background combining rests, and how many of its transactions in a row the
    /// node turned down (see `rest_after_combining` and `rest_after_refusals`)
    combine_rests: Cell<(Option<Instant>, u32)>,
    /// Told when a wallet was just opened, so that it is brought up to date at once
    opened: (async_channel::Sender<()>, async_channel::Receiver<()>),
    /// The node's block count as last heard, for when the node cannot be reached
    blocks: Cell<u64>,
    /// How far the node's chain reaches, as last heard: the screens are told from this, so that
    /// their questions never wait for the node
    newest: Cell<Option<u64>>,
    /// When a payment was last priced or sent
    paying: Cell<Option<Instant>>,
    /// The payments handed to the node that the wallet has not read yet
    handed: RefCell<Handed>,
    /// Whether this connection's node was asked to tell what the chain takes in
    /// What the node was asked to tell of payments, while it is (see `dahba_wallet::Handed`)
    hears_of_payments: RefCell<Option<Scope>>,
    /// What the node tells is told to this listener of the connection's (see `Inner::hear`).
    /// None until the connection was first made.
    listener: Cell<Option<ListenerId>>,
    /// Told of every new block the node tells of: what wakes the reading of the chain
    block: (async_channel::Sender<()>, async_channel::Receiver<()>),
    /// The revision of its API the node says, asked once for a connection: what it can be asked
    node: Cell<Option<(u16, u16)>>,
    /// When the node last gave nothing to make counted coins ready to pay with
    woke_none: Cell<Option<(Instant, u32)>>,
    /// Whether the node answered from its book of block rewards, and when it was asked
    /// (see `Self::book_answers`)
    book: Cell<Option<(Instant, bool)>>,
    /// Whether the node said then that its book is behind the chain: asked again sooner
    book_behind: Cell<bool>,
    /// Since when the node has given nothing of the rewards the wallet owes itself, and how
    /// many times it was asked since
    book_silent: Cell<Option<(Instant, u32)>>,
    /// The book gave nothing for too long: the wallet's rewards are found by reading every
    /// block, as before nodes had one, for as long as this page is open
    book_off: Cell<bool>,
    /// When the node last gave nothing for the notes the wallet lacks (see `Self::fetch_memos`)
    memos_failed: Cell<Option<Instant>>,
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
            ahead: RefCell::new(None),
            token_ahead: RefCell::new(None),
            coins_ahead: RefCell::new(None),
            tokens_ahead: RefCell::new(None),
            key_built: RefCell::new(None),
            sending: Cell::new(false),
            waited: Cell::new(Waited::default()),
            combine_rests: Cell::new((None, 0)),
            opened: async_channel::unbounded(),
            blocks: Cell::new(0),
            newest: Cell::new(None),
            paying: Cell::new(None),
            handed: RefCell::new(Handed::default()),
            hears_of_payments: RefCell::new(None),
            listener: Cell::new(None),
            block: async_channel::bounded(1),
            node: Cell::new(None),
            woke_none: Cell::new(None),
            book: Cell::new(None),
            book_behind: Cell::new(false),
            book_silent: Cell::new(None),
            book_off: Cell::new(false),
            memos_failed: Cell::new(None),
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
        // What the node tells goes to a listener of the connection's, and the node is told what
        // that listener wants to hear. (Asked for no listener, the connection refuses, and the
        // wallet hears of no block: it then looks every `FALLBACK` and no sooner.)
        let (sender, told) = async_channel::unbounded();
        let listener = inner.rpc.register_new_listener(ChannelConnection::new("dahba-web-wallet", sender, ChannelType::Closable));
        inner.listener.set(Some(listener));
        wasm_bindgen_futures::spawn_local({
            let inner = inner.clone();
            async move { inner.hear(told).await }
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
    /// built the first private payment waits for it. The screens ask for it when a form that can
    /// pay privately opens.
    pub fn warm_up(&self) {
        // On the other cores, so that this one goes on answering the screens. An engine with one
        // core builds it at the first private payment, as before: building it here would have
        // every answer wait for it.
        if self.inner.threads {
            let _ = self.inner.key_building();
        }
    }
}

impl Inner {
    async fn command(self: &Rc<Self>, command: &str, a: Arguments) -> CommandResult<JsValue> {
        let missing = || format!("The command {command} came without what it needs.");
        match command {
            "status" => to_js(&self.status().await),
            "new_seed_phrase" => to_js(&self.new_seed_phrase(a.words.ok_or_else(missing)?).await?),
            "create_wallet" => to_js(&self.create_wallet(a.phrase.ok_or_else(missing)?, a.password.unwrap_or_default(), a.replace.unwrap_or(false)).await?),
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
            "quote" => to_js(&self.quote(a.from.ok_or_else(missing)?, a.to, a.memo, a.amount.ok_or_else(missing)?).await?),
            "waits" => to_js(&self.waits(a.ids.ok_or_else(missing)?).await?),
            "prove_ahead" => to_js(&self.prove_ahead(a.from.ok_or_else(missing)?, a.to, a.memo, a.amount.ok_or_else(missing)?).await?),
            "send" => {
                let fee = a.fee.ok_or_else(missing)?;
                to_js(&self.send(a.from.ok_or_else(missing)?, a.to, a.memo, a.amount.ok_or_else(missing)?, fee).await?)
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
            "swap_quote" => {
                let (token, side) = (token_id(&a.token.ok_or_else(missing)?)?, a.side.ok_or_else(missing)?);
                to_js(&self.swap_quote(token, &side, &a.amount.ok_or_else(missing)?).await?)
            }
            "swap" => {
                let (token, side) = (token_id(&a.token.ok_or_else(missing)?)?, a.side.ok_or_else(missing)?);
                to_js(&self.swap(token, &side, &a.amount.ok_or_else(missing)?, a.least.as_deref()).await?)
            }
            "swap_ahead" => {
                let (token, side) = (token_id(&a.token.ok_or_else(missing)?)?, a.side.ok_or_else(missing)?);
                // Nothing is said of a swap that cannot be worked out: there is nothing to prove ahead then
                self.swap_ahead(token, &side, a.amount.as_deref().unwrap_or_default()).await;
                to_js(&())
            }
            "token_quote" => {
                let token = token_id(&a.token.ok_or_else(missing)?)?;
                let amount = a.amount.ok_or_else(missing)?;
                let intent = self.payment_of(token, a.from.as_deref(), a.to.as_deref(), &amount, a.note.as_deref(), a.memo.as_deref()).await?;
                let forecast = self.forecast(&intent).await?;
                to_js(&TokenQuote {
                    ticker: forecast.descriptor.ticker.clone(),
                    network_fee: format_amount(forecast.fee),
                    transactions: forecast.transactions,
                    under: signed_amount(forecast.under),
                    brings: brings_of(&forecast),
                })
            }
            "token_prove_ahead" => {
                let token = token_id(&a.token.ok_or_else(missing)?)?;
                let amount = a.amount.ok_or_else(missing)?;
                let intent = self.payment_of(token, a.from.as_deref(), a.to.as_deref(), &amount, a.note.as_deref(), a.memo.as_deref()).await?;
                to_js(&self.token_prove_ahead(&intent).await?)
            }
            "token_coins_ahead" => {
                let token = token_id(&a.token.ok_or_else(missing)?)?;
                // Nothing is said of a payment that cannot be worked out: there is nothing to prove ahead then
                if let Ok(intent) = self.smallest_payment_of(token, a.from.as_deref(), a.to.as_deref(), a.unaddressed == Some(true)).await {
                    self.token_coins_ahead(&intent).await;
                }
                to_js(&())
            }
            "token_send" => {
                let token = token_id(&a.token.ok_or_else(missing)?)?;
                let amount = a.amount.ok_or_else(missing)?;
                let intent = self.payment_of(token, a.from.as_deref(), a.to.as_deref(), &amount, a.note.as_deref(), a.memo.as_deref()).await?;
                let transactions = self.forecast(&intent).await?.transactions;
                self.sends();
                let sent = self.carry_out(&intent, transactions, None).await;
                self.sending.set(false);
                to_js(&sent?.0.to_string())
            }
            "took" => to_js(&self.took()),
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

    /// Saves what the wallet has read. Returns what that cost: how long it took, and how many bytes.
    async fn save_cache(&self, session: &Session) -> (Duration, usize) {
        let started = Instant::now();
        // The spends first: what is saved of them has to cover every block the saved wallet has read
        if session.check.is_some() {
            self.save_spends(session).await;
        }
        // Written once, there where it is sealed: a wallet that mined saves hundreds of megabytes
        let state = &session.wallet.state;
        let Some(size) = bincode::serialized_size(state).ok().and_then(|size| usize::try_from(size).ok()) else { return Default::default() };
        let mut written = true;
        let file = session.vault.seal_from(size, |file| written = bincode::serialize_into(file, state).is_ok());
        if !written {
            return Default::default();
        }
        let _ = self.host.write(&self.cache_key(), &file).await;
        (started.elapsed(), size)
    }

    async fn load_cache(&self, vault: &Vault) -> State {
        let file = self.host.read(&self.cache_key()).await;
        file.and_then(|file| vault.unseal_whole(file).ok()).and_then(|bytes| bincode::deserialize(&bytes).ok()).unwrap_or_default()
    }

    fn settled_key(&self) -> String {
        format!("{SETTLED_KEY}-{}", self.network)
    }

    /// The settled state that was saved (see `SETTLED_KEY`). A wallet that has read nothing has
    /// no use for one: what is there was read another way, and goes.
    async fn load_settled(&self, vault: &Vault, wallet: &Wallet) -> Option<Saved> {
        if wallet.state.cursor.is_none() {
            let _ = self.host.remove(&self.settled_key()).await;
            return None;
        }
        // Held beside the wallet's own counted coins, it is their memory wherever the two are the same
        self.host.read(&self.settled_key()).await.and_then(|file| vault.unseal_whole(file).ok()).and_then(|written| wallet.saved(&written))
    }

    /// Keeps the saved settled state in step with the wallet: one that is of no use any more
    /// (`Wallet::saved_is_stale`) goes, and a newer one is saved when there is one, no more often
    /// than its cost allows, or `at_once`: when the wallet has just taken its place, which is all
    /// a wallet made a moment ago has to go back to, and as it locks.
    async fn keep_settled(&self, session: &mut Session, at_once: bool) {
        if session.wallet.saved_is_stale() {
            let _ = self.host.remove(&self.settled_key()).await;
            if let Ok(mut settled) = session.settled.lock() {
                *settled = None;
            }
            session.wallet.forget_saved();
            session.settled_saved = None;
        }
        let Some((blue_score, saved)) = session.wallet.settled(SETTLED_UNDER) else { return };
        let due = session.settled_saved.is_none_or(|(saved, at, (took, bytes))| {
            blue_score > saved && (at_once || at.elapsed() >= between_saves(SETTLED_INTERVAL, took, bytes.saturating_mul(2)))
        });
        if !due {
            return;
        }
        let started = Instant::now();
        let mut written = true;
        let file = session.vault.seal_from(saved.len(), |file| written = saved.write(file));
        if written && self.host.write(&self.settled_key(), &file).await.is_ok() {
            session.settled_saved = Some((blue_score, Instant::now(), (started.elapsed(), saved.len())));
            if let Ok(mut settled) = session.settled.lock() {
                *settled = Some(saved);
            }
        }
    }

    fn made_key(&self) -> String {
        format!("{MADE_KEY}-{}", self.network)
    }

    /// The block that was the node's newest when this browser made the wallet's phrase, if it did
    async fn load_made(&self, vault: &Vault) -> Option<Hash> {
        let file = self.host.read(&self.made_key()).await?;
        vault.unseal(&file).ok().and_then(|bytes| Hash::try_from_slice(&bytes).ok())
    }

    fn check_key(&self) -> String {
        format!("{CHECK_KEY}-{}", self.network)
    }

    /// Saves what the second wallet has read. Returns what that cost, as `save_cache` does.
    async fn save_check(&self, vault: &Vault, check: &Wallet) -> CommandResult<(Duration, usize)> {
        let started = Instant::now();
        let bytes = bincode::serialize(&check.state).map_err(text)?;
        self.host.write(&self.check_key(), &vault.seal(&bytes)).await?;
        Ok((started.elapsed(), bytes.len()))
    }

    fn spends_key(&self) -> String {
        format!("{SPENDS_KEY}-{}", self.network)
    }

    /// Saves the nullifiers the wallet on screen keeps while its second wallet reads (see [`Check`])
    async fn save_spends(&self, session: &Session) {
        let spends = match session.wallet.spends() {
            Some(spends) => Spends::Kept(spends.iter().copied().collect()),
            None => Spends::TooMany,
        };
        if let Ok(bytes) = bincode::serialize(&spends) {
            let _ = self.host.write(&self.spends_key(), &session.vault.seal(&bytes)).await;
        }
    }

    /// The nullifiers that were saved. `None` where there are none to read: the wallet was
    /// last open in a version that kept none.
    async fn load_spends(&self, vault: &Vault) -> Option<Spends> {
        let file = self.host.read(&self.spends_key()).await?;
        vault.unseal(&file).ok().and_then(|bytes| bincode::deserialize(&bytes).ok())
    }

    /// What the second wallet had read when it was last saved (see [`Check`]). A file that is
    /// there and cannot be read still says that the wallet passed over block rewards: they are
    /// then looked for from the first block.
    async fn load_check(&self, vault: &Vault) -> Option<State> {
        let file = self.host.read(&self.check_key()).await?;
        Some(vault.unseal(&file).ok().and_then(|bytes| bincode::deserialize(&bytes).ok()).unwrap_or_default())
    }

    async fn status(&self) -> Status {
        let has_wallet = self.host.read(WALLET_KEY).await.is_some();
        Status { has_wallet, unlocked: self.session.lock().await.is_some(), has_password: true, replaces: true, memos: true }
    }

    async fn open(&self, wallet: Wallet, vault: Vault, check: Option<Wallet>, settled: Option<Saved>, made_here: bool) {
        *self.session.lock().await = Some(Session::new(wallet, vault, check, settled, made_here));
        let _ = self.opened.0.try_send(());
        // The key private payments are proven with takes seconds to build, more on a phone: it
        // is started as soon as there is a wallet that could pay, on the other cores, and no
        // payment that comes later than that waits for it. An engine with one core builds it at
        // the first private payment: building it here would have every answer wait for it.
        if self.threads {
            let _ = self.key_building();
        }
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

    /// Creates the wallet from a seed phrase (new or being restored) and unlocks it.
    ///
    /// `replace`: in the place of the wallet this browser has, for a password that was forgotten,
    /// which nothing can bring back. The wallet that was here is then gone from this browser, and
    /// only its seed phrase reaches its coins again. Nothing of it is touched before the new one
    /// is known to be good: a phrase or a password that is turned down leaves it as it was.
    async fn create_wallet(&self, phrase: String, password: String, replace: bool) -> CommandResult<()> {
        if !replace && self.host.read(WALLET_KEY).await.is_some() {
            return Err("This browser already has a wallet.".into());
        }
        if password.chars().count() < SHORTEST_PASSWORD {
            return Err(format!("Use a password of at least {SHORTEST_PASSWORD} characters."));
        }
        let mut wallet = Wallet::new(&phrase, self.network, State::default()).map_err(text)?;
        wallet.keep_awake_at_most(Some(AWAKE_AT_MOST));
        // A phrase this page made itself: the wallet begins where the chain was then. Any other
        // phrase is one being restored, and reads everything.
        let made_here = || self.made.borrow().iter().find(|(made, _)| made.split_whitespace().eq(phrase.split_whitespace())).map(|made| made.1);
        // Made here, and the node has not said yet where the chain is: a page that was opened a
        // moment ago is still on its way to the node. Waited for now, while the wallet does not
        // exist and has shown its addresses to nobody, so nothing can have been paid to it. One
        // new wallet in three read the whole chain when its buttons were pressed at once.
        if made_here() == Some(None) {
            let asked = Instant::now();
            while made_here() == Some(None) && asked.elapsed() < MADE_WAIT {
                if self.rpc.is_connected() {
                    self.note_where_made().await;
                }
                if made_here() == Some(None) {
                    sleep(Duration::from_millis(50)).await;
                }
            }
        }
        let made = made_here().flatten();
        if let Some(newest) = made {
            wallet.made_new(newest);
        }
        let vault = Vault::create(&password);
        let file = serde_json::to_vec(&WalletFile { phrase }).map_err(text)?;
        // A wallet that was here until now is closed first, and what it read is not saved
        self.drop_ahead();
        self.session.lock().await.take();
        self.host.write(WALLET_KEY, &vault.seal(&file)).await?;
        // What the wallet before read, on every network: none of it opens with this one's password
        for network in [NetworkType::Mainnet, NetworkType::Testnet, NetworkType::Devnet, NetworkType::Simnet] {
            for kept in [CACHE_KEY, CHECK_KEY, SPENDS_KEY, SETTLED_KEY, MADE_KEY] {
                let _ = self.host.remove(&format!("{kept}-{network}")).await;
            }
        }
        // Where the chain was when the phrase was made is kept for as long as the wallet is: a
        // page loaded later knows it too
        if let Some(newest) = made {
            let _ = self.host.write(&self.made_key(), &vault.seal(&newest.as_bytes())).await;
        }
        self.made.borrow_mut().clear();
        self.open(wallet, vault, None, None, made.is_some()).await;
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
        let mut wallet = Wallet::new(&phrase, self.network, self.load_cache(&vault).await).map_err(text)?;
        wallet.keep_awake_at_most(Some(AWAKE_AT_MOST));
        if let Some(made) = self.load_made(&vault).await {
            wallet.was_made_at(made);
        }
        let settled = self.load_settled(&vault, &wallet).await;
        // A second wallet that was saved with far more notes than one keeps now is of a version
        // that kept a note for every mined coin, and of a phrase that mined more than this
        // engine holds: it looks from the first block again, and counts
        let check = self.load_check(&vault).await.map(|state| if state.notes.len() > 2 * AWAKE_AT_MOST { State::default() } else { state });
        if check.is_some() {
            match self.load_spends(&vault).await {
                Some(Spends::Kept(spends)) => wallet.keep_spends(Some(spends.into_iter().collect())),
                Some(Spends::TooMany) => {}
                // Saved by a version that kept none. The wallet on screen reads again what it
                // passed over, a matter of seconds, and keeps them this time.
                None => {
                    wallet.read_again();
                    wallet.keep_spends(Some(Default::default()));
                }
            }
        }
        let check = check.map(|state| wallet.beside(state));
        self.open(wallet, vault, check, settled, false).await;
        Ok(())
    }

    async fn lock(&self) {
        self.drop_ahead();
        if let Some(mut session) = self.session.lock().await.take() {
            self.save_cache(&session).await;
            if let Some(check) = &session.check {
                let _ = self.save_check(&session.vault, &check.wallet).await;
            }
            self.keep_settled(&mut session, true).await;
        }
    }

    /// What the second wallet has found so far that the wallet on screen does not hold (see
    /// [`Check`]): mined coins, which show in the balance as they are counted. Not before the
    /// wallet on screen has read up to the newest block, which is what makes the number exact.
    fn found(session: &Session) -> u64 {
        let found = session.check.as_ref().filter(|_| session.read_to.is_some()).and_then(|check| session.wallet.found_beside(&check.wallet));
        found.unwrap_or(0)
    }

    async fn overview(&self) -> CommandResult<Overview> {
        // The balances show whether or not the node can be reached; only "up to date" needs it.
        // What the node said is what the reading of the chain heard last: a screen that asked the
        // node itself here waited as long as the node took, with the balances already known.
        let newest = self.newest.get().filter(|_| self.rpc.is_connected());
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let wallet = &session.wallet;
        let mut balance = wallet.balance();
        // The mined coins counted so far behind the screen are the wallet's too
        balance.private = balance.private.saturating_add(Self::found(session));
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
            // The ones it will not make ready to pay with: past the notes this engine holds
            counted_only: wallet.counted_only().saturating_sub(AWAKE_AT_MOST.saturating_sub(wallet.state.notes.len())),
            pieces_per_payment: MAX_SPENDS,
            // Without threads nothing is combined in the background, and the switch says so
            auto_combine: self.threads && self.auto_combine.get(),
            combining: self.combining.get(),
            public_address: wallet.public_address().to_string(),
            private_address: wallet.private_address(),
            activity: wallet.state.recent_payments(RECENT_PAYMENTS).into_iter().map(|line| ActivityRow::of(&wallet.state, line)).collect(),
            network: network_name(self.network),
            test: false,
            blocks: self.blocks.get(),
            peers: 0,
            up_to_date,
            read_part: newest.filter(|newest| *newest > 0).map(|newest| (wallet.state.blue_score as f64 / newest as f64).min(1.0)),
            // Never shown as nothing done: the first of the book is read within the second
            checking_part: wallet.owed_part().map(|part| part.max(0.01)).or_else(|| {
                session.check.as_ref().zip(newest.filter(|newest| *newest > 0)).map(|(check, newest)| (check.wallet.state.blue_score as f64 / newest as f64).min(1.0))
            }),
            landed: self.handed.borrow().landed(),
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

    /// Works out a payment, as one transaction or as several. No address means the wallet's own
    /// other balance. `memo`: the note that goes with it.
    async fn plan(&self, from: &str, to: Option<&str>, memo: Option<&str>, amount: &str) -> CommandResult<Vec<Plan>> {
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let wallet = &session.wallet;
        let destination = match to {
            Some(address) => wallet.parse_destination(address).map_err(text)?,
            None => wallet.own_destination(source),
        };
        let destination = destination.saying(memo.unwrap_or_default()).map_err(text)?;
        wallet.plan_all(source, destination, amount, feerate).map_err(|err| match err {
            // The balance holds mined coins the second wallet has found and this one has not read
            // yet (see `Check`): they cannot be paid from before they are taken over, and the
            // answer says so, in place of "0 is available" under a balance that shows them
            dahba_wallet::Error::InsufficientFunds { needed, available } if source == Source::Private && Self::found(session) > 0 => {
                format!("Not enough funds yet. This needs {needed} and {available} can be sent now. Mined coins can be sent once they are counted.")
            }
            err => text(err),
        })
    }

    /// Works out a payment to an address as `plan` does, and what the wallet's other balance
    /// sends over first where the one picked does not hold it (`Wallet::plan_from_both`). A move
    /// between the wallet's own balances is out of the one it names alone.
    async fn plan_both(&self, from: &str, to: Option<&str>, memo: Option<&str>, amount: &str) -> CommandResult<Paying> {
        let Some(address) = to else {
            let pays = self.plan(from, None, memo, amount).await?;
            return Ok(Paying { both: FromBoth { brings: vec![], pays, fee_then: 0, pays_then: 0 }, then: None });
        };
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let destination = session.wallet.parse_destination(address).and_then(|to| to.saying(memo.unwrap_or_default())).map_err(text)?;
        let both = session.wallet.plan_from_both(source, destination.clone(), amount, feerate).map_err(|err| match err {
            // As in `plan`: mined coins the second wallet has found cannot be paid from yet
            dahba_wallet::Error::InsufficientFunds { needed, available } if Self::found(session) > 0 => {
                format!("Not enough funds yet. This needs {needed} and {available} can be sent now. Mined coins can be sent once they are counted.")
            }
            err => text(err),
        })?;
        Ok(Paying { both, then: Some((source, destination, amount)) })
    }

    async fn quote(&self, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<Quote> {
        let Paying { both, then } = self.plan_both(&from, to.as_deref(), memo.as_deref(), &amount).await?;
        let fee = both.fee();
        let amount = then.as_ref().map_or_else(|| total_of(&both.pays).1, |(_, _, amount)| *amount);
        let to_private = match &then {
            Some((_, destination, _)) => matches!(destination, Destination::Private(_)),
            None => both.pays.iter().any(|plan| matches!(plan.destination, Destination::Private(_))),
        };
        let brings = (!both.brings.is_empty()).then(|| format_amount(total_of(&both.brings).1));
        Ok(Quote { transactions: both.transactions(), fee: format_amount(fee), total: format_amount(amount.saturating_add(fee)), to_private, brings })
    }

    /// The payment itself, once what the wallet's other balance sent over can be spent: a private
    /// piece a moment after its block, when the chain's tree covers it
    async fn plan_once_brought(&self, source: Source, destination: Destination, amount: u64) -> CommandResult<Vec<Plan>> {
        let came = Instant::now();
        loop {
            let feerate = self.feerate().await?;
            let planned = {
                let session = self.session.lock().await;
                session.as_ref().ok_or(LOCKED)?.wallet.plan_all(source, destination.clone(), amount, feerate)
            };
            match planned {
                Err(dahba_wallet::Error::InsufficientFunds { .. }) if came.elapsed() < STEP_PATIENCE => sleep(STEP_LOOKS_EVERY).await,
                planned => return planned.map_err(text),
            }
        }
    }

    /// Has the proving key built on the other cores, once: what it answers is closed when the key
    /// is there.
    fn key_building(&self) -> async_channel::Receiver<()> {
        self.key_built
            .borrow_mut()
            .get_or_insert_with(|| {
                let (building, built) = async_channel::bounded::<()>(1);
                rayon::spawn(move || {
                    timed(&KEY_TOOK, dahba_wallet::warm_up);
                    // Right after seconds of work on every core, when the system has them at the
                    // speed a proof finds them at, and before anything else is started on them
                    time_cores();
                    drop(building);
                });
                built
            })
            .clone()
    }

    /// Waits for the proving key. Every proof on the other cores comes after this, and none is
    /// started beside the building: a core that builds the key takes other work while it waits
    /// for its parts, and a proof it took there would wait for the key that same core is in the
    /// middle of building, for good.
    async fn key(&self) {
        let built = self.key_building();
        let _ = built.recv().await;
    }

    /// Proves and signs. With threads the proof is made on the other cores and this code goes on
    /// following the chain meanwhile; without them everything waits for it.
    async fn seal(&self, unsealed: Unsealed) -> CommandResult<Transaction> {
        if self.threads {
            if unsealed.has_private_side() {
                self.key().await;
            }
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
        let transaction = self.make_plan(plan).await?;
        let sent = self.rpc.submit_transaction((&transaction).into(), false).await.map_err(text);
        if sent.is_err() {
            self.release(std::slice::from_ref(plan)).await;
        }
        sent
    }

    /// Builds one transaction of a payment, proof and all, and sets its funds aside. Nothing of
    /// it has left this browser yet.
    async fn make_plan(&self, plan: &Plan) -> CommandResult<Transaction> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare(plan).map_err(text)?;
            wallet.reserve(plan);
            unsealed
        };
        let waits = Instant::now();
        let made = self.seal(unsealed).await;
        self.waited_for_proofs(waits);
        if made.is_err() {
            self.release(std::slice::from_ref(plan)).await;
        }
        made
    }

    /// Counts the time since `since` as waited for proofs by the payment being sent, where one is
    fn waited_for_proofs(&self, since: Instant) {
        if self.sending.get() {
            let mut waited = self.waited.get();
            waited.proofs = waited.proofs.saturating_add(millis(since.elapsed()));
            self.waited.set(waited);
        }
    }

    /// Marks a payment a person pressed as being sent, until `sending` is set back: nothing is
    /// proven ahead meanwhile, and what it waits for is counted from nothing
    fn sends(&self) {
        self.sending.set(true);
        self.waited.set(Waited::default());
    }

    /// How long the parts of a private payment take here (`Took`)
    fn took(&self) -> Took {
        let waited = self.waited.get();
        let once = |took: &AtomicU64| Some(took.load(Ordering::Relaxed)).filter(|took| *took > 0);
        let cores = CORES_TOOK.iter().map(|took| took.load(Ordering::Relaxed)).take_while(|took| *took > 0).collect();
        Took { proofs: waited.proofs, blocks: waited.blocks, key: once(&KEY_TOOK), proof: once(&PROOF_TOOK), cores }
    }

    /// Frees the funds of plans whose transactions did not go out after all
    async fn release(&self, plans: &[Plan]) {
        if let Some(session) = self.session.lock().await.as_mut() {
            for plan in plans {
                session.wallet.release(plan);
            }
        }
    }

    /// Whether the node holds a transaction for a block to take. None where the node cannot be
    /// asked just now.
    async fn holds(&self, id: TransactionId) -> Option<bool> {
        match self.rpc.get_mempool_entry(id, true, false).await {
            Ok(_) => Some(true),
            // The node answers that it has no such transaction; a node that does not answer says nothing
            Err(_) if self.rpc.is_connected() => Some(false),
            Err(_) => None,
        }
    }

    /// One transaction of a payment, made and not yet handed to the node, its funds set aside:
    /// the one proven ahead where there is one, else built and proven now
    async fn make(&self, ahead: Option<&Ahead>, index: usize, plan: &Plan) -> CommandResult<Transaction> {
        if let Some(ahead) = ahead {
            let waits = Instant::now();
            let proven = loop {
                if let Some(transaction) = ahead.sealed.borrow().get(index) {
                    break Some(transaction.clone());
                }
                if ahead.ended.get() {
                    break None;
                }
                sleep(Duration::from_millis(15)).await;
            };
            self.waited_for_proofs(waits);
            if let Some(transaction) = proven {
                match self.session.lock().await.as_mut() {
                    Some(session) => session.wallet.reserve(plan),
                    None => return Err(LOCKED.into()),
                }
                return Ok(transaction);
            }
        }
        self.make_plan(plan).await
    }

    /// Hands a transaction that was made to the node. A refusal the node still holds the
    /// transaction after is no refusal: the answer was lost on the way, and saying "not sent"
    /// would have the same coins sent twice. Where the node cannot say whether it holds it, that is
    /// what is answered, and the funds stay set aside. One that was proven ahead (`anew`) and is
    /// turned down is of a moment ago (a piece that was spent since): it is made anew, once.
    async fn hand_over(&self, transaction: &Transaction, plan: &Plan, anew: bool) -> CommandResult<TransactionId> {
        let refused = match self.rpc.submit_transaction(transaction.into(), false).await {
            Ok(id) => return Ok(id),
            Err(err) => text(err),
        };
        match self.holds(transaction.id()).await {
            Some(true) => return Ok(transaction.id()),
            Some(false) => self.release(std::slice::from_ref(plan)).await,
            None => return Err(NO_ANSWER.into()),
        }
        if !anew {
            return Err(refused);
        }
        let again = self.make_plan(plan).await?;
        Box::pin(self.hand_over(&again, plan, false)).await
    }

    /// Of these transactions, the ones the node holds for a block to take. One it does not hold is
    /// in a block already, or it is gone: the node was started anew, or dropped it. The screens ask
    /// for payments that show in no block long after they were sent, to say of the gone ones that
    /// they were not sent. Fails where the node cannot be asked: nothing is then said of any.
    async fn waits(&self, ids: Vec<String>) -> CommandResult<Vec<String>> {
        let mut waiting = vec![];
        for id in ids.into_iter().take(MOST_ASKED_OF) {
            let Ok(transaction) = id.parse::<TransactionId>() else { continue };
            match self.rpc.get_mempool_entry(transaction, true, false).await {
                Ok(_) => waiting.push(id),
                // The node answers that it has no such transaction; a node that does not answer says nothing
                Err(_) if self.rpc.is_connected() => {}
                Err(err) => return Err(text(err)),
            }
        }
        Ok(waiting)
    }

    /// What was proven ahead is let go: nothing waits for it any more
    fn drop_ahead(&self) {
        if let Some(ahead) = self.ahead.borrow_mut().take() {
            ahead.wanted.set(false);
        }
        if let Some(ahead) = self.token_ahead.borrow_mut().take() {
            ahead.wanted.set(false);
        }
        self.coins_ahead.borrow_mut().take();
        self.tokens_ahead.borrow_mut().take();
    }

    /// Proves the payment a form is of while the form is still being read, so that the press only
    /// has to send it. The proof is most of what a private payment waits for, and it is the same
    /// whenever it is made: it leaves this computer at the press, and not before. Asked again for
    /// another payment, the one before is dropped. Nothing is held back for it: what the wallet
    /// can spend reads as before, and a proof that the chain has moved past is made anew at the press.
    async fn prove_ahead(&self, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<()> {
        // Only where proofs are made on the other cores: else the page would stand still under the form
        if !self.threads || self.sending.get() {
            return Ok(());
        }
        let key = ahead_key(&from, to.as_deref(), memo.as_deref(), &amount);
        if self.ahead.borrow().as_ref().is_some_and(|ahead| ahead.key == key) {
            return Ok(());
        }
        let paying = self.plan_both(&from, to.as_deref(), memo.as_deref(), &amount).await?;
        // A payment that waits for coins of the other balance is worked out when they came
        if !paying.both.brings.is_empty() {
            return Ok(());
        }
        self.prove_plans_ahead(key, paying.both.pays).await;
        Ok(())
    }

    /// Proves `plans` in their order, as [`Ahead`] for `key`, until another payment takes their place
    async fn prove_plans_ahead(&self, key: String, plans: Vec<Plan>) {
        let ahead = Rc::new(Ahead { key, plans, sealed: RefCell::new(vec![]), wanted: Cell::new(true), ended: Cell::new(false) });
        if let Some(before) = self.ahead.borrow_mut().replace(ahead.clone()) {
            before.wanted.set(false);
        }
        for plan in &ahead.plans {
            if !ahead.wanted.get() {
                break;
            }
            let unsealed = match self.session.lock().await.as_ref() {
                Some(session) => session.wallet.prepare(plan).ok(),
                None => None,
            };
            let Some(transaction) = (match unsealed {
                Some(unsealed) => self.seal(unsealed).await.ok(),
                None => None,
            }) else {
                break;
            };
            ahead.sealed.borrow_mut().push(transaction);
        }
        ahead.ended.set(true);
    }

    /// Sends a payment and returns the id of its first transaction. `fee` is the fee the screen
    /// showed: the payment is not sent if it would now cost more, and that holds for the whole of
    /// it, also where it is worked out again after the wallet's other balance sent coins over. A
    /// payment out of many pieces of private funds goes as several transactions. All of them are
    /// made before the first is handed to the node, so that one that cannot be made stops the
    /// payment with nothing sent; the screens are told after each how much is paid so far, and
    /// where the node still stops it part of the way the refusal says how much went and how much
    /// did not.
    async fn send(&self, from: String, to: Option<String>, memo: Option<String>, amount: String, fee: String) -> CommandResult<String> {
        self.sends();
        let sent = self.send_now(from, to, memo, amount, fee).await;
        self.sending.set(false);
        sent
    }

    async fn send_now(&self, from: String, to: Option<String>, memo: Option<String>, amount: String, fee: String) -> CommandResult<String> {
        let Paying { both, then } = self.plan_both(&from, to.as_deref(), memo.as_deref(), &amount).await?;
        let Some(shown) = parse_amount(&fee).filter(|shown| both.fee() <= *shown) else {
            return Err(FEE_WENT_UP.into());
        };
        let forecast = both.transactions();
        let own = then.is_none();
        // What stops the payment before any of it went to the receiver: said as it is, and with
        // it that coins were moved between the wallet's own balances where some were
        let before = |brought: usize, err: String| match brought {
            0 => err,
            _ => only_brought(&err),
        };
        // The node tells when the chain has taken a payment in: asked before any goes
        self.hear_of_payments().await;
        // What the other balance sends over goes first, and the payment is worked out once the
        // wallet can spend it
        let brought = both.brings.len();
        for (done, bring) in both.brings.iter().enumerate() {
            let id = self.send_plan(bring).await.map_err(|err| before(done, err))?;
            self.handed.borrow_mut().handed(id, Instant::now());
            self.host.tell(SEND_PROGRESS, &SendProgress { done: done.saturating_add(1), total: forecast, ..Default::default() });
        }
        let plans = match then.filter(|_| brought > 0) {
            Some((source, destination, amount)) => {
                self.host.changed();
                self.landed(|wallet| both.brings.iter().all(|bring| wallet.has_landed(bring))).await.map_err(|err| before(brought, err))?;
                let pays = self.plan_once_brought(source, destination, amount).await.map_err(|err| before(brought, err))?;
                // Worked out at the fee of this moment: all of it still costs no more than was shown
                if both.fee_with(&pays) > shown {
                    return Err(before(brought, FEE_WENT_UP.into()));
                }
                pays
            }
            None => both.pays,
        };
        let total = brought.saturating_add(plans.len());
        // What was proven ahead is used where it is of this very payment, out of the very same pieces
        let ahead = self.ahead.borrow_mut().take();
        let ahead = ahead.filter(|ahead| {
            let same = ahead.key == ahead_key(&from, to.as_deref(), memo.as_deref(), &amount)
                && ahead.plans.len() == plans.len()
                && ahead.plans.iter().zip(&plans).all(|(one, other)| one.same_as(other));
            if !same {
                ahead.wanted.set(false);
            }
            same
        });
        // Every transaction of the payment is made before the first is handed to the node
        let mut made = Vec::with_capacity(plans.len());
        for (index, plan) in plans.iter().enumerate() {
            match self.make(ahead.as_deref(), index, plan).await {
                Ok(transaction) => made.push(transaction),
                Err(err) => {
                    self.release(plans.get(..index).unwrap_or_default()).await;
                    return Err(before(brought, err));
                }
            }
        }
        let asked = total_of(&plans).1;
        let (mut first, mut paid) = (None, 0u64);
        for (index, (plan, transaction)) in plans.iter().zip(&made).enumerate() {
            let id = match self.hand_over(transaction, plan, ahead.is_some()).await {
                Ok(id) => id,
                Err(err) => {
                    self.release(plans.get(index.saturating_add(1)..).unwrap_or_default()).await;
                    self.host.changed();
                    return Err(match paid {
                        0 => before(brought, err),
                        paid => sent_in_part(own, paid, asked, &err),
                    });
                }
            };
            self.handed.borrow_mut().handed(id, Instant::now());
            let first = *first.get_or_insert(id);
            paid = paid.saturating_add(plan.amount);
            let done = brought.saturating_add(index).saturating_add(1);
            self.host.tell(SEND_PROGRESS, &SendProgress { done, total, paid: Some(format_amount(paid)), id: Some(first.to_string()) });
        }
        self.host.changed();
        Ok(first.map(|id| id.to_string()).unwrap_or_default())
    }

    /// Every token that trades, and what the wallet holds of each
    async fn tokens(&self) -> CommandResult<TokensAnswer> {
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let balances = wallet.token_balances();
        let held = |id: Hash| balances.iter().find(|balance| balance.id == id).map_or((0, 0), |balance| (balance.public, balance.private));
        let markets = wallet.markets();
        let tokens =
            markets.iter().map(|(id, descriptor, market)| TokenRow::of(wallet, *id, descriptor, market, held(*id), self.network));
        let balance = wallet.balance();
        let (coins, private_coins) = (format_amount(balance.public_spendable), format_amount(balance.private_spendable));
        let first_address = wallet.first_public_address().to_string();
        Ok(TokensAnswer {
            on: wallet.tokens_on(),
            network: network_name(self.network),
            coins,
            private_coins,
            first_address,
            tokens: tokens.collect(),
        })
    }

    /// Works out a trade on the market as the node has it this moment. A buy's amount is in coins,
    /// all it pays; a sale's is in tokens. One the public balance does not hold goes straight out
    /// of the private one where that holds it, and what it brings goes into the private balance,
    /// in the one transaction (`Wallet::next_trade_step`).
    async fn plan_trade(&self, token: Hash, side: &str, amount: &str) -> CommandResult<TokenPlan> {
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let mut session = self.session.lock().await;
        let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
        let newest = wallet.follow_market(&self.rpc, token).await.map_err(text)?;
        let (buy, amount) = match side {
            "buy" => (true, parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?),
            "sell" => {
                let tokens =
                    wallet.token(token).and_then(|descriptor| descriptor.parse(amount)).ok_or("Enter an amount of the token.")?;
                (false, tokens)
            }
            _ => return Err("Choose to buy or to sell.".into()),
        };
        let taking = self.taking(token, buy, amount);
        if let Ok(TokenStep::Last(plan)) = wallet.next_trade_step_taking(token, buy, amount, newest.as_ref(), taking, feerate)
            && plan.first.is_none()
        {
            return Ok(plan);
        }
        let plan = if buy { wallet.plan_buy(token, amount, newest.as_ref(), feerate) } else { wallet.plan_sell(token, amount, newest.as_ref(), feerate) }
            .map_err(text)?;
        // A trade is one transaction. Where coins would have to come to the tokens' address first,
        // that is a payment of its own, for the wallet's own screens.
        match plan.first {
            Some(_) => Err("Move coins to your public balance first, then trade.".into()),
            None => Ok(plan),
        }
    }

    /// What a trade proven ahead of its press brings into the private balance, where it is the
    /// trade asked for now (`TokenPlan::taken_by`): its tokens for a buy, its coins for a sale. The
    /// trade is then worked out to bring that, where the market gives as much, and the proof goes
    /// into it as it was made.
    fn taking(&self, token: Hash, buy: bool, amount: u64) -> Option<u64> {
        match buy {
            true => self.tokens_ahead.borrow().as_ref()?.plan.taken_by(token, buy, amount),
            false => self.coins_ahead.borrow().as_ref()?.plan.taken_by(token, buy, amount),
        }
    }

    /// Proves the first transaction of a token's payment while its form is still being read,
    /// where that one takes a proof: a payment out of the private part, or into it. The press then
    /// only has to send it. As with coins (`prove_ahead`), nothing is held back for it, and what
    /// the chain has moved past is proven anew at the press.
    async fn token_prove_ahead(&self, intent: &Intent) -> CommandResult<()> {
        if !self.threads || self.sending.get() {
            return Ok(());
        }
        match self.next_step(intent, false).await? {
            TokenStep::Coins(_) => {}
            TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan) => self.prove_token_plan_ahead(plan).await,
        }
        Ok(())
    }

    /// Proves a token's transaction ahead of the press (`token_prove_ahead`), where it takes a
    /// proof and is not proven already. Where each of its proofs can be made apart from the
    /// transaction, that is how they are made: by what their bundles are made of, so that they
    /// are the proofs of the payment as it is at the press too. A trade's market moves between
    /// its price and the press, and its fee may: its proof does not have to be made again for that.
    async fn prove_token_plan_ahead(&self, plan: TokenPlan) {
        if !plan.is_proven() {
            return;
        }
        if plan.proves_in_parts() {
            futures::join!(self.prove_tokens_bundle_ahead(plan.clone()), self.prove_coins_bundle_ahead(plan));
            return;
        }
        if self.token_ahead.borrow().as_ref().is_some_and(|ahead| ahead.plan.same_as(&plan)) {
            return;
        }
        let ahead = Rc::new(TokenAhead { plan, sealed: RefCell::new(None), wanted: Cell::new(true), ended: Cell::new(false) });
        if let Some(before) = self.token_ahead.borrow_mut().replace(ahead.clone()) {
            before.wanted.set(false);
        }
        let coins = self.coins_for(&ahead.plan).await;
        let unsealed = match self.session.lock().await.as_ref() {
            Some(session) => session.wallet.prepare_token_with(&ahead.plan, coins.as_ref(), None).ok(),
            None => None,
        };
        if let Some(unsealed) = unsealed
            && let Ok(transaction) = self.seal(unsealed).await
        {
            *ahead.sealed.borrow_mut() = Some(transaction);
        }
        ahead.ended.set(true);
    }

    /// Proves the coins bundle of a token's private payment as soon as its form opens. Such a
    /// payment carries two proofs, one for the token and one for the coins that pay its fee, and
    /// the second is the same whomever the payment is to and whatever it is of: so it is made on
    /// the smallest payment there is, while the address and the amount are typed. The payment
    /// itself then has one proof left. As with `token_prove_ahead`, nothing is held back for it.
    async fn token_coins_ahead(&self, intent: &Intent) {
        if !self.threads || self.sending.get() {
            return;
        }
        if let Ok(TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan)) = self.next_step(intent, false).await {
            self.prove_coins_bundle_ahead(plan).await;
        }
    }

    /// Proves the coins bundle of `plan` ahead (`token_coins_ahead`), where it has one that is not
    /// proven already
    async fn prove_coins_bundle_ahead(&self, plan: TokenPlan) {
        if self.coins_ahead.borrow().as_ref().is_some_and(|ahead| ahead.plan.same_coins_as(&plan)) {
            return;
        }
        let built = match self.session.lock().await.as_ref() {
            Some(session) => session.wallet.prepare_coins(&plan).ok().flatten(),
            None => None,
        };
        let Some(built) = built else { return };
        let ahead = Rc::new(CoinsAhead { plan, proven: RefCell::new(None), ended: Cell::new(false), refused: Cell::new(0) });
        *self.coins_ahead.borrow_mut() = Some(ahead.clone());
        self.key().await;
        let (sender, proven) = async_channel::bounded(1);
        rayon::spawn(move || {
            let _ = sender.try_send(timed(&PROOF_TOOK, || built.prove()));
        });
        if let Ok(Ok(coins)) = proven.recv().await {
            *ahead.proven.borrow_mut() = Some(coins);
        }
        ahead.ended.set(true);
    }

    /// The coins bundle that was proven ahead, where it is this plan's, once it is proven. One
    /// that is on its way is waited for: what is left of it is less than making it anew.
    async fn coins_for(&self, plan: &TokenPlan) -> Option<ProvenCoins> {
        let ahead = self.coins_ahead.borrow().clone()?;
        if !ahead.plan.same_coins_as(plan) {
            return None;
        }
        loop {
            let proven = ahead.proven.borrow().clone();
            if proven.is_some() || ahead.ended.get() {
                return proven;
            }
            sleep(Duration::from_millis(15)).await;
        }
    }

    /// Proves the bundle that takes `plan`'s tokens out of their private side ahead of the press,
    /// where it has one that is not proven already. It is proven by what it is made of, the notes
    /// and how much of them leaves, and nothing of where the tokens go: a sale out of the private
    /// side carries it into the market as that is at the press.
    async fn prove_tokens_bundle_ahead(&self, plan: TokenPlan) {
        let proven_already = || self.tokens_ahead.borrow().as_ref().is_some_and(|ahead| ahead.plan.same_tokens_as(&plan));
        if proven_already() {
            return;
        }
        let built = match self.session.lock().await.as_ref() {
            Some(session) => session.wallet.prepare_tokens(&plan).ok().flatten(),
            None => None,
        };
        let Some(built) = built else { return };
        // Asked twice in the same moment, it is proven once
        if proven_already() {
            return;
        }
        let ahead = Rc::new(TokensAhead { plan, proven: RefCell::new(None), ended: Cell::new(false), refused: Cell::new(0) });
        *self.tokens_ahead.borrow_mut() = Some(ahead.clone());
        self.key().await;
        let (sender, proven) = async_channel::bounded(1);
        rayon::spawn(move || {
            let _ = sender.try_send(timed(&PROOF_TOOK, || built.prove()));
        });
        if let Ok(Ok(tokens)) = proven.recv().await {
            *ahead.proven.borrow_mut() = Some(tokens);
        }
        ahead.ended.set(true);
    }

    /// The tokens bundle that was proven ahead, where it is this plan's, once it is proven. As
    /// with `coins_for`, one that is on its way is waited for.
    async fn tokens_for(&self, plan: &TokenPlan) -> Option<ProvenTokens> {
        let ahead = self.tokens_ahead.borrow().clone()?;
        if !ahead.plan.same_tokens_as(plan) {
            return None;
        }
        loop {
            let proven = ahead.proven.borrow().clone();
            if proven.is_some() || ahead.ended.get() {
                return proven;
            }
            sleep(Duration::from_millis(15)).await;
        }
    }

    /// The transaction of `plan` where it was proven ahead, once it is proven
    async fn proven_ahead(&self, plan: &TokenPlan) -> Option<Transaction> {
        let ahead = self.token_ahead.borrow_mut().take()?;
        if !ahead.plan.same_as(plan) {
            ahead.wanted.set(false);
            return None;
        }
        loop {
            if let Some(transaction) = ahead.sealed.borrow().clone() {
                return Some(transaction);
            }
            if ahead.ended.get() {
                return None;
            }
            sleep(Duration::from_millis(15)).await;
        }
    }

    /// Builds a token's transaction and hands it to the node. One that was proven ahead goes as
    /// it is; where the node does not take that (it is of a moment ago), it is built now with the
    /// bundles that were proven ahead where there are any, which leaves the signatures to make,
    /// and whole where the node does not take that either.
    ///
    /// A trade the node turns down was built on a market another trade took first. Proving it
    /// again changes nothing of that: whoever asked works it out on the market as it is then
    /// (`carry_out`), and what was proven goes into that one as it is. Turned down twice, it is let
    /// go and the next is proven anew: a proof the node does not take never stands in the way
    /// for good.
    async fn send_token_plan(&self, plan: &TokenPlan) -> CommandResult<TransactionId> {
        let waits = Instant::now();
        let whole = self.proven_ahead(plan).await;
        self.waited_for_proofs(waits);
        if let Some(transaction) = whole {
            match self.session.lock().await.as_mut() {
                Some(session) => session.wallet.reserve_token(plan),
                None => return Err(LOCKED.into()),
            }
            if let Ok(id) = self.hand(&transaction).await {
                self.coins_ahead.borrow_mut().take_if(|ahead| ahead.plan.same_coins_as(plan));
                return Ok(id);
            }
            if let Some(session) = self.session.lock().await.as_mut() {
                session.wallet.release_token(plan);
            }
        }
        let waits = Instant::now();
        let (coins, tokens) = (self.coins_for(plan).await, self.tokens_for(plan).await);
        self.waited_for_proofs(waits);
        if coins.is_none() && tokens.is_none() {
            return self.build_and_hand(plan, None, None).await;
        }
        let sent = self.build_and_hand(plan, coins.as_ref(), tokens.as_ref()).await;
        let of_coins = self.coins_ahead.borrow().clone().filter(|ahead| ahead.plan.same_coins_as(plan));
        let of_tokens = self.tokens_ahead.borrow().clone().filter(|ahead| ahead.plan.same_tokens_as(plan));
        if sent.is_err() && plan.market.is_some() {
            let turned_down = |refused: &Cell<u8>| {
                refused.set(refused.get().saturating_add(1));
                refused.get()
            };
            let often = of_coins.iter().map(|ahead| turned_down(&ahead.refused)).chain(of_tokens.iter().map(|ahead| turned_down(&ahead.refused))).max();
            if often.is_some_and(|often| often < 2) {
                return sent;
            }
        }
        // Used once: what it spends is gone with this payment
        if of_coins.is_some() {
            self.coins_ahead.borrow_mut().take_if(|ahead| ahead.plan.same_coins_as(plan));
        }
        if of_tokens.is_some() {
            self.tokens_ahead.borrow_mut().take_if(|ahead| ahead.plan.same_tokens_as(plan));
        }
        match sent {
            Err(_) if plan.market.is_none() => self.build_and_hand(plan, None, None).await,
            sent => sent,
        }
    }

    /// Hands a transaction to the node
    async fn hand(&self, transaction: &Transaction) -> CommandResult<TransactionId> {
        self.rpc.submit_transaction(transaction.into(), false).await.map_err(text)
    }

    /// Builds, proves and signs a token's transaction and hands it to the node
    async fn build_and_hand(&self, plan: &TokenPlan, coins: Option<&ProvenCoins>, tokens: Option<&ProvenTokens>) -> CommandResult<TransactionId> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare_token_with(plan, coins, tokens).map_err(text)?;
            wallet.reserve_token(plan);
            unsealed
        };
        let waits = Instant::now();
        let sealed = self.seal(unsealed).await;
        self.waited_for_proofs(waits);
        let sent = match sealed {
            Ok(transaction) => self.hand(&transaction).await,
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

    /// What a swap is of: which side, and how much, in sompi for a buy and in the token's smallest
    /// unit for a sale
    async fn trade_of(&self, token: Hash, side: &str, amount: &str) -> CommandResult<Intent> {
        let amount = match side {
            "buy" => parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?,
            "sell" => {
                let session = self.session.lock().await;
                let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
                wallet.token(token).and_then(|descriptor| descriptor.parse(amount)).ok_or("Enter an amount of the token.")?
            }
            _ => return Err("Choose to buy or to sell.".into()),
        };
        Ok(Intent::Trade { token, buy: side == "buy", amount })
    }

    /// What a payment of a token is of. `from` names the part of the balance it is paid from,
    /// "public" or "private". A payment to someone comes out of both parts as one: out of the part
    /// named first, and what that lacks out of the other, brought over first; with no part named,
    /// the public one first. Without `to` it goes to the wallet's own other part: a move, which is
    /// out of the part it names and no more than that holds.
    async fn payment_of(
        &self,
        token: Hash,
        from: Option<&str>,
        to: Option<&str>,
        amount: &str,
        note: Option<&str>,
        memo: Option<&str>,
    ) -> CommandResult<Intent> {
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let amount = wallet.token(token).and_then(|descriptor| descriptor.parse(amount)).ok_or("Enter an amount of the token.")?;
        let to = to.map(str::trim).filter(|to| !to.is_empty());
        let from = match (from, to.is_some()) {
            (Some("public"), false) => TokenFrom::Public,
            (Some("private"), false) => TokenFrom::Private,
            (Some("public") | None, _) => TokenFrom::Either,
            (Some("private"), true) => TokenFrom::PrivateFirst,
            (Some(_), _) => return Err("Choose which balance to pay from.".into()),
        };
        let to = match (to, from) {
            (Some(to), _) => wallet.parse_destination(to).map_err(text)?,
            (None, TokenFrom::Public) => wallet.own_token_destination(token, Source::Public),
            (None, TokenFrom::Private) => wallet.own_token_destination(token, Source::Private),
            (None, TokenFrom::Either | TokenFrom::PrivateFirst) => return Err("Enter an address.".into()),
        };
        let to = to.saying(memo.unwrap_or_default()).map_err(text)?;
        Ok(Intent::Pay { token, from, to, amount, note: note.unwrap_or_default().trim().as_bytes().to_vec() })
    }

    /// The smallest payment of a token there is, out of the part named: what the coins bundle of
    /// any payment like it is proven on before the payment itself is known (`token_coins_ahead`).
    /// To `to` where that is typed already; `to_come`: to an address still to be typed, taken as a
    /// private one, which a payment out of the private part mostly goes to; neither: a move to the
    /// wallet's own other part.
    async fn smallest_payment_of(&self, token: Hash, from: Option<&str>, to: Option<&str>, to_come: bool) -> CommandResult<Intent> {
        let smallest = {
            let session = self.session.lock().await;
            let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
            wallet.token(token).map(|descriptor| descriptor.format(1)).ok_or("Enter an amount of the token.")?
        };
        let to = to.map(str::trim).filter(|to| !to.is_empty());
        if to.is_some() || !to_come {
            return self.payment_of(token, from, to, &smallest, None, None).await;
        }
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let from = if from == Some("private") { TokenFrom::PrivateFirst } else { TokenFrom::Either };
        Ok(Intent::Pay { token, from, to: wallet.own_token_destination(token, Source::Public), amount: 1, note: vec![] })
    }

    /// What all of it comes to, on the market as the node has it this moment
    async fn forecast(&self, intent: &Intent) -> CommandResult<Forecast> {
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let mut session = self.session.lock().await;
        let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
        match intent {
            Intent::Trade { token, buy, amount } => {
                let newest = wallet.follow_market(&self.rpc, *token).await.map_err(text)?;
                wallet.forecast_trade(*token, *buy, *amount, newest.as_ref(), feerate)
            }
            Intent::Pay { token, from, to, amount, note } => wallet.forecast_token_payment(*token, *from, to, *amount, note, feerate),
        }
        .map_err(text)
    }

    /// The transaction to send next on the way there. `made_public`: what a payment out of the
    /// private part pays was made public for it, and it is paid out of the public part from here.
    async fn next_step(&self, intent: &Intent, made_public: bool) -> CommandResult<TokenStep> {
        self.paying.set(Some(Instant::now()));
        let feerate = self.feerate().await?;
        let mut session = self.session.lock().await;
        let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
        match intent {
            Intent::Trade { token, buy, amount } => {
                let newest = wallet.follow_market(&self.rpc, *token).await.map_err(text)?;
                let taking = self.taking(*token, *buy, *amount);
                wallet.next_trade_step_taking(*token, *buy, *amount, newest.as_ref(), taking, feerate)
            }
            Intent::Pay { token, from, to, amount, note } => {
                let from = if made_public { TokenFrom::Public } else { *from };
                wallet.next_token_payment_step(*token, from, to, *amount, note, feerate)
            }
        }
        .map_err(text)
    }

    /// Waits until the wallet has read the block a transaction it sent is in
    async fn landed(&self, has_landed: impl Fn(&Wallet) -> bool) -> CommandResult<()> {
        let sent = Instant::now();
        loop {
            if has_landed(&self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet) {
                if self.sending.get() {
                    let mut waited = self.waited.get();
                    waited.blocks = waited.blocks.saturating_add(millis(sent.elapsed()));
                    self.waited.set(waited);
                }
                return Ok(());
            }
            if sent.elapsed() > STEP_PATIENCE {
                return Err("the network is slow. Try again in a moment: what was sent is not lost.".into());
            }
            sleep(STEP_LOOKS_EVERY).await;
        }
    }

    /// Sends everything a trade or a payment of a token takes, one transaction after the other,
    /// each once the one before it is in a block. `transactions` is how many were forecast: the
    /// screen is told how far it is. A trade goes out for as long as it brings at least `least`
    /// (tokens for a buy, coins for a sale), and one the node refuses is worked out again on the
    /// market as it is then. Returns the last transaction, which is the trade or the payment.
    async fn carry_out(&self, intent: &Intent, transactions: usize, least: Option<u64>) -> CommandResult<(TransactionId, TokenPlan)> {
        let (mut done, mut refused, mut made_public) = (0usize, 0usize, false);
        let total = |done: usize| transactions.max(done.saturating_add(1));
        let after = |done: usize, err: String| match done {
            0 => err,
            _ => only_brought(&err),
        };
        loop {
            match self.next_step(intent, made_public).await.map_err(|err| after(done, err))? {
                TokenStep::Coins(plan) => {
                    self.send_coins_step(&plan).await.map_err(|err| after(done, err))?;
                    done = done.saturating_add(1);
                    self.host.tell(SEND_PROGRESS, &SendProgress { done, total: total(done), ..Default::default() });
                    self.host.changed();
                    self.landed(|wallet| wallet.has_landed(&plan)).await.map_err(|err| after(done, err))?;
                }
                step @ (TokenStep::Gather(_) | TokenStep::Public(_)) => {
                    let public = matches!(step, TokenStep::Public(_));
                    let (TokenStep::Gather(plan) | TokenStep::Public(plan)) = step else { continue };
                    self.send_token_plan(&plan).await.map_err(|err| after(done, err))?;
                    done = done.saturating_add(1);
                    self.host.tell(SEND_PROGRESS, &SendProgress { done, total: total(done), ..Default::default() });
                    self.host.changed();
                    self.landed(|wallet| wallet.has_landed_token(&plan)).await.map_err(|err| after(done, err))?;
                    made_public |= public;
                }
                TokenStep::Last(plan) => {
                    let trade = match plan.market {
                        Some(MarketMove::Buy(trade)) => Some(trade.tokens),
                        Some(MarketMove::Sell(trade)) => Some(trade.coins),
                        _ => None,
                    };
                    if trade.zip(least).is_some_and(|(brings, least)| brings < least) {
                        return Err(after(done, "The price moved past your limit. Nothing was traded.".into()));
                    }
                    match self.send_token_plan(&plan).await {
                        Ok(id) => {
                            self.host.tell(SEND_PROGRESS, &SendProgress { done: total(done), total: total(done), ..Default::default() });
                            self.host.changed();
                            return Ok((id, plan));
                        }
                        // Another trade took the market first
                        Err(_) if trade.is_some() && refused.saturating_add(1) < TRADE_TRIES => refused = refused.saturating_add(1),
                        Err(err) => return Err(after(done, err)),
                    }
                }
            }
        }
    }

    async fn swap_quote(&self, token: Hash, side: &str, amount: &str) -> CommandResult<SwapQuote> {
        let intent = self.trade_of(token, side, amount).await?;
        let forecast = self.forecast(&intent).await?;
        let trade = forecast.trade.ok_or("That is no trade.")?;
        let decimals = forecast.descriptor.decimals;
        let whole = trade.tokens as f64 / 10f64.powi(i32::from(decimals));
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let market = wallet.market(token).map(|(_, _, market)| market);
        let in_tokens = trade.next.fees_in_tokens();
        Ok(SwapQuote {
            side: if side == "buy" { "buy" } else { "sell" },
            ticker: forecast.descriptor.ticker.clone(),
            tokens: forecast.descriptor.format(trade.tokens),
            coins: format_amount(trade.coins),
            market_fee: if in_tokens { forecast.descriptor.format(trade.fee) } else { format_amount(trade.fee) },
            fee_in_tokens: in_tokens,
            network_fee: format_amount(forecast.fee),
            transactions: forecast.transactions,
            under: signed_amount(forecast.under),
            price_now: market.map_or(0.0, |market| market.price(decimals)),
            price: if whole > 0.0 { trade.coins as f64 / 100_000_000.0 / whole } else { 0.0 },
            price_after: trade.next.price(decimals),
            brings: brings_of(&forecast),
        })
    }

    /// Swaps coins for a token (a buy, `amount` in coins) or a token for coins (a sale, `amount`
    /// in tokens), with everything that takes first
    async fn swap(&self, token: Hash, side: &str, amount: &str, least: Option<&str>) -> CommandResult<Traded> {
        self.sends();
        let swapped = self.swap_now(token, side, amount, least).await;
        self.sending.set(false);
        swapped
    }

    async fn swap_now(&self, token: Hash, side: &str, amount: &str, least: Option<&str>) -> CommandResult<Traded> {
        let intent = self.trade_of(token, side, amount).await?;
        let forecast = self.forecast(&intent).await?;
        let least = match (least, side) {
            (None, _) => None,
            (Some(least), "buy") => Some(forecast.descriptor.parse(least).ok_or("Enter an amount of the token.")?),
            (Some(least), _) => Some(parse_amount(least).ok_or("Enter an amount, with at most 8 decimals.")?),
        };
        let (id, plan) = self.carry_out(&intent, forecast.transactions, least).await?;
        let Some(MarketMove::Buy(trade) | MarketMove::Sell(trade)) = plan.market else { return Err("That is no trade.".into()) };
        Ok(Traded { id: id.to_string(), tokens: plan.descriptor.format(trade.tokens), coins: format_amount(trade.coins) })
    }

    /// Proves what a swap takes while its price is read, as `token_prove_ahead` does for a payment
    /// of a token: the press then only has to send it. That is the first transaction that takes a
    /// proof, the coins a buy brings out of the private balance included; a swap out of the
    /// private balance is one transaction, and its proof is all it waits for. Before an amount is
    /// typed there is nothing to prove: each proof is of how much leaves the private balance.
    /// As with every proof ahead, nothing is held back for it.
    async fn swap_ahead(&self, token: Hash, side: &str, amount: &str) {
        if !self.threads || self.sending.get() || amount.trim().is_empty() {
            return;
        }
        let Ok(intent) = self.trade_of(token, side, amount).await else { return };
        match self.next_step(&intent, false).await {
            Ok(TokenStep::Coins(plan)) => self.prove_coins_step_ahead(plan).await,
            Ok(TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan)) => self.prove_token_plan_ahead(plan).await,
            Err(_) => {}
        }
    }

    /// Proves the coins a trade waits for out of the private balance, the payment that brings them
    /// to the public side, ahead of the press (`swap_ahead`, `send_coins_step`)
    async fn prove_coins_step_ahead(&self, plan: Plan) {
        if self.ahead.borrow().as_ref().is_some_and(|ahead| ahead.is_of(&plan)) {
            return;
        }
        self.prove_plans_ahead(String::new(), vec![plan]).await;
    }

    /// Sends the coins a trade or a payment of a token waits for: as they were proven ahead where
    /// they are these very ones (`prove_coins_step_ahead`), else made now
    async fn send_coins_step(&self, plan: &Plan) -> CommandResult<TransactionId> {
        let ahead = self.ahead.borrow_mut().take();
        let ahead = ahead.filter(|ahead| {
            let same = ahead.is_of(plan);
            if !same {
                ahead.wanted.set(false);
            }
            same
        });
        let Some(ahead) = ahead else { return self.send_plan(plan).await };
        let transaction = self.make(Some(&*ahead), 0, plan).await?;
        self.hand_over(&transaction, plan, true).await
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
    /// them a proof stops the whole wallet for its length, which is for the user to start. A proof
    /// here takes every core the engine has, so the rest after it is long: a tab left open must
    /// not keep the computer hot.
    async fn combine_step(&self) -> bool {
        if !self.threads || !self.auto_combine.get() || !self.rpc.is_connected() {
            return false;
        }
        if self.combine_rests.get().0.is_some_and(|until| Instant::now() < until) {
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
        let started = Instant::now();
        let sent = self.send_plan(&plan).await;
        self.combining.set(false);
        let refused = if sent.is_ok() { 0 } else { self.combine_rests.get().1.saturating_add(1) };
        let rest = rest_after_combining(started.elapsed(), rayon::current_num_threads(), processor_cores())
            .max(rest_after_refusals(refused));
        self.combine_rests.set((Some(Instant::now() + rest), refused));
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
    async fn sync(&self) -> bool {
        let changed = self.read_chain().await;
        // Told before the second wallet reads on: its first step takes seconds, and until it was
        // done a wallet that had read everything still said "Syncing"
        if changed {
            self.host.changed();
        }
        let changed = self.check_rewards().await | changed;
        let changed = self.find_rewards().await | changed;
        let changed = self.fetch_memos().await | changed;
        self.leave_place().await;
        changed
    }

    /// Fetches the notes of the wallet's private payments that did not come with them: it passed
    /// over the blocks they are in (see `dahba_wallet::Memos`). One part of the chain at a time,
    /// once the wallet has read up to the newest block. Returns whether it found any.
    async fn fetch_memos(&self) -> bool {
        if self.memos_failed.get().is_some_and(|failed| failed.elapsed() < MEMOS_AGAIN_AFTER) {
            return false;
        }
        let question = {
            let held = self.session.lock().await;
            let Some(session) = held.as_ref().filter(|session| session.read_to.is_some()) else { return false };
            let Some(question) = session.wallet.memo_question() else { return false };
            question
        };
        // Asked with the wallet let go, as everything of the node's is
        let Some(answer) = Wallet::memo_ask(&self.rpc, &question).await else {
            self.memos_failed.set(Some(Instant::now()));
            return false;
        };
        self.memos_failed.set(None);
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return false };
        let found = session.wallet.memo_apply(answer);
        self.save_if_rested(session).await;
        found
    }

    /// The revision of its API the node says. A node of before a call hangs up when it gets it,
    /// so every newer call is asked for only where this says the node knows it.
    async fn node_revision(&self) -> Option<(u16, u16)> {
        if self.node.get().is_none() {
            let node = self.rpc.get_server_info().await.ok()?;
            self.node.set(Some((node.rpc_api_version, node.rpc_api_revision)));
        }
        self.node.get()
    }

    /// A wallet with a long way to read asks the node for its place first: what a wallet of the
    /// same phrase, here or in another browser, had read of the chain when it was last open. It
    /// reads on from there. That is what keeps a phrase typed in again from reading everything
    /// the chain ever held, which only grows. Asked once for a wallet that is opened. Returns
    /// whether the wallet took a place.
    async fn look_for_place(&self, newest: u64) -> bool {
        let (name, cursor) = {
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return false };
            let wallet = &session.wallet;
            let far = newest.saturating_sub(wallet.state.blue_score) >= PASSES_OVER_FROM;
            // Not a wallet made new in this page, which has nothing to find; nor one whose
            // second wallet is reading already, from a place of its own
            let made_new = session.place.made_here && (wallet.begins_where_made() || wallet.passes_to_where_made());
            if session.place.looked || !far || session.check.is_some() || made_new {
                return false;
            }
            session.place.looked = true;
            ([wallet.place_name(), wallet.place_name_before()], wallet.state.cursor)
        };
        // Asked with the wallet let go, as everything of the node's is
        if !self.node_revision().await.is_some_and(Wallet::node_knows_places) {
            return false;
        }
        // Its own place, or the one a wallet of before the newest layout left for the phrase
        let mut asked = Wallet::ask_for_place(&self.rpc, name[0]).await;
        if matches!(asked, Ok(None)) {
            asked = Wallet::ask_for_place(&self.rpc, name[1]).await;
        }
        let sealed = match asked {
            Ok(Some(sealed)) => sealed,
            Ok(None) => return false,
            Err(_) => {
                // A node that was lost on the way is asked again; one that keeps no places is not
                if !self.rpc.is_connected()
                    && let Some(session) = self.session.lock().await.as_mut()
                {
                    session.place.looked = false;
                }
                return false;
            }
        };
        let state = {
            let held = self.session.lock().await;
            let Some(state) = held.as_ref().and_then(|session| session.wallet.open_place(&sealed)) else { return false };
            state
        };
        if !Wallet::place_holds(&self.rpc, &state).await {
            return false;
        }
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return false };
        // Locked and opened again meanwhile, or read on: the place was asked for by another wallet
        if session.wallet.state.cursor != cursor || session.check.is_some() {
            return false;
        }
        session.place.left = Some(state.blue_score);
        session.wallet.take_place(state);
        // Saved at once: a page refreshed now would ask again, and until then show nothing
        session.save_cost = self.save_cache(session).await;
        session.saved = Instant::now();
        self.keep_settled(session, true).await;
        true
    }

    /// A wallet made new on a network with tokens begins at the chain's place: what a wallet
    /// that owns nothing has read up to a block under the one this wallet was made at, which the
    /// node hands out (see `dahba_wallet::chain_place`). Without one it passes over the chain of
    /// before, which grows with every payment anybody makes. Asked once for a wallet that is
    /// opened. Returns whether the wallet took one.
    async fn begin_at_chain_place(&self) -> bool {
        let made = {
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return false };
            let Some(made) = session.wallet.made_block().filter(|_| !session.place.looked_chain) else { return false };
            session.place.looked_chain = true;
            made
        };
        // Asked with the wallet let go, as everything of the node's is
        if !self.node_revision().await.is_some_and(Wallet::node_knows_chain_places) {
            return false;
        }
        let Some((place, under)) = Wallet::ask_for_chain_place(&self.rpc, made).await else {
            // A node that was lost on the way is asked again
            if !self.rpc.is_connected()
                && let Some(session) = self.session.lock().await.as_mut()
            {
                session.place.looked_chain = false;
            }
            return false;
        };
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return false };
        // Only the wallet it was asked for takes it
        if !session.wallet.take_chain_place(&place, made, under) {
            return false;
        }
        // Saved at once: a page refreshed now would know nothing of where this wallet began
        session.save_cost = self.save_cache(session).await;
        session.saved = Instant::now();
        // And so is the place itself, as what to go back to: the block this wallet reads to
        // next stands right under the newest, and is as likely as not to leave the chain
        self.keep_settled(session, true).await;
        true
    }

    /// Leaves the wallet's place with the node (see `look_for_place`): when the wallet was opened
    /// and is up to date, and again every few minutes of blocks. Nothing waits for it, and a node
    /// that does not take it costs the next restore its time and nothing else.
    async fn leave_place(&self) {
        let place = {
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return };
            if session.place.none || session.read_to.is_none() {
                return;
            }
            let read = session.wallet.state.blue_score;
            if session.place.left.is_some_and(|left| read < left.saturating_add(PLACE_EVERY)) {
                return;
            }
            match session.wallet.place() {
                // What the node has already is not sent again: the newest state far enough under
                // the newest block may be the one that was left last
                Ok(place) if session.place.left.is_some_and(|left| place.version <= left) => return,
                Ok(place) => place,
                Err(NoPlace::NotNow) => return,
                Err(NoPlace::TooLarge) => {
                    session.place.none = true;
                    return;
                }
            }
        };
        let version = place.version;
        let left = match self.node_revision().await {
            Some(revision) if Wallet::node_knows_places(revision) => Wallet::leave_place(&self.rpc, place).await.ok(),
            // A node that could not be asked is asked again at the next block
            None => return,
            Some(_) => None,
        };
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return };
        match left {
            // What the node holds now: this one, or a newer one of another wallet of the phrase
            Some(holds) => session.place.left = Some(holds.max(version)),
            // A node that keeps none, or took none: not asked again until the wallet is opened anew
            None => session.place.none = self.rpc.is_connected(),
        }
    }

    /// A wallet with a long way to read begins to pass over the blocks that hold block rewards
    /// and nothing else, with a second wallet that reads them all behind it (see [`Check`]). Not
    /// a wallet that holds rewards: it reads every block itself, as it always did.
    async fn begin_check(&self, newest: u64) {
        {
            let held = self.session.lock().await;
            let Some(session) = held.as_ref() else { return };
            let wallet = &session.wallet;
            let far = newest.saturating_sub(wallet.state.blue_score) >= passes_over_from(self.network);
            if session.check.is_some() {
                // Asked for the second wallet's sake: it gives way to the book once the node has one
                drop(held);
                self.book_answers().await;
                return;
            }
            if !far || wallet.reads_rewards_from_book() || wallet.begins_where_made() || wallet.passes_to_where_made() {
                return;
            }
        }
        // Asked with the wallet let go. A node of before this way is read block by block, once.
        let revision = self.node_revision().await;
        if !revision.is_some_and(Wallet::node_can_pass_over) {
            return;
        }
        let book = self.book_answers().await;
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return };
        if session.check.is_some() {
            return;
        }
        // A node that has the book of block rewards: the wallet takes its rewards from it, one
        // that mined as well, and no second wallet reads every block (see `Self::find_rewards`)
        if book {
            session.wallet.read_rewards_from_book(true);
            return;
        }
        if session.wallet.mined() {
            return;
        }
        let check = session.wallet.beside(session.wallet.state.clone());
        // Saved before the wallet passes over anything: from then on that file is what says so
        let Ok(save_cost) = self.save_check(&session.vault, &check).await else { return };
        session.wallet.pass_over_rewards(true);
        // From here on the wallet on screen keeps what it sees spent, for what the second one finds
        session.wallet.keep_spends(Some(Default::default()));
        session.check = Some(Check { wallet: check, saved: Instant::now(), save_cost });
        self.save_spends(session).await;
    }

    /// Ends the reading of the second wallet: its file goes last, after what the wallet on
    /// screen holds was saved
    async fn end_check(&self, session: &mut Session) {
        session.check = None;
        session.wallet.pass_over_rewards(false);
        session.wallet.keep_spends(None);
        session.save_cost = self.save_cache(session).await;
        session.saved = Instant::now();
        let _ = self.host.remove(&self.check_key()).await;
        let _ = self.host.remove(&self.spends_key()).await;
    }

    /// Reads on with the second wallet (see [`Check`]) until it has caught up with the one on
    /// screen, which then takes over what it has read. The wallet on screen keeps following the
    /// chain meanwhile. Returns whether anything changed.
    async fn check_rewards(&self) -> bool {
        let mut changed = false;
        let mut looked = Instant::now();
        loop {
            let question = {
                let mut held = self.session.lock().await;
                let Some(session) = held.as_mut() else { return changed };
                if session.check.is_none() {
                    return changed;
                }
                // The node has the book of block rewards by now: the wallet on screen takes
                // over what the second one has read, and the rest it takes from the book, in
                // minutes where reading every block took hours
                if self.book.get().is_some_and(|(_, answers)| answers) && !self.book_off.get() {
                    let check = session.check.take().expect("it was there a line ago");
                    session.wallet.take_from(check.wallet);
                    session.read_to = None;
                    self.end_check(session).await;
                    session.wallet.read_rewards_from_book(true);
                    let _ = self.opened.0.try_send(());
                    return true;
                }
                let Session { wallet, check, .. } = session;
                let Some(check) = check.as_mut() else { return changed };
                // The wallet on screen read something that did not hold and reads every block
                // again itself: nothing is left for a second one to find
                if !wallet.passes_over_rewards() {
                    self.end_check(session).await;
                    return true;
                }
                check.wallet.keep_up_with(wallet);
                check.wallet.sync_question()
            };
            let answer = Wallet::sync_ask(&self.rpc, &question).await;
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return changed };
            let Some(check) = session.check.as_mut().filter(|check| check.wallet.asks(&question)) else { continue };
            let Ok((_, more)) = check.wallet.sync_apply(&self.rpc, answer).await else { return changed };
            if !more {
                // Caught up. Taken over once it is not behind the wallet on screen, so that
                // nothing shown goes away for a moment: at the next look if not now.
                if check.wallet.state.blue_score < session.wallet.state.blue_score {
                    return changed;
                }
                let check = session.check.take().expect("it was there a line ago");
                session.wallet.take_from(check.wallet);
                self.end_check(session).await;
                return true;
            }
            // No more often than a save's cost allows: it is the whole of what was found, every time
            let (took, bytes) = check.save_cost;
            if check.saved.elapsed() >= between_saves(CACHE_INTERVAL, took, bytes) {
                if let Ok(cost) = self.save_check(&session.vault, &check.wallet).await {
                    check.save_cost = cost;
                }
                check.saved = Instant::now();
            }
            drop(held);
            if looked.elapsed() >= LOOKS_EVERY {
                changed |= self.read_chain().await;
                // How far the second wallet is shows on the screen
                self.host.changed();
                looked = Instant::now();
            }
        }
    }

    /// Finds the block rewards the wallet owes itself: those of a long stretch of chain it took
    /// at once, with its payments (a phrase typed in anew has the whole chain). It reads them
    /// from the node's book from the newest down, so what was mined last shows first, and makes
    /// the coins it finds ready to pay with as it goes. The wallet keeps following the chain
    /// meanwhile. Returns whether anything changed.
    async fn find_rewards(&self) -> bool {
        let mut changed = false;
        let mut looked = Instant::now();
        let mut told = Instant::now();
        let mut woke: Option<Instant> = None;
        loop {
            let question = {
                let held = self.session.lock().await;
                let Some(session) = held.as_ref() else { return changed };
                session.wallet.fill_question()
            };
            let mut worked = false;
            if let Some(question) = &question {
                let answer = Wallet::fill_ask(&self.rpc, question).await;
                worked = !answer.is_nothing();
                let mut held = self.session.lock().await;
                let Some(session) = held.as_mut() else { return changed };
                // A book that stays silent while the node can be reached is given up
                match (worked, self.book_silent.get()) {
                    (true, _) => self.book_silent.set(None),
                    (false, None) => self.book_silent.set(Some((Instant::now(), 1))),
                    // Asked often enough over that time: a computer that slept through it has not
                    (false, Some((since, asked))) if since.elapsed() >= BOOK_SILENT_AT_MOST && asked >= BOOK_ASKED_AT_LEAST && self.rpc.is_connected() => {
                        self.read_every_block(session).await;
                        return true;
                    }
                    (false, Some((since, asked))) => self.book_silent.set(Some((since, asked.saturating_add(1)))),
                }
                if session.wallet.fill_apply(answer) {
                    changed = true;
                    self.save_if_rested(session).await;
                    if told.elapsed() >= SETTLE {
                        self.host.changed();
                        told = Instant::now();
                    }
                }
            }
            // Coins made ready: a batch between two readings of the book, all that are left
            // once the book is read
            if question.is_none() || woke.is_none_or(|woke| woke.elapsed() >= LOOKS_EVERY) {
                woke = Some(Instant::now());
                if self.wake_coins().await {
                    (worked, changed) = (true, true);
                    self.host.changed();
                }
            }
            if !worked {
                return changed;
            }
            if looked.elapsed() >= LOOKS_EVERY {
                changed |= self.read_chain().await;
                self.host.changed();
                looked = Instant::now();
            }
        }
    }

    /// Whether the node answers from its book of block rewards (`Wallet::book_answers`): asked
    /// now and then, as a node that was just brought up to date reads the chain into its book
    /// for some minutes first
    async fn book_answers(&self) -> bool {
        if self.book_off.get() || !self.node_revision().await.is_some_and(Wallet::node_has_book) {
            return false;
        }
        let kept_for = if self.book_behind.get() { BOOK_ASKED_EVERY_BEHIND } else { BOOK_ASKED_EVERY };
        if let Some((_, answers)) = self.book.get().filter(|(at, _)| at.elapsed() < kept_for) {
            return answers;
        }
        let first = {
            let held = self.session.lock().await;
            let Some(session) = held.as_ref() else { return false };
            session.wallet.first_block()
        };
        let mut says = BookSays::No;
        for asked in 0..BOOK_ASKED_TIMES {
            if asked > 0 {
                sleep(BOOK_ASKED_AGAIN).await;
            }
            says = Wallet::book_says(&self.rpc, first).await;
            if says != BookSays::NotYet {
                break;
            }
        }
        let answers = says == BookSays::Yes;
        self.book.set(Some((Instant::now(), answers)));
        self.book_behind.set(says == BookSays::NotYet);
        answers
    }

    /// The book of block rewards gave nothing for too long (see `BOOK_SILENT_AT_MOST`): the
    /// wallet finds its rewards the way wallets did before nodes had one. It passes over again
    /// from its first block, a matter of seconds, and a second wallet reads every block behind
    /// it (see [`Check`]).
    async fn read_every_block(&self, session: &mut Session) {
        self.book_off.set(true);
        self.book_silent.set(None);
        session.wallet.read_again();
        session.wallet.pass_over_rewards(true);
        session.wallet.keep_spends(Some(Default::default()));
        session.read_to = None;
        let check = session.wallet.beside(State::default());
        let save_cost = self.save_check(&session.vault, &check).await.unwrap_or_default();
        session.check = Some(Check { wallet: check, saved: Instant::now(), save_cost });
        session.save_cost = self.save_cache(session).await;
        session.saved = Instant::now();
        let _ = self.opened.0.try_send(());
    }

    /// Makes a batch of the mined coins the wallet only counts ready to pay with: the node
    /// gives the tree around each (`Wallet::wake_question`). Returns whether any was made.
    async fn wake_coins(&self) -> bool {
        // A node that gave nothing for them is not asked at every block
        if self.woke_none.get().is_some_and(|(at, times)| times >= WAKES_TRIED && at.elapsed() < WAKES_AGAIN_AFTER) {
            return false;
        }
        let question = {
            let held = self.session.lock().await;
            let Some(session) = held.as_ref() else { return false };
            // Not while it reads the chain: the tree it has is not the newest
            if session.read_to.is_none() {
                return false;
            }
            session.wallet.wake_question()
        };
        let Some(question) = question else { return false };
        let answer = Wallet::wake_ask(&self.rpc, &question).await;
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return false };
        let woken = answer.map_or(0, |answer| session.wallet.wake_apply(answer));
        if woken == 0 {
            let times = self.woke_none.get().map_or(0, |(_, times)| times % WAKES_TRIED);
            self.woke_none.set(Some((Instant::now(), times + 1)));
            return false;
        }
        self.woke_none.set(None);
        self.save_if_rested(session).await;
        true
    }

    /// Saves what the wallet holds, no more often than a save's cost allows
    async fn save_if_rested(&self, session: &mut Session) {
        let (took, bytes) = session.save_cost;
        if session.saved.elapsed() >= between_saves(CACHE_INTERVAL, took, bytes) {
            session.save_cost = self.save_cache(session).await;
            session.saved = Instant::now();
        }
    }

    /// Brings the wallet on screen up to date with the chain. Returns whether anything changed.
    /// A wallet with much to read (one restored from its seed phrase) reads it in steps: between
    /// them the screens can ask for the balances so far, and what was read is saved now and then.
    async fn read_chain(&self) -> bool {
        let mut changed = false;
        let mut told = Instant::now();
        // The node is asked with the wallet let go, here and at every step: a screen asks the same
        // wallet for the balances, and its question must not wait for an answer of the node's
        // Both asked at once: every question is a trip to the node and back
        let (newest, info, _) =
            futures::join!(self.rpc.get_sink_blue_score(), self.rpc.get_block_dag_info(), self.node_revision());
        let Ok(newest) = newest else { return changed };
        self.newest.set(Some(newest));
        if let Ok(info) = info {
            self.blocks.set(info.block_count);
        }
        if self.look_for_place(newest).await || self.begin_at_chain_place().await {
            changed = true;
            self.host.changed();
        }
        self.begin_check(newest).await;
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
                    session.save_cost = self.save_cache(session).await;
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
            let stood = session.wallet.state.cursor.is_some();
            let applied = session.wallet.sync_apply(&self.rpc, answer).await;
            // Went back to nothing: every block it could go back to left the chain. It does not
            // read the chain from its first block before the node was asked where to begin, as
            // for a wallet that was just opened: its place, or the chain's for one made new.
            // The screens say that it is reading, and not that it holds nothing.
            if stood && session.wallet.state.cursor.is_none() {
                session.read_to = None;
                self.keep_settled(session, false).await;
                if session.place.began_anew < BEGINS_ANEW_AT_MOST {
                    session.place.began_anew += 1;
                    session.place.looked = false;
                    session.place.looked_chain = false;
                    let _ = self.opened.0.try_send(());
                    return true;
                }
            }
            let more = match applied {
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
                // Read all there is: whatever it began at held
                session.place.began_anew = 0;
            }
            // No more often than a save's cost allows: a wallet that mined a lot can be very large
            let (took, bytes) = session.save_cost;
            let rested = session.saved.elapsed() >= between_saves(SAVE_AT_MOST_EVERY, took, bytes);
            if changed && (!more || session.saved.elapsed() >= CACHE_INTERVAL) && rested {
                session.save_cost = self.save_cache(session).await;
                session.saved = Instant::now();
            }
            self.keep_settled(session, false).await;
            if !more {
                return changed;
            }
            if told.elapsed() >= SETTLE {
                self.host.changed();
                told = Instant::now();
            }
        }
    }

    /// Has the node tell what the chain takes in, if it does not yet
    async fn hear_of_payments(&self) {
        let Some(listener) = self.listener.get().filter(|_| self.hears_of_payments.borrow().is_none()) else { return };
        let scope = Handed::asks(self.node_revision().await);
        if self.rpc.start_notify(listener, scope.clone()).await.is_ok() {
            *self.hears_of_payments.borrow_mut() = Some(scope);
        }
    }

    /// Has the node tell what the chain takes in while a payment is priced or waited for, and no
    /// longer: it is a message for every block, ten a second
    async fn hear_of_payments_while_paying(&self) {
        let priced = self.paying.get().is_some_and(|at| at.elapsed() < HEARS_OF_PAYMENTS_FOR);
        let paying = self.handed.borrow_mut().is_waiting(Instant::now()) || priced;
        if paying {
            self.hear_of_payments().await;
        } else if let Some(listener) = self.listener.get() {
            let Some(scope) = self.hears_of_payments.borrow().clone() else { return };
            if self.rpc.stop_notify(listener, scope).await.is_ok() {
                *self.hears_of_payments.borrow_mut() = None;
            }
        }
    }

    /// Takes what the node tells for as long as the page is open: of a new block, which wakes the
    /// reading of the chain, and of what the chain took in, among which a payment of this
    /// page's may be (see `dahba_wallet::Handed`)
    async fn hear(&self, told: async_channel::Receiver<Notification>) {
        while let Ok(notification) = told.recv().await {
            match notification {
                Notification::VirtualChainChanged(_) | Notification::AcceptedTransactions(_) => {
                    let landed = self.handed.borrow_mut().hears(&notification);
                    if landed {
                        self.host.changed();
                    }
                }
                // Full already: the reading of the chain knows there is a block
                _ => drop(self.block.0.try_send(())),
            }
        }
    }

    /// Keeps the unlocked wallet in step with the chain for as long as the page is open
    async fn follow_chain(&self) {
        let blocks = self.block.1.clone();
        // Whether this connection's node was asked to tell of new blocks, and whether any was
        let (mut listening, mut asked) = (false, false);
        let mut was_behind = false;
        loop {
            if !self.rpc.is_connected() {
                listening = false;
                // The next connection may be to another node
                self.node.set(None);
                sleep(Duration::from_millis(500)).await;
                continue;
            }
            self.note_where_made().await;
            // A new connection's node knows nothing of what the one before was asked: it is asked
            // again, for the blocks and for whatever else the listener hears of
            if !listening {
                let scope = Scope::VirtualDaaScoreChanged(VirtualDaaScoreChangedScope {});
                listening = match self.listener.get() {
                    Some(listener) if !asked => self.rpc.start_notify(listener, scope).await.is_ok(),
                    Some(_) => self.rpc.renew_subscriptions().is_ok(),
                    None => false,
                };
                asked |= listening;
            }
            self.hear_of_payments_while_paying().await;
            let changed = self.sync().await;
            // The screen shows "Syncing" by `up_to_date`, which changes without the balances changing
            let behind = self.overview().await.is_ok_and(|overview| !overview.up_to_date);
            if changed || behind != was_behind {
                self.host.changed();
            }
            was_behind = behind;
            // The rest between two looks ends at once for a wallet that was just opened: blocks
            // come ten a second, so this code is nearly always resting, and a wallet made,
            // restored or unlocked meanwhile waited out what was left of the second
            let opened = futures::select_biased! {
                _ = futures::FutureExt::fuse(self.opened.1.recv()) => true,
                _ = futures::FutureExt::fuse(sleep(SETTLE)) => false,
            };
            while blocks.try_recv().is_ok() {}
            if opened {
                continue;
            }
            // Wait for a block, a wallet being opened, or the fallback time
            futures::select_biased! {
                _ = futures::FutureExt::fuse(blocks.recv()) => {},
                _ = futures::FutureExt::fuse(self.opened.1.recv()) => {},
                // Blocks come ten a second. None for this long, on a connection that stands: the
                // connection was made anew without this code seeing it, and its node is asked again
                _ = futures::FutureExt::fuse(sleep(FALLBACK)) => listening = false,
            }
        }
    }
}
