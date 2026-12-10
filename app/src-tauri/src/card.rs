//! Mining on a graphics card, through OpenCL.
//!
//! The search for a nonce is the same one the processor does (`find_nonce` in main.rs), run by the
//! kernel the card miner in `miner/` uses (`dahba-opencl.cl`): a card tries millions of nonces in
//! the time a processor core tries thousands. OpenCL is what the drivers of every maker's cards
//! bring along (NVIDIA, AMD, Intel, Apple), and its library is looked for when the app runs, not
//! when it is built: on a computer without one the app starts and mines on the processor as before.
//!
//! The person picks what mines (the window's "Mine with"): the fastest, the processor, or a card by
//! its name. The fastest is a card when one is there, its kernel builds, its answers pass the
//! processor's own check of the hash, and it is faster than the processor. A card picked by name
//! mines when the first three hold. Anything else is said once in the log and the processor mines.
//! The same on every computer the app runs on.
//!
//! A card that was timed slower than the processor is timed again, after half a minute and then
//! at longer waits: one timing is 400 ms of a card that may be busy with something else in that
//! very moment (a computer that just started timed its card at a thousandth of what it makes, and
//! mined on its processor until the app was closed).

use kaspa_consensus_core::{hashing, header::Header};
use kaspa_math::Uint256;
use kaspa_pow::matrix::Matrix;
use opencl3::{
    command_queue::CommandQueue,
    context::Context,
    device::{CL_DEVICE_TYPE_GPU, Device},
    kernel::{ExecuteKernel, Kernel},
    memory::{Buffer, CL_MEM_READ_ONLY, CL_MEM_READ_WRITE, CL_MEM_WRITE_ONLY},
    platform::{Platform, get_platforms},
    program::Program,
    types::{CL_BLOCKING, cl_uchar, cl_ulong},
};
use std::{
    ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static KERNEL: &str = include_str!("../../../miner/plugins/opencl/resources/dahba-opencl.cl");

/// About how long one run of the card takes. Between two runs the search looks whether it should
/// stop (a newer block came), so this is how late it can be; and a run that is too short spends
/// its time on handing the work over instead of on hashes. The number of nonces in a run is moved
/// toward this as the runs are timed.
const RUN: Duration = Duration::from_millis(20);
/// The most nonces in one run
const LARGEST_RUN: usize = 1 << 27;
/// How long the card is timed for, with a target nothing passes, before it is compared with the processor
const TIMED_FOR: Duration = Duration::from_millis(400);
/// How long after a card was timed slower than the processor it is timed again; twice as long
/// each further time, up to `TIMED_AGAIN_AT_MOST`
const TIMED_AGAIN_AFTER: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(30) };
const TIMED_AGAIN_AT_MOST: Duration = Duration::from_secs(600);
/// After this many answers in a row that the processor's check of the hash turns down, the card is
/// given up for this run of the app: its driver computes something else than the hash
const WRONG_ANSWERS: u32 = 3;

/// A card that is set up to search: its kernel is built and its memory is there
struct Card {
    name: String,
    kernel: Kernel,
    queue: CommandQueue,
    seed: Buffer<cl_ulong>,
    found: Buffer<cl_ulong>,
    /// The kernel takes a place for the hash it found and writes nothing there
    hash: Buffer<[cl_ulong; 4]>,
    header: Buffer<cl_uchar>,
    matrix: Buffer<cl_uchar>,
    target: Buffer<cl_ulong>,
    /// The size of the groups the card's threads run in; a run is a whole number of them
    group: usize,
    /// Nonces in one run
    run: usize,
    /// Hashes a second, as timed when the card was set up
    rate: f64,
    _context: Context,
}

/// What became of the card that was picked
enum Tried {
    NotYet,
    /// Being set up and timed, on a thread of its own; the processor mines meanwhile
    SettingUp,
    Mines(Box<Card>),
    /// The pick is the fastest and the card was timed slower than the processor: the processor
    /// mines until `at`, when the card is set up and timed again; `after` is how long this wait is
    Slower { at: Instant, after: Duration },
    /// The processor mines; why was said in the log once
    No,
}

