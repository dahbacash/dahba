//! New blocks sent whole.
//!
//! A new block used to pass from one node to the next in three messages: its hash, the peer's
//! request for it, the block. Between two servers that costs nothing to speak of. A node that hides
//! its address reaches its peers through Tor, where one message takes a good part of a second to
//! cross, so its blocks reached the network most of a second after they were made, and the
//! network's blocks reached it as late. Ten blocks a second are made: two miners that each hear of
//! the other's blocks a second late build two lines of blocks side by side, the heavier of the two
//! changes all the while, and with each change the chain is another one for many seconds down from
//! its newest block. The depth of those changes goes with the square of the delay counted in blocks.
//!
//! So a block goes whole, in one message:
//! - a block this node made itself (a miner handed it in here), to every peer that knows the message;
//! - a block passed on, to the peers that asked for whole blocks. A node asks `ASKED_OF_AT_MOST` of
//!   its peers, and the rest tell it of blocks by hash as before, so a block comes whole a few
//!   times and not once from every peer.
//!
//! A block over `WHOLE_AT_MOST` bytes is told of by hash to everybody.

use crate::flow_context::FlowContext;
use kaspa_consensus_core::block::Block;
use kaspa_p2p_lib::{
    PeerKey, make_message,
    pb::{BlockMessage, InvRelayBlockMessage, RelayBlockMessage, WholeBlocksMessage, kaspad_message::Payload},
};
use parking_lot::Mutex;
use prost::Message;
use std::collections::HashSet;

/// The first protocol version whose peers know `RelayBlockMessage` and `WholeBlocksMessage`
pub const WHOLE_BLOCKS_PROTOCOL_VERSION: u32 = 13;

/// Of how many of its peers a node asks new blocks whole. Two, so that one link that stands still
/// for some seconds (a Tor circuit does) holds no block back. A block of Mainnet's is about 3 kB,
/// mostly the parents its header names, so each such peer costs about 30 kB a second.
const ASKED_OF_AT_MOST: usize = 2;

/// A block that takes more bytes than this is told of by hash, as before
const WHOLE_AT_MOST: usize = 32 * 1024;

#[derive(Default)]
pub struct WholeBlocks {
    /// The peers this node asked to send it blocks whole
    asked_of: Mutex<HashSet<PeerKey>>,
    /// The peers that asked this node to send them blocks whole
    wanted_by: Mutex<HashSet<PeerKey>>,
}

impl WholeBlocks {
    /// Whether `peer` is asked to send blocks whole: yes while fewer than `ASKED_OF_AT_MOST` are. The peer is then counted as asked
    fn asks(&self, peer: PeerKey) -> bool {
        let mut asked_of = self.asked_of.lock();
        asked_of.len() < ASKED_OF_AT_MOST && asked_of.insert(peer)
    }

    /// The connection to `peer` ended. Tells whether it was one that blocks were asked whole of
    fn left(&self, peer: PeerKey) -> bool {
        self.wanted_by.lock().remove(&peer);
        self.asked_of.lock().remove(&peer)
    }

    fn wanted_by(&self, peer: PeerKey, wanted: bool) {
        let mut wanted_by = self.wanted_by.lock();
        if wanted {
            wanted_by.insert(peer);
        } else {
            wanted_by.remove(&peer);
        }
    }
}

/// Whether a block goes whole to a peer: `own` for a block this node made, `wanted` for a peer
/// that asked for whole blocks
fn goes_whole(peer_version: u32, own: bool, wanted: bool) -> bool {
    peer_version >= WHOLE_BLOCKS_PROTOCOL_VERSION && (own || wanted)
}

impl FlowContext {
    /// Whether this node asks `peer`, a connection that just opened, to send it blocks whole. Yes
    /// for the first few peers; the peer is then counted as asked.
    pub(crate) fn asks_whole_blocks_of(&self, peer: PeerKey) -> bool {
        self.whole_blocks.asks(peer)
    }

    /// `peer` said whether it wants blocks whole
    pub(crate) fn whole_blocks_wanted_by(&self, peer: PeerKey, wanted: bool) {
        self.whole_blocks.wanted_by(peer, wanted)
    }

