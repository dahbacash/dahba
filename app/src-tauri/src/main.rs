//! The Dahba desktop app: a node and a wallet in one window.
//!
//! The node runs inside this process and the wallet talks to it directly, so nothing listens for
//! RPC connections. Until the main network launches the app runs its own local test network.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(desktop)]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod card;
mod earning;
mod screens;
mod server;

use dahba_wallet::{
    Destination, FEE_WENT_UP, Forecast, FromBoth, Handed, Line, MAX_SPENDS, Market, MarketMove, NO_ANSWER, Pace, Plan, ProvenCoins, Source, State,
    TokenFrom, TokenPlan, TokenStep, Vault,
    Wallet,
    between_saves, format_amount, holds_the_chain_from, new_phrase, only_brought, parse_amount, rest_after_combining, rest_after_refusals, sent_in_part,
    token::{Descriptor, PLATFORM_FEE_BPS},
};
use kaspa_consensus_core::tx::{Transaction, TransactionId};
use kaspa_consensus_core::{header::Header, network::NetworkType};
use kaspa_core::{core::Core, info, signals::Shutdown, warn};
use kaspa_hashes::Hash;
use kaspa_notify::{
    connection::ChannelType,
    scope::{NewBlockTemplateScope, Scope, VirtualDaaScoreChangedScope},
};
use kaspa_rpc_core::{api::rpc::RpcApi, notify::connection::ChannelConnection};
use kaspa_rpc_service::service::RpcCoreService;
use kaspa_txscript::extract_script_pub_key_address;
use kaspa_utils::fd_budget;
use kaspad_lib::{args::Args, daemon::create_core};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tokio::sync::{Mutex as AsyncMutex, Notify};

/// Names the network the app runs instead of the one picked in its settings: `test` is a test
/// network that lives on this machine only, where a block is found at once
const NETWORK_VARIABLE: &str = "DAHBA_NETWORK";
/// Names the folder the app keeps its data in, instead of the usual one
const DATA_DIR_VARIABLE: &str = "DAHBA_APP_DIR";
const WALLET_FILE: &str = "wallet.dahba";
/// One line, `host:port`: a node this copy of the app is told to stay with (see `App::start`)
const PEER_FILE: &str = "peer.txt";
/// The same for the public test network, which has other nodes than the main one
const TESTNET_PEER_FILE: &str = "peer-testnet.txt";
/// In the node's folder: which start of the chain this copy holds (see `start_chain_over_once`)
const CHAIN_MARK_FILE: &str = "chain-start";
/// The start of the chain this version of the app wants. One more, and every copy that joins the
/// main network throws its chain away once and fetches the network's.
const CHAIN_START: &str = "2";
/// What the wallet has read from the chain. The number goes up when its layout changes, so that a
/// file of an older layout is left unread and the wallet reads the chain again.
/// Every network has its own file, so that no network's wallet reads another's chain: the main
/// one, the test network on this machine, and the public test network.
const CACHE_FILE: &str = "wallet-cache-3-main.dahba";
const TEST_CACHE_FILE: &str = "wallet-cache-3.dahba";
const TESTNET_CACHE_FILE: &str = "wallet-cache-3-testnet.dahba";
const OLD_CACHE_FILES: [&str; 3] = ["wallet-cache.dahba", "wallet-cache-2-main.dahba", "wallet-cache-2.dahba"];
/// What the wallet's second wallet has read (see `Check`), beside what the wallet itself has read:
/// on the main network, on the test network of this machine, on the public test network
const CHECK_FILES: [&str; 3] = ["wallet-check-1-main.dahba", "wallet-check-1.dahba", "wallet-check-1-testnet.dahba"];
/// The spends the wallet on screen keeps for its second wallet, on the same three
const SPENDS_FILES: [&str; 3] = ["wallet-spends-1-main.dahba", "wallet-spends-1.dahba", "wallet-spends-1-testnet.dahba"];
/// A state of the wallet from deep in the chain, written down beside what the wallet has read
/// (see `App::save_settled_if_due`), on the same three: what a wallet that has just opened goes
/// back to when the newest blocks it had read left the chain
const SETTLED_FILES: [&str; 3] = ["wallet-settled-1-main.dahba", "wallet-settled-1.dahba", "wallet-settled-1-testnet.dahba"];
/// How far under where the wallet has read to that state stands at the least: a minute of the
/// main network's blocks. A computer that mines can have its feed of blocks stall for some
/// seconds and go on mining on what it had: those blocks all leave the chain when the feed comes
/// back.
const SETTLED_UNDER: u64 = if cfg!(test) { 20 } else { 600 };
/// The least time between two writings of it
const SETTLED_INTERVAL: Duration = Duration::from_secs(60);
/// A wallet this many blocks of blue score behind the newest passes over the blocks that hold
/// rewards and nothing else, with a second wallet reading them behind it (see `Check`). Nearer
/// than that it reads every block itself, which takes no longer than the two would.
const PASSES_OVER_FROM: u64 = if cfg!(test) { 100 } else { 3_000 };
/// ...and a block further for every this many notes it holds: a wallet that mined holds
/// hundreds of thousands, half a gigabyte to copy and to write down before it passes over anything
const PASSES_OVER_NOTES: u64 = 4;
/// While the second wallet reads, the wallet on screen looks at the chain this often
const LOOKS_EVERY: Duration = Duration::from_secs(2);
/// The screen is told about changes with this event and then asks for the overview again
const CHANGED: &str = "wallet-changed";
/// Told to the screens when the wallet may have been opened or locked under them
const STATUS_CHANGED: &str = "status-changed";
const MINING_PROGRESS: &str = "mining-progress";
/// Told once a second while mining: how fast this app hashes and what the network is doing
const MINING_STATS: &str = "mining-stats";
/// Told when mining has ended, with how many blocks it found (nothing if it ended on a failure).
/// The page that started it has the answer of its call; a page loaded anew meanwhile (newer
/// screens) has only this.
const MINING_ENDED: &str = "mining-ended";
/// What a start is answered while the app mines. The screens know these words.
const ALREADY_MINING: &str = "Already mining.";
const SEND_PROGRESS: &str = "send-progress";
/// Told when what is known about a newer version of the app changed
const UPDATE_CHANGED: &str = "update-changed";
/// Told while a newer version is being fetched
const UPDATE_PROGRESS: &str = "update-progress";
/// How long the download site has to say whether there is something newer. Without a limit a
/// connection that went silent would leave "Check" waiting for good.
const UPDATE_ANSWERS_WITHIN: Duration = Duration::from_secs(20);
/// How long a whole new version may take to arrive, on the slowest line it is worth waiting for
const UPDATE_ARRIVES_WITHIN: Duration = Duration::from_secs(30 * 60);
/// How long newer screens may take to arrive: a file of a few hundred kilobytes
const SCREENS_ARRIVE_WITHIN: Duration = Duration::from_secs(60);
/// How often an app that stays open asks whether there is a newer version, or newer screens for
/// this one: two small files of the site. Often, so that what was published is in an open app
/// within minutes and not an hour later.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// The longest it waits between two asks that got no answer, or two tries to take a newer version
/// that failed, however many in a row
const UPDATE_WAITS_AT_MOST: Duration = Duration::from_secs(60 * 60);
/// How long nobody must have pressed a key or a button in the window before the app takes a
/// newer version by itself: whoever is at the window is not cut off
const UPDATE_WAITS_FOR_QUIET: Duration = Duration::from_secs(3 * 60);
/// How long an app that just opened gives its person to start on something
const UPDATE_NOT_BEFORE: Duration = Duration::from_secs(10);
/// How often the app looks whether the moment to take a newer version by itself has come
const UPDATE_LOOKS_EVERY: Duration = Duration::from_secs(15);
/// How soon it tries again after it could not take one. Twice as long after each try in a row
/// that failed, never longer than `UPDATE_WAITS_AT_MOST`.
const UPDATE_TRIES_AGAIN: Duration = Duration::from_secs(60);
/// How many times an app puts one version in its place by itself. After that this version waits
/// for a press: an update that does not hold must not start the app over and over.
const UPDATE_TRIES: u32 = 2;
/// Which version the app last put in its place by itself, and how many times (`UPDATE_TRIES`)
const UPDATE_TRIED_FILE: &str = "update-tried";
/// How soon it asks again when it got no answer: the line was not up yet as the app opened, or
/// the site was away for a moment. Twice as long after each ask in a row that got none.
const UPDATE_ASKS_AGAIN: Duration = Duration::from_secs(30);

/// How long the app waits before it asks again whether there is a newer version, after `failed`
/// asks in a row that got no answer
fn asks_for_update_after(failed: u32) -> Duration {
    match failed {
        0 => UPDATE_CHECK_EVERY,
        failed => UPDATE_ASKS_AGAIN.saturating_mul(1u32 << (failed - 1).min(16)).min(UPDATE_WAITS_AT_MOST),
    }
}
/// The app's own settings, beside the wallet file
const SETTINGS_FILE: &str = "settings.json";
/// Left in the data folder by an app that was mining with no end when it started again for a newer
/// version of itself: the mining goes on in the app that opens next, and the file goes
const MINING_GOES_ON_FILE: &str = "mining-goes-on";
/// In the data folder for as long as a mining with no end goes on, with the same in it: a computer
/// that was switched off or started again under such a mining goes on with it, when it is the
/// computer that opens the app (`WITH_COMPUTER`). An app somebody opens by hand does not mine
/// until it is told to.
const MINING_ON_FILE: &str = "mining-on";
/// What the computer starts the app with at sign-in, where it was asked to (`at_login`)
const WITH_COMPUTER: &str = "--with-computer";
/// How long a switch of networks waits for the node it leaves to be gone from memory
const LEAVING_WAITS: Duration = Duration::from_secs(20);
/// How long the background combining waits for its last transaction to show up on the chain before
/// it tries again. On the local test network a transaction waits until somebody mines.
const COMBINE_PATIENCE: Duration = Duration::from_secs(600);

/// The least time between two looks at the chain, so that a burst of blocks is read in one go
const SETTLE: Duration = Duration::from_millis(100);
/// The node tells of every block. Should that ever fail, the wallet still looks this often.
const FALLBACK: Duration = Duration::from_secs(5);
/// How many blocks behind the newest one the wallet reads on the main network: three seconds'
/// worth. With many miners the newest blocks of the chain change places all the time, and a wallet
/// that had read a block which then left the chain reads the whole chain again.
const MAIN_NETWORK_STAYS_BEHIND: u64 = 30;
/// Once the newest block has been the newest for this long, nothing is changing places any more
/// and the wallet reads up to it. Shorter than `FALLBACK`, so that the first look after the chain
/// has stopped already finds it still.
const CHAIN_IS_STILL_AFTER: Duration = Duration::from_secs(4);
/// A newest block this old by its own time, found when a wallet is opened, means the chain is
/// standing still. Far more than clocks differ by.
const TIP_IS_OLD_AFTER: Duration = Duration::from_secs(60);
/// How far the node's newest block may be ahead of what the wallet last read up to before the
/// wallet counts as behind: five seconds' worth
const BEHIND_AFTER: u64 = 50;
/// The same for a wallet that reads through the network's always-on node: fifteen seconds' worth.
/// It hears of no new block there and looks every `SERVER_LOOKED_AT_EVERY`, and through Tor a
/// look takes a second or two by itself (with five seconds' worth and a look every five seconds,
/// a wallet that was up to date read as behind between two looks).
const BEHIND_AFTER_THROUGH_SERVER: u64 = 150;
/// How often a wallet that reads through the network's always-on node looks for new blocks there
const SERVER_LOOKED_AT_EVERY: Duration = Duration::from_secs(2);
/// After the network's node was found to be no further than this app's own, how long until it is asked again
const SERVER_NO_BETTER_FOR: Duration = Duration::from_secs(30);
/// How long the wallet waits to ask again for notes it lacks, where the node gave nothing
const MEMOS_AGAIN_AFTER: Duration = Duration::from_secs(30);
/// How often the screen is told how many blocks a mining without an end has found
const MINING_SAYS_EVERY: Duration = Duration::from_millis(250);
/// How long the network's node is given to answer one question, through Tor
const SERVER_ANSWERS_WITHIN: Duration = Duration::from_secs(15);
/// How long the app works on a block it got from the network's node before it asks for a newer
/// one. The network has made some twenty blocks by then, and a block that stands that far back is
/// still taken and paid; much further back it would not be.
const SERVER_BLOCK_IS_OLD_AFTER: Duration = Duration::from_secs(2);
/// After the network's node could not be reached or would not serve, how long until it is asked again
const SERVER_ASKED_AGAIN_AFTER: Duration = Duration::from_secs(5);
/// For how long the computer is kept awake when the app starts again while it mines: until the app
/// that opens in its place mines and asks for that itself, which takes seconds (see `awake`)
const AWAKE_OVER_A_RESTART: Duration = Duration::from_secs(300);
/// How long the app waits for its node to stop, when it closes and before a newer version is put
/// in its place. A node stops in seconds, unless it is working out the chain's proof for a node
/// that joins: that work is not given up when the node is told to stop, and it can take hours on
/// a long chain. An update that waited behind it kept an app closed, and its mining off, for all
/// of that time. What the node has on disk is written so that a program that ends at any moment
/// leaves it whole, so past this wait the app goes on without it.
const NODE_STOPS_WITHIN: Duration = Duration::from_secs(60);
/// For how long this app's node is taken to still hold the chain from its first block after it
/// said so (see `App::own_node_is_whole`)
const WHOLE_ASKED_AGAIN_AFTER: Duration = Duration::from_secs(60);
/// How many blocks this app's node may be behind the network's always-on node when the app goes
/// over to mining on it: ten seconds' worth. It hears of a block a moment after that node does.
const OWN_NODE_MAY_BE_BEHIND: u64 = 100;
/// How many blocks the node may know of without having them in its chain and still count as having
/// the chain: a second's worth. A block that has just come is known a moment before it is in.
const HEADERS_AHEAD_AT_MOST: u64 = 10;
/// The least time between two blocks of this app's own, on a network with real work: twenty a
/// second at most, twice what the network makes all together. When a miner far faster than the
/// others joins, the difficulty takes most of an hour to follow, and until then its blocks would
/// come at many times the network's pace: more than the nodes between the miners pass on in time
/// (December 5, 2026: 70 a second, and the miners lost each other).
///
/// The limit has to stand above the network's pace, not at it. The processor rests in this time,
/// so a miner alone makes a block every (this time + its search). At a tenth of a second it would
/// always be under ten a second, and the difficulty, which falls for as long as blocks come slower
/// than that, would fall without end; the next miner without this limit would then flood the network.
/// At half of that a miner alone settles at ten a second with a search of the other half.
const OWN_BLOCKS_APART: Duration = Duration::from_millis(50);
/// While it mines, the app asks the network's always-on node this often how far the chain goes, and
/// whether the block that was this app's newest at the asking before is in its chain. A block is at
/// every node of the network, and under a newer one, a second or two after it was found.
const SERVER_ASKED_OF_OUR_BLOCKS_EVERY: Duration = Duration::from_secs(5);
/// For how long this app's node may neither have the chain nor fetch it, while the network's node
/// serves the mining, before the app says so in its log (`App::out_of_step`)
const OUT_OF_STEP_AT_MOST: Duration = Duration::from_secs(3 * 60);
/// Fetching the chain is two passes: the headers of all blocks, then the blocks. The window shows
/// one figure for both, and this is the part of it the headers get: about the part of the time they
/// take (measured on a node that was most of a day behind: 23 minutes of headers, 38 of blocks).
const HEADERS_SHARE: f32 = 0.35;
/// How many blocks a second the network makes, for a guess at how long the chain is by now where
/// no node that has it can be asked: the age of this node's newest block times this
const BLOCKS_A_SECOND: u64 = 10;
/// How fast blocks arrive compared with headers, for the time left while only headers have come
const BLOCKS_TO_HEADERS_SPEED: f64 = 0.5;
/// The speed of fetching is taken over this long, so that the time left does not jump about
const FETCHING_SPEED_OVER: Duration = Duration::from_secs(30);
/// How often the node is asked how fast the whole network hashes, while mining
const NETWORK_RATE_EVERY: u32 = 5;
/// How many of the newest blocks that figure is worked out from: 100 seconds' worth, and the
/// fewest the node works it out from, so a chain shorter than this has no such figure yet
const NETWORK_RATE_WINDOW: u32 = 1000;
/// A thread tells how many hashes it tried once it has this many to tell
const HASHES_TOLD_EVERY: u64 = 256;
/// What the wallet read from the chain is saved this often at most, and when it locks or the app quits
const CACHE_INTERVAL: Duration = Duration::from_secs(5);
/// Where a wallet made on this computer is to begin reading, kept until it has begun: the network
/// and the block (see `App::note_where_made`)
const MADE_FILE: &str = "wallet-made.json";
/// How long the making of a wallet waits for that, for a phrase that has not heard yet. Without
/// the answer the wallet reads the whole chain.
const MADE_WAIT: Duration = Duration::from_secs(8);
/// A node that is with the network and still does not know the block a new wallet is to begin
/// under, for this long, never will: the wallet then reads everything
const MADE_BLOCK_UNKNOWN_FOR: Duration = Duration::from_secs(600);
/// While the wallet has much to read, the screen is told how far it is this often
const READING_SAYS_EVERY: Duration = Duration::from_secs(1);
/// How long the app's closing waits for the wallet, to save what it has read. The wallet is let
/// go between two answers of the node, so this is the time one answer takes to apply and to spare.
/// What is not saved is read again at the next start.
const CLOSING_WAITS: Duration = Duration::from_secs(5);

const LOCKED: &str = "The wallet is locked.";

type CommandResult<T> = Result<T, String>;

fn text(err: impl ToString) -> String {
    err.to_string()
}

/// Keeps the computer from going to sleep by itself for as long as this lives. Windows puts a PC
/// that nobody touches to sleep after half an hour unless told otherwise, and a sleeping computer
/// neither mines nor keeps up with the chain: the app then starts over with catching up. The screen
/// may still turn off, and a person can still put the computer to sleep.
struct StaysAwake(#[allow(dead_code)] Option<awake::Hold>);

impl StaysAwake {
    fn new() -> Self {
        let hold = awake::Hold::new();
        if hold.is_none() {
            warn!("The computer could not be asked to stay awake while this mines.");
        }
        Self(hold)
    }
}

/// Windows: a power request of the kind "the system is required", which `powercfg /requests` lists
/// under SYSTEM with the reason below. It belongs to the process, not to a thread, so it can be
/// taken in one task and given back in another.
#[cfg(windows)]
mod awake {
    use std::ffi::c_void;

    /// `REASON_CONTEXT` with a plain sentence as the reason. The other form of its last part (a
    /// module and a list of sentences) is three words long, so the space for it is kept.
    #[repr(C)]
    struct Reason {
        version: u32,
        flags: u32,
        sentence: *const u16,
        unused: [usize; 2],
    }
    const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;
    const POWER_REQUEST_CONTEXT_SIMPLE_STRING: u32 = 1;
    /// `PowerRequestSystemRequired` of `POWER_REQUEST_TYPE`
    const SYSTEM_REQUIRED: i32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn PowerCreateRequest(context: *const Reason) -> *mut c_void;
        fn PowerSetRequest(request: *mut c_void, kind: i32) -> i32;
        fn PowerClearRequest(request: *mut c_void, kind: i32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub struct Hold(*mut c_void);
    // A handle of the process: any thread may use and close it
    unsafe impl Send for Hold {}
    unsafe impl Sync for Hold {}

    impl Hold {
        pub fn new() -> Option<Self> {
            let sentence: Vec<u16> = "Dahba is mining".encode_utf16().chain(std::iter::once(0)).collect();
            let reason = Reason {
                version: POWER_REQUEST_CONTEXT_VERSION,
                flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                sentence: sentence.as_ptr(),
                unused: [0; 2],
            };
            // SAFETY: `reason` and the sentence it points to live through the call, which copies them
            let request = unsafe { PowerCreateRequest(&reason) };
            if request.is_null() || request as isize == -1 {
                return None;
            }
            // SAFETY: `request` is the handle just made; `Hold` closes it when it is dropped
            let hold = Self(request);
            (unsafe { PowerSetRequest(request, SYSTEM_REQUIRED) } != 0).then_some(hold)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // SAFETY: the handle is this value's own and is not used after this
            unsafe {
                PowerClearRequest(self.0, SYSTEM_REQUIRED);
                CloseHandle(self.0);
            }
        }
    }

    /// Nothing on Windows so far. A PC counts its idle time anew from the moment a request like
    /// the one above is given back, as far as Windows' own description goes, so it should not go
    /// to sleep in the moment between this app and the one that opens in its place (see the
    /// Mac's). Not tested on Windows.
    pub fn over_a_restart(_seconds: u64) -> Option<u32> {
        None
    }
}

/// A Mac: the system's own `caffeinate`, told to keep the computer from idle sleep until this app
/// is gone (`-w`), so that it never outlives the app. `pmset -g assertions` lists it.
#[cfg(target_os = "macos")]
mod awake {
    pub struct Hold(std::process::Child);

    impl Hold {
        pub fn new() -> Option<Self> {
            std::process::Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &std::process::id().to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()
                .map(Self)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Keeps the computer awake while the app starts again and its mining goes on: a second
    /// `caffeinate` that is not tied to this app and ends by itself after `seconds`. The one that
    /// is tied to the app goes with it, and the app that opens in its place asks anew two or three
    /// seconds later. A Mac that nobody has touched for longer than its sleep time goes to sleep
    /// in that moment, and stays asleep with the new app mining.
    /// Returns the process's id.
    pub fn over_a_restart(seconds: u64) -> Option<u32> {
        std::process::Command::new("/usr/bin/caffeinate")
            .args(["-i", "-t", &seconds.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()
            .map(|child| child.id())
    }
}

/// Elsewhere (Linux, a phone) nothing is asked for: no download is made for those yet, and a phone
/// decides for itself.
#[cfg(not(any(windows, target_os = "macos")))]
mod awake {
    pub struct Hold;

    impl Hold {
        pub fn new() -> Option<Self> {
            Some(Self)
        }
    }

    pub fn over_a_restart(_seconds: u64) -> Option<u32> {
        None
    }
}

struct Node {
    core: Arc<Core>,
    workers: Mutex<Option<Vec<JoinHandle<()>>>>,
    rpc: Arc<RpcCoreService>,
    /// Whether this node joins a network of others: the main network or the public test network,
    /// found by itself. Mining then waits until the node has the chain. A node that is given one
    /// node to stay with (`peer.txt`) or runs the test network of this machine mines on whatever
    /// it has.
    joins: bool,
    /// Dropped with the node, after all of the above: whoever holds the other end then knows
    /// that the node has let go of its files (`Running::switch`)
    gone: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl Node {
    fn start(dir: &Path, network: NetworkType) -> Self {
        Self::start_from(dir, network, None)
    }

    /// `first_node` is for the tests: a node to find the network through, where the main network
    /// has its seed name. The app's node then joins like any newcomer, on a network of the tests.
    fn start_from(dir: &Path, network: NetworkType, first_node: Option<kaspa_utils::networking::ContextualNetAddress>) -> Self {
        let test = network == NetworkType::Simnet;
        let main = network == NetworkType::Mainnet;
        let testnet = network == NetworkType::Testnet;
        // The networks that others are on too: the main one, and the test network that is hosted
        // for everybody (the same code and rules, coins that are worth nothing)
        let public = main || testnet;
        // A port of the system's choosing, on this machine only
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .unwrap_or(26511);
        // The simulation network lets a block name a public script for its reward, for the tests
        // inherited from Kaspa. The app's test network is to behave like the real one, where a reward
        // goes to a private address and to nothing else.
        let rules = dir.join("network.json");
        if test {
            let _ = std::fs::write(&rules, r#"{"public_rewards": false}"#);
        }
        // A copy of the app can be given one node to stay with: its address in `peer.txt` in the data
        // folder. The app's node then connects to that node and to no other, and directly, not
        // through Tor.
        let peer: Option<kaspa_utils::networking::ContextualNetAddress> =
            std::fs::read_to_string(dir.join(if testnet { TESTNET_PEER_FILE } else { PEER_FILE }))
                .ok()
                .and_then(|line| line.trim().try_into().ok());
        let joins = (public && peer.is_none()) || first_node.is_some();
        // The main network alone: the test network is started over by a new first block in the code
        if main && joins {
            start_chain_over_once(&dir.join("node"), "dahba-mainnet");
        }
        let args = Args {
            simnet: test,
            testnet,
            testnet_suffix: 10,
            // Only the tests run this one: a network with real work whose first blocks are not fixed
            devnet: network == NetworkType::Devnet,
            override_params_file: test.then(|| rules.to_string_lossy().into_owned()),
            appdir: Some(dir.join("node").to_string_lossy().into_owned()),
            listen: Some(format!("127.0.0.1:{port}").as_str().try_into().expect("a valid address")),
            disable_grpc: true,
            disable_upnp: true,
            // The local test network has no peers. On a public one the app's node reaches them
            // through Tor, so that nobody sees which address its payments and blocks come from.
            tor: public && peer.is_none(),
            connect_peers: peer.into_iter().collect(),
            add_peers: first_node.into_iter().collect(),
            // Keeps every block, so that a wallet restored from its seed phrase finds funds of any
            // age. To be dropped once wallets can start from a pruned chain (DESIGN.md, "Not done yet").
            archival: public,
            // The node's index of unspent public outputs by address. A wallet that starts on a
            // node which joined late reads its older public funds from it.
            utxoindex: true,
            // A node with nobody to join has no peers and builds on a first block that may be days old.
            // A node that joins the others must not: a block built on an old piece of the chain is
            // work for nothing, and before the node has the first blocks no block of its own is taken.
            enable_unsynced_mining: !joins,
            // The node asks before it rebuilds its data, on a terminal which an app does not have.
            // The data of the local test network is only ever the user's own test blocks, and the
            // public test network is started over now and then, with a chain to fetch again. The
            // main network's chain is never thrown away without asking: the node stops instead.
            yes: !main,
            // The node's caches at three tenths of their full size, as on the always-on nodes. At
            // full size they come to several GB once they are filled, on a machine that the app
            // shares with everything else its owner runs.
            ram_scale: 0.3,
            ..Default::default()
        };
        // Windows' C runtime allows 8192 open files at most, and it stops the program on the spot
        // when asked for more (exit code 0xC0000409, no message)
        let files = if cfg!(windows) { 8 * 1024 } else { 16 * 1024 };
        let _ = fd_budget::try_set_fd_limit(files);
        let budget = fd_budget::limit()
            .saturating_sub(args.rpc_max_clients as i32)
            .saturating_sub(args.inbound_limit as i32)
            .saturating_sub(args.outbound_target as i32)
            .max(64);
        let (core, rpc) = create_core(args, budget);
        if FULL_SPEED_TAKEN.get() == Some(&false) {
            warn!("The system did not take the app out of its saving of power: it may run slower while its window is out of sight");
        }
        let workers = Mutex::new(Some(core.start()));
        Self { core, workers, rpc, joins, gone: Mutex::new(None) }
    }

    /// Whether the node was stopped
    fn stopped(&self) -> bool {
        self.workers.lock().unwrap().is_none()
    }

    fn stop(&self) {
        self.core.shutdown();
        if let Some(workers) = self.workers.lock().unwrap().take() {
            self.core.join(workers);
        }
    }
}

/// Keeps the app at its full speed while nobody looks at its window, from its start to its end.
/// Both systems run a program slower once its window is out of sight, to save power, and the node
/// in this app works the whole time: it takes in the network's blocks, and after a time away it
/// fetches the ones it missed. Measured on a Mac with the window hidden, fetching from a node on
/// the same computer: about 1,200 headers a second as the system left it, about 5,000 with this.
/// The computer's own sleep is not held off by this; a mining does that (`awake`).
fn full_speed_unseen() {
    #[cfg(target_os = "macos")]
    let taken = full_speed::begin();
    #[cfg(windows)]
    let taken = on_time::full_speed();
    #[cfg(not(any(windows, target_os = "macos")))]
    let taken = true;
    let _ = FULL_SPEED_TAKEN.set(taken);
}

/// Whether the system took `full_speed_unseen`. Asked at the app's start, before there is a log,
/// and said in the log once the node has one.
static FULL_SPEED_TAKEN: OnceLock<bool> = OnceLock::new();

/// A Mac: an activity the app tells the system of (`NSProcessInfo`), which takes it out of App Nap.
#[cfg(target_os = "macos")]
mod full_speed {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    /// `NSActivityUserInitiatedAllowingIdleSystemSleep`: work the user asked for, which is not to
    /// be slowed or put off, on a computer that may still go to sleep when it is left alone
    const ASKED_FOR: usize = 0x00FF_FFFF & !(1 << 20);

    /// Whether the system took it. It holds until the app ends: what the system hands back is
    /// kept and never given up.
    pub fn begin() -> bool {
        // SAFETY: both classes are in Foundation, which every Mac app has loaded; the selectors
        // and the kinds of what goes in and comes out are the ones Foundation declares; the text
        // ends in a zero byte and is copied by the call
        unsafe {
            let reason: Option<Retained<AnyObject>> =
                msg_send![class!(NSString), stringWithUTF8String: c"The node keeps up with the network".as_ptr()];
            let Some(reason) = reason else { return false };
            let process: Option<Retained<AnyObject>> = msg_send![class!(NSProcessInfo), processInfo];
            let Some(process) = process else { return false };
            let activity: Option<Retained<AnyObject>> = msg_send![&*process, beginActivityWithOptions: ASKED_FOR, reason: &*reason];
            activity.map(std::mem::forget).is_some()
        }
    }
}

/// Lets the waits of a mining end when they are due, for as long as this lives. Windows ends a
/// wait at its next tick, and its ticks are 15.6 ms apart unless a program asks for finer ones:
/// the rest between two blocks of this app's own (`OWN_BLOCKS_APART`), and every shorter wait on
/// the way to a block, then ends a tick late, block after block. Among few miners, where a block
/// takes a moment to find, that is a good part of what a mining makes. Elsewhere waits are on time
/// as they are.
struct WaitsOnTime;

impl WaitsOnTime {
    fn new() -> Self {
        #[cfg(windows)]
        on_time::begin();
        Self
    }
}

impl Drop for WaitsOnTime {
    fn drop(&mut self) {
        #[cfg(windows)]
        on_time::end();
    }
}

/// Windows: ticks of 1 ms for this program (`timeBeginPeriod`). Windows 11 sets such a request
/// aside for a program whose window nobody sees, and runs that program slower to save power; a
/// computer left to mine is one whose window nobody sees. The program is taken out of the slower
/// running for as long as it is open (`full_speed`), since its node works the whole time, and out
/// of the ticks set aside for as long as it mines.
#[cfg(windows)]
mod on_time {
    use std::ffi::c_void;

    /// `PROCESS_POWER_THROTTLING_STATE`: which kinds of saving the program decides for itself
    /// (`control`), and which of those are on (`state`)
    #[repr(C)]
    struct Saving {
        version: u32,
        control: u32,
        state: u32,
    }
    const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    /// The program runs slower
    const EXECUTION_SPEED: u32 = 0x1;
    /// Its request for finer ticks is set aside. Windows 11 knows this one, Windows 10 does not.
    const IGNORE_TIMER_RESOLUTION: u32 = 0x4;
    /// `ProcessPowerThrottling` of `PROCESS_INFORMATION_CLASS`
    const POWER_THROTTLING: i32 = 4;
    const TICK_MS: u32 = 1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn SetProcessInformation(process: *mut c_void, class: i32, information: *const c_void, size: u32) -> i32;
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(milliseconds: u32) -> u32;
        fn timeEndPeriod(milliseconds: u32) -> u32;
    }

    /// The program decides on these kinds of saving and has them off; the system decides on the rest
    fn decides(control: u32) -> bool {
        let saving = Saving { version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, control, state: 0 };
        // SAFETY: the handle is the one that always stands for this process, and `saving` is of
        // the form and size the call is told
        unsafe {
            SetProcessInformation(GetCurrentProcess(), POWER_THROTTLING, (&raw const saving).cast(), size_of::<Saving>() as u32) != 0
        }
    }

    /// The program is not run slower while its window is out of sight
    pub fn full_speed() -> bool {
        decides(EXECUTION_SPEED)
    }

    pub fn begin() {
        // A Windows that does not know of ticks set aside turns the two together down
        if !decides(EXECUTION_SPEED | IGNORE_TIMER_RESOLUTION) {
            decides(EXECUTION_SPEED);
        }
        // SAFETY: takes a number alone; `end` gives the same number back
        unsafe {
            timeBeginPeriod(TICK_MS);
        }
    }

    /// The ticks go back to the system; the speed stays the program's own (`full_speed`)
    pub fn end() {
        // SAFETY: the number `begin` asked with
        unsafe {
            timeEndPeriod(TICK_MS);
        }
        full_speed();
    }
}

/// Where a mining's time goes on the way to its blocks, said in the log once a minute: a mining
/// that makes fewer blocks than its hashes would give loses the time in one of these steps
#[derive(Default)]
struct Spent {
    since: Option<Instant>,
    blocks: u32,
    /// Searches that were given up, for a newer block or at a stop
    given_up: u32,
    /// The rest between two blocks of this app's own
    rest: Duration,
    /// Asking the node what to build on
    template: Duration,
    /// Waiting for the node to put the last block under the next
    placing: Duration,
    search: Duration,
    /// Handing the block to the node, which answers once it has taken it in
    handing_in: Duration,
}

impl Spent {
    const SAID_EVERY: Duration = Duration::from_secs(60);

    fn say_when_due(&mut self) {
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() < Self::SAID_EVERY {
            return;
        }
        if self.blocks > 0 {
            let each = |spent: Duration| spent.as_secs_f64() * 1000.0 / self.blocks as f64;
            info!(
                "Mining made {} blocks in {} s and gave {} searches up. Of a block's {:.0} ms: {:.0} resting, {:.0} asking what to build on, {:.0} waiting for the last block to be placed, {:.0} searching, {:.0} handing it in",
                self.blocks,
                since.elapsed().as_secs(),
                self.given_up,
                each(since.elapsed()),
                each(self.rest),
                each(self.template),
                each(self.placing),
                each(self.search),
                each(self.handing_in)
            );
        }
        *self = Self::default();
    }
}

/// Whether this app's node has gone on apart from the network, by what the network's node (itself
/// with the network) said of a block that was this app's newest seconds ago. `blue` is how that
/// node's chain holds the block: as one that counts, as one that stood too far aside to count, or
/// (None) not at all. `newest` is whether the block is that node's own newest, which no block can
/// have taken in yet.
///
/// That the node has seen the block says nothing. It keeps the blocks of a miner that went on
/// alone, beside its chain, and such a miner would be told that all is well while every block it
/// makes is lost. A block that is in the chain but does not count was built on an end the network
/// had long left: its maker is not hearing of the others' blocks either.
fn apart_by(blue: Option<bool>, newest: bool) -> bool {
    !newest && blue != Some(true)
}

/// Does `work` on a thread of its own and waits for it, for `limit` at most. Whether it was done by
/// then; work that was not goes on behind.
fn done_within(limit: Duration, work: impl FnOnce() + Send + 'static) -> bool {
    let (done, waits) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    waits.recv_timeout(limit).is_ok()
}

/// Whether this run of the app ends to start again: a newer version was put in place, or a switch
/// of networks could not finish in this run
static STARTS_AGAIN: AtomicBool = AtomicBool::new(false);

/// Ends this run of the app and starts the next
fn starts_again(handle: &AppHandle) -> ! {
    STARTS_AGAIN.store(true, Ordering::SeqCst);
    handle.restart()
}

/// A Mac: opens the app anew, for a run that ends without the steps of an ordinary end. The next
/// run is started after those steps, so an end that leaves them out would leave the app closed.
/// Through the system's `open`, so that the new app is the system's to look after and not this
/// run's, which is about to be gone.
#[cfg(target_os = "macos")]
fn opens_anew() {
    // Dahba.app/Contents/MacOS/dahba: the folder of the app is what is opened, whatever the
    // program in it is called in the version that was just put there
    let app = std::env::current_exe().ok().and_then(|program| program.ancestors().nth(3).map(Path::to_path_buf));
    let Some(app) = app.filter(|app| app.extension().is_some_and(|kind| kind == "app")) else {
        warn!("The app is not in a folder of its own, so it could not be opened anew");
        return;
    };
    let opened = std::process::Command::new("/usr/bin/open")
        .args(["-n", "-g"])
        .arg(&app)
        .arg("--args")
        .args(std::env::args_os().skip(1))
        .stdin(std::process::Stdio::null())
        .status();
    if !opened.is_ok_and(|status| status.success()) {
        warn!("The app could not be opened anew");
    }
}

/// Stops the app's node and waits for it, for `NODE_STOPS_WITHIN` at most. Whether it stopped.
fn node_stops(app: &Arc<App>) -> bool {
    let stops = app.clone();
    let stopped = done_within(NODE_STOPS_WITHIN, move || stops.node.stop());
    if !stopped {
        warn!("The node had not stopped after {} seconds: the app goes on without waiting for it", NODE_STOPS_WITHIN.as_secs());
    }
    stopped
}

/// The app among what the computer opens when its user signs in, for a computer that is left to
/// mine: after a power cut or a restart by the system it mines again without anybody at it
/// (`MINING_ON_FILE`). On Windows it is a line of the user's own in the registry, which names this
/// program and `WITH_COMPUTER`.
#[cfg(windows)]
mod at_login {
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "Dahba";

    /// The line for this program, where it is now
    fn line() -> Option<String> {
        Some(format!("\"{}\" {}", std::env::current_exe().ok()?.display(), super::WITH_COMPUTER))
    }

    /// On when the line is there and names this program: one that names a program somewhere else
    /// opens that one, or nothing
    pub fn is_on() -> Option<bool> {
        let there = windows_registry::CURRENT_USER.open(RUN).and_then(|run| run.get_string(NAME)).ok();
        Some(there.is_some() && there == line())
    }

    pub fn set(on: bool) -> Result<(), String> {
        let done = windows_registry::CURRENT_USER.create(RUN).and_then(|run| match (on, line()) {
            (true, Some(line)) => run.set_string(NAME, line),
            _ => run.remove_value(NAME).or(Ok(())),
        });
        match done {
            Ok(()) if is_on() == Some(on) => Ok(()),
            _ => Err("This could not be changed.".into()),
        }
    }
}

#[cfg(not(windows))]
mod at_login {
    pub fn is_on() -> Option<bool> {
        None
    }

    pub fn set(_: bool) -> Result<(), String> {
        Err("This computer does not open the app by itself.".into())
    }
}

/// How many threads the processor runs at once
fn processor_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |cores| cores.get())
}

/// How many of them mine: half, so that the computer stays usable
fn mining_threads() -> usize {
    (processor_threads() / 2).max(1)
}

/// The processor's name as its maker gives it ("Apple M2 Max"); empty when the system does not say
fn processor_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut system = sysinfo::System::new();
        system.refresh_cpu_list(sysinfo::CpuRefreshKind::new());
        system.cpus().first().map(|cpu| cpu.brand().trim().to_string()).unwrap_or_default()
    })
}

/// Throws away the chain a joining copy of the app holds, once: when a version of the app that asks
/// for a later start of the chain (`CHAIN_START`) first runs. The node then fetches the network's
/// chain like a new one, and the app mines through the network's node meanwhile.
///
/// Why: on December 5, 2026, the first evening of the open network, a miner twice as fast as the
/// first joined, blocks came faster than the one node everybody is connected through passed them
/// on, and the two miners went on for an hour each on a chain of its own. A node does not leave a
/// chain that has more work in it than the one it is offered, and fetching a long chain that
/// stands beside one's own is a hundred times slower than fetching it into an empty folder. The
/// wallet file and what Tor keeps are not touched; the wallet reads the chain again by itself.
fn start_chain_over_once(node_dir: &Path, network_folder: &str) {
    let mark = node_dir.join(CHAIN_MARK_FILE);
    if std::fs::read_to_string(&mark).is_ok_and(|start| start.trim() == CHAIN_START) {
        return;
    }
    let chain = node_dir.join(network_folder);
    if let Ok(entries) = std::fs::read_dir(&chain) {
        for entry in entries.flatten().filter(|entry| entry.file_name() != "tor") {
            let path = entry.path();
            let gone = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            if gone.is_err() {
                // Tried again at the next start
                return;
            }
        }
    }
    if std::fs::create_dir_all(node_dir).is_ok() {
        let _ = std::fs::write(&mark, CHAIN_START);
    }
}

/// Looks for a nonce that makes the header's hash low enough for its difficulty, until one is found
/// or `stop` is set: the work on a block is given up when it is no longer worth finishing (a newer
/// block came, or mining was stopped). `None` then. Every hash tried is added to `hashes`.
///
/// On the graphics card where the computer has one that is faster than its processor (`card.rs`),
/// on the processor otherwise.
fn find_nonce(header: &Header, stop: &AtomicBool, hashes: &AtomicU64) -> Option<u64> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Some(searched) = card::find_nonce(header, stop, hashes, processor_rate) {
        return searched;
    }
    find_nonce_on_processor(header, stop, hashes)
}

/// The name of the graphics card that mines; `None` while the processor does
fn mining_card() -> Option<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return card::name();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    None
}

/// The names of this computer's graphics cards, as "Mine with" offers them
fn mining_cards() -> Vec<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return card::names().to_vec();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    Vec::new()
}

/// Whether "Mine with" may be set to this on this computer: the fastest, the processor, or one of its cards
fn offered_to_mine_with(with: &str) -> bool {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return card::offers(with);
    #[cfg(any(target_os = "android", target_os = "ios"))]
    matches!(with, "fastest" | "processor")
}

/// Tells the search what was picked to mine with
fn mine_with(with: &str) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    card::pick(with);
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = with;
}

/// How many hashes a second the processor makes when it mines: a fifth of a second of the search
/// itself, with a target no hash passes. Asked once, when a graphics card is compared with it.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn processor_rate() -> f64 {
    let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
    header.bits = 0x03000001;
    let (stop, hashes) = (AtomicBool::new(false), AtomicU64::new(0));
    let began = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| find_nonce_on_processor(&header, &stop, &hashes));
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
    });
    hashes.load(Ordering::Relaxed) as f64 / began.elapsed().as_secs_f64()
}

/// The search on half of the processor's cores
fn find_nonce_on_processor(header: &Header, stop: &AtomicBool, hashes: &AtomicU64) -> Option<u64> {
    let threads = mining_threads() as u64;
    let state = kaspa_pow::State::new(header);
    let found = AtomicU64::new(0);
    let done = AtomicBool::new(false);
    let solved = AtomicBool::new(false);
    // Each thread walks its own share of the numbers from a random start. The nonce is in the block,
    // so a start anyone could work out would let anyone pick out the blocks this app mined.
    let start: u64 = rand::random();
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let (state, found, done, solved) = (&state, &found, &done, &solved);
            scope.spawn(move || {
                let mut nonce = start.wrapping_add(thread);
                // Counted here and told in lots, so that the threads do not all write one number at every hash
                let mut tried = 0;
                while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    tried += 1;
                    if state.check_pow(nonce).0 {
                        // The first thread to find one says which
                        if !solved.swap(true, Ordering::SeqCst) {
                            found.store(nonce, Ordering::SeqCst);
                        }
                        done.store(true, Ordering::SeqCst);
                        break;
                    }
                    if tried == HASHES_TOLD_EVERY {
                        hashes.fetch_add(tried, Ordering::Relaxed);
                        tried = 0;
                    }
                    nonce = nonce.wrapping_add(threads);
                }
                hashes.fetch_add(tried, Ordering::Relaxed);
            });
        }
    });
    solved.load(Ordering::SeqCst).then(|| found.load(Ordering::SeqCst))
}

/// An unlocked wallet
/// The node that answers for the wallet: this app's own, or the network's always-on node while
/// the app's own is still fetching the chain (see `App::asked`)
#[derive(Clone)]
enum Asked {
    Own,
    Theirs(Arc<server::Server>),
}

/// Runs `$body` with `$rpc` as the node `$asked` names. The two are of different types (the node
/// inside this app, and a connection to one elsewhere), and what the wallet asks takes either.
macro_rules! asking {
    ($app:expr, $asked:expr, |$rpc:ident| $body:expr) => {
        match &$asked {
            Asked::Own => {
                let $rpc = $app.node.rpc.as_ref();
                $body
            }
            Asked::Theirs(server) => {
                let $rpc = server.rpc();
                $body
            }
        }
    };
}

struct Session {
    wallet: Wallet,
    vault: Vault,
    /// Whether opening the wallet takes a password. One without a password cannot be locked.
    has_password: bool,
    /// When what the wallet read from the chain was last saved
    saved: Instant,
    /// What that save cost: how long it took and how many bytes it wrote
    save_cost: (Duration, usize),
    /// Why the wallet could not read the chain last time, if it could not
    trouble: Option<String>,
    /// The blue score of the node's newest block when the wallet last read all there was for it
    read_to: Option<u64>,
    /// How far behind the newest block the wallet reads, as the chain moves or stands still
    pace: Pace,
    check: Option<Check>,
    /// The settled state that was last written down (see `SETTLED_FILES`): the blue score it
    /// stands at, when, and what the writing cost. None until this run of the app has written one.
    settled: Option<(u64, Instant, (Duration, usize))>,
    /// When this wallet was opened, and whether the log was told yet how long it then took to be
    /// up to date with the network
    opened: Instant,
    told_up_to_date: bool,
}

/// A second wallet of the same phrase, which reads every block while the one on screen passes
/// over the blocks that hold rewards and nothing else.
///
/// A wallet that is far behind (restored from its phrase, or opened after days) shows its
/// payments within seconds that way. Which rewards are its own only its keys can tell, one reward
/// at a time: this wallet does that behind the screen, from where the wallet stood before it
/// passed over anything, and what it has read is taken over when it has caught up. What it has
/// found so far shows in the balance as it goes (`Wallet::found_beside`): the wallet on screen
/// keeps the nullifiers of the payments it applies meanwhile, so that a coin found here and
/// spent further up the chain is not counted.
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
    /// `behind` is how many blocks the wallet stays behind the newest one while blocks arrive.
    /// `check` is the second wallet of one that was passing over when it was last saved.
    fn new(mut wallet: Wallet, vault: Vault, has_password: bool, behind: u64, check: Option<Wallet>) -> Self {
        wallet.stay_behind(behind);
        // With a second wallet reading behind it, this one passes over
        wallet.pass_over_rewards(check.is_some());
        let pace = Pace::new(behind, CHAIN_IS_STILL_AFTER);
        let check = check.map(|wallet| Check { wallet, saved: Instant::now(), save_cost: Default::default() });
        Self {
            wallet,
            vault,
            has_password,
            saved: Instant::now(),
            save_cost: Default::default(),
            trouble: None,
            read_to: None,
            pace,
            check,
            settled: None,
            opened: Instant::now(),
            told_up_to_date: false,
        }
    }
}

/// Writes a file so that it is either the old one or the new one, never half of each
fn write_whole(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let draft = path.with_extension("part");
    std::fs::write(&draft, contents)?;
    std::fs::rename(draft, path)
}

#[derive(Serialize, Deserialize)]
struct WalletFile {
    phrase: String,
}

#[derive(Serialize)]
struct Status {
    has_wallet: bool,
    unlocked: bool,
    /// Whether opening the wallet takes a password
    has_password: bool,
    /// Whether a wallet can be put in the place of the one that is here (`replace_wallet`): what
    /// the screens offer under a password that was forgotten. A program before 0.2.25 does not say.
    replaces: bool,
    /// Whether a private payment can carry a note, and the history shows it (`memo`). A program
    /// before 0.2.70 does not say: it would send the payment without it.
    memos: bool,
}

#[derive(Serialize)]
struct ActivityRow {
    id: String,
    /// What happened, in the words shown on screen
    kind: &'static str,
    /// The name of that kind, which the list is asked for by
    #[serde(rename = "type")]
    name: &'static str,
    /// "in", "out" or "move"
    direction: &'static str,
    amount: String,
    private: bool,
    /// Milliseconds since the Unix epoch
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

/// How many notes the wallet keeps before a mined coin of its own is only counted (see
/// `dahba_wallet::Dormant`). Every block pays its miner a coin of its own, a computer that mines
/// around the clock gets some hundred thousand a day, and while it mines none are combined. A
/// note with its path is some 350 bytes saved and several times that in memory, all of it is
/// written whole at every save and twice more put aside to go back to: a wallet that kept every
/// one grew without end, and the app with it. This many are 35 MB saved, and more coins than
/// payments use up: one payment takes eleven. The ones worth the most are the notes; coins past
/// them are in the balance and are not paid from here as they are.
const AWAKE_AT_MOST: usize = 100_000;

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
    /// How many separate pieces the spendable private balance is in (every mined block is one)
    private_pieces: usize,
    /// How many pieces one payment can use
    pieces_per_payment: usize,
    /// How many mined coins the wallet only counts (see `AWAKE_AT_MOST`): in the private
    /// balance, and not in what can be spent
    counted_only: usize,
    /// Whether the wallet combines pieces by itself
    auto_combine: bool,
    /// Whether it is making the proof for a combining right now
    combining: bool,
    public_address: String,
    private_address: String,
    /// Newest first
    activity: Vec<ActivityRow>,
    network: &'static str,
    /// Whether that is the test network that lives on this machine only
    test: bool,
    /// Whether that is the public test network. Not said where the app cannot go from one to the
    /// other: it was started on a network named from outside.
    #[serde(skip_serializing_if = "Option::is_none")]
    test_network: Option<bool>,
    blocks: u64,
    peers: usize,
    /// Whether the wallet has read the chain up to the node's latest block
    up_to_date: bool,
    /// How much of the chain the wallet has read, from 0 to 1. Not there while the node still
    /// fetches the chain: how long that chain is, is not known here.
    read_part: Option<f64>,
    /// While block rewards are still being looked for behind the wallet (see `Check`): how much
    /// of the chain that has covered, from 0 to 1
    checking_part: Option<f64>,
    /// The payments this app sent that the chain has taken in, as the node told: they are done,
    /// a moment before `activity` shows them (see `dahba_wallet::Handed`)
    landed: Vec<String>,
}

/// A payment proven before its form is sent (see `App::prove_ahead`)
struct Ahead {
    /// What the form said: from where, to whom, how much
    key: String,
    plans: Vec<Plan>,
    /// The transactions proven so far, in the order of the plans
    sealed: Mutex<Vec<Transaction>>,
    /// False once another payment took its place: no more of it is proven
    wanted: AtomicBool,
    /// No more comes: all of it is proven, or it was given up
    ended: AtomicBool,
}

/// A transaction of a token proven before its form is sent (see `App::token_prove_ahead`)
struct TokenAhead {
    plan: TokenPlan,
    sealed: Mutex<Option<Transaction>>,
    /// False once another took its place
    wanted: AtomicBool,
    /// No more comes: it is proven, or it was given up
    ended: AtomicBool,
}

/// The coins bundle of a token's private payment, proven before its form is filled in (see
/// `App::token_coins_ahead`)
struct CoinsAhead {
    /// The payment it was built on. Every payment that spends the same private coins takes it.
    plan: TokenPlan,
    proven: Mutex<Option<ProvenCoins>>,
    /// No more comes: it is proven, or it was given up
    ended: AtomicBool,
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

#[derive(Serialize, Deserialize)]
struct Settings {
    /// Whether the wallet combines pieces by itself. On until it is switched off: a payment out
    /// of one piece is the quickest there is, and what combining writes is kept out of the list
    /// of transactions unless asked for. (In 0.2.17 and 0.2.18 it was off at first.) Up to
    /// version 0.2.15 it was kept as `auto_combine`; a file of then says nothing the user chose,
    /// so that word is not read.
    #[serde(default = "on", rename = "combine_by_itself")]
    auto_combine: bool,
    /// Whether the app asks by itself if there is a newer version. A file written before this
    /// setting existed does not have it, and it is on then
    #[serde(default = "on")]
    check_updates: bool,
    /// Whether the app runs the public test network and not the main one. A file written before
    /// this setting existed does not have it, and it is the main network then
    #[serde(default)]
    test_network: bool,
    /// What mines: the fastest of what the computer has, its processor, or a graphics card by its
    /// name. A file written before this setting existed does not have it, and it is the fastest then
    #[serde(default = "fastest")]
    mine_with: String,
}

fn on() -> bool {
    true
}

/// What mines when nothing else was picked: a graphics card where there is one faster than the processor
fn fastest() -> String {
    "fastest".to_string()
}

impl Settings {
    fn load(dir: &Path) -> Self {
        let saved = std::fs::read(dir.join(SETTINGS_FILE)).ok().and_then(|file| serde_json::from_slice(&file).ok());
        saved.unwrap_or(Self { auto_combine: true, check_updates: true, test_network: false, mine_with: fastest() })
    }

    fn save(&self, dir: &Path) {
        if let Ok(file) = serde_json::to_vec(self) {
            let _ = write_whole(&dir.join(SETTINGS_FILE), &file);
        }
    }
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

/// What a combining of pieces of the private balance came to
#[derive(Serialize)]
struct Combined {
    id: String,
    /// What the new single piece holds
    amount: String,
    fee: String,
}

#[derive(Serialize)]
struct Quote {
    /// How many transactions the payment is sent as. More than one when private funds are in more
    /// pieces than one transaction can spend.
    transactions: usize,
    fee: String,
    /// The amount plus the fee: what leaves the balance paid from
    total: String,
    /// Whether the address is a private one
    to_private: bool,
    /// How much the wallet's other balance sends over first, where the one paid from does not
    /// hold all of it: the form says so, since that is a transaction more and a wait for its block
    #[serde(skip_serializing_if = "Option::is_none")]
    brings: Option<String>,
}

/// One token that trades in a market, and what the wallet holds of it. The browser wallet answers
/// the same.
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

impl TokenRow {
    fn of(wallet: &Wallet, id: Hash, descriptor: &Descriptor, market: &Market, held: (u64, u64), network: NetworkType) -> Self {
        let (public, private) = held;
        let price = market.price(descriptor.decimals);
        let supply = descriptor.supply as f64 / 10f64.powi(i32::from(descriptor.decimals));
        let creator = wallet.creator_script(id).and_then(|script| extract_script_pub_key_address(&script, network.into()).ok());
        let percent = |bps: u16| f64::from(bps) / 100.0;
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

#[derive(Serialize)]
struct TokensAnswer {
    /// Whether this network has tokens, and the wallet has read enough of the chain to show them
    on: bool,
    /// The network the wallet is on, as the wallet's own screens name it
    network: &'static str,
    /// The coins the wallet can trade with right now: its public balance
    coins: String,
    /// The wallet's first public address: every app that holds the phrase names the same one
    /// where an address has to stay the same, as for what is paid in from other networks
    first_address: String,
    tokens: Vec<TokenRow>,
}

/// A swap as the screens show it: a trade, with everything the wallet does before it by itself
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

#[derive(Serialize)]
struct Traded {
    id: String,
    tokens: String,
    coins: String,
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

/// A payment of a token as the screens show it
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

/// How many times a trade is worked out again on a newer market when the one it was built on is
/// gone by the time the node hears of it
const TRADE_TRIES: usize = 4;
/// How long a swap or a payment of a token waits for one of its transactions to be in a block
/// before it gives up on the ones after it
const STEP_PATIENCE: Duration = Duration::from_secs(180);
/// How often it looks whether the wallet has read that block
const STEP_LOOKS_EVERY: Duration = Duration::from_millis(250);

fn token_id(text: &str) -> CommandResult<Hash> {
    text.parse().map_err(|_| "That is not a token.".to_string())
}

/// An amount of coins that may be less than nothing, as text
fn signed_amount(sompi: i64) -> String {
    format!("{}{}", if sompi < 0 { "-" } else { "" }, format_amount(sompi.unsigned_abs()))
}

/// What the screens are told about newer versions of the app
#[derive(Clone, Serialize)]
struct UpdateStatus {
    /// The newer version that can be installed, when one was found
    available: Option<String>,
    /// Whether newer screens for this version can be taken: fetched in seconds and shown without
    /// a restart. Never together with `available`, whose program brings its own screens.
    small: bool,
    /// Whether the app asks by itself if there is one, and takes it by itself
    automatic: bool,
    /// Whether one is being fetched and put in place just now, pressed for or not
    installing: bool,
    /// Whether this version is behind the network's rules, so that the newer one is needed to keep
    /// going and not only better (`Newer::needed`)
    needed: bool,
}

/// A newer version of the app that was found
#[derive(Clone, PartialEq, Debug)]
struct Newer {
    version: String,
    /// The offer names the first version that follows the network's rules as they are now
    /// (`RULES_FROM`), and this one is older than that. Such an app's node stays behind at the
    /// block the rules changed at, whatever it is given, until the app is a newer one.
    needed: bool,
}

/// The name under which the offer of a newer version says from which version on an app follows
/// the network's rules. It is written into the offer at every release from `rulesFrom` in
/// `package.json`, which is raised in the release that changes a rule from a block on.
const RULES_FROM: &str = "rules_from";

/// A version as its three numbers, when it is written as three numbers
fn version_numbers(version: &str) -> Option<[u64; 3]> {
    let numbers: Vec<u64> = version.trim().split('.').map(|number| number.parse().ok()).collect::<Option<_>>()?;
    numbers.try_into().ok()
}

/// Whether an app of version `own` is behind the rules of the network, going by the offer of a
/// newer version. An offer that does not say, or says it in a way this app does not read, is one
/// that asks nothing of it.
fn behind_the_rules(offer: &serde_json::Value, own: &str) -> bool {
    let from = offer.get(RULES_FROM).and_then(|from| from.as_str()).and_then(version_numbers);
    matches!((from, version_numbers(own)), (Some(from), Some(own)) if own < from)
}

/// What the app looks at before it takes a newer version by itself (`takes_by_itself`)
struct Moment {
    /// The setting "Update automatically"
    automatic: bool,
    /// How long this run of the app has been open
    open_for: Duration,
    /// How long ago a key or a button was last pressed in the window, if ever in this run
    quiet_for: Option<Duration>,
    has_wallet: bool,
    /// A payment is on its way out
    sending: bool,
}

/// Whether this is a moment at which the app may replace itself without a press: nobody is at
/// the window, and nothing that is going on would be cut off. Mining is not: it goes on in the
/// app that opens next (`mining_goes_on_after_restart`). A window without a wallet that was
/// touched is somebody on the way to one.
fn takes_by_itself(moment: &Moment) -> bool {
    moment.automatic
        && moment.open_for >= UPDATE_NOT_BEFORE
        && !moment.sending
        && match moment.quiet_for {
            None => true,
            Some(quiet) => moment.has_wallet && quiet >= UPDATE_WAITS_FOR_QUIET,
        }
}

/// How long the app waits after `failed` tries in a row to take a newer version by itself
fn tries_update_again_after(failed: u32) -> Duration {
    UPDATE_TRIES_AGAIN.saturating_mul(1u32 << failed.saturating_sub(1).min(16)).min(UPDATE_WAITS_AT_MOST)
}

/// When a key or a button was last pressed in the window; never yet, in an app that just opened
static TOUCHED: Mutex<Option<Instant>> = Mutex::new(None);

/// How many times this app put `version` in its place by itself
fn tried_by_itself(dir: &Path, version: &str) -> u32 {
    let Ok(noted) = std::fs::read_to_string(dir.join(UPDATE_TRIED_FILE)) else { return 0 };
    match noted.split_once(' ') {
        Some((of, times)) if of == version => times.trim().parse().unwrap_or(UPDATE_TRIES),
        _ => 0,
    }
}

/// Notes one more such try
fn tries_by_itself(dir: &Path, version: &str) {
    let _ = std::fs::write(dir.join(UPDATE_TRIED_FILE), format!("{version} {}", tried_by_itself(dir, version).saturating_add(1)));
}

#[derive(Clone, Serialize)]
struct UpdateProgress {
    done: u64,
    /// Not known when the server does not say how large the file is
    total: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
struct MiningProgress {
    done: u32,
    /// Zero for a mining that goes on until it is stopped
    total: u32,
    /// Whether the mining waits for the node to have the chain: no work is done meanwhile
    waiting: bool,
    /// While this app's node fetches the chain: how much of it is here, from 0 to 1. Not known
    /// before anything says how long the chain is.
    fetched: Option<f32>,
    /// And how many seconds the rest will take, once there is a speed to go by
    left: Option<u32>,
}

/// How far this app's node is with fetching the chain, for the window
#[derive(Default)]
struct Fetching {
    /// What was here at earlier moments: when, how many headers, how many blocks
    seen: std::collections::VecDeque<(Instant, u64, u64)>,
    /// What was here when this fetching began: headers, blocks
    from: Option<(u64, u64)>,
}

impl Fetching {
    /// `length` is how many blocks the chain has by now, counted the way this node counts its own:
    /// said by a node that has the chain, or guessed from the age of this node's newest block.
    /// Without either nothing is said: the headers this node has are no measure, since a node far
    /// behind is given them a stretch at a time and has all of each stretch long before the end.
    ///
    /// The part that is told is the part of what was MISSING when the fetching began. Measured
    /// against the whole chain, a node that was away for some hours stands at 99% from the first
    /// second to the last.
    fn measure(&mut self, now: Instant, headers: u64, blocks: u64, length: Option<u64>) -> (Option<f32>, Option<u32>) {
        let Some(length) = length.map(|length| length.max(headers)).filter(|length| *length > 0) else {
            return (None, None);
        };
        self.seen.push_back((now, headers, blocks));
        while self.seen.len() > 2 && self.seen.front().is_some_and(|first| now.duration_since(first.0) > FETCHING_SPEED_OVER) {
            self.seen.pop_front();
        }
        let (headers_from, blocks_from) = *self.from.get_or_insert((headers.min(length), blocks.min(length)));
        // Nothing was missing: nothing is left of it
        let part = |count: u64, from: u64| match length.saturating_sub(from) {
            0 => 1.0,
            missing => (count.clamp(from, length) - from) as f32 / missing as f32,
        };
        let fetched = HEADERS_SHARE * part(headers, headers_from) + (1.0 - HEADERS_SHARE) * part(blocks, blocks_from);
        let (then, headers_then, blocks_then) = *self.seen.front().expect("pushed above");
        let passed = now.duration_since(then).as_secs_f64();
        if passed < 5.0 {
            return (Some(fetched), None);
        }
        let headers_speed = headers.saturating_sub(headers_then) as f64 / passed;
        let blocks_speed = blocks.saturating_sub(blocks_then) as f64 / passed;
        // Blocks come after the headers. Until the first are in, their speed is judged by the headers'.
        let blocks_speed = if blocks_speed > 0.0 { blocks_speed } else { headers_speed * BLOCKS_TO_HEADERS_SPEED };
        let (headers_left, blocks_left) = (length.saturating_sub(headers) as f64, length.saturating_sub(blocks) as f64);
        if blocks_speed <= 0.0 || (headers_left > 0.0 && headers_speed <= 0.0) {
            return (Some(fetched), None);
        }
        let left = if headers_left > 0.0 { headers_left / headers_speed } else { 0.0 } + blocks_left / blocks_speed;
        (Some(fetched), Some(left.min(u32::MAX as f64) as u32))
    }
}

/// What mines in this app, and what the network is doing right now: asked when the mining figures are opened
#[derive(Clone, Serialize)]
struct Miner {
    /// What was picked to mine with: "fastest", "processor" or the name of a graphics card
    with: String,
    /// The graphics cards of this computer, by their names
    cards: Vec<String>,
    /// The graphics card that mines, by its name; none while the processor does
    card: Option<String>,
    /// The processor's name, or empty when the system does not say
    processor: &'static str,
    /// How many of the processor's threads mine, and how many it has
    threads: usize,
    of_threads: usize,
    algorithm: &'static str,
    /// As in `MiningStats`, which brings newer ones while mining
    network_hashrate: Option<u64>,
    difficulty: Option<f64>,
    /// What a block pays, in coins, by the block this app last worked on. Not known before it has mined.
    reward: Option<f64>,
    /// Whether the app is mining right now: a page loaded anew under it starts from this
    mining: bool,
    /// Whether mining with no end was going on when the app started again for a newer version:
    /// the window then starts it again, once, as a press on "Start mining" would
    resumes: bool,
}

#[derive(Clone, Debug, Serialize)]
struct MiningStats {
    /// Hashes a second this app tried over the last second
    hashrate: f64,
    /// Hashes a second of all miners together, going by the newest blocks. Not known on a chain too short to tell.
    network_hashrate: Option<u64>,
    difficulty: Option<f64>,
    /// The graphics card that mines, by its name; none while the processor does. A card that was
    /// picked takes over some seconds into a mining, and this says when.
    card: Option<String>,
    /// What a block pays right now, in coins: the node writes it into every block it gives out to
    /// be worked on, by the chain's rules for that block (`earning::block_pays`). The screens take
    /// it from here and from nowhere else.
    reward: Option<f64>,
    /// The part of this mining's blocks that the chain pays, from 0 to 1: asked of the chain some
    /// seconds after each block (`earning::Blocks`). Not known until enough were asked about.
    kept: Option<f64>,
    /// Blocks a second this mining can expect to find (`earning::finds`)
    finds: f64,
    /// Coins a second it can expect: those blocks, the part of them that is paid, and what a block
    /// pays (`earning::expects`). The screens show this and work nothing out themselves. Not known
    /// before the app has worked on a block.
    earns: Option<f64>,
}

/// Whether the app that ran in this data folder before was mining with no end when it started
/// again for a newer version of itself. The note it left goes with the asking.
fn mining_was_going_on(dir: &Path) -> bool {
    std::fs::remove_file(dir.join(MINING_GOES_ON_FILE)).is_ok()
}

/// As `mining_was_going_on`, with the reward addresses the note holds: those a wallet with a
/// password made for the app that opens next (`Carried`). None for a wallet that opens by itself,
/// and none of another network or another kind than a wallet's private ones.
///
/// The same for a mining that was going on when the computer went off, if the computer opened
/// this app (`with_computer`): that note goes with the asking too, whoever opened the app.
fn mining_that_was_going_on(dir: &Path, network: NetworkType, with_computer: bool) -> (bool, Option<Arc<Carried>>) {
    let at_update = std::fs::read_to_string(dir.join(MINING_GOES_ON_FILE));
    let computer_went_off = std::fs::read_to_string(dir.join(MINING_ON_FILE)).ok().filter(|_| with_computer);
    let _ = std::fs::remove_file(dir.join(MINING_ON_FILE));
    let was_going_on = mining_was_going_on(dir) || computer_went_off.is_some();
    let noted = at_update.ok().or(computer_went_off).unwrap_or_default();
    let addresses: Vec<kaspa_addresses::Address> = noted
        .lines()
        .filter_map(|line| kaspa_addresses::Address::try_from(line).ok())
        .filter(|address| address.prefix == kaspa_addresses::Prefix::from(network) && address.version == kaspa_addresses::Version::Shielded)
        .collect();
    let carried = (!addresses.is_empty()).then(|| Arc::new(Carried { addresses, next: AtomicUsize::new(0), wallet: OnceLock::new() }));
    (was_going_on, carried.filter(|_| was_going_on))
}

/// Whether it is the computer that opened this app, at its user's sign-in
fn started_with_computer() -> bool {
    std::env::args().any(|arg| arg == WITH_COMPUTER)
}

/// How many reward addresses a wallet with a password makes for the app that opens next. That app
/// names each of them for an hour (`REWARD_ADDRESS_KEPT`), so it mines for some twelve weeks with
/// its wallet shut before an address is named a second time, which would tell that the blocks of
/// the two hours are one miner's.
const REWARD_ADDRESSES_CARRIED: usize = 2_000;

/// Reward addresses a wallet with a password made before the app started again for a newer
/// version of itself. That app comes up with the wallet shut, and making an address takes a key
/// that is behind the password. The key itself does not cross the restart: whoever reads it sees
/// what the wallet receives. An address shows nobody anything.
struct Carried {
    addresses: Vec<kaspa_addresses::Address>,
    /// How many of them a mining has named: it moves on to the next, and after the last to the first again
    next: AtomicUsize,
    /// The wallet's own maker of addresses, from the moment its password is typed
    wallet: OnceLock<dahba_wallet::RewardAddresses>,
}

/// Where the rewards of a mining go, and the address its blocks name for the time being. Rewards
/// are added up by address and paid out every ten minutes, so the blocks name one address for an
/// hour and are paid one coin a payout, and not a new one each and a coin a block.
struct Rewards {
    from: RewardsFrom,
    kept: dahba_wallet::KeptAddress<kaspa_addresses::Address>,
}

enum RewardsFrom {
    /// To the wallet that was open when it began: a private address of its own
    Wallet(dahba_wallet::RewardAddresses),
    /// To a wallet nobody has opened since the app started again
    Carried(Arc<Carried>),
}

impl Rewards {
    fn wallet(wallet: dahba_wallet::RewardAddresses) -> Self {
        Self { from: RewardsFrom::Wallet(wallet), kept: Default::default() }
    }

    fn carried(carried: Arc<Carried>) -> Self {
        Self { from: RewardsFrom::Carried(carried), kept: Default::default() }
    }

    /// The address the next block names
    fn next(&self) -> kaspa_addresses::Address {
        self.next_at(Instant::now())
    }

    /// The same for a block made at `now`
    fn next_at(&self, now: Instant) -> kaspa_addresses::Address {
        self.kept.get_at(now, || match &self.from {
            RewardsFrom::Wallet(wallet) => wallet.next(),
            RewardsFrom::Carried(carried) => match carried.wallet.get() {
                Some(wallet) => wallet.next(),
                None => carried.addresses[carried.next.fetch_add(1, Ordering::Relaxed) % carried.addresses.len()].clone(),
            },
        })
    }

    /// Addresses for the app that opens next, none of them named by a block yet where that can be
    fn to_carry(&self) -> Vec<kaspa_addresses::Address> {
        match &self.from {
            RewardsFrom::Wallet(wallet) => wallet.many(REWARD_ADDRESSES_CARRIED),
            RewardsFrom::Carried(carried) => match carried.wallet.get() {
                Some(wallet) => wallet.many(REWARD_ADDRESSES_CARRIED),
                None => {
                    let from = carried.next.load(Ordering::Relaxed) % carried.addresses.len();
                    carried.addresses[from..].iter().chain(&carried.addresses[..from]).cloned().collect()
                }
            },
        }
    }
}

/// Everything the window can ask for. The commands below only pass requests on to these methods.
struct App {
    dir: PathBuf,
    node: Node,
    session: AsyncMutex<Option<Session>>,
    /// The network the app runs: the main one, or the test network that lives on this machine only
    network: NetworkType,
    /// How many blocks behind the newest one the wallet reads while blocks arrive: a few seconds'
    /// worth on the main network, none where blocks only come when asked for
    behind: u64,
    mining: AtomicBool,
    /// Whether the mining that is going on has no end, as a press on "Start mining" asks for
    mines_on: AtomicBool,
    /// Whether such a mining was going on when the app last started again for a newer version of
    /// itself, and was not started again since (see `MINING_GOES_ON_FILE`)
    resumes: AtomicBool,
    /// The reward addresses that app left for a wallet with a password, until the password is typed
    carried: Mutex<Option<Arc<Carried>>>,
    /// Where the rewards of the mining that is going on go
    rewards: Mutex<Option<Arc<Rewards>>>,
    /// Set to stop the mining that is going on, and what wakes it up to see that
    stop_mining: Arc<AtomicBool>,
    stopped_mining: Notify,
    /// How many times the work on a block was given up because a newer block had come
    gave_up_for_newer: AtomicU64,
    /// What a block pays, in the smallest units, as the node wrote it into the block this app
    /// last worked on (`earning::block_pays`). Zero until it has worked on one.
    block_pays: AtomicU64,
    /// The blocks of the mining that is going on, and what the chain made of them
    blocks: Mutex<earning::Blocks>,
    /// The network's always-on node, which the app mines through while its own node fetches the
    /// chain. None on a network that is this app's own.
    server_address: Option<server::Address>,
    /// The connection to it, made when it is first needed and dropped when the mining ends
    server: Arc<AsyncMutex<Option<Arc<server::Server>>>>,
    /// When it last could not be reached or would not serve
    server_failed: Mutex<Option<Instant>>,
    /// Set while the wallet reads and pays through the network's node, because this app's own
    /// node is still fetching the chain (see `asked`)
    through_server: AtomicBool,
    /// When the network's node was last found to be no further than this app's own
    server_no_better: Mutex<Option<Instant>>,
    /// When the node last gave nothing for the notes the wallet lacks (see `App::fetch_memos`)
    memos_failed: Mutex<Option<Instant>>,
    /// Whether this app's node holds the chain from its first block, and when it said so (see
    /// `own_node_is_whole`). That it does not is kept for as long as the app runs.
    whole: Mutex<Option<(bool, Instant)>>,
    /// The blue score of the network's newest block, as that node named it when the wallet last read through it
    server_newest: AtomicU64,
    /// Set while the network's node, itself with the network, does not have in its chain a block
    /// that was this app's newest seconds ago: this app's node has gone on apart from the others
    apart: Arc<AtomicBool>,
    /// Whether that is being asked just now
    asking_of_our_blocks: Arc<AtomicBool>,
    /// How far the network's node said the chain goes when it was last asked of this app's blocks
    /// (the count every node agrees on). Zero until it has said so in this mining.
    server_chain: Arc<AtomicU64>,
    /// Set while the app mines through the network's node and its own node has neither had the
    /// chain nor fetched it for `OUT_OF_STEP_AT_MOST`
    out_of_step: AtomicBool,
    /// How many hashes the mining has tried since the app started
    hashes: Arc<AtomicU64>,
    /// Whether the wallet combines the pieces of its private balance by itself (a setting, on at first)
    auto_combine: AtomicBool,
    /// Whether a proof for a background combining is being made
    combining: AtomicBool,
    /// The last background combining that was sent, and when: the next one waits for it to land
    last_combine: Mutex<Option<(Plan, Instant)>>,
    /// The payment the open form is of, proven while the form is still read (see [`Ahead`])
    ahead: Mutex<Option<Arc<Ahead>>>,
    /// The same for the first transaction of a token's payment that takes a proof
    token_ahead: Mutex<Option<Arc<TokenAhead>>>,
    coins_ahead: Mutex<Option<Arc<CoinsAhead>>>,
    /// A payment is being sent: nothing is proven ahead meanwhile, least of all that payment again
    sending: AtomicBool,
    /// For a test: the node takes this many more transactions and turns down every one after
    #[cfg(test)]
    takes_more: Mutex<Option<usize>>,
    /// The payments handed to the node that the wallet has not read yet: the node says when the
    /// chain has taken one in
    handed: Mutex<Handed>,
    /// Until when the background combining rests, and how many of its transactions in a row the
    /// node turned down (see `rest_after_combining` and `rest_after_refusals`)
    combine_rests: Mutex<(Option<Instant>, u32)>,
    /// Set when the app is closing or starting again: the wallet stops reading the chain
    closing: AtomicBool,
    /// The seed phrases made in this run, each with the network's newest block when it was made,
    /// once that is known: a wallet made from one has nothing to read of before (`Wallet::made_new`)
    made: Mutex<Vec<(String, Option<kaspa_rpc_core::RpcHash>)>>,
    /// Since when this node, being with the network, has not known the block a new wallet is to begin under
    made_unknown_since: Mutex<Option<Instant>>,
    /// For the tests: wallets look for no tokens, as on the main network (`Wallet::without_tokens`)
    #[cfg(test)]
    no_tokens: AtomicBool,
    /// How many notes a wallet keeps (`AWAKE_AT_MOST`, which a test sets lower)
    awake_at_most: AtomicUsize,
    /// Set once the wallet file is known to need a password, so that opening it without one is tried only once
    asks_password: AtomicBool,
    /// Told when a wallet was just opened, so that it is brought up to date at once
    opened: Notify,
    /// Whether the app asks by itself if there is a newer version (a setting, on at first)
    check_updates: AtomicBool,
    /// What was picked to mine with: "fastest", "processor" or the name of a graphics card
    mine_with: Mutex<String>,
    /// Whether the app runs the public test network (a setting, off at first), also the next
    /// time it starts. `network` is what this one runs.
    test_network: AtomicBool,
    /// The newer version that was found, if any
    update: Mutex<Option<Newer>>,
    /// Whether a newer version is being fetched and installed
    updating: AtomicBool,
}

impl App {
    fn start(dir: PathBuf, network: NetworkType) -> Self {
        let node = Node::start(&dir, network);
        Self::with_node(dir, network, node)
    }

    fn with_node(dir: PathBuf, network: NetworkType, node: Node) -> Self {
        // Read once: an app that is closed before it mined again does not mine at the start after
        let (resumes, carried) = mining_that_was_going_on(&dir, network, started_with_computer());
        Self {
            network,
            behind: if matches!(network, NetworkType::Mainnet | NetworkType::Testnet) { MAIN_NETWORK_STAYS_BEHIND } else { 0 },
            session: AsyncMutex::new(None),
            mining: AtomicBool::new(false),
            mines_on: AtomicBool::new(false),
            resumes: AtomicBool::new(resumes),
            carried: Mutex::new(carried),
            rewards: Mutex::new(None),
            stop_mining: Arc::new(AtomicBool::new(false)),
            stopped_mining: Notify::new(),
            gave_up_for_newer: AtomicU64::new(0),
            block_pays: AtomicU64::new(0),
            blocks: Mutex::new(earning::Blocks::default()),
            // Each public network has an always-on node of its own to ask. A miner's blocks reach
            // it through Tor one at a time, about six a second (December 5, 2026, on the test
            // network: nine a second were made, and the server was a minute behind), so the app
            // has to be able to ask whether they got there.
            //
            // A copy that is given one node to stay with asks it too. Its one line can be gone
            // for long, and the chain it then lacks takes long to come in: without a node to ask
            // it would mine nothing all that while, or go on alone on an end the network had left.
            server_address: match network {
                NetworkType::Mainnet => Some(server::MAIN_NETWORK),
                NetworkType::Testnet => Some(server::TEST_NETWORK),
                _ => None,
            },
            server: Arc::new(AsyncMutex::new(None)),
            server_failed: Mutex::new(None),
            through_server: AtomicBool::new(false),
            server_no_better: Mutex::new(None),
            memos_failed: Mutex::new(None),
            whole: Mutex::new(None),
            server_newest: AtomicU64::new(0),
            apart: Arc::new(AtomicBool::new(false)),
            asking_of_our_blocks: Arc::new(AtomicBool::new(false)),
            server_chain: Arc::new(AtomicU64::new(0)),
            out_of_step: AtomicBool::new(false),
            hashes: Arc::new(AtomicU64::new(0)),
            auto_combine: AtomicBool::new(Settings::load(&dir).auto_combine),
            combining: AtomicBool::new(false),
            last_combine: Mutex::new(None),
            ahead: Mutex::new(None),
            token_ahead: Mutex::new(None),
            coins_ahead: Mutex::new(None),
            sending: AtomicBool::new(false),
            #[cfg(test)]
            takes_more: Mutex::new(None),
            handed: Mutex::new(Handed::default()),
            asks_password: AtomicBool::new(false),
            opened: Notify::new(),
            check_updates: AtomicBool::new(Settings::load(&dir).check_updates),
            mine_with: Mutex::new({
                let picked = Settings::load(&dir).mine_with;
                mine_with(&picked);
                picked
            }),
            test_network: AtomicBool::new(Settings::load(&dir).test_network),
            update: Mutex::new(None),
            updating: AtomicBool::new(false),
            combine_rests: Mutex::new((None, 0)),
            closing: AtomicBool::new(false),
            made: Mutex::new(Vec::new()),
            made_unknown_since: Mutex::new(None),
            #[cfg(test)]
            no_tokens: AtomicBool::new(false),
            awake_at_most: AtomicUsize::new(AWAKE_AT_MOST),
            node,
            dir,
        }
    }

    async fn open(&self, mut wallet: Wallet, vault: Vault, has_password: bool) {
        // A mining that went on with addresses made before the app started again has the
        // wallet's own from here on
        if let Some(carried) = self.carried.lock().unwrap().take() {
            let _ = carried.wallet.set(wallet.reward_addresses());
        }
        self.goes_back_to_settled(&mut wallet, &vault);
        let check = self.second_of(&mut wallet, &vault);
        *self.session.lock().await = Some(Session::new(wallet, vault, has_password, self.behind, check));
        self.opened.notify_one();
    }

    fn wallet_path(&self) -> PathBuf {
        self.dir.join(WALLET_FILE)
    }

    /// The wallet of a seed phrase on this app's network
    fn wallet_of(&self, phrase: &str, state: State) -> Result<Wallet, dahba_wallet::Error> {
        #[cfg(test)]
        let wallet = match self.no_tokens.load(Ordering::SeqCst) {
            true => Wallet::new_without_tokens(phrase, self.network, state),
            false => Wallet::new(phrase, self.network, state),
        };
        #[cfg(not(test))]
        let wallet = Wallet::new(phrase, self.network, state);
        let mut wallet = wallet?;
        // One that kept a note for every block it mined keeps the ones worth the most from here on
        let turned = wallet.count_past(Some(self.awake_at_most.load(Ordering::Relaxed)));
        if turned > 0 {
            info!("The wallet held more mined coins than it keeps ready to pay: {turned} of them are counted from here on");
        }
        Ok(wallet)
    }

    fn made_path(&self) -> PathBuf {
        self.dir.join(MADE_FILE)
    }

    /// The block a wallet made on this computer is to begin under on this network, if it was
    /// noted and the wallet has not begun yet
    fn read_made(&self) -> Option<kaspa_rpc_core::RpcHash> {
        let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(self.made_path()).ok()?).ok()?;
        (kept.get("network")?.as_str()? == self.network.to_string()).then_some(())?;
        kept.get("block")?.as_str()?.parse().ok()
    }

    /// The network's newest block, as far as this app can tell: its own node's when that is with
    /// the network, else the one the network's always-on node names, else its own node's all the
    /// same (older, and as good a place to begin: it was there before whatever asks).
    async fn newest_of_network(&self) -> Option<kaspa_rpc_core::RpcHash> {
        let own = || async { self.node.rpc.get_sink().await.ok().map(|sink| sink.sink) };
        if !self.tip_is_old().await {
            return own().await;
        }
        let theirs = async {
            let address = self.server_address.as_ref()?;
            let server = {
                let mut held = self.server.lock().await;
                if server::Server::standing(&mut held).is_none() {
                    *held = server::Server::connect(address, self.network).await.ok().map(Arc::new);
                }
                held.clone()?
            };
            let rpc = server.rpc();
            // Whether that node is itself with the network does not matter: a block it names
            // was there before the phrase, and that is all this takes
            match tokio::time::timeout(SERVER_ANSWERS_WITHIN, rpc.get_sink()).await {
                Ok(Ok(sink)) => Some(sink.sink),
                _ => None,
            }
        };
        match theirs.await {
            Some(newest) => Some(newest),
            None => own().await,
        }
    }

    /// A new seed phrase. The network's newest block of about this moment is to be noted with it
    /// (`note_where_made`, which whoever calls this starts): a wallet made from the phrase has
    /// nothing to read of before, and begins there (`create_wallet`).
    fn new_seed_phrase(&self, words: usize) -> CommandResult<String> {
        let phrase = new_phrase(words).map_err(text)?;
        self.made.lock().unwrap().push((phrase.clone(), None));
        Ok(phrase)
    }

    /// Notes the network's newest block for the phrases made here that have none yet
    async fn note_where_made(&self) {
        if self.made.lock().unwrap().iter().all(|made| made.1.is_some()) {
            return;
        }
        let Some(newest) = self.newest_of_network().await else { return };
        for made in self.made.lock().unwrap().iter_mut() {
            made.1.get_or_insert(newest);
        }
    }

    fn cache_path(&self) -> PathBuf {
        self.dir.join(match self.network {
            NetworkType::Simnet => TEST_CACHE_FILE,
            NetworkType::Testnet => TESTNET_CACHE_FILE,
            _ => CACHE_FILE,
        })
    }

    /// One of three files, by this app's network (as `cache_path`)
    fn file_of(&self, files: [&str; 3]) -> PathBuf {
        self.dir.join(match self.network {
            NetworkType::Simnet => files[1],
            NetworkType::Testnet => files[2],
            _ => files[0],
        })
    }

    /// Saves what the wallet has read. Returns what that cost: how long it took, and how many bytes.
    fn save_cache(&self, session: &Session) -> (Duration, usize) {
        let started = Instant::now();
        // The spends first: what is saved of them has to cover every block the saved wallet has read
        if session.check.is_some() {
            self.save_spends(session);
        }
        let Ok(bytes) = bincode::serialize(&session.wallet.state) else { return Default::default() };
        let _ = write_whole(&self.cache_path(), &session.vault.seal(&bytes));
        (started.elapsed(), bytes.len())
    }

    /// Saves what the wallet has read and what its second wallet has: as the wallet locks, the
    /// app closes or goes over to another network
    fn save_all(&self, session: &Session) {
        // A settled state that is of no use any more does not outlast this run, nor stand
        // beside what is saved now
        let path = self.file_of(SETTLED_FILES);
        if session.wallet.saved_is_stale() {
            let _ = std::fs::remove_file(&path);
        }
        self.save_cache(session);
        if let Some(check) = &session.check {
            let _ = self.save_check(&session.vault, &check.wallet);
        }
        // The settled state as well, where there is a newer one than was written, however
        // lately that was: the next start then goes back a minute and not twenty
        if let Some((blue_score, bytes)) = session.wallet.settled(SETTLED_UNDER)
            && session.settled.is_none_or(|(written, ..)| blue_score > written)
        {
            let _ = write_whole(&path, &session.vault.seal(&bytes.bytes()));
        }
    }

    /// Saves what the second wallet has read (see `Check`). Returns what that cost, as `save_cache` does.
    fn save_check(&self, vault: &Vault, check: &Wallet) -> std::io::Result<(Duration, usize)> {
        let started = Instant::now();
        let bytes = bincode::serialize(&check.state).map_err(std::io::Error::other)?;
        write_whole(&self.file_of(CHECK_FILES), &vault.seal(&bytes))?;
        Ok((started.elapsed(), bytes.len()))
    }

    /// Saves the nullifiers the wallet on screen keeps while its second wallet reads
    fn save_spends(&self, session: &Session) {
        let spends = match session.wallet.spends() {
            Some(spends) => Spends::Kept(spends.iter().copied().collect()),
            None => Spends::TooMany,
        };
        if let Ok(bytes) = bincode::serialize(&spends) {
            let _ = write_whole(&self.file_of(SPENDS_FILES), &session.vault.seal(&bytes));
        }
    }

    /// The second wallet of a wallet that was passing over when it was last saved, with the
    /// wallet on screen told again what it keeps for it. A file of the second wallet that is
    /// there and cannot be read still says that rewards were passed over: they are then looked
    /// for from the first block. Without the spends that go with it, the wallet on screen reads
    /// again what it passed over, a matter of seconds, and keeps them this time.
    fn second_of(&self, wallet: &mut Wallet, vault: &Vault) -> Option<Wallet> {
        let file = std::fs::read(self.file_of(CHECK_FILES)).ok()?;
        let state: State = vault.unseal(&file).ok().and_then(|bytes| bincode::deserialize(&bytes).ok()).unwrap_or_default();
        let spends = std::fs::read(self.file_of(SPENDS_FILES)).ok();
        match spends.and_then(|file| vault.unseal(&file).ok()).and_then(|bytes| bincode::deserialize(&bytes).ok()) {
            Some(Spends::Kept(spends)) => wallet.keep_spends(Some(spends.into_iter().collect())),
            Some(Spends::TooMany) => {}
            None => {
                wallet.read_again();
                wallet.keep_spends(Some(Default::default()));
            }
        }
        Some(wallet.beside(state))
    }

    /// The same for a wallet that follows the chain, which saves no more often than a save's cost
    /// allows (see `between_saves`)
    fn save_if_due(&self, session: &mut Session) {
        // Before anything is saved: a settled state of another reading never stands beside
        // what this one saves
        self.drop_stale_settled(session);
        let (took, bytes) = session.save_cost;
        // Twice the bytes: the settled state is written beside it, as much again, and the two
        // share what the disk is given
        if session.saved.elapsed() >= between_saves(CACHE_INTERVAL, took, bytes.saturating_mul(2)) {
            session.save_cost = self.save_cache(session);
            session.saved = Instant::now();
        }
        self.save_settled_if_due(session);
    }

    /// Tells the wallet where to read back the settled state of an earlier run of the app (see
    /// `SETTLED_FILES`), for when it has to go back and has nothing put aside. A wallet that
    /// has read nothing has no use for one: what is there was read another way.
    fn goes_back_to_settled(&self, wallet: &mut Wallet, vault: &Vault) {
        let path = self.file_of(SETTLED_FILES);
        if wallet.state.cursor.is_none() {
            let _ = std::fs::remove_file(&path);
        }
        let vault = vault.clone();
        let read = move || {
            let written = std::fs::read(&path).ok().and_then(|file| vault.unseal(&file).ok())?;
            dahba_wallet::Kept::read(&written, &State::default()).map(Arc::new)
        };
        wallet.go_back_to_saved(Box::new(read));
    }

    /// Throws away the settled state that was written down when the wallet says it is of no
    /// use any more (`Wallet::saved_is_stale`), and says in the log why the wallet stepped back
    /// in what it had read, whenever it did
    fn drop_stale_settled(&self, session: &mut Session) {
        for step in session.wallet.stepped_back() {
            match step.to {
                0 if session.wallet.begins_where_made() || session.wallet.passes_to_where_made() => {
                    info!("The wallet is taken to where it was made once more, it had read to {}: {}", step.from, step.why)
                }
                0 => warn!("The wallet reads the whole chain again, it had read to {}: {}", step.from, step.why),
                to => info!("The wallet stepped back from {} to {to}: {}", step.from, step.why),
            }
        }
        if session.wallet.saved_is_stale() {
            let _ = std::fs::remove_file(self.file_of(SETTLED_FILES));
            session.wallet.forget_saved();
            session.settled = None;
        }
    }

    /// Writes down a state of the wallet from deep in the chain (`Wallet::settled`) when there
    /// is a newer one, no more often than its cost allows
    fn save_settled_if_due(&self, session: &mut Session) {
        let path = self.file_of(SETTLED_FILES);
        let Session { wallet, vault, settled, .. } = session;
        let Some((blue_score, saved)) = wallet.settled(SETTLED_UNDER) else { return };
        let due = settled.is_none_or(|(written, at, (took, bytes))| {
            blue_score > written && at.elapsed() >= between_saves(SETTLED_INTERVAL, took, bytes.saturating_mul(2))
        });
        if due {
            let started = Instant::now();
            if write_whole(&path, &vault.seal(&saved.bytes())).is_ok() {
                *settled = Some((blue_score, Instant::now(), (started.elapsed(), saved.len())));
            }
        }
    }

    /// Saves what the wallet has read as the app closes, if the wallet is free within
    /// `CLOSING_WAITS`. Never waits longer: an app that is closing must close. For the thread the
    /// app's windows run on, which cannot wait the way a command does.
    fn save_at_closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let started = Instant::now();
        loop {
            if let Ok(session) = self.session.try_lock() {
                if let Some(session) = session.as_ref() {
                    self.save_all(session);
                }
                return;
            }
            if started.elapsed() >= CLOSING_WAITS {
                warn!("The wallet was busy as the app closed: what it read since its last save is read again next time");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// What the wallet already read from the chain, if it was saved and still opens
    fn load_cache(&self, vault: &Vault) -> State {
        for old in OLD_CACHE_FILES {
            let _ = std::fs::remove_file(self.dir.join(old));
        }
        std::fs::read(self.cache_path())
            .ok()
            .and_then(|file| vault.unseal(&file).ok())
            .and_then(|bytes| bincode::deserialize(&bytes).ok())
            .unwrap_or_default()
    }

    async fn status(&self) -> Status {
        // The first thing the window asks, so this line in the log tells that the window is up
        info!("The window asked whether there is a wallet");
        self.wallet_status().await
    }

    /// Whether there is a wallet and whether it is open. One without a password is opened here.
    async fn wallet_status(&self) -> Status {
        let has_wallet = self.wallet_path().exists();
        let mut session = self.session.lock().await;
        // A wallet without a password opens by itself. Whether it has one is found by trying.
        if session.is_none() && has_wallet && !self.asks_password.load(Ordering::SeqCst) {
            match self.read_wallet("") {
                Ok((mut wallet, vault)) => {
                    self.goes_back_to_settled(&mut wallet, &vault);
                    let check = self.second_of(&mut wallet, &vault);
                    *session = Some(Session::new(wallet, vault, false, self.behind, check));
                    self.opened.notify_one();
                }
                Err(_) => self.asks_password.store(true, Ordering::SeqCst),
            }
        }
        Status {
            has_wallet,
            unlocked: session.is_some(),
            has_password: session.as_ref().map_or(has_wallet, |session| session.has_password),
            replaces: true,
            memos: true,
        }
    }

    /// Creates the wallet file from a seed phrase (new or being restored) and unlocks it.
    /// The password may be left empty: the wallet then opens by itself on this computer.
    async fn create_wallet(&self, phrase: String, password: String) -> CommandResult<()> {
        if self.wallet_path().exists() {
            return Err("This computer already has a wallet.".into());
        }
        self.make_wallet(phrase, password).await
    }

    /// The same, in the place of the wallet that is here: for a password that was forgotten, which
    /// nothing can bring back. The wallet that was here is gone from this computer, and only its
    /// seed phrase reaches its coins again. Nothing of it is touched before the new one is known
    /// to be good: a phrase or a password that is turned down leaves it as it was.
    async fn replace_wallet(&self, phrase: String, password: String) -> CommandResult<()> {
        self.make_wallet(phrase, password).await
    }

    async fn make_wallet(&self, phrase: String, password: String) -> CommandResult<()> {
        if !password.is_empty() && password.chars().count() < 8 {
            return Err("Use a password of at least 8 characters, or none.".into());
        }
        let mut wallet = self.wallet_of(&phrase, State::default()).map_err(text)?;
        // A phrase this app made itself: the wallet begins where the chain was then. Any other
        // phrase is one being restored, and reads everything. A phrase that has not heard yet
        // where the chain is waits for it now, while the wallet does not exist and has shown its
        // addresses to nobody.
        let made_here = || self.made.lock().unwrap().iter().find(|(made, _)| made.split_whitespace().eq(phrase.split_whitespace())).map(|made| made.1);
        if made_here() == Some(None) {
            let _ = tokio::time::timeout(MADE_WAIT, self.note_where_made()).await;
        }
        let made = made_here().flatten();
        if let Some(newest) = made {
            wallet.made_new(newest);
        }
        let vault = Vault::create(&password);
        let file = serde_json::to_vec(&WalletFile { phrase }).map_err(text)?;
        // A wallet that was here until now has no more part in this app: what mined for it stops
        // (and does not start again by itself), a payment of its that was being proven is
        // dropped, and what it read is not saved
        self.resumes.store(false, Ordering::SeqCst);
        self.carried.lock().unwrap().take();
        if self.mining.load(Ordering::SeqCst) {
            self.stop_mining();
        }
        self.drop_ahead();
        *self.last_combine.lock().unwrap() = None;
        self.session.lock().await.take();
        write_whole(&self.wallet_path(), &vault.seal(&file)).map_err(text)?;
        for cache in [CACHE_FILE, TEST_CACHE_FILE, TESTNET_CACHE_FILE] {
            let _ = std::fs::remove_file(self.dir.join(cache));
        }
        // On every network: a second wallet's file that is there says that rewards were passed over
        for kept in CHECK_FILES.into_iter().chain(SPENDS_FILES).chain(SETTLED_FILES) {
            let _ = std::fs::remove_file(self.dir.join(kept));
        }
        // Kept beside the wallet until it has begun: this app's node may take long to fetch the
        // chain, and the app may be closed meanwhile
        let _ = std::fs::remove_file(self.made_path());
        if let Some(newest) = made.filter(|_| wallet.begins_where_made()) {
            let kept = serde_json::json!({ "network": self.network.to_string(), "block": newest.to_string() });
            let _ = write_whole(&self.made_path(), kept.to_string().as_bytes());
        }
        self.made.lock().unwrap().clear();
        self.asks_password.store(!password.is_empty(), Ordering::SeqCst);
        self.open(wallet, vault, !password.is_empty()).await;
        Ok(())
    }

    /// Opens the wallet file. Only someone who knows the password gets the seed phrase out of it.
    fn read_phrase(&self, password: &str) -> CommandResult<(Vault, String)> {
        let file = std::fs::read(self.wallet_path()).map_err(|_| "There is no wallet on this computer yet.".to_string())?;
        let (vault, contents) = Vault::open(password, &file).map_err(text)?;
        let WalletFile { phrase } = serde_json::from_slice(&contents).map_err(|_| "The wallet file is damaged.".to_string())?;
        Ok((vault, phrase))
    }

    /// The wallet in the wallet file, with what it already read from the chain
    /// A wallet that was made on this computer and has read nothing yet is still to begin where
    /// the chain was then
    fn made_as_noted(&self, mut wallet: Wallet) -> Wallet {
        if wallet.state.cursor.is_none()
            && let Some(newest) = self.read_made()
        {
            wallet.made_new(newest);
        }
        wallet
    }

    fn read_wallet(&self, password: &str) -> CommandResult<(Wallet, Vault)> {
        let (vault, phrase) = self.read_phrase(password)?;
        let wallet = self.made_as_noted(self.wallet_of(&phrase, self.load_cache(&vault)).map_err(text)?);
        Ok((wallet, vault))
    }

    /// The wallet in the wallet file on this app's network, opened with the key of a wallet that
    /// is open already: at a switch of networks, which asks for no password
    fn read_wallet_open(&self, vault: Vault) -> CommandResult<(Wallet, Vault)> {
        let file = std::fs::read(self.wallet_path()).map_err(text)?;
        let WalletFile { phrase } = serde_json::from_slice(&vault.unseal(&file).map_err(text)?).map_err(text)?;
        let wallet = self.made_as_noted(self.wallet_of(&phrase, self.load_cache(&vault)).map_err(text)?);
        Ok((wallet, vault))
    }

    async fn unlock(&self, password: String) -> CommandResult<()> {
        let (wallet, vault) = self.read_wallet(&password)?;
        self.open(wallet, vault, !password.is_empty()).await;
        Ok(())
    }

    /// Locks the wallet. One without a password has nothing to lock it with, so it stays open.
    async fn lock(&self) {
        self.drop_ahead();
        let mut session = self.session.lock().await;
        if session.as_ref().is_some_and(|session| session.has_password)
            && let Some(session) = session.take()
        {
            self.save_all(&session);
        }
    }

    /// What the second wallet has found so far that the wallet on screen does not hold (see
    /// `Check`): mined coins, which show in the balance as they are counted. Not before the
    /// wallet on screen has read up to the newest block, which is what makes the number exact.
    fn found(session: &Session) -> u64 {
        let found = session.check.as_ref().filter(|_| session.read_to.is_some()).and_then(|check| session.wallet.found_beside(&check.wallet));
        found.unwrap_or(0)
    }

    async fn overview(&self) -> CommandResult<Overview> {
        let info = self.node.rpc.get_block_dag_info().await.map_err(text)?;
        let peers = self.node.rpc.get_connected_peer_info().await.map(|peers| peers.peer_info.len()).unwrap_or(0);
        let own_newest = self.node.rpc.get_sink_blue_score().await.map_err(text)?;
        // A wallet that reads through the network's node is as far as the network is, whatever
        // this app's own node has fetched so far
        let through = self.through_server.load(Ordering::SeqCst);
        let newest = if through { self.server_newest.load(Ordering::SeqCst).max(own_newest) } else { own_newest };
        // A node that joins the others first fetches the chain from them. Until it has it, the
        // wallet has read what is here and not what is there: its figures are not yet the wallet's.
        let fetching = self.node.joins && !through && !self.has_the_chain().await;
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let wallet = &session.wallet;
        let mut balance = wallet.balance();
        // The mined coins counted so far behind the screen are the wallet's too
        balance.private = balance.private.saturating_add(Self::found(session));
        // The wallet is up to date when it has read the node's newest block. Where it stays behind
        // on purpose, it is while it has lately read all there was for it to read.
        let up_to_date = match self.behind {
            0 if !through => wallet.state.cursor == Some(info.sink),
            _ => {
                let behind_after = if through { BEHIND_AFTER_THROUGH_SERVER } else { BEHIND_AFTER };
                session.read_to.is_some_and(|read_to| newest.saturating_sub(read_to) <= behind_after)
            }
        };
        Ok(Overview {
            total: format_amount(balance.public.saturating_add(balance.private)),
            public: format_amount(balance.public),
            public_spendable: format_amount(balance.public_spendable),
            private: format_amount(balance.private),
            private_spendable: format_amount(balance.private_spendable),
            private_pieces: wallet.private_pieces(),
            pieces_per_payment: MAX_SPENDS,
            counted_only: wallet.counted_only(),
            auto_combine: self.auto_combine.load(Ordering::Relaxed),
            combining: self.combining.load(Ordering::Relaxed),
            public_address: wallet.public_address().to_string(),
            private_address: wallet.private_address(),
            activity: wallet.state.recent_payments(RECENT_PAYMENTS).into_iter().map(|line| ActivityRow::of(&wallet.state, line)).collect(),
            network: match self.network {
                NetworkType::Simnet => "Local testnet",
                NetworkType::Testnet => "Testnet",
                _ => "Mainnet",
            },
            test: self.network == NetworkType::Simnet,
            test_network: match self.network {
                NetworkType::Mainnet => Some(false),
                NetworkType::Testnet => Some(true),
                _ => None,
            },
            blocks: info.block_count,
            peers,
            // A network of this computer alone has nothing to read before its first block is made
            up_to_date: !fetching && (up_to_date || (info.block_count == 0 && !self.node.joins)),
            read_part: (!fetching && newest > 0).then(|| (wallet.state.blue_score as f64 / newest as f64).min(1.0)),
            checking_part: session.check.as_ref().filter(|_| !fetching && newest > 0).map(|check| (check.wallet.state.blue_score as f64 / newest as f64).min(1.0)),
            landed: self.handed.lock().unwrap().landed(),
        })
    }

    /// The newest `limit` lines of the wallet's history of the kinds named, or of every kind
    async fn transactions(&self, kinds: Vec<String>, limit: usize) -> CommandResult<Transactions> {
        let session = self.session.lock().await;
        Ok(history_rows(&session.as_ref().ok_or(LOCKED)?.wallet.state, &kinds, limit))
    }

    async fn new_public_address(&self) -> CommandResult<String> {
        let mut session = self.session.lock().await;
        let session = session.as_mut().ok_or(LOCKED)?;
        let address = session.wallet.next_public_address().map_err(text)?.to_string();
        self.save_cache(session);
        Ok(address)
    }

    async fn new_private_address(&self) -> CommandResult<String> {
        let mut session = self.session.lock().await;
        let session = session.as_mut().ok_or(LOCKED)?;
        let address = session.wallet.next_private_address();
        self.save_cache(session);
        Ok(address)
    }

    /// Works out a payment, as one transaction or as several. No address means the wallet's own
    /// other balance. `memo`: the note that goes with it.
    async fn plan(&self, wallet: &Wallet, from: &str, to: Option<&str>, memo: Option<&str>, amount: &str) -> CommandResult<Vec<Plan>> {
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let destination = match to {
            Some(address) => wallet.parse_destination(address).map_err(text)?,
            None => wallet.own_destination(source),
        };
        let destination = destination.saying(memo.unwrap_or_default()).map_err(text)?;
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        let feerate = self.feerate().await?;
        wallet.plan_all(source, destination, amount, feerate).map_err(text)
    }

    /// Works out a payment to an address as `plan` does, and what the wallet's other balance
    /// sends over first where the one picked does not hold it (`Wallet::plan_from_both`). A move
    /// between the wallet's own balances is out of the one it names alone.
    async fn plan_both(&self, wallet: &Wallet, from: &str, to: Option<&str>, memo: Option<&str>, amount: &str) -> CommandResult<Paying> {
        let Some(address) = to else {
            let pays = self.plan(wallet, from, None, memo, amount).await?;
            return Ok(Paying { both: FromBoth { brings: vec![], pays, fee_then: 0, pays_then: 0 }, then: None });
        };
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let destination = wallet.parse_destination(address).and_then(|to| to.saying(memo.unwrap_or_default())).map_err(text)?;
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        let feerate = self.feerate().await?;
        let both = wallet.plan_from_both(source, destination.clone(), amount, feerate).map_err(text)?;
        Ok(Paying { both, then: Some((source, destination, amount)) })
    }

    /// What a payment would cost, without sending it
    async fn quote(&self, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<Quote> {
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let Paying { both, then } = self.plan_both(wallet, &from, to.as_deref(), memo.as_deref(), &amount).await?;
        let fee = both.fee();
        let amount = then.as_ref().map_or_else(|| total_of(&both.pays).1, |(_, _, amount)| *amount);
        let to_private = match &then {
            Some((_, destination, _)) => matches!(destination, Destination::Private(_)),
            None => both.pays.iter().any(|plan| matches!(plan.destination, Destination::Private(_))),
        };
        let brings = (!both.brings.is_empty()).then(|| format_amount(total_of(&both.brings).1));
        Ok(Quote { transactions: both.transactions(), fee: format_amount(fee), total: format_amount(amount.saturating_add(fee)), to_private, brings })
    }

    /// Builds one transaction of a payment and hands it to the node. The wallet is held only to
    /// prepare it: the proof, which takes a third of a second for every piece of private funds
    /// spent, is made while the wallet goes on following the chain. `threads` limits the processor
    /// cores the proof uses; `None` is all of them.
    async fn send_plan(&self, plan: &Plan, threads: Option<usize>) -> CommandResult<TransactionId> {
        let transaction = self.make_plan(plan, threads).await?;
        let sent = self.submit(&transaction).await;
        if sent.is_err() {
            self.release(std::slice::from_ref(plan)).await;
        }
        sent
    }

    /// Builds one transaction of a payment, proof and all, and sets its funds aside. Nothing of
    /// it has left this computer yet.
    async fn make_plan(&self, plan: &Plan, threads: Option<usize>) -> CommandResult<Transaction> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare(plan).map_err(text)?;
            wallet.reserve(plan);
            unsealed
        };
        let made = match tokio::task::spawn_blocking(move || unsealed.seal(threads)).await {
            Ok(Ok(transaction)) => Ok(transaction),
            Ok(Err(err)) => Err(text(err)),
            Err(err) => Err(text(err)),
        };
        if made.is_err() {
            self.release(std::slice::from_ref(plan)).await;
        }
        made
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
        let asked = self.pays_through().await.ok()?;
        asking!(self, asked, |rpc| {
            rpc.get_sink_blue_score().await.ok()?;
            Some(rpc.get_mempool_entry(id, true, false).await.is_ok())
        })
    }

    /// One transaction of a payment, made and not yet handed to the node, its funds set aside:
    /// the one proven ahead where there is one, else built and proven now
    async fn make(&self, ahead: Option<&Ahead>, index: usize, plan: &Plan) -> CommandResult<Transaction> {
        if let Some(ahead) = ahead {
            let proven = loop {
                if let Some(transaction) = ahead.sealed.lock().unwrap().get(index) {
                    break Some(transaction.clone());
                }
                if ahead.ended.load(Ordering::Relaxed) {
                    break None;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            };
            if let Some(transaction) = proven {
                match self.session.lock().await.as_mut() {
                    Some(session) => session.wallet.reserve(plan),
                    None => return Err(LOCKED.into()),
                }
                return Ok(transaction);
            }
        }
        self.make_plan(plan, None).await
    }

    /// Hands a transaction that was made to the node. A refusal the node still holds the
    /// transaction after is no refusal: the answer was lost on the way, and saying "not sent"
    /// would have the same coins sent twice. Where the node cannot say whether it holds it, that is
    /// what is answered, and the funds stay set aside. One that was proven ahead (`anew`) and is
    /// turned down is of a moment ago (a piece that was spent since): it is made anew, once.
    async fn hand_over(&self, transaction: &Transaction, plan: &Plan, anew: bool) -> CommandResult<TransactionId> {
        let refused = match self.submit(transaction).await {
            Ok(id) => return Ok(id),
            Err(err) => err,
        };
        match self.holds(transaction.id()).await {
            Some(true) => return Ok(transaction.id()),
            Some(false) => self.release(std::slice::from_ref(plan)).await,
            None => return Err(NO_ANSWER.into()),
        }
        if !anew {
            return Err(refused);
        }
        let again = self.make_plan(plan, None).await?;
        Box::pin(self.hand_over(&again, plan, false)).await
    }

    /// Of these transactions, the ones the node holds for a block to take. One it does not hold is
    /// in a block already, or it is gone: the node was started anew, or dropped it. The screens ask
    /// for payments that show in no block long after they were sent, to say of the gone ones that
    /// they were not sent.
    async fn waits(&self, ids: Vec<String>) -> CommandResult<Vec<String>> {
        // A node that cannot be asked says nothing of any of them
        let asked = self.pays_through().await?;
        asking!(self, asked, |rpc| {
            rpc.get_sink_blue_score().await.map_err(text)?;
            let mut waiting = vec![];
            for id in ids.into_iter().take(MOST_ASKED_OF) {
                let Ok(transaction) = id.parse::<TransactionId>() else { continue };
                if rpc.get_mempool_entry(transaction, true, false).await.is_ok() {
                    waiting.push(id);
                }
            }
            Ok(waiting)
        })
    }

    /// Nothing is sent while the app's node is still fetching the chain from the others: such a
    /// node passes nothing on, and what it was given is gone when the app is closed.
    async fn can_send(&self) -> CommandResult<()> {
        // A wallet that reads through the network's node pays through it too: that node is with the network
        match self.node.joins && !self.through_server.load(Ordering::SeqCst) && !self.has_the_chain().await {
            true => Err("The app is still catching up with the network. Send again in a moment.".into()),
            false => Ok(()),
        }
    }

    /// What was proven ahead is let go: nothing waits for it any more
    fn drop_ahead(&self) {
        if let Some(ahead) = self.ahead.lock().unwrap().take() {
            ahead.wanted.store(false, Ordering::Relaxed);
        }
        if let Some(ahead) = self.token_ahead.lock().unwrap().take() {
            ahead.wanted.store(false, Ordering::Relaxed);
        }
        self.coins_ahead.lock().unwrap().take();
    }

    /// Proves the payment a form is of while the form is still being read, so that the press only
    /// has to send it. The proof is most of what a private payment waits for, and it is the same
    /// whenever it is made: it leaves this computer at the press, and not before. Asked again for
    /// another payment, the one before is dropped. Nothing is held back for it: what the wallet
    /// can spend reads as before, and a proof that the chain has moved past is made anew at the press.
    async fn prove_ahead(&self, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<()> {
        let key = ahead_key(&from, to.as_deref(), memo.as_deref(), &amount);
        if self.sending.load(Ordering::Relaxed) || self.ahead.lock().unwrap().as_ref().is_some_and(|ahead| ahead.key == key) {
            return Ok(());
        }
        let plans = {
            let session = self.session.lock().await;
            let paying = self.plan_both(&session.as_ref().ok_or(LOCKED)?.wallet, &from, to.as_deref(), memo.as_deref(), &amount).await?;
            // A payment that waits for coins of the other balance is worked out when they came
            if !paying.both.brings.is_empty() {
                return Ok(());
            }
            paying.both.pays
        };
        self.prove_plans_ahead(key, plans).await;
        Ok(())
    }

    /// Proves `plans` in their order, as [`Ahead`] for `key`, until another payment takes their place
    async fn prove_plans_ahead(&self, key: String, plans: Vec<Plan>) {
        let ahead = Arc::new(Ahead { key, plans, sealed: Mutex::new(vec![]), wanted: AtomicBool::new(true), ended: AtomicBool::new(false) });
        if let Some(before) = self.ahead.lock().unwrap().replace(ahead.clone()) {
            before.wanted.store(false, Ordering::Relaxed);
        }
        for plan in &ahead.plans {
            if !ahead.wanted.load(Ordering::Relaxed) {
                break;
            }
            let unsealed = match self.session.lock().await.as_ref() {
                Some(session) => session.wallet.prepare(plan).ok(),
                None => None,
            };
            let sealed = match unsealed {
                Some(unsealed) => tokio::task::spawn_blocking(move || unsealed.seal(None)).await.ok().and_then(Result::ok),
                None => None,
            };
            let Some(transaction) = sealed else { break };
            ahead.sealed.lock().unwrap().push(transaction);
        }
        ahead.ended.store(true, Ordering::Relaxed);
    }

    /// Sends a payment and returns the id of its first transaction. `fee` is the fee the screen
    /// showed: the payment is not sent if it would now cost more, and that holds for the whole of
    /// it, also where it is worked out again after the wallet's other balance sent coins over. A
    /// payment out of many pieces of private funds goes as several transactions. All of them are
    /// made before the first is handed to the node, so that one that cannot be made stops the
    /// payment with nothing sent; `progress` is told after each, with how much is paid so far, and
    /// where the node still stops it part of the way the refusal says how much went and how much
    /// did not.
    async fn send(
        &self,
        from: String,
        to: Option<String>,
        memo: Option<String>,
        amount: String,
        fee: String,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<String> {
        self.can_send().await?;
        self.sending.store(true, Ordering::Relaxed);
        let sent = self.send_now(from, to, memo, amount, fee, progress).await;
        self.sending.store(false, Ordering::Relaxed);
        sent
    }

    async fn send_now(
        &self,
        from: String,
        to: Option<String>,
        memo: Option<String>,
        amount: String,
        fee: String,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<String> {
        let Paying { both, then } = {
            let session = self.session.lock().await;
            self.plan_both(&session.as_ref().ok_or(LOCKED)?.wallet, &from, to.as_deref(), memo.as_deref(), &amount).await?
        };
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
        // What the other balance sends over goes first, and the payment is worked out once the
        // wallet can spend it
        let brought = both.brings.len();
        for (done, bring) in both.brings.iter().enumerate() {
            let id = self.send_plan(bring, None).await.map_err(|err| before(done, err))?;
            self.handed.lock().unwrap().handed(id, Instant::now());
            progress(SendProgress { done: done.saturating_add(1), total: forecast, ..Default::default() });
        }
        let plans = match then.filter(|_| brought > 0) {
            Some((source, destination, amount)) => {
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
        let ahead = self.ahead.lock().unwrap().take().filter(|ahead| {
            let same = ahead.key == ahead_key(&from, to.as_deref(), memo.as_deref(), &amount)
                && ahead.plans.len() == plans.len()
                && ahead.plans.iter().zip(&plans).all(|(one, other)| one.same_as(other));
            if !same {
                ahead.wanted.store(false, Ordering::Relaxed);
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
                    return Err(match paid {
                        0 => before(brought, err),
                        paid => sent_in_part(own, paid, asked, &err),
                    });
                }
            };
            self.handed.lock().unwrap().handed(id, Instant::now());
            let first = *first.get_or_insert(id);
            paid = paid.saturating_add(plan.amount);
            let done = brought.saturating_add(index).saturating_add(1);
            progress(SendProgress { done, total, paid: Some(format_amount(paid)), id: Some(first.to_string()) });
        }
        Ok(first.map(|id| id.to_string()).unwrap_or_default())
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
                Err(dahba_wallet::Error::InsufficientFunds { .. }) if came.elapsed() < STEP_PATIENCE => tokio::time::sleep(STEP_LOOKS_EVERY).await,
                planned => return planned.map_err(text),
            }
        }
    }

    /// Turns the smallest pieces of the private balance into one, as many as one transaction can
    /// spend. Every mined block is a piece. Takes a few seconds of full processor use to prove.
    async fn combine(&self) -> CommandResult<Combined> {
        let plan = self.plan_combine().await?;
        let id = self.send_plan(&plan, None).await?;
        Ok(Combined { id: id.to_string(), amount: format_amount(plan.amount), fee: format_amount(plan.fee) })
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
        let network = if self.network == NetworkType::Mainnet { "Mainnet" } else { "Testnet" };
        let coins = format_amount(wallet.balance().public_spendable);
        let first_address = wallet.first_public_address().to_string();
        Ok(TokensAnswer { on: wallet.tokens_on(), network, coins, first_address, tokens: tokens.collect() })
    }

    async fn feerate(&self) -> CommandResult<f64> {
        let asked = self.pays_through().await?;
        Ok(asking!(self, asked, |rpc| rpc.get_fee_estimate().await).map_err(text)?.priority_bucket.feerate)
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

    /// What all of it comes to, on the market as the node has it this moment
    async fn forecast(&self, intent: &Intent) -> CommandResult<Forecast> {
        let feerate = self.feerate().await?;
        let asked = self.pays_through().await?;
        let mut session = self.session.lock().await;
        let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
        match intent {
            Intent::Trade { token, buy, amount } => {
                let newest = asking!(self, asked, |rpc| wallet.follow_market(rpc, *token).await).map_err(text)?;
                wallet.forecast_trade(*token, *buy, *amount, newest.as_ref(), feerate)
            }
            Intent::Pay { token, from, to, amount, note } => wallet.forecast_token_payment(*token, *from, to, *amount, note, feerate),
        }
        .map_err(text)
    }

    /// The transaction to send next on the way there. `made_public`: what a payment out of the
    /// private part pays was made public for it, and it is paid out of the public part from here.
    async fn next_step(&self, intent: &Intent, made_public: bool) -> CommandResult<TokenStep> {
        let feerate = self.feerate().await?;
        let asked = self.pays_through().await?;
        let mut session = self.session.lock().await;
        let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
        match intent {
            Intent::Trade { token, buy, amount } => {
                let newest = asking!(self, asked, |rpc| wallet.follow_market(rpc, *token).await).map_err(text)?;
                wallet.next_trade_step(*token, *buy, *amount, newest.as_ref(), feerate)
            }
            Intent::Pay { token, from, to, amount, note } => {
                let from = if made_public { TokenFrom::Public } else { *from };
                wallet.next_token_payment_step(*token, from, to, *amount, note, feerate)
            }
        }
        .map_err(text)
    }

    /// Builds a token's transaction and hands it to the node
    async fn send_token_plan(&self, plan: &TokenPlan) -> CommandResult<TransactionId> {
        // One that was proven ahead goes as it is; where the node does not take that (it is of
        // a moment ago), it is built and proven now, with the coins bundle that was proven ahead
        // where there is one, and whole where the node does not take that either
        if let Some(transaction) = self.proven_ahead(plan).await {
            match self.session.lock().await.as_mut() {
                Some(session) => session.wallet.reserve_token(plan),
                None => return Err(LOCKED.into()),
            }
            if let Ok(id) = self.submit(&transaction).await {
                self.coins_ahead.lock().unwrap().take_if(|ahead| ahead.plan.same_coins_as(plan));
                return Ok(id);
            }
            if let Some(session) = self.session.lock().await.as_mut() {
                session.wallet.release_token(plan);
            }
        }
        if let Some(coins) = self.coins_for(plan).await {
            // Used once: the coins it spends are gone with this payment
            self.coins_ahead.lock().unwrap().take();
            if let Ok(id) = self.build_and_hand(plan, Some(coins)).await {
                return Ok(id);
            }
        }
        self.build_and_hand(plan, None).await
    }

    /// Builds, proves and signs a token's transaction and hands it to the node
    async fn build_and_hand(&self, plan: &TokenPlan, coins: Option<ProvenCoins>) -> CommandResult<TransactionId> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare_token_with(plan, coins.as_ref(), None).map_err(text)?;
            wallet.reserve_token(plan);
            unsealed
        };
        let sent = match tokio::task::spawn_blocking(move || unsealed.seal(None)).await {
            Ok(Ok(transaction)) => self.submit(&transaction).await,
            Ok(Err(err)) => Err(text(err)),
            Err(err) => Err(text(err)),
        };
        if sent.is_err()
            && let Some(session) = self.session.lock().await.as_mut()
        {
            session.wallet.release_token(plan);
        }
        sent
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

    /// Proves the coins bundle of a token's private payment as soon as its form opens. Such a
    /// payment carries two proofs, one for the token and one for the coins that pay its fee, and
    /// the second is the same whomever the payment is to and whatever it is of: so it is made on
    /// the smallest payment there is, while the address and the amount are typed. The payment
    /// itself then has one proof left. As with `token_prove_ahead`, nothing is held back for it,
    /// and nothing is said of a payment that cannot be worked out.
    async fn token_coins_ahead(&self, token: Hash, from: Option<&str>, to: Option<&str>, to_come: bool) {
        if self.sending.load(Ordering::Relaxed) {
            return;
        }
        let Ok(intent) = self.smallest_payment_of(token, from, to, to_come).await else { return };
        if let Ok(TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan)) = self.next_step(&intent, false).await {
            self.prove_coins_bundle_ahead(plan).await;
        }
    }

    /// Proves the coins bundle of `plan` ahead (`token_coins_ahead`), where it has one that is not
    /// proven already
    async fn prove_coins_bundle_ahead(&self, plan: TokenPlan) {
        if self.coins_ahead.lock().unwrap().as_ref().is_some_and(|ahead| ahead.plan.same_coins_as(&plan)) {
            return;
        }
        let built = match self.session.lock().await.as_ref() {
            Some(session) => session.wallet.prepare_coins(&plan).ok().flatten(),
            None => None,
        };
        let Some(built) = built else { return };
        let ahead = Arc::new(CoinsAhead { plan, proven: Mutex::new(None), ended: AtomicBool::new(false) });
        *self.coins_ahead.lock().unwrap() = Some(ahead.clone());
        let proven = tokio::task::spawn_blocking(move || built.prove()).await.ok().and_then(Result::ok);
        *ahead.proven.lock().unwrap() = proven;
        ahead.ended.store(true, Ordering::Relaxed);
    }

    /// The coins bundle that was proven ahead, where it is this plan's, once it is proven. One
    /// that is on its way is waited for: what is left of it is less than making it anew.
    async fn coins_for(&self, plan: &TokenPlan) -> Option<ProvenCoins> {
        let ahead = self.coins_ahead.lock().unwrap().clone()?;
        if !ahead.plan.same_coins_as(plan) {
            return None;
        }
        loop {
            let proven = ahead.proven.lock().unwrap().clone();
            if proven.is_some() || ahead.ended.load(Ordering::Relaxed) {
                return proven;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    /// Proves the first transaction of a token's payment while its form is still being read,
    /// where that one takes a proof: a payment out of the private part, or into it. The press then
    /// only has to send it. As with coins (`prove_ahead`), nothing is held back for it, and what
    /// the chain has moved past is proven anew at the press.
    async fn token_prove_ahead(
        &self,
        token: Hash,
        from: Option<&str>,
        to: Option<&str>,
        amount: &str,
        note: Option<&str>,
        memo: Option<&str>,
    ) -> CommandResult<()> {
        if self.sending.load(Ordering::Relaxed) {
            return Ok(());
        }
        let intent = self.payment_of(token, from, to, amount, note, memo).await?;
        match self.next_step(&intent, false).await? {
            TokenStep::Coins(_) => {}
            TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan) => self.prove_token_plan_ahead(plan).await,
        }
        Ok(())
    }

    /// Proves a token's transaction ahead of the press (`token_prove_ahead`), where it takes a
    /// proof and is not proven already
    async fn prove_token_plan_ahead(&self, plan: TokenPlan) {
        if !plan.is_proven() || self.token_ahead.lock().unwrap().as_ref().is_some_and(|ahead| ahead.plan.same_as(&plan)) {
            return;
        }
        let ahead = Arc::new(TokenAhead { plan, sealed: Mutex::new(None), wanted: AtomicBool::new(true), ended: AtomicBool::new(false) });
        if let Some(before) = self.token_ahead.lock().unwrap().replace(ahead.clone()) {
            before.wanted.store(false, Ordering::Relaxed);
        }
        let coins = self.coins_for(&ahead.plan).await;
        let unsealed = match self.session.lock().await.as_ref() {
            Some(session) => session.wallet.prepare_token_with(&ahead.plan, coins.as_ref(), None).ok(),
            None => None,
        };
        let sealed = match unsealed {
            Some(unsealed) => tokio::task::spawn_blocking(move || unsealed.seal(None)).await.ok().and_then(Result::ok),
            None => None,
        };
        *ahead.sealed.lock().unwrap() = sealed;
        ahead.ended.store(true, Ordering::Relaxed);
    }

    /// The transaction of `plan` where it was proven ahead, once it is proven
    async fn proven_ahead(&self, plan: &TokenPlan) -> Option<Transaction> {
        let ahead = self.token_ahead.lock().unwrap().take()?;
        if !ahead.plan.same_as(plan) {
            ahead.wanted.store(false, Ordering::Relaxed);
            return None;
        }
        loop {
            if let Some(transaction) = ahead.sealed.lock().unwrap().clone() {
                return Some(transaction);
            }
            if ahead.ended.load(Ordering::Relaxed) {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    /// Waits until the wallet has read the block a transaction it sent is in
    async fn landed(&self, has_landed: impl Fn(&Wallet) -> bool) -> CommandResult<()> {
        let sent = Instant::now();
        loop {
            if has_landed(&self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet) {
                return Ok(());
            }
            if sent.elapsed() > STEP_PATIENCE {
                return Err("the network is slow. Try again in a moment: what was sent is not lost.".into());
            }
            tokio::time::sleep(STEP_LOOKS_EVERY).await;
        }
    }

    /// Sends everything a trade or a payment of a token takes, one transaction after the other,
    /// each once the one before it is in a block. `transactions` is how many were forecast, and
    /// `progress` is told after each. A trade goes out for as long as it brings at least `least`
    /// (tokens for a buy, coins for a sale), and one the node refuses is worked out again on the
    /// market as it is then. Returns the last transaction, which is the trade or the payment.
    async fn carry_out(
        &self,
        intent: &Intent,
        transactions: usize,
        least: Option<u64>,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<(TransactionId, TokenPlan)> {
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
                    progress(SendProgress { done, total: total(done), ..Default::default() });
                    self.landed(|wallet| wallet.has_landed(&plan)).await.map_err(|err| after(done, err))?;
                }
                step @ (TokenStep::Gather(_) | TokenStep::Public(_)) => {
                    let public = matches!(step, TokenStep::Public(_));
                    let (TokenStep::Gather(plan) | TokenStep::Public(plan)) = step else { continue };
                    self.send_token_plan(&plan).await.map_err(|err| after(done, err))?;
                    done = done.saturating_add(1);
                    progress(SendProgress { done, total: total(done), ..Default::default() });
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
                            progress(SendProgress { done: total(done), total: total(done), ..Default::default() });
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
    async fn swap(
        &self,
        token: Hash,
        side: &str,
        amount: &str,
        least: Option<&str>,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<Traded> {
        self.sending.store(true, Ordering::Relaxed);
        let swapped = self.swap_now(token, side, amount, least, progress).await;
        self.sending.store(false, Ordering::Relaxed);
        swapped
    }

    async fn swap_now(
        &self,
        token: Hash,
        side: &str,
        amount: &str,
        least: Option<&str>,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<Traded> {
        self.can_send().await?;
        let intent = self.trade_of(token, side, amount).await?;
        let forecast = self.forecast(&intent).await?;
        let least = match (least, side) {
            (None, _) => None,
            (Some(least), "buy") => Some(forecast.descriptor.parse(least).ok_or("Enter an amount of the token.")?),
            (Some(least), _) => Some(parse_amount(least).ok_or("Enter an amount, with at most 8 decimals.")?),
        };
        let (id, plan) = self.carry_out(&intent, forecast.transactions, least, progress).await?;
        let Some(MarketMove::Buy(trade) | MarketMove::Sell(trade)) = plan.market else { return Err("That is no trade.".into()) };
        Ok(Traded { id: id.to_string(), tokens: plan.descriptor.format(trade.tokens), coins: format_amount(trade.coins) })
    }

    /// Proves what a swap takes while its window is read, as `token_prove_ahead` does for a
    /// payment of a token: the press then only has to send it. With no amount typed yet, what a
    /// sale out of private dollars takes first: they are made public, and where the private coins
    /// pay for that, their bundle is the same whatever is sold, so it is proven on the smallest
    /// such sale. With an amount, the first transaction that takes a proof, the coins a buy brings
    /// out of the private balance included. As with every proof ahead, nothing is held back for it.
    async fn swap_ahead(&self, token: Hash, side: &str, amount: &str) {
        if self.sending.load(Ordering::Relaxed) {
            return;
        }
        let typed = !amount.trim().is_empty();
        let intent = match typed {
            true => self.trade_of(token, side, amount).await.ok(),
            false if side == "sell" => self.smallest_sale_made_public(token).await,
            false => None,
        };
        let Some(intent) = intent else { return };
        match self.next_step(&intent, false).await {
            Ok(TokenStep::Coins(plan)) if typed => self.prove_coins_step_ahead(plan).await,
            Ok(TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan)) if typed => {
                self.prove_token_plan_ahead(plan).await;
            }
            Ok(TokenStep::Gather(plan) | TokenStep::Public(plan) | TokenStep::Last(plan)) => self.prove_coins_bundle_ahead(plan).await,
            Ok(TokenStep::Coins(_)) | Err(_) => {}
        }
    }

    /// The smallest sale of a token that makes some of it public first: one unit more than the
    /// public side holds. None where the private side holds none of it to make public.
    async fn smallest_sale_made_public(&self, token: Hash) -> Option<Intent> {
        let session = self.session.lock().await;
        let balance = session.as_ref()?.wallet.token_balances().into_iter().find(|balance| balance.id == token)?;
        let amount = balance.public_spendable.saturating_add(1);
        (balance.private_spendable > 0).then_some(Intent::Trade { token, buy: false, amount })
    }

    /// Proves the coins a trade waits for out of the private balance, the payment that brings them
    /// to the public side, ahead of the press (`swap_ahead`, `send_coins_step`)
    async fn prove_coins_step_ahead(&self, plan: Plan) {
        if self.ahead.lock().unwrap().as_ref().is_some_and(|ahead| ahead.is_of(&plan)) {
            return;
        }
        self.prove_plans_ahead(String::new(), vec![plan]).await;
    }

    /// Sends the coins a trade or a payment of a token waits for: as they were proven ahead where
    /// they are these very ones (`prove_coins_step_ahead`), else made now
    async fn send_coins_step(&self, plan: &Plan) -> CommandResult<TransactionId> {
        let ahead = self.ahead.lock().unwrap().take();
        let ahead = ahead.filter(|ahead| {
            let same = ahead.is_of(plan);
            if !same {
                ahead.wanted.store(false, Ordering::Relaxed);
            }
            same
        });
        let Some(ahead) = ahead else { return self.send_plan(plan, None).await };
        let transaction = self.make(Some(&*ahead), 0, plan).await?;
        self.hand_over(&transaction, plan, true).await
    }

    async fn token_quote(
        &self,
        token: Hash,
        from: Option<&str>,
        to: Option<&str>,
        amount: &str,
        note: Option<&str>,
        memo: Option<&str>,
    ) -> CommandResult<TokenQuote> {
        let intent = self.payment_of(token, from, to, amount, note, memo).await?;
        let forecast = self.forecast(&intent).await?;
        Ok(TokenQuote {
            ticker: forecast.descriptor.ticker.clone(),
            network_fee: format_amount(forecast.fee),
            transactions: forecast.transactions,
            under: signed_amount(forecast.under),
            brings: brings_of(&forecast),
        })
    }

    /// Pays a token to an address of either kind, or moves it between the wallet's own two parts,
    /// with a note where there is one. Returns the payment's id.
    async fn token_send(
        &self,
        token: Hash,
        from: Option<&str>,
        to: Option<&str>,
        amount: &str,
        note: Option<&str>,
        memo: Option<&str>,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<String> {
        self.can_send().await?;
        let intent = self.payment_of(token, from, to, amount, note, memo).await?;
        let transactions = self.forecast(&intent).await?.transactions;
        Ok(self.carry_out(&intent, transactions, None, progress).await?.0.to_string())
    }

    async fn plan_combine(&self) -> CommandResult<Plan> {
        let feerate = self.feerate().await?;
        self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet.plan_combine(feerate).map_err(text)
    }

    /// Turns combining in the background on or off, and remembers it
    fn set_auto_combine(&self, on: bool) {
        self.auto_combine.store(on, Ordering::Relaxed);
        self.save_settings();
    }

    fn save_settings(&self) {
        Settings {
            auto_combine: self.auto_combine.load(Ordering::Relaxed),
            check_updates: self.check_updates.load(Ordering::Relaxed),
            test_network: self.test_network.load(Ordering::Relaxed),
            mine_with: self.mine_with.lock().unwrap().clone(),
        }
        .save(&self.dir);
    }

    /// Takes what the person picked to mine with, and remembers it. A mining that is going on
    /// goes over to it at its next block.
    fn set_mine_with(&self, with: String) -> CommandResult<()> {
        if !offered_to_mine_with(&with) {
            return Err("This computer has no such graphics card.".into());
        }
        mine_with(&with);
        *self.mine_with.lock().unwrap() = with;
        self.save_settings();
        Ok(())
    }

    /// Which network the app is to run, now and the next time it starts. Whoever asked takes
    /// the app over to it (`Running::switch`).
    fn set_test_network(&self, on: bool) -> CommandResult<()> {
        if !matches!(self.network, NetworkType::Mainnet | NetworkType::Testnet) {
            return Err("This copy of the app was started on a network of its own.".into());
        }
        self.test_network.store(on, Ordering::Relaxed);
        self.save_settings();
        Ok(())
    }

    /// Turns asking for a newer version by itself on or off, and remembers it
    fn set_check_updates(&self, on: bool) {
        self.check_updates.store(on, Ordering::Relaxed);
        self.save_settings();
    }

    fn update_status(&self) -> UpdateStatus {
        let newer = self.update.lock().unwrap().clone();
        UpdateStatus {
            needed: newer.as_ref().is_some_and(|newer| newer.needed),
            available: newer.map(|newer| newer.version),
            small: false,
            automatic: self.check_updates.load(Ordering::Relaxed),
            installing: self.updating.load(Ordering::Relaxed),
        }
    }

    /// What `takes_by_itself` goes by, as it is now
    async fn moment(&self) -> Moment {
        Moment {
            automatic: self.check_updates.load(Ordering::Relaxed),
            open_for: app_started().elapsed(),
            quiet_for: TOUCHED.lock().unwrap().map(|at| at.elapsed()),
            has_wallet: self.wallet_path().exists(),
            sending: self.sending.load(Ordering::SeqCst),
        }
    }

    /// Remembers which newer version there is, or that there is none. Returns whether that is news.
    fn found_update(&self, newer: Option<Newer>) -> bool {
        let mut known = self.update.lock().unwrap();
        let news = *known != newer;
        *known = newer;
        news
    }

    /// One step of combining in the background: if the wallet's private funds are in more pieces
    /// than one payment can use, turns the smallest of them into one. It does nothing while mining,
    /// and nothing until its last transaction is on the chain, so it never works on what is already
    /// on its way. After every proof it rests, so that the computer does not run hot for as long
    /// as the wallet is open, and longer when the node turned the transaction down. Returns
    /// whether a transaction was sent.
    async fn combine_step(&self) -> bool {
        if !self.auto_combine.load(Ordering::Relaxed) || self.mining.load(Ordering::Relaxed) {
            return false;
        }
        if self.combine_rests.lock().unwrap().0.is_some_and(|until| Instant::now() < until) {
            return false;
        }
        {
            let session = self.session.lock().await;
            let Some(session) = session.as_ref() else { return false };
            let waiting = self
                .last_combine
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(plan, since)| !session.wallet.has_landed(plan) && since.elapsed() < COMBINE_PATIENCE);
            if waiting || session.wallet.private_pieces() <= MAX_SPENDS {
                return false;
            }
        }
        let Ok(plan) = self.plan_combine().await else { return false };
        // A quarter of the processor, so that the computer stays free for its user
        let cores = processor_threads();
        let threads = (cores / 4).max(1);
        self.combining.store(true, Ordering::Relaxed);
        let started = Instant::now();
        let sent = self.send_plan(&plan, Some(threads)).await;
        self.combining.store(false, Ordering::Relaxed);
        {
            let mut rests = self.combine_rests.lock().unwrap();
            rests.1 = if sent.is_ok() { 0 } else { rests.1.saturating_add(1) };
            let rest = rest_after_combining(started.elapsed(), threads, cores).max(rest_after_refusals(rests.1));
            rests.0 = Some(Instant::now() + rest);
            if let Err(err) = &sent {
                warn!("Combining in the background did not go through, the next try is in {}s: {err}", rest.as_secs());
            }
        }
        // Sent or not, the next try waits: a transaction the node turned down would be turned down again
        *self.last_combine.lock().unwrap() = Some((plan, Instant::now()));
        sent.is_ok()
    }

    /// Combines in the background for as long as the node runs, and calls `changed` whenever the
    /// screen has something new to show
    async fn combine_in_background(&self, changed: impl Fn()) {
        loop {
            tokio::time::sleep(FALLBACK).await;
            if self.node.stopped() {
                return;
            }
            while self.combine_step().await {
                changed();
            }
        }
    }

    /// The key a separate miner is given to pay this wallet at addresses of its own, a new one every hour
    async fn mining_key(&self) -> CommandResult<String> {
        Ok(self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet.mining_key())
    }

    /// Mines, paying the wallet's private balance: `blocks` of them one after another, or with
    /// zero for as long as nobody stops it (`stop_mining`). On the local test network a block is
    /// found at once; on the main network the processor does the work. Returns how many blocks it found.
    async fn mine(&self, blocks: u32, progress: impl Fn(MiningProgress)) -> CommandResult<u32> {
        self.mine_telling(blocks, progress, |_| ()).await
    }

    /// What mines in this app, and what the network is doing
    async fn miner(&self) -> Miner {
        let (network_hashrate, difficulty) = self.network_work().await;
        Miner {
            with: self.mine_with.lock().unwrap().clone(),
            cards: mining_cards(),
            card: mining_card(),
            processor: processor_name(),
            threads: mining_threads(),
            of_threads: processor_threads(),
            algorithm: "DahbaHeavyHash",
            network_hashrate,
            difficulty,
            reward: self.reward(),
            mining: self.mining.load(Ordering::SeqCst),
            resumes: self.resumes.load(Ordering::SeqCst) && !self.mining.load(Ordering::SeqCst),
        }
    }

    /// For an app that is about to start again by itself: a mining with no end goes on in the app
    /// that opens next. Whoever pressed "Start mining" did not ask for it to end at an update.
    ///
    /// A wallet without a password opens by itself in that app. One with a password stays shut
    /// until the password is typed, so its mining is given reward addresses made now (`Carried`).
    async fn mining_goes_on_after_restart(&self) {
        // Also a mining that still waits to go on: the app can start again twice before its
        // wallet is opened
        if !self.mines_on.load(Ordering::SeqCst) && !self.resumes.load(Ordering::SeqCst) {
            return;
        }
        // The computer stays awake from this app to the one that opens in its place
        awake::over_a_restart(AWAKE_OVER_A_RESTART.as_secs());
        let _ = std::fs::write(self.dir.join(MINING_GOES_ON_FILE), self.note_for_the_next_app().await);
    }

    /// What an app that opens after this one needs to go on with its mining while its wallet is
    /// shut: reward addresses of a wallet with a password, and nothing for one that opens by itself
    async fn note_for_the_next_app(&self) -> String {
        let source = {
            let session = self.session.lock().await;
            match session.as_ref() {
                Some(session) if !session.has_password => None,
                // What the mining that is going on pays, else the open wallet, else what was carried here
                session => (self.rewards.lock().unwrap().clone())
                    .or_else(|| session.map(|session| Arc::new(Rewards::wallet(session.wallet.reward_addresses()))))
                    .or_else(|| self.carried.lock().unwrap().clone().map(|carried| Arc::new(Rewards::carried(carried)))),
            }
        };
        match source {
            // So many addresses take a moment to make
            Some(rewards) => tokio::task::spawn_blocking(move || rewards.to_carry())
                .await
                .unwrap_or_default()
                .iter()
                .map(|address| address.to_string() + "\n")
                .collect::<String>(),
            None => String::new(),
        }
    }

    /// As `mine`, and `stats` is told once a second how fast the app hashes and what the network is doing
    async fn mine_telling(&self, blocks: u32, progress: impl Fn(MiningProgress), stats: impl Fn(MiningStats)) -> CommandResult<u32> {
        if self.mining.swap(true, Ordering::SeqCst) {
            return Err(ALREADY_MINING.into());
        }
        self.mines_on.store(blocks == 0, Ordering::SeqCst);
        if self.resumes.swap(false, Ordering::SeqCst) {
            info!("Mining goes on: it was going on when the app last ran");
        }
        self.stop_mining.store(false, Ordering::SeqCst);
        // A computer left to mine is one nobody touches, and such a computer goes to sleep
        let awake = StaysAwake::new();
        let timely = WaitsOnTime::new();
        let mut found = 0;
        let result = {
            let work = self.mine_blocks(blocks.min(5000), &mut found, progress);
            tokio::pin!(work);
            // A mining with no end is noted for a computer that goes off under it (`MINING_ON_FILE`),
            // beside the mining: a wallet with a password takes a moment to make its addresses
            let notes = async {
                let note = self.note_for_the_next_app().await;
                let _ = std::fs::write(self.dir.join(MINING_ON_FILE), note);
            };
            tokio::pin!(notes);
            let mut noted = blocks != 0;
            let mut second = tokio::time::interval(Duration::from_secs(1));
            second.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick is at once: there is nothing to tell yet
            second.tick().await;
            let mut last = (Instant::now(), self.hashes.load(Ordering::Relaxed));
            let (mut network_hashrate, mut difficulty, mut told) = (None, None, 0u32);
            // This app's hashes a second over the last minute
            let mut rates = std::collections::VecDeque::new();
            // What the chain made of this mining's blocks is asked beside the mining, once a
            // second: the mining does not wait for the answers
            let measured = Mutex::new((None, None));
            let asking = async {
                let mut said = Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let answer = self.asks_of_its_blocks(&mut said).await;
                    *measured.lock().unwrap() = answer;
                }
            };
            tokio::pin!(asking);
            loop {
                tokio::select! {
                    result = &mut work => break result,
                    _ = &mut notes, if !noted => noted = true,
                    _ = &mut asking => {}
                    _ = second.tick() => {
                        let now = (Instant::now(), self.hashes.load(Ordering::Relaxed));
                        let hashrate = now.1.wrapping_sub(last.1) as f64 / now.0.duration_since(last.0).as_secs_f64().max(0.001);
                        last = now;
                        if told % NETWORK_RATE_EVERY == 0 {
                            (network_hashrate, difficulty) = self.network_work().await;
                        }
                        told += 1;
                        if rates.len() as u64 == earning::PACE_OVER.as_secs() {
                            rates.pop_front();
                        }
                        rates.push_back(hashrate);
                        let steady = rates.iter().sum::<f64>() / rates.len() as f64;
                        let (kept, pace) = *measured.lock().unwrap();
                        let finds = earning::finds(pace, steady, network_hashrate, BLOCKS_A_SECOND as f64);
                        let pays = self.block_pays.load(Ordering::Relaxed);
                        let earns = (pays > 0).then(|| earning::expects(finds, kept, pays, BLOCKS_A_SECOND as f64));
                        stats(MiningStats { hashrate, network_hashrate, difficulty, card: mining_card(), reward: self.reward(), kept, finds, earns });
                    }
                }
            }
        };
        drop(timely);
        drop(awake);
        // Kept while the wallet reads through it
        if !self.through_server.load(Ordering::SeqCst) {
            *self.server.lock().await = None;
        }
        // A mining that was told to end does not go on when the computer starts again. One that
        // ended by itself, or with the app, still does: nobody asked for its end.
        if self.stop_mining.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(self.dir.join(MINING_ON_FILE));
        }
        self.mines_on.store(false, Ordering::SeqCst);
        self.mining.store(false, Ordering::SeqCst);
        // Only the Mining page shows why a mining ended, and only while it is open
        match &result {
            Ok(()) => info!("Mining ended after {found} blocks"),
            Err(err) => warn!("Mining ended after {found} blocks: {err}"),
        }
        result.map(|()| found)
    }

    /// How fast all miners together hash, going by the newest blocks, and the difficulty of the next block
    async fn network_work(&self) -> (Option<u64>, Option<f64>) {
        let rpc = &self.node.rpc;
        let rate = rpc.estimate_network_hashes_per_second(NETWORK_RATE_WINDOW, None).await.ok();
        (rate, rpc.get_block_dag_info().await.ok().map(|info| info.difficulty))
    }

    /// What a block pays, in coins, by the block this app last worked on
    fn reward(&self) -> Option<f64> {
        Some(self.block_pays.load(Ordering::Relaxed)).filter(|pays| *pays > 0).map(earning::coins)
    }

    /// Notes what a block that was given out to be worked on pays its miner
    fn notes_what_it_pays(&self, block: &kaspa_rpc_core::RpcRawBlock) {
        if let Some(pays) = block.transactions.first().and_then(|coinbase| earning::block_pays(&coinbase.payload)) {
            self.block_pays.store(pays, Ordering::Relaxed);
        }
    }

    /// Asks the chain what it made of this mining's blocks that are some seconds old, and says
    /// which part of the blocks found lately is paid, and how many blocks a second the mining
    /// finds (`earning::Blocks`). A block that counts is paid; one that stood too far aside from
    /// the others is in the chain and pays nothing.
    async fn asks_of_its_blocks(&self, said: &mut Instant) -> (Option<f64>, Option<f64>) {
        let rpc = &self.node.rpc;
        let due = self.blocks.lock().unwrap().due(Instant::now());
        for hash in due {
            let held = match rpc.get_current_block_color(hash).await {
                Ok(color) if color.blue => earning::Held::Paid,
                Ok(_) => earning::Held::Aside,
                // No block of the chain has taken it in, or this node does not have it at all
                Err(_) => match rpc.get_block(hash, false).await {
                    Ok(_) => earning::Held::NotYet,
                    Err(_) => earning::Held::Unknown,
                },
            };
            self.blocks.lock().unwrap().tell(Instant::now(), hash, held);
        }
        let mut blocks = self.blocks.lock().unwrap();
        let (kept, pace) = (blocks.kept(Instant::now()), blocks.pace(Instant::now()));
        if said.elapsed() >= Duration::from_secs(60) {
            *said = Instant::now();
            let (paid, aside) = blocks.so_far();
            if paid + aside > 0 {
                info!(
                    "Of this mining's blocks the chain pays {paid} and left {aside} aside{}. A block pays {} coins",
                    kept.map(|kept| format!(", {:.1}% paid of those found lately", kept * 100.0)).unwrap_or_default(),
                    self.reward().unwrap_or_default()
                );
            }
        }
        (kept, pace)
    }

    /// Stops the mining that is going on, if any. The work on its current block is given up.
    fn stop_mining(&self) {
        // A press on Stop is also the answer to a mining that was to start again
        self.resumes.store(false, Ordering::SeqCst);
        self.stop_mining.store(true, Ordering::SeqCst);
        self.stopped_mining.notify_one();
    }

    async fn mine_blocks(&self, blocks: u32, found: &mut u32, progress: impl Fn(MiningProgress)) -> CommandResult<()> {
        // The blocks name a private address of the wallet, a new one every hour. A wallet that is
        // shut since the app started again for a newer version has the addresses it made before
        let rewards = match self.session.lock().await.as_ref() {
            Some(session) => Rewards::wallet(session.wallet.reward_addresses()),
            None => Rewards::carried(self.carried.lock().unwrap().clone().ok_or(LOCKED)?),
        };
        if let RewardsFrom::Carried(carried) = &rewards.from {
            info!("Mining for a wallet that waits for its password, with {} addresses it made before", carried.addresses.len());
        }
        let rewards = Arc::new(rewards);
        *self.rewards.lock().unwrap() = Some(rewards.clone());
        *self.blocks.lock().unwrap() = earning::Blocks::beginning(Instant::now());
        let rpc = &self.node.rpc;
        // The node says when there is a newer block to build on. Work on an older one is then given
        // up: among other miners it would mostly end as a block beside theirs.
        let (sender, news) = async_channel::unbounded();
        let listener = rpc.register_new_listener(ChannelConnection::new("dahba-app-miner", sender, ChannelType::Closable));
        let told = rpc.start_notify(listener, Scope::NewBlockTemplate(NewBlockTemplateScope {})).await.is_ok();
        let result = self.mine_with_news(blocks, found, &rewards, told.then_some(&news), progress).await;
        self.out_of_step.store(false, Ordering::SeqCst);
        let _ = rpc.unregister_listener(listener).await;
        *self.rewards.lock().unwrap() = None;
        result
    }

    async fn mine_with_news(
        &self,
        blocks: u32,
        found: &mut u32,
        rewards: &Rewards,
        news: Option<&async_channel::Receiver<kaspa_rpc_core::Notification>>,
        progress: impl Fn(MiningProgress),
    ) -> CommandResult<()> {
        let rpc = &self.node.rpc;
        let stopped = || self.stop_mining.load(Ordering::SeqCst);
        let mut said = Instant::now();
        // What the last block this found was built on
        let mut last_parents = None;
        // While this app's node does not have the chain: how far it is with fetching it, and how
        // long the network's node says the chain is
        let mut fetching: Option<Fetching> = None;
        let mut newest = None;
        // This app's newest block when the network's node was last asked of this app's blocks. The
        // first asking is made at once: it brings how far the chain goes.
        let (mut asked, mut newest_then) = (None::<Instant>, None);
        self.apart.store(false, Ordering::SeqCst);
        self.server_chain.store(0, Ordering::SeqCst);
        self.out_of_step.store(false, Ordering::SeqCst);
        let began = Instant::now();
        // When this app's node last had the chain or was fetching it, or the network's node gave no work
        let mut in_step_at = Instant::now();
        // When this app's node last took a block of this app's
        let mut found_at: Option<Instant> = None;
        let mut spent = Spent::default();
        while (blocks == 0 || *found < blocks) && !stopped() {
            spent.say_when_due();
            // No faster than twice what the whole network is meant to make
            let rest = found_at.map_or(Duration::ZERO, |at| OWN_BLOCKS_APART.saturating_sub(at.elapsed()));
            if self.network != NetworkType::Simnet && !rest.is_zero() {
                let rests = Instant::now();
                tokio::select! {
                    _ = tokio::time::sleep(rest) => {}
                    _ = self.stopped_mining.notified() => continue,
                }
                spent.rest += rests.elapsed();
            }
            let asks = Instant::now();
            // Miners that hear of each other's blocks too late go on each on a chain of its own,
            // and only one of those chains stays. So the app keeps asking the network's node
            // whether its blocks are in that node's chain, and while they are not it mines through
            // that node.
            if self.server_address.is_some() && asked.is_none_or(|asked| asked.elapsed() >= SERVER_ASKED_OF_OUR_BLOCKS_EVERY) {
                asked = Some(Instant::now());
                let here = rpc.get_sink().await.ok().map(|sink| sink.sink);
                self.ask_server_of_our_block(std::mem::replace(&mut newest_then, here));
            }
            let apart = self.apart.load(Ordering::SeqCst);
            // How far the chain goes is kept up to date while the app mines on its own node too: a
            // node that stops taking in the others' blocks falls behind that, and is then no
            // longer built on (`OWN_NODE_MAY_BE_BEHIND`)
            match self.server_chain.load(Ordering::SeqCst) {
                0 => {}
                said => newest = Some(newest.map_or(said, |newest: u64| newest.max(said))),
            }
            // Until the network's node has said how far the chain goes, this app's node is not
            // built on. It may have missed blocks while the app was closed, and what it holds looks
            // recent to it all the same. Not for longer than that node is given to answer: where it
            // cannot be reached, this app's node is trusted.
            let unheard = self.server_address.is_some() && newest.is_none() && began.elapsed() < SERVER_ANSWERS_WITHIN;
            // Among others, this app's node builds blocks once it has the chain: it is connected, it
            // is not fetching blocks it lacks, and its newest block is a recent one (or the whole
            // network stands still). Fetching the chain takes minutes, so until then the app mines
            // through the network's always-on node, and the window says how far the fetching is.
            // Where there is no such node to ask, the processor is left alone meanwhile.
            //
            // A node is not fetching for a moment between two stretches of the chain, and when the
            // last blocks are in but not yet put in their order; "recent" is ten minutes to the node.
            // So where the network's node has said how far the chain goes, this app's node is taken
            // to have it only once it is that far too.
            //
            // A node that is given one node to stay with builds on what it has, however old: it
            // has nobody to wait for. Not while it is taking a longer chain from that
            // node, though (after the computer slept, or the connection was gone for a while): a
            // block built on the old end meanwhile is dropped as soon as the rest is in. And where
            // there is a network's node to ask, not before that has said how far the chain goes,
            // nor on an end that is far behind it: its one line can have been gone for hours, and
            // between two stretches of a long fetch it takes nothing for a moment.
            let own = match self.node.joins {
                true => !apart && !unheard && self.has_the_chain().await,
                false => !unheard && !self.takes_a_longer_chain().await,
            };
            let template = if own {
                Some(rpc.get_block_template(rewards.next(), vec![]).await.map_err(text)?).filter(|template| {
                    (!self.node.joins || template.is_synced)
                        && newest.is_none_or(|newest| template.block.header.daa_score + OWN_NODE_MAY_BE_BEHIND >= newest)
                })
            } else {
                None
            };
            let Some(template) = template else {
                let mined = self.mine_through_server(rewards, found, &mut newest).await;
                // Out of step: the network's node serves the mining, so the network is there, and
                // this app's node neither has the chain nor fetches it. The mining goes on through
                // the network's node for as long as that lasts, and the log says when it began.
                //
                // The app does not start itself again for it. A run that ends while its node is
                // in that state can end before the next run is started (the node's last steps
                // fail there, and a failure of that kind ends the process on the spot): the app
                // would stay closed, and a closed app mines nothing.
                if !mined || !self.node.joins || self.takes_a_longer_chain().await {
                    in_step_at = Instant::now();
                }
                let out_of_step = in_step_at.elapsed() >= OUT_OF_STEP_AT_MOST;
                if out_of_step && !self.out_of_step.swap(true, Ordering::SeqCst) {
                    warn!(
                        "This app's node has not had the chain for {} minutes and is not fetching it: the mining goes on through the network's node",
                        OUT_OF_STEP_AT_MOST.as_secs() / 60
                    );
                } else if !out_of_step {
                    self.out_of_step.store(false, Ordering::SeqCst);
                }
                if fetching.is_none() || said.elapsed() >= Duration::from_secs(1) {
                    let (fetched, left) = match rpc.get_block_dag_info().await {
                        // Apart from the others there is no telling how far it is
                        Ok(_) if apart => (None, None),
                        Ok(here) => {
                            // A node counts from the oldest block it keeps, which is not the first of
                            // the chain once old blocks are left out; the chain is measured from there
                            let oldest = here.virtual_daa_score.saturating_sub(here.block_count);
                            // With no node to say how far the chain goes, the age of this node's
                            // newest block does: the network makes ten blocks a second
                            let length = match newest {
                                Some(newest) => Some(newest.saturating_sub(oldest)),
                                None => {
                                    Self::tip_age(rpc.as_ref()).await.map(|age| here.block_count + age.as_secs() * BLOCKS_A_SECOND)
                                }
                            };
                            fetching.get_or_insert_default().measure(Instant::now(), here.header_count, here.block_count, length)
                        }
                        Err(_) => (None, None),
                    };
                    fetching.get_or_insert_default();
                    progress(MiningProgress { done: *found, total: blocks, waiting: !mined, fetched, left });
                    said = Instant::now();
                }
                if !mined {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                continue;
            };
            if fetching.take().is_some() {
                progress(MiningProgress { done: *found, total: blocks, waiting: false, fetched: None, left: None });
            }
            in_step_at = Instant::now();
            self.out_of_step.store(false, Ordering::SeqCst);
            spent.template += asks.elapsed();
            let places = Instant::now();
            let mut block = template.block;
            self.notes_what_it_pays(&block);
            // The node needs a moment to put a block it was just given under the next one. A block
            // built before that would only stand beside the last.
            let mut waited = 0;
            while last_parents.as_ref() == Some(&block.header.parents_by_level) && waited < 500 {
                tokio::time::sleep(Duration::from_millis(1)).await;
                waited += 1;
                block = rpc.get_block_template(rewards.next(), vec![]).await.map_err(text)?.block;
            }
            spent.placing += places.elapsed();
            let searches = Instant::now();
            let mut header: Header = (&block.header).try_into().map_err(text)?;
            if self.network != NetworkType::Simnet {
                // What was told up to here is about blocks this template already builds on
                while news.is_some_and(|news| news.try_recv().is_ok()) {}
                let give_up = Arc::new(AtomicBool::new(false));
                let (unsolved, stop, hashes) = (header.clone(), give_up.clone(), self.hashes.clone());
                let mut search = tokio::task::spawn_blocking(move || find_nonce(&unsolved, &stop, &hashes));
                let nonce = loop {
                    tokio::select! {
                        nonce = &mut search => break nonce.map_err(text)?,
                        _ = self.stopped_mining.notified() => give_up.store(true, Ordering::SeqCst),
                        told = async { news.expect("checked by the branch").recv().await }, if news.is_some() => {
                            // The node has another template. If it builds on other blocks, this one is old.
                            let newest = rpc.get_block_template(rewards.next(), vec![]).await.map_err(text)?.block.header;
                            if told.is_err() || newest.parents_by_level != block.header.parents_by_level {
                                if !give_up.swap(true, Ordering::SeqCst) {
                                    self.gave_up_for_newer.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                };
                spent.search += searches.elapsed();
                let Some(nonce) = nonce else {
                    spent.given_up += 1;
                    continue;
                };
                header.nonce = nonce;
                header.finalize();
                block.header.nonce = nonce;
            }
            let parents = block.header.parents_by_level.clone();
            let hands_in = Instant::now();
            let taken = rpc.submit_block(block, false).await.map_err(text)?.report.is_success();
            spent.handing_in += hands_in.elapsed();
            if !taken {
                // Among other miners a block can come too late to be taken; alone it cannot
                if blocks == 0 {
                    continue;
                }
                return Err("The node turned the mined block down.".into());
            }
            last_parents = Some(parents);
            found_at = Some(Instant::now());
            spent.blocks += 1;
            *found += 1;
            self.blocks.lock().unwrap().found(Instant::now(), header.hash);
            // A set number of blocks is mined one on another, so wait until the node has taken this one in
            if blocks != 0 {
                let mut waited = 0;
                while rpc.get_block_dag_info().await.map_err(text)?.sink != header.hash {
                    waited += 1;
                    if waited > 5000 {
                        return Err("The node did not take the mined block in.".into());
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            let last = blocks != 0 && *found == blocks;
            if last || if blocks == 0 { said.elapsed() >= MINING_SAYS_EVERY } else { *found % 20 == 0 } {
                progress(MiningProgress { done: *found, total: blocks, waiting: false, fetched: None, left: None });
                said = Instant::now();
            }
        }
        Ok(())
    }

    /// The connection to the network's always-on node, made when it is first asked for. None when
    /// this app has no such node to ask, or when it cannot be reached just now.
    async fn mining_server(&self) -> Option<Arc<server::Server>> {
        let address = self.server_address.as_ref()?;
        let mut held = self.server.lock().await;
        if server::Server::standing(&mut held).is_none() {
            match server::Server::connect(address, self.network).await {
                Ok(server) => {
                    info!("Mining through the network's node while this one fetches the chain");
                    *held = Some(Arc::new(server));
                }
                Err(err) => {
                    warn!("The network's node could not be reached: {err}");
                    *self.server_failed.lock().unwrap() = Some(Instant::now());
                }
            }
        }
        held.clone()
    }

    /// Asks the network's always-on node, beside the mining, how far the chain goes and whether
    /// `block`, which was this app's newest some seconds ago, is in its chain (`apart_by`). Where
    /// the node cannot be reached, or is behind itself, there is nothing to go by and this app's
    /// node is trusted.
    fn ask_server_of_our_block(&self, block: Option<kaspa_rpc_core::RpcHash>) {
        let Some(address) = self.server_address.clone() else { return };
        if self.asking_of_our_blocks.swap(true, Ordering::SeqCst) {
            return;
        }
        let (held, apart, asking, said, network) =
            (self.server.clone(), self.apart.clone(), self.asking_of_our_blocks.clone(), self.server_chain.clone(), self.network);
        tokio::spawn(async move {
            let server = {
                let mut held = held.lock().await;
                if server::Server::standing(&mut held).is_none() {
                    *held = server::Server::connect(&address, network).await.ok().map(Arc::new);
                }
                held.clone()
            };
            let answer = match &server {
                Some(server) => {
                    let rpc = server.rpc();
                    tokio::time::timeout(SERVER_ANSWERS_WITHIN, async {
                        let in_its_chain = async {
                            match block {
                                Some(block) => Some(rpc.get_current_block_color(block).await.ok().map(|color| color.blue)),
                                None => None,
                            }
                        };
                        tokio::join!(in_its_chain, rpc.get_sync_status(), rpc.get_block_dag_info())
                    })
                    .await
                    .ok()
                }
                None => None,
            };
            let is_apart = match answer {
                Some((blue, Ok(true), Ok(chain))) => {
                    said.store(chain.virtual_daa_score, Ordering::SeqCst);
                    blue.is_some_and(|blue| apart_by(blue, Some(chain.sink) == block))
                }
                _ => false,
            };
            if is_apart != apart.swap(is_apart, Ordering::SeqCst) {
                if is_apart {
                    warn!("This node's blocks are not in the chain of the network's node: mining through that node until they are");
                } else {
                    info!("This node's blocks are in the chain of the network's node again");
                }
            }
            asking.store(false, Ordering::SeqCst);
        });
    }

    /// One round of mining through the network's always-on node: a block to work on from it, the
    /// work here, and the finished block back to it. The node puts the reward address this app
    /// names into the block, as this app's own node would. `newest` is given how far that node
    /// says the chain goes (the count every node agrees on, which the difficulty goes by). Returns
    /// whether there was work to do: not when there is no such node, when it cannot be reached or
    /// does not serve miners, or when it is behind itself.
    async fn mine_through_server(&self, rewards: &Rewards, found: &mut u32, newest: &mut Option<u64>) -> bool {
        if self.server_failed.lock().unwrap().is_some_and(|at| at.elapsed() < SERVER_ASKED_AGAIN_AFTER) {
            return false;
        }
        let failed = || *self.server_failed.lock().unwrap() = Some(Instant::now());
        // A press on Stop does not wait for a connection that is being made
        let server = tokio::select! {
            server = self.mining_server() => server,
            _ = self.stopped_mining.notified() => return false,
        };
        let Some(server) = server else { return false };
        let rpc = server.rpc();
        let asked = tokio::time::timeout(SERVER_ANSWERS_WITHIN, async {
            tokio::join!(rpc.get_block_template(rewards.next(), vec![]), rpc.get_block_dag_info())
        });
        let Ok((template, chain)) = asked.await else {
            failed();
            return false;
        };
        if let Ok(chain) = chain {
            *newest = Some(chain.virtual_daa_score);
        }
        let mut block = match template {
            Ok(template) if template.is_synced => template.block,
            Ok(_) => {
                failed();
                return false;
            }
            Err(err) => {
                warn!("The network's node gave no block to work on: {err}");
                failed();
                return false;
            }
        };
        let Ok(mut header) = Header::try_from(&block.header) else {
            failed();
            return false;
        };
        self.notes_what_it_pays(&block);
        let give_up = Arc::new(AtomicBool::new(false));
        let (unsolved, stop, hashes) = (header.clone(), give_up.clone(), self.hashes.clone());
        let mut search = tokio::task::spawn_blocking(move || find_nonce(&unsolved, &stop, &hashes));
        let old = tokio::time::sleep(SERVER_BLOCK_IS_OLD_AFTER);
        tokio::pin!(old);
        let nonce = loop {
            tokio::select! {
                nonce = &mut search => break nonce.ok().flatten(),
                _ = self.stopped_mining.notified() => give_up.store(true, Ordering::SeqCst),
                _ = &mut old, if !give_up.load(Ordering::SeqCst) => give_up.store(true, Ordering::SeqCst),
            }
        };
        // Given up: the next round asks for a newer block
        let Some(nonce) = nonce else { return true };
        header.nonce = nonce;
        header.finalize();
        block.header.nonce = nonce;
        match tokio::time::timeout(SERVER_ANSWERS_WITHIN, rpc.submit_block(block, false)).await {
            Ok(Ok(answer)) if answer.report.is_success() => {
                *found += 1;
                self.blocks.lock().unwrap().found(Instant::now(), header.hash);
            }
            // Among other miners a block can come too late to be taken
            Ok(Ok(_)) => {}
            _ => failed(),
        }
        true
    }

    /// Whether the node is connected to others and is not fetching blocks it lacks from one of them.
    /// Between two stretches of fetching, and until the last blocks that came are put in their
    /// order, the node fetches from nobody and is still not there: it then knows of blocks (their
    /// headers) that are not yet part of its chain.
    /// The node the wallet reads the chain from right now.
    ///
    /// Its own node, wherever that is with the network, and always on a network with no always-on
    /// node to ask. But a node that was away (a computer that slept, an app that was closed for a
    /// day, a first start) fetches what it missed before it is with the network again, minutes
    /// for a day away, and a wallet that waited for it would show old figures all that while. So
    /// while this app's node fetches, the wallet reads through the network's always-on node, as
    /// a wallet in a browser does, over the connection the app mines through meanwhile (through
    /// Tor wherever this app's node hides its address). It goes back to its own node once that
    /// has the chain and is as far as the wallet has read.
    ///
    /// And it never reads from a node of its own that does not hold the chain from the first
    /// block (`own_node_is_whole`): there it stays with the network's node for good.
    ///
    /// None: the wallet has read through the network's node, which cannot be reached this
    /// moment, and this app's node is not as far yet or does not hold the whole chain. Nothing is
    /// asked then: to its own node the wallet's newest blocks would be unknown, as blocks that
    /// left the chain are, or its oldest ones gone.
    async fn asked(&self) -> Option<Asked> {
        if self.server_address.is_none() {
            return Some(Asked::Own);
        }
        if !self.through_server.load(Ordering::SeqCst) {
            // By the newest block's age alone, not by `has_the_chain`: a node that has just found
            // its first peer and not begun to fetch reads for a moment as one that has the chain
            // (a new app's wallet would read its own empty node first)
            if !self.tip_is_old().await {
                return self.own_if_whole().await;
            }
            // The network's node was no further a moment ago (a network on which nothing is
            // mined just now): not asked again at every look
            if self.server_no_better.lock().unwrap().is_some_and(|at| at.elapsed() < SERVER_NO_BETTER_FOR) {
                return self.own_if_whole().await;
            }
            let Some(server) = self.wallet_server().await else { return self.own_if_whole().await };
            // Only a node that is itself with the network is better than this app's own
            if !matches!(tokio::time::timeout(SERVER_ANSWERS_WITHIN, Self::tip_age(server.rpc())).await, Ok(Some(age)) if age < TIP_IS_OLD_AFTER) {
                *self.server_no_better.lock().unwrap() = Some(Instant::now());
                return self.own_if_whole().await;
            }
            self.through_server.store(true, Ordering::SeqCst);
            // What this app's node holds by the time the wallet comes back is asked then
            self.whole.lock().unwrap().take_if(|(whole, _)| *whole);
            info!("The wallet reads through the network's node while this app's node fetches the chain");
            return Some(Asked::Theirs(server));
        }
        let read_to = self.session.lock().await.as_ref().map_or(0, |session| session.wallet.state.blue_score);
        if self.has_the_chain().await
            && self.node.rpc.get_sink_blue_score().await.is_ok_and(|newest| newest >= read_to)
            && self.own_node_is_whole().await == Some(true)
        {
            self.through_server.store(false, Ordering::SeqCst);
            info!("This app's node has the chain: the wallet reads from it again");
            return Some(Asked::Own);
        }
        self.wallet_server().await.map(Asked::Theirs)
    }

    /// This app's own node for the wallet to read from, where it holds the whole chain. Where it
    /// does not, the network's node, for good. None where neither can be asked right now.
    async fn own_if_whole(&self) -> Option<Asked> {
        match self.own_node_is_whole().await {
            Some(true) => Some(Asked::Own),
            Some(false) => {
                self.through_server.store(true, Ordering::SeqCst);
                self.wallet_server().await.map(Asked::Theirs)
            }
            None => None,
        }
    }

    /// Whether this app's own node holds the chain from its first block. None: it does not say
    /// right now (asked again at the next look).
    ///
    /// A node that began on an empty folder after the chain's first blocks were dropped by the
    /// others joins through a later block of the chain and has nothing of before it: a new app,
    /// or one whose stored chain was deleted (`other_rules::left_behind`). It is as good as any
    /// to mine on. But a wallet restored from its phrase on it would begin at the node's oldest
    /// block and show less than it holds (`Wallet::start_late`), and a wallet that has to go far
    /// back would fare the same. So on such a node the wallet reads and pays through the
    /// network's always-on node, which keeps every block.
    ///
    /// That a node does not hold the first blocks stays so, and is not asked again. That it does
    /// is asked again after a while and whenever the wallet comes back from the network's node:
    /// a node that has only its first block holds the chain from there, until it joins.
    async fn own_node_is_whole(&self) -> Option<bool> {
        if let Some((whole, at)) = *self.whole.lock().unwrap() {
            if !whole || at.elapsed() < WHOLE_ASKED_AGAIN_AFTER {
                return Some(whole);
            }
        }
        // With no wallet open nothing is read: its own node is as good an answer as any
        let Some(first) = self.session.lock().await.as_ref().map(|session| session.wallet.first_block()) else { return Some(true) };
        let whole = holds_the_chain_from(self.node.rpc.as_ref(), first).await?;
        if !whole {
            info!("This app's node does not hold the chain's first blocks: the wallet reads and pays through the network's node");
        }
        // A node that is still fetching may yet come to join through a later block: its word
        // that it holds everything is kept only once it has the chain
        if !whole || self.has_the_chain().await {
            *self.whole.lock().unwrap() = Some((whole, Instant::now()));
        }
        Some(whole)
    }

    /// The node a payment goes through, and that is asked what a payment costs: the one the
    /// wallet reads from
    async fn pays_through(&self) -> CommandResult<Asked> {
        if !self.through_server.load(Ordering::SeqCst) {
            return Ok(Asked::Own);
        }
        self.wallet_server().await.map(Asked::Theirs).ok_or_else(|| "The network cannot be reached right now. Try again in a moment.".into())
    }

    /// Hands a finished transaction to the node the wallet pays through
    async fn submit(&self, transaction: &kaspa_consensus_core::tx::Transaction) -> CommandResult<TransactionId> {
        #[cfg(test)]
        if let Some(more) = self.takes_more.lock().unwrap().as_mut() {
            match more.checked_sub(1) {
                Some(less) => *more = less,
                None => return Err("the node did not take it.".into()),
            }
        }
        let asked = self.pays_through().await?;
        asking!(self, asked, |rpc| rpc.submit_transaction(transaction.into(), false).await).map_err(text)
    }

    /// The connection to the network's node, made if there is none. None where there is no such
    /// node, or it could not be reached just now.
    async fn wallet_server(&self) -> Option<Arc<server::Server>> {
        let address = self.server_address.as_ref()?;
        let mut held = self.server.lock().await;
        if server::Server::standing(&mut held).is_none() {
            if self.server_failed.lock().unwrap().is_some_and(|at| at.elapsed() < SERVER_ASKED_AGAIN_AFTER) {
                return None;
            }
            match server::Server::connect(address, self.network).await {
                Ok(server) => *held = Some(Arc::new(server)),
                Err(err) => {
                    warn!("The network's node could not be reached for the wallet: {err}");
                    *self.server_failed.lock().unwrap() = Some(Instant::now());
                }
            }
        }
        held.clone()
    }

    /// How long ago a node's newest block was made, going by the time written in it. None where
    /// the node does not say.
    async fn tip_age(rpc: &impl RpcApi) -> Option<Duration> {
        let sink = rpc.get_sink().await.ok()?;
        let block = rpc.get_block(sink.sink, false).await.ok()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_millis() as u64);
        Some(Duration::from_millis(now.saturating_sub(block.header.timestamp)))
    }

    async fn has_the_chain(&self) -> bool {
        let rpc = &self.node.rpc;
        let Ok(peers) = rpc.get_connected_peer_info().await else { return false };
        if peers.peer_info.is_empty() || peers.peer_info.iter().any(|peer| peer.is_ibd_peer) {
            return false;
        }
        rpc.get_block_count().await.is_ok_and(|chain| chain.header_count <= chain.block_count + HEADERS_AHEAD_AT_MOST)
    }

    /// Whether the node is fetching blocks it lacks from one of its peers right now. A node with
    /// no peer, or with peers that have nothing it lacks, is not.
    async fn takes_a_longer_chain(&self) -> bool {
        let Ok(peers) = self.node.rpc.get_connected_peer_info().await else { return false };
        peers.peer_info.iter().any(|peer| peer.is_ibd_peer)
    }

    /// Whether the node's newest block was made long ago, going by the time written in it
    async fn tip_is_old(&self) -> bool {
        Self::tip_is_old_of(self.node.rpc.as_ref()).await
    }

    async fn tip_is_old_of(rpc: &impl RpcApi) -> bool {
        Self::tip_age(rpc).await.is_some_and(|age| age >= TIP_IS_OLD_AFTER)
    }

    /// Brings the unlocked wallet up to date with the chain. Returns whether anything changed.
    /// While blocks arrive the wallet stays a little behind the newest one; once the chain has
    /// stood still for a moment it reads up to it.
    ///
    /// The wallet is held only to put a question together and to apply the node's answer to it,
    /// never while the node is asked and never from one answer to the next. A wallet with much to
    /// read (restored from its phrase, or gone back after blocks left the chain) takes minutes,
    /// and the screens, a payment and the closing of the app all need the wallet meanwhile.
    /// `reading` is called now and then during such a read, for the screen to show how far it is.
    async fn sync(&self, reading: &impl Fn()) -> bool {
        match self.asked().await {
            Some(Asked::Own) => self.sync_from(self.node.rpc.as_ref(), true, reading).await,
            Some(Asked::Theirs(server)) => self.sync_from(server.rpc(), false, reading).await,
            None => false,
        }
    }

    /// `sync`, from the node the wallet reads from now. `own`: that is this app's own node.
    async fn sync_from(&self, rpc: &impl RpcApi, own: bool, reading: &impl Fn()) -> bool {
        let newest = rpc.get_sink_blue_score().await.ok();
        if let Some(newest) = newest {
            if !own {
                self.server_newest.store(newest, Ordering::SeqCst);
            }
            self.begin_check(rpc, own, newest).await;
        }
        let mut changed = false;
        let mut paced = false;
        let mut said = Instant::now();
        // When it was last asked whether the wallet passes over. None: it is asked now.
        let mut looked = Some(Instant::now());
        loop {
            if self.closing.load(Ordering::Relaxed) {
                return changed;
            }
            // A node that was still making its tree when this reading began may have it by now
            if let Some(newest) = newest.filter(|_| looked.is_none_or(|looked| looked.elapsed() >= LOOKS_EVERY)) {
                self.begin_check(rpc, own, newest).await;
                looked = Some(Instant::now());
            }
            let question = {
                let mut session = self.session.lock().await;
                let Some(session) = session.as_mut() else { return changed };
                if !paced {
                    if let Some(newest) = newest {
                        if session.pace.is_new() && Self::tip_is_old_of(rpc).await {
                            session.pace.found_still(newest);
                        }
                        session.wallet.stay_behind(session.pace.at(newest, Instant::now()));
                    }
                    paced = true;
                }
                // A wallet made new first finds where it begins, which is questions of its own
                if let Some(block) = session.wallet.made_at() {
                    let with_the_network = !Self::tip_is_old_of(rpc).await;
                    // This node is not there yet: it is still fetching the chain, and nothing of
                    // before the block is this wallet's. The wallet waits for it. Having the block
                    // is not enough: a node that fetches a chain has blocks long before it has
                    // followed the chain up to them, and a wallet that began now would begin
                    // wherever the node is, with all the blocks from there on to read.
                    let there = match rpc.get_block(block, false).await {
                        Ok(noted) => rpc.get_sink_blue_score().await.is_ok_and(|newest| newest >= noted.header.blue_score),
                        Err(_) => false,
                    };
                    if !there {
                        let mut since = self.made_unknown_since.lock().unwrap();
                        if !with_the_network {
                            *since = None;
                            return changed;
                        }
                        if since.get_or_insert_with(Instant::now).elapsed() < MADE_BLOCK_UNKNOWN_FOR {
                            return changed;
                        }
                        warn!("The block this wallet was to begin under never came: it reads the whole chain");
                        session.wallet.read_everything();
                        let _ = std::fs::remove_file(self.made_path());
                        continue;
                    }
                    // A node that is fetching the chain may not be able to say yet: asked again later
                    let began = match with_the_network {
                        true => session.wallet.begin_where_made(rpc).await,
                        false => session.wallet.try_begin_where_made(rpc).await,
                    };
                    if !session.wallet.begins_where_made() {
                        // Saved at once: the next start goes on from here, and needs the note no more
                        session.save_cost = self.save_cache(session);
                        session.saved = Instant::now();
                        let _ = std::fs::remove_file(self.made_path());
                    }
                    match began {
                        Ok(()) => {
                            changed = true;
                            continue;
                        }
                        Err(_) if !with_the_network => return changed,
                        Err(err) => return changed | Self::trouble(session, &err),
                    }
                }
                session.wallet.sync_question()
            };
            let answer = Wallet::sync_ask(rpc, &question).await;
            let mut session = self.session.lock().await;
            let Some(session) = session.as_mut() else { return changed };
            // Locked and opened again meanwhile: the answer is to a question this wallet does not ask
            if !session.wallet.asks(&question) {
                paced = false;
                continue;
            }
            let more = match session.wallet.sync_apply(rpc, answer).await {
                Ok((read, more)) => {
                    changed |= read;
                    session.trouble = None;
                    more
                }
                // The wallet may have gone back before it failed, so the screen is told
                Err(err) => return changed | Self::trouble(session, &err),
            };
            if !more {
                session.read_to = newest.or(session.read_to);
                // Once for a wallet that was opened: how long a start takes is read from the log
                if !session.told_up_to_date && !Self::tip_is_old_of(rpc).await {
                    session.told_up_to_date = true;
                    info!(
                        "The wallet is up to date {:.1} s after it was opened, {:.1} s after the app started{}{}",
                        session.opened.elapsed().as_secs_f64(),
                        app_started().elapsed().as_secs_f64(),
                        if own { "" } else { ", read through the network's node" },
                        if session.check.is_some() { ", and mined coins are still being counted" } else { "" }
                    );
                }
            }
            // A wallet that reads the chain anew is as far behind as a wallet gets: whether it
            // passes over is asked before it reads a block
            if session.wallet.state.cursor.is_none() {
                looked = None;
            }
            if changed {
                self.save_if_due(session);
            }
            if !more {
                return changed;
            }
            if said.elapsed() >= READING_SAYS_EVERY {
                reading();
                said = Instant::now();
            }
        }
    }

    /// Whether this app's node can tell a wallet right now which blocks to pass over. It keeps a
    /// tree for that, which it begins to make at the first question of this kind it ever gets (a
    /// minute or two for a long chain) and keeps level from then on: until it is, the answer is no.
    async fn node_passes_over(&self) -> bool {
        Self::passes_over(self.node.rpc.as_ref()).await
    }

    async fn passes_over(rpc: &impl RpcApi) -> bool {
        let Ok(sink) = rpc.get_sink().await else { return false };
        rpc.get_wallet_skip_short(sink.sink, None).await.is_ok()
    }

    /// Has a wallet that is far behind pass over the blocks that hold rewards and nothing else,
    /// with a second wallet of its phrase reading them behind it (see `Check`). Not while this
    /// node still fetches the chain: how far behind the wallet is, is not known then.
    async fn begin_check(&self, rpc: &impl RpcApi, own: bool, newest: u64) {
        let wanted = |session: &Session| {
            let wallet = &session.wallet;
            // The second wallet begins as a copy of all this one holds, written down at once:
            // the more notes, the further behind a wallet has to be for that to be the faster way
            let from = PASSES_OVER_FROM.max(wallet.state.notes.len() as u64 / PASSES_OVER_NOTES);
            let far = newest.saturating_sub(wallet.state.blue_score) >= from;
            session.check.is_none() && far && !wallet.begins_where_made() && !wallet.passes_to_where_made()
        };
        if !self.session.lock().await.as_ref().is_some_and(wanted) {
            return;
        }
        // Asked with the wallet let go. Until the node's tree is level the wallet reads block by
        // block, as it did before there was this way.
        if (own && self.node.joins && !self.has_the_chain().await) || !Self::passes_over(rpc).await {
            return;
        }
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut().filter(|session| wanted(session)) else { return };
        let check = session.wallet.beside(session.wallet.state.clone());
        // Saved before the wallet passes over anything: from then on that file is what says so
        let Ok(save_cost) = self.save_check(&session.vault, &check) else { return };
        session.wallet.pass_over_rewards(true);
        // From here on the wallet on screen keeps what it sees spent, for what the second one finds
        session.wallet.keep_spends(Some(Default::default()));
        session.check = Some(Check { wallet: check, saved: Instant::now(), save_cost });
        self.save_spends(session);
    }

    /// Ends the reading of the second wallet: its file goes last, after what the wallet on
    /// screen holds was saved
    fn end_check(&self, session: &mut Session) {
        session.check = None;
        session.wallet.pass_over_rewards(false);
        session.wallet.keep_spends(None);
        // First of all the settled state of the wallet that passed over: it holds no reward,
        // and must not be there beside what is saved now
        self.drop_stale_settled(session);
        session.save_cost = self.save_cache(session);
        session.saved = Instant::now();
        let _ = std::fs::remove_file(self.file_of(CHECK_FILES));
        let _ = std::fs::remove_file(self.file_of(SPENDS_FILES));
    }

    /// Fetches the notes of the wallet's private payments that did not come with them: it passed
    /// over the blocks they are in (see `dahba_wallet::Memos`). One part of the chain at a time,
    /// from the node the wallet reads from, once it has read up to the newest block. Returns
    /// whether it found any.
    async fn fetch_memos(&self) -> bool {
        if self.memos_failed.lock().unwrap().is_some_and(|failed| failed.elapsed() < MEMOS_AGAIN_AFTER) {
            return false;
        }
        let question = {
            let held = self.session.lock().await;
            let Some(session) = held.as_ref().filter(|session| session.read_to.is_some()) else { return false };
            let Some(question) = session.wallet.memo_question() else { return false };
            question
        };
        // Asked with the wallet let go, as everything of the node's is
        let Some(asked) = self.asked().await else { return false };
        let Some(answer) = asking!(self, asked, |rpc| Wallet::memo_ask(rpc, &question).await) else {
            *self.memos_failed.lock().unwrap() = Some(Instant::now());
            return false;
        };
        *self.memos_failed.lock().unwrap() = None;
        let mut held = self.session.lock().await;
        let Some(session) = held.as_mut() else { return false };
        let found = session.wallet.memo_apply(answer);
        if found {
            self.save_if_due(session);
        }
        found
    }

    /// Reads on with the second wallet (see `Check`) until it has caught up with the one on
    /// screen, which then takes over what it has read. The wallet on screen keeps following the
    /// chain meanwhile. Returns whether anything changed.
    async fn check_rewards(&self, reading: &impl Fn()) -> bool {
        match self.asked().await {
            Some(Asked::Own) => self.check_rewards_from(self.node.rpc.as_ref(), reading).await,
            Some(Asked::Theirs(server)) => self.check_rewards_from(server.rpc(), reading).await,
            None => false,
        }
    }

    async fn check_rewards_from(&self, rpc: &impl RpcApi, reading: &impl Fn()) -> bool {
        let mut changed = false;
        let mut looked = Instant::now();
        loop {
            if self.closing.load(Ordering::Relaxed) {
                return changed;
            }
            let question = {
                let mut held = self.session.lock().await;
                let Some(session) = held.as_mut() else { return changed };
                let Session { wallet, check, .. } = session;
                let Some(check) = check.as_mut() else { return changed };
                // The wallet on screen read something that did not hold and reads every block
                // again itself: nothing is left for a second one to find
                if !wallet.passes_over_rewards() {
                    self.end_check(session);
                    return true;
                }
                check.wallet.keep_up_with(wallet);
                check.wallet.sync_question()
            };
            let answer = Wallet::sync_ask(rpc, &question).await;
            let mut held = self.session.lock().await;
            let Some(session) = held.as_mut() else { return changed };
            let Some(check) = session.check.as_mut().filter(|check| check.wallet.asks(&question)) else { continue };
            let Ok((_, more)) = check.wallet.sync_apply(rpc, answer).await else { return changed };
            if !more {
                // Caught up. Taken over once it is not behind the wallet on screen, so that
                // nothing shown goes away for a moment: at the next look if not now.
                if check.wallet.state.blue_score < session.wallet.state.blue_score {
                    return changed;
                }
                let check = session.check.take().expect("it was there a line ago");
                session.wallet.take_from(check.wallet);
                self.end_check(session);
                return true;
            }
            // No more often than a save's cost allows: it is the whole of what was found, every time
            let (took, bytes) = check.save_cost;
            if check.saved.elapsed() >= between_saves(CACHE_INTERVAL, took, bytes) {
                if let Ok(cost) = self.save_check(&session.vault, &check.wallet) {
                    check.save_cost = cost;
                }
                check.saved = Instant::now();
            }
            drop(held);
            if looked.elapsed() >= LOOKS_EVERY {
                changed |= self.sync(reading).await;
                // How far the second wallet is shows on the screen
                reading();
                looked = Instant::now();
            }
        }
    }

    /// Notes why the wallet could not read the chain. Trouble that lasts is said once: returns
    /// whether this is news.
    fn trouble(session: &mut Session, err: &dahba_wallet::Error) -> bool {
        let trouble = Some(err.to_string());
        let news = session.trouble != trouble;
        if news {
            warn!("The wallet could not read the chain: {err}");
            session.trouble = trouble;
        }
        news
    }

    /// Keeps the unlocked wallet in step with the chain for as long as the node runs, and calls
    /// `changed` whenever the screen has something new to show.
    async fn follow_chain(&self, changed: impl Fn()) {
        let rpc = &self.node.rpc;
        let (sender, blocks) = async_channel::unbounded();
        let listener = rpc.register_new_listener(ChannelConnection::new("dahba-app", sender, ChannelType::Closable));
        if let Err(err) = rpc.start_notify(listener, Scope::VirtualDaaScoreChanged(VirtualDaaScoreChangedScope {})).await {
            warn!("The node does not tell of new blocks ({err}), so the wallet looks for them every {FALLBACK:?}");
        }
        // What the chain takes in, told by this app's own node: a payment this app sent is done
        // when it is among that, a second after it went, while the wallet reads the chain some
        // seconds behind (see `dahba_wallet::Handed`). A wallet that reads through the network's
        // node while this one fetches the chain is told nothing here, and shows the payment
        // when it has read it.
        let (sender, taken_in) = async_channel::unbounded();
        let listener = rpc.register_new_listener(ChannelConnection::new("dahba-app-payments", sender, ChannelType::Closable));
        let says = rpc.get_server_info().await.ok().map(|node| (node.rpc_api_version, node.rpc_api_revision));
        let hears = rpc.start_notify(listener, Handed::asks(says)).await.is_ok();
        let hear = async {
            while hears && let Ok(told) = taken_in.recv().await {
                if self.handed.lock().unwrap().hears(&told) {
                    changed();
                }
            }
            // The node has stopped, or does not tell: the reading of the chain below ends this
            std::future::pending::<()>().await
        };
        let follow = async {
            // The node's tree for wallets is begun as soon as the node has the chain, whether or not a
            // wallet needs it yet: the day one is far behind, the tree is level
            let mut tree = (false, Instant::now());
            loop {
                if self.closing.load(Ordering::Relaxed) {
                    return;
                }
                if !tree.0 && tree.1.elapsed() >= LOOKS_EVERY && !(self.node.joins && !self.has_the_chain().await) {
                    tree = (self.node_passes_over().await, Instant::now());
                }
                let new_block = tokio::select! {
                    block = blocks.recv() => match block {
                        Ok(_) => true,
                        // The node has stopped
                        Err(_) => return,
                    },
                    _ = self.opened.notified() => false,
                    // This app's node tells of the blocks it fetches, not of the network's newest
                    _ = tokio::time::sleep(if self.through_server.load(Ordering::SeqCst) { SERVER_LOOKED_AT_EVERY } else { FALLBACK }) => false,
                };
                while blocks.try_recv().is_ok() {}
                if self.sync(&changed).await || new_block {
                    changed();
                }
                if self.check_rewards(&changed).await {
                    changed();
                }
                if self.fetch_memos().await {
                    changed();
                }
                tokio::time::sleep(SETTLE).await;
            }
        };
        tokio::select! {
            _ = follow => {}
            _ = hear => {}
        }
    }
}

/// The app as it runs now. It is on one network at a time, with that network's node and the
/// wallet's reading of that network's chain, and a switch of networks puts another `App` in its
/// place while the window stays open.
struct Running {
    /// The app, and what follows the chain for it. None for the moment of a switch in which the
    /// node of one network has stopped and the other's has not started.
    now: Mutex<Option<(Arc<App>, [tauri::async_runtime::JoinHandle<()>; 2])>>,
    /// Held for as long as a switch takes. Whatever the screens ask meanwhile waits for it.
    switching: AsyncMutex<()>,
    /// Whether a switch left a node that had not stopped in time: it still works on its files
    left_working: AtomicBool,
    /// Where the app keeps its files, on whichever network
    dir: PathBuf,
}

impl Running {
    fn start(app: Arc<App>, handle: &AppHandle) -> Self {
        let dir = app.dir.clone();
        let following = follow(&app, handle);
        Self { now: Mutex::new(Some((app, following))), switching: AsyncMutex::new(()), left_working: AtomicBool::new(false), dir }
    }

    /// The app on the network it runs at this moment, if it is not between two
    fn now(&self) -> Option<Arc<App>> {
        self.now.lock().unwrap().as_ref().map(|(app, _)| app.clone())
    }

    /// The app once no switch of networks is under way
    async fn settled(&self) -> Arc<App> {
        let _settled = self.switching.lock().await;
        self.now().expect("an app runs whenever no switch is under way")
    }

    /// Takes the app to the public test network, or back to the main one, without closing it:
    /// the choice is saved, the node of the network that is left is stopped and the other one's
    /// started, and a wallet that was open is open on the other network too, with no password
    /// asked. Mining ends, as it would at a closing of the app.
    async fn switch(&self, on: bool, handle: &AppHandle) -> CommandResult<()> {
        let _switching = self.switching.lock().await;
        let old = self.now().expect("an app runs whenever no switch is under way");
        if old.updating.load(Ordering::Relaxed) {
            return Err("The update is on its way.".into());
        }
        old.set_test_network(on)?;
        let network = if on { NetworkType::Testnet } else { NetworkType::Mainnet };
        if network == old.network {
            return Ok(());
        }
        let started = Instant::now();
        // As at a closing: mining ends, the wallet stops reading the chain and is saved once
        // whatever holds it (a payment being made, a save) has let go
        old.stop_mining();
        old.closing.store(true, Ordering::SeqCst);
        let session = old.session.lock().await.take();
        if let Some(session) = session.as_ref() {
            old.save_all(session);
        }
        let (dir, update) = (old.dir.clone(), old.update.lock().unwrap().clone());
        // The node that is left has to be gone from memory before the other starts: the two
        // share what the system lets one program open, and a later switch back starts a node on
        // the files of this one. It is gone when nothing holds its app any more.
        let following = self.now.lock().unwrap().take().map(|(_, following)| following);
        for following in following.into_iter().flatten() {
            following.abort();
            let _ = following.await;
        }
        let (gone, is_gone) = tokio::sync::oneshot::channel();
        *old.node.gone.lock().unwrap() = Some(gone);
        // Not for ever (`NODE_STOPS_WITHIN`). Past that the app starts again on the picked
        // network, which is saved: the window closes and comes back, and the wallet asks for its
        // password.
        if !tauri::async_runtime::spawn_blocking(move || node_stops(&old)).await.unwrap_or(false) {
            self.left_working.store(true, Ordering::SeqCst);
            starts_again(handle);
        }
        // What may still hold it is a command on its last steps, such as the mining that was just
        // told to end. Should something keep it, the app starts again the same way.
        if tokio::time::timeout(LEAVING_WAITS, is_gone).await.is_err() {
            warn!("The node that was left was still held after {LEAVING_WAITS:?}: the app starts again");
            starts_again(handle);
        }
        let stopped = started.elapsed();
        let app = tauri::async_runtime::spawn_blocking(move || Arc::new(App::start(dir, network))).await.map_err(text)?;
        *app.update.lock().unwrap() = update;
        if let Some(Session { vault, has_password, .. }) = session {
            app.asks_password.store(has_password, Ordering::SeqCst);
            match app.read_wallet_open(vault) {
                Ok((wallet, vault)) => app.open(wallet, vault, has_password).await,
                Err(err) => warn!("The wallet did not open on {network} without its password: {err}"),
            }
        }
        let following = follow(&app, handle);
        *self.now.lock().unwrap() = Some((app, following));
        info!("The app went over to {network} in {:?}, of which {stopped:?} for the node it left to stop", started.elapsed());
        let _ = handle.emit(STATUS_CHANGED, ());
        let _ = handle.emit(CHANGED, ());
        Ok(())
    }
}

/// The app as it runs now, for what is not a command of the screens
async fn settled(handle: &AppHandle) -> Arc<App> {
    handle.state::<Running>().settled().await
}

/// Keeps an app's wallet in step with its chain and combines for it in the background, for as
/// long as its node runs. The screens are told whenever there is something new to show.
fn follow(app: &Arc<App>, handle: &AppHandle) -> [tauri::async_runtime::JoinHandle<()>; 2] {
    let told = |handle: &AppHandle| {
        let handle = handle.clone();
        move || {
            let _ = handle.emit(CHANGED, ());
        }
    };
    let (chain, changed) = (app.clone(), told(handle));
    let (combining, combined) = (app.clone(), told(handle));
    [
        tauri::async_runtime::spawn(async move { chain.follow_chain(changed).await }),
        tauri::async_runtime::spawn(async move { combining.combine_in_background(combined).await }),
    ]
}

#[tauri::command]
async fn status(apps: tauri::State<'_, Running>) -> CommandResult<Status> {
    let app = apps.settled().await;
    Ok(app.status().await)
}

#[tauri::command]
async fn new_seed_phrase(apps: tauri::State<'_, Running>, words: usize) -> CommandResult<String> {
    let app = apps.settled().await;
    let phrase = app.new_seed_phrase(words)?;
    // Asked beside the screen that shows the words: the network's node is a connection through
    // Tor away while this app's own node fetches the chain, and the words take longer to write down
    tauri::async_runtime::spawn(async move { app.note_where_made().await });
    Ok(phrase)
}

#[tauri::command]
async fn create_wallet(apps: tauri::State<'_, Running>, phrase: String, password: String, replace: Option<bool>) -> CommandResult<()> {
    let app = apps.settled().await;
    match replace {
        Some(true) => app.replace_wallet(phrase, password).await,
        _ => app.create_wallet(phrase, password).await,
    }
}

#[tauri::command]
async fn unlock(apps: tauri::State<'_, Running>, password: String) -> CommandResult<()> {
    let app = apps.settled().await;
    app.unlock(password).await
}

#[tauri::command]
async fn lock(apps: tauri::State<'_, Running>) -> CommandResult<()> {
    let app = apps.settled().await;
    app.lock().await;
    Ok(())
}

#[tauri::command]
async fn seed_phrase(apps: tauri::State<'_, Running>, password: String) -> CommandResult<String> {
    let app = apps.settled().await;
    Ok(app.read_phrase(&password)?.1)
}

#[tauri::command]
async fn transactions(apps: tauri::State<'_, Running>, kinds: Vec<String>, limit: usize) -> CommandResult<Transactions> {
    let app = apps.settled().await;
    app.transactions(kinds, limit).await
}

#[tauri::command]
async fn overview(apps: tauri::State<'_, Running>) -> CommandResult<Overview> {
    let app = apps.settled().await;
    app.overview().await
}

#[tauri::command]
async fn new_public_address(apps: tauri::State<'_, Running>, handle: AppHandle) -> CommandResult<String> {
    let app = apps.settled().await;
    let address = app.new_public_address().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(address)
}

#[tauri::command]
async fn new_private_address(apps: tauri::State<'_, Running>, handle: AppHandle) -> CommandResult<String> {
    let app = apps.settled().await;
    let address = app.new_private_address().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(address)
}

#[tauri::command]
async fn quote(apps: tauri::State<'_, Running>, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<Quote> {
    let app = apps.settled().await;
    app.quote(from, to, memo, amount).await
}

#[tauri::command]
async fn waits(apps: tauri::State<'_, Running>, ids: Vec<String>) -> CommandResult<Vec<String>> {
    let app = apps.settled().await;
    app.waits(ids).await
}

#[tauri::command]
async fn prove_ahead(apps: tauri::State<'_, Running>, from: String, to: Option<String>, memo: Option<String>, amount: String) -> CommandResult<()> {
    let app = apps.settled().await;
    app.prove_ahead(from, to, memo, amount).await
}

#[tauri::command]
async fn send(
    apps: tauri::State<'_, Running>,
    handle: AppHandle,
    from: String,
    to: Option<String>,
    memo: Option<String>,
    amount: String,
    fee: String,
) -> CommandResult<String> {
    let app = apps.settled().await;
    let id = app
        .send(from, to, memo, amount, fee, |progress| {
            let _ = handle.emit(SEND_PROGRESS, progress);
            let _ = handle.emit(CHANGED, ());
        })
        .await?;
    let _ = handle.emit(CHANGED, ());
    Ok(id)
}

#[tauri::command]
async fn tokens(apps: tauri::State<'_, Running>) -> CommandResult<TokensAnswer> {
    let app = apps.settled().await;
    app.tokens().await
}

#[tauri::command]
async fn swap_quote(apps: tauri::State<'_, Running>, token: String, side: String, amount: String) -> CommandResult<SwapQuote> {
    let app = apps.settled().await;
    app.swap_quote(token_id(&token)?, &side, &amount).await
}

#[tauri::command]
async fn swap(
    apps: tauri::State<'_, Running>,
    handle: AppHandle,
    token: String,
    side: String,
    amount: String,
    least: Option<String>,
) -> CommandResult<Traded> {
    let app = apps.settled().await;
    let told = |progress| {
        let _ = handle.emit(SEND_PROGRESS, progress);
        let _ = handle.emit(CHANGED, ());
    };
    let traded = app.swap(token_id(&token)?, &side, &amount, least.as_deref(), told).await;
    let _ = handle.emit(CHANGED, ());
    traded
}

#[tauri::command]
async fn token_quote(
    apps: tauri::State<'_, Running>,
    token: String,
    from: Option<String>,
    to: Option<String>,
    amount: String,
    note: Option<String>,
    memo: Option<String>,
) -> CommandResult<TokenQuote> {
    let app = apps.settled().await;
    app.token_quote(token_id(&token)?, from.as_deref(), to.as_deref(), &amount, note.as_deref(), memo.as_deref()).await
}

#[tauri::command]
async fn token_prove_ahead(
    apps: tauri::State<'_, Running>,
    token: String,
    from: Option<String>,
    to: Option<String>,
    amount: String,
    note: Option<String>,
    memo: Option<String>,
) -> CommandResult<()> {
    let app = apps.settled().await;
    app.token_prove_ahead(token_id(&token)?, from.as_deref(), to.as_deref(), &amount, note.as_deref(), memo.as_deref()).await
}

/// `unaddressed`: the payment is to an address that is not typed yet
#[tauri::command]
async fn token_coins_ahead(
    apps: tauri::State<'_, Running>,
    token: String,
    from: Option<String>,
    to: Option<String>,
    unaddressed: Option<bool>,
) -> CommandResult<()> {
    let app = apps.settled().await;
    app.token_coins_ahead(token_id(&token)?, from.as_deref(), to.as_deref(), unaddressed == Some(true)).await;
    Ok(())
}

/// `amount`: none yet, where the window has just opened
#[tauri::command]
async fn swap_ahead(apps: tauri::State<'_, Running>, token: String, side: String, amount: Option<String>) -> CommandResult<()> {
    let app = apps.settled().await;
    app.swap_ahead(token_id(&token)?, &side, amount.as_deref().unwrap_or_default()).await;
    Ok(())
}

/// The key private payments are proven with is built when this app starts: nothing is left to do
/// when a form asks for it, as the screens do for the engine in a browser
#[tauri::command]
fn warm_up() {}

#[tauri::command]
async fn token_send(
    apps: tauri::State<'_, Running>,
    handle: AppHandle,
    token: String,
    from: Option<String>,
    to: Option<String>,
    amount: String,
    note: Option<String>,
    memo: Option<String>,
) -> CommandResult<String> {
    let app = apps.settled().await;
    let told = |progress| {
        let _ = handle.emit(SEND_PROGRESS, progress);
        let _ = handle.emit(CHANGED, ());
    };
    let sent = app.token_send(token_id(&token)?, from.as_deref(), to.as_deref(), &amount, note.as_deref(), memo.as_deref(), told).await;
    let _ = handle.emit(CHANGED, ());
    sent
}

#[tauri::command]
async fn combine(apps: tauri::State<'_, Running>, handle: AppHandle) -> CommandResult<Combined> {
    let app = apps.settled().await;
    let combined = app.combine().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(combined)
}

#[tauri::command]
async fn set_auto_combine(apps: tauri::State<'_, Running>, handle: AppHandle, on: bool) -> CommandResult<()> {
    let app = apps.settled().await;
    app.set_auto_combine(on);
    let _ = handle.emit(CHANGED, ());
    Ok(())
}

#[tauri::command]
async fn mining_key(apps: tauri::State<'_, Running>) -> CommandResult<String> {
    let app = apps.settled().await;
    app.mining_key().await
}

#[tauri::command]
async fn mine(apps: tauri::State<'_, Running>, handle: AppHandle, blocks: u32) -> CommandResult<u32> {
    let app = apps.settled().await;
    mines(&app, &handle, blocks).await
}

/// Mines and tells the screens how it goes and when it ended, whoever started it
async fn mines(app: &App, handle: &AppHandle, blocks: u32) -> CommandResult<u32> {
    let result = app
        .mine_telling(
            blocks,
            |progress| {
                let _ = handle.emit(MINING_PROGRESS, progress);
            },
            |stats| {
                let _ = handle.emit(MINING_STATS, stats);
            },
        )
        .await;
    // A start refused because the app mines already has ended nothing
    if result.as_ref().err().map(String::as_str) != Some(ALREADY_MINING) {
        let _ = handle.emit(MINING_ENDED, result.as_ref().ok());
    }
    result
}

#[tauri::command]
async fn set_mine_with(apps: tauri::State<'_, Running>, with: String) -> CommandResult<()> {
    let app = apps.settled().await;
    app.set_mine_with(with)
}

#[tauri::command]
async fn miner(apps: tauri::State<'_, Running>) -> CommandResult<Miner> {
    let app = apps.settled().await;
    Ok(app.miner().await)
}

#[tauri::command]
async fn stop_mining(apps: tauri::State<'_, Running>) -> CommandResult<()> {
    let app = apps.settled().await;
    app.stop_mining();
    Ok(())
}

/// A mining that was going on when the app started again for a newer version of itself goes on
/// without waiting for the window: a computer left to mine may have its screen locked or asleep,
/// and a window that does not draw starts nothing. A wallet with a password is not opened by
/// that: its mining goes on with the addresses it made before the restart (`Carried`), or,
/// where an app from before those left none, once the window has its password (`Miner::resumes`).
fn mining_goes_on(handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let app = settled(&handle).await;
        if app.resumes.load(Ordering::SeqCst) && (app.wallet_status().await.unlocked || app.carried.lock().unwrap().is_some()) {
            let _ = mines(&app, &handle, 0).await;
        }
    });
}

/// Asks the address in `tauri.conf.json` for a newer version of the app. What it answers is taken
/// only with a signature of the update key, whose public half is in that file too.
#[cfg(desktop)]
async fn newer_version(handle: &AppHandle) -> CommandResult<Option<tauri_plugin_updater::Update>> {
    use tauri_plugin_updater::UpdaterExt;
    let asked = match handle.updater_builder().timeout(UPDATE_ANSWERS_WITHIN).build() {
        Ok(updater) => updater.check().await,
        Err(err) => Err(err),
    };
    // The reason is for the log; the screen says what it means for the person
    asked.map_err(|err| {
        warn!("Asking for a newer version failed: {err}");
        "Could not check for a newer version.".to_string()
    })
}

/// Asks for a newer version, remembers the answer and tells the screens when it is news
#[cfg(desktop)]
async fn look_for_update(handle: &AppHandle) -> CommandResult<UpdateStatus> {
    let found = newer_version(handle).await?.map(|update| Newer {
        needed: behind_the_rules(&update.raw_json, &update.current_version),
        version: update.version,
    });
    // A whole new version brings its own screens
    let pack = match found {
        Some(_) => None,
        None => newer_screens(handle).await.and_then(|offer| offered_screens(handle, &offer)),
    };
    let news = settled(handle).await.found_update(found) | handle.state::<Arc<screens::Screens>>().found(pack);
    if news {
        let _ = handle.emit(UPDATE_CHANGED, ());
    }
    Ok(update_status_of(handle).await)
}

#[cfg(not(desktop))]
async fn look_for_update(handle: &AppHandle) -> CommandResult<UpdateStatus> {
    Ok(update_status_of(handle).await)
}

/// What the screens are told about updates: a whole new version, or newer screens for this one
async fn update_status_of(handle: &AppHandle) -> UpdateStatus {
    #[cfg_attr(not(desktop), allow(unused_mut))]
    let mut status = settled(handle).await.update_status();
    #[cfg(desktop)]
    {
        status.small = status.available.is_none() && handle.state::<Arc<screens::Screens>>().offered() > 0;
    }
    status
}

/// Where the app keeps its files. Another folder can be named for a second copy of the app, which
/// must not share the first one's data.
fn data_dir<M: Manager<tauri::Wry>>(app: &M) -> tauri::Result<PathBuf> {
    match std::env::var_os(DATA_DIR_VARIABLE) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => app.path().app_data_dir(),
    }
}

/// One of the updater's settings in `tauri.conf.json`
#[cfg(desktop)]
fn updater_setting<'a>(config: &'a tauri::Config, name: &str) -> Option<&'a serde_json::Value> {
    config.plugins.0.get("updater")?.get(name)
}

/// The public half of the update key
#[cfg(desktop)]
fn update_key(config: &tauri::Config) -> String {
    updater_setting(config, "pubkey").and_then(|key| key.as_str()).unwrap_or_default().to_string()
}

/// Where newer screens are offered: beside the file a whole new version is offered in
#[cfg(desktop)]
fn screens_address(config: &tauri::Config) -> Option<tauri::Url> {
    beside_the_offer(updater_setting(config, "endpoints")?.get(0)?.as_str()?)
}

/// The screens' offer is in the folder of the address a whole version is asked at, whatever the
/// file there is called
#[cfg(desktop)]
fn beside_the_offer(whole: &str) -> Option<tauri::Url> {
    tauri::Url::parse(whole).ok()?.join("screens.json").ok()
}

/// The number of the pack an offer is for, when it is for this version of the program
#[cfg(desktop)]
fn offered_screens(handle: &AppHandle, offer: &tauri_plugin_updater::Update) -> Option<u64> {
    screens::offered_number(&handle.package_info().version, &offer.version.parse().ok()?)
}

/// Asks the download site for screens newer than the ones on screen, made for this version of the
/// program (src/screens.rs). The offer has the form of a whole version's, under the name
/// "screens" in place of a kind of machine, and its number after the version: "0.2.3+4". No
/// answer, or none that fits, is no offer.
#[cfg(desktop)]
async fn newer_screens(handle: &AppHandle) -> Option<tauri_plugin_updater::Update> {
    use tauri_plugin_updater::UpdaterExt;
    let address = screens_address(handle.config())?;
    let shown = handle.state::<Arc<screens::Screens>>().number();
    let never = screens::dropped(&handle.state::<Running>().dir, &handle.package_info().version.to_string());
    let newer = move |program: semver::Version, offer: tauri_plugin_updater::RemoteRelease| {
        screens::offered_number(&program, &offer.version).is_some_and(|number| number > shown && !never.contains(&number))
    };
    let asked = match handle
        .updater_builder()
        .timeout(UPDATE_ANSWERS_WITHIN)
        .target("screens")
        .version_comparator(newer)
        .endpoints(vec![address])
        .and_then(|builder| builder.build())
    {
        Ok(updater) => updater.check().await,
        Err(err) => Err(err),
    };
    asked.unwrap_or_else(|err| {
        kaspa_core::debug!("No word on newer screens: {err}");
        None
    })
}

/// Fetches the newer screens, keeps them and shows them. The file is checked against the update
/// key before it is kept. The program goes on as it is: node, wallet and miner are not touched.
#[cfg(desktop)]
async fn show_newer_screens(handle: &AppHandle) -> CommandResult<()> {
    let mut offer = newer_screens(handle).await.ok_or("This is the newest version.")?;
    offer.timeout = Some(SCREENS_ARRIVE_WITHIN);
    let refused = |err: String| format!("The update was not taken: {err}");
    let mut done = 0u64;
    let says = handle.clone();
    let file = offer
        .download(
            move |chunk, total| {
                done = done.saturating_add(chunk as u64);
                let _ = says.emit(UPDATE_PROGRESS, UpdateProgress { done, total });
            },
            || (),
        )
        .await
        .map_err(|err| refused(err.to_string()))?;
    let key = update_key(handle.config());
    let version = handle.package_info().version.to_string();
    // The number the offer was made under is the number in the signed file
    let number = screens::open(&file, &offer.signature, &key, &version).map_err(refused)?.number;
    if offered_screens(handle, &offer) != Some(number) {
        return Err(refused(format!("offered as {}, the file says {number}", offer.version)));
    }
    let shown = handle.state::<Arc<screens::Screens>>();
    shown.take(&handle.state::<Running>().dir, &file, &offer.signature, &key, &version).map_err(refused)?;
    info!("Screens {number} for version {version} are shown");
    let _ = handle.emit(UPDATE_CHANGED, ());
    reload_windows(handle);
    watch_screens(handle.clone());
    Ok(())
}

#[cfg(desktop)]
fn reload_windows(handle: &AppHandle) {
    for window in handle.webview_windows().values() {
        let _ = window.reload();
    }
}

/// Gives a page shown from a pack its time to report in. If it does not, the screens the program
/// was built with come back and that pack is not taken again: no update of the screens can leave
/// the app without screens.
#[cfg(desktop)]
fn watch_screens(handle: AppHandle) {
    let shown = handle.state::<Arc<screens::Screens>>().inner().clone();
    let number = shown.number();
    if number == 0 {
        return;
    }
    tauri::async_runtime::spawn(async move {
        // Counted in seconds this program ran: a machine put to sleep meanwhile is not held
        // against the page
        for _ in 0..screens::COMES_UP_WITHIN {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if shown.is_up() || shown.number() != number {
                return;
            }
        }
        if shown.drop_pack(&handle.state::<Running>().dir, &handle.package_info().version.to_string()) {
            warn!("Screens {number} did not come up: back to the ones this version was built with");
            reload_windows(&handle);
        }
    });
}

/// Fetches the newer version, puts it in this one's place and opens it. The file is checked against
/// the update key before anything is replaced; nothing of the wallet's data is touched.
#[cfg(desktop)]
async fn replace_with_newer(handle: &AppHandle, by_itself: bool) -> CommandResult<()> {
    let Some(mut update) = newer_version(handle).await? else {
        // No new program: newer screens, if there are any, are the update
        return show_newer_screens(handle).await;
    };
    update.timeout = Some(UPDATE_ARRIVES_WITHIN);
    let mut done = 0u64;
    let says = handle.clone();
    let file = update
        .download(
            move |chunk, total| {
                done = done.saturating_add(chunk as u64);
                let _ = says.emit(UPDATE_PROGRESS, UpdateProgress { done, total });
            },
            || (),
        )
        .await
        .map_err(|err| format!("The update was not taken: {err}"))?;
    if by_itself {
        // The file took its time to arrive: somebody may be at the window by now
        let app = settled(handle).await;
        if !takes_by_itself(&app.moment().await) {
            return Err("The app is in use: the update waits.".into());
        }
        tries_by_itself(&app.dir, &update.version);
    }
    // On Windows the installer is started and this process ends right there, so the wallet's state
    // is saved and the node stopped first. On a Mac the new app is put in place beside the running
    // one, and the restart below ends this one the usual way (`RunEvent::Exit`).
    #[cfg(windows)]
    {
        let app = settled(handle).await;
        // Before the mining is told to end: what was going on is what goes on after
        app.mining_goes_on_after_restart().await;
        app.stop_mining();
        // The wallet stops reading the chain, so that it is free to be saved
        app.closing.store(true, Ordering::SeqCst);
        if let Some(session) = app.session.lock().await.as_ref() {
            app.save_all(session);
        }
        // Not for ever: the installer ends this process, stopped node or not (`NODE_STOPS_WITHIN`)
        let stops = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || node_stops(&stops)).await;
    }
    if let Err(err) = update.install(file) {
        // With the node stopped this copy is of no use: open it again as it was
        #[cfg(windows)]
        starts_again(handle);
        #[cfg(not(windows))]
        return Err(format!("The update could not be put in place: {err}"));
    }
    let app = settled(handle).await;
    app.mining_goes_on_after_restart().await;
    // The wallet stops reading the chain, so that this run can end at once
    app.closing.store(true, Ordering::SeqCst);
    starts_again(handle);
}

#[cfg(not(desktop))]
async fn replace_with_newer(_: &AppHandle, _: bool) -> CommandResult<()> {
    Err("This device gets its updates from its app store.".into())
}

#[tauri::command]
async fn update_status(handle: AppHandle) -> CommandResult<UpdateStatus> {
    Ok(update_status_of(&handle).await)
}

/// The page on screen says it came up (src/screens.rs)
#[tauri::command]
async fn screens_ready(handle: AppHandle) -> CommandResult<()> {
    #[cfg(desktop)]
    handle.state::<Arc<screens::Screens>>().reported();
    #[cfg(not(desktop))]
    let _ = handle;
    Ok(())
}

/// Where anyone can look a transaction up
const EXPLORER: &str = "https://explorer.dahba.cash";

/// The explorer's page of a transaction. An id is 64 hex digits and nothing else, and the address
/// is put together here: whatever the page in the window hands over, no other address is opened.
fn explorer_page(id: &str) -> CommandResult<String> {
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("That is not a transaction.".into());
    }
    Ok(format!("{EXPLORER}/tx/{}", id.to_ascii_lowercase()))
}

/// Opens a transaction's page on the explorer in the computer's own browser. The app's window
/// follows no link by itself. The explorer knows the main network alone: on any other the screens
/// show no link, and nothing is opened.
#[tauri::command]
async fn explorer(apps: tauri::State<'_, Running>, id: String) -> CommandResult<()> {
    let app = apps.settled().await;
    if app.network != NetworkType::Mainnet {
        return Err("The explorer shows mainnet only.".into());
    }
    open_in_browser(explorer_page(&id)?)
}

/// How much of the end of the node's log of warnings a report of something that failed carries
const LOG_TAIL: u64 = 4000;

/// The last warnings and errors the app's node wrote down, for the report of something that
/// failed. The screens send it only while "Share diagnostics" is on in Settings, and take every
/// address out first (`app/src/diagnostics.ts`). Empty where the node has written none.
#[tauri::command]
async fn log_tail(apps: tauri::State<'_, Running>) -> CommandResult<String> {
    let app = apps.settled().await;
    Ok(last_warnings(&app.dir.join("node")))
}

/// The end of `logs/dahba_err.log` of the network that wrote last, from its first whole line
fn last_warnings(node_dir: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let newest = std::fs::read_dir(node_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("logs").join("dahba_err.log"))
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .max_by_key(|(at, _)| *at);
    let Some((_, path)) = newest else { return String::new() };
    let Ok(mut file) = std::fs::File::open(path) else { return String::new() };
    let length = file.metadata().map(|file| file.len()).unwrap_or(0);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(length.saturating_sub(LOG_TAIL))).is_err() || file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    match text.find('\n') {
        Some(end) if length > LOG_TAIL => text[end + 1..].to_string(),
        _ => text.into_owned(),
    }
}

/// The chart of the coin against the dollar, on Dahba's own site
const CHART: &str = "https://dahba.cash/chart";

/// Opens the chart in the computer's own browser. The address is this one and no other: the
/// page in the window hands nothing over. The chart is of the main network alone.
#[tauri::command]
async fn chart(apps: tauri::State<'_, Running>) -> CommandResult<()> {
    let app = apps.settled().await;
    if app.network != NetworkType::Mainnet {
        return Err("The chart shows mainnet only.".into());
    }
    open_in_browser(CHART.to_string())
}

/// Hands a page to the computer's own browser. Only ever a page whose address was put together
/// here (`explorer_page`, `CHART`).
fn open_in_browser(page: String) -> CommandResult<()> {
    // A test build opens nothing on the computer it runs on
    #[cfg(all(desktop, not(feature = "e2e")))]
    {
        #[cfg(target_os = "macos")]
        let mut browser = std::process::Command::new("/usr/bin/open");
        #[cfg(target_os = "windows")]
        let mut browser = {
            let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let mut command = std::process::Command::new(system.join("System32").join("rundll32.exe"));
            command.arg("url.dll,FileProtocolHandler");
            command
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let mut browser = std::process::Command::new("xdg-open");
        let mut opening = browser.arg(&page).spawn().map_err(|_| "The browser did not open.".to_string())?;
        // The helper is gone in a moment; it is waited for so that none of it stays behind
        std::thread::spawn(move || opening.wait());
    }
    #[cfg(not(all(desktop, not(feature = "e2e"))))]
    let _ = page;
    Ok(())
}

/// Asks now, whether or not the app asks by itself
#[tauri::command]
async fn check_for_update(handle: AppHandle) -> CommandResult<UpdateStatus> {
    look_for_update(&handle).await
}

/// Goes to the public test network, or back to the main one, in the open window: the choice is
/// saved, and the app is on the other network when this returns, with the same wallet, open if it
/// was open (`Running::switch`).
#[tauri::command]
async fn set_test_network(apps: tauri::State<'_, Running>, handle: AppHandle, on: bool) -> CommandResult<()> {
    apps.switch(on, &handle).await
}

/// The network a start of the app runs: the one named from outside, else the one of its settings
fn network_to_run(named: Option<&str>, dir: &Path) -> NetworkType {
    match named {
        Some("test") => NetworkType::Simnet,
        _ if Settings::load(dir).test_network => NetworkType::Testnet,
        _ => NetworkType::Mainnet,
    }
}

/// Whether the computer opens the app when its user signs in. None where the app does not offer that.
#[tauri::command]
fn opens_with_computer() -> Option<bool> {
    at_login::is_on()
}

#[tauri::command]
fn set_opens_with_computer(on: bool) -> CommandResult<()> {
    at_login::set(on)
}

#[tauri::command]
async fn set_check_updates(apps: tauri::State<'_, Running>, handle: AppHandle, on: bool) -> CommandResult<()> {
    let app = apps.settled().await;
    app.set_check_updates(on);
    let _ = handle.emit(UPDATE_CHANGED, ());
    Ok(())
}

#[tauri::command]
async fn install_update(apps: tauri::State<'_, Running>, handle: AppHandle) -> CommandResult<()> {
    let app = apps.settled().await;
    take_update(&app, &handle, false).await
}

/// Fetches what is newer and puts it in place, for a press or by itself, one at a time. The
/// screens are told when it begins and when it came back without a new app.
async fn take_update(app: &App, handle: &AppHandle, by_itself: bool) -> CommandResult<()> {
    if app.updating.swap(true, Ordering::Relaxed) {
        return Err("The update is on its way.".into());
    }
    let _ = handle.emit(UPDATE_CHANGED, ());
    let result = replace_with_newer(handle, by_itself).await;
    app.updating.store(false, Ordering::Relaxed);
    let _ = handle.emit(UPDATE_CHANGED, ());
    result
}

/// The window says that a key or a button was pressed in it. An app that takes a newer version
/// by itself waits until that has not happened for a while.
#[tauri::command]
fn touched() {
    *TOUCHED.lock().unwrap() = Some(Instant::now());
}

/// Whether this user can put another app in this one's place without being asked for an
/// administrator's password. On a Mac the app may have been put in Applications by another user
/// of the computer: the update then asks for that password, which is for a press and not for a
/// box that comes up by itself.
#[cfg(desktop)]
fn replaces_itself_unasked() -> bool {
    #[cfg(target_os = "macos")]
    return {
        use std::os::unix::ffi::OsStrExt;
        let writable = |path: &Path| {
            std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
        };
        // .../Dahba.app/Contents/MacOS/dahba
        std::env::current_exe()
            .ok()
            .and_then(|program| program.ancestors().nth(3).map(Path::to_path_buf))
            .is_some_and(|bundle| bundle.parent().is_some_and(writable) && writable(&bundle))
    };
    #[cfg(not(target_os = "macos"))]
    return true;
}

/// Takes a newer version, or newer screens, without a press, once one was found and the moment is
/// right (`takes_by_itself`). "Update now" stays on screen all along, for whoever does not want
/// to wait for that moment, and is all there is for a version this app could not put in place.
#[cfg(desktop)]
fn updates_by_itself(handle: AppHandle) {
    // A test build drives its window by a script and is updated by it, unless the test is of this
    if cfg!(feature = "e2e") && std::env::var_os("DAHBA_E2E_UPDATES_ITSELF").is_none() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let (mut failed, mut rests) = (0u32, Duration::ZERO);
        loop {
            tokio::time::sleep(UPDATE_LOOKS_EVERY.max(std::mem::take(&mut rests))).await;
            let status = update_status_of(&handle).await;
            if status.installing || (status.available.is_none() && !status.small) {
                continue;
            }
            let app = settled(&handle).await;
            if !takes_by_itself(&app.moment().await) {
                continue;
            }
            if let Some(version) = &status.available {
                if tried_by_itself(&app.dir, version) >= UPDATE_TRIES || !replaces_itself_unasked() {
                    continue;
                }
            }
            info!("Nobody is at the window: taking the update without a press");
            // A whole new version does not come back from this: the app starts again
            match take_update(&app, &handle, true).await {
                Ok(()) => failed = 0,
                Err(err) => {
                    failed = failed.saturating_add(1);
                    rests = tries_update_again_after(failed);
                    warn!("The update was not taken by itself, next try in {} s: {err}", rests.as_secs());
                }
            }
        }
    });
}

/// The updater is a part of the desktop app only
#[cfg(desktop)]
fn updating(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder.plugin(tauri_plugin_updater::Builder::new().build())
}

#[cfg(not(desktop))]
fn updating(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
}

/// For the test build only. The script named by `DAHBA_E2E_SCRIPT` is run inside the window once
/// its page has loaded, and each line it sends with the event `e2e-report` is added to the file
/// named by `DAHBA_E2E_OUT`. This is how the whole app, screens and backend together, is driven
/// without a hand on the mouse.
#[cfg(feature = "e2e")]
fn driven(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    use std::io::Write;
    use tauri::Listener;
    builder
        .on_page_load(|webview, payload| {
            if payload.event() != tauri::webview::PageLoadEvent::Finished {
                return;
            }
            // A window a test drives is nobody's wallet: it reports nothing (`app/src/diagnostics.ts`)
            let _ = webview.eval("try { localStorage.setItem('dahba.diagnostics-off', '1') } catch {}");
            if let Some(script) = std::env::var_os("DAHBA_E2E_SCRIPT").and_then(|path| std::fs::read_to_string(path).ok()) {
                let _ = webview.eval(script.as_str());
            }
        })
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("e2e")
                .setup(|app, _| {
                    let Some(out) = std::env::var_os("DAHBA_E2E_OUT") else { return Ok(()) };
                    app.listen("e2e-report", move |event| {
                        let line: String = serde_json::from_str(event.payload()).unwrap_or_else(|_| event.payload().to_string());
                        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&out) {
                            let _ = writeln!(file, "{line}");
                        }
                    });
                    Ok(())
                })
                .build(),
        )
}

#[cfg(not(feature = "e2e"))]
fn driven(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder
}

/// When this run of the app began
fn app_started() -> Instant {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    *STARTED.get_or_init(Instant::now)
}

fn main() {
    app_started();
    full_speed_unseen();
    #[cfg_attr(not(desktop), allow(unused_mut))]
    let mut context = tauri::generate_context!();
    // Newer screens that were taken before stand in front of the built-in ones (src/screens.rs)
    #[cfg(desktop)]
    let shown = {
        let shown = Arc::new(screens::Screens::default());
        let kept = shown.clone();
        screens::serve(&mut context, shown.clone(), move |app| {
            if let Ok(dir) = data_dir(app) {
                kept.start(&dir, &update_key(app.config()), &app.package_info().version.to_string());
            }
        });
        shown
    };
    updating(driven(tauri::Builder::default()))
        .setup(move |app| {
            let dir = data_dir(app)?;
            std::fs::create_dir_all(&dir)?;
            #[cfg(desktop)]
            {
                app.manage(shown);
                watch_screens(app.handle().clone());
            }
            let network = network_to_run(std::env::var(NETWORK_VARIABLE).ok().as_deref(), &dir);
            app.manage(Running::start(Arc::new(App::start(dir, network)), app.handle()));
            // Asks for a newer version when the app opens and now and then while it stays open
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut failed = 0u32;
                loop {
                    failed = match settled(&handle).await.check_updates.load(Ordering::Relaxed) {
                        true if look_for_update(&handle).await.is_err() => failed.saturating_add(1),
                        _ => 0,
                    };
                    tokio::time::sleep(asks_for_update_after(failed)).await;
                }
            });
            #[cfg(desktop)]
            updates_by_itself(app.handle().clone());
            mining_goes_on(app.handle().clone());
            // Have the proving key ready before the first private payment
            std::thread::spawn(dahba_wallet::warm_up);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            status,
            new_seed_phrase,
            create_wallet,
            unlock,
            lock,
            seed_phrase,
            overview,
            transactions,
            new_public_address,
            new_private_address,
            quote,
            waits,
            prove_ahead,
            send,
            tokens,
            swap_quote,
            swap,
            token_quote,
            token_prove_ahead,
            token_coins_ahead,
            swap_ahead,
            warm_up,
            token_send,
            combine,
            set_auto_combine,
            mining_key,
            mine,
            miner,
            set_mine_with,
            stop_mining,
            update_status,
            screens_ready,
            check_for_update,
            set_check_updates,
            opens_with_computer,
            set_opens_with_computer,
            set_test_network,
            install_update,
            touched,
            explorer,
            chart,
            log_tail
        ])
        .build(context)
        .expect("the app starts")
        .run(|handle, event| {
            if let RunEvent::Exit = event {
                // Between two networks there is nothing to save or stop: the wallet was saved as
                // the first was left
                let running = handle.state::<Running>();
                let stopped = match running.now() {
                    Some(app) => {
                        app.save_at_closing();
                        node_stops(&app)
                    }
                    None => !running.left_working.load(Ordering::SeqCst),
                };
                if !stopped {
                    // The node still works on its files: this process ends here, without the
                    // steps of an ordinary end, which would take those files from under it
                    #[cfg(target_os = "macos")]
                    {
                        if STARTS_AGAIN.load(Ordering::SeqCst) {
                            opens_anew();
                        }
                        unsafe { libc::_exit(0) }
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, sync::atomic::AtomicU32};

    /// A node in this process takes most of the files the process may open (`fd_budget`): a second
    /// one at the same time cannot start. The tests that start one take turns
    static ONE_NODE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A computer that went off under a mining with no end goes on with it when it is the computer
    /// that opens the app, and an app somebody opens by hand does not mine, then or later
    #[test]
    fn a_mining_goes_on_when_the_computer_opens_the_app() {
        let dir = std::env::temp_dir().join(format!("dahba-with-computer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (on, at_update) = (dir.join(MINING_ON_FILE), dir.join(MINING_GOES_ON_FILE));
        let asked = |with_computer| mining_that_was_going_on(&dir, NetworkType::Simnet, with_computer);

        // Opened by the computer: the mining goes on, once
        std::fs::write(&on, "").unwrap();
        assert!(matches!(asked(true), (true, None)) && !on.exists());
        assert!(matches!(asked(true), (false, None)));
        // Opened by hand: it does not, and neither does a later start by the computer
        std::fs::write(&on, "").unwrap();
        assert!(matches!(asked(false), (false, None)) && !on.exists());
        assert!(matches!(asked(true), (false, None)));
        // An app that starts again for a newer version goes on whoever opened it, and both notes go
        std::fs::write(&on, "").unwrap();
        std::fs::write(&at_update, "").unwrap();
        assert!(matches!(asked(false), (true, None)) && !on.exists() && !at_update.exists());
        // The addresses a wallet with a password left are carried from either note
        let address = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Simnet, State::default()).unwrap().reward_addresses().next();
        std::fs::write(&on, format!("{address}\n")).unwrap();
        assert!(matches!(asked(false), (false, None)), "addresses were carried into an app that does not mine");
        std::fs::write(&on, format!("{address}\n")).unwrap();
        assert!(matches!(asked(true), (true, Some(carried)) if carried.addresses == [address.clone()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app is behind the network's rules when the offer of a newer version names a first
    /// version that follows them and the app is older than that, and in no other case
    #[test]
    fn an_app_older_than_the_rules_is_told_so() {
        let offer = |from: &str| serde_json::json!({ "version": "0.3.1", "rules_from": from });
        assert!(behind_the_rules(&offer("0.3.0"), "0.2.36"));
        assert!(behind_the_rules(&offer("0.2.37"), "0.2.36"));
        // By number, not by letter
        assert!(behind_the_rules(&offer("0.2.100"), "0.2.36") && behind_the_rules(&offer("0.10.0"), "0.9.9"));
        // The app is that version or a later one: the newer version is better, not needed
        assert!(!behind_the_rules(&offer("0.2.36"), "0.2.36"));
        assert!(!behind_the_rules(&offer("0.2.30"), "0.2.36") && !behind_the_rules(&offer("0.2.100"), "0.3.0"));
        // An offer that does not say, or not in three numbers, asks nothing
        assert!(!behind_the_rules(&serde_json::json!({ "version": "0.3.1" }), "0.2.36"));
        for from in ["", "soon", "0.3", "0.3.0.1", "0.3.x", "-1.0.0"] {
            assert!(!behind_the_rules(&offer(from), "0.2.36"), "{from:?}");
        }
        assert!(!behind_the_rules(&serde_json::json!({ "rules_from": 3 }), "0.2.36"));
        assert!(!behind_the_rules(&offer("0.3.0"), "a build of today"));
    }

    /// Work that is done in time is waited for; work that is not is left behind after the limit
    #[test]
    fn work_is_waited_for_no_longer_than_the_limit() {
        assert!(done_within(Duration::from_secs(5), || ()));

        let (ends, ended) = std::sync::mpsc::channel::<()>();
        let (went_on, has_gone_on) = std::sync::mpsc::channel();
        let start = Instant::now();
        let done = done_within(Duration::from_millis(200), move || {
            let _ = ended.recv();
            let _ = went_on.send(());
        });
        assert!(!done, "work that had not ended was called done");
        assert!(start.elapsed() < Duration::from_secs(5), "the wait went past its limit: {:?}", start.elapsed());
        // It was not stopped: it ends in its own time
        drop(ends);
        has_gone_on.recv_timeout(Duration::from_secs(5)).expect("the work that was left behind goes on");
    }

    /// The overview once the wallet has read the chain up to the node's latest block. It does so by
    /// itself, on the node's signal: the wait here is shorter than the fallback timer.
    async fn caught_up(app: &App) -> Overview {
        let patience = FALLBACK / 2;
        let start = Instant::now();
        while start.elapsed() < patience {
            let overview = app.overview().await.unwrap();
            if overview.up_to_date {
                return overview;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the wallet did not catch up with the chain within {patience:?}");
    }

    /// A start of the app runs the network that Settings saved, and the main one where nothing was
    /// saved or the file is from before the test network could be picked. A network named from
    /// outside comes before both.
    #[test]
    fn a_start_runs_the_saved_network() {
        let dir = std::env::temp_dir().join(format!("dahba-network-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(network_to_run(None, &dir), NetworkType::Mainnet);
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"auto_combine":true,"check_updates":true}"#).unwrap();
        assert_eq!(network_to_run(None, &dir), NetworkType::Mainnet);
        Settings { auto_combine: true, check_updates: true, test_network: true, mine_with: fastest() }.save(&dir);
        assert_eq!(network_to_run(None, &dir), NetworkType::Testnet);
        assert_eq!(network_to_run(Some("test"), &dir), NetworkType::Simnet);
        Settings { auto_combine: true, check_updates: true, test_network: false, mine_with: fastest() }.save(&dir);
        assert_eq!(network_to_run(None, &dir), NetworkType::Mainnet);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each kind of computer asks for its own file first, so that a release reaches a kind as soon
    /// as that kind is built, and then for the one file that names every kind. The screens' offer
    /// stays beside them.
    #[cfg(desktop)]
    #[test]
    fn each_kind_of_computer_asks_for_its_own_offer_first() {
        let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let asked: Vec<&str> =
            config["plugins"]["updater"]["endpoints"].as_array().unwrap().iter().map(|address| address.as_str().unwrap()).collect();
        assert_eq!(
            asked,
            ["https://dahba.cash/downloads/latest-{{target}}-{{arch}}.json", "https://dahba.cash/downloads/latest.json"]
        );
        assert_eq!(beside_the_offer(asked[0]).unwrap().as_str(), "https://dahba.cash/downloads/screens.json");
    }

    /// A settings file written before the app could update itself has no word on it
    #[test]
    fn settings_from_before_updates_ask_for_them() {
        let dir = std::env::temp_dir().join(format!("dahba-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"auto_combine":true}"#).unwrap();
        let old = Settings::load(&dir);
        // What a file of then says of combining is not read: it is on, as for a file that says nothing
        assert!(old.auto_combine && old.check_updates);
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"auto_combine":false}"#).unwrap();
        assert!(Settings::load(&dir).auto_combine);
        // Switched off since, it stays off
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"combine_by_itself":false}"#).unwrap();
        assert!(!Settings::load(&dir).auto_combine);
        Settings { auto_combine: true, check_updates: false, test_network: false, mine_with: fastest() }.save(&dir);
        let new = Settings::load(&dir);
        assert!(new.auto_combine && !new.check_updates);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What mines is a setting that is kept: a file from before the setting is the fastest, a pick
    /// is there at the next start, and a card the computer does not have is not taken
    #[test]
    fn what_mines_is_a_setting_that_is_kept() {
        let dir = std::env::temp_dir().join(format!("dahba-mine-with-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"auto_combine":true}"#).unwrap();
        assert_eq!(Settings::load(&dir).mine_with, "fastest");
        Settings { mine_with: "processor".into(), ..Settings::load(&dir) }.save(&dir);
        assert_eq!(Settings::load(&dir).mine_with, "processor");
        assert!(offered_to_mine_with("fastest") && offered_to_mine_with("processor"));
        assert!(!offered_to_mine_with("a card this computer does not have"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every search for a nonce starts from a random number, so the nonces of the blocks this app
    /// mines lie anywhere and not near a number anyone could work out
    #[test]
    fn mining_starts_from_a_random_nonce() {
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.bits = 0x207fffff; // About every second hash passes
        let hashes = AtomicU64::new(0);
        let nonces: Vec<u64> = (0..3).map(|_| find_nonce(&header, &AtomicBool::new(false), &hashes).unwrap()).collect();
        // Three searches tried at least a hash each, and told of every one
        assert!(hashes.load(Ordering::Relaxed) >= 3);
        for (i, a) in nonces.iter().enumerate() {
            for b in &nonces[i + 1..] {
                assert!(a.wrapping_sub(*b).min(b.wrapping_sub(*a)) > 1 << 32, "{nonces:?}");
            }
        }
    }

    /// Only a transaction's id leads to the explorer: anything else the window could hand over is refused
    #[test]
    fn the_explorer_is_opened_for_a_transaction_id_alone() {
        let id = "B089C1A734f3cb8b08ea48297e6bd14c655f00a5b0efdadf827ca4b519ef9b00";
        assert_eq!(explorer_page(id).unwrap(), format!("https://explorer.dahba.cash/tx/{}", id.to_lowercase()));
        for other in [
            "",
            "abc",
            &id[1..],
            &format!("{id}0"),
            &format!("{}/", &id[1..]),
            &format!("{}?", &id[1..]),
            "https://example.com/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(explorer_page(other).is_err(), "{other}");
        }
    }

    /// A search for a nonce that is told to stop gives up, with nothing found
    #[test]
    fn a_search_that_is_stopped_finds_nothing() {
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.bits = 0x0100ffff; // No hash passes in a lifetime
        let stop = Arc::new(AtomicBool::new(false));
        let hashes = Arc::new(AtomicU64::new(0));
        let search = std::thread::spawn({
            let (stop, hashes) = (stop.clone(), hashes.clone());
            move || find_nonce(&header, &stop, &hashes)
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!search.is_finished());
        // The hashes are told while the search goes on, not only at its end
        assert!(hashes.load(Ordering::Relaxed) >= HASHES_TOLD_EVERY);
        stop.store(true, Ordering::SeqCst);
        assert_eq!(search.join().unwrap(), None);
    }

    /// Whether the system has it that this process wants the computer awake: on a Mac the app's
    /// `caffeinate` runs, and the system lists it among those that hold off idle sleep
    #[cfg(target_os = "macos")]
    fn kept_awake() -> bool {
        let ours = format!("caffeinate -i -w {}", std::process::id());
        let found = std::process::Command::new("/usr/bin/pgrep").args(["-f", &ours]).output().unwrap();
        let Some(id) = String::from_utf8_lossy(&found.stdout).lines().next().map(str::to_owned) else { return false };
        let listed = std::process::Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .any(|line| line.contains(&format!("pid {id}(caffeinate)")) && line.contains("PreventUserIdleSystemSleep"))
    }

    /// What keeps a Mac awake while the app starts again is not this app's: the system lists it
    /// among those that hold off idle sleep, it is not tied to this process, and it ends by itself
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_is_kept_awake_over_a_restart() {
        let id = awake::over_a_restart(20).expect("caffeinate starts");
        std::thread::sleep(Duration::from_millis(500));
        let listed = std::process::Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
        let held = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .any(|line| line.contains(&format!("pid {id}(caffeinate)")) && line.contains("PreventUserIdleSystemSleep"));
        let command = std::process::Command::new("/bin/ps").args(["-o", "command=", "-p", &id.to_string()]).output().unwrap();
        let command = String::from_utf8_lossy(&command.stdout).trim().to_owned();
        let _ = std::process::Command::new("/bin/kill").arg(id.to_string()).status();
        assert!(held, "the computer is free to go to sleep while the app starts again");
        assert_eq!(command, "/usr/bin/caffeinate -i -t 20", "it waits for this process, or never ends");
    }

    /// Mining until it is stopped, with real proof of work, among blocks that come from elsewhere:
    /// the app mines on, gives up the block it works on when another one arrives, and stops when
    /// told. A test process holds one node, so it is run by itself:
    /// `cargo test --release -p dahba-app -- mining_starts_and_stops --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn mining_starts_and_stops() {
        let dir = std::env::temp_dir().join(format!("dahba-start-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let rpc = app.node.rpc.clone();
        let said = Arc::new(Mutex::new(Vec::new()));
        let figures = Arc::new(Mutex::new(Vec::new()));
        let miner = app.miner().await;
        println!("{} on {} of {} threads, {}", miner.processor, miner.threads, miner.of_threads, miner.algorithm);
        assert!(miner.threads >= 1 && miner.threads <= miner.of_threads);

        // Mining with no end: it goes on by itself and says how many blocks it has found
        let mining = tokio::spawn({
            let (app, said, figures) = (app.clone(), said.clone(), figures.clone());
            async move {
                app.mine_telling(
                    0,
                    |progress| said.lock().unwrap().push((progress.done, progress.total)),
                    |stats| figures.lock().unwrap().push(stats),
                )
                .await
            }
        });
        while rpc.get_block_dag_info().await.unwrap().block_count < 30 {
            assert!(!mining.is_finished(), "mining ended by itself");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(app.mine(0, |_| ()).await.err().as_deref(), Some(ALREADY_MINING));
        // For a computer that goes off under this mining
        assert!(dir.join(MINING_ON_FILE).exists(), "nothing says that this app mines with no end");
        // An app that starts again for a newer version while it mines like this leaves a note,
        // and the app that opens next says once that the mining is to go on
        assert!(!app.miner().await.resumes && !dir.join(MINING_GOES_ON_FILE).exists());
        app.mining_goes_on_after_restart().await;
        assert!(dir.join(MINING_GOES_ON_FILE).exists(), "nothing says that the mining goes on after the app starts again");
        assert!(mining_was_going_on(&dir) && !dir.join(MINING_GOES_ON_FILE).exists() && !mining_was_going_on(&dir));
        // ...and the computer is kept awake meanwhile by something that outlives this app
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("/usr/bin/pgrep")
                .args(["-f", &format!("caffeinate -i -t {}", AWAKE_OVER_A_RESTART.as_secs())])
                .output()
                .unwrap()
                .status
                .success(),
            "nothing keeps the computer awake while the app starts again"
        );
        // A computer that nobody touches goes to sleep by itself, and then it does not mine
        #[cfg(target_os = "macos")]
        assert!(kept_awake(), "the app mines and the computer is free to go to sleep");

        // Another miner's blocks arrive meanwhile. Each makes the block the app is working on an
        // old one. Finished, it would stand beside the new block instead of on it.
        let other = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        const OTHERS: u64 = 20;
        let mut taken = 0;
        while taken < OTHERS {
            let mut block = rpc.get_block_template(other.next(), vec![]).await.unwrap().block;
            let mut header: Header = (&block.header).try_into().unwrap();
            let unsolved = header.clone();
            let nonce = tokio::task::spawn_blocking(move || find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)))
                .await
                .unwrap()
                .unwrap();
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            if rpc.submit_block(block, false).await.unwrap().report.is_success() {
                taken += 1;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // It told how fast it hashes, and what the node makes of the network, about once a second
        while figures.lock().unwrap().len() < 2 {
            assert!(!mining.is_finished(), "mining ended by itself");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Stopped, it stops: at once, and for good
        app.stop_mining();
        let found = tokio::time::timeout(Duration::from_secs(2), mining).await.expect("mining stops when told").unwrap().unwrap();
        assert!(!dir.join(MINING_ON_FILE).exists(), "a mining that was stopped would go on when the computer starts again");
        // An app that does not mine leaves no note. One that found a note says so until it mines
        // again or Stop is pressed.
        app.mining_goes_on_after_restart().await;
        assert!(!dir.join(MINING_GOES_ON_FILE).exists(), "an app that did not mine would mine after it starts again");
        app.resumes.store(true, Ordering::SeqCst);
        assert!(app.miner().await.resumes);
        app.stop_mining();
        assert!(!app.miner().await.resumes, "Stop was pressed and the mining would still start again");

        #[cfg(target_os = "macos")]
        assert!(!kept_awake(), "the mining is over and the computer is still kept awake");
        let blocks = rpc.get_block_dag_info().await.unwrap().block_count;
        assert!(found >= 30 && u64::from(found) + OTHERS == blocks, "{found} found, {OTHERS} from elsewhere, {blocks} blocks");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(rpc.get_block_dag_info().await.unwrap().block_count, blocks, "blocks came after mining was stopped");
        let said = said.lock().unwrap().clone();
        assert!(!said.is_empty() && said.iter().all(|&(done, total)| total == 0 && done <= found), "{said:?}");
        let figures = figures.lock().unwrap().clone();
        println!("{figures:?}");
        assert!(
            figures.iter().all(|stats| stats.hashrate > 0.0 && stats.difficulty.is_some_and(|difficulty| difficulty > 0.0)),
            "{figures:?}"
        );
        // The network's own figure needs a thousand blocks, which this chain does not have yet
        assert!(
            blocks >= u64::from(NETWORK_RATE_WINDOW) || figures.iter().all(|stats| stats.network_hashrate.is_none()),
            "{figures:?}"
        );

        // A block from elsewhere made the app give up the block it was working on, unless it came
        // while the app was between two blocks: it rests a tenth of a second after each of its own
        // (`OWN_BLOCKS_APART`), which here is a good part of the time. Its own blocks never did.
        let gave_up = app.gave_up_for_newer.load(Ordering::Relaxed);
        println!("{found} blocks found, {OTHERS} from elsewhere, work given up {gave_up} times");
        assert!((OTHERS / 3..=OTHERS).contains(&gave_up), "work was given up {gave_up} times for {OTHERS} blocks from elsewhere");

        // The wallet read all of it, and a set number of blocks can still be mined afterwards
        let overview = caught_up(&app).await;
        assert!(overview.blocks == blocks && parse_amount(&overview.private).unwrap() > 0);
        assert_eq!(app.mine(3, |_| ()).await, Ok(3));
        assert_eq!(rpc.get_block_dag_info().await.unwrap().block_count, blocks + 3);

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the Mining page is told a mining earns, held against what the wallet is paid in the end.
    ///
    /// The page's estimate stands on two figures, and both come from the chain (`earning`): what a
    /// block pays, read from the block the app works on, and which of its blocks the chain pays.
    /// Here a wallet mines on a real node with real work, and afterwards the coins it holds are
    /// exactly its paid blocks times that figure. Whatever a later change of the rules does to
    /// rewards (another size, another way of paying them out), this stops passing as soon as the
    /// page would be told something else than the wallet gets.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_the_page_is_told_a_mining_earns_is_what_the_wallet_is_paid() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-earning-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let rpc = app.node.rpc.clone();
        // Before it has worked on a block the app says nothing of what one pays: it makes no figure up
        assert_eq!(app.miner().await.reward, None);

        let figures = Arc::new(Mutex::new(Vec::new()));
        let mining = tokio::spawn({
            let (app, figures) = (app.clone(), figures.clone());
            async move { app.mine_telling(0, |_| (), |stats| figures.lock().unwrap().push(stats)).await }
        });
        // Until the chain has been asked about enough of the blocks to say which part of them is
        // paid, and the mining has run long enough to be measured by the blocks it finds
        let patience = Instant::now();
        while figures.lock().unwrap().last().is_none_or(|stats: &MiningStats| stats.kept.is_none() || stats.finds == 0.0) {
            assert!(!mining.is_finished(), "mining ended by itself");
            assert!(patience.elapsed() < Duration::from_secs(120), "the chain was never asked about this mining's blocks");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        app.stop_mining();
        let found = tokio::time::timeout(Duration::from_secs(5), mining).await.expect("mining stops when told").unwrap().unwrap();
        let figures = figures.lock().unwrap().clone();
        let told = figures.last().unwrap();
        // One miner alone: every block stands on the one before, and all of them are paid
        assert_eq!(told.kept, Some(1.0), "{figures:?}");
        let reward = told.reward.expect("what a block pays was told while mining");
        assert!(figures.iter().all(|stats| stats.reward.is_none_or(|each| each == reward)), "{figures:?}");
        assert_eq!(app.miner().await.reward, Some(reward), "the figure is gone once the mining is over");
        let pays = (reward * 100_000_000.0).round() as u64;
        assert!(pays > 0);

        // A block is paid by the block after it, and a wallet holds the coins one block later:
        // so some blocks from elsewhere follow, which pay somebody else
        let other = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..3 {
            let mut block = rpc.get_block_template(other.next(), vec![]).await.unwrap().block;
            assert_eq!(block.transactions.first().and_then(|coinbase| earning::block_pays(&coinbase.payload)), Some(pays));
            let mut header: Header = (&block.header).try_into().unwrap();
            let unsolved = header.clone();
            let nonce = tokio::task::spawn_blocking(move || find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)))
                .await
                .unwrap()
                .unwrap();
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(rpc.submit_block(block, false).await.unwrap().report.is_success());
        }
        // The chain is asked about the last blocks too, once they are old enough
        tokio::time::sleep(earning::ASKED_AFTER).await;
        let mut said = Instant::now();
        while !app.blocks.lock().unwrap().due(Instant::now()).is_empty() {
            app.asks_of_its_blocks(&mut said).await;
        }
        let (paid, aside) = app.blocks.lock().unwrap().so_far();
        assert_eq!((paid, aside), (u64::from(found), 0), "{found} blocks found");

        // What the wallet holds is what the page was told: its paid blocks, each at that figure
        let patience = Instant::now();
        let held = loop {
            let overview = caught_up(&app).await;
            let held = parse_amount(&overview.total).unwrap();
            if held >= paid * pays || patience.elapsed() > Duration::from_secs(60) {
                break held;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        println!("{found} blocks found, {paid} paid at {reward} coins, the wallet holds {}", earning::coins(held));
        assert_eq!(held, paid * pays, "the wallet holds another sum than {paid} blocks at {reward} coins");
        // What it was told to expect: the blocks it found a second, all of them paid, at that
        // figure, and never more than the whole network is paid
        // (this chain is too short for the network's hashes to be known, so before the blocks
        // found are enough to go by, the mining is told to expect nothing rather than a guess)
        for stats in &figures {
            // Nothing is said of coins before the app has worked on a block
            let Some(earns) = stats.earns else { continue };
            assert!((0.0..=BLOCKS_A_SECOND as f64).contains(&stats.finds), "{stats:?}");
            assert!((earns - stats.finds * stats.kept.unwrap_or(1.0) * reward).abs() < 1e-9, "{stats:?}");
            assert!(earns <= BLOCKS_A_SECOND as f64 * reward, "{stats:?}");
        }
        assert!(told.finds > 0.0 && told.earns.unwrap() > 0.0, "{told:?}");
        // Over the whole mining it found about what the last figure said it would
        let took = figures.len() as f64;
        println!("{:.2} blocks a second told at the end, {:.2} found over {took} s", told.finds, f64::from(found) / took);

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The app's backend from first launch to a private payment, on its own built-in node.
    /// Creates proofs, so run it with `--release`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_launch_to_private_payment() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let screen_updates = Arc::new(AtomicU32::new(0));
        let follower = tokio::spawn({
            let (app, screen_updates) = (app.clone(), screen_updates.clone());
            async move {
                let changed = || {
                    screen_updates.fetch_add(1, Ordering::Relaxed);
                };
                app.follow_chain(changed).await
            }
        });

        // First launch: no wallet, nothing to show
        let status = app.status().await;
        assert!(!status.has_wallet && !status.unlocked);
        assert_eq!(app.overview().await.err().as_deref(), Some(LOCKED));

        // A wallet made without a password opens by itself, also after a restart, and cannot be locked
        let phrase = new_phrase(12).unwrap();
        app.create_wallet(phrase.clone(), String::new()).await.unwrap();
        for restart in [false, true] {
            if restart {
                *app.session.lock().await = None;
            }
            let status = app.status().await;
            assert!(status.has_wallet && status.unlocked && !status.has_password);
            app.lock().await;
            assert!(app.status().await.unlocked);
        }
        assert_eq!(app.read_phrase("").unwrap().1, phrase);
        assert_eq!(app.read_phrase("a guess").err().as_deref(), Some("Wrong password."));

        // Start over, this time with a password
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        let forgotten = new_phrase(12).unwrap();
        app.create_wallet(forgotten.clone(), "the forgotten one".into()).await.unwrap();
        app.lock().await;
        let status = app.status().await;
        assert!(status.has_wallet && !status.unlocked && status.has_password && status.replaces);

        // Its password is forgotten: another wallet takes its place, only when that is asked for,
        // and one that is turned down leaves it as it was
        let phrase = new_phrase(24).unwrap();
        assert_eq!(app.create_wallet(phrase.clone(), "a long password".into()).await.err().as_deref(), Some("This computer already has a wallet."));
        assert!(app.replace_wallet(phrase.clone(), "short".into()).await.is_err());
        assert!(app.replace_wallet("not a seed phrase".into(), "a long password".into()).await.is_err());
        assert_eq!(app.read_phrase("the forgotten one").unwrap().1, forgotten);
        assert!(!app.status().await.unlocked);
        app.replace_wallet(phrase.clone(), "a long password".into()).await.unwrap();
        assert_eq!(app.read_phrase("the forgotten one").err().as_deref(), Some("Wrong password."));
        let status = app.status().await;
        assert!(status.unlocked && status.has_password);
        assert_eq!(app.read_phrase("").err().as_deref(), Some("Wrong password."));
        assert_eq!(app.read_phrase("a long password").unwrap().1, phrase);
        assert_eq!(app.read_phrase("not it").err().as_deref(), Some("Wrong password."));

        // Mine enough for the first rewards to be spendable. A reward is paid into the private balance,
        // and can be spent once the chain has recorded a tree root that covers it, which it does every
        // hundred blocks.
        let reports = AtomicU32::new(0);
        app.mine(200, |_| {
            reports.fetch_add(1, Ordering::Relaxed);
        })
        .await
        .unwrap();
        assert_eq!(reports.load(Ordering::Relaxed), 10);
        let before = caught_up(&app).await;
        assert!(before.blocks >= 200);
        assert!(screen_updates.load(Ordering::Relaxed) > 0, "the screen is told about new blocks");
        assert_eq!(before.public, "0");
        // The rewards are in the list of transactions, and not among the payments the overview carries
        let mined = app.transactions(vec![], 1).await.unwrap();
        assert_eq!((mined.rows[0].kind, mined.rows[0].name, mined.rows[0].private, mined.more), ("Mined", "mined", true, true));
        assert!(before.activity.is_empty());
        assert!(app.transactions(vec!["sent".into(), "moved_to_public".into()], 50).await.unwrap().rows.is_empty());
        assert!(parse_amount(&before.private_spendable).unwrap() >= parse_amount("1000").unwrap(), "{}", before.private_spendable);
        assert!(before.private_pieces > before.pieces_per_payment, "a piece per mined block: {}", before.private_pieces);
        assert!(app.mining_key().await.unwrap().starts_with("dahbaminesim1"));

        // Move 250 coins to the public balance
        let quote = app.quote("private".into(), None, None, "250".into()).await.unwrap();
        assert!(!quote.to_private);
        assert_eq!(parse_amount(&quote.total), parse_amount(&quote.fee).map(|fee| fee + parse_amount("250").unwrap()));
        assert!(app.quote("public".into(), None, None, "1".into()).await.err().unwrap().starts_with("Not enough funds"));
        assert!(app.quote("private".into(), Some("nonsense".into()), None, "1".into()).await.is_err());
        let too_low = app.send("private".into(), None, None, "250".into(), "0.00000001".into(), |_| ()).await;
        assert_eq!(too_low.err().as_deref(), Some("The network fee went up. Check the new fee and send again."));
        let id = app.send("private".into(), None, None, "250".into(), quote.fee.clone(), |_| ()).await.unwrap();
        assert!(!app.overview().await.unwrap().landed.contains(&id), "no block has it yet");
        app.mine(2, |_| ()).await.unwrap();
        // The node says that the chain took the payment in: what the window that sent it goes by
        let told = async {
            while !app.overview().await.unwrap().landed.contains(&id) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), told).await.expect("the node tells when the chain has taken a payment in");
        let moved = caught_up(&app).await;
        assert_eq!(moved.public, "250");
        assert_eq!(moved.private_spendable, moved.private, "a private payment makes the chain record a root at once");
        let row = moved.activity.iter().find(|row| row.id == id).expect("the payment is in the activity");
        assert_eq!((row.kind, row.direction, row.amount.as_str()), ("Moved to public", "move", "250"));
        // Asked for by its kind, it is found under the rewards of the blocks since
        let asked = app.transactions(vec!["moved_to_public".into()], 50).await.unwrap();
        assert_eq!((asked.rows.len(), asked.rows[0].id.as_str(), asked.more), (1, id.as_str(), false));
        assert!(app.transactions(vec!["a kind of a later version".into()], 50).await.unwrap().rows.is_empty());

        // Combining turns eleven pieces into one. The two blocks that confirm it pay two more rewards.
        let combined = app.combine().await.unwrap();
        assert!(parse_amount(&combined.amount).unwrap() > parse_amount("10000").unwrap(), "{}", combined.amount);
        app.mine(2, |_| ()).await.unwrap();
        let tidy = caught_up(&app).await;
        assert_eq!(tidy.private_pieces, moved.private_pieces - moved.pieces_per_payment + 1 + 2);
        // Nothing left the wallet but the fee, which is what the activity shows
        let combinings = app.transactions(vec!["combined".into()], 50).await.unwrap().rows;
        let row = combinings.iter().find(|row| row.id == combined.id).expect("the combining is in the list of transactions");
        assert_eq!((row.kind, row.name, row.direction, row.amount.as_str()), ("Combined", "combined", "out", combined.fee.as_str()));
        assert!(tidy.activity.iter().all(|row| row.id != combined.id), "a combining is not among the payments the overview carries");
        assert!(
            app.transactions(vec!["sent_privately".into()], 50).await.unwrap().rows.is_empty(),
            "a combining is not a payment sent"
        );

        // The private balance is in many pieces, and one transaction can use eleven. A payment that
        // needs more goes as several transactions, and the screen is told after each.
        // (the largest piece is the one of eleven rewards combined above, so this takes sixteen pieces)
        let reward = parse_amount(&mined.rows[0].amount).unwrap();
        let large = format_amount(25 * reward);
        let quote = app.quote("private".into(), None, None, large.clone()).await.unwrap();
        assert_eq!(quote.transactions, 2);
        // The node takes the first of the two and turns the second down. The refusal says how much
        // went and how much did not, and the screens were told the same after the first.
        *app.takes_more.lock().unwrap() = Some(1);
        let told = Mutex::new(vec![]);
        let stopped = app.send("private".into(), None, None, large.clone(), quote.fee.clone(), |progress| told.lock().unwrap().push(progress)).await.unwrap_err();
        *app.takes_more.lock().unwrap() = None;
        let told = told.into_inner().unwrap();
        assert_eq!(told.len(), 1, "one transaction went out");
        let went = parse_amount(told[0].paid.as_deref().expect("the screens are told how much is paid so far")).unwrap();
        assert!(went > 0 && went < 25 * reward, "{went} of {} went", 25 * reward);
        assert!(told[0].id.is_some());
        assert_eq!(stopped, sent_in_part(true, went, 25 * reward, "the node did not take it."));
        // What is sent again is the rest: its pieces were let go, and with it the whole amount
        // arrived once and nothing of it twice
        let rest = format_amount(25 * reward - went);
        let quote = app.quote("private".into(), None, None, rest.clone()).await.unwrap();
        let told = Mutex::new(vec![]);
        let id = app.send("private".into(), None, None, rest.clone(), quote.fee.clone(), |progress| told.lock().unwrap().push(progress)).await.unwrap();
        let told = told.into_inner().unwrap();
        assert_eq!(told.len(), quote.transactions);
        assert_eq!(told.last().and_then(|last| last.paid.clone()), Some(rest), "after the last one all of it is paid");
        assert_eq!(told.first().and_then(|first| first.id.clone()), Some(id), "the payment is known by its first transaction");
        app.mine(3, |_| ()).await.unwrap();
        let paid = caught_up(&app).await;
        assert_eq!(parse_amount(&paid.public), parse_amount("250").map(|held| held + 25 * reward));

        // The wallet combines by itself from the start, in the background, one transaction at a
        // time: the next step waits until the last one is on the chain. It is a setting, and it is
        // remembered: switched off, nothing is combined, and switched on again it is as at first.
        assert!(paid.auto_combine && !paid.combining);
        assert!(Settings::load(&dir).auto_combine, "a folder that says nothing of it combines");
        app.set_auto_combine(false);
        assert!(!app.combine_step().await, "a wallet that was told not to combined by itself");
        assert!(!Settings::load(&dir).auto_combine);
        assert!(!app.overview().await.unwrap().auto_combine);
        app.set_auto_combine(true);
        assert!(Settings::load(&dir).auto_combine);
        assert!(app.overview().await.unwrap().auto_combine);
        assert!(app.combine_step().await);
        assert!(!app.combine_step().await, "the last combining is still on its way");
        app.mine(2, |_| ()).await.unwrap();
        let combined = caught_up(&app).await;
        assert_eq!(combined.private_pieces, paid.private_pieces - paid.pieces_per_payment + 1 + 2);
        app.set_auto_combine(false);
        assert!(!app.combine_step().await);
        assert!(!Settings::load(&dir).auto_combine);
        assert!(!app.overview().await.unwrap().auto_combine);

        // Pay a private address from the private balance: a new one of its own, with a note. The
        // wallet finds the payment there, so all that leaves the balance is the fee. What was proven
        // ahead of the press without the note is not what goes, and the note costs nothing.
        let fresh = app.new_private_address().await.unwrap();
        assert_ne!(fresh, moved.private_address);
        assert_eq!(app.overview().await.unwrap().private_address, fresh);
        assert!(app.status().await.memos);
        let note = "for the pizza on friday";
        let quote = app.quote("private".into(), Some(fresh.clone()), Some(note.into()), "40".into()).await.unwrap();
        let without = app.quote("private".into(), Some(fresh.clone()), None, "40".into()).await.unwrap();
        assert_eq!(quote.fee, without.fee);
        app.prove_ahead("private".into(), Some(fresh.clone()), None, "40".into()).await.unwrap();
        let id = app.send("private".into(), Some(fresh.clone()), Some(note.into()), "40".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(2, |_| ()).await.unwrap();
        // Nor does a note go to a public address
        let public = app.overview().await.unwrap().public_address;
        assert!(app.quote("public".into(), Some(public), Some(note.into()), "1".into()).await.is_err());

        // Lock, unlock: what was read from the chain is still there, without reading it again
        let open = caught_up(&app).await;
        let row = open.activity.iter().find(|row| row.id == id).expect("the payment is in the activity");
        assert_eq!((row.kind, row.amount.as_str()), ("Sent privately", quote.fee.as_str()));
        assert_eq!(row.memo.as_deref(), Some(note));
        assert_eq!(open.private_address, fresh);
        app.lock().await;
        let status = app.status().await;
        assert!(!status.unlocked && status.has_password);
        assert!(app.unlock("wrong password".into()).await.is_err());
        assert!(app.unlock(String::new()).await.is_err());
        app.unlock("a long password".into()).await.unwrap();
        let reopened = app.overview().await.unwrap();
        assert_eq!((reopened.public, reopened.private, reopened.activity.len()), (open.public, open.private, open.activity.len()));
        assert!(reopened.up_to_date);
        let row = reopened.activity.iter().find(|row| row.id == id).expect("the payment is in the activity");
        assert_eq!(row.memo.as_deref(), Some(note), "the note is kept with the rest");

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// A wallet made new begins where the chain is and reads nothing of before. It still finds
    /// what it is paid from then on, holds what a wallet that read every block holds, and can
    /// spend it: its tree, taken from the node at the block it began at, proves the spend.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wallet_made_new_begins_where_the_chain_is() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-made-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.set_auto_combine(false);
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        // A chain with a history: rewards in the tree, and roots of it recorded
        app.mine(230, |_| ()).await.unwrap();
        let payer = caught_up(&app).await;
        let rpc = app.node.rpc.as_ref();

        // The wallet made now, at the node's newest block
        let phrase = new_phrase(12).unwrap();
        let newest = rpc.get_sink().await.unwrap().sink;
        let mut new = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
        assert!(new.begin_below(rpc, newest).await.unwrap());
        let began = new.state.cursor.expect("it has a block to read on from");
        assert_ne!(began, newest, "it begins under the newest block");
        let block = rpc.get_block(began, false).await.unwrap();
        assert!(block.verbose_data.unwrap().is_chain_block);
        assert_eq!(new.state.blue_score, block.header.blue_score);
        let newest_score = rpc.get_block(newest, false).await.unwrap().header.blue_score;
        assert!(payer.blocks >= 230 && newest_score >= 230);
        assert!((10..30).contains(&(newest_score - new.state.blue_score)), "{} under {newest_score}", new.state.blue_score);
        assert!(new.state.tree.size() > 200, "the tree holds the rewards of before: {}", new.state.tree.size());
        assert_eq!((new.balance().private, new.balance().public), (0, 0));

        // It is paid at its private address and at its public one
        let (private_address, public_address) = (new.private_address(), new.public_address().to_string());
        for (to, amount) in [(private_address, "40"), (public_address, "25")] {
            let quote = app.quote("private".into(), Some(to.clone()), None, amount.into()).await.unwrap();
            app.send("private".into(), Some(to), None, amount.into(), quote.fee.clone(), |_| ()).await.unwrap();
            app.mine(2, |_| ()).await.unwrap();
            caught_up(&app).await;
        }
        new.sync(rpc).await.unwrap();
        let held = new.balance();
        assert_eq!((held.private, held.public), (parse_amount("40").unwrap(), parse_amount("25").unwrap()));

        // A wallet of the same phrase that reads every block holds the same, in the same tree
        let mut whole = Wallet::new(&phrase, NetworkType::Simnet, State::default()).unwrap();
        whole.sync(rpc).await.unwrap();
        assert_eq!((whole.balance().private, whole.balance().public), (held.private, held.public));
        assert_eq!((whole.state.cursor, whole.state.tree.size()), (new.state.cursor, new.state.tree.size()));
        assert_eq!(whole.state.tree.anchored(), new.state.tree.anchored());

        // It spends what it was paid: the node takes the proof made with its tree
        app.session.lock().await.as_mut().unwrap().wallet = new;
        let quote = app.quote("private".into(), None, None, "10".into()).await.unwrap();
        app.send("private".into(), None, None, "10".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(2, |_| ()).await.unwrap();
        let spent = caught_up(&app).await;
        assert_eq!(parse_amount(&spent.public), parse_amount("35"));
        let left = parse_amount("30").unwrap() - parse_amount(&quote.fee).unwrap();
        // The two blocks that confirm it pay their rewards to this wallet now
        assert!(parse_amount(&spent.private).unwrap() >= left, "{}", spent.private);

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ask_for_a_newer_version_that_got_no_answer_is_made_again_soon() {
        // An ask that was answered is made again five minutes later
        assert_eq!(asks_for_update_after(0).as_secs(), 300);
        let waits: Vec<u64> = (1..=8).map(|failed| asks_for_update_after(failed).as_secs()).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1920, 3600]);
        // Never longer than an hour, however long the site is away
        assert_eq!(asks_for_update_after(11), UPDATE_WAITS_AT_MOST);
        assert_eq!(asks_for_update_after(u32::MAX), UPDATE_WAITS_AT_MOST);
    }

    /// A wallet with a password is shut in the app that opens after an update, and its mining
    /// goes on all the same: with addresses the wallet made before, which are its own, until the
    /// password is typed, and with new ones from then on. A test process holds one node, so it is
    /// run by itself:
    /// `cargo test --release -p dahba-app -- a_shut_wallet_is_mined_for --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn a_shut_wallet_is_mined_for_after_an_update() {
        let dir = std::env::temp_dir().join(format!("dahba-mines-shut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), "a long password".into()).await.unwrap();
        app.mine(3, |_| ()).await.unwrap();
        caught_up(&app).await;
        let mined = async || app.transactions(vec!["mined".into()], TRANSACTIONS_AT_MOST).await.unwrap().rows.len();
        let before = mined().await;

        // The app starts again for a newer version while it mines with no end: the note it
        // leaves holds addresses and nothing else
        app.mines_on.store(true, Ordering::SeqCst);
        let start = Instant::now();
        app.mining_goes_on_after_restart().await;
        println!("{REWARD_ADDRESSES_CARRIED} addresses made and written in {:?}", start.elapsed());
        app.mines_on.store(false, Ordering::SeqCst);
        let note = std::fs::read_to_string(dir.join(MINING_GOES_ON_FILE)).unwrap();
        assert_eq!(note.lines().count(), REWARD_ADDRESSES_CARRIED);
        assert!(note.lines().all(|line| kaspa_addresses::Address::try_from(line).is_ok()), "{:?}", note.lines().next());
        // A line that is no address of this network's is not taken
        std::fs::write(dir.join(MINING_GOES_ON_FILE), format!("not an address\n{note}")).unwrap();
        let (resumes, carried) = mining_that_was_going_on(&dir, NetworkType::Simnet, false);
        let carried = carried.expect("the note held addresses");
        assert!(resumes && carried.addresses.len() == REWARD_ADDRESSES_CARRIED && !dir.join(MINING_GOES_ON_FILE).exists());
        assert!(matches!(mining_that_was_going_on(&dir, NetworkType::Simnet, false), (false, None)));

        // The app that opens next: the wallet is shut. Without those addresses it cannot be mined for.
        app.lock().await;
        assert!(!app.status().await.unlocked);
        assert_eq!(app.mine(1, |_| ()).await.err().as_deref(), Some(LOCKED));
        *app.carried.lock().unwrap() = Some(carried.clone());
        assert_eq!(app.mine(5, |_| ()).await.unwrap(), 5);
        // One address for all the blocks found within the hour, so that a payout is one coin
        assert_eq!(carried.next.load(Ordering::Relaxed), 1);
        // A mining names the next one, block after block until the hour is over, then the one after.
        // The next app would get the ones not named yet.
        let (rewards, now) = (Rewards::carried(carried.clone()), Instant::now());
        let hour = dahba_wallet::REWARD_ADDRESS_KEPT;
        assert_eq!(rewards.next_at(now), carried.addresses[1]);
        assert_eq!(rewards.next(), carried.addresses[1]);
        assert_eq!(rewards.next_at(now + hour - Duration::from_secs(1)), carried.addresses[1]);
        let rest = rewards.to_carry();
        assert!(rest.len() == REWARD_ADDRESSES_CARRIED && rest[0] == carried.addresses[2] && rest.last() == Some(&carried.addresses[1]));
        assert_eq!(rewards.next_at(now + hour), carried.addresses[2]);
        assert_eq!(rewards.next_at(now + hour + hour / 2), carried.addresses[2]);
        // After the last one the first again
        carried.next.store(REWARD_ADDRESSES_CARRIED, Ordering::Relaxed);
        assert_eq!(rewards.next_at(now + 2 * hour), carried.addresses[0]);

        // The password is typed: the mining has the wallet's own addresses from here on, and the
        // blocks found meanwhile paid this wallet
        app.unlock("a long password".into()).await.unwrap();
        assert!(app.carried.lock().unwrap().is_none());
        assert!(!carried.addresses.contains(&rewards.next_at(now + 3 * hour)), "still an address made before the restart");
        app.mine(2, |_| ()).await.unwrap();
        caught_up(&app).await;
        let after = mined().await;
        assert!(after >= before + 5, "{before} rewards before, {after} after 5 blocks found for the shut wallet and 2 more");

        // A wallet that takes this one's place has no part in what was carried
        *app.carried.lock().unwrap() = Some(carried);
        app.replace_wallet(new_phrase(12).unwrap(), "another long password".into()).await.unwrap();
        assert!(app.carried.lock().unwrap().is_none());

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_app_takes_an_update_by_itself_only_when_nothing_is_cut_off() {
        let quiet = Moment {
            automatic: true,
            open_for: Duration::from_secs(3600),
            quiet_for: Some(UPDATE_WAITS_FOR_QUIET),
            has_wallet: true,
            sending: false,
        };
        assert!(takes_by_itself(&quiet));
        // An app that was opened and never touched: also one without a wallet
        assert!(takes_by_itself(&Moment { quiet_for: None, has_wallet: false, ..quiet }));
        assert!(!takes_by_itself(&Moment { automatic: false, ..quiet }), "the switch is off");
        assert!(!takes_by_itself(&Moment { open_for: UPDATE_NOT_BEFORE - Duration::from_secs(1), quiet_for: None, ..quiet }), "it just opened");
        assert!(!takes_by_itself(&Moment { quiet_for: Some(UPDATE_WAITS_FOR_QUIET - Duration::from_secs(1)), ..quiet }), "somebody is at the window");
        assert!(!takes_by_itself(&Moment { has_wallet: false, ..quiet }), "somebody is making a wallet");
        assert!(!takes_by_itself(&Moment { sending: true, ..quiet }), "a payment is on its way out");
    }

    #[test]
    fn a_miner_whose_blocks_are_kept_beside_the_chain_is_apart() {
        // In the chain and counted: with the others
        assert!(!apart_by(Some(true), false));
        // Seen by the network's node and kept, but under no block of its chain: the blocks of a
        // miner that went on alone. Never seen: the same.
        assert!(apart_by(None, false));
        // In the chain, but built on an end the network had long left
        assert!(apart_by(Some(false), false));
        // That node's own newest block has nothing above it yet
        assert!(!apart_by(None, true));
    }

    /// The figure under the mining button is the part of what was missing that has come in: a node
    /// that was away for an hour of a chain that is days long does not begin at 99%.
    #[test]
    fn the_fetching_is_told_as_a_part_of_what_was_missing() {
        let mut fetching = Fetching::default();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        // Five million blocks here, 36,000 behind
        let (here, length) = (5_000_000u64, 5_036_000u64);
        assert_eq!(fetching.measure(at(0), here, here, Some(length)), (Some(0.0), None));
        // All headers in, no block yet: the headers' part of the way
        let (fetched, left) = fetching.measure(at(10), length, here, Some(length));
        assert!((fetched.unwrap() - HEADERS_SHARE).abs() < 0.001, "{fetched:?}");
        // No block has come: their speed is judged by the headers', 3,600 a second and half of that
        assert_eq!(left, Some(20));
        // Half of the blocks
        let (fetched, left) = fetching.measure(at(20), length, here + 18_000, Some(length));
        assert!((fetched.unwrap() - (HEADERS_SHARE + (1.0 - HEADERS_SHARE) / 2.0)).abs() < 0.001, "{fetched:?}");
        assert_eq!(left, Some(20));
        // The chain grew meanwhile: what is missing is counted to its end as it is now
        let (fetched, _) = fetching.measure(at(30), length + 100, length, Some(length + 100));
        assert!(fetched.unwrap() > 0.99 && fetched.unwrap() < 1.0, "{fetched:?}");
        let (fetched, left) = fetching.measure(at(40), length + 200, length + 200, Some(length + 200));
        assert!(fetched.unwrap() > 0.9999 && left == Some(0), "{fetched:?} {left:?}");
    }

    /// With nothing to say how long the chain is, no figure is told. The headers this node holds
    /// are no measure: of a long way it is given a stretch at a time, and holds all of a stretch
    /// long before the end ("99%, less than a minute left", for an hour).
    #[test]
    fn no_part_is_told_where_the_length_of_the_chain_is_not_known() {
        let mut fetching = Fetching::default();
        let start = Instant::now();
        assert_eq!(fetching.measure(start, 700_000, 699_000, None), (None, None));
        assert_eq!(fetching.measure(start + Duration::from_secs(10), 700_000, 699_900, None), (None, None));
        // A node that was not behind at all
        assert!(fetching.measure(start + Duration::from_secs(20), 700_000, 700_000, Some(700_000)).0.unwrap() > 0.9999);
    }

    #[test]
    fn a_version_is_put_in_place_by_itself_a_few_times_at_most() {
        let dir = std::env::temp_dir().join(format!("dahba-update-tried-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(tried_by_itself(&dir, "0.3.0"), 0);
        tries_by_itself(&dir, "0.3.0");
        assert_eq!(tried_by_itself(&dir, "0.3.0"), 1);
        tries_by_itself(&dir, "0.3.0");
        assert_eq!(tried_by_itself(&dir, "0.3.0"), UPDATE_TRIES);
        // The next version starts from nothing
        assert_eq!(tried_by_itself(&dir, "0.3.1"), 0);
        tries_by_itself(&dir, "0.3.1");
        assert_eq!((tried_by_itself(&dir, "0.3.1"), tried_by_itself(&dir, "0.3.0")), (1, 0));
        // A note that cannot be read counts as tried out: better a press than an app that starts over and over
        std::fs::write(dir.join(UPDATE_TRIED_FILE), "0.3.1 many").unwrap();
        assert_eq!(tried_by_itself(&dir, "0.3.1"), UPDATE_TRIES);
        let _ = std::fs::remove_dir_all(&dir);
        let waits: Vec<u64> = (1..=4).map(|failed| tries_update_again_after(failed).as_secs()).collect();
        assert_eq!(waits, [60, 120, 240, 480]);
        assert_eq!(tries_update_again_after(u32::MAX), UPDATE_WAITS_AT_MOST);
    }

    /// A wallet made in the app (its phrase made here, not typed) begins where the chain is: it
    /// reads nothing of before, the note of where it begins is gone once it has begun, and the next
    /// start goes on from what was saved. A typed phrase reads everything, as before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wallet_made_in_the_app_begins_where_the_chain_is() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-made-here-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.set_auto_combine(false);
        // A phrase that was typed: no note, and the wallet reads from the first block
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        assert!(!app.made_path().exists());
        app.mine(230, |_| ()).await.unwrap();
        let first = caught_up(&app).await;
        assert!(first.blocks >= 230 && parse_amount(&first.private).unwrap() > 0);
        let sink = app.node.rpc.get_sink().await.unwrap().sink;
        let newest = app.node.rpc.get_block(sink, false).await.unwrap().header.blue_score;

        // The same computer gets a new wallet, made here, on a network without tokens
        app.no_tokens.store(true, Ordering::SeqCst);
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        let phrase = app.new_seed_phrase(12).unwrap();
        app.note_where_made().await;
        assert_eq!(app.made.lock().unwrap().last().unwrap().1, Some(sink), "the phrase is noted at the node's newest block");
        app.create_wallet(phrase.clone(), String::new()).await.unwrap();
        assert!(app.made.lock().unwrap().is_empty());
        let made = caught_up(&app).await;
        assert_eq!((parse_amount(&made.private), parse_amount(&made.public)), (Some(0), Some(0)));
        {
            let session = app.session.lock().await;
            let wallet = &session.as_ref().unwrap().wallet;
            assert!(wallet.made_at().is_none() && wallet.state.cursor.is_some());
            assert!(wallet.state.tree.size() > 200, "its tree holds the rewards of before: {}", wallet.state.tree.size());
            assert!(wallet.state.activity.is_empty(), "it read blocks of before it was made");
        }
        assert!(!app.made_path().exists(), "the note outlived the wallet's beginning");
        // The next start goes on from what was saved, and not from the first block
        let (again, _) = app.read_wallet("").unwrap();
        assert!(again.made_at().is_none());
        assert!(again.state.blue_score + 40 >= newest, "saved at {} of {newest}", again.state.blue_score);
        // From there on it finds what it is paid
        app.mine(3, |_| ()).await.unwrap();
        let paid = caught_up(&app).await;
        assert!(parse_amount(&paid.private).unwrap() > 0);

        // A wallet that was closed before it began is still to begin there at the next start
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        let _ = std::fs::remove_file(app.cache_path());
        let phrase = app.new_seed_phrase(12).unwrap();
        app.note_where_made().await;
        let noted = app.made.lock().unwrap().last().unwrap().1.unwrap();
        follower.abort();
        let _ = follower.await;
        app.create_wallet(phrase, String::new()).await.unwrap();
        assert!(app.made_path().exists());
        *app.session.lock().await = None;
        assert_eq!(app.read_wallet("").unwrap().0.made_at(), Some(noted));
        // ...and a note of another network is not taken
        std::fs::write(app.made_path(), serde_json::json!({ "network": "mainnet", "block": noted.to_string() }).to_string()).unwrap();
        assert_eq!(app.read_wallet("").unwrap().0.made_at(), None);

        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app that is opened again has a wallet with nothing put aside. When the block it had read
    /// to is not the chain's by then (on the main network the newest blocks change places, and
    /// around an update of the app they nearly always did), it goes back to the state the app
    /// wrote down from deeper in the chain, and not to the first block. That state is written
    /// once the wallet has read on far enough from one it put aside, it is thrown away when the
    /// wallet reads the chain anew, and it goes with the wallet it was of.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_app_opened_again_goes_back_to_what_it_wrote_down() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-settled-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        app.set_auto_combine(false);
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let level = || async {
            app.sync(&|| ()).await;
            let overview = app.overview().await.unwrap();
            assert!(overview.up_to_date);
            overview
        };
        let reads_to = || async { app.session.lock().await.as_ref().unwrap().wallet.state.blue_score };
        let written = || async { app.session.lock().await.as_ref().unwrap().settled.map(|(blue_score, ..)| blue_score) };

        // The wallet mines, and reads what it mined: the first state it puts aside. Nothing
        // stands deep enough yet to be written down.
        app.mine(30, |_| ()).await.unwrap();
        level().await;
        let first = reads_to().await;
        assert!(!app.file_of(SETTLED_FILES).exists() && written().await.is_none());
        // It reads on, and that state is deep enough
        app.mine(SETTLED_UNDER as u32 + 5, |_| ()).await.unwrap();
        let before = level().await;
        let settled = written().await.expect("a state was written down");
        assert!(app.file_of(SETTLED_FILES).exists());
        assert!(first <= settled && settled + SETTLED_UNDER <= reads_to().await, "{first} {settled} {}", reads_to().await);

        // The app closes. When it opens again, the block the wallet had read to is not the chain's.
        let closed_at = {
            let mut session = app.session.lock().await;
            app.save_all(session.as_ref().unwrap());
            session.take().unwrap().wallet.state.blue_score
        };
        let (_, vault) = app.read_wallet("").unwrap();
        let mut state = app.load_cache(&vault);
        assert_eq!(state.blue_score, closed_at);
        state.cursor = Some(Hash::from_u64_word(7));
        write_whole(&app.cache_path(), &vault.seal(&bincode::serialize(&state).unwrap())).unwrap();
        let (wallet, vault) = app.read_wallet("").unwrap();
        app.open(wallet, vault, false).await;
        {
            let mut session = app.session.lock().await;
            let wallet = &mut session.as_mut().unwrap().wallet;
            assert_eq!(wallet.sync_step(&*app.node.rpc).await.unwrap(), (true, true));
            assert_eq!(wallet.state.blue_score, settled, "back to what was written down, not to the first block");
        }
        // It reads on from there, and holds what it held
        let after = level().await;
        assert_eq!((after.private.clone(), after.public.clone()), (before.private.clone(), before.public.clone()));
        assert_eq!(reads_to().await, closed_at);
        assert!(app.file_of(SETTLED_FILES).exists());

        // A wallet that reads the chain anew has no use for what was written down of its last reading
        app.session.lock().await.as_mut().unwrap().wallet.read_again();
        let again = level().await;
        assert_eq!(again.private, before.private);
        assert!(!app.file_of(SETTLED_FILES).exists() && written().await.is_none());
        // ...until it has read on far enough again
        app.mine(SETTLED_UNDER as u32 + 5, |_| ()).await.unwrap();
        level().await;
        assert!(app.file_of(SETTLED_FILES).exists() && written().await.is_some_and(|blue_score| blue_score >= closed_at));

        // And a new wallet starts without the one before's
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        assert!(!app.file_of(SETTLED_FILES).exists());
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app that kept a note for every block it mined keeps so many from now on. Opened with
    /// what it saved before, the wallet holds the same to the coin, with the coins past those
    /// counted and not in what it can spend. A block that left the chain takes it back to a state
    /// written down before, with every note in it, and it counts them again. The rewards that
    /// come now are counted as they come, and what it saves is smaller.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wallet_that_kept_every_mined_coin_keeps_so_many_from_now_on() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-keeps-so-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        app.set_auto_combine(false);
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let level = || async {
            app.sync(&|| ()).await;
            let overview = app.overview().await.unwrap();
            assert!(overview.up_to_date);
            overview
        };
        let notes = || async { app.session.lock().await.as_ref().unwrap().wallet.state.notes.len() };
        app.mine(30, |_| ()).await.unwrap();
        level().await;
        app.mine(SETTLED_UNDER as u32 + 5, |_| ()).await.unwrap();
        let before = level().await;
        let mined = notes().await;
        assert!(mined > 30 && before.counted_only == 0, "{mined} notes, {} counted", before.counted_only);
        assert!(app.file_of(SETTLED_FILES).exists());

        // The app closes with every note saved, in what the wallet read and in what was written down
        {
            let mut session = app.session.lock().await;
            app.save_all(session.as_ref().unwrap());
            session.take();
        }
        let saved_before = std::fs::metadata(app.cache_path()).unwrap().len();
        // The app that opens it keeps ten, and the block the wallet had read to is not the chain's
        app.awake_at_most.store(10, Ordering::Relaxed);
        let (_, vault) = app.read_wallet("").unwrap();
        let mut state = app.load_cache(&vault);
        assert_eq!(state.notes.len(), mined);
        state.cursor = Some(Hash::from_u64_word(7));
        write_whole(&app.cache_path(), &vault.seal(&bincode::serialize(&state).unwrap())).unwrap();
        let (wallet, vault) = app.read_wallet("").unwrap();
        assert_eq!((wallet.state.notes.len(), wallet.counted_only()), (10, mined - 10));
        app.open(wallet, vault, false).await;
        {
            let mut session = app.session.lock().await;
            let wallet = &mut session.as_mut().unwrap().wallet;
            let read_to = wallet.state.blue_score;
            assert_eq!(wallet.sync_step(&*app.node.rpc).await.unwrap(), (true, true));
            assert!(wallet.state.blue_score < read_to, "back to what was written down");
            assert!(wallet.state.notes.len() <= 10 && wallet.counted_only() > 0, "{} notes", wallet.state.notes.len());
        }
        let after = level().await;
        assert_eq!((after.private.clone(), after.public.clone()), (before.private.clone(), before.public.clone()));
        assert_eq!((notes().await, after.counted_only), (10, mined - 10));
        assert!(parse_amount(&after.private_spendable).unwrap() < parse_amount(&after.private).unwrap());
        assert!(after.private_pieces <= 10);

        // It mines on: the new coins are counted as they come, and it still pays with its notes
        app.mine(20, |_| ()).await.unwrap();
        let later = level().await;
        assert_eq!((notes().await, later.counted_only), (10, mined + 20 - 10));
        assert!(parse_amount(&later.private).unwrap() > parse_amount(&after.private).unwrap());
        {
            let session = app.session.lock().await;
            app.save_all(session.as_ref().unwrap());
        }
        let saved_after = std::fs::metadata(app.cache_path()).unwrap().len();
        // Twenty coins more, and less to save: its history is the same, its coins take a part of what they took
        assert!(saved_after < saved_before * 3 / 4, "{saved_after} bytes saved, {saved_before} before");
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wallet that is far behind (here a phrase typed into an app whose node has the chain)
    /// shows what it was paid at once, by passing over the blocks that hold rewards and nothing
    /// else, while a second wallet of the phrase looks at every reward behind it. Closed and
    /// opened in the middle, it goes on. At the end it holds what a wallet holds that read every
    /// block, and reads every block itself again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wallet_far_behind_passes_over_and_counts_its_rewards_behind() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-far-behind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.set_auto_combine(false);
        // One phrase mines for a while. Then another mines on, and pays the first.
        let first = new_phrase(12).unwrap();
        app.create_wallet(first.clone(), String::new()).await.unwrap();
        app.mine(40, |_| ()).await.unwrap();
        let to = caught_up(&app).await.private_address;
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        app.mine(201, |_| ()).await.unwrap();
        caught_up(&app).await;
        let paid = parse_amount("250").unwrap();
        let quote = app.quote("private".into(), Some(to.clone()), None, "250".into()).await.unwrap();
        app.send("private".into(), Some(to), None, "250".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(PASSES_OVER_FROM as u32 + 30, |_| ()).await.unwrap();
        caught_up(&app).await;
        follower.abort();
        let _ = follower.await;
        // The node's tree for wallets is begun by its first question, and level a moment later
        let asked = Instant::now();
        while !app.node_passes_over().await {
            assert!(asked.elapsed() < Duration::from_secs(60), "the node's tree for wallets is not level");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // The first phrase is typed into the app: all of the chain is still to read
        *app.session.lock().await = None;
        std::fs::remove_file(app.wallet_path()).unwrap();
        app.create_wallet(first.clone(), String::new()).await.unwrap();
        assert!(app.sync(&|| ()).await);
        {
            let session = app.session.lock().await;
            let session = session.as_ref().unwrap();
            assert!(session.check.is_some(), "no second wallet reads behind a wallet that is far behind");
            assert!(session.wallet.passes_over_rewards() && session.wallet.passed_over() > 0, "it passed over {}", session.wallet.passed_over());
            assert_eq!(session.wallet.balance().private, paid);
            assert!(!session.wallet.mined());
        }
        assert!(app.file_of(CHECK_FILES).exists() && app.file_of(SPENDS_FILES).exists());
        let shown = app.overview().await.unwrap();
        assert!(shown.up_to_date && shown.checking_part.is_some_and(|part| part < 1.0), "{:?}", shown.checking_part);
        assert_eq!(parse_amount(&shown.private), Some(paid));

        // Closed and opened in the middle: the two go on as they were
        {
            let mut session = app.session.lock().await;
            app.save_all(session.as_ref().unwrap());
            *session = None;
        }
        let (wallet, vault) = app.read_wallet("").unwrap();
        app.open(wallet, vault, false).await;
        {
            let session = app.session.lock().await;
            let session = session.as_ref().unwrap();
            assert!(session.check.is_some() && session.wallet.passes_over_rewards());
            assert_eq!(session.wallet.balance().private, paid);
            assert!(session.wallet.spends().is_some(), "the spends it kept were not read back");
        }

        // The second wallet reads to the end, and the wallet on screen takes over what it found
        let asked = Instant::now();
        while app.session.lock().await.as_ref().unwrap().check.is_some() {
            assert!(asked.elapsed() < Duration::from_secs(120), "the second wallet did not catch up");
            app.sync(&|| ()).await;
            app.check_rewards(&|| ()).await;
        }
        let mut whole = Wallet::new(&first, NetworkType::Simnet, State::default()).unwrap();
        whole.sync(&*app.node.rpc).await.unwrap();
        let held = {
            let session = app.session.lock().await;
            let wallet = &session.as_ref().unwrap().wallet;
            assert!(!wallet.passes_over_rewards() && wallet.mined() && wallet.spends().is_none());
            assert_eq!(wallet.balance().private, whole.balance().private);
            assert_eq!(wallet.state.tree.root(), whole.state.tree.root());
            assert_eq!(wallet.private_pieces(), whole.private_pieces());
            wallet.balance().private
        };
        assert!(held > paid, "the rewards it mined were not found");
        assert!(!app.file_of(CHECK_FILES).exists() && !app.file_of(SPENDS_FILES).exists(), "the second wallet's files outlived it");
        let after = app.overview().await.unwrap();
        assert_eq!((parse_amount(&after.private), after.checking_part), (Some(held), None));

        // From here on it reads every block itself, and finds what it mines
        app.mine(3, |_| ()).await.unwrap();
        app.sync(&|| ()).await;
        whole.sync(&*app.node.rpc).await.unwrap();
        {
            let session = app.session.lock().await;
            let session = session.as_ref().unwrap();
            assert!(session.check.is_none() && !session.wallet.passes_over_rewards());
            assert_eq!(session.wallet.balance().private, whole.balance().private);
            assert!(session.wallet.balance().private > held);
        }
        // ...and what it saved opens without a second wallet
        app.save_all(app.session.lock().await.as_ref().unwrap());
        let (mut again, vault) = app.read_wallet("").unwrap();
        assert!(app.second_of(&mut again, &vault).is_none());

        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wallet that mined and is far behind when its app opens again passes over as well: it
    /// holds what it held, pays out of a reward it mined before while the second wallet reads
    /// behind it, and ends with what a wallet holds that read every block.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wallet_that_mined_and_is_far_behind_passes_over_too() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-mined-far-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        app.set_auto_combine(false);
        // One phrase mines, and its app closes: what it saved is put aside while another uses the app
        let first = new_phrase(12).unwrap();
        app.create_wallet(first.clone(), String::new()).await.unwrap();
        app.mine(40, |_| ()).await.unwrap();
        app.sync(&|| ()).await;
        let (held, closed_at) = {
            let mut session = app.session.lock().await;
            app.save_all(session.as_ref().unwrap());
            let wallet = session.take().unwrap().wallet;
            assert!(wallet.mined());
            (wallet.balance().private, wallet.state.blue_score)
        };
        let kept = [(app.wallet_path(), dir.join("first-wallet")), (app.cache_path(), dir.join("first-cache"))];
        for (file, aside) in &kept {
            std::fs::rename(file, aside).unwrap();
        }
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        // Far enough for something to pass over: a wallet reads the newest blocks one by one
        app.mine(PASSES_OVER_FROM as u32 * 4, |_| ()).await.unwrap();
        app.sync(&|| ()).await;
        let to = app.overview().await.unwrap().private_address;
        let asked = Instant::now();
        while !app.node_passes_over().await {
            assert!(asked.elapsed() < Duration::from_secs(60), "the node's tree for wallets is not level");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // The first phrase's app opens again as it closed: it mined, and it is far behind. What
        // the other phrase's wallet kept beside its own reading goes with it, as it does when a
        // wallet is made.
        *app.session.lock().await = None;
        for (file, aside) in &kept {
            std::fs::rename(aside, file).unwrap();
        }
        for others in CHECK_FILES.into_iter().chain(SPENDS_FILES).chain(SETTLED_FILES) {
            let _ = std::fs::remove_file(dir.join(others));
        }
        let (wallet, vault) = app.read_wallet("").unwrap();
        assert!(wallet.mined() && wallet.state.blue_score == closed_at);
        app.open(wallet, vault, false).await;
        assert!(app.sync(&|| ()).await);
        {
            let session = app.session.lock().await;
            let session = session.as_ref().unwrap();
            assert!(session.check.is_some(), "no second wallet reads behind a wallet that mined and is far behind");
            assert!(session.wallet.passes_over_rewards() && session.wallet.mined());
            assert!(session.wallet.passed_over() > 0, "it passed over nothing, and stands at {}", session.wallet.state.blue_score);
            assert_eq!(session.wallet.balance().private, held, "it holds what it held");
        }
        let shown = app.overview().await.unwrap();
        assert!(shown.up_to_date && shown.checking_part.is_some_and(|part| part < 1.0), "{:?}", shown.checking_part);
        assert_eq!(parse_amount(&shown.private), Some(held));

        // It pays out of what it mined before, while the second wallet is still reading
        let quote = app.quote("private".into(), Some(to.clone()), None, "3".into()).await.unwrap();
        app.send("private".into(), Some(to), None, "3".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(3, |_| ()).await.unwrap();

        // The second wallet reads to the end, and the wallet on screen takes over what it found
        let asked = Instant::now();
        while app.session.lock().await.as_ref().unwrap().check.is_some() {
            assert!(asked.elapsed() < Duration::from_secs(120), "the second wallet did not catch up");
            app.sync(&|| ()).await;
            app.check_rewards(&|| ()).await;
        }
        let mut whole = Wallet::new(&first, NetworkType::Simnet, State::default()).unwrap();
        whole.sync(&*app.node.rpc).await.unwrap();
        {
            let session = app.session.lock().await;
            let wallet = &session.as_ref().unwrap().wallet;
            assert!(!wallet.passes_over_rewards() && wallet.spends().is_none());
            assert_eq!(wallet.balance().private, whole.balance().private);
            assert_eq!(wallet.state.tree.root(), whole.state.tree.root());
            assert_eq!(wallet.private_pieces(), whole.private_pieces());
            assert!(whole.state.payments.iter().any(|payment| payment.private < 0), "the payment is not in the chain");
        }
        assert!(!app.file_of(CHECK_FILES).exists() && !app.file_of(SPENDS_FILES).exists(), "the second wallet's files outlived it");
        let after = app.overview().await.unwrap();
        assert_eq!((parse_amount(&after.private), after.checking_part), (Some(whole.balance().private), None));

        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A payment made while the wallet combines mined coins in the background must land beside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn payment_beside_background_combining() {
        let _turn = ONE_NODE.lock().await;
        let dir = std::env::temp_dir().join(format!("dahba-app-test-beside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        app.set_auto_combine(true);
        app.mine(201, |_| ()).await.unwrap();
        let before = caught_up(&app).await;

        for order in ["the combining first", "the payment first", "both at once"] {
            let before = caught_up(&app).await;
            let held = parse_amount(&before.public).unwrap();
            let quote = app.quote("private".into(), None, None, "250".into()).await.unwrap();
            let pay = || app.send("private".into(), None, None, "250".into(), quote.fee.clone(), |_| ());
            let id = match order {
                "the combining first" => {
                    assert!(app.combine_step().await);
                    pay().await.unwrap()
                }
                "the payment first" => {
                    let id = pay().await.unwrap();
                    assert!(app.combine_step().await);
                    id
                }
                _ => {
                    let (combined, id) = tokio::join!(app.combine_step(), pay());
                    assert!(combined);
                    id.unwrap()
                }
            };
            app.mine(3, |_| ()).await.unwrap();
            let after = caught_up(&app).await;
            println!(
                "{order}: public {} -> {}, pieces {} -> {}",
                before.public, after.public, before.private_pieces, after.private_pieces
            );
            for row in after.activity.iter().take(6) {
                println!("  {} {} {}", row.kind, row.amount, row.id);
            }
            assert!(after.activity.iter().any(|row| row.id == id), "{order}: the payment {id} is not in the activity");
            assert_eq!(parse_amount(&after.public), Some(held + parse_amount("250").unwrap()), "{order}");
            // Let the last combining count as landed before the next round, and as rested after
            *app.last_combine.lock().unwrap() = None;
            *app.combine_rests.lock().unwrap() = (None, 0);
        }
        let _ = before;

        // After a proof the background combining rests, so that an open wallet does not keep the
        // processor busy for good
        assert!(app.combine_step().await);
        let (until, refused) = *app.combine_rests.lock().unwrap();
        assert!(until.is_some_and(|until| until > Instant::now()) && refused == 0);
        *app.last_combine.lock().unwrap() = None;
        assert!(!app.combine_step().await, "the background combining did not rest");
        // ...and longer once the node has turned its transactions down
        *app.combine_rests.lock().unwrap() = (Some(Instant::now()), 3);
        app.mine(3, |_| ()).await.unwrap();
        caught_up(&app).await;
        let spent = app.plan_combine().await.unwrap();
        app.send_plan(&spent, None).await.unwrap();
        app.session.lock().await.as_mut().unwrap().wallet.release(&spent);
        assert!(!app.combine_step().await, "a combining of pieces that are already spent was taken");
        let (until, refused) = *app.combine_rests.lock().unwrap();
        assert_eq!(refused, 4);
        assert!(until.is_some_and(|until| until > Instant::now() + Duration::from_secs(7 * 60)), "eight minutes after the fourth");

        // A busy wallet does not keep the app from closing: the closing waits `CLOSING_WAITS`
        // for it and no longer, and the wallet stops reading the chain
        follower.abort();
        let held = app.session.lock().await;
        let started = Instant::now();
        tokio::task::spawn_blocking({
            let app = app.clone();
            move || app.save_at_closing()
        })
        .await
        .unwrap();
        assert!((CLOSING_WAITS..CLOSING_WAITS + Duration::from_secs(2)).contains(&started.elapsed()), "{:?}", started.elapsed());
        drop(held);
        let read_to = app.session.lock().await.as_ref().unwrap().wallet.state.cursor;
        app.mine(2, |_| ()).await.unwrap();
        assert!(!app.sync(&|| ()).await, "a closing app's wallet read on");
        assert_eq!(app.session.lock().await.as_ref().unwrap().wallet.state.cursor, read_to);
        // With the wallet free, closing saves at once
        let saved_before = std::fs::metadata(app.cache_path()).unwrap().modified().unwrap();
        let started = Instant::now();
        app.save_at_closing();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(std::fs::metadata(app.cache_path()).unwrap().modified().unwrap() >= saved_before);

        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The wallet at the main network's pace, on a network with real proof of work: while blocks
    /// arrive it reads thirty behind the newest, and once the chain has stood still for a moment
    /// it shows all of it. Without the second half the last blocks of a chain nobody is mining
    /// would never show. A test process holds one node, so it is run by itself:
    /// `cargo test --release -p dahba-app -- a_still_chain_is_read_to_its_end --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn a_still_chain_is_read_to_its_end() {
        const BLOCKS: u64 = 50;
        let dir = std::env::temp_dir().join(format!("dahba-still-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::start(dir.clone(), NetworkType::Devnet);
        app.behind = MAIN_NETWORK_STAYS_BEHIND;
        let app = Arc::new(app);
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let rewards = async || app.transactions(vec!["mined".into()], TRANSACTIONS_AT_MOST).await.unwrap().rows.len() as u64;

        // Right after the mining the wallet is behind on purpose: it has not read the last thirty
        // blocks, so it has at most the rewards of the blocks before them
        app.mine(BLOCKS as u32, |_| ()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let during = rewards().await;
        assert!(during <= BLOCKS - MAIN_NETWORK_STAYS_BEHIND, "{during} rewards while blocks arrive");

        // Nobody mines. Within two looks at the chain the wallet has every reward there is: a
        // block's reward shows two blocks later, so all but the last two.
        let start = Instant::now();
        let after = loop {
            let read = rewards().await;
            if read == BLOCKS - 2 {
                break app.overview().await.unwrap();
            }
            assert!(start.elapsed() < CHAIN_IS_STILL_AFTER + FALLBACK * 2, "{read} rewards on a still chain");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(after.up_to_date);
        println!("{during} rewards while blocks came, all {} after {:?} of stillness", rewards().await, start.elapsed());

        // Blocks come again: the wallet is behind again, reads nothing twice, and ends with all of it
        app.mine(10, |_| ()).await.unwrap();
        let start = Instant::now();
        loop {
            let read = rewards().await;
            if read == BLOCKS + 10 - 2 {
                break;
            }
            assert!(start.elapsed() < CHAIN_IS_STILL_AFTER + FALLBACK * 2, "{read} rewards after more blocks");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let session = app.session.lock().await;
        let ids: HashSet<_> = session.as_ref().unwrap().wallet.state.activity.iter().map(|reward| reward.transaction_id).collect();
        assert_eq!(ids.len() as u64, BLOCKS + 10 - 2, "a reward was counted twice");
        drop(session);

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The launch phase, on a network of the same rules whose first blocks
    /// are not fixed: a new wallet mines 600 launch blocks and ten more, with real proof of work,
    /// one after another. A test process holds one node, so it is run by itself:
    /// `cargo test --release -p dahba-app -- launch_rehearsal --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn launch_rehearsal() {
        const LAUNCH_BLOCKS: u64 = 600;
        const LAUNCH_REWARD: u64 = 665_000_000_000_000;
        const LATER_REWARD: u64 = 538_803_331;
        let dir = std::env::temp_dir().join(format!("dahba-launch-rehearsal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(24).unwrap(), String::new()).await.unwrap();
        assert_eq!(app.overview().await.unwrap().blocks, 0, "nothing mined yet: the first block is not counted and pays nobody");

        // A block's reward is paid by the block after it and shows once the block after that accepts
        // the payment, so after n blocks the wallet holds n - 2 rewards
        let start = Instant::now();
        app.mine(LAUNCH_BLOCKS as u32 + 10, |_| ()).await.unwrap();
        println!("{} blocks mined in {:?}", LAUNCH_BLOCKS + 10, start.elapsed());
        let expected = LAUNCH_BLOCKS * LAUNCH_REWARD + 8 * LATER_REWARD;
        let start = Instant::now();
        let overview = loop {
            let overview = app.overview().await.unwrap();
            if overview.up_to_date && parse_amount(&overview.private) == Some(expected) {
                break overview;
            }
            assert!(start.elapsed() < Duration::from_secs(120), "the wallet holds {} after two minutes", overview.private);
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(overview.blocks, LAUNCH_BLOCKS + 10);
        // Exactly 600 blocks were paid the launch reward: the supply stays under 21 billion
        let session = app.session.lock().await;
        let rewards = &session.as_ref().unwrap().wallet.state.activity;
        assert_eq!(rewards.len(), 608);
        assert_eq!(rewards.iter().filter(|reward| reward.private == LAUNCH_REWARD as i64).count(), LAUNCH_BLOCKS as usize);
        drop(session);
        println!("3,990,000,000 from the launch blocks and 8 later rewards: {}", overview.private);

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wallet that holds what it read of another chain starts over at the first block. The chain
    /// was started over once, and an app that is updated keeps its file of what the wallet had read:
    /// the block it stopped at is one this node has never seen. Run by itself:
    /// `cargo test --release -p dahba-app -- a_wallet_with_records_of_another_chain_starts_over --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn a_wallet_with_records_of_another_chain_starts_over() {
        const REWARD: u64 = 665_000_000_000_000;
        let dir = std::env::temp_dir().join(format!("dahba-another-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        app.mine(12, |_| ()).await.unwrap();
        // After n blocks the wallet holds n - 2 rewards (see `launch_rehearsal`)
        let read = async |what: &str| {
            let start = Instant::now();
            loop {
                let overview = app.overview().await.unwrap();
                let session = app.session.lock().await;
                let state = &session.as_ref().unwrap().wallet.state;
                if overview.up_to_date && parse_amount(&overview.private) == Some(10 * REWARD) && state.activity.len() == 10 {
                    break state.cursor.expect("a wallet that has read blocks knows where it stopped");
                }
                drop(session);
                assert!(start.elapsed() < Duration::from_secs(60), "{what}: the wallet holds {} after a minute", overview.private);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let stopped_at = read("the chain as mined").await;

        // What it would hold of another chain: a block this node does not have as the place it
        // stopped at, and none of this chain's history
        let elsewhere = kaspa_rpc_core::RpcHash::from_bytes([7; 32]);
        {
            let mut session = app.session.lock().await;
            let state = &mut session.as_mut().unwrap().wallet.state;
            state.cursor = Some(elsewhere);
            state.activity.clear();
        }
        // The next block makes the wallet look at the chain: it finds its place gone and reads from the first block
        let rpc = app.node.rpc.clone();
        assert!(rpc.get_block(elsewhere, false).await.is_err());
        let again = read("after its records were of another chain").await;
        assert_ne!(again, elsewhere);
        assert_eq!(again, stopped_at, "it read this chain again, up to where it is");

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The main network's first blocks are fixed (`Params::launch_chain`): a new node, which has
    /// only the genesis block, turns down a first block of its own. It starts a node of the main
    /// network (which reaches out through Tor), so it is run by hand, by itself:
    /// `cargo test --release -p dahba-app -- main_network_keeps_its_first_blocks --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "starts a main network node"]
    async fn main_network_keeps_its_first_blocks() {
        let dir = std::env::temp_dir().join(format!("dahba-first-blocks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::start(dir.clone(), NetworkType::Mainnet);
        app.create_wallet(new_phrase(24).unwrap(), String::new()).await.unwrap();
        assert!(app.mining_key().await.unwrap().starts_with("dahbamine1"));
        let overview = app.overview().await.unwrap();
        assert_eq!((overview.network, overview.test, overview.blocks), ("Mainnet", false, 0));
        assert!(overview.private_address.starts_with("dahba1z") && overview.public_address.starts_with("dahba1q"));

        assert_eq!(app.mine(1, |_| ()).await.err().as_deref(), Some("The node turned the mined block down."));
        assert_eq!(app.overview().await.unwrap().blocks, 0);

        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Prints the hashes of the main network's chain, first block first, as read from a copy of the
    /// app's data folder (`DAHBA_CHAIN_COPY`, never the folder the app runs on), and checks them
    /// against the node's list of fixed first blocks. A tool for making
    /// `consensus/core/src/config/launch_chain.rs`:
    /// `DAHBA_CHAIN_COPY=<folder> cargo test --release -p dahba-app -- print_chain --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a tool"]
    async fn print_chain() {
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let node = Node::start(&dir, NetworkType::Mainnet);
        let genesis = node.rpc.get_block_dag_info().await.unwrap().pruning_point_hash;
        // The node answers with a stretch of the chain at a time (2,480 blocks): ask on from the last
        let mut chain = vec![];
        loop {
            let from = chain.last().copied().unwrap_or(genesis);
            let more = node.rpc.get_virtual_chain_from_block(from, false, None).await.unwrap().added_chain_block_hashes;
            if more.is_empty() {
                break;
            }
            chain.extend(more);
        }
        let mut parent = genesis;
        for (index, hash) in chain.iter().enumerate() {
            let header = node.rpc.get_block(*hash, false).await.unwrap().header;
            assert_eq!(header.blue_score, index as u64 + 1, "{hash} is not at its place");
            assert_eq!(header.parents_by_level.first().map(Vec::as_slice), Some([parent].as_slice()), "{hash} has other parents");
            println!("CHAIN {} {hash}", header.blue_score);
            let fixed = kaspa_consensus_core::config::params::MAINNET_PARAMS.launch_chain;
            assert!(index >= fixed.len() || fixed[index] == *hash, "{hash} is not the block the node's list has there");
            parent = *hash;
        }
        let info = node.rpc.get_block_dag_info().await.unwrap();
        println!("BLOCKS {} CHAIN {} SINK {}", info.block_count, chain.len(), info.sink);
        assert_eq!(info.block_count, chain.len() as u64, "every block is on the chain: none was found beside another");
        node.stop();
    }

    /// How fast a wallet that owns nothing reads the main network's chain from this app's node, the
    /// general way and the lean way (`get_wallet_chain`), on a copy of the app's data folder
    /// (`DAHBA_CHAIN_COPY`, never the folder the app runs on):
    /// `DAHBA_CHAIN_COPY=<folder> cargo test --release -p dahba-app -- read_speed --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn read_speed() {
        use dahba_wallet::SyncAnswer;
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let node = Node::start(&dir, NetworkType::Mainnet);
        println!("READ the node's newest block is at {}", node.rpc.get_sink_blue_score().await.unwrap());
        for lean in [false, true, false, true] {
            let mut wallet = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Mainnet, State::default()).unwrap();
            if !lean {
                wallet.ask_the_general_way();
            }
            let (mut blocks, mut bytes, mut steps) = (0u64, 0u64, 0u64);
            let (mut asking, mut applying) = (Duration::ZERO, Duration::ZERO);
            let began = Instant::now();
            loop {
                let question = wallet.sync_question();
                let started = Instant::now();
                let answer = Wallet::sync_ask(&*node.rpc, &question).await;
                asking += started.elapsed();
                match &answer {
                    SyncAnswer::Lean(Ok(answer)) => {
                        blocks += answer.block_count;
                        bytes += answer.blocks.len() as u64;
                    }
                    SyncAnswer::General { answer: Ok(answer), .. } => blocks += answer.chain_block_accepted_transactions.len() as u64,
                    _ => {}
                }
                let started = Instant::now();
                let (_, more) = wallet.sync_apply(&*node.rpc, answer).await.unwrap();
                applying += started.elapsed();
                steps += 1;
                if !more {
                    break;
                }
            }
            let took = began.elapsed().as_secs_f64();
            assert_eq!(wallet.asks_lean(), lean, "the wallet left the way it was asked to read");
            println!(
                "READ {}: {blocks} blocks in {took:.1} s, {:.0} blocks a second; {steps} questions, the node {:.1} s, the wallet {:.1} s; {} bytes a block; tree of {} leaves",
                if lean { "lean" } else { "general" },
                blocks as f64 / took,
                asking.as_secs_f64(),
                applying.as_secs_f64(),
                if blocks > 0 { bytes / blocks } else { 0 },
                wallet.state.tree.size(),
            );
        }
        node.stop();
    }

    /// Whether what a wallet has read of the main network's chain is read back as it was saved,
    /// and the wallet then reads on and not anew, on a copy of the app's data folder
    /// (`DAHBA_CHAIN_COPY`, never the folder the app runs on). Run it twice with the same
    /// `DAHBA_SAVED` (a file to save into): the second run is the app opened again.
    /// `DAHBA_CHAIN_COPY=<folder> DAHBA_SAVED=<file> cargo test --release -p dahba-app -- saved_reads_on --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn saved_reads_on() {
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let saved = PathBuf::from(std::env::var_os("DAHBA_SAVED").expect("DAHBA_SAVED names a file to save into"));
        let node = Node::start(&dir, NetworkType::Mainnet);
        println!("SAVED the node's newest block is at {}", node.rpc.get_sink_blue_score().await.unwrap());
        let says = |state: &State| {
            let tokens = &state.tokens;
            format!(
                "read to {} (block {:?}), tree of {}, tokens followed {}: {} known, {} held, {} pools, {} lines, {} creators",
                state.blue_score,
                state.cursor.map(|hash| hash.to_string()[..8].to_string()),
                state.tree.size(),
                tokens.followed,
                tokens.known.len(),
                tokens.holdings.len(),
                tokens.pools.len(),
                tokens.activity.len(),
                tokens.creators.len()
            )
        };
        let (phrase, state) = match std::fs::read(&saved) {
            Ok(file) => {
                let (phrase, bytes): (String, Vec<u8>) = bincode::deserialize(&file).unwrap();
                let state: State = bincode::deserialize(&bytes).unwrap();
                println!("SAVED read back: {}", says(&state));
                (phrase, state)
            }
            Err(_) => (new_phrase(24).unwrap(), State::default()),
        };
        let mut wallet = Wallet::new(&phrase, NetworkType::Mainnet, state).unwrap();
        wallet.stay_behind(MAIN_NETWORK_STAYS_BEHIND);
        println!("SAVED opened: {}", says(&wallet.state));
        let (began, mut steps) = (Instant::now(), 0u64);
        loop {
            let before = wallet.state.blue_score;
            let (_, more) = wallet.sync_step(&*node.rpc).await.unwrap();
            steps += 1;
            if wallet.state.blue_score < before {
                println!("SAVED the wallet went back from {before} to {} at question {steps}", wallet.state.blue_score);
            }
            if !more {
                break;
            }
        }
        println!("SAVED after {steps} questions and {:.1} s: {}", began.elapsed().as_secs_f64(), says(&wallet.state));
        let bytes = bincode::serialize(&wallet.state).unwrap();
        let back: State = bincode::deserialize(&bytes).unwrap();
        println!("SAVED {} bytes, and read back at once: {}", bytes.len(), says(&back));
        assert_eq!(bincode::serialize(&back).unwrap().len(), bytes.len(), "what is read back is what was saved");
        std::fs::write(&saved, bincode::serialize(&(phrase, bytes)).unwrap()).unwrap();
        node.stop();
    }

    /// How long this app's node takes to make the tree it keeps for wallets, and how fast a wallet
    /// restored from its phrase then reads the main network's chain by passing over the blocks
    /// that hold nothing for it (`get_wallet_skip`), on a copy of the app's data folder
    /// (`DAHBA_CHAIN_COPY`, never the folder the app runs on):
    /// `DAHBA_CHAIN_COPY=<folder> cargo test --release -p dahba-app -- pass_over_speed --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn pass_over_speed() {
        use dahba_wallet::SyncAnswer;
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let node = Node::start(&dir, NetworkType::Mainnet);
        println!("PASS the node's newest block is at {}", node.rpc.get_sink_blue_score().await.unwrap());
        let first = node.rpc.get_block_dag_info().await.unwrap().pruning_point_hash;
        // The first question finds no tree, and the node makes it
        let began = Instant::now();
        let mut refused = 0u64;
        while let Err(error) = node.rpc.get_wallet_skip_short(first, None).await {
            if refused == 0 {
                println!("PASS the node says: {error}");
            }
            refused += 1;
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(began.elapsed() < Duration::from_secs(1800), "no tree after half an hour");
        }
        println!("PASS the tree is level after {:.1} s ({refused} questions refused)", began.elapsed().as_secs_f64());
        for round in 0..3 {
            let mut wallet = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Mainnet, State::default()).unwrap();
            wallet.pass_over_rewards(true);
            let (mut bytes, mut steps, mut answers) = (0u64, 0u64, 0u64);
            let (mut asking, mut applying) = (Duration::ZERO, Duration::ZERO);
            let began = Instant::now();
            loop {
                let question = wallet.sync_question();
                let started = Instant::now();
                let answer = Wallet::sync_ask(&*node.rpc, &question).await;
                asking += started.elapsed();
                match &answer {
                    SyncAnswer::Skip(Some(answer)) => {
                        bytes += answer.skip.len() as u64;
                        answers += 1;
                    }
                    SyncAnswer::Lean(Ok(answer)) => bytes += answer.blocks.len() as u64,
                    _ => {}
                }
                let started = Instant::now();
                let (_, more) = wallet.sync_apply(&*node.rpc, answer).await.unwrap();
                applying += started.elapsed();
                steps += 1;
                if !more {
                    break;
                }
            }
            println!(
                "PASS round {round}: up to date in {:.2} s; {steps} questions ({answers} passing over), the node {:.2} s, the wallet {:.2} s; {bytes} bytes; {} of {} leaves passed over",
                began.elapsed().as_secs_f64(),
                asking.as_secs_f64(),
                applying.as_secs_f64(),
                wallet.passed_over(),
                wallet.state.tree.size(),
            );
        }
        node.stop();
    }

    /// Follows the main network from a copy of the app's data folder (`DAHBA_CHAIN_COPY`, never the
    /// folder the app runs on) and says every 15 seconds where its node stands: for holding
    /// another node (the always-on one) against what the network's peers have.
    /// `DAHBA_CHAIN_COPY=<folder> DAHBA_MINUTES=10 cargo test --release -p dahba-app -- follow_the_network --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn follow_the_network() {
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let minutes: u64 = std::env::var("DAHBA_MINUTES").ok().and_then(|minutes| minutes.parse().ok()).unwrap_or(10);
        let node = Node::start(&dir, NetworkType::Mainnet);
        for _ in 0..minutes * 4 {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let Ok(info) = node.rpc.get_block_dag_info().await else { continue };
            let newest = node.rpc.get_block(info.sink, false).await.map(|block| block.header.timestamp).unwrap_or(0);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
            let peers = node.rpc.get_connected_peer_info().await.map(|peers| peers.peer_info.len()).unwrap_or(0);
            println!(
                "FOLLOW blue score {} daa {} blocks {} newest block {} s old, difficulty {:.3}, peers {peers}, sink {}",
                node.rpc.get_sink_blue_score().await.unwrap_or(0),
                info.virtual_daa_score,
                info.block_count,
                now.saturating_sub(newest) / 1000,
                info.difficulty,
                info.sink,
            );
        }
        node.stop();
    }

    /// Prints the block of the main network's chain to name for new nodes
    /// (`consensus/core/src/config/checkpoints.rs`, DESIGN.md "Joining after the first blocks are
    /// gone"), as read from a copy of the app's data folder (`DAHBA_CHAIN_COPY`, never the folder
    /// the app runs on): the newest chain block that was the first to reach a multiple of the
    /// finality depth in blue score and is at least a finality depth below the newest block, so
    /// that it can no longer leave the chain.
    /// `DAHBA_CHAIN_COPY=<folder> cargo test --release -p dahba-app -- print_checkpoint --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a tool"]
    async fn print_checkpoint() {
        let dir = PathBuf::from(std::env::var_os("DAHBA_CHAIN_COPY").expect("DAHBA_CHAIN_COPY names a copy of the data folder"));
        let node = Node::start(&dir, NetworkType::Mainnet);
        let params = kaspa_consensus_core::config::params::MAINNET_PARAMS;
        let finality_depth = params.finality_depth();
        let info = node.rpc.get_block_dag_info().await.unwrap();
        let newest = node.rpc.get_sink_blue_score().await.unwrap();
        let blue_score = async |hash| node.rpc.get_block(hash, false).await.unwrap().header.blue_score;
        // The chain from the oldest block the node has
        let chain =
            node.rpc.get_virtual_chain_from_block(info.pruning_point_hash, false, None).await.unwrap().added_chain_block_hashes;
        let multiple = newest.saturating_sub(finality_depth) / finality_depth * finality_depth;
        if multiple == 0 || chain.is_empty() {
            println!("NONE YET: the chain is at {newest}, and the first block to name is final at {}", 2 * finality_depth);
        } else {
            // Blue score only goes up along the chain: find the first block at or past the multiple
            let (mut low, mut high) = (0, chain.len() - 1);
            while low < high {
                let middle = (low + high) / 2;
                if blue_score(chain[middle]).await >= multiple { high = middle } else { low = middle + 1 }
            }
            let (hash, score) = (chain[low], blue_score(chain[low]).await);
            assert!(low > 0 && score >= multiple && blue_score(chain[low - 1]).await < multiple, "{hash} is not the first");
            println!("CHECKPOINT     hash(\"{hash}\"), // blue score {score}, named at {newest}");
            let named = params.checkpoints.contains(&hash);
            println!("{}", if named { "The node names it already." } else { "The node does not name it yet." });
        }
        node.stop();
    }

    /// A copy of the app that is given a node to stay with (`peer.txt`) connects to that node and to
    /// no other, and what it mines arrives there. The other node is a `dahbad` of its own, in its own
    /// process, as the team's always-on node is. Build it first, and run this by itself:
    /// `cargo build --release --bin dahbad`
    /// `cargo test --release -p dahba-app -- the_named_node_gets_the_blocks --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn the_named_node_gets_the_blocks() {
        const BLOCKS: u64 = 25;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (peer_port, rpc_port) = (free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-named-node-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let mut other = std::process::Command::new(&bin)
            .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--nominingrpc", "--utxoindex"])
            .arg(format!("--appdir={}", other_dir.display()))
            .arg(format!("--listen=127.0.0.1:{peer_port}"))
            .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()));

        std::fs::write(dir.join(PEER_FILE), format!("127.0.0.1:{peer_port}\n")).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();

        // The app's node finds the one it was given
        let rpc = app.node.rpc.clone();
        let start = Instant::now();
        let peers = loop {
            let peers = rpc.get_connected_peer_info().await.unwrap().peer_info;
            if !peers.is_empty() {
                break peers;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "no connection to the named node after a minute");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(peers.len(), 1);
        assert!(peers[0].is_outbound);
        assert!(peers[0].address.to_string().ends_with(&format!(":{peer_port}")), "connected to {}", peers[0].address);

        app.mine(BLOCKS as u32, |_| ()).await.unwrap();
        let newest = rpc.get_block_dag_info().await.unwrap().sink;

        // The other node, asked on its own RPC port, holds every block and stands on the same one.
        // It serves no miner (the flag the public node runs with), and the blocks came all the same.
        let client = kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await.unwrap();
        let start = Instant::now();
        loop {
            let info = client.get_block_dag_info().await.unwrap();
            if info.block_count == BLOCKS && info.sink == newest {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "the named node holds {} of {BLOCKS} blocks", info.block_count);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let address =
            Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses().next();
        let refused = client.get_block_template(address, vec![]).await;
        assert!(refused.as_ref().is_err_and(|error| error.to_string().contains("does not serve miners")), "{refused:?}");
        println!("{BLOCKS} blocks mined in the app arrived at the named node");

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A copy of the app that is given a node to stay with (`peer.txt`) has that node back within
    /// seconds of it being there again, however long it was away. (A node tries an address that
    /// failed for long only every eight minutes, so with the node back it would still sit without
    /// the network for minutes: "Getting the chain: 0%".) The other node is a `dahbad` in its own process:
    /// `cargo build --release --bin dahbad`
    /// `cargo test --release -p dahba-app -- the_named_node_is_found_again_within_seconds --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process, and more than a minute of waiting"]
    async fn the_named_node_is_found_again_within_seconds() {
        // Long enough that the waits between tries had grown past a minute before this change
        const AWAY: Duration = Duration::from_secs(70);
        const BACK_WITHIN: Duration = Duration::from_secs(10);
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let peer_port = free_port();
        let base = std::env::temp_dir().join(format!("dahba-named-node-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = || {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--nominingrpc", "--nogrpc"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let mut other = start_other();

        std::fs::write(dir.join(PEER_FILE), format!("127.0.0.1:{peer_port}\n")).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Devnet));
        let rpc = app.node.rpc.clone();
        let connected = || async { !rpc.get_connected_peer_info().await.unwrap().peer_info.is_empty() };
        let start = Instant::now();
        while !connected().await {
            assert!(start.elapsed() < Duration::from_secs(60), "no connection to the named node after a minute");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // The named node goes away, and stays away
        other.kill().unwrap();
        other.wait().unwrap();
        let gone = Instant::now();
        while connected().await {
            assert!(gone.elapsed() < Duration::from_secs(30), "the app's node still counts the node that is gone as a peer");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(AWAY.saturating_sub(gone.elapsed())).await;
        assert!(!connected().await);

        // It is there again: counted from the moment its address takes a connection
        let mut other = start_other();
        let begun = Instant::now();
        while std::net::TcpStream::connect(("127.0.0.1", peer_port)).is_err() {
            assert!(begun.elapsed() < Duration::from_secs(60), "the named node did not come up again");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let back = Instant::now();
        while !connected().await {
            if back.elapsed() >= BACK_WITHIN {
                let _ = other.kill();
                let _ = other.wait();
                panic!("no connection {} s after the named node was there again", BACK_WITHIN.as_secs());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("connected again {:.1} s after the named node was there again", back.elapsed().as_secs_f32());

        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A newcomer among others: the app's node finds the network through one node, as the main
    /// network's apps do through the seed name, and is asked to mine before that node can be
    /// reached. It does no work until it has the chain, says that it waits, and its first block
    /// stands on the others' blocks. The other node is a `dahbad` in its own process that already
    /// holds a chain: `cargo build --release --bin dahbad` (or `DAHBA_BIN=<folder with dahbad>`),
    /// then by itself:
    /// `cargo test --release -p dahba-app -- a_newcomer_mines_once_it_has_the_chain --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_newcomer_mines_once_it_has_the_chain() {
        const THEIRS: u64 = 60;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (peer_port, rpc_port) = (free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-newcomer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        // The others: one node that serves a miner, which is this test
        let start_other = || {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let mut other = start_other();
        let client = connect().await;
        let their_rewards =
            Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(their_rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        assert_eq!(client.get_block_dag_info().await.unwrap().block_count, THEIRS);
        // The others are away for now: their node is stopped the way a person stops it, chain kept
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();

        // The newcomer, told to mine while nobody can be reached
        let first_node = format!("127.0.0.1:{peer_port}").as_str().try_into().unwrap();
        let node = Node::start_from(&dir, NetworkType::Devnet, Some(first_node));
        assert!(node.joins);
        let app = Arc::new(App::with_node(dir.clone(), NetworkType::Devnet, node));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        // What the mining says, and when; and when the others' chain was whole in the newcomer's node
        let said: Arc<Mutex<Vec<(bool, u32, Instant)>>> = Default::default();
        let mining = tokio::spawn({
            let (app, said) = (app.clone(), said.clone());
            async move { app.mine(0, |progress| said.lock().unwrap().push((progress.waiting, progress.done, Instant::now()))).await }
        });
        let had_their_chain = tokio::spawn({
            let rpc = app.node.rpc.clone();
            async move {
                while rpc.get_block_dag_info().await.map_or(0, |info| info.block_count) < THEIRS {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Instant::now()
            }
        });
        // Alone, it waits and finds nothing
        tokio::time::sleep(Duration::from_secs(5)).await;
        {
            let said = said.lock().unwrap();
            assert!(said.len() >= 3 && said.iter().all(|&(waiting, done, _)| waiting && done == 0), "alone it said {said:?}");
        }
        assert_eq!(app.node.rpc.get_block_dag_info().await.unwrap().block_count, 0, "a block of its own before it had the chain");

        // The others are back. It finds them, fetches their blocks, and only then finds its own.
        let mut other = start_other();
        let client = connect().await;
        let start = Instant::now();
        while !said.lock().unwrap().iter().any(|&(waiting, done, _)| !waiting && done >= 3) {
            assert!(start.elapsed() < Duration::from_secs(300), "no block found among the others");
            assert!(!mining.is_finished(), "the mining ended by itself");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        app.stop_mining();
        let found = mining.await.unwrap().unwrap();
        let said = said.lock().unwrap().clone();
        let had_their_chain = had_their_chain.await.unwrap();
        // While it waited it found nothing, and it began to work only with the others' chain in its node
        assert!(said.iter().filter(|said| said.0).all(|&(_, done, _)| done == 0));
        let began = said.iter().find(|said| !said.0).expect("it stopped waiting");
        assert!(began.2 + Duration::from_millis(50) >= had_their_chain, "it began before it had the others' {THEIRS} blocks");
        // And what it found stands on their chain and reached them
        let rpc = app.node.rpc.clone();
        let ours = rpc.get_block_dag_info().await.unwrap();
        assert!(found >= 3 && ours.block_count >= THEIRS + found as u64, "{} blocks after finding {found}", ours.block_count);
        let start = Instant::now();
        loop {
            let theirs = client.get_block_dag_info().await.unwrap();
            if theirs.block_count >= THEIRS + found as u64 && theirs.sink == rpc.get_block_dag_info().await.unwrap().sink {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "the others hold {} blocks", theirs.block_count);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        println!(
            "a newcomer waited {:.0} s for the others and their {THEIRS} blocks, then found {found} of its own on top",
            (began.2 - said[0].2).as_secs_f64()
        );

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A node that is given one node to stay with (`peer.txt`) builds on what it has
    /// while it is alone, as it must. When that node comes back with a longer chain (the computer
    /// slept, or the connection was gone), it does not go on building on its old end while the rest
    /// comes in: those blocks would be dropped the moment the chain is whole, every one of them for
    /// nothing, and the wallet would have to step back for them. The other node is a `dahbad` in its own process:
    /// `cargo build --release --bin dahbad` (or `DAHBA_BIN=<folder with dahbad>`), then by itself:
    /// `cargo test --release -p dahba-app -- a_miner_with_one_peer_waits_while_a_longer_chain_comes_in --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_miner_with_one_peer_waits_while_a_longer_chain_comes_in() {
        const THEIRS: u64 = 600;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (peer_port, rpc_port) = (free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-one-peer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = || {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        // The node this one stays with, and the chain it will have that this one lacks
        let mut other = start_other();
        let client = connect().await;
        let their_rewards =
            Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        let made = Instant::now();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(their_rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        println!("their {THEIRS} blocks took {:.1} s to make", made.elapsed().as_secs_f64());
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();

        // Alone, while that node is away: it mines on what it has
        std::fs::write(dir.join(PEER_FILE), format!("127.0.0.1:{peer_port}")).unwrap();
        let node = Node::start(&dir, NetworkType::Devnet);
        assert!(!node.joins);
        let app = Arc::new(App::with_node(dir.clone(), NetworkType::Devnet, node));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let rpc = app.node.rpc.clone();
        let said: Arc<Mutex<Vec<(bool, u32, Instant)>>> = Default::default();
        let mine = |app: Arc<App>, said: Arc<Mutex<Vec<(bool, u32, Instant)>>>| {
            tokio::spawn(async move { app.mine(0, |progress| said.lock().unwrap().push((progress.waiting, progress.done, Instant::now()))).await })
        };
        let mining = mine(app.clone(), said.clone());
        let start = Instant::now();
        while rpc.get_block_dag_info().await.unwrap().block_count < 3 {
            assert!(start.elapsed() < Duration::from_secs(60) && !mining.is_finished(), "alone, the miner found nothing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        app.stop_mining();
        let alone = mining.await.unwrap().unwrap();
        assert!(alone >= 3 && said.lock().unwrap().iter().all(|&(waiting, ..)| !waiting), "alone it found {alone} and said {:?}", said.lock().unwrap());
        let alone = rpc.get_block_dag_info().await.unwrap().block_count;
        assert!(alone < THEIRS / 2, "{alone} blocks of its own: the other chain must be the longer one by far");
        said.lock().unwrap().clear();

        // The node is back, with a chain the miner lacks. Mining is asked for while it comes in.
        let mut other = start_other();
        let client = connect().await;
        let start = Instant::now();
        while !app.takes_a_longer_chain().await {
            assert!(start.elapsed() < Duration::from_secs(300), "the miner never began to fetch the longer chain");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // As after a start for a newer version: the window is told once that the mining goes on
        app.resumes.store(true, Ordering::SeqCst);
        assert!(app.miner().await.resumes);
        let asked = Instant::now();
        let mining = mine(app.clone(), said.clone());
        let had_their_chain = tokio::spawn({
            let rpc = rpc.clone();
            async move {
                while rpc.get_block_dag_info().await.map_or(0, |info| info.block_count) < THEIRS + alone {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Instant::now()
            }
        });
        let start = Instant::now();
        while !said.lock().unwrap().iter().any(|&(waiting, done, _)| !waiting && done >= 3) {
            assert!(start.elapsed() < Duration::from_secs(300), "no block found on the longer chain");
            assert!(!mining.is_finished(), "the mining ended by itself");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!app.miner().await.resumes, "it mines again and would still be started by the window");
        app.stop_mining();
        let found = mining.await.unwrap().unwrap();
        let said = said.lock().unwrap().clone();
        let had_their_chain = had_their_chain.await.unwrap();
        println!(
            "asked {:.2} s before the longer chain was whole; it said {} times that it waits",
            had_their_chain.saturating_duration_since(asked).as_secs_f64(),
            said.iter().filter(|said| said.0).count()
        );
        // It was asked while the chain came in (or this test shows nothing), it waited, and
        // while it waited it found nothing
        assert!(had_their_chain > asked, "the longer chain was whole before mining was asked for: nothing was tried");
        assert!(said.first().is_some_and(|said| said.0), "asked while the longer chain came in, it did not wait: {said:?}");
        assert!(said.iter().filter(|said| said.0).all(|&(_, done, _)| done == 0), "{said:?}");
        let began = said.iter().find(|said| !said.0).expect("it stopped waiting");
        assert!(began.2 + Duration::from_millis(50) >= had_their_chain, "it began before it had the longer chain");
        // What it found then stands on that chain and reached the other node
        assert!(found >= 3);
        let start = Instant::now();
        loop {
            let theirs = client.get_block_dag_info().await.unwrap();
            if theirs.block_count >= THEIRS + found as u64 && theirs.sink == rpc.get_block_dag_info().await.unwrap().sink {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "the other node holds {} blocks", theirs.block_count);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A copy that joins the main network throws its chain away once, when a version that asks for a
    /// later start first runs: the chain and the logs go, what Tor keeps stays, and the next start
    /// leaves the newly fetched chain alone.
    #[test]
    fn the_chain_is_started_over_once() {
        let node = std::env::temp_dir().join(format!("dahba-start-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&node);
        let chain = node.join("dahba-mainnet");
        for (folder, file) in [("datadir/consensus", "CURRENT"), ("logs", "dahba.log"), ("tor/state", "guards")] {
            std::fs::create_dir_all(chain.join(folder)).unwrap();
            std::fs::write(chain.join(folder).join(file), "x").unwrap();
        }
        std::fs::write(chain.join("a-file"), "x").unwrap();

        start_chain_over_once(&node, "dahba-mainnet");
        assert!(!chain.join("datadir").exists() && !chain.join("logs").exists() && !chain.join("a-file").exists());
        assert!(chain.join("tor/state/guards").exists(), "what Tor keeps is gone");
        assert_eq!(std::fs::read_to_string(node.join(CHAIN_MARK_FILE)).unwrap(), CHAIN_START);

        // The chain fetched after that is kept
        std::fs::create_dir_all(chain.join("datadir")).unwrap();
        start_chain_over_once(&node, "dahba-mainnet");
        assert!(chain.join("datadir").exists());

        // A new copy of the app has nothing to throw away, and is marked all the same
        let fresh = node.join("fresh");
        start_chain_over_once(&fresh, "dahba-mainnet");
        assert_eq!(std::fs::read_to_string(fresh.join(CHAIN_MARK_FILE)).unwrap(), CHAIN_START);
        let _ = std::fs::remove_dir_all(&node);
    }

    #[test]
    fn the_last_warnings_are_the_end_of_the_newest_log_from_a_whole_line() {
        let node = std::env::temp_dir().join(format!("dahba-warnings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&node);
        assert_eq!(last_warnings(&node), "", "no folder, no warnings");
        let log = |network: &str| node.join(network).join("logs");
        std::fs::create_dir_all(log("dahba-testnet-10")).unwrap();
        std::fs::write(log("dahba-testnet-10").join("dahba_err.log"), "an older network's line\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::create_dir_all(log("dahba-mainnet")).unwrap();
        std::fs::write(log("dahba-mainnet").join("dahba_err.log"), "short\n").unwrap();
        assert_eq!(last_warnings(&node), "short\n", "a short log whole, of the network that wrote last");
        let long: String = (0..400).map(|line| format!("warning number {line:04}\n")).collect();
        std::fs::write(log("dahba-mainnet").join("dahba_err.log"), &long).unwrap();
        let tail = last_warnings(&node);
        assert!(tail.len() as u64 <= LOG_TAIL && tail.starts_with("warning number ") && tail.ends_with("warning number 0399\n"), "{tail}");
        let _ = std::fs::remove_dir_all(&node);
    }

    /// A wallet does not wait for this app's node to fetch the chain. While that node has nothing
    /// (its port for peers is not the one the app was given), a wallet restored from its phrase
    /// reads through a node that has the chain, over that node's wallet port: the screen shows what
    /// the wallet holds and says it is up to date, and a payment could be sent. While that node is
    /// away the wallet keeps what it read and asks nobody. When the node comes back on the port
    /// the app knows, the app's own node fetches the chain and the wallet goes over to it, holding
    /// the same and without reading the chain anew. Needs `dahbad` built, and is run by itself:
    /// `cargo build --release --bin dahbad`, then
    /// `cargo test --release -p dahba-app -- a_wallet_reads_through_the_network_while_its_node_fetches --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_wallet_reads_through_the_network_while_its_node_fetches() {
        const THEIRS: u64 = 80;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (hidden_port, known_port, rpc_port, wallet_port) = (free_port(), free_port(), free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-reads-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = |peer_port: u16| {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .arg(format!("--rpclisten-borsh=127.0.0.1:{wallet_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        // The network: a node with a chain whose rewards are all one phrase's
        let phrase = new_phrase(12).unwrap();
        let mut other = start_other(hidden_port);
        let client = connect().await;
        let rewards = Wallet::new(&phrase, NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        // What that phrase holds, read by a wallet of its own over the node's wallet port
        let address = server::Address::Plain(format!("ws://127.0.0.1:{wallet_port}"));
        let theirs = {
            let asked = server::Server::connect(&address, NetworkType::Devnet).await.unwrap();
            let mut whole = Wallet::new(&phrase, NetworkType::Devnet, State::default()).unwrap();
            whole.sync(asked.rpc()).await.unwrap();
            whole.balance()
        };
        assert!(theirs.private > 0, "the phrase holds nothing of {THEIRS} rewards");

        // The app: its node looks for the others where they are not, and the app knows the other
        // node's wallet port. The phrase is restored in it.
        let first_node = format!("127.0.0.1:{known_port}").as_str().try_into().unwrap();
        let node = Node::start_from(&dir, NetworkType::Devnet, Some(first_node));
        assert!(node.joins);
        let mut app = App::with_node(dir.clone(), NetworkType::Devnet, node);
        app.server_address = Some(address);
        let app = Arc::new(app);
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(phrase, String::new()).await.unwrap();
        let read_to = |app: Arc<App>| async move { app.session.lock().await.as_ref().unwrap().wallet.state.blue_score };

        // The wallet holds it all, with nothing in the app's own node
        let start = Instant::now();
        loop {
            let overview = app.overview().await.unwrap();
            if app.through_server.load(Ordering::SeqCst) && overview.up_to_date && overview.private == format_amount(theirs.private) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "the wallet did not read through the other node: through it {}, up to date {}, holds {} of {}",
                app.through_server.load(Ordering::SeqCst),
                overview.up_to_date,
                overview.private,
                format_amount(theirs.private)
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        println!("the wallet held it all {:?} after it was restored, read through the other node", start.elapsed());
        assert_eq!(app.node.rpc.get_block_dag_info().await.unwrap().block_count, 0, "the app's own node was to have nothing");
        assert!(!app.has_the_chain().await);
        // A payment is not held back, and what it costs is asked of the node that has the chain
        app.can_send().await.expect("a wallet that reads through the network can pay through it");
        app.feerate().await.expect("the other node says what a payment costs");
        assert!(app.waits(vec![]).await.unwrap().is_empty());
        let before = read_to(app.clone()).await;
        assert!(before > 0);

        // The network's node is away: nobody is asked, and the wallet keeps what it read
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();
        tokio::time::sleep(FALLBACK * 2).await;
        assert!(app.through_server.load(Ordering::SeqCst), "the wallet went back to a node that has nothing");
        assert_eq!(read_to(app.clone()).await, before, "the wallet went back while the node it reads through was away");
        assert_eq!(app.overview().await.unwrap().private, format_amount(theirs.private));

        // It comes back where the app's node finds it: that node fetches the chain, and the wallet goes over to it
        let mut other = start_other(known_port);
        let start = Instant::now();
        let mut lowest = before;
        while app.through_server.load(Ordering::SeqCst) {
            lowest = lowest.min(read_to(app.clone()).await);
            assert!(start.elapsed() < Duration::from_secs(180), "the wallet never went over to the app's own node");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("the wallet went over to the app's own node {:?} after the other node came back", start.elapsed());
        assert!(app.has_the_chain().await);
        let start = Instant::now();
        loop {
            lowest = lowest.min(read_to(app.clone()).await);
            let overview = app.overview().await.unwrap();
            if overview.up_to_date && overview.private == format_amount(theirs.private) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "from its own node the wallet holds {} of {}", overview.private, format_amount(theirs.private));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Not anew: a wallet that read the chain again would have been at its beginning
        assert!(lowest + SETTLED_UNDER >= before, "the wallet went back from {before} to {lowest} when it changed nodes");
        assert!(!app.through_server.load(Ordering::SeqCst));

        // A node of its own that does not hold the chain's first blocks is never read from, with
        // the network or not (that a node says so is seen with real nodes in the node's own
        // tests, `a_node_that_joined_late_is_known_not_to_hold_the_first_blocks`): the wallet is
        // with the network's node again and stays there, holding the same, and pays through it
        *app.whole.lock().unwrap() = Some((false, Instant::now()));
        let start = Instant::now();
        while !app.through_server.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(60), "the wallet stayed with a node that lacks the first blocks");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep((FALLBACK + SERVER_LOOKED_AT_EVERY) * 2).await;
        assert!(app.has_the_chain().await);
        assert!(app.through_server.load(Ordering::SeqCst), "the wallet went back to a node that lacks the first blocks");
        assert!(matches!(app.pays_through().await, Ok(Asked::Theirs(_))));
        app.can_send().await.expect("a wallet that reads through the network can pay through it");
        let overview = app.overview().await.unwrap();
        assert!(overview.up_to_date, "through the network's node for good, the wallet is not up to date");
        assert_eq!(overview.private, format_amount(theirs.private));
        assert!(lowest.min(read_to(app.clone()).await) + SETTLED_UNDER >= before, "the wallet read the chain anew when it changed nodes");

        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A connection to the network's node that went down is let go of and made anew. The client
    /// tries once by itself when a connection drops; a node that is starting again refuses that
    /// try, and the client then never connects again. An app that went on holding such a
    /// connection could neither ask that node whether its blocks are in the chain nor mine or read
    /// through it, until the app itself was started again. Needs `dahbad` built, and is run by itself:
    /// `cargo test --release -p dahba-app -- a_connection_to_the_networks_node_is_made_anew --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a second node in one test process"]
    async fn a_connection_to_the_networks_node_is_made_anew_after_that_node_started_again() {
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (peer_port, rpc_port, wallet_port) = (free_port(), free_port(), free_port());
        let dir = std::env::temp_dir().join(format!("dahba-connects-anew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_node = || {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .arg(format!("--rpclisten-borsh=127.0.0.1:{wallet_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let address = server::Address::Plain(format!("ws://127.0.0.1:{wallet_port}"));
        let connect = || async {
            let start = Instant::now();
            loop {
                match server::Server::connect(&address, NetworkType::Devnet).await {
                    Ok(server) => break Arc::new(server),
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };

        let mut node = start_node();
        let mut held = Some(connect().await);
        assert!(server::Server::standing(&mut held).is_some());
        held.as_ref().unwrap().rpc().get_block_dag_info().await.expect("the node answers");

        // The node starts again: away for longer than the client's own one try at connecting
        assert!(std::process::Command::new("kill").args(["-INT", &node.id().to_string()]).status().unwrap().success());
        node.wait().unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut node = start_node();
        // It answers again, to somebody who connects
        connect().await.rpc().get_block_dag_info().await.expect("the node answers again");
        tokio::time::sleep(Duration::from_secs(3)).await;
        println!("the old connection stands again by itself: {}", held.as_ref().unwrap().is_up());

        // The connection held is down for good, so it is let go of, and the next one made answers
        if server::Server::standing(&mut held).is_none() {
            held = Some(connect().await);
        }
        assert!(held.as_ref().unwrap().is_up());
        held.as_ref().unwrap().rpc().get_block_dag_info().await.expect("the connection that is held answers");

        drop(held);
        let _ = node.kill();
        let _ = node.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A copy that is given one node to stay with (`peer.txt`) and whose line to that node is gone
    /// while the network goes on: it does not build on its old end, and it does not sit still. It
    /// mines through the network's always-on node within seconds, and the window is told how far
    /// its own node is. When the line is back it fetches what it lacks, still mining through that
    /// node, and then mines on its own.
    /// Needs `dahbad` built, and is run by itself: `cargo build --release --bin dahbad`, then
    /// `cargo test --release -p dahba-app -- a_miner_with_one_peer_mines_through_the_networks_node_while_its_line_is_gone --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_miner_with_one_peer_mines_through_the_networks_node_while_its_line_is_gone() {
        // More than the miner's node may be behind and still be built on
        const THEIRS: u64 = 2 * OWN_NODE_MAY_BE_BEHIND;
        const THROUGH_THEM: u32 = 40;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (hidden_port, known_port, rpc_port, wallet_port) = (free_port(), free_port(), free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-one-peer-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = |peer_port: u16| {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .arg(format!("--rpclisten-borsh=127.0.0.1:{wallet_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        // The network: a node with a chain the miner lacks, not reachable where the miner's line ends
        let mut other = start_other(hidden_port);
        let client = connect().await;
        let their_rewards = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(their_rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        // The miner with one line, which is gone, and the network's node to ask
        std::fs::write(dir.join(PEER_FILE), format!("127.0.0.1:{known_port}")).unwrap();
        let node = Node::start(&dir, NetworkType::Devnet);
        assert!(!node.joins);
        let mut app = App::with_node(dir.clone(), NetworkType::Devnet, node);
        app.server_address = Some(server::Address::Plain(format!("ws://127.0.0.1:{wallet_port}")));
        let app = Arc::new(app);
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let said: Arc<Mutex<Vec<(MiningProgress, Instant)>>> = Default::default();
        let asked = Instant::now();
        let mining = tokio::spawn({
            let (app, said) = (app.clone(), said.clone());
            async move { app.mine(0, |progress| said.lock().unwrap().push((progress, Instant::now()))).await }
        });
        let last = |said: &Arc<Mutex<Vec<(MiningProgress, Instant)>>>| said.lock().unwrap().last().map(|said| said.0.clone());

        // It mines through the network's node, and builds nothing on its own end
        let start = Instant::now();
        while last(&said).is_none_or(|last| last.done < THROUGH_THEM) {
            assert!(
                start.elapsed() < Duration::from_secs(180),
                "{:?} blocks through the network's node",
                last(&said).map(|last| last.done)
            );
            assert!(!mining.is_finished(), "the mining ended by itself");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let through_them = last(&said).unwrap().done;
        assert_eq!(app.node.rpc.get_block_count().await.unwrap().block_count, 0, "it built on its own old end");
        assert!(client.get_block_dag_info().await.unwrap().block_count >= THEIRS + u64::from(through_them));
        {
            let said = said.lock().unwrap();
            let first = said.iter().find(|said| said.0.done > 0).expect("it found a block");
            println!(
                "the first block through the network's node {:.2} s after mining was asked for",
                first.1.duration_since(asked).as_secs_f64()
            );
            assert!(first.1.duration_since(asked) < Duration::from_secs(20), "the first block took long");
            let working: Vec<_> = said.iter().filter(|said| !said.0.waiting).collect();
            // What the window is told meanwhile: nothing of what is missing is here yet
            assert!(
                working.len() >= 2 && working.len() == said.len() && working.iter().all(|said| said.0.fetched == Some(0.0)),
                "the fetching it told of: {:?}",
                said.iter().map(|said| (said.0.waiting, said.0.done, said.0.fetched)).collect::<Vec<_>>()
            );
        }

        // The line is back: the node the miner stays with answers where the line ends. The miner
        // fetches the chain, with its own blocks in it, and goes on mining on its own node.
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();
        let mut other = start_other(known_port);
        let client = connect().await;
        let start = Instant::now();
        let on_its_own = loop {
            assert!(
                start.elapsed() < Duration::from_secs(300),
                "the miner never mined on its own node: {:?}",
                last(&said).map(|l| (l.waiting, l.done, l.fetched))
            );
            assert!(!mining.is_finished(), "the mining ended by itself");
            if let Some(last) = last(&said).filter(|last| !last.waiting && last.fetched.is_none()) {
                break last.done;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        // It went over once its own node was about as far as the other, not on a piece of the chain
        let here = app.node.rpc.get_block_count().await.unwrap().block_count;
        assert!(here + OWN_NODE_MAY_BE_BEHIND >= THEIRS + u64::from(through_them), "it mines on its own node at {here} blocks");
        let start = Instant::now();
        while last(&said).unwrap().done < on_its_own + 5 {
            assert!(start.elapsed() < Duration::from_secs(120), "no block on its own node");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        app.stop_mining();
        let found = mining.await.unwrap().unwrap();
        // What it found stands on the one chain, in both nodes
        let start = Instant::now();
        loop {
            let (ours, theirs) = (app.node.rpc.get_block_dag_info().await.unwrap(), client.get_block_dag_info().await.unwrap());
            if ours.sink == theirs.sink && ours.block_count >= THEIRS + u64::from(through_them) + 5 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "{} blocks here, {} there, {found} found",
                ours.block_count,
                theirs.block_count
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A newcomer does not wait for the chain to mine. Until its own node has the chain it gets the
    /// block to work on from a node that has it, over that node's wallet port, and hands the
    /// finished block back; the rewards are its wallet's all the same. Once its own node has the
    /// chain it mines on that, without a break. The window is told how far the fetching is.
    ///
    /// The other node is first reachable for questions only: its port for peers is not the one the
    /// newcomer was given, so the newcomer has no chain and must mine through it. Then the node
    /// comes back on the port the newcomer knows. Needs `dahbad` built, and is run by itself:
    /// `cargo build --release --bin dahbad`, then
    /// `cargo test --release -p dahba-app -- a_newcomer_mines_through_a_node_that_has_the_chain --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_newcomer_mines_through_a_node_that_has_the_chain() {
        // More than the newcomer's node may be behind when the app goes over to it
        const THEIRS: u64 = 2 * OWN_NODE_MAY_BE_BEHIND;
        const REWARD: u64 = 665_000_000_000_000;
        // Enough through the other node that most of the rewards are counted, not only the last few
        const THROUGH_THEM: u32 = 40;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (hidden_port, known_port, rpc_port, wallet_port) = (free_port(), free_port(), free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-through-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = |peer_port: u16| {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .arg(format!("--rpclisten-borsh=127.0.0.1:{wallet_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        // The others: a node with a chain of their own blocks
        let mut other = start_other(hidden_port);
        let client = connect().await;
        let their_rewards =
            Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(their_rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        // The newcomer: its node looks for the others where they are not, and the app knows the
        // other node's wallet port
        let first_node = format!("127.0.0.1:{known_port}").as_str().try_into().unwrap();
        let node = Node::start_from(&dir, NetworkType::Devnet, Some(first_node));
        assert!(node.joins);
        let mut app = App::with_node(dir.clone(), NetworkType::Devnet, node);
        app.server_address = Some(server::Address::Plain(format!("ws://127.0.0.1:{wallet_port}")));
        let app = Arc::new(app);
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let said: Arc<Mutex<Vec<MiningProgress>>> = Default::default();
        let mining = tokio::spawn({
            let (app, said) = (app.clone(), said.clone());
            async move { app.mine(0, |progress| said.lock().unwrap().push(progress)).await }
        });
        let last = |said: &Arc<Mutex<Vec<MiningProgress>>>| said.lock().unwrap().last().cloned();

        // It mines through the other node, with nothing in its own
        let start = Instant::now();
        while last(&said).is_none_or(|last| last.done < THROUGH_THEM) {
            assert!(
                start.elapsed() < Duration::from_secs(180),
                "{:?} blocks through the other node",
                last(&said).map(|last| last.done)
            );
            assert!(!mining.is_finished(), "the mining ended by itself");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let through_them = last(&said).unwrap().done;
        assert_eq!(app.node.rpc.get_block_count().await.unwrap().block_count, 0, "the newcomer's node has blocks");
        assert!(client.get_block_dag_info().await.unwrap().block_count >= THEIRS + u64::from(through_them));
        {
            let said = said.lock().unwrap();
            let working: Vec<_> = said.iter().filter(|said| !said.waiting).collect();
            // What the window is told meanwhile: nothing of the chain is here yet
            assert!(working.len() >= 3 && working.iter().all(|said| said.fetched == Some(0.0)), "the fetching it told of");
        }

        // The others come back where the newcomer looks for them. It fetches their chain, with its
        // own blocks in it, and goes on mining on its own node.
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();
        let mut other = start_other(known_port);
        let client = connect().await;
        let start = Instant::now();
        let on_its_own = loop {
            assert!(
                start.elapsed() < Duration::from_secs(300),
                "the newcomer never mined on its own node: {:?}",
                last(&said).map(|l| (l.waiting, l.done, l.fetched))
            );
            assert!(!mining.is_finished(), "the mining ended by itself");
            if let Some(last) = last(&said).filter(|last| !last.waiting && last.fetched.is_none()) {
                break last.done;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        {
            let (ours, theirs) = (app.node.rpc.get_block_dag_info().await.unwrap(), client.get_block_dag_info().await.unwrap());
            let peers = app.node.rpc.get_connected_peer_info().await.unwrap().peer_info;
            println!(
                "ON ITS OWN at {on_its_own} found: {} blocks, {} headers, daa {} here; {} blocks, daa {} there; fetching from a peer: {:?}",
                ours.block_count,
                ours.header_count,
                ours.virtual_daa_score,
                theirs.block_count,
                theirs.virtual_daa_score,
                peers.iter().map(|peer| peer.is_ibd_peer).collect::<Vec<_>>()
            );
        }
        // It went over once its own node was about as far as the other, not on a piece of the chain
        let here = app.node.rpc.get_block_count().await.unwrap().block_count;
        assert!(here + OWN_NODE_MAY_BE_BEHIND >= THEIRS + u64::from(through_them), "it mines on its own node at {here} blocks");
        assert!(!app.apart.load(Ordering::SeqCst), "it takes itself to be apart from the node it has the chain of");
        let start = Instant::now();
        while last(&said).unwrap().done < on_its_own + 5 {
            assert!(start.elapsed() < Duration::from_secs(120), "no block on its own node");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        app.stop_mining();
        let found = mining.await.unwrap().unwrap();

        // Every block it found is in both nodes, and paid its wallet: those found through the other
        // node as much as its own
        let start = Instant::now();
        loop {
            let (ours, theirs) = (app.node.rpc.get_block_dag_info().await.unwrap(), client.get_block_dag_info().await.unwrap());
            if ours.sink == theirs.sink && ours.block_count == THEIRS + u64::from(found) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "{} blocks here and {} there, after {found} found",
                ours.block_count,
                theirs.block_count
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // A chain's first 600 blocks pay the launch reward and the ones after it 5.38803331 coins
        // (the node's own tests go by the same figures). The newcomer's blocks stand on THEIRS of
        // the others', and it may have found many while its node was still looking for them.
        const LAUNCH_BLOCKS: u64 = 600;
        const LATER_REWARD: u64 = 538_803_331;
        let pays = |blocks: u64| {
            let at_launch = blocks.min(LAUNCH_BLOCKS - THEIRS);
            at_launch * REWARD + (blocks - at_launch) * LATER_REWARD
        };
        let start = Instant::now();
        let held = loop {
            let held = parse_amount(&caught_up(&app).await.private).unwrap();
            // The newest few may still be on their way into the wallet
            if held + 5 * REWARD >= pays(u64::from(found)) && held >= pays(u64::from(through_them).saturating_sub(5)) {
                break held;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "{held} held for {found} blocks, which pay {}", pays(u64::from(found)));
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert!(held <= pays(u64::from(found)), "{held} held for {found} blocks, which pay {}", pays(u64::from(found)));
        println!("{found} blocks found, {through_them} of them through the other node; the wallet holds {held} of the {} they pay", pays(u64::from(found)));

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A new wallet on a computer whose node has no chain yet. The network's newest block is asked
    /// of the network's always-on node when the phrase is made; the wallet reads nothing until
    /// this app's node has that block, and then begins under it instead of at the first block.
    /// Needs `dahbad` built, and is run by itself:
    /// `cargo test --release -p dahba-app -- a_new_wallet_waits_for_the_chain_and_begins_where_it_was --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a second node in one test process"]
    async fn a_new_wallet_waits_for_the_chain_and_begins_where_it_was() {
        const THEIRS: u64 = 160;
        let free_port = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (hidden_port, known_port, rpc_port, wallet_port) = (free_port(), free_port(), free_port(), free_port());
        let base = std::env::temp_dir().join(format!("dahba-made-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, other_dir) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let bin = std::env::var_os("DAHBA_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release"))
            .join("dahbad");
        let start_other = |peer_port: u16| {
            std::process::Command::new(&bin)
                .args(["--devnet", "--nodnsseed", "--disable-upnp", "--nologfiles", "--enable-unsynced-mining", "--utxoindex"])
                .arg(format!("--appdir={}", other_dir.display()))
                .arg(format!("--listen=127.0.0.1:{peer_port}"))
                .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
                .arg(format!("--rpclisten-borsh=127.0.0.1:{wallet_port}"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|error| panic!("{} did not start: {error}", bin.display()))
        };
        let connect = || async {
            let start = Instant::now();
            loop {
                match kaspa_grpc_client::GrpcClient::connect(format!("grpc://127.0.0.1:{rpc_port}")).await {
                    Ok(client) => break client,
                    Err(error) => assert!(start.elapsed() < Duration::from_secs(60), "the other node does not answer: {error}"),
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        // The others: a node with a chain of their own blocks
        let mut other = start_other(hidden_port);
        let client = connect().await;
        let their_rewards = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
        for _ in 0..THEIRS {
            let mut block = client.get_block_template(their_rewards.next(), vec![]).await.unwrap().block;
            let unsolved: Header = (&block.header).try_into().unwrap();
            let (nonce, mut header) =
                tokio::task::spawn_blocking(move || (find_nonce(&unsolved, &AtomicBool::new(false), &AtomicU64::new(0)), unsolved))
                    .await
                    .unwrap();
            let nonce = nonce.expect("a nonce");
            header.nonce = nonce;
            header.finalize();
            block.header.nonce = nonce;
            assert!(client.submit_block(block, false).await.unwrap().report.is_success());
            let start = Instant::now();
            while client.get_block_dag_info().await.unwrap().sink != header.hash {
                assert!(start.elapsed() < Duration::from_secs(10), "the other node did not take its block in");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let their_newest = client.get_block_dag_info().await.unwrap().sink;

        // The newcomer: its node looks for the others where they are not, and the app knows the
        // other node's wallet port
        let first_node = format!("127.0.0.1:{known_port}").as_str().try_into().unwrap();
        let node = Node::start_from(&dir, NetworkType::Devnet, Some(first_node));
        let mut app = App::with_node(dir.clone(), NetworkType::Devnet, node);
        app.server_address = Some(server::Address::Plain(format!("ws://127.0.0.1:{wallet_port}")));
        app.no_tokens.store(true, Ordering::SeqCst);
        let app = Arc::new(app);
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.set_auto_combine(false);
        let phrase = app.new_seed_phrase(12).unwrap();
        app.note_where_made().await;
        assert_eq!(app.made.lock().unwrap().last().unwrap().1, Some(their_newest), "the network's node was asked where the chain is");
        app.create_wallet(phrase, String::new()).await.unwrap();
        assert!(app.made_path().exists());

        // Its node has nothing: the wallet waits, and reads nothing
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(app.node.rpc.get_block_count().await.unwrap().block_count, 0, "the newcomer's node has blocks");
        {
            let session = app.session.lock().await;
            let wallet = &session.as_ref().unwrap().wallet;
            assert_eq!((wallet.made_at(), wallet.state.cursor), (Some(their_newest), None));
        }

        // The others come back where the newcomer looks for them, and it fetches their chain
        client.disconnect().await.unwrap();
        assert!(std::process::Command::new("kill").args(["-INT", &other.id().to_string()]).status().unwrap().success());
        other.wait().unwrap();
        let mut other = start_other(known_port);
        let client = connect().await;
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(300), "the wallet never began");
            let session = app.session.lock().await;
            let wallet = &session.as_ref().unwrap().wallet;
            if wallet.made_at().is_none() && wallet.state.cursor.is_some() {
                // Under the block the network's node named, with the rewards of before in its tree
                assert!(wallet.state.tree.size() + 40 > THEIRS && wallet.state.blue_score + 40 > THEIRS, "{} {}", wallet.state.tree.size(), wallet.state.blue_score);
                assert!(wallet.state.activity.is_empty() && wallet.balance().private == 0);
                break;
            }
            drop(session);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!app.made_path().exists(), "the note outlived the wallet's beginning");
        assert!(app.read_wallet("").unwrap().0.state.cursor.is_some(), "what it began with was not saved");

        client.disconnect().await.unwrap();
        follower.abort();
        app.node.stop();
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Reaches the main network's always-on node the way a new app does before its own node has the
    /// chain: a node of the main network is started in an empty folder (Tor on, as in the app), and
    /// the server is asked through it for the length of the chain and for a block to work on. Says
    /// how long each took. Nothing is mined and no block is handed in.
    /// `cargo test --release -p dahba-app -- ask_the_server_like_a_new_app --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool: the real network, through Tor"]
    async fn ask_the_server_like_a_new_app() {
        let dir = std::env::temp_dir().join(format!("dahba-ask-server-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let start = Instant::now();
        let node = Node::start_from(&dir, NetworkType::Mainnet, None);
        assert!(node.joins, "a copy in an empty folder joins the network");
        // The node says which way it reaches its peers when its network service has started
        while !kaspa_p2p_lib::outbound_is_private() {
            assert!(start.elapsed() < Duration::from_secs(120), "the node is to reach its peers through Tor");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("TOR after {:.1} s", start.elapsed().as_secs_f32());
        let server = loop {
            match server::Server::connect(&server::MAIN_NETWORK, NetworkType::Mainnet).await {
                Ok(server) => break server,
                Err(error) => {
                    assert!(start.elapsed() < Duration::from_secs(180), "the server did not answer: {error}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        println!("CONNECTED after {:.1} s", start.elapsed().as_secs_f32());
        let rewards = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Mainnet, State::default()).unwrap().reward_addresses();
        for _ in 0..5 {
            let asked = Instant::now();
            let count = server.rpc().get_block_count().await.unwrap();
            println!("CHAIN {} blocks, asked in {} ms", count.block_count, asked.elapsed().as_millis());
            let asked = Instant::now();
            match server.rpc().get_block_template(rewards.next(), vec![]).await {
                Ok(template) => println!("MINERS served in {} ms, synced {}", asked.elapsed().as_millis(), template.is_synced),
                Err(error) => println!("MINERS refused in {} ms: {error}", asked.elapsed().as_millis()),
            }
        }
        let here = node.rpc.get_block_count().await.unwrap();
        println!("OWN NODE {} headers, {} blocks after {:.1} s", here.header_count, here.block_count, start.elapsed().as_secs_f32());
        drop(server);
        node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A new copy of the app on the main network, as a newcomer has it: an empty folder, Tor on, a
    /// phrase made in the app. Says how long it takes until the wallet is up to date, which it is
    /// through the network's always-on node while the app's own node has only begun to fetch the
    /// chain, and what a payment's cost takes to ask. The wallet begins where the chain is, so
    /// nothing of the chain's past is read. Nothing is sent or mined.
    /// `cargo test --release -p dahba-app -- a_new_app_is_ready_through_the_server --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool: the real network, through Tor"]
    async fn a_new_app_is_ready_through_the_server() {
        let dir = std::env::temp_dir().join(format!("dahba-new-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let start = Instant::now();
        let node = Node::start_from(&dir, NetworkType::Mainnet, None);
        assert!(node.joins, "a copy in an empty folder joins the network");
        while !kaspa_p2p_lib::outbound_is_private() {
            assert!(start.elapsed() < Duration::from_secs(120), "the node is to reach its peers through Tor");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!("TOR after {:.1} s", start.elapsed().as_secs_f32());
        let app = Arc::new(App::with_node(dir.clone(), NetworkType::Mainnet, node));
        assert!(app.server_address.is_some());
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        let phrase = app.new_seed_phrase(12).unwrap();
        app.note_where_made().await;
        let made = app.made.lock().unwrap().first().and_then(|made| made.1);
        let own = app.node.rpc.get_sink().await.unwrap().sink;
        println!("WHERE THE CHAIN IS noted after {:.1} s: {}", start.elapsed().as_secs_f32(), match made {
            Some(made) if made == own => "this app's own first block",
            Some(_) => "a block of the network",
            None => "nothing",
        });
        app.create_wallet(phrase, String::new()).await.unwrap();
        let made = Instant::now();
        let mut said = Instant::now();
        loop {
            let overview = app.overview().await.unwrap();
            if overview.up_to_date {
                break;
            }
            if said.elapsed() >= Duration::from_secs(5) {
                println!("  not yet after {:.0} s: through the server {}", made.elapsed().as_secs_f32(), app.through_server.load(Ordering::SeqCst));
                said = Instant::now();
            }
            assert!(made.elapsed() < Duration::from_secs(300), "the wallet was not up to date in five minutes");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        println!(
            "UP TO DATE {:.1} s after the wallet was made, {:.1} s after the app started, through the server: {}",
            made.elapsed().as_secs_f32(),
            start.elapsed().as_secs_f32(),
            app.through_server.load(Ordering::SeqCst)
        );
        {
            let session = app.session.lock().await;
            let session = session.as_ref().unwrap();
            println!(
                "THE WALLET stands at {}, the network's newest is {}, a second wallet: {:?}",
                session.wallet.state.blue_score,
                app.server_newest.load(Ordering::SeqCst),
                session.check.as_ref().map(|check| check.wallet.state.blue_score)
            );
        }
        let asked = Instant::now();
        let cost = app.feerate().await.map(|_| "answered");
        println!("A PAYMENT'S COST asked in {} ms: {cost:?}", asked.elapsed().as_millis());
        println!("A PAYMENT may be sent: {:?}", app.can_send().await.is_ok());
        // It stays so while the app's own node fetches
        let mut not_up_to_date = 0;
        for look in 0..300 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let overview = app.overview().await.unwrap();
            not_up_to_date += u32::from(!overview.up_to_date);
            if look % 50 != 49 {
                continue;
            }
            let here = app.node.rpc.get_block_count().await.unwrap();
            println!(
                "  up to date {}, through the server {}; own node {} headers, {} blocks, {} peers",
                overview.up_to_date,
                app.through_server.load(Ordering::SeqCst),
                here.header_count,
                here.block_count,
                overview.peers
            );
        }
        println!("NOT UP TO DATE at {not_up_to_date} of 300 looks in half a minute");
        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Asks a main network node on its wallet port (the address a web wallet is built with) what it
    /// holds, and whether it serves miners. For the look that the always-on node stands on the same
    /// block as the app that mines (the network's always-on node).
    /// `DAHBA_NODE=wss://node.dahba.cash cargo test --release -p dahba-app -- ask_a_node --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "a tool"]
    async fn ask_a_node() {
        use kaspa_wrpc_client::{
            KaspaRpcClient, WrpcEncoding,
            client::{ConnectOptions, ConnectStrategy},
            prelude::NetworkId,
        };
        let url = std::env::var("DAHBA_NODE").expect("DAHBA_NODE names the node, as wss://… or ws://…");
        let network = Some(NetworkId::new(NetworkType::Mainnet));
        let client = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(url.as_str()), None, network, None).unwrap();
        let options = ConnectOptions {
            block_async_connect: true,
            connect_timeout: Some(Duration::from_secs(15)),
            strategy: ConnectStrategy::Fallback,
            ..Default::default()
        };
        client.connect(Some(options)).await.unwrap_or_else(|error| panic!("{url} did not answer: {error}"));
        let server = client.get_server_info().await.unwrap();
        println!("NODE {} {} index {}", server.server_version, server.network_id, server.has_utxo_index);
        let info = client.get_block_dag_info().await.unwrap();
        println!("BLOCKS {} SINK {}", info.block_count, info.sink);
        // How old its newest block is: a node in step with the network has one of the last seconds
        let newest = client.get_block(info.sink, false).await.unwrap().header.timestamp;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        println!("NEWEST BLOCK {} s old, synced: {}, tips {}", now.saturating_sub(newest) / 1000, server.is_synced, info.tip_hashes.len());
        println!("BLUE SCORE {} DAA {}", client.get_sink_blue_score().await.unwrap(), info.virtual_daa_score);
        // The two figures the app's mining rows show of the network, asked the way the app asks its own node
        match client.estimate_network_hashes_per_second(NETWORK_RATE_WINDOW, None).await {
            Ok(rate) => println!("HASHRATE {rate} a second over {NETWORK_RATE_WINDOW} blocks, DIFFICULTY {}", info.difficulty),
            Err(error) => println!("HASHRATE not told: {error}"),
        }
        let address =
            Wallet::new(&new_phrase(12).unwrap(), NetworkType::Mainnet, State::default()).unwrap().reward_addresses().next();
        match client.get_block_template(address, vec![]).await {
            Ok(_) => println!("MINERS served"),
            Err(error) => println!("MINERS refused: {error}"),
        }
        client.disconnect().await.unwrap();
    }

    /// A new wallet's first steps of reading the main network's chain from a node on its wallet
    /// port, as a web wallet reads it: which way it ends up asking (a node from before the lean
    /// way is asked the general way after the first question), and how fast.
    /// `DAHBA_NODE=wss://node.dahba.cash DAHBA_STEPS=20 cargo test --release -p dahba-app -- read_from_a_node --ignored --nocapture`
    /// With `DAHBA_PASS_OVER=1` the wallet passes over the blocks that hold nothing for it, where
    /// the node knows that way.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn read_from_a_node() {
        use dahba_wallet::SyncAnswer;
        use kaspa_wrpc_client::{
            KaspaRpcClient, WrpcEncoding,
            client::{ConnectOptions, ConnectStrategy},
            prelude::NetworkId,
        };
        let url = std::env::var("DAHBA_NODE").expect("DAHBA_NODE names the node, as wss://… or ws://…");
        let steps: u64 = std::env::var("DAHBA_STEPS").ok().and_then(|steps| steps.parse().ok()).unwrap_or(20);
        let network = Some(NetworkId::new(NetworkType::Mainnet));
        // DAHBA_JSON=1: the node's other wallet port, which speaks JSON
        let encoding = if std::env::var_os("DAHBA_JSON").is_some() { WrpcEncoding::SerdeJson } else { WrpcEncoding::Borsh };
        let client = KaspaRpcClient::new(encoding, Some(url.as_str()), None, network, None).unwrap();
        let options = ConnectOptions {
            block_async_connect: true,
            connect_timeout: Some(Duration::from_secs(15)),
            strategy: ConnectStrategy::Fallback,
            ..Default::default()
        };
        client.connect(Some(options)).await.unwrap_or_else(|error| panic!("{url} did not answer: {error}"));
        let mut wallet = Wallet::new(&new_phrase(24).unwrap(), NetworkType::Mainnet, State::default()).unwrap();
        wallet.pass_over_rewards(std::env::var_os("DAHBA_PASS_OVER").is_some());
        let (mut blocks, mut bytes, mut lean_answers) = (0u64, 0u64, 0u64);
        let (mut passing, mut passing_bytes, mut level) = (0u64, 0u64, false);
        let (mut asking, mut applying) = (Duration::ZERO, Duration::ZERO);
        let began = Instant::now();
        for step in 1..=steps {
            let question = wallet.sync_question();
            let started = Instant::now();
            let answer = Wallet::sync_ask(&client, &question).await;
            asking += started.elapsed();
            match &answer {
                SyncAnswer::Lean(Ok(answer)) => {
                    blocks += answer.block_count;
                    bytes += answer.blocks.len() as u64;
                    lean_answers += 1;
                }
                SyncAnswer::Lean(Err(error)) => println!("READ step {step}: the lean way: {error}"),
                SyncAnswer::General { answer: Ok(answer), found } => {
                    blocks += answer.chain_block_accepted_transactions.len() as u64;
                    if *found == Some(false) {
                        println!("READ step {step}: the node does not know the lean way, and answered the general way");
                    }
                }
                SyncAnswer::General { answer: Err(error), .. } => println!("READ step {step}: the general way: {error}"),
                SyncAnswer::Skip(Some(answer)) => {
                    passing += 1;
                    passing_bytes += answer.skip.len() as u64;
                }
                SyncAnswer::Skip(None) => println!("READ step {step}: the node did not say what to pass over"),
                // The rest are counted nowhere here: block rewards read from the node's book, and a step that only waits
                SyncAnswer::SkipWithRewards(..) | SyncAnswer::SkipOwing(_) | SyncAnswer::Reading => {}
            }
            let started = Instant::now();
            let (_, more) = wallet.sync_apply(&client, answer).await.unwrap();
            applying += started.elapsed();
            if !more {
                level = true;
                break;
            }
        }
        let took = began.elapsed().as_secs_f64();
        if wallet.passes_over_rewards() || passing > 0 {
            println!(
                "READ passing over: {passing} answers of {passing_bytes} bytes, {} leaves passed over; up to date: {level}; still passes over (its tree is the chain's): {}",
                wallet.passed_over(),
                wallet.passes_over_rewards(),
            );
        }
        println!(
            "READ from {url}: {blocks} blocks in {took:.1} s, {:.0} blocks a second; {lean_answers} lean answers, {} bytes a block; the node {:.1} s, the wallet {:.1} s; asks lean at the end: {}; tree of {} leaves",
            blocks as f64 / took,
            if lean_answers > 0 { bytes / blocks.max(1) } else { 0 },
            asking.as_secs_f64(),
            applying.as_secs_f64(),
            wallet.asks_lean(),
            wallet.state.tree.size(),
        );
        assert!(blocks > 0, "nothing was read");
        client.disconnect().await.unwrap();
    }

    /// Nodes that stand behind one address keep the places wallets leave together
    /// (`kaspa_rpc_service::places`). A place is left with each of the nodes named in turn, and
    /// every one of them is asked for it: as a wallet asks, and as another node asks, which is
    /// what the node holds itself. Each run leaves one small place of no wallet behind.
    /// `DAHBA_NODES=ws://<node>,ws://<node> DAHBA_JSON=1 cargo test --release -p dahba-app -- places_at_nodes --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn places_at_nodes() {
        use kaspa_consensus_core::wallet_place::place_name;
        use kaspa_rpc_core::{RpcHash, WalletPlaceRequest};
        use kaspa_wrpc_client::{
            KaspaRpcClient, WrpcEncoding,
            client::{ConnectOptions, ConnectStrategy},
            prelude::NetworkId,
        };
        let urls = std::env::var("DAHBA_NODES").expect("DAHBA_NODES names the nodes, as ws://… or wss://…, with commas between");
        let encoding = if std::env::var_os("DAHBA_JSON").is_some() { WrpcEncoding::SerdeJson } else { WrpcEncoding::Borsh };
        let mut nodes = vec![];
        for url in urls.split(',') {
            let client = KaspaRpcClient::new(encoding, Some(url), None, Some(NetworkId::new(NetworkType::Mainnet)), None).unwrap();
            let options = ConnectOptions {
                block_async_connect: true,
                connect_timeout: Some(Duration::from_secs(15)),
                strategy: ConnectStrategy::Fallback,
                ..Default::default()
            };
            client.connect(Some(options)).await.unwrap_or_else(|error| panic!("{url} did not answer: {error}"));
            let node = client.get_server_info().await.unwrap();
            println!("PLACES {url} says API {}.{}", node.rpc_api_version, node.rpc_api_revision);
            nodes.push((url, client));
        }
        // A secret nobody has used: of this moment
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let mut moment = [0; 32];
        moment[..16].copy_from_slice(&now.to_le_bytes());
        let secret = place_name(&RpcHash::from_bytes(moment));
        let name = place_name(&secret);
        let alone = |node: &KaspaRpcClient| {
            let node = node.clone();
            async move {
                let request = WalletPlaceRequest { name, secret: None, version: 0, place: vec![], relay: 2 };
                node.wallet_place_call(None, request).await.map(|answer| answer.version)
            }
        };
        let asked = Instant::now();
        let nothing = nodes[0].1.get_wallet_place(name).await.unwrap();
        println!("PLACES asked for a place nobody left: empty {} in {:?}", nothing.place.is_empty(), asked.elapsed());
        for (index, (url, node)) in nodes.iter().enumerate() {
            let version = index as u64 + 1;
            let place = vec![version as u8; 5000];
            let left = Instant::now();
            let kept = node.put_wallet_place(name, secret, version, place.clone()).await.unwrap().version;
            println!("PLACES left version {version} with {url}: it holds {kept}, in {:?}", left.elapsed());
            for (other_url, other) in &nodes {
                let asked = Instant::now();
                let answer = other.get_wallet_place(name).await.unwrap();
                let took = asked.elapsed();
                let right = answer.version == version && answer.place == place;
                // What it holds itself, once the place was passed on to it
                let began = Instant::now();
                let mut holds = alone(other).await.unwrap();
                while holds != version && began.elapsed() < Duration::from_secs(10) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    holds = alone(other).await.unwrap();
                }
                println!(
                    "PLACES   {other_url} asked as a wallet asks: version {} {} in {took:?}; holds {holds} itself after {:?}",
                    answer.version,
                    if right { "RIGHT" } else { "WRONG" },
                    began.elapsed()
                );
                assert!(right && holds == version, "{other_url} does not have the place left with {url}");
            }
        }
        for (_, node) in nodes {
            node.disconnect().await.unwrap();
        }
    }

    /// A node answers a wallet that passes over in two forms (`kaspa_consensus_core::wallet_skip`):
    /// the one wallets asked for at first, and the short one. Both are asked for the whole of
    /// the main network's chain and held against each other: the same blocks, the same trees
    /// before them, and of every payment the same nullifiers, leaves and note beginnings.
    /// `DAHBA_NODE=wss://node.dahba.cash cargo test --release -p dahba-app -- both_forms_of_passing_over --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn both_forms_of_passing_over() {
        use kaspa_consensus_core::{
            shielded::ShieldedPayload,
            subnets::SUBNETWORK_ID_SHIELDED,
            wallet_chain::WalletChainBlock,
            wallet_skip::{self, ShortAction, ShortPayment, WalletSkipEnd, WalletSkipTree},
        };
        use kaspa_wrpc_client::{
            KaspaRpcClient, WrpcEncoding,
            client::{ConnectOptions, ConnectStrategy},
            prelude::NetworkId,
        };
        let url = std::env::var("DAHBA_NODE").expect("DAHBA_NODE names the node, as wss://… or ws://…");
        let encoding = if std::env::var_os("DAHBA_JSON").is_some() { WrpcEncoding::SerdeJson } else { WrpcEncoding::Borsh };
        let client = KaspaRpcClient::new(encoding, Some(url.as_str()), None, Some(NetworkId::new(NetworkType::Mainnet)), None).unwrap();
        let options = ConnectOptions {
            block_async_connect: true,
            connect_timeout: Some(Duration::from_secs(15)),
            strategy: ConnectStrategy::Fallback,
            ..Default::default()
        };
        client.connect(Some(options)).await.unwrap_or_else(|error| panic!("{url} did not answer: {error}"));
        let node = client.get_server_info().await.unwrap();
        println!("FORMS the node says API {}.{}", node.rpc_api_version, node.rpc_api_revision);
        // Where a wallet with no history starts: the first block
        let first = kaspa_consensus_core::config::params::MAINNET_PARAMS.genesis.hash;

        // Of a block: its hash, the tree before it, and of each payment what a wallet reads
        type Payment = (i64, Vec<([u8; 32], [u8; 32], [u8; 32], Vec<u8>)>);
        type Step = (kaspa_rpc_core::RpcHash, WalletSkipTree, u64, Vec<Payment>, usize);
        fn step(before: WalletSkipTree, blue_score_before: u64, block: &WalletChainBlock, short: bool) -> Step {
            let read = |action: ShortAction| (*action.nullifier, *action.commitment, *action.ephemeral_key, action.note.to_vec());
            let payments = block
                .transactions
                .iter()
                .filter(|transaction| transaction.subnetwork_id == SUBNETWORK_ID_SHIELDED)
                .map(|transaction| match short {
                    true => {
                        let payment = ShortPayment::parse(&transaction.payload).expect("a payment in the short form");
                        (payment.value_balance(), payment.actions().map(read).collect())
                    }
                    false => {
                        let payment = ShieldedPayload::parse(&transaction.payload).expect("a whole payment");
                        (payment.value_balance(), ShortAction::of_whole(payment.actions()).map(read).collect())
                    }
                })
                .collect();
            (block.hash, before, blue_score_before, payments, block.transactions.len())
        }
        let mut read: Vec<(Vec<Step>, Option<WalletSkipEnd>, usize, usize)> = vec![];
        for short in [false, true] {
            let (mut steps, mut start, mut bytes, mut answers) = (vec![], first, 0usize, 0usize);
            let end = loop {
                let answer = match short {
                    true => client.get_wallet_skip_short(start, None).await,
                    false => client.get_wallet_skip(start, None).await,
                }
                .unwrap_or_else(|error| panic!("the node did not answer (short: {short}): {error}"));
                assert!(!answer.removed);
                bytes += answer.skip.len();
                answers += 1;
                let end = steps.len();
                let ended = match short {
                    true => {
                        let skip = wallet_skip::decode_short(&answer.skip).expect("an answer in the short form");
                        for part in &skip.steps {
                            // The tree after a block is the one before it and the block's leaves
                            let transactions = || part.block.transactions.iter();
                            let rewards = transactions().flat_map(|transaction| &transaction.outputs).filter(|output| output.leaf.is_some()).count();
                            let payments = transactions().filter_map(|transaction| ShortPayment::parse(&transaction.payload));
                            let leaves = rewards + payments.map(|payment| payment.actions().len()).sum::<usize>();
                            assert_eq!(part.after.size, part.before.size + leaves as u64, "the tree after block {}", part.block.hash);
                            steps.push(step(part.before.clone(), part.blue_score_before, &part.block, true));
                        }
                        skip.end
                    }
                    false => {
                        let skip = wallet_skip::decode(&answer.skip).expect("an answer in the first form");
                        for mut part in skip.steps {
                            wallet_skip::make_room_for_proofs(&mut part.block);
                            steps.push(step(part.before, part.blue_score_before, &part.block, false));
                        }
                        skip.end
                    }
                };
                match ended {
                    Some(end) => break Some(end),
                    None if steps.len() == end => break None,
                    None => start = steps.last().expect("one was added").0,
                }
            };
            let actions: usize = steps.iter().flat_map(|step| &step.3).map(|payment| payment.1.len()).sum();
            println!(
                "FORMS {}: {answers} answers, {bytes} bytes, {} blocks with {actions} actions, ends at {:?}",
                if short { "the short form" } else { "the first form" },
                steps.len(),
                end.as_ref().map(|end| end.blue_score),
            );
            read.push((steps, end, bytes, answers));
        }
        let (short, whole) = (read.pop().unwrap(), read.pop().unwrap());
        // The chain grows between the two readings: what both have is held against each other.
        // The first tree of each answer is told from where that answer began, and answers end at
        // other blocks in the two forms: those roots are not compared there.
        let both = whole.0.len().min(short.0.len());
        assert!(both > 0, "nothing to compare");
        for (one, other) in whole.0.iter().zip(&short.0) {
            assert_eq!((one.0, one.2, &one.3, one.4), (other.0, other.2, &other.3, other.4), "block {}", one.0);
            assert_eq!((one.1.size, &one.1.edge), (other.1.size, &other.1.edge), "the tree before block {}", one.0);
        }
        println!("FORMS the same {both} blocks in both forms, payment for payment");
        client.disconnect().await.unwrap();
    }

    /// The app on the public test network, beside that network's server as it is hosted
    /// (the test network's server): the server's two programs are started from `DAHBA_BIN` on
    /// ports of this machine, and the app's node stays with the server's (`peer-testnet.txt`).
    ///
    /// What is looked at: a chain nobody uses gets a block now and then and no more; mining in
    /// the app gives the wallet coins it can spend; a payment sent while nobody mines is in a
    /// block within seconds, with the blocks behind it that the server's miner owes it; and the
    /// app says which network it is on. Run by hand, by itself, with the programs built:
    /// `DAHBA_BIN=$PWD/target/release cargo test --release -p dahba-app -- the_public_test_network_beside_its_server --ignored --nocapture`
    ///
    /// With `DAHBA_TEST_NETWORK=hosted` nothing is started here and the same is looked at on the
    /// real test network: the app finds its server as anybody's does. It leaves about 1,150
    /// blocks and three payments on that chain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs the server's programs: DAHBA_BIN=<folder of dahbad and stratum-bridge>, or DAHBA_TEST_NETWORK=hosted"]
    async fn the_public_test_network_beside_its_server() {
        use std::process::{Child, Command, Stdio};
        /// The server's programs end with the test, however it ends
        struct Programs(Vec<Child>);
        impl Drop for Programs {
            fn drop(&mut self) {
                for program in &mut self.0 {
                    let _ = program.kill();
                    let _ = program.wait();
                }
            }
        }
        // The real one, hosted, and not one started here: `DAHBA_TEST_NETWORK=hosted`. The app then
        // finds it as anybody's does, by the name in the code's seed list and through Tor.
        let hosted = std::env::var("DAHBA_TEST_NETWORK").is_ok_and(|which| which == "hosted");
        // The server's quiet pace, in seconds. The hosted one runs with 60.
        let block_every: u64 = if hosted { 60 } else { 15 };
        const NODE_PEERS: &str = "127.0.0.1:36211";
        const NODE_WALLETS: &str = "127.0.0.1:37210";
        const MINER_PEERS: &str = "127.0.0.1:36212";
        const MINER_NODE: &str = "127.0.0.1:36210";

        let bin = PathBuf::from(std::env::var("DAHBA_BIN").unwrap_or_default());
        assert!(hosted || bin.join("dahbad").exists(), "DAHBA_BIN names the folder of dahbad and stratum-bridge");
        let dir = std::env::temp_dir().join(format!("dahba-testnet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app_dir = dir.join("app");
        std::fs::create_dir_all(&app_dir).unwrap();
        let log = |name: &str| Stdio::from(std::fs::File::create(dir.join(name)).unwrap());

        // The server. Its rewards go to a wallet of its own, as on the hosted one.
        let servers_wallet = Wallet::new(&new_phrase(12).unwrap(), NetworkType::Testnet, State::default()).unwrap();
        let mining_key = servers_wallet.mining_key();
        assert!(mining_key.starts_with("dahbaminetest1"), "{mining_key}");
        let mut programs = Programs(Vec::new());
        if !hosted {
            programs.0.push(
                Command::new(bin.join("dahbad"))
                    .args([
                        "--testnet",
                        "--netsuffix=10",
                        "--utxoindex",
                        "--archival",
                        "--nogrpc",
                        "--nodnsseed",
                        "--disable-upnp",
                        "--nologfiles",
                    ])
                    .arg(format!("--appdir={}", dir.join("server-node").display()))
                    .arg(format!("--rpclisten-borsh={NODE_WALLETS}"))
                    .arg(format!("--listen={NODE_PEERS}"))
                    .arg("--ram-scale=0.2")
                    .stdout(log("server-node.log"))
                    .stderr(log("server-node.err"))
                    .spawn()
                    .expect("dahbad starts"),
            );
            let settings = dir.join("miner.yaml");
            std::fs::write(
                &settings,
                format!(
                    "kaspad_address: \"{MINER_NODE}\"\nstratum_port: \"127.0.0.1:35555\"\nprint_stats: false\nlog_to_file: false\nhealth_check_port: \"\"\nweb_dashboard_port: \"\"\n"
                ),
            )
            .unwrap();
            programs.0.push(
                Command::new(bin.join("stratum-bridge"))
                    .arg("--config")
                    .arg(&settings)
                    .args(["--node-mode", "inprocess", "--appdir"])
                    .arg(dir.join("server-miner"))
                    .args(["--no-tor", "--mine-when-not-synced", "--internal-cpu-miner", "--internal-cpu-miner-address", &mining_key])
                    .args(["--internal-cpu-miner-threads", "1", "--internal-cpu-miner-template-poll-ms", "100"])
                    .args(["--internal-cpu-miner-block-when-needed-secs", &block_every.to_string()])
                    .args([
                        "--",
                        "--testnet",
                        "--netsuffix=10",
                        "--nodnsseed",
                        "--disable-upnp",
                        "--nologfiles",
                        "--enable-unsynced-mining",
                    ])
                    .arg(format!("--rpclisten={MINER_NODE}"))
                    .arg(format!("--listen={MINER_PEERS}"))
                    .arg(format!("--connect={NODE_PEERS}"))
                    .arg("--ram-scale=0.2")
                    .stdout(log("server-miner.log"))
                    .stderr(log("server-miner.err"))
                    .spawn()
                    .expect("stratum-bridge starts"),
            );
            let start = Instant::now();
            while std::net::TcpStream::connect(NODE_PEERS).is_err() {
                assert!(start.elapsed() < Duration::from_secs(60), "the server's node does not listen");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        // The app, as a start on the test network makes it, staying with the server's node
        if !hosted {
            std::fs::write(app_dir.join(TESTNET_PEER_FILE), NODE_PEERS).unwrap();
        }
        Settings { auto_combine: false, check_updates: false, test_network: true, mine_with: fastest() }.save(&app_dir);
        let network = network_to_run(None, &app_dir);
        assert_eq!(network, NetworkType::Testnet);
        let app = Arc::new(App::start(app_dir.clone(), network));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_phrase(12).unwrap(), String::new()).await.unwrap();
        let blocks = || async { app.overview().await.unwrap().blocks };
        let wait_for = |what: &'static str, patience: Duration| {
            let app = app.clone();
            move |enough: Box<dyn Fn(&Overview) -> bool + Send>| async move {
                let start = Instant::now();
                loop {
                    let overview = app.overview().await.unwrap();
                    if enough(&overview) {
                        return (overview, start.elapsed());
                    }
                    assert!(
                        start.elapsed() < patience,
                        "{what}: not within {patience:?}; {} blocks, {} peers",
                        overview.blocks,
                        overview.peers
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        };

        // The app's node finds the server and has its chain
        let (joined, took) =
            wait_for("the server's first blocks", Duration::from_secs(if hosted { 600 } else { 120 }))(Box::new(|overview| {
                overview.peers > 0 && overview.blocks >= 2
            }))
            .await;
        println!("joined after {took:?}: {} blocks, {} peers", joined.blocks, joined.peers);
        assert_eq!((joined.network, joined.test, joined.test_network), ("Testnet", false, Some(true)));
        assert!(joined.public_address.starts_with("dahbatest1"), "{}", joined.public_address);
        assert!(app.cache_path().ends_with(TESTNET_CACHE_FILE));

        // What is on the chain already is fetched first (on the real network: what others left
        // there). The count stands still once the app has it all.
        let fetching = Instant::now();
        loop {
            let before = blocks().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            if blocks().await <= before + 1 {
                break;
            }
            assert!(fetching.elapsed() < Duration::from_secs(600), "the chain is still being fetched");
        }
        println!("has the chain {:?} later: {} blocks", fetching.elapsed(), blocks().await);

        // Nobody uses the chain: a block at the server's quiet pace, and no more
        let before = blocks().await;
        tokio::time::sleep(Duration::from_secs(block_every * 3)).await;
        let quiet = blocks().await - before;
        println!("a quiet chain: {quiet} blocks in {} s", block_every * 3);
        assert!((2..=4).contains(&quiet), "{quiet} blocks in {} s of nobody using the chain", block_every * 3);

        // Test coins: mined in the app, as its Network page does on this network: until it is
        // stopped. (A set number of blocks is the local test network's, where nobody else makes a
        // block. Beside the server's blocks one of the app's can stand next to the newest, and the
        // count would wait for it to be the newest for nothing.) A reward can be spent 1,000
        // blocks later, as on the main network.
        const MINED: u32 = 1150;
        let mining = Instant::now();
        let done = Arc::new(AtomicU32::new(0));
        let miner = tokio::spawn({
            let (app, done) = (app.clone(), done.clone());
            async move { app.mine(0, |progress| done.store(progress.done, Ordering::SeqCst)).await }
        });
        while done.load(Ordering::SeqCst) < MINED {
            assert!(mining.elapsed() < Duration::from_secs(900), "{} blocks mined in 900 s", done.load(Ordering::SeqCst));
            if miner.is_finished() {
                panic!("the mining ended by itself: {:?}", miner.await);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        app.stop_mining();
        let found = miner.await.unwrap().unwrap();
        println!("the app mined {found} blocks in {:?}", mining.elapsed());
        assert!(found >= MINED);
        let enough = parse_amount("100").unwrap();
        let (funded, took) = wait_for("coins to spend", Duration::from_secs(60))(Box::new(move |overview| {
            overview.up_to_date && parse_amount(&overview.private_spendable).is_some_and(|held| held >= enough)
        }))
        .await;
        println!("coins to spend {took:?} after the mining: {} private, {} of it to spend", funded.private, funded.private_spendable);

        // A payment while nobody mines: the server's miner makes its block, and two behind it
        for turn in 1..=3 {
            // The chain is quiet again
            tokio::time::sleep(Duration::from_secs(6)).await;
            let before = blocks().await;
            let quote = app.quote("private".into(), None, None, "25".into()).await.unwrap();
            let id = app.send("private".into(), None, None, "25".into(), quote.fee.clone(), |_| ()).await.unwrap().to_string();
            let sent = Instant::now();
            let (_, grew) =
                wait_for("the blocks a payment is owed", Duration::from_secs(block_every - 3))(Box::new(move |overview| {
                    overview.blocks >= before + 3
                }))
                .await;
            let wanted = id.clone();
            let (landed, took) = wait_for("the payment in the activity", Duration::from_secs(30))(Box::new(move |overview| {
                overview.activity.iter().any(|row| row.id == wanted)
            }))
            .await;
            println!("payment {turn}: three blocks {grew:?} after it was sent, in the activity after {:?}", sent.elapsed().max(took));
            let row = landed.activity.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.direction, "move");
        }

        // And it goes quiet again
        tokio::time::sleep(Duration::from_secs(6)).await;
        let before = blocks().await;
        tokio::time::sleep(Duration::from_secs(block_every * 2)).await;
        let quiet = blocks().await - before;
        println!("quiet again: {quiet} blocks in {} s", block_every * 2);
        assert!((1..=3).contains(&quiet), "{quiet} blocks in {} s after the payments", block_every * 2);

        follower.abort();
        app.node.stop();
        drop(programs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pays test coins out of a wallet of the public test network, to somebody who cannot mine
    /// them (a browser extension): the wallet that gets the rewards of that network's server
    /// (the test network's server). Its seed phrase is read from a file and never shown; the
    /// wallet is opened in a folder of its own, which is gone afterwards.
    /// `DAHBA_PAY_PHRASE=<file> DAHBA_PAY_TO=dahbatest1... DAHBA_PAY_AMOUNT=5000 cargo test --release -p dahba-app -- hand_out_test_coins --ignored --nocapture`
    /// Without an address it pays nothing and says what the wallet holds and what it paid last.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a tool"]
    async fn hand_out_test_coins() {
        /// The folder holds the wallet without a password: it goes however this ends
        struct Folder(PathBuf);
        impl Drop for Folder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let phrase = std::env::var("DAHBA_PAY_PHRASE").expect("DAHBA_PAY_PHRASE names the file with the seed phrase");
        let phrase = std::fs::read_to_string(phrase).expect("the file with the seed phrase").trim().to_owned();
        let to = std::env::var("DAHBA_PAY_TO").ok();
        assert!(to.as_ref().is_none_or(|to| to.starts_with("dahbatest1")), "not an address of the test network: {to:?}");

        let dir = Folder(std::env::temp_dir().join(format!("dahba-hand-out-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        Settings { auto_combine: false, check_updates: false, test_network: true, mine_with: fastest() }.save(&dir.0);
        let network = network_to_run(None, &dir.0);
        assert_eq!(network, NetworkType::Testnet);
        let app = Arc::new(App::start(dir.0.clone(), network));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(phrase, String::new()).await.unwrap();

        // The node has the chain when its count stands still, and the wallet has read it to there
        let start = Instant::now();
        let mut last = 0;
        let held = loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let overview = app.overview().await.unwrap();
            let read = overview.peers > 0 && overview.blocks > 2 && overview.blocks <= last + 1 && overview.up_to_date;
            last = overview.blocks;
            if read {
                break overview;
            }
            assert!(
                start.elapsed() < Duration::from_secs(900),
                "the chain is not read: {} blocks, {} peers",
                overview.blocks,
                overview.peers
            );
        };
        println!(
            "{} blocks read in {:?}: {} private, {} of it to spend",
            held.blocks,
            start.elapsed(),
            held.private,
            held.private_spendable
        );
        // Everything but the rewards, whatever kind the wallet takes it for
        let payments = || async {
            use dahba_wallet::Kind;
            let kinds = Kind::ALL.into_iter().filter(|kind| !matches!(kind, Kind::Mined)).map(|kind| kind.name().to_owned()).collect();
            app.transactions(kinds, 50).await.unwrap().rows
        };
        for row in payments().await.iter().take(10) {
            println!("  {} {} {} ({})", row.kind, row.amount, row.id, row.direction);
        }
        let Some(to) = to else {
            follower.abort();
            app.node.stop();
            return;
        };

        let amount = std::env::var("DAHBA_PAY_AMOUNT").expect("DAHBA_PAY_AMOUNT is how many coins");
        let quote = app.quote("private".into(), Some(to.clone()), None, amount.clone()).await.unwrap();
        let id = app.send("private".into(), Some(to.clone()), None, amount.clone(), quote.fee.clone(), |_| ()).await.unwrap().to_string();
        println!("sent {amount} to {to}, fee {}: {id}", quote.fee);
        let sent = Instant::now();
        loop {
            if let Some(row) = payments().await.iter().find(|row| row.id == id) {
                println!("in a block, and in the wallet's history as \"{}\" after {:?}", row.kind, sent.elapsed());
                break;
            }
            assert!(sent.elapsed() < Duration::from_secs(180), "the payment is in no block yet");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let after = app.overview().await.unwrap();
        println!("left: {} private, {} of it to spend", after.private, after.private_spendable);

        follower.abort();
        app.node.stop();
    }
}