/// How long a card that was just timed slower than the processor waits for its next timing:
/// `waited` is the wait before this timing, none at the first
fn timed_again_after(waited: Option<Duration>) -> Duration {
    waited.map_or(TIMED_AGAIN_AFTER, |waited| (waited * 2).min(TIMED_AGAIN_AT_MOST))
}

/// How many of the next timings come out as a card that makes one hash a second
#[cfg(test)]
static TIMED_SLOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The pick that mines the fastest: a card where there is one faster than the processor
pub const FASTEST: &str = "fastest";
/// The pick that keeps the cards out of it
pub const PROCESSOR: &str = "processor";

/// What the person picked to mine with (`FASTEST`, `PROCESSOR` or a card's name), and how many
/// picks there have been: a card is set up for one pick, and is let go at the next
static PICK: Mutex<(String, u64)> = Mutex::new((String::new(), 0));
/// The card of a pick, and which pick
static CARD: Mutex<(Tried, u64)> = Mutex::new((Tried::NotYet, 0));
/// The name of the card that mines, for the window; none while the processor does
static NAME: Mutex<Option<String>> = Mutex::new(None);

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `DAHBA_MINE_ON_PROCESSOR=1` keeps a computer on its processor whatever is picked, and shows no
/// cards: for a computer whose driver gets in the way
fn kept_off() -> bool {
    std::env::var_os("DAHBA_MINE_ON_PROCESSOR").is_some()
}

/// The names of this computer's graphics cards, as the window offers them. Looked for once.
pub fn names() -> &'static [String] {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        if kept_off() {
            return Vec::new();
        }
        let mut names: Vec<String> = std::panic::catch_unwind(cards)
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
            .iter()
            .filter_map(|device| device.name().ok())
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        // Two cards of one kind are one line: the first of them mines
        names.dedup();
        names
    })
}

/// Whether `pick` is one the window may make on this computer
pub fn offers(pick: &str) -> bool {
    pick == FASTEST || pick == PROCESSOR || names().iter().any(|name| name == pick)
}

/// Takes what the person picked to mine with. The search that is under way ends as it would have;
/// the next one goes by the new pick.
pub fn pick(with: &str) {
    let mut pick = locked(&PICK);
    if pick.0 != with {
        *pick = (with.to_string(), pick.1 + 1);
    }
}

/// The name of the graphics card that mines; `None` while the processor does
pub fn name() -> Option<String> {
    locked(&NAME).clone()
}

/// Searches on the graphics card for a nonce that makes the header's hash low enough, until one is
/// found or `stop` is set (the inner `None`), adding every hash tried to `hashes`.
///
/// The outer `None` says that the card did not do this search and the processor has to: the pick
/// is the processor, there is no card, it is still being set up (the first search after a pick
/// starts that, on a thread of its own: a driver takes seconds to build the kernel, and mining
/// does not wait for it), the pick is the fastest and the card was timed slower than the processor
/// (`processor_rate` gives the processor's hashes a second, and is asked at each timing; the card
/// is timed again later, see `timed_again_after`), another search has the card, or it failed.
pub fn find_nonce(
    header: &Header,
    stop: &AtomicBool,
    hashes: &AtomicU64,
    processor_rate: impl FnOnce() -> f64 + Send + 'static,
) -> Option<Option<u64>> {
    let (with, picked) = {
        let pick = locked(&PICK);
        (if pick.0.is_empty() { FASTEST.to_string() } else { pick.0.clone() }, pick.1)
    };
    // A search that finds the card taken does not wait for it
    let mut card = CARD.try_lock().ok()?;
    if card.1 != picked {
        // The card of the pick before is let go
        *card = (Tried::NotYet, picked);
        *locked(&NAME) = None;
    }
    if with == PROCESSOR || kept_off() {
        return None;
    }
    // The wait before the timing that is due now: none at the first one of a pick
    let due = match card.0 {
        Tried::NotYet => Some(None),
        Tried::Slower { at, after } if Instant::now() >= at => Some(Some(after)),
        _ => None,
    };
    if let Some(waited) = due {
        card.0 = Tried::SettingUp;
        std::thread::spawn(move || {
            let fastest = with == FASTEST;
            let tried = match std::panic::catch_unwind(|| set_up((!fastest).then_some(with.as_str()))) {
                Ok(Ok(found)) => {
                    // A card that was picked by name mines, fast or not
                    let processor = if fastest { processor_rate() } else { 0.0 };
                    if found.rate > processor {
                        log::info!("Mining on the graphics card {}: {:.0} hashes a second", found.name, found.rate);
                        Tried::Mines(Box::new(found))
                    } else {
                        // Not for good: the card may have been busy with something else just then
                        let after = timed_again_after(waited);
                        log::info!(
                            "Mining on the processor: it makes {:.0} hashes a second, the graphics card {} {:.0}. The card is timed again in {} s",
                            processor,
                            found.name,
                            found.rate,
                            after.as_secs()
                        );
                        Tried::Slower { at: Instant::now() + after, after }
                    }
                }
                Ok(Err(why)) => {
                    log::info!("Mining on the processor: no graphics card to mine on ({why})");
                    Tried::No
                }
                Err(_) => {
                    log::warn!("Mining on the processor: setting up the graphics card stopped half way");
                    Tried::No
                }
            };
            // Only if nothing else was picked meanwhile
            let mut card = locked(&CARD);
            if card.1 == picked {
                if let Tried::Mines(mining) = &tried {
                    *locked(&NAME) = Some(mining.name.clone());
                }
                card.0 = tried;
            }
        });
    }
    let Tried::Mines(mining) = &mut card.0 else { return None };
    match mining.search(header, stop, hashes) {
        Ok(nonce) => Some(nonce),
        Err(why) => {
            log::warn!("The graphics card {} is given up, the processor mines: {why}", mining.name);
            *locked(&NAME) = None;
            card.0 = Tried::No;
            None
        }
    }
}

