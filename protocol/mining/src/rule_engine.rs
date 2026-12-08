use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use kaspa_consensus_core::{
    api::counters::ProcessingCounters,
    config::Config,
    daa_score_timestamp::DaaScoreTimestamp,
    mining_rules::MiningRules,
    network::NetworkType::{Mainnet, Testnet},
};
use kaspa_consensusmanager::ConsensusManager;
use kaspa_core::{
    task::{
        service::{AsyncService, AsyncServiceFuture},
        tick::{TickReason, TickService},
    },
    time::unix_now,
    trace,
};
use kaspa_p2p_lib::Hub;

use crate::rules::{ExtraData, mining_rule::MiningRule, sync_rate_rule::SyncRateRule};

const RULE_ENGINE: &str = "mining-rule-engine";
pub const SNAPSHOT_INTERVAL: u64 = 10;
/// How far behind a node may know itself to be, in milliseconds, and still hand out blocks to mine
/// and call itself synced
pub const BEHIND: u64 = 30_000;

/// Whether a node knows that it is behind the network: it has been taking a longer chain from a peer
/// for more than [`BEHIND`] (`catching_up_since`, in Unix milliseconds, 0 for not at all), or it has
/// headers that are more than [`BEHIND`] worth of blocks past the block it has validated up to.
///
/// The age of the newest block says nothing here, and is not asked: when nobody mines for a while
/// every node's newest block is old, and a node that then refused to mine would keep the network
/// stopped. This asks only for what shows that others are ahead.
pub fn knows_it_is_behind(catching_up_since: u64, now: u64, headers_ahead: u64, blocks_per_second: u64) -> bool {
    let catching_up = catching_up_since != 0 && now.saturating_sub(catching_up_since) > BEHIND;
    catching_up || headers_ahead > (BEHIND / 1000).saturating_mul(blocks_per_second)
}

#[derive(Clone)]
pub struct MiningRuleEngine {
    config: Arc<Config>,
    processing_counters: Arc<ProcessingCounters>,
    tick_service: Arc<TickService>,
    // Sync Rate Rule: Allow mining if sync rate is below threshold AND finality point is "recent" (defined below)
    use_sync_rate_rule: Arc<AtomicBool>,
    consensus_manager: Arc<ConsensusManager>,
    hub: Hub,
    mining_rules: Arc<MiningRules>,
    rules: Vec<Arc<dyn MiningRule>>,
    /// When the node began to take a longer chain from a peer (Unix milliseconds), 0 while it does not
    catching_up_since: Arc<AtomicU64>,
    /// By how many blocks the newest header the node knows is past the block it has validated up
    /// to, as of the last look (every [`SNAPSHOT_INTERVAL`] seconds)
    headers_ahead: Arc<AtomicU64>,
}

impl MiningRuleEngine {
    pub async fn worker(self: &Arc<MiningRuleEngine>) {
        let mut last_snapshot = self.processing_counters.snapshot();
        let mut last_log_time = Instant::now();
        loop {
            // START: Sync monitor
            if let TickReason::Shutdown = self.tick_service.tick(Duration::from_secs(SNAPSHOT_INTERVAL)).await {
                // Let the system print final logs before exiting
                tokio::time::sleep(Duration::from_millis(500)).await;
                break;
            }

            let now = Instant::now();
            let elapsed_time = now.saturating_duration_since(last_log_time);
            if elapsed_time.as_secs() == 0 {
                continue;
            }

            let snapshot = self.processing_counters.snapshot();

            // Subtract the snapshots
            let delta = &snapshot - &last_snapshot;

            if elapsed_time.as_secs() > 0 {
                let session = self.consensus_manager.consensus().unguarded_session();

                // How far the headers are ahead of what is validated. On a node that keeps up the two
                // are the same block or neighbors
                let sink = session.async_get_sink_daa_score_timestamp().await;
                let newest_header = session.async_get_headers_selected_tip().await;
                let ahead = match session.async_get_header(newest_header).await {
                    Ok(header) => header.daa_score.saturating_sub(sink.daa_score),
                    Err(_) => 0,
                };
                self.headers_ahead.store(ahead, Ordering::Relaxed);

                let finality_point = session.async_finality_point().await;
                let finality_point_timestamp = session.async_get_header(finality_point).await.unwrap().timestamp;

                let extra_data = ExtraData {
                    finality_point_timestamp,
                    target_time_per_block: self.config.target_time_per_block(),
                    has_sufficient_peer_connectivity: self.has_sufficient_peer_connectivity(),
                    finality_duration: self.config.finality_duration_in_milliseconds(),
                    elapsed_time,
                };

                trace!("Current Mining Rule: {:?}", self.mining_rules);

                // Check for all the rules
                for rule in &self.rules {
                    rule.check_rule(&delta, &extra_data);
                }
            }

            last_snapshot = snapshot;
            last_log_time = now;
        }
    }

