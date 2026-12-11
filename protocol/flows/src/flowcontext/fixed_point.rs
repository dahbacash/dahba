//! The node's part in the fixed points (see `kaspa_consensus_core::fixed_point`): every node takes
//! them and passes them on, and the one node that holds the key signs them.

use crate::flow_context::FlowContext;
use kaspa_consensus_core::fixed_point::{FixedPoint, FixedPointSigning};
use kaspa_core::{info, task::tick::TickReason, time::unix_now, warn};
use kaspa_hashes::Hash;
use kaspa_p2p_lib::{
    PeerKey,
    common::ProtocolError,
    make_message,
    pb::{FixedPointMessage, kaspad_message::Payload},
};
use std::time::Duration;

/// The first protocol version whose peers know the message
pub const FIXED_POINT_PROTOCOL_VERSION: u32 = 12;

/// How old the block is that the signing node signs, in seconds: a block of its chain with this
/// many seconds of blocks on top.
///
/// The newest blocks of the chain change places while the miners' blocks cross each other, and a
/// block that is signed no longer does: it is signed once the chain has left it alone. Measured
/// on the main network over half an hour, with new blocks crossing a link whole (protocol 13):
/// the deepest change took 43 blocks off the chain, four seconds, and one in a hundred took more
/// than 21. Ten seconds is more than twice the deepest. Where the chain would still change
/// under a block of that age, the nodes go with the signed one: that is what a fixed point is,
/// and no block or payment is lost by it (the blocks of the other side are joined as any are).
///
/// It was 60 while a new block took three messages to cross a link and the chain changed up to
/// 40 seconds deep.
pub const FIXED_POINT_AGE: u64 = 10;

/// How often the signing node signs. With the age above, a block is under a fixed point twelve
/// seconds after it was made, and whoever waits for that (a payout to another chain, an
/// exchange's deposit) waits that long. A message is 104 bytes to each peer.
pub const FIXED_POINT_EVERY: Duration = Duration::from_secs(2);

impl FlowContext {
    /// A fixed point that a peer sent (`from`) or that this node signed. If the network's key
    /// signed it and it is newer than the one held, it is kept, the search for the chain holds to
    /// it from its next run, and the other peers are told. Says whether it was kept; errs if the
    /// signature is not the key's.
    pub async fn take_fixed_point(&self, point: FixedPoint, from: Option<PeerKey>) -> Result<bool, ProtocolError> {
        // A network without a key listens to no such message
        let Some(key) = self.config.params.fixed_point_key else { return Ok(false) };
        if self.config.fixed_point.newest().is_some_and(|held| held.serial >= point.serial) {
            return Ok(false);
        }
        if !point.is_signed_by(&key, self.config.params.genesis.hash) {
            return Err(ProtocolError::Other("a fixed point that the network's key did not sign"));
        }
        let before = self.config.fixed_point.newest();
        if !self.config.fixed_point.take(point) {
            return Ok(false);
        }
        // Said when the fixed points end or start, and not each one in between
        match (before.is_none_or(|before| before.is_off()), point.is_off()) {
            (false, true) => info!("The network's key ended the fixed points: no block is held final beyond finality"),
            (true, false) => info!("The network's key holds block {} final, and newer ones as it signs them", point.block),
            _ => {}
        }
        let message = make_message!(Payload::FixedPoint, FixedPointMessage::from(&point));
        self.hub().broadcast_from_version(message, FIXED_POINT_PROTOCOL_VERSION, from).await;
        Ok(true)
    }

    /// On the node that holds the key: signs a fixed point now and then, for as long as the node runs
    pub(crate) fn start_fixed_point_signing(&self) {
        let Some(signing) = self.config.fixed_point_signing.clone() else { return };
        match (self.config.params.fixed_point_key, FixedPoint::public_key(&signing.secret)) {
            (Some(key), Ok(own)) if key == own => {}
            _ => {
                warn!("This node was given a key to sign fixed points with that is not the network's. It signs nothing.");
                return;
            }
        }
        info!("This node signs the network's fixed points{}", if signing.off { " (off: it signs that no block is held final)" } else { "" });
        let ctx = self.clone();
        tokio::spawn(async move {
            loop {
                // A node that was started again signs as soon as it has the chain, and one started to
                // end the fixed points ends them at once
                if let TickReason::Shutdown = ctx.tick_service.tick(FIXED_POINT_EVERY).await {
                    return;
                }
                ctx.sign_fixed_point(&signing).await;
            }
        });
    }

    async fn sign_fixed_point(&self, signing: &FixedPointSigning) {
        let held = self.config.fixed_point.newest();
        let block = if signing.off {
            if held.is_some_and(|held| held.is_off()) {
                return;
            }
            None
        } else {
            match self.block_to_fix(held.filter(|held| !held.is_off()).map(|held| held.block)).await {
                Some(block) => Some(block),
                None => return,
            }
        };
        // The time, and in any case above the one held
        let serial = unix_now().max(held.map_or(0, |held| held.serial + 1));
        let point = match FixedPoint::sign(&signing.secret, self.config.params.genesis.hash, serial, block) {
            Ok(point) => point,
            Err(err) => return warn!("No fixed point could be signed: {err}"),
        };
        if let Err(err) = self.take_fixed_point(point, None).await {
            warn!("This node's own fixed point was not taken: {err}");
        }
    }

    /// The block the signing node signs next: the block of its chain that has `FIXED_POINT_AGE`
    /// seconds of blocks on top. None while there is nothing to sign: the node is still fetching
    /// the chain, the chain is shorter than that, the block is the one held already, or the held
    /// one is not on this node's chain (which is said, and needs a person).
    async fn block_to_fix(&self, held: Option<Hash>) -> Option<Hash> {
        if self.is_ibd_running() {
            return None;
        }
        let session = self.consensus().session().await;
        if !self.is_nearly_synced(&session).await {
            return None;
        }
        let depth = FIXED_POINT_AGE * self.config.bps();
        session
            .spawn_blocking(move |consensus| {
                let sink = consensus.get_sink();
                let top = consensus.get_ghostdag_data(sink).ok()?.blue_score;
                let mut block = sink;
                loop {
                    let data = consensus.get_ghostdag_data(block).ok()?;
                    if top.saturating_sub(data.blue_score) >= depth {
                        break;
                    }
                    if data.blue_score == 0 {
                        // The first block: the chain is shorter than the depth
                        return None;
                    }
                    block = data.selected_parent;
                }
                match held {
                    Some(held) if held == block => None,
                    // Only ever forward along one chain. (An error: the node no longer has the held block.)
                    Some(held) if consensus.is_chain_ancestor_of(held, block).is_ok_and(|is| !is) => {
                        warn!(
                            "The fixed point {} that was signed last is not on this node's chain under block {}. Nothing is signed until it is.",
                            held, block
                        );
                        None
                    }
                    _ => Some(block),
                }
            })
            .await
    }
}
