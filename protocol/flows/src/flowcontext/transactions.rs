use super::process_queue::ProcessQueue;
use itertools::Itertools;
use kaspa_consensus_core::tx::TransactionId;
use kaspa_core::debug;
use kaspa_p2p_lib::{
    Hub, make_message,
    pb::{InvTransactionsMessage, KaspadMessage, kaspad_message::Payload},
};
use std::time::{Duration, Instant};

/// Interval between mempool scanning tasks (in seconds)
const SCANNING_TASK_INTERVAL: u64 = 10;
const REBROADCAST_FREQUENCY: u64 = 3;
/// For how long after transaction ids went out the next ones are gathered into one message.
///
/// It was 500 ms, and a call with nothing to send counted as a broadcast too. Every new block
/// makes such a call, ten a second, so the clock was always running and every transaction
/// waited for it: 0.3 s on average and up to 0.6 s at each node it passed, before a miner
/// could put it in a block (measured on Mainnet on December 10 2026: a payment took up to 1.4 s
/// to be in a block, on a chain that makes ten a second). Now a transaction that comes when
/// none went out in the last 100 ms goes at once, and one that comes sooner goes with the next
/// block, 100 ms later at most.
const BROADCAST_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const MAX_INV_PER_TX_INV_MSG: usize = 131_072;

pub struct TransactionsSpread {
    hub: Hub,
    last_scanning_time: Instant,
    scanning_task_running: bool,
    scanning_job_count: u64,
    transaction_ids: ProcessQueue<TransactionId>,
    last_broadcast_time: Instant,
}

impl TransactionsSpread {
    pub fn new(hub: Hub) -> Self {
        Self {
            hub,
            last_scanning_time: Instant::now(),
            scanning_task_running: false,
            scanning_job_count: 0,
            transaction_ids: ProcessQueue::new(),
            last_broadcast_time: Instant::now(),
        }
    }

    /// Returns true if the time has come for running the task of scanning mempool transactions
    /// and if so, mark the task as running.
    pub fn should_run_mempool_scanning_task(&mut self) -> bool {
        let now = Instant::now();

        #[allow(clippy::arithmetic_side_effects, reason = "ARITH-SAFETY(TIMESTAMP): `SCANNING_TASK_INTERVAL` is small enough.")]
        if self.scanning_task_running || now < self.last_scanning_time + Duration::from_secs(SCANNING_TASK_INTERVAL) {
            return false;
        }
        let delta = now.checked_duration_since(self.last_scanning_time).expect("verified above");
        // Keep the launching times aligned to exact intervals. Note that `delta=10.1` seconds will result in
        // adding 10 seconds to last scan time, while `delta=11` will result in adding 20 (assuming scanning
        // interval is 10 seconds).
        let delta = Duration::from_secs(delta.as_secs().next_multiple_of(SCANNING_TASK_INTERVAL));

        #[allow(clippy::arithmetic_side_effects, reason = "ARITH-SAFETY(TIMESTAMP): `delta` is small enough.")]
        {
            self.last_scanning_time += delta;
        }

        #[allow(clippy::arithmetic_side_effects, reason = "ARITH-SAFETY(COUNTER)")]
        {
            self.scanning_job_count += 1;
        }
        self.scanning_task_running = true;
        true
    }

    /// Returns true if the time for a rebroadcast of the mempool high priority transactions has come.
    pub fn should_rebroadcast(&self) -> bool {
        self.scanning_job_count.is_multiple_of(REBROADCAST_FREQUENCY)
    }

    pub fn mempool_scanning_job_count(&self) -> u64 {
        self.scanning_job_count
    }

    pub fn mempool_scanning_is_done(&mut self) {
        assert!(self.scanning_task_running, "no stop without a matching start");
        self.scanning_task_running = false;
    }

    /// Add the given transactions IDs to a set of IDs to broadcast. The IDs will be broadcasted to all peers
    /// within transaction Inv messages.
    ///
    /// The broadcast itself may happen only during a subsequent call to this function since it is done at most
    /// every `BROADCAST_INTERVAL` milliseconds or when the queue length is larger than the Inv message
    /// capacity. A call with nothing to send is not a broadcast: it sends what is held, if its time has come.
    ///
    /// _GO-KASPAD: EnqueueTransactionIDsForPropagation_
    pub async fn broadcast_transactions<I: IntoIterator<Item = TransactionId>>(&mut self, transaction_ids: I, should_throttle: bool) {
        self.transaction_ids.enqueue_chunk(transaction_ids);
        if self.transaction_ids.is_empty() {
            return;
        }

        let now = Instant::now();

        #[allow(clippy::arithmetic_side_effects, reason = "ARITH-SAFETY(TIMESTAMP)")]
        if now < self.last_broadcast_time + BROADCAST_INTERVAL && self.transaction_ids.len() < MAX_INV_PER_TX_INV_MSG {
            return;
        }

        while !self.transaction_ids.is_empty() {
            let ids = self.transaction_ids.dequeue_chunk(MAX_INV_PER_TX_INV_MSG).map(|x| x.into()).collect_vec();
            debug!("Transaction propagation: broadcasting {} transactions", ids.len());
            let msg = make_message!(Payload::InvTransactions, InvTransactionsMessage { ids });
            self.broadcast(msg, should_throttle).await;
        }

        self.last_broadcast_time = Instant::now();
    }

    async fn broadcast(&self, msg: KaspadMessage, should_throttle: bool) {
        if should_throttle {
            // TODO: Figure out a better number
            self.hub.broadcast_to_some_peers(msg, 8).await
        } else {
            self.hub.broadcast(msg, None).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_hashes::Hash;

    #[tokio::test]
    async fn a_transaction_goes_at_once_unless_one_just_went() {
        let mut spread = TransactionsSpread::new(Hub::new());
        let id = |n: u64| Hash::from_u64_word(n);
        tokio::time::sleep(BROADCAST_INTERVAL).await;

        // A new block's call, with nothing to send, is no broadcast: the transaction after it goes at once
        spread.broadcast_transactions([], false).await;
        spread.broadcast_transactions([id(1)], false).await;
        assert!(spread.transaction_ids.is_empty(), "held, though nothing went out before it");

        // One that comes right after is held, and goes with the first call once the interval is over
        spread.broadcast_transactions([id(2)], false).await;
        assert_eq!(spread.transaction_ids.len(), 1);
        spread.broadcast_transactions([], false).await;
        assert_eq!(spread.transaction_ids.len(), 1);
        tokio::time::sleep(BROADCAST_INTERVAL).await;
        spread.broadcast_transactions([], false).await;
        assert!(spread.transaction_ids.is_empty());
    }
}