    /// The connection to `peer` ended. If it was one this node took whole blocks from, another
    /// peer is asked in its place.
    pub(crate) async fn whole_blocks_peer_left(&self, peer: PeerKey) {
        if !self.whole_blocks.left(peer) {
            return;
        }
        for other in self.hub().peers_from_version(WHOLE_BLOCKS_PROTOCOL_VERSION) {
            if other == peer || !self.whole_blocks.asks(other) {
                continue;
            }
            let asked = self.hub().send(other, make_message!(Payload::WholeBlocks, WholeBlocksMessage { wanted: true })).await;
            if matches!(asked, Ok(true)) {
                return;
            }
            self.whole_blocks.left(other);
        }
    }

    /// Tells the peers of a new block, except `from`, the peer it came from: whole to those that
    /// take it whole, by hash to the rest. `own`: this node made the block.
    pub async fn tell_of_block(&self, block: &Block, own: bool, from: Option<PeerKey>) {
        let by_hash = make_message!(Payload::InvRelayBlock, InvRelayBlockMessage { hash: Some(block.hash().into()) });
        let whole: BlockMessage = block.into();
        if whole.encoded_len() > WHOLE_AT_MOST {
            return self.hub().broadcast(by_hash, from).await;
        }
        let whole = make_message!(Payload::RelayBlock, RelayBlockMessage { block: Some(whole) });
        let wanted_by = self.whole_blocks.wanted_by.lock().clone();
        self.hub()
            .broadcast_each(from, |peer| {
                let goes_whole = goes_whole(peer.properties().protocol_version, own, wanted_by.contains(&peer.key()));
                Some(if goes_whole { whole.clone() } else { by_hash.clone() })
            })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(number: u8) -> PeerKey {
        PeerKey::new(
            kaspa_utils::networking::PeerId::from(uuid::Uuid::from_bytes([number; 16])),
            std::net::IpAddr::from(std::net::Ipv4Addr::new(10, 0, 0, number)).into(),
        )
    }

    #[test]
    fn a_node_asks_a_few_peers_for_whole_blocks_and_another_when_one_of_them_leaves() {
        let whole = WholeBlocks::default();
        let peers: Vec<_> = (1..=ASKED_OF_AT_MOST as u8 + 2).map(peer).collect();
        let asked: Vec<_> = peers.iter().map(|peer| whole.asks(*peer)).collect();
        assert_eq!(asked.iter().filter(|asked| **asked).count(), ASKED_OF_AT_MOST);
        assert!(asked[..ASKED_OF_AT_MOST].iter().all(|asked| *asked), "the first peers are the ones asked");
        // A peer is not asked twice
        assert!(!whole.asks(peers[0]));

        // A peer that was not asked leaves: nothing changes
        assert!(!whole.left(peers[ASKED_OF_AT_MOST]));
        assert!(!whole.asks(peers[ASKED_OF_AT_MOST + 1]));
        // One that was asked leaves: its place is free for one other peer
        assert!(whole.left(peers[0]));
        assert!(whole.asks(peers[ASKED_OF_AT_MOST + 1]));
        assert!(!whole.asks(peers[ASKED_OF_AT_MOST]));
    }

    #[test]
    fn a_peer_that_left_is_no_longer_sent_whole_blocks() {
        let whole = WholeBlocks::default();
        whole.wanted_by(peer(1), true);
        whole.wanted_by(peer(2), true);
        whole.wanted_by(peer(2), false);
        assert!(whole.wanted_by.lock().contains(&peer(1)) && !whole.wanted_by.lock().contains(&peer(2)));
        whole.left(peer(1));
        assert!(whole.wanted_by.lock().is_empty());
    }

    #[test]
    fn a_block_goes_whole_to_peers_that_know_the_message_and_asked_or_when_it_is_the_nodes_own() {
        let (knows, older) = (WHOLE_BLOCKS_PROTOCOL_VERSION, WHOLE_BLOCKS_PROTOCOL_VERSION - 1);
        // A block passed on: to the peers that asked
        assert!(goes_whole(knows, false, true));
        assert!(!goes_whole(knows, false, false));
        // The node's own block: to every peer that knows the message
        assert!(goes_whole(knows, true, false));
        // A peer of an earlier version would close the connection on a message it has no name for
        assert!(!goes_whole(older, true, true));
        assert!(!goes_whole(older, false, true));
    }
}
