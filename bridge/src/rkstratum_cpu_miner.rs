use crate::kaspaapi::KaspaApi;
use crate::prom;
use kaspa_consensus_core::block::Block;
use kaspa_hashes::Hash;
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

// Mirror share_handler's block confirmation behavior so "Blocks" means confirmed BLUE.
const INTERNAL_BLOCK_CONFIRM_RETRY_DELAY: Duration = Duration::from_secs(2);
const INTERNAL_BLOCK_CONFIRM_MAX_ATTEMPTS: usize = 30;

/// How long the miner lets the chain stand still before it makes a block that nobody waits for,
/// in seconds. Zero: it mines all the time.
static BLOCK_WHEN_NEEDED_SECS: AtomicU64 = AtomicU64::new(0);

/// Makes the built-in miner find a block only when one is needed (see `Demand`), and one every
/// `every` besides. `None`: it mines all the time, which is what a miner is for anywhere else.
pub fn set_block_when_needed(every: Option<Duration>) {
    BLOCK_WHEN_NEEDED_SECS.store(every.map_or(0, |every| every.as_secs().max(1)), Ordering::Relaxed);
}

fn block_when_needed() -> Option<Duration> {
    Some(BLOCK_WHEN_NEEDED_SECS.load(Ordering::Relaxed)).filter(|secs| *secs > 0).map(Duration::from_secs)
}

/// A payment's own block and two behind it: a payment counts once the block after its own has it,
/// and the second is for the one that came in while the first was made.
const BLOCKS_FOR_A_PAYMENT: u32 = 3;

/// Which templates the miner works on where it is the one that keeps a test network going. Ten
/// blocks a second around the clock add 2.5 GB a day to a chain, used or not. This miner makes a
/// block when a payment waits for one, the blocks behind it that make the payment count, and one
/// whenever the chain has stood still for `every`: nodes call themselves in step for about ten
/// minutes after the last block, and an app wants to see that the network is there.
pub struct Demand {
    every: Duration,
    /// Blocks still to be made for the payments that were seen
    owed: u32,
    /// What the last template stood on, and since when the templates stand on it
    parents: Vec<Hash>,
    since: Instant,
}

impl Demand {
    pub fn new(every: Duration, now: Instant) -> Self {
        Self { every, owed: 0, parents: Vec::new(), since: now }
    }

    /// Whether to work on a template that stands on `parents` and holds `transactions`, the one
    /// that pays the reward among them.
    pub fn wants(&mut self, parents: &[Hash], transactions: usize, now: Instant) -> bool {
        if parents != self.parents.as_slice() {
            // A block came, from here or from somebody else's miner
            if !self.parents.is_empty() {
                self.owed = self.owed.saturating_sub(1);
            }
            self.parents = parents.to_vec();
            self.since = now;
        }
        if transactions > 1 {
            self.owed = self.owed.max(BLOCKS_FOR_A_PAYMENT);
        }
        self.owed > 0 || now.saturating_duration_since(self.since) >= self.every
    }
}

#[cfg(feature = "rkstratum_cpu_miner")]
pub struct InternalMinerMetrics {
    pub hashes_tried: AtomicU64,
    pub blocks_submitted: AtomicU64,
    pub blocks_accepted: AtomicU64,
}

#[cfg(feature = "rkstratum_cpu_miner")]
impl Default for InternalMinerMetrics {
    fn default() -> Self {
        Self { hashes_tried: AtomicU64::new(0), blocks_submitted: AtomicU64::new(0), blocks_accepted: AtomicU64::new(0) }
    }
}

#[derive(Clone)]
pub struct InternalCpuMinerConfig {
    pub enabled: bool,
    pub mining_address: String,
    pub threads: usize,
    pub throttle: Option<Duration>,
    pub template_poll_interval: Duration,
    /// The node checks no proof of work (a test network): a template is a block as it comes
    pub skip_pow: bool,
}