    pub fn new(
        consensus_manager: Arc<ConsensusManager>,
        config: Arc<Config>,
        processing_counters: Arc<ProcessingCounters>,
        tick_service: Arc<TickService>,
        hub: Hub,
        mining_rules: Arc<MiningRules>,
    ) -> Self {
        let use_sync_rate_rule = Arc::new(AtomicBool::new(false));
        let rules: Vec<Arc<dyn MiningRule + 'static>> = vec![Arc::new(SyncRateRule::new(use_sync_rate_rule.clone()))];

        Self {
            consensus_manager,
            config,
            processing_counters,
            tick_service,
            hub,
            use_sync_rate_rule,
            mining_rules,
            rules,
            catching_up_since: Default::default(),
            headers_ahead: Default::default(),
        }
    }

    pub fn should_mine(&self, sink_daa_score_timestamp: DaaScoreTimestamp) -> bool {
        if !self.has_sufficient_peer_connectivity() {
            return false;
        }

        let is_nearly_synced = self.is_nearly_synced(sink_daa_score_timestamp);

        is_nearly_synced || self.use_sync_rate_rule.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Where the flows write down when the node began to take a longer chain from a peer (Unix
    /// milliseconds), and 0 when it is done
    pub fn catching_up_since(&self) -> Arc<AtomicU64> {
        self.catching_up_since.clone()
    }

    /// Whether the node knows that it is behind the network (see [`knows_it_is_behind`]). Such a
    /// node hands out no blocks to mine and does not call itself synced, whatever the age of its
    /// newest block: a block mined on what it has would stand beside the network's chain
    pub fn knows_it_is_behind(&self) -> bool {
        knows_it_is_behind(
            self.catching_up_since.load(Ordering::Relaxed),
            unix_now(),
            self.headers_ahead.load(Ordering::Relaxed),
            self.config.bps(),
        )
    }

    /// In non-mining contexts, we consider the node synced if the sink is recent and it is connected
    /// to a peer
    pub fn is_sink_recent_and_connected(&self, sink_daa_score_timestamp: DaaScoreTimestamp) -> bool {
        self.has_sufficient_peer_connectivity() && self.is_nearly_synced(sink_daa_score_timestamp)
    }

    /// Returns whether the sink timestamp is recent enough and the node is considered synced or nearly synced.
    ///
    /// This info is used to determine if it's ok to use a block template from this node for mining purposes.
    pub fn is_nearly_synced(&self, sink_daa_score_timestamp: DaaScoreTimestamp) -> bool {
        let sink_timestamp = sink_daa_score_timestamp.timestamp;

        // We consider the node close to being synced if the sink (virtual selected parent) block
        // timestamp is within a quarter of the DAA window duration far in the past. Blocks mined over such DAG state would
        // enter the DAA window of fully-synced nodes and thus contribute to overall network difficulty
        let synced_threshold = self.config.expected_difficulty_window_duration_in_milliseconds() / 4;

        // Roughly 10mins in all networks
        unix_now() < sink_timestamp.saturating_add(synced_threshold)
    }

    fn has_sufficient_peer_connectivity(&self) -> bool {
        // Other network types can be used in an isolated environment without peers
        !matches!(self.config.net.network_type, Mainnet | Testnet) || self.hub.has_peers()
    }
}

impl AsyncService for MiningRuleEngine {
    fn ident(self: Arc<Self>) -> &'static str {
        RULE_ENGINE
    }

    fn start(self: Arc<Self>) -> AsyncServiceFuture {
        Box::pin(async move {
            self.worker().await;
            Ok(())
        })
    }

    fn signal_exit(self: Arc<Self>) {
        trace!("sending an exit signal to {}", RULE_ENGINE);
    }

    fn stop(self: Arc<Self>) -> AsyncServiceFuture {
        Box::pin(async move {
            trace!("{} stopped", RULE_ENGINE);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_knows_it_is_behind_by_what_others_have() {
        let now = 1_000_000_000;
        // Keeping up: no longer chain being taken, headers and blocks level
        assert!(!knows_it_is_behind(0, now, 0, 10));
        assert!(!knows_it_is_behind(0, now, 300, 10));
        // A short catching up is what every node does all day
        assert!(!knows_it_is_behind(now - BEHIND, now, 0, 10));
        // A long one: the peer's chain is longer and this node is not on it yet
        assert!(knows_it_is_behind(now - BEHIND - 1, now, 0, 10));
        // Headers far past what is validated: the node is short of processor, not of blocks
        assert!(knows_it_is_behind(0, now, 301, 10));
        // A clock that went back does not make a node behind
        assert!(!knows_it_is_behind(now + 5_000, now, 0, 10));
    }
}
