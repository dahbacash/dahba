//! The Dahba desktop app: a node and a wallet in one window.
//!
//! The node runs inside this process and the wallet talks to it directly, so nothing listens for
//! RPC connections. Until the main network launches the app runs its own local test network.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(desktop)]
mod screens;
mod server;

use dahba_wallet::{Destination, Line, MAX_SPENDS, OneTimeKey, Pace, Plan, Source, State, Vault, Wallet, format_amount, new_phrase, parse_amount};
use kaspa_consensus_core::tx::TransactionId;
use kaspa_consensus_core::{header::Header, network::NetworkType};
use kaspa_core::{core::Core, info, signals::Shutdown, warn};
use kaspa_notify::{
    connection::ChannelType,
    scope::{NewBlockTemplateScope, Scope, VirtualDaaScoreChangedScope},
};
use kaspa_rpc_core::{api::rpc::RpcApi, notify::connection::ChannelConnection};
use kaspa_rpc_service::service::RpcCoreService;
use kaspa_utils::fd_budget;
use kaspad_lib::{args::Args, daemon::create_core};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
/// The screen is told about changes with this event and then asks for the overview again
const CHANGED: &str = "wallet-changed";
const MINING_PROGRESS: &str = "mining-progress";
/// Told once a second while mining: how fast this app hashes and what the network is doing
const MINING_STATS: &str = "mining-stats";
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
/// How often an app that stays open asks whether there is a newer version
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The app's own settings, beside the wallet file
const SETTINGS_FILE: &str = "settings.json";
/// An open wallet's key on its way to the next run of the app, when a switch of networks starts
/// the app again: sealed under a key made for that once, which travels in `HANDOFF_VARIABLE` and
/// never in a file. The next run takes the file away at its start, whatever it holds.
const HANDOFF_FILE: &str = "handoff";
/// The one-time key `HANDOFF_FILE` is sealed under, among the variables of the run that is handed the wallet
const HANDOFF_VARIABLE: &str = "DAHBA_HANDOFF";
/// A handing-over is taken within this long. The next run starts within a second or two.
const HANDOFF_GOOD_FOR: Duration = Duration::from_secs(60);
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
/// While it mines on its own node, the app asks the network's always-on node this often whether it
/// knows the block that was this app's newest at the asking before. A block is at every node of the
/// network a second or two after it was found.
const SERVER_ASKED_OF_OUR_BLOCKS_EVERY: Duration = Duration::from_secs(5);
/// Fetching the chain is two passes: the headers of all blocks, then the blocks. The window shows
/// one figure for both, and this is the part of it the headers get: about the part of the time they take.
const HEADERS_SHARE: f32 = 0.15;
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
        let workers = Mutex::new(Some(core.start()));
        Self { core, workers, rpc, joins }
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

/// Tries nonces on half of the processor's cores until one makes the header's hash low enough for
/// its difficulty, or until `stop` is set: the work on a block is given up when it is no longer
/// worth finishing (a newer block came, or mining was stopped). `None` then. Every hash tried is
/// added to `hashes`.
fn find_nonce(header: &Header, stop: &AtomicBool, hashes: &AtomicU64) -> Option<u64> {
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
struct Session {
    wallet: Wallet,
    vault: Vault,
    /// Whether opening the wallet takes a password. One without a password cannot be locked.
    has_password: bool,
    /// When what the wallet read from the chain was last saved
    saved: Instant,
    /// Why the wallet could not read the chain last time, if it could not
    trouble: Option<String>,
    /// The blue score of the node's newest block when the wallet last read all there was for it
    read_to: Option<u64>,
    /// How far behind the newest block the wallet reads, as the chain moves or stands still
    pace: Pace,
}

impl Session {
    /// `behind` is how many blocks the wallet stays behind the newest one while blocks arrive
    fn new(mut wallet: Wallet, vault: Vault, has_password: bool, behind: u64) -> Self {
        wallet.stay_behind(behind);
        let pace = Pace::new(behind, CHAIN_IS_STILL_AFTER);
        Self { wallet, vault, has_password, saved: Instant::now(), trouble: None, read_to: None, pace }
    }
}

/// Writes a file so that it is either the old one or the new one, never half of each
/// Puts an open wallet's key down for the app's next run, sealed, in a file only this user reads.
/// Returns the key it is sealed under, which goes to the next run another way.
fn put_handoff(dir: &Path, vault: &Vault) -> std::io::Result<OneTimeKey> {
    use std::io::Write;
    let (sealed, once) = vault.hand_on();
    let path = dir.join(HANDOFF_FILE);
    let _ = std::fs::remove_file(&path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(&sealed)?;
    Ok(once)
}

/// What the run before handed on, if it did so a moment ago and `once` is the key it went with.
/// The file is gone after this look, whatever it held and whether or not it was taken.
fn take_handoff(dir: &Path, once: Option<String>) -> Option<(Vec<u8>, OneTimeKey)> {
    let path = dir.join(HANDOFF_FILE);
    let age = std::fs::metadata(&path).and_then(|file| file.modified()).ok().and_then(|at| at.elapsed().ok());
    let sealed = std::fs::read(&path).ok();
    let _ = std::fs::remove_file(&path);
    let once = OneTimeKey::from_text(&once?)?;
    Some((sealed.filter(|_| age.is_some_and(|age| age < HANDOFF_GOOD_FOR))?, once))
}

/// Starts the app again as `AppHandle::restart` does, with the key of a handing-over among the
/// next run's variables: in no file and on no command line. Says whether the next run was started.
fn start_again_with(handle: &AppHandle, once: &OneTimeKey) -> bool {
    use std::process::{Command, Stdio};
    let env = handle.env();
    let Ok(binary) = tauri::process::current_binary(&env) else { return false };
    let arguments = env.args_os.iter().skip(1);
    let once = once.to_text();
    // On a Mac an app in its bundle is started through LaunchServices, as the usual restart does
    // it: the new run is then launchd's and not this one's child. It gets the variables `open` has.
    #[cfg(target_os = "macos")]
    if let Some(bundle) = binary.parent().filter(|at| at.ends_with("Contents/MacOS")).and_then(|at| at.parent()?.parent()) {
        return Command::new("/usr/bin/open")
            .args(["-n", "-g"])
            .arg(bundle)
            .arg("--args")
            .args(arguments)
            .env(HANDOFF_VARIABLE, once.as_str())
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|opened| opened.status.success());
    }
    Command::new(binary).args(arguments).env(HANDOFF_VARIABLE, once.as_str()).stdin(Stdio::null()).spawn().is_ok()
}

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
    /// How many separate pieces the spendable private balance is in (every mined block is one)
    private_pieces: usize,
    /// How many pieces one payment can use
    pieces_per_payment: usize,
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
}

fn total_of(plans: &[Plan]) -> (u64, u64) {
    plans.iter().fold((0u64, 0u64), |(fee, amount), plan| (fee.saturating_add(plan.fee), amount.saturating_add(plan.amount)))
}

#[derive(Serialize, Deserialize)]
struct Settings {
    auto_combine: bool,
    /// Whether the app asks by itself if there is a newer version. A file written before this
    /// setting existed does not have it, and it is on then
    #[serde(default = "on")]
    check_updates: bool,
    /// Whether the app runs the public test network and not the main one. A file written before
    /// this setting existed does not have it, and it is the main network then
    #[serde(default)]
    test_network: bool,
}