struct Work {
    id: u64,
    block: Block,
    pow_state: Arc<kaspa_pow::State>,
}

struct WorkSlot {
    work: Option<Work>,
    version: u64,
}

struct SharedWork {
    slot: Mutex<WorkSlot>,
    cv: Condvar,
}

impl SharedWork {
    fn new() -> Self {
        Self { slot: Mutex::new(WorkSlot { work: None, version: 0 }), cv: Condvar::new() }
    }

    fn publish(&self, work: Work) {
        let mut slot = self.slot.lock();
        slot.version = slot.version.wrapping_add(1);
        slot.work = Some(work);
        self.cv.notify_all();
    }

    /// Takes the work away: the threads stop trying and wait for the next
    fn clear(&self) {
        let mut slot = self.slot.lock();
        if slot.work.is_some() {
            slot.version = slot.version.wrapping_add(1);
            slot.work = None;
            self.cv.notify_all();
        }
    }

    fn wait_for_update(&self, last_seen: u64, shutdown_flag: &AtomicBool) -> (u64, Option<Work>) {
        let mut slot = self.slot.lock();
        while slot.version == last_seen && !shutdown_flag.load(Ordering::Acquire) {
            self.cv.wait(&mut slot);
        }
        if shutdown_flag.load(Ordering::Acquire) && slot.version == last_seen {
            return (last_seen, None);
        }
        (slot.version, slot.work.as_ref().map(|w| Work { id: w.id, block: w.block.clone(), pow_state: Arc::clone(&w.pow_state) }))
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }
}