/// The cards of this computer that OpenCL shows, the ones of the makers of cards first: a computer
/// with a card often has graphics in its processor too, which is listed as a card and is the slower
fn cards() -> Result<Vec<Device>, String> {
    let mut found = Vec::new();
    for platform in get_platforms().map_err(|e| e.to_string())? {
        for id in platform.get_devices(CL_DEVICE_TYPE_GPU).unwrap_or_default() {
            found.push(Device::new(id));
        }
    }
    found.sort_by_key(|device| device.vendor().is_ok_and(|vendor| vendor.to_lowercase().contains("intel")));
    Ok(found)
}

/// Sets up the first card whose kernel builds and whose answers are right, and times it: of all
/// the cards, or of the ones with the name that was picked
fn set_up(named: Option<&str>) -> Result<Card, String> {
    let mut why = String::from("none found");
    for device in cards()? {
        if named.is_some_and(|named| device.name().map_or(true, |name| name.trim() != named)) {
            continue;
        }
        match Card::new(&device).and_then(Card::timed) {
            #[cfg(test)]
            Ok(mut card) => {
                if TIMED_SLOW.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_ok() {
                    card.rate = 1.0;
                }
                return Ok(card);
            }
            #[cfg(not(test))]
            Ok(card) => return Ok(card),
            Err(e) => why = format!("{}: {e}", device.name().unwrap_or_default().trim()),
        }
    }
    Err(why)
}

/// What the kernel is built with for this card: its platform's name, which turns on the kernel's
/// fast paths for the matrix step on the cards that have them
fn fast_paths(device: &Device) -> String {
    let Ok(platform) = device.platform().map(Platform::new).and_then(|platform| platform.name()) else { return String::new() };
    let name: String = platform.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("-D{name} ")
}