fn on() -> bool {
    true
}

impl Settings {
    fn load(dir: &Path) -> Self {
        let saved = std::fs::read(dir.join(SETTINGS_FILE)).ok().and_then(|file| serde_json::from_slice(&file).ok());
        saved.unwrap_or(Self { auto_combine: true, check_updates: true, test_network: false })
    }

    fn save(&self, dir: &Path) {
        if let Ok(file) = serde_json::to_vec(self) {
            let _ = write_whole(&dir.join(SETTINGS_FILE), &file);
        }
    }
}

#[derive(Clone, Serialize)]
struct SendProgress {
    done: usize,
    total: usize,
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
}

/// What the screens are told about newer versions of the app
#[derive(Clone, Serialize)]
struct UpdateStatus {
    /// The newer version that can be installed, when one was found
    available: Option<String>,
    /// Whether newer screens for this version can be taken: fetched in seconds and shown without
    /// a restart. Never together with `available`, whose program brings its own screens.
    small: bool,
    /// Whether the app asks by itself if there is one
    automatic: bool,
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
}

impl Fetching {
    /// `length` is how many blocks there are to fetch, going by a node that has the chain. Without
    /// one to ask, the headers this node has stand in for it once blocks arrive (the headers are
    /// whole by then).
    fn measure(&mut self, now: Instant, headers: u64, blocks: u64, length: Option<u64>) -> (Option<f32>, Option<u32>) {
        let length = match length {
            Some(length) => length.max(headers),
            None if blocks > 1 => headers,
            None => return (None, None),
        };
        if length == 0 {
            return (None, None);
        }
        self.seen.push_back((now, headers, blocks));
        while self.seen.len() > 2 && self.seen.front().is_some_and(|first| now.duration_since(first.0) > FETCHING_SPEED_OVER) {
            self.seen.pop_front();
        }
        let part = |count: u64| count.min(length) as f32 / length as f32;
        let fetched = HEADERS_SHARE * part(headers) + (1.0 - HEADERS_SHARE) * part(blocks);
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
    /// The processor's name, or empty when the system does not say
    processor: &'static str,
    /// How many of the processor's threads mine, and how many it has
    threads: usize,
    of_threads: usize,
    algorithm: &'static str,
    /// As in `MiningStats`, which brings newer ones while mining
    network_hashrate: Option<u64>,
    difficulty: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
struct MiningStats {
    /// Hashes a second this app tried over the last second
    hashrate: f64,
    /// Hashes a second of all miners together, going by the newest blocks. Not known on a chain too short to tell.
    network_hashrate: Option<u64>,
    difficulty: Option<f64>,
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
    /// Set to stop the mining that is going on, and what wakes it up to see that
    stop_mining: Arc<AtomicBool>,
    stopped_mining: Notify,
    /// How many times the work on a block was given up because a newer block had come
    gave_up_for_newer: AtomicU64,
    /// The network's always-on node, which the app mines through while its own node fetches the
    /// chain. None on a network that is this app's own.
    server_address: Option<server::Address>,
    /// The connection to it, made when it is first needed and dropped when the mining ends
    server: Arc<AsyncMutex<Option<Arc<server::Server>>>>,
    /// When it last could not be reached or would not serve
    server_failed: Mutex<Option<Instant>>,
    /// Set while the network's node, itself with the network, does not know a block that was this
    /// app's newest seconds ago: this app's node has gone on apart from the others
    apart: Arc<AtomicBool>,
    /// Whether that is being asked just now
    asking_of_our_blocks: Arc<AtomicBool>,
    /// How many hashes the mining has tried since the app started
    hashes: Arc<AtomicU64>,
    /// Whether the wallet combines the pieces of its private balance by itself (a setting, on at first)
    auto_combine: AtomicBool,
    /// Whether a proof for a background combining is being made
    combining: AtomicBool,
    /// The last background combining that was sent, and when: the next one waits for it to land
    last_combine: Mutex<Option<(Plan, Instant)>>,
    /// Set once the wallet file is known to need a password, so that opening it without one is tried only once
    asks_password: AtomicBool,
    /// Told when a wallet was just opened, so that it is brought up to date at once
    opened: Notify,
    /// The open wallet the run before handed to this one at a switch of networks, until the window
    /// first asks whether there is a wallet: it is open then, without the password
    handed: Mutex<Option<(Vec<u8>, OneTimeKey)>>,
    /// The key of the handing-over this run made for the next one, from the press on the switch
    /// until the app ends
    handing: Mutex<Option<OneTimeKey>>,
    /// Whether the app asks by itself if there is a newer version (a setting, on at first)
    check_updates: AtomicBool,
    /// Whether the app runs the public test network the next time it starts (a setting, off at
    /// first). `network` is what it runs now.
    test_network: AtomicBool,
    /// The newer version that was found, if any
    update: Mutex<Option<String>>,
    /// Whether a newer version is being fetched and installed
    updating: AtomicBool,
}

impl App {
    fn start(dir: PathBuf, network: NetworkType) -> Self {
        let node = Node::start(&dir, network);
        Self::with_node(dir, network, node)
    }

    fn with_node(dir: PathBuf, network: NetworkType, node: Node) -> Self {
        Self {
            network,
            behind: if matches!(network, NetworkType::Mainnet | NetworkType::Testnet) { MAIN_NETWORK_STAYS_BEHIND } else { 0 },
            session: AsyncMutex::new(None),
            mining: AtomicBool::new(false),
            stop_mining: Arc::new(AtomicBool::new(false)),
            stopped_mining: Notify::new(),
            gave_up_for_newer: AtomicU64::new(0),
            // Only a node that finds the main network by itself: one that is given a node to stay
            // with has a chain of its own to build on
            // Each public network has an always-on node of its own to ask. A miner's blocks reach
            // it through Tor one at a time, about six a second (December 5, 2026, on the test
            // network: nine a second were made, and the server was a minute behind), so the app
            // has to be able to ask whether they got there.
            server_address: match network {
                NetworkType::Mainnet if node.joins => Some(server::MAIN_NETWORK),
                NetworkType::Testnet if node.joins => Some(server::TEST_NETWORK),
                _ => None,
            },
            server: Arc::new(AsyncMutex::new(None)),
            server_failed: Mutex::new(None),
            apart: Arc::new(AtomicBool::new(false)),
            asking_of_our_blocks: Arc::new(AtomicBool::new(false)),
            hashes: Arc::new(AtomicU64::new(0)),
            auto_combine: AtomicBool::new(Settings::load(&dir).auto_combine),
            combining: AtomicBool::new(false),
            last_combine: Mutex::new(None),
            asks_password: AtomicBool::new(false),
            opened: Notify::new(),
            handed: Mutex::new(take_handoff(&dir, std::env::var(HANDOFF_VARIABLE).ok())),
            handing: Mutex::new(None),
            check_updates: AtomicBool::new(Settings::load(&dir).check_updates),
            test_network: AtomicBool::new(Settings::load(&dir).test_network),
            update: Mutex::new(None),
            updating: AtomicBool::new(false),
            node,
            dir,
        }
    }

    async fn open(&self, wallet: Wallet, vault: Vault, has_password: bool) {
        *self.session.lock().await = Some(Session::new(wallet, vault, has_password, self.behind));
        self.opened.notify_one();
    }

    fn wallet_path(&self) -> PathBuf {
        self.dir.join(WALLET_FILE)
    }

    fn cache_path(&self) -> PathBuf {
        self.dir.join(match self.network {
            NetworkType::Simnet => TEST_CACHE_FILE,
            NetworkType::Testnet => TESTNET_CACHE_FILE,
            _ => CACHE_FILE,
        })
    }

    fn save_cache(&self, session: &Session) {
        if let Ok(bytes) = bincode::serialize(&session.wallet.state) {
            let _ = write_whole(&self.cache_path(), &session.vault.seal(&bytes));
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
        let has_wallet = self.wallet_path().exists();
        let mut session = self.session.lock().await;
        // The run before had the wallet open and started the app again on the other network: it
        // is open here too. With halves that do not fit, it asks for its password as ever.
        if let Some((sealed, once)) = self.handed.lock().unwrap().take()
            && session.is_none()
            && let Ok((wallet, vault)) = self.read_wallet_handed(&sealed, &once)
        {
            self.asks_password.store(true, Ordering::SeqCst);
            *session = Some(Session::new(wallet, vault, true, self.behind));
            self.opened.notify_one();
        }
        // A wallet without a password opens by itself. Whether it has one is found by trying.
        if session.is_none() && has_wallet && !self.asks_password.load(Ordering::SeqCst) {
            match self.read_wallet("") {
                Ok((wallet, vault)) => {
                    *session = Some(Session::new(wallet, vault, false, self.behind));
                    self.opened.notify_one();
                }
                Err(_) => self.asks_password.store(true, Ordering::SeqCst),
            }
        }
        Status {
            has_wallet,
            unlocked: session.is_some(),
            has_password: session.as_ref().map_or(has_wallet, |session| session.has_password),
        }
    }

    /// Creates the wallet file from a seed phrase (new or being restored) and unlocks it.
    /// The password may be left empty: the wallet then opens by itself on this computer.
    async fn create_wallet(&self, phrase: String, password: String) -> CommandResult<()> {
        if self.wallet_path().exists() {
            return Err("This computer already has a wallet.".into());
        }
        if !password.is_empty() && password.chars().count() < 8 {
            return Err("Use a password of at least 8 characters, or none.".into());
        }
        let wallet = Wallet::new(&phrase, self.network, State::default()).map_err(text)?;
        let vault = Vault::create(&password);
        let file = serde_json::to_vec(&WalletFile { phrase }).map_err(text)?;
        write_whole(&self.wallet_path(), &vault.seal(&file)).map_err(text)?;
        for cache in [CACHE_FILE, TEST_CACHE_FILE] {
            let _ = std::fs::remove_file(self.dir.join(cache));
        }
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
    fn read_wallet(&self, password: &str) -> CommandResult<(Wallet, Vault)> {
        let (vault, phrase) = self.read_phrase(password)?;
        let wallet = Wallet::new(&phrase, self.network, self.load_cache(&vault)).map_err(text)?;
        Ok((wallet, vault))
    }

    /// The wallet in the wallet file, opened with what the run before handed on in place of the password
    fn read_wallet_handed(&self, sealed: &[u8], once: &OneTimeKey) -> CommandResult<(Wallet, Vault)> {
        let file = std::fs::read(self.wallet_path()).map_err(text)?;
        let (vault, contents) = Vault::handed_on(sealed, once, &file).map_err(text)?;
        let WalletFile { phrase } = serde_json::from_slice(&contents).map_err(text)?;
        let wallet = Wallet::new(&phrase, self.network, self.load_cache(&vault)).map_err(text)?;
        Ok((wallet, vault))
    }

    /// Before the app starts again on the other network: a wallet that is open with its password
    /// is handed to the next run, so that the switch does not ask for the password. One that is
    /// locked stays locked, and one without a password opens by itself anyway.
    async fn hand_on(&self) {
        let session = self.session.lock().await;
        if let Some(session) = session.as_ref().filter(|session| session.has_password)
            && let Ok(once) = put_handoff(&self.dir, &session.vault)
        {
            *self.handing.lock().unwrap() = Some(once);
        }
    }

    async fn unlock(&self, password: String) -> CommandResult<()> {
        let (wallet, vault) = self.read_wallet(&password)?;
        self.open(wallet, vault, !password.is_empty()).await;
        Ok(())
    }

    /// Locks the wallet. One without a password has nothing to lock it with, so it stays open.
    async fn lock(&self) {
        let mut session = self.session.lock().await;
        if session.as_ref().is_some_and(|session| session.has_password)
            && let Some(session) = session.take()
        {
            self.save_cache(&session);
        }
    }

    async fn overview(&self) -> CommandResult<Overview> {
        let info = self.node.rpc.get_block_dag_info().await.map_err(text)?;
        let peers = self.node.rpc.get_connected_peer_info().await.map(|peers| peers.peer_info.len()).unwrap_or(0);
        let newest = self.node.rpc.get_sink_blue_score().await.map_err(text)?;
        // A node that joins the others first fetches the chain from them. Until it has it, the
        // wallet has read what is here and not what is there: its figures are not yet the wallet's.
        let fetching = self.node.joins && !self.has_the_chain().await;
        let session = self.session.lock().await;
        let session = session.as_ref().ok_or(LOCKED)?;
        let wallet = &session.wallet;
        let balance = wallet.balance();
        // The wallet is up to date when it has read the node's newest block. Where it stays behind
        // on purpose, it is while it has lately read all there was for it to read.
        let up_to_date = match self.behind {
            0 => wallet.state.cursor == Some(info.sink),
            _ => session.read_to.is_some_and(|read_to| newest.saturating_sub(read_to) <= BEHIND_AFTER),
        };
        Ok(Overview {
            total: format_amount(balance.public.saturating_add(balance.private)),
            public: format_amount(balance.public),
            public_spendable: format_amount(balance.public_spendable),
            private: format_amount(balance.private),
            private_spendable: format_amount(balance.private_spendable),
            private_pieces: wallet.private_pieces(),
            pieces_per_payment: MAX_SPENDS,
            auto_combine: self.auto_combine.load(Ordering::Relaxed),
            combining: self.combining.load(Ordering::Relaxed),
            public_address: wallet.public_address().to_string(),
            private_address: wallet.private_address(),
            activity: wallet.state.recent_payments(RECENT_PAYMENTS).into_iter().map(ActivityRow::from).collect(),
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

    /// Works out a payment, as one transaction or as several. No address means the wallet's own other balance.
    async fn plan(&self, wallet: &Wallet, from: &str, to: Option<&str>, amount: &str) -> CommandResult<Vec<Plan>> {
        let source = match from {
            "public" => Source::Public,
            "private" => Source::Private,
            _ => return Err("Choose which balance to pay from.".into()),
        };
        let destination = match to {
            Some(address) => wallet.parse_destination(address).map_err(text)?,
            None => wallet.own_destination(source),
        };
        let amount = parse_amount(amount).ok_or("Enter an amount, with at most 8 decimals.")?;
        let feerate = self.node.rpc.get_fee_estimate().await.map_err(text)?.priority_bucket.feerate;
        wallet.plan_all(source, destination, amount, feerate).map_err(text)
    }

    /// What a payment would cost, without sending it
    async fn quote(&self, from: String, to: Option<String>, amount: String) -> CommandResult<Quote> {
        let session = self.session.lock().await;
        let wallet = &session.as_ref().ok_or(LOCKED)?.wallet;
        let plans = self.plan(wallet, &from, to.as_deref(), &amount).await?;
        let (fee, amount) = total_of(&plans);
        Ok(Quote {
            transactions: plans.len(),
            fee: format_amount(fee),
            total: format_amount(amount.saturating_add(fee)),
            to_private: plans.iter().any(|plan| matches!(plan.destination, Destination::Private(_))),
        })
    }

    /// Builds one transaction of a payment and hands it to the node. The wallet is held only to
    /// prepare it: the proof, which takes a third of a second for every piece of private funds
    /// spent, is made while the wallet goes on following the chain. `threads` limits the processor
    /// cores the proof uses; `None` is all of them.
    async fn send_plan(&self, plan: &Plan, threads: Option<usize>) -> CommandResult<TransactionId> {
        let unsealed = {
            let mut session = self.session.lock().await;
            let wallet = &mut session.as_mut().ok_or(LOCKED)?.wallet;
            let unsealed = wallet.prepare(plan).map_err(text)?;
            wallet.reserve(plan);
            unsealed
        };
        let sent = match tokio::task::spawn_blocking(move || unsealed.seal(threads)).await {
            Ok(Ok(transaction)) => self.node.rpc.submit_transaction((&transaction).into(), false).await.map_err(text),
            Ok(Err(err)) => Err(text(err)),
            Err(err) => Err(text(err)),
        };
        if sent.is_err()
            && let Some(session) = self.session.lock().await.as_mut()
        {
            session.wallet.release(plan);
        }
        sent
    }

    /// Sends a payment and returns the id of its first transaction. `fee` is the fee the screen
    /// showed: the payment is not sent if it would now cost more. A payment out of many pieces of
    /// private funds goes as several transactions, and `progress` is told after each.
    async fn send(
        &self,
        from: String,
        to: Option<String>,
        amount: String,
        fee: String,
        progress: impl Fn(SendProgress),
    ) -> CommandResult<String> {
        let plans = {
            let session = self.session.lock().await;
            self.plan(&session.as_ref().ok_or(LOCKED)?.wallet, &from, to.as_deref(), &amount).await?
        };
        if parse_amount(&fee).is_none_or(|shown| total_of(&plans).0 > shown) {
            return Err("The network fee went up. Check the new fee and send again.".into());
        }
        let mut first = None;
        for (done, plan) in plans.iter().enumerate() {
            let id = self.send_plan(plan, None).await.map_err(|err| match done {
                0 => err,
                done => format!("{done} of {} transactions were sent, then: {err}", plans.len()),
            })?;
            first.get_or_insert(id);
            progress(SendProgress { done: done.saturating_add(1), total: plans.len() });
        }
        Ok(first.map(|id| id.to_string()).unwrap_or_default())
    }

    /// Turns the smallest pieces of the private balance into one, as many as one transaction can
    /// spend. Every mined block is a piece. Takes a few seconds of full processor use to prove.
    async fn combine(&self) -> CommandResult<Combined> {
        let plan = self.plan_combine().await?;
        let id = self.send_plan(&plan, None).await?;
        Ok(Combined { id: id.to_string(), amount: format_amount(plan.amount), fee: format_amount(plan.fee) })
    }

    async fn plan_combine(&self) -> CommandResult<Plan> {
        let feerate = self.node.rpc.get_fee_estimate().await.map_err(text)?.priority_bucket.feerate;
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
        }
        .save(&self.dir);
    }

    /// Which network the app runs the next time it starts. Whoever asked starts it again.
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
        UpdateStatus {
            available: self.update.lock().unwrap().clone(),
            small: false,
            automatic: self.check_updates.load(Ordering::Relaxed),
        }
    }

    /// Remembers which newer version there is, or that there is none. Returns whether that is news.
    fn found_update(&self, version: Option<String>) -> bool {
        let mut known = self.update.lock().unwrap();
        let news = *known != version;
        *known = version;
        news
    }

    /// One step of combining in the background: if the wallet's private funds are in more pieces
    /// than one payment can use, turns the smallest of them into one. It does nothing while mining,
    /// and nothing until its last transaction is on the chain, so it never works on what is already
    /// on its way. Returns whether a transaction was sent.
    async fn combine_step(&self) -> bool {
        if !self.auto_combine.load(Ordering::Relaxed) || self.mining.load(Ordering::Relaxed) {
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
        let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get() / 4).max(1);
        self.combining.store(true, Ordering::Relaxed);
        let sent = self.send_plan(&plan, Some(threads)).await;
        self.combining.store(false, Ordering::Relaxed);
        if let Err(err) = &sent {
            warn!("Combining in the background did not go through: {err}");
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

    /// The key a separate miner is given to pay this wallet at a new address with every block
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
            processor: processor_name(),
            threads: mining_threads(),
            of_threads: processor_threads(),
            algorithm: "DahbaHeavyHash",
            network_hashrate,
            difficulty,
        }
    }

    /// As `mine`, and `stats` is told once a second how fast the app hashes and what the network is doing
    async fn mine_telling(&self, blocks: u32, progress: impl Fn(MiningProgress), stats: impl Fn(MiningStats)) -> CommandResult<u32> {
        if self.mining.swap(true, Ordering::SeqCst) {
            return Err("Already mining.".into());
        }
        self.stop_mining.store(false, Ordering::SeqCst);
        // A computer left to mine is one nobody touches, and such a computer goes to sleep
        let awake = StaysAwake::new();
        let mut found = 0;
        let result = {
            let work = self.mine_blocks(blocks.min(5000), &mut found, progress);
            tokio::pin!(work);
            let mut second = tokio::time::interval(Duration::from_secs(1));
            second.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick is at once: there is nothing to tell yet
            second.tick().await;
            let mut last = (Instant::now(), self.hashes.load(Ordering::Relaxed));
            let (mut network_hashrate, mut difficulty, mut told) = (None, None, 0u32);
            loop {
                tokio::select! {
                    result = &mut work => break result,
                    _ = second.tick() => {
                        let now = (Instant::now(), self.hashes.load(Ordering::Relaxed));
                        let hashrate = now.1.wrapping_sub(last.1) as f64 / now.0.duration_since(last.0).as_secs_f64().max(0.001);
                        last = now;
                        if told % NETWORK_RATE_EVERY == 0 {
                            (network_hashrate, difficulty) = self.network_work().await;
                        }
                        told += 1;
                        stats(MiningStats { hashrate, network_hashrate, difficulty });
                    }
                }
            }
        };
        drop(awake);
        *self.server.lock().await = None;
        self.mining.store(false, Ordering::SeqCst);
        result.map(|()| found)
    }

    /// How fast all miners together hash, going by the newest blocks, and the difficulty of the next block
    async fn network_work(&self) -> (Option<u64>, Option<f64>) {
        let rpc = &self.node.rpc;
        let rate = rpc.estimate_network_hashes_per_second(NETWORK_RATE_WINDOW, None).await.ok();
        (rate, rpc.get_block_dag_info().await.ok().map(|info| info.difficulty))
    }

    /// Stops the mining that is going on, if any. The work on its current block is given up.
    fn stop_mining(&self) {
        self.stop_mining.store(true, Ordering::SeqCst);
        self.stopped_mining.notify_one();
    }

    async fn mine_blocks(&self, blocks: u32, found: &mut u32, progress: impl Fn(MiningProgress)) -> CommandResult<()> {
        // Every block names a new private address of the wallet
        let rewards = self.session.lock().await.as_ref().ok_or(LOCKED)?.wallet.reward_addresses();
        let rpc = &self.node.rpc;
        // The node says when there is a newer block to build on. Work on an older one is then given
        // up: among other miners it would mostly end as a block beside theirs.
        let (sender, news) = async_channel::unbounded();
        let listener = rpc.register_new_listener(ChannelConnection::new("dahba-app-miner", sender, ChannelType::Closable));
        let told = rpc.start_notify(listener, Scope::NewBlockTemplate(NewBlockTemplateScope {})).await.is_ok();
        let result = self.mine_with_news(blocks, found, &rewards, told.then_some(&news), progress).await;
        let _ = rpc.unregister_listener(listener).await;
        result
    }

    async fn mine_with_news(
        &self,
        blocks: u32,
        found: &mut u32,
        rewards: &dahba_wallet::RewardAddresses,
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
        // This app's newest block when the network's node was last asked of this app's blocks
        let (mut asked, mut newest_then) = (Instant::now(), None);
        self.apart.store(false, Ordering::SeqCst);
        // When this app's node last took a block of this app's
        let mut found_at: Option<Instant> = None;
        while (blocks == 0 || *found < blocks) && !stopped() {
            // No faster than twice what the whole network is meant to make
            let rest = found_at.map_or(Duration::ZERO, |at| OWN_BLOCKS_APART.saturating_sub(at.elapsed()));
            if self.network != NetworkType::Simnet && !rest.is_zero() {
                tokio::select! {
                    _ = tokio::time::sleep(rest) => {}
                    _ = self.stopped_mining.notified() => continue,
                }
            }
            // Miners that hear of each other's blocks too late go on each on a chain of its own,
            // and only one of those chains stays. So the app keeps asking the network's node
            // whether its blocks got there, and while they did not it mines through that node.
            if self.server_address.is_some() && asked.elapsed() >= SERVER_ASKED_OF_OUR_BLOCKS_EVERY {
                asked = Instant::now();
                let here = rpc.get_sink().await.ok().map(|sink| sink.sink);
                if let Some(block) = std::mem::replace(&mut newest_then, here) {
                    self.ask_server_of_our_block(block);
                }
            }
            let apart = self.apart.load(Ordering::SeqCst);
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
            let template = if !self.node.joins || (!apart && self.has_the_chain().await) {
                Some(rpc.get_block_template(rewards.next(), vec![]).await.map_err(text)?).filter(|template| {
                    !self.node.joins
                        || (template.is_synced
                            && newest.is_none_or(|newest| template.block.header.daa_score + OWN_NODE_MAY_BE_BEHIND >= newest))
                })
            } else {
                None
            };
            let Some(template) = template else {
                let mined = self.mine_through_server(rewards, found, &mut newest).await;
                if fetching.is_none() || said.elapsed() >= Duration::from_secs(1) {
                    let (fetched, left) = match rpc.get_block_dag_info().await {
                        // Apart from the others there is no telling how far it is
                        Ok(_) if apart => (None, None),
                        Ok(here) => {
                            // A node counts from the oldest block it keeps, which is not the first of
                            // the chain once old blocks are left out; the chain is measured from there
                            let oldest = here.virtual_daa_score.saturating_sub(here.block_count);
                            let length = newest.map(|newest: u64| newest.saturating_sub(oldest));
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
            let mut block = template.block;
            // The node needs a moment to put a block it was just given under the next one. A block
            // built before that would only stand beside the last.
            let mut waited = 0;
            while last_parents.as_ref() == Some(&block.header.parents_by_level) && waited < 500 {
                tokio::time::sleep(Duration::from_millis(1)).await;
                waited += 1;
                block = rpc.get_block_template(rewards.next(), vec![]).await.map_err(text)?.block;
            }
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
                let Some(nonce) = nonce else { continue };
                header.nonce = nonce;
                header.finalize();
                block.header.nonce = nonce;
            }
            let parents = block.header.parents_by_level.clone();
            if !rpc.submit_block(block, false).await.map_err(text)?.report.is_success() {
                // Among other miners a block can come too late to be taken; alone it cannot
                if blocks == 0 {
                    continue;
                }
                return Err("The node turned the mined block down.".into());
            }
            last_parents = Some(parents);
            found_at = Some(Instant::now());
            *found += 1;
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
        if held.is_none() {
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

    /// Asks the network's always-on node, beside the mining, whether it knows `block`, which was this
    /// app's newest some seconds ago. If that node is with the network and has never seen the block,
    /// this app's node is apart from the others. Where the node cannot be reached, or is behind
    /// itself, there is nothing to go by and this app's node is trusted.
    fn ask_server_of_our_block(&self, block: kaspa_rpc_core::RpcHash) {
        let Some(address) = self.server_address.clone() else { return };
        if self.asking_of_our_blocks.swap(true, Ordering::SeqCst) {
            return;
        }
        let (held, apart, asking, network) =
            (self.server.clone(), self.apart.clone(), self.asking_of_our_blocks.clone(), self.network);
        tokio::spawn(async move {
            let server = {
                let mut held = held.lock().await;
                if held.is_none() {
                    *held = server::Server::connect(&address, network).await.ok().map(Arc::new);
                }
                held.clone()
            };
            let answer = match &server {
                Some(server) => {
                    let rpc = server.rpc();
                    tokio::time::timeout(SERVER_ANSWERS_WITHIN, async {
                        tokio::join!(rpc.get_block(block, false), rpc.get_sync_status())
                    })
                    .await
                    .ok()
                }
                None => None,
            };
            let is_apart = matches!(answer, Some((Err(_), Ok(true))));
            if is_apart != apart.swap(is_apart, Ordering::SeqCst) {
                if is_apart {
                    warn!("The network's node does not know this node's blocks: mining through it until it does");
                } else {
                    info!("The network's node knows this node's blocks again");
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
    async fn mine_through_server(&self, rewards: &dahba_wallet::RewardAddresses, found: &mut u32, newest: &mut Option<u64>) -> bool {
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
            Ok(Ok(answer)) if answer.report.is_success() => *found += 1,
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
    async fn has_the_chain(&self) -> bool {
        let rpc = &self.node.rpc;
        let Ok(peers) = rpc.get_connected_peer_info().await else { return false };
        if peers.peer_info.is_empty() || peers.peer_info.iter().any(|peer| peer.is_ibd_peer) {
            return false;
        }
        rpc.get_block_count().await.is_ok_and(|chain| chain.header_count <= chain.block_count + HEADERS_AHEAD_AT_MOST)
    }

    /// Whether the node's newest block was made long ago, going by the time written in it
    async fn tip_is_old(&self) -> bool {
        let rpc = &self.node.rpc;
        let Ok(sink) = rpc.get_sink().await else { return false };
        let Ok(block) = rpc.get_block(sink.sink, false).await else { return false };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_millis() as u64);
        now.saturating_sub(block.header.timestamp) >= TIP_IS_OLD_AFTER.as_millis() as u64
    }

    /// Brings the unlocked wallet up to date with the chain. Returns whether anything changed.
    /// While blocks arrive the wallet stays a little behind the newest one; once the chain has
    /// stood still for a moment it reads up to it.
    async fn sync(&self) -> bool {
        let mut session = self.session.lock().await;
        let Some(session) = session.as_mut() else { return false };
        let newest = self.node.rpc.get_sink_blue_score().await.ok();
        if let Some(newest) = newest {
            if session.pace.is_new() && self.tip_is_old().await {
                session.pace.found_still(newest);
            }
            session.wallet.stay_behind(session.pace.at(newest, Instant::now()));
        }
        let changed = match session.wallet.sync(self.node.rpc.as_ref()).await {
            Ok(changed) => {
                session.trouble = None;
                session.read_to = newest.or(session.read_to);
                changed
            }
            // The wallet may have started over before it failed, so the screen is told. Trouble that
            // lasts is said once.
            Err(err) => {
                let trouble = Some(err.to_string());
                let new_trouble = session.trouble != trouble;
                if new_trouble {
                    warn!("The wallet could not read the chain: {err}");
                    session.trouble = trouble;
                }
                new_trouble
            }
        };
        if changed && session.saved.elapsed() >= CACHE_INTERVAL {
            self.save_cache(session);
            session.saved = Instant::now();
        }
        changed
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
        loop {
            let new_block = tokio::select! {
                block = blocks.recv() => match block {
                    Ok(_) => true,
                    // The node has stopped
                    Err(_) => return,
                },
                _ = self.opened.notified() => false,
                _ = tokio::time::sleep(FALLBACK) => false,
            };
            while blocks.try_recv().is_ok() {}
            if self.sync().await || new_block {
                changed();
            }
            tokio::time::sleep(SETTLE).await;
        }
    }
}

#[tauri::command]
async fn status(app: tauri::State<'_, App>) -> CommandResult<Status> {
    Ok(app.status().await)
}

#[tauri::command]
fn new_seed_phrase(words: usize) -> CommandResult<String> {
    new_phrase(words).map_err(text)
}

#[tauri::command]
async fn create_wallet(app: tauri::State<'_, App>, phrase: String, password: String) -> CommandResult<()> {
    app.create_wallet(phrase, password).await
}

#[tauri::command]
async fn unlock(app: tauri::State<'_, App>, password: String) -> CommandResult<()> {
    app.unlock(password).await
}

#[tauri::command]
async fn lock(app: tauri::State<'_, App>) -> CommandResult<()> {
    app.lock().await;
    Ok(())
}

#[tauri::command]
async fn seed_phrase(app: tauri::State<'_, App>, password: String) -> CommandResult<String> {
    Ok(app.read_phrase(&password)?.1)
}

#[tauri::command]
async fn transactions(app: tauri::State<'_, App>, kinds: Vec<String>, limit: usize) -> CommandResult<Transactions> {
    app.transactions(kinds, limit).await
}

#[tauri::command]
async fn overview(app: tauri::State<'_, App>) -> CommandResult<Overview> {
    app.overview().await
}

#[tauri::command]
async fn new_public_address(app: tauri::State<'_, App>, handle: AppHandle) -> CommandResult<String> {
    let address = app.new_public_address().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(address)
}

#[tauri::command]
async fn new_private_address(app: tauri::State<'_, App>, handle: AppHandle) -> CommandResult<String> {
    let address = app.new_private_address().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(address)
}

#[tauri::command]
async fn quote(app: tauri::State<'_, App>, from: String, to: Option<String>, amount: String) -> CommandResult<Quote> {
    app.quote(from, to, amount).await
}

#[tauri::command]
async fn send(
    app: tauri::State<'_, App>,
    handle: AppHandle,
    from: String,
    to: Option<String>,
    amount: String,
    fee: String,
) -> CommandResult<String> {
    let id = app
        .send(from, to, amount, fee, |progress| {
            let _ = handle.emit(SEND_PROGRESS, progress);
            let _ = handle.emit(CHANGED, ());
        })
        .await?;
    let _ = handle.emit(CHANGED, ());
    Ok(id)
}

#[tauri::command]
async fn combine(app: tauri::State<'_, App>, handle: AppHandle) -> CommandResult<Combined> {
    let combined = app.combine().await?;
    let _ = handle.emit(CHANGED, ());
    Ok(combined)
}

#[tauri::command]
async fn set_auto_combine(app: tauri::State<'_, App>, handle: AppHandle, on: bool) -> CommandResult<()> {
    app.set_auto_combine(on);
    let _ = handle.emit(CHANGED, ());
    Ok(())
}

#[tauri::command]
async fn mining_key(app: tauri::State<'_, App>) -> CommandResult<String> {
    app.mining_key().await
}

#[tauri::command]
async fn mine(app: tauri::State<'_, App>, handle: AppHandle, blocks: u32) -> CommandResult<u32> {
    app.mine_telling(
        blocks,
        |progress| {
            let _ = handle.emit(MINING_PROGRESS, progress);
        },
        |stats| {
            let _ = handle.emit(MINING_STATS, stats);
        },
    )
    .await
}

#[tauri::command]
async fn miner(app: tauri::State<'_, App>) -> CommandResult<Miner> {
    Ok(app.miner().await)
}

#[tauri::command]
async fn stop_mining(app: tauri::State<'_, App>) -> CommandResult<()> {
    app.stop_mining();
    Ok(())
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
    let found = newer_version(handle).await?.map(|update| update.version);
    // A whole new version brings its own screens
    let pack = match found {
        Some(_) => None,
        None => newer_screens(handle).await.and_then(|offer| offered_screens(handle, &offer)),
    };
    let news = handle.state::<App>().found_update(found) | handle.state::<Arc<screens::Screens>>().found(pack);
    if news {
        let _ = handle.emit(UPDATE_CHANGED, ());
    }
    Ok(update_status_of(handle))
}

#[cfg(not(desktop))]
async fn look_for_update(handle: &AppHandle) -> CommandResult<UpdateStatus> {
    Ok(update_status_of(handle))
}

/// What the screens are told about updates: a whole new version, or newer screens for this one
fn update_status_of(handle: &AppHandle) -> UpdateStatus {
    #[cfg_attr(not(desktop), allow(unused_mut))]
    let mut status = handle.state::<App>().update_status();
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
    let never = screens::dropped(&handle.state::<App>().dir, &handle.package_info().version.to_string());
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
    shown.take(&handle.state::<App>().dir, &file, &offer.signature, &key, &version).map_err(refused)?;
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
        if shown.drop_pack(&handle.state::<App>().dir, &handle.package_info().version.to_string()) {
            warn!("Screens {number} did not come up: back to the ones this version was built with");
            reload_windows(&handle);
        }
    });
}

/// Fetches the newer version, puts it in this one's place and opens it. The file is checked against
/// the update key before anything is replaced; nothing of the wallet's data is touched.
#[cfg(desktop)]
async fn replace_with_newer(handle: &AppHandle) -> CommandResult<()> {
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
    // On Windows the installer is started and this process ends right there, so the wallet's state
    // is saved and the node stopped first. On a Mac the new app is put in place beside the running
    // one, and the restart below ends this one the usual way (`RunEvent::Exit`).
    #[cfg(windows)]
    {
        let app = handle.state::<App>();
        app.stop_mining();
        if let Some(session) = app.session.lock().await.as_ref() {
            app.save_cache(session);
        }
        let stops = handle.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || stops.state::<App>().node.stop()).await;
    }
    if let Err(err) = update.install(file) {
        // With the node stopped this copy is of no use: open it again as it was
        #[cfg(windows)]
        handle.restart();
        #[cfg(not(windows))]
        return Err(format!("The update could not be put in place: {err}"));
    }
    handle.restart();
}

#[cfg(not(desktop))]
async fn replace_with_newer(_: &AppHandle) -> CommandResult<()> {
    Err("This device gets its updates from its app store.".into())
}

#[tauri::command]
async fn update_status(handle: AppHandle) -> CommandResult<UpdateStatus> {
    Ok(update_status_of(&handle))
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
async fn explorer(app: tauri::State<'_, App>, id: String) -> CommandResult<()> {
    if app.network != NetworkType::Mainnet {
        return Err("The explorer shows mainnet only.".into());
    }
    let page = explorer_page(&id)?;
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

/// Goes to the public test network, or back to the main one: the choice is saved and the app
/// starts again on it, with the same wallet, and open if it was open. The restart ends this run
/// the usual way (`RunEvent::Exit`), which saves what the wallet has read, stops the node and
/// starts the next run with the open wallet handed to it.
#[tauri::command]
async fn set_test_network(app: tauri::State<'_, App>, handle: AppHandle, on: bool) -> CommandResult<()> {
    app.set_test_network(on)?;
    if on != (app.network == NetworkType::Testnet) {
        app.stop_mining();
        app.hand_on().await;
        handle.restart();
    }
    Ok(())
}

/// The network a start of the app runs: the one named from outside, else the one of its settings
fn network_to_run(named: Option<&str>, dir: &Path) -> NetworkType {
    match named {
        Some("test") => NetworkType::Simnet,
        _ if Settings::load(dir).test_network => NetworkType::Testnet,
        _ => NetworkType::Mainnet,
    }
}

#[tauri::command]
async fn set_check_updates(app: tauri::State<'_, App>, handle: AppHandle, on: bool) -> CommandResult<()> {
    app.set_check_updates(on);
    let _ = handle.emit(UPDATE_CHANGED, ());
    Ok(())
}

#[tauri::command]
async fn install_update(app: tauri::State<'_, App>, handle: AppHandle) -> CommandResult<()> {
    if app.updating.swap(true, Ordering::Relaxed) {
        return Err("The update is on its way.".into());
    }
    let result = replace_with_newer(&handle).await;
    app.updating.store(false, Ordering::Relaxed);
    result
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

fn main() {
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
            app.manage(App::start(dir, network));
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let changed = || {
                    let _ = handle.emit(CHANGED, ());
                };
                handle.state::<App>().follow_chain(changed).await;
            });
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let changed = || {
                    let _ = handle.emit(CHANGED, ());
                };
                handle.state::<App>().combine_in_background(changed).await;
            });
            // Asks for a newer version when the app opens and now and then while it stays open
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    if handle.state::<App>().check_updates.load(Ordering::Relaxed) {
                        let _ = look_for_update(&handle).await;
                    }
                    tokio::time::sleep(UPDATE_CHECK_EVERY).await;
                }
            });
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
            send,
            combine,
            set_auto_combine,
            mining_key,
            mine,
            miner,
            stop_mining,
            update_status,
            screens_ready,
            check_for_update,
            set_check_updates,
            set_test_network,
            install_update,
            explorer
        ])
        .build(context)
        .expect("the app starts")
        .run(|handle, event| {
            if let RunEvent::Exit = event {
                let app = handle.state::<App>();
                if let Some(session) = app.session.blocking_lock().as_ref() {
                    app.save_cache(session);
                }
                app.node.stop();
                // A switch of networks with the wallet open: the next run is started here, with the
                // key of the handing-over. Should that fail, the usual restart follows this, and
                // the wallet asks for its password.
                if let Some(once) = app.handing.lock().unwrap().take()
                    && start_again_with(handle, &once)
                {
                    handle.cleanup_before_exit();
                    std::process::exit(0);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, sync::atomic::AtomicU32};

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
        Settings { auto_combine: true, check_updates: true, test_network: true }.save(&dir);
        assert_eq!(network_to_run(None, &dir), NetworkType::Testnet);
        assert_eq!(network_to_run(Some("test"), &dir), NetworkType::Simnet);
        Settings { auto_combine: true, check_updates: true, test_network: false }.save(&dir);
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

    /// An open wallet goes to the app's next run in two halves: a sealed file, and the key it
    /// is sealed under. The file is there for one look, and only a fresh one with its own key
    /// is taken.
    #[test]
    fn an_open_wallet_is_handed_to_the_next_run() {
        let dir = std::env::temp_dir().join(format!("dahba-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let handoff = dir.join(HANDOFF_FILE);
        let vault = Vault::create("correct horse battery");
        let wallet_file = vault.seal(b"the wallet");

        let once = put_handoff(&dir, &vault).unwrap();
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&handoff).unwrap().permissions()) & 0o777, 0o600);
        let (sealed, key) = take_handoff(&dir, Some(once.to_text().to_string())).expect("both halves are there");
        assert!(!handoff.exists(), "the file is gone once it was taken");
        assert_eq!(Vault::handed_on(&sealed, &key, &wallet_file).unwrap().1, b"the wallet");

        // A run that was started without the key takes nothing, and the file is gone all the same
        put_handoff(&dir, &vault).unwrap();
        assert!(take_handoff(&dir, None).is_none());
        assert!(!handoff.exists());
        // The key alone, with no file, is nothing
        assert!(take_handoff(&dir, Some(once.to_text().to_string())).is_none());
        // A file that has lain there is not taken
        let once = put_handoff(&dir, &vault).unwrap();
        std::fs::File::options().write(true).open(&handoff).unwrap().set_modified(SystemTime::now() - 2 * HANDOFF_GOOD_FOR).unwrap();
        assert!(take_handoff(&dir, Some(once.to_text().to_string())).is_none());
        assert!(!handoff.exists());
        // The key of another handing-over opens nothing
        let stale = put_handoff(&dir, &vault).unwrap();
        put_handoff(&dir, &vault).unwrap();
        let (sealed, key) = take_handoff(&dir, Some(stale.to_text().to_string())).unwrap();
        assert!(Vault::handed_on(&sealed, &key, &wallet_file).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A settings file written before the app could update itself has no word on it
    #[test]
    fn settings_from_before_updates_ask_for_them() {
        let dir = std::env::temp_dir().join(format!("dahba-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SETTINGS_FILE), br#"{"auto_combine":false}"#).unwrap();
        let old = Settings::load(&dir);
        assert!(!old.auto_combine && old.check_updates);
        Settings { auto_combine: true, check_updates: false, test_network: false }.save(&dir);
        let new = Settings::load(&dir);
        assert!(new.auto_combine && !new.check_updates);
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
        assert_eq!(app.mine(0, |_| ()).await.err().as_deref(), Some("Already mining."));
        // A computer that nobody touches goes to sleep by itself, and then it does not mine
        #[cfg(target_os = "macos")]
        assert!(kept_awake(), "the app mines and the computer is free to go to sleep");

        // Another miner's blocks arrive meanwhile. Each makes the block the app is working on an
        // old one. Finished, it would stand beside the new block instead of on it.
        let other = Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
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

    /// The app's backend from first launch to a private payment, on its own built-in node.
    /// Creates proofs, so run it with `--release`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_launch_to_private_payment() {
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
        let phrase = new_seed_phrase(12).unwrap();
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
        let phrase = new_seed_phrase(24).unwrap();
        assert!(app.create_wallet(phrase.clone(), "short".into()).await.is_err());
        app.create_wallet(phrase.clone(), "a long password".into()).await.unwrap();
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
        let quote = app.quote("private".into(), None, "250".into()).await.unwrap();
        assert!(!quote.to_private);
        assert_eq!(parse_amount(&quote.total), parse_amount(&quote.fee).map(|fee| fee + parse_amount("250").unwrap()));
        assert!(app.quote("public".into(), None, "1".into()).await.err().unwrap().starts_with("Not enough funds"));
        assert!(app.quote("private".into(), Some("nonsense".into()), "1".into()).await.is_err());
        let too_low = app.send("private".into(), None, "250".into(), "0.00000001".into(), |_| ()).await;
        assert_eq!(too_low.err().as_deref(), Some("The network fee went up. Check the new fee and send again."));
        let id = app.send("private".into(), None, "250".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(2, |_| ()).await.unwrap();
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
        let quote = app.quote("private".into(), None, large.clone()).await.unwrap();
        assert_eq!(quote.transactions, 2);
        let steps = AtomicU32::new(0);
        app.send("private".into(), None, large.clone(), quote.fee.clone(), |_| {
            steps.fetch_add(1, Ordering::Relaxed);
        })
        .await
        .unwrap();
        assert_eq!(steps.load(Ordering::Relaxed), 2);
        app.mine(3, |_| ()).await.unwrap();
        let paid = caught_up(&app).await;
        assert_eq!(parse_amount(&paid.public), parse_amount("250").map(|held| held + 25 * reward));

        // Left to itself the wallet combines in the background, one transaction at a time: the next
        // step waits until the last one is on the chain. It is a setting, and it is remembered.
        assert!(paid.auto_combine && !paid.combining);
        assert!(app.combine_step().await);
        assert!(!app.combine_step().await, "the last combining is still on its way");
        app.mine(2, |_| ()).await.unwrap();
        let combined = caught_up(&app).await;
        assert_eq!(combined.private_pieces, paid.private_pieces - paid.pieces_per_payment + 1 + 2);
        app.set_auto_combine(false);
        assert!(!app.combine_step().await);
        assert!(!Settings::load(&dir).auto_combine);
        assert!(!app.overview().await.unwrap().auto_combine);

        // Pay a private address from the private balance: a new one of its own. The wallet finds the
        // payment there, so all that leaves the balance is the fee.
        let fresh = app.new_private_address().await.unwrap();
        assert_ne!(fresh, moved.private_address);
        assert_eq!(app.overview().await.unwrap().private_address, fresh);
        let quote = app.quote("private".into(), Some(fresh.clone()), "40".into()).await.unwrap();
        let id = app.send("private".into(), Some(fresh.clone()), "40".into(), quote.fee.clone(), |_| ()).await.unwrap();
        app.mine(2, |_| ()).await.unwrap();

        // Lock, unlock: what was read from the chain is still there, without reading it again
        let open = caught_up(&app).await;
        let row = open.activity.iter().find(|row| row.id == id).expect("the payment is in the activity");
        assert_eq!((row.kind, row.amount.as_str()), ("Sent privately", quote.fee.as_str()));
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

        follower.abort();
        app.node.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// A wallet made new begins where the chain is and reads nothing of before. It still finds
    /// what it is paid from then on, holds what a wallet that read every block holds, and can
    /// spend it: its tree, taken from the node at the block it began at, proves the spend.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wallet_made_new_begins_where_the_chain_is() {
        let dir = std::env::temp_dir().join(format!("dahba-app-test-made-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.set_auto_combine(false);
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
        // A chain with a history: rewards in the tree, and roots of it recorded
        app.mine(230, |_| ()).await.unwrap();
        let payer = caught_up(&app).await;
        let rpc = app.node.rpc.as_ref();

        // The wallet made now, at the node's newest block
        let phrase = new_seed_phrase(12).unwrap();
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
            let quote = app.quote("private".into(), Some(to.clone()), amount.into()).await.unwrap();
            app.send("private".into(), Some(to), amount.into(), quote.fee.clone(), |_| ()).await.unwrap();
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
        let quote = app.quote("private".into(), None, "10".into()).await.unwrap();
        app.send("private".into(), None, "10".into(), quote.fee.clone(), |_| ()).await.unwrap();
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

    /// A payment made while the wallet combines mined coins in the background must land beside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn payment_beside_background_combining() {
        let dir = std::env::temp_dir().join(format!("dahba-app-test-beside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = Arc::new(App::start(dir.clone(), NetworkType::Simnet));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
        app.mine(201, |_| ()).await.unwrap();
        let before = caught_up(&app).await;

        for order in ["the combining first", "the payment first", "both at once"] {
            let before = caught_up(&app).await;
            let held = parse_amount(&before.public).unwrap();
            let quote = app.quote("private".into(), None, "250".into()).await.unwrap();
            let pay = || app.send("private".into(), None, "250".into(), quote.fee.clone(), |_| ());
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
            // Let the last combining count as landed before the next round
            *app.last_combine.lock().unwrap() = None;
        }
        let _ = before;

        follower.abort();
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
        app.create_wallet(new_seed_phrase(24).unwrap(), String::new()).await.unwrap();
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
        app.create_wallet(new_seed_phrase(24).unwrap(), String::new()).await.unwrap();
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();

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
            Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses().next();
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
            Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
            Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Devnet, State::default()).unwrap().reward_addresses();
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
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
        let overview = caught_up(&app).await;
        let paid = parse_amount(&overview.private).unwrap() / REWARD;
        println!("{found} blocks found, {through_them} of them through the other node; {paid} rewards counted so far");
        assert!(paid + 5 >= u64::from(found) && paid >= u64::from(through_them), "{paid} rewards for {found} blocks");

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
        let rewards = Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Mainnet, State::default()).unwrap().reward_addresses();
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
        // The two figures the app's mining rows show of the network, asked the way the app asks its own node
        match client.estimate_network_hashes_per_second(NETWORK_RATE_WINDOW, None).await {
            Ok(rate) => println!("HASHRATE {rate} a second over {NETWORK_RATE_WINDOW} blocks, DIFFICULTY {}", info.difficulty),
            Err(error) => println!("HASHRATE not told: {error}"),
        }
        let address =
            Wallet::new(&new_seed_phrase(12).unwrap(), NetworkType::Mainnet, State::default()).unwrap().reward_addresses().next();
        match client.get_block_template(address, vec![]).await {
            Ok(_) => println!("MINERS served"),
            Err(error) => println!("MINERS refused: {error}"),
        }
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
        Settings { auto_combine: false, check_updates: false, test_network: true }.save(&app_dir);
        let network = network_to_run(None, &app_dir);
        assert_eq!(network, NetworkType::Testnet);
        let app = Arc::new(App::start(app_dir.clone(), network));
        let follower = tokio::spawn({
            let app = app.clone();
            async move { app.follow_chain(|| ()).await }
        });
        app.create_wallet(new_seed_phrase(12).unwrap(), String::new()).await.unwrap();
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
            let quote = app.quote("private".into(), None, "25".into()).await.unwrap();
            let id = app.send("private".into(), None, "25".into(), quote.fee.clone(), |_| ()).await.unwrap().to_string();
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
        Settings { auto_combine: false, check_updates: false, test_network: true }.save(&dir.0);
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
        let quote = app.quote("private".into(), Some(to.clone()), amount.clone()).await.unwrap();
        let id = app.send("private".into(), Some(to.clone()), amount.clone(), quote.fee.clone(), |_| ()).await.unwrap().to_string();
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
