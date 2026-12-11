//! The payments an app handed to the node, until its wallet reads them itself.
//!
//! The chain takes a payment in within a second. The wallet reads the chain some seconds behind
//! its newest block (see `Pace`): a block it has read cannot be taken back out of what it knows,
//! and the newest ones still change places. So the screen that sent a payment is not told by the
//! wallet's reading that the payment is done, but by the node, which says what its newest state
//! takes in as it takes it in (`AcceptedTransactions`). The app asks the node for what
//! [`Handed::asks`] names, and gives what it is told to [`Handed::hears`].
//!
//! A node of before that message is asked what every new block of the chain took in
//! (`VirtualChainChanged` with the accepted transactions). That names a payment only once a block
//! is built on top of the block that holds it: a block later at best, and about a second later
//! while two miners hear of each other's blocks slowly (measured on December 10 2026: 0.65 to
//! 1.3 s after the balance of the receiver had it).

use kaspa_consensus_core::tx::TransactionId;
use kaspa_notify::scope::{AcceptedTransactionsScope, Scope, VirtualChainChangedScope};
use kaspa_rpc_core::Notification;
use std::{collections::VecDeque, time::Duration};
use web_time::Instant;

/// How long a payment that was handed to the node is looked for in what the node tells. One the
/// chain took in while the node could not be heard is shown when the wallet reads it, as any is.
const WAITS: Duration = Duration::from_secs(60);
/// How many payments the chain took in are remembered for the screens
const KEPT: usize = 32;
/// The node's API version and revision from which it tells of a transaction as its newest state
/// takes it in (`RPC_API_REVISION`). A node of before hangs up at a question it does not know.
const TELLS_AT_ONCE_SINCE: (u16, u16) = (1, 6);

#[derive(Default)]
pub struct Handed {
    /// Handed to the node and not seen in the chain yet, and when
    waiting: Vec<(TransactionId, Instant)>,
    /// Seen in the chain, the newest last
    landed: VecDeque<TransactionId>,
}

impl Handed {
    /// What to ask a node to tell, by the API version and revision it says (`get_server_info`):
    /// asked for with `start_notify`, and no longer with `stop_notify` of the same
    pub fn asks(node: Option<(u16, u16)>) -> Scope {
        if node.is_some_and(|node| node >= TELLS_AT_ONCE_SINCE) {
            Scope::AcceptedTransactions(AcceptedTransactionsScope {})
        } else {
            Scope::VirtualChainChanged(VirtualChainChangedScope::new(true))
        }
    }

    /// Takes a message of the node's. Whether a payment waited for was among what it took in.
    pub fn hears(&mut self, told: &Notification) -> bool {
        match told {
            Notification::AcceptedTransactions(told) => self.took_in(told.accepted_transaction_ids.iter().copied()),
            Notification::VirtualChainChanged(told) => {
                self.took_in(told.accepted_transaction_ids.iter().flat_map(|block| block.accepted_transaction_ids.iter().copied()))
            }
            _ => false,
        }
    }

    /// A payment was handed to the node
    pub fn handed(&mut self, id: TransactionId, now: Instant) {
        self.waiting.push((id, now));
    }

    /// Whether a payment is waited for. What was handed to the node too long ago is given up
    /// here: the wallet's reading shows it.
    pub fn is_waiting(&mut self, now: Instant) -> bool {
        self.waiting.retain(|(_, since)| now.saturating_duration_since(*since) < WAITS);
        !self.waiting.is_empty()
    }

    /// Takes what the chain took in. Whether a payment waited for was among it.
    pub fn took_in(&mut self, accepted: impl IntoIterator<Item = TransactionId>) -> bool {
        let mut any = false;
        for id in accepted {
            if self.waiting.is_empty() {
                break;
            }
            if let Some(at) = self.waiting.iter().position(|(waiting, _)| *waiting == id) {
                self.waiting.swap_remove(at);
                self.landed.push_back(id);
                any = true;
            }
        }
        while self.landed.len() > KEPT {
            self.landed.pop_front();
        }
        any
    }

    /// The payments the chain took in, as the screens name them, the newest last
    pub fn landed(&self) -> Vec<String> {
        self.landed.iter().map(ToString::to_string).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_hashes::Hash;

    #[test]
    fn a_payment_has_landed_once_the_chain_took_it_in() {
        let id = |n: u64| Hash::from_u64_word(n);
        let start = Instant::now();
        let mut handed = Handed::default();
        assert!(!handed.is_waiting(start) && handed.landed().is_empty());
        // Nothing is waited for: whatever the chain takes in is nobody's here
        assert!(!handed.took_in([id(1), id(2)]));

        handed.handed(id(1), start);
        handed.handed(id(2), start);
        assert!(handed.is_waiting(start));
        assert!(!handed.took_in([id(7), id(8)]), "other people's payments");
        assert!(handed.took_in([id(7), id(2)]));
        assert_eq!(handed.landed(), [id(2).to_string()]);
        assert!(!handed.took_in([id(2)]), "told once");
        assert!(handed.is_waiting(start + Duration::from_secs(59)), "the other is still waited for");
        // One the node never told of is given up, and the wallet's reading shows it
        assert!(!handed.is_waiting(start + Duration::from_secs(60)));
        assert!(!handed.took_in([id(1)]));

        // Told by a node either way
        handed.handed(id(3), start);
        handed.handed(id(4), start);
        let at_once = kaspa_rpc_core::AcceptedTransactionsNotification { accepted_transaction_ids: vec![id(3)].into() };
        assert!(handed.hears(&Notification::AcceptedTransactions(at_once)));
        let by_block = kaspa_rpc_core::VirtualChainChangedNotification {
            removed_chain_block_hashes: vec![].into(),
            added_chain_block_hashes: vec![id(9)].into(),
            accepted_transaction_ids: vec![kaspa_rpc_core::RpcAcceptedTransactionIds {
                accepting_block_hash: id(9),
                accepted_transaction_ids: vec![id(4)],
            }]
            .into(),
        };
        assert!(handed.hears(&Notification::VirtualChainChanged(by_block)));
        assert_eq!(handed.landed(), [id(2), id(3), id(4)].map(|id| id.to_string()));
        assert!(matches!(Handed::asks(None), Scope::VirtualChainChanged(_)));
        assert!(matches!(Handed::asks(Some((1, 5))), Scope::VirtualChainChanged(_)));
        assert!(matches!(Handed::asks(Some((1, 6))), Scope::AcceptedTransactions(_)));

        // The oldest are forgotten
        for n in 100..140 {
            handed.handed(id(n), start);
            assert!(handed.took_in([id(n)]));
        }
        assert_eq!(handed.landed().len(), KEPT);
        assert_eq!(handed.landed().last(), Some(&id(139).to_string()));
    }
}