impl Card {
    fn new(device: &Device) -> Result<Self, String> {
        let name = device.name().map_err(|e| e.to_string())?.trim().to_string();
        let context = Context::from_device(device).map_err(|e| e.to_string())?;
        let version = device.version().unwrap_or_default();
        let mut options = String::from("-cl-mad-enable -cl-finite-math-only ");
        if ["2.0", "2.1", "2.2", "3.0"].contains(&version.split(' ').nth(1).unwrap_or_default()) {
            options += "-cl-std=CL2.0 ";
        }
        let fast = fast_paths(device);
        // A driver that refuses a fast path still runs the plain kernel, only slower
        let program = match Program::create_and_build_from_source(&context, KERNEL, &format!("{options}{fast}")) {
            Ok(program) => program,
            Err(_) if !fast.is_empty() => Program::create_and_build_from_source(&context, KERNEL, &options)?,
            Err(e) => return Err(e),
        };
        let kernel = Kernel::create(&program, "heavy_hash").map_err(|e| e.to_string())?;
        // The older call, which every OpenCL has: Apple's stops at version 1.2
        #[allow(deprecated)]
        let queue = unsafe { CommandQueue::create(&context, device.id(), 0) }.map_err(|e| e.to_string())?;
        let group = device.max_work_group_size().map_err(|e| e.to_string())?.max(1);
        // SAFETY: the buffers are made with no memory of this program behind them
        let (seed, found, hash, header, matrix, target) = unsafe {
            (
                Buffer::<cl_ulong>::create(&context, CL_MEM_READ_WRITE, 1, ptr::null_mut()).map_err(|e| e.to_string())?,
                // The nonce, then the flag the card's threads race for
                Buffer::<cl_ulong>::create(&context, CL_MEM_READ_WRITE, 2, ptr::null_mut()).map_err(|e| e.to_string())?,
                Buffer::<[cl_ulong; 4]>::create(&context, CL_MEM_WRITE_ONLY, 1, ptr::null_mut()).map_err(|e| e.to_string())?,
                Buffer::<cl_uchar>::create(&context, CL_MEM_READ_ONLY, 72, ptr::null_mut()).map_err(|e| e.to_string())?,
                Buffer::<cl_uchar>::create(&context, CL_MEM_READ_ONLY, 64 * 64, ptr::null_mut()).map_err(|e| e.to_string())?,
                Buffer::<cl_ulong>::create(&context, CL_MEM_READ_ONLY, 4, ptr::null_mut()).map_err(|e| e.to_string())?,
            )
        };
        Ok(Self {
            name,
            kernel,
            queue,
            seed,
            found,
            hash,
            header,
            matrix,
            target,
            group,
            run: group * 64,
            rate: 0.0,
            _context: context,
        })
    }

    /// Checks the card's answers against the processor's and times the card: a search with a
    /// target every second hash passes has to come back with a nonce the processor's check takes,
    /// and then runs with a target nothing passes say how many hashes a second it makes
    fn timed(mut self) -> Result<Self, String> {
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.bits = 0x207fffff;
        let never = AtomicBool::new(false);
        let hashes = AtomicU64::new(0);
        if self.search(&header, &never, &hashes)?.is_none() {
            return Err("it found nothing where every second hash passes".into());
        }
        self.load(&header, [0; 4])?;
        let began = Instant::now();
        let mut tried = 0u64;
        while began.elapsed() < TIMED_FOR {
            self.one_run()?;
            tried += self.run as u64;
        }
        // The last runs are at the size the card settles at; the first ones were small
        self.rate = tried as f64 / began.elapsed().as_secs_f64();
        Ok(self)
    }