pub fn spawn_internal_cpu_miner(
    kaspa_api: Arc<KaspaApi>,
    cfg: InternalCpuMinerConfig,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<Arc<InternalMinerMetrics>, anyhow::Error> {
    if !cfg.enabled {
        return Ok(Arc::new(InternalMinerMetrics::default()));
    }

    if cfg.mining_address.trim().is_empty() {
        return Err(anyhow::anyhow!("internal mining address is required when internal cpu miner is enabled"));
    }

    let work = Arc::new(SharedWork::new());

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown_flag_threads = Arc::clone(&shutdown_flag);
    let work_shutdown = Arc::clone(&work);
    tokio::spawn(async move {
        let mut rx = shutdown_rx;
        let _ = rx.wait_for(|v| *v).await;
        shutdown_flag_threads.store(true, Ordering::Release);
        work_shutdown.notify_all();
    });

    let metrics = Arc::new(InternalMinerMetrics::default());
    let metrics_submit = Arc::clone(&metrics);

    let (submit_tx, mut submit_rx) = mpsc::unbounded_channel::<Block>();
    let kaspa_api_submit = Arc::clone(&kaspa_api);
    let shutdown_flag_submit = Arc::clone(&shutdown_flag);
    tokio::spawn(async move {
        while let Some(block) = submit_rx.recv().await {
            if shutdown_flag_submit.load(Ordering::Acquire) {
                break;
            }
            // No more than twenty blocks a second from one bridge (block_pace.rs)
            let Some(turn) = crate::block_pace::take() else {
                continue;
            };
            metrics_submit.blocks_submitted.fetch_add(1, Ordering::Relaxed);

            // Capture details for dashboard before moving the block into submit_block.
            let (hash_str, nonce, bluescore) = {
                use kaspa_consensus_core::hashing::header;
                let hash = header::hash(&block.header).to_string();
                (hash, block.header.nonce, block.header.blue_score)
            };

            let res = kaspa_api_submit.submit_block(block).await;
            match res {
                Ok(response) => {
                    if response.report.is_success() {
                        tracing::info!("[InternalMiner] block accepted by node");

                        // Confirm BLUE in DAG (same semantics as Stratum workers "Blocks").
                        let kaspa_api_confirm = Arc::clone(&kaspa_api_submit);
                        let metrics_confirm = Arc::clone(&metrics_submit);
                        tokio::spawn(async move {
                            for _ in 0..INTERNAL_BLOCK_CONFIRM_MAX_ATTEMPTS {
                                match kaspa_api_confirm.get_current_block_color(&hash_str).await {
                                    Ok(true) => {
                                        metrics_confirm.blocks_accepted.fetch_add(1, Ordering::Relaxed);
                                        prom::record_internal_cpu_recent_block(hash_str, nonce, bluescore);
                                        tracing::info!("[InternalMiner] block confirmed BLUE in DAG");
                                        return;
                                    }
                                    Ok(false) => {
                                        tokio::time::sleep(INTERNAL_BLOCK_CONFIRM_RETRY_DELAY).await;
                                    }
                                    Err(_) => {
                                        tokio::time::sleep(INTERNAL_BLOCK_CONFIRM_RETRY_DELAY).await;
                                    }
                                }
                            }
                            tracing::info!(
                                "[InternalMiner] block not confirmed blue after {} attempts (not counted as Blocks)",
                                INTERNAL_BLOCK_CONFIRM_MAX_ATTEMPTS
                            );
                        });
                    } else {
                        crate::block_pace::give_back(turn);
                        tracing::warn!("[InternalMiner] block rejected by node: {:?}", response.report);
                    }
                }
                Err(e) => {
                    crate::block_pace::give_back(turn);
                    tracing::warn!("[InternalMiner] submit_block failed: {e}");
                }
            }
        }
    });

    let work_publisher = Arc::clone(&work);
    let kaspa_api_templates = Arc::clone(&kaspa_api);
    let mining_address = cfg.mining_address.clone();
    let poll = cfg.template_poll_interval;
    let shutdown_flag_templates = Arc::clone(&shutdown_flag);
    let next_id = Arc::new(AtomicU64::new(0));
    let next_id_templates = Arc::clone(&next_id);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(poll);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut demand = block_when_needed().map(|every| Demand::new(every, Instant::now()));
        let mut waiting = false;
        loop {
            if shutdown_flag_templates.load(Ordering::Acquire) {
                break;
            }
            interval.tick().await;
            if shutdown_flag_templates.load(Ordering::Acquire) {
                break;
            }

            // Nothing is mined while the node fetches the chain or is alone: a block built then
            // stands on a piece of the chain that the others have left behind
            if !kaspa_api_templates.has_the_chain().await {
                if !waiting {
                    tracing::info!("[InternalMiner] waiting: the node is alone or is fetching the chain");
                    waiting = true;
                }
                work_publisher.clear();
                continue;
            }
            if waiting {
                tracing::info!("[InternalMiner] the node has the chain, mining");
                waiting = false;
            }

            match kaspa_api_templates.get_block_template(&mining_address, "internal", "").await {
                Ok(block) => {
                    if let Some(demand) = demand.as_mut()
                        && !demand.wants(block.header.direct_parents(), block.transactions.len(), Instant::now())
                    {
                        work_publisher.clear();
                        continue;
                    }
                    let id = next_id_templates.fetch_add(1, Ordering::Relaxed);
                    let header = block.header.clone();
                    let pow_state = Arc::new(kaspa_pow::State::new(&header));
                    work_publisher.publish(Work { id, block, pow_state });
                }
                Err(e) => {
                    tracing::warn!("[InternalMiner] get_block_template failed: {e}");
                }
            }
        }
    });

    let threads = cfg.threads.max(1);
    let throttle = cfg.throttle;
    let skip_pow = cfg.skip_pow;
    let found_counter = Arc::new(AtomicU64::new(0));

    for _ in 0..threads {
        let work = Arc::clone(&work);
        let submit_tx = submit_tx.clone();
        let shutdown_flag = Arc::clone(&shutdown_flag);
        let found_counter = Arc::clone(&found_counter);
        let metrics_threads = Arc::clone(&metrics);

        std::thread::spawn(move || {
            let mut last_version = 0u64;

            loop {
                if shutdown_flag.load(Ordering::Acquire) {
                    break;
                }

                let (ver, maybe_work) = work.wait_for_update(last_version, &shutdown_flag);
                last_version = ver;

                let Some(w) = maybe_work else {
                    continue;
                };

                // A random start for every template, as other miners pick theirs. Counting from a
                // fixed number would mark this miner's blocks by their small nonces, and counting on
                // across templates would give its blocks nonces close to each other.
                let mut nonce: u64 = rand::random();

                loop {
                    if shutdown_flag.load(Ordering::Acquire) {
                        return;
                    }

                    metrics_threads.hashes_tried.fetch_add(1, Ordering::Relaxed);
                    if skip_pow || w.pow_state.check_pow(nonce).0 {
                        let mut header = (*w.block.header).clone();
                        header.nonce = nonce;
                        let txs = w.block.transactions.iter().cloned().collect();
                        let mined_block = Block::from_arcs(Arc::new(header), Arc::new(txs));
                        let _ = submit_tx.send(mined_block);
                        found_counter.fetch_add(1, Ordering::Relaxed);
                        break;
                    }

                    nonce = nonce.wrapping_add(threads as u64);
                    if let Some(d) = throttle {
                        std::thread::sleep(d);
                    }

                    if shutdown_flag.load(Ordering::Acquire) {
                        return;
                    }

                    let slot = work.slot.lock();
                    if slot.version != last_version {
                        break;
                    }
                    drop(slot);
                }
            }
        });
    }

    Ok(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(number: u64) -> Vec<Hash> {
        vec![Hash::from_u64_word(number)]
    }

    #[test]
    fn a_quiet_chain_gets_a_block_now_and_then() {
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut demand = Demand::new(Duration::from_secs(60), start);
        // Nothing waits: no work, however often the template is asked for
        assert!(!demand.wants(&block(1), 1, at(0)));
        assert!(!demand.wants(&block(1), 1, at(59)));
        // The chain has stood still for a minute: one block
        assert!(demand.wants(&block(1), 1, at(60)));
        assert!(demand.wants(&block(1), 1, at(61)), "until the block is there");
        // It came: quiet again, for a minute from then
        assert!(!demand.wants(&block(2), 1, at(62)));
        assert!(!demand.wants(&block(2), 1, at(121)));
        assert!(demand.wants(&block(2), 1, at(122)));
    }

    #[test]
    fn a_payment_gets_its_block_and_the_ones_that_make_it_count() {
        let start = Instant::now();
        let mut demand = Demand::new(Duration::from_secs(60), start);
        assert!(!demand.wants(&block(1), 1, start));
        // A payment is in the template
        assert!(demand.wants(&block(1), 2, start));
        // Its block came, and nothing else waits: two more behind it, and then no more
        assert!(demand.wants(&block(2), 1, start));
        assert!(demand.wants(&block(3), 1, start));
        assert!(!demand.wants(&block(4), 1, start));
        // Payments that keep coming keep it going
        assert!(demand.wants(&block(4), 3, start));
        assert!(demand.wants(&block(5), 2, start));
        assert!(demand.wants(&block(6), 1, start));
        assert!(demand.wants(&block(7), 1, start));
        assert!(!demand.wants(&block(8), 1, start));
    }

    #[test]
    fn somebody_elses_blocks_count_too() {
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        let mut demand = Demand::new(Duration::from_secs(60), start);
        // Another miner makes blocks all the time: this one has nothing to add
        for second in 0..300 {
            assert!(!demand.wants(&block(second), 1, at(second)), "second {second}");
        }
        // It stops: a minute later this one takes over
        assert!(!demand.wants(&block(299), 1, at(358)));
        assert!(demand.wants(&block(299), 1, at(359)));
    }

    #[test]
    fn the_switch_is_off_unless_set() {
        assert_eq!(block_when_needed(), None);
    }
}