    /// Hands the card what stays the same for every nonce of a block: the header's hash and time,
    /// the matrix made from that hash, and the target
    fn load(&mut self, header: &Header, target: [u64; 4]) -> Result<(), String> {
        let pre_pow_hash = hashing::header::hash_override_nonce_time(header, 0, 0);
        // PRE_POW_HASH || TIME || 32 zero bytes; the kernel puts the nonce after them
        let mut constant = [0u8; 72];
        constant[..32].copy_from_slice(&pre_pow_hash.as_bytes());
        constant[32..40].copy_from_slice(&header.timestamp.to_le_bytes());
        let matrix: Vec<cl_uchar> = Matrix::generate(pre_pow_hash).rows().iter().flatten().map(|&value| value as cl_uchar).collect();
        // SAFETY: each buffer is as long as what is written to it, and the writes are waited for
        unsafe {
            self.queue.enqueue_write_buffer(&mut self.header, CL_BLOCKING, 0, &constant, &[]).map_err(|e| e.to_string())?;
            self.queue.enqueue_write_buffer(&mut self.matrix, CL_BLOCKING, 0, &matrix, &[]).map_err(|e| e.to_string())?;
            self.queue.enqueue_write_buffer(&mut self.target, CL_BLOCKING, 0, &target, &[]).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Tries `self.run` nonces, each a random number of this run's own, and gives the one that
    /// passed the target, if one did. Then moves the size of a run toward `RUN`.
    fn one_run(&mut self) -> Result<Option<u64>, String> {
        let began = Instant::now();
        let mut found = [0u64; 2];
        // SAFETY: the kernel's arguments are the ones its source names, in its order and of its
        // types; the buffers are as long as what is written and read; every step is waited for
        unsafe {
            self.queue.enqueue_write_buffer(&mut self.found, CL_BLOCKING, 0, &found, &[]).map_err(|e| e.to_string())?;
            self.queue
                .enqueue_write_buffer(&mut self.seed, CL_BLOCKING, 0, &[rand::random::<u64>()], &[])
                .map_err(|e| e.to_string())?;
            ExecuteKernel::new(&self.kernel)
                .set_arg(&(self.group as cl_ulong))
                // Every bit of the nonce is the card's to pick
                .set_arg(&u64::MAX)
                .set_arg(&0u64)
                .set_arg(&self.header)
                .set_arg(&self.matrix)
                .set_arg(&self.target)
                // The nonce is the run's random number with the thread's number mixed in
                .set_arg(&(0 as cl_uchar))
                .set_arg(&self.seed)
                .set_arg(&self.found)
                .set_arg(&self.hash)
                .set_global_work_size(self.run)
                .enqueue_nd_range(&self.queue)
                .map_err(|e| e.to_string())?
                .wait()
                .map_err(|e| e.to_string())?;
            self.queue.enqueue_read_buffer(&self.found, CL_BLOCKING, 0, &mut found, &[]).map_err(|e| e.to_string())?;
        }
        let took = began.elapsed();
        if took < RUN / 2 && self.run < LARGEST_RUN {
            self.run *= 2;
        } else if took > RUN * 2 && self.run > self.group {
            self.run /= 2;
        }
        Ok((found[1] as u32 != 0).then_some(found[0]))
    }

    /// The search for one block. Every answer of the card is checked by the processor before it is
    /// given: a block with a wrong nonce would be turned down by every node.
    fn search(&mut self, header: &Header, stop: &AtomicBool, hashes: &AtomicU64) -> Result<Option<u64>, String> {
        let check = kaspa_pow::State::new(header);
        self.load(header, Uint256::from_compact_target_bits(header.bits).0)?;
        let mut wrong = 0;
        while !stop.load(Ordering::Relaxed) {
            let tried = self.run as u64;
            let answer = self.one_run()?;
            hashes.fetch_add(tried, Ordering::Relaxed);
            match answer {
                Some(nonce) if check.check_pow(nonce).0 => return Ok(Some(nonce)),
                Some(_) => {
                    wrong += 1;
                    if wrong == WRONG_ANSWERS {
                        return Err("its answers do not pass the check of the hash".into());
                    }
                }
                None => {}
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run by name on a computer with a card:
    /// `cargo test --release -p dahba-app card_finds_what_the_processor_takes -- --ignored --nocapture`.
    /// Says which card, how fast, and finds nonces at a difficulty a processor would take long for.
    #[test]
    #[ignore = "needs a graphics card"]
    fn card_finds_what_the_processor_takes() {
        let mut card = set_up(None).expect("a card");
        println!("CARD {} makes {:.0} hashes a second, {} nonces a run", card.name, card.rate, card.run);
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.timestamp = 1_800_000_000_000;
        // One hash in about sixteen million passes
        header.bits = 0x1e00ffff;
        let (stop, hashes) = (AtomicBool::new(false), AtomicU64::new(0));
        let began = Instant::now();
        for _ in 0..5 {
            let nonce = card.search(&header, &stop, &hashes).unwrap().unwrap();
            assert!(kaspa_pow::State::new(&header).check_pow(nonce).0);
        }
        let tried = hashes.load(Ordering::Relaxed);
        println!("FOUND 5 nonces in {} hashes, {:.0} a second", tried, tried as f64 / began.elapsed().as_secs_f64());
        // A search that is told to stop stops
        stop.store(true, Ordering::Relaxed);
        header.bits = 0x03000001;
        assert_eq!(card.search(&header, &stop, &hashes).unwrap(), None);
    }

    /// The way the app goes: the first searches after a pick are left to the processor while the
    /// card is set up, then the card does them; a pick of the processor lets the card go again.
    /// Run by name, in a process of its own.
    #[test]
    #[ignore = "needs a graphics card"]
    fn the_pick_decides_what_mines() {
        let card = names().first().expect("a card").clone();
        assert!(offers(&card) && offers(FASTEST) && offers(PROCESSOR) && !offers("a card that is not there"));
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.bits = 0x1e00ffff;
        let (stop, hashes) = (AtomicBool::new(false), AtomicU64::new(0));
        let until_the_card = |with: &str| {
            pick(with);
            let began = Instant::now();
            loop {
                match find_nonce(&header, &stop, &hashes, || 1.0) {
                    Some(found) => break (found.unwrap(), began.elapsed()),
                    None => std::thread::sleep(Duration::from_millis(50)),
                }
                assert!(began.elapsed() < Duration::from_secs(60), "the card was not set up in a minute");
            }
        };
        // The fastest, beside a processor that makes a hash a second: the card
        assert_eq!(find_nonce(&header, &stop, &hashes, || 1.0), None);
        let (nonce, took) = until_the_card(FASTEST);
        assert!(kaspa_pow::State::new(&header).check_pow(nonce).0);
        println!("CARD {} took over after {} ms", name().unwrap(), took.as_millis());
        // The processor: the card is let go, at once
        pick(PROCESSOR);
        assert_eq!(find_nonce(&header, &stop, &hashes, || 1.0), None);
        assert_eq!(name(), None);
        // The card by its name, beside a processor that is faster than any card: the card all the same
        pick(&card);
        assert_eq!(find_nonce(&header, &stop, &hashes, || f64::MAX), None);
        let (nonce, _) = until_the_card(&card);
        assert!(kaspa_pow::State::new(&header).check_pow(nonce).0);
        assert_eq!(name().as_deref(), Some(card.as_str()));
        // The fastest beside that processor: the processor
        pick(FASTEST);
        assert_eq!(find_nonce(&header, &stop, &hashes, || f64::MAX), None);
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(find_nonce(&header, &stop, &hashes, || f64::MAX), None);
        assert_eq!(name(), None);
    }

    /// A card whose first two timings come out slower than the processor (as on a computer that
    /// just started, where the card is busy with everything else) is not left for the rest of the
    /// app's run: it is timed again after a wait, and again after a longer one, and then mines.
    /// Run by name, in a process of its own.
    #[test]
    #[ignore = "needs a graphics card"]
    fn a_card_timed_slower_than_the_processor_is_timed_again() {
        TIMED_SLOW.store(2, Ordering::Relaxed);
        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
        header.bits = 0x1e00ffff;
        let (stop, hashes) = (AtomicBool::new(false), AtomicU64::new(0));
        pick(FASTEST);
        let began = Instant::now();
        let nonce = loop {
            // A processor that makes a thousand hashes a second: more than the card's one, far less than a card's own
            match find_nonce(&header, &stop, &hashes, || 1000.0) {
                Some(found) => break found.unwrap(),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
            assert!(began.elapsed() < Duration::from_secs(90), "the card did not take over in a minute and a half");
        };
        assert!(kaspa_pow::State::new(&header).check_pow(nonce).0);
        assert_eq!(TIMED_SLOW.load(Ordering::Relaxed), 0, "both slow timings were made");
        // The first wait and the second, which is twice the first
        assert!(began.elapsed() >= TIMED_AGAIN_AFTER * 3, "the card took over after {:?}", began.elapsed());
        println!("CARD {} took over at its third timing, after {} ms", name().unwrap(), began.elapsed().as_millis());
    }

    #[test]
    fn the_wait_for_the_next_timing_doubles_up_to_its_limit() {
        assert_eq!(timed_again_after(None), TIMED_AGAIN_AFTER);
        assert_eq!(timed_again_after(Some(TIMED_AGAIN_AFTER)), TIMED_AGAIN_AFTER * 2);
        assert_eq!(timed_again_after(Some(TIMED_AGAIN_AT_MOST - Duration::from_secs(1))), TIMED_AGAIN_AT_MOST);
        assert_eq!(timed_again_after(Some(TIMED_AGAIN_AT_MOST)), TIMED_AGAIN_AT_MOST);
    }
}
