use crate::{
    flow_context::{BlockLogEvent, FlowContext, RequestScope},
    flow_trait::Flow,
    flowcontext::orphans::OrphanOutput,
};
use kaspa_consensus_core::{
    BlueWorkType, api::BlockValidationFutures, block::Block, blockstatus::BlockStatus, errors::block::RuleError,
};
use kaspa_consensusmanager::{BlockProcessingBatch, ConsensusProxy};
use kaspa_core::debug;
use kaspa_hashes::Hash;
use kaspa_p2p_lib::{
    IncomingRoute, Router, SharedIncomingRoute,
    common::ProtocolError,
    dequeue_with_timeout, make_message, make_request,
    pb::{InvRelayBlockMessage, RequestBlockLocatorMessage, RequestRelayBlocksMessage, kaspad_message::Payload},
};
use kaspa_utils::channel::{JobSender, JobTrySendError as TrySendError};
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};

/// The most blocks one link fetches one at a time on the way down from a block whose parents are
/// missing here, counting those fetched and those known to be still missing. A wider gap is
/// fetched in bulk from the same peer (`fetches_the_gap_in_bulk`).
///
/// One at a time, a block costs one question and one answer, and the link looks at nothing else
/// until the last missing parent is in: what it is told of new blocks meanwhile is dropped. That
/// suits the block or two a node misses now and then. A node that was stopped for some seconds
/// misses hundreds, and on a slow link they come slower than new ones are made: the gap never
/// closes, the node hears of no new block and starts no fetching of the chain either
const ONE_AT_A_TIME_AT_MOST: usize = 32;

/// Whether a gap is fetched in bulk and no longer one block at a time: `fetched` blocks have come
/// for it one at a time and `missing` more are known to be missing
fn fetches_the_gap_in_bulk(fetched: usize, missing: usize) -> bool {
    fetched.saturating_add(missing) > ONE_AT_A_TIME_AT_MOST
}

/// What one link is fetching one block at a time
#[derive(Default)]
struct Gap {
    /// How many blocks have come for it
    fetched: usize,
    /// The block with the most work among those whose missing parents are being fetched
    newest: Option<Block>,
}

impl Gap {
    fn is_above(&mut self, block: Block) {
        if self.newest.as_ref().is_none_or(|newest| block.header.blue_work > newest.header.blue_work) {
            self.newest = Some(block);
        }
    }
}

/// Whether the chain under a relayed block is fetched from the peer that sent it, when the block
/// cannot be joined to what this node has parent by parent: when the block stands for more work
/// than this node's own newest block does, or when this node is not on the chain of the fixed
/// point it was told (`on_the_fixed_chain`, see `kaspa_consensus_core::fixed_point`).
///
/// A block with less work, come to a node that is on the network's chain, is the end of a side
/// branch: the blocks of a miner that went on alone, which the nodes that were there keep beside
/// their chain and pass on. Nothing is gained by fetching it. And the peer cannot hand over a long
/// one in the one answer this node would ask for: it refuses and closes the connection, so a node
/// that was not there when the branch began would be cut off from its peers each time the lone
/// miner found a block. A node that is itself behind, or on the lesser branch, is soon sent a
/// block of the greater chain, and fetches that.
///
/// The lone miner's own node is the other way round. Its branch may stand for more work than the
/// network's chain, and it is the network's chain it has to come over to: it is not on the chain
/// of the fixed point, so it fetches whatever it is sent.
fn fetches_the_chain_under(block: BlueWorkType, own_newest: BlueWorkType, on_the_fixed_chain: bool) -> bool {
    block > own_newest || !on_the_fixed_chain
}

pub struct RelayInvMessage {
    hash: Hash,

    /// Indicates whether this inv is an orphan root of a previously relayed descendent
    /// (i.e. this inv was indirectly queued)
    is_orphan_root: bool,

    /// Indicates whether this inv is already known to be within orphan resolution range
    known_within_range: bool,

    /// The block itself, when the peer sent it whole: it is not asked for
    block: Option<Block>,
}

/// Encapsulates an incoming invs route which also receives data locally
pub struct TwoWayIncomingRoute {
    incoming_route: SharedIncomingRoute,
    indirect_invs: VecDeque<RelayInvMessage>,
    /// The hashes in `indirect_invs`. A missing block is named by each of its children, and again
    /// each time one of those is told of: it waits here once
    waiting: HashSet<Hash>,
}

impl TwoWayIncomingRoute {
    pub fn new(incoming_route: SharedIncomingRoute) -> Self {
        Self { incoming_route, indirect_invs: VecDeque::new(), waiting: HashSet::new() }
    }

    pub fn enqueue_indirect_invs<I: IntoIterator<Item = Hash>>(&mut self, iter: I, known_within_range: bool) {
        // All indirect invs are orphan roots; not all are known to be within orphan resolution range
        for hash in iter {
            if self.waiting.insert(hash) {
                self.indirect_invs.push_back(RelayInvMessage { hash, is_orphan_root: true, known_within_range, block: None });
            }
        }
    }

    /// How many missing blocks wait to be asked for
    pub fn missing(&self) -> usize {
        self.indirect_invs.len()
    }

    /// Lets go of the missing blocks that wait to be asked for
    pub fn forget_missing(&mut self) {
        self.indirect_invs.clear();
        self.waiting.clear();
    }

    pub async fn dequeue(&mut self) -> Result<RelayInvMessage, ProtocolError> {
        if let Some(inv) = self.indirect_invs.pop_front() {
            self.waiting.remove(&inv.hash);
            Ok(inv)
        } else {
            // The peer tells of a new block by its hash, or sends the block whole
            let Some(msg) = self.incoming_route.recv().await else {
                return Err(ProtocolError::ConnectionClosed);
            };
            let (hash, block) = match msg.payload {
                Some(Payload::InvRelayBlock(inv)) => (inv.try_into()?, None),
                Some(Payload::RelayBlock(whole)) => {
                    let block: Block = whole.try_into()?;
                    (block.hash(), Some(block))
                }
                other => return Err(ProtocolError::UnexpectedMessage("Payload::InvRelayBlock", other.as_ref().map(|v| v.into()))),
            };
            Ok(RelayInvMessage { hash, is_orphan_root: false, known_within_range: false, block })
        }
    }
}

pub struct HandleRelayInvsFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    /// A route specific for invs messages
    invs_route: TwoWayIncomingRoute,
    /// A route for other messages such as Block and BlockLocator
    msg_route: IncomingRoute,
    /// A channel sender for sending blocks to be handled by the IBD flow (of this peer)
    ibd_sender: JobSender<Block>,
    /// What this link is fetching one block at a time
    gap: Gap,
}

#[async_trait::async_trait]
impl Flow for HandleRelayInvsFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        self.start_impl().await
    }
}

impl HandleRelayInvsFlow {
    pub fn new(
        ctx: FlowContext,
        router: Arc<Router>,
        invs_route: SharedIncomingRoute,
        msg_route: IncomingRoute,
        ibd_sender: JobSender<Block>,
    ) -> Self {
        Self { ctx, router, invs_route: TwoWayIncomingRoute::new(invs_route), msg_route, ibd_sender, gap: Gap::default() }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        loop {
            // Loop over incoming block inv messages
            let mut inv = self.invs_route.dequeue().await?;
            let session = self.ctx.consensus().unguarded_session();
            if !inv.is_orphan_root {
                // No missing block was waiting: whatever was fetched one at a time is in
                self.gap = Gap::default();
            } else if fetches_the_gap_in_bulk(self.gap.fetched, self.invs_route.missing().saturating_add(1)) {
                self.fetch_the_gap_in_bulk(&session).await?;
                continue;
            }
            let is_ibd_in_transitional_state = session.async_is_consensus_in_transitional_ibd_state().await;

            match session.async_get_block_status(inv.hash).await {
                None | Some(BlockStatus::StatusHeaderOnly) => {} // Continue processing this missing inv
                Some(BlockStatus::StatusInvalid) => {
                    // Report a protocol error
                    return Err(ProtocolError::OtherOwned(format!("sent inv of an invalid block {}", inv.hash)));
                }
                _ => {
                    // Block is already known, skip to next inv
                    debug!("Relay block {} already exists, continuing...", inv.hash);
                    continue;
                }
            }

            match self.ctx.get_orphan_roots_if_known(&session, inv.hash).await {
                OrphanOutput::Unknown => {}           // Keep processing this inv
                OrphanOutput::NoRoots(_) => continue, // Existing orphan w/o missing roots
                OrphanOutput::Roots(roots) => {
                    // Known orphan with roots to enqueue
                    if let Some(orphan) = self.ctx.orphan(inv.hash).await {
                        self.gap.is_above(orphan);
                    }
                    self.enqueue_orphan_roots(inv.hash, roots, inv.known_within_range);
                    continue;
                }
            }

            if self.ctx.is_ibd_running() && !self.ctx.should_mine(&session).await {
                // Note: If the node is considered nearly synced we continue processing relay blocks even though an IBD is in progress.
                // For instance this means that downloading a side-chain from a delayed node does not interop the normal flow of live blocks.
                debug!("Got relay block {} while in IBD and the node is out of sync, continuing...", inv.hash);
                continue;
            }

            // We keep the request scope alive until consensus processes the block
            let (block, request_scope) = match inv.block.take() {
                // Sent whole: nothing to ask for. Another link may be taking the same block in just now
                Some(block) => match self.ctx.try_adding_block_request(inv.hash) {
                    Some(request_scope) => (block, request_scope),
                    None => continue,
                },
                None => match self.request_block(inv.hash, self.msg_route.id()).await? {
                    Some(obtained) => obtained,
                    None => {
                        debug!("Relay block {} was already requested from another peer, continuing...", inv.hash);
                        continue;
                    }
                },
            };
            request_scope.report_obtained();
            if inv.is_orphan_root {
                self.gap.fetched = self.gap.fetched.saturating_add(1);
            }

            if block.is_header_only() {
                return Err(ProtocolError::OtherOwned(format!("sent header of {} where expected block with body", block.hash())));
            }

            let blue_work_threshold = session.async_get_virtual_merge_depth_blue_work_threshold().await;
            // Since `blue_work` respects topology, the negation of this condition means that the relay
            // block is not in the future of virtual's merge depth root, and thus cannot be merged unless
            // other valid blocks Kosherize it (in which case it will be obtained once the merger is relayed)
            let broadcast = block.header.blue_work > blue_work_threshold;

            // We do not apply the skip heuristic below if inv was queued indirectly (as an orphan root), since
            // that means the process started by a proper and relevant relay block
            if !inv.is_orphan_root && !broadcast {
                debug!(
                    "Relay block {} has lower blue work than virtual's merge depth root ({} <= {}), hence we are skipping it",
                    inv.hash, block.header.blue_work, blue_work_threshold
                );
                continue;
            }
            // if in a transitional ibd state, do not wait, sync immediately
            if is_ibd_in_transitional_state {
                self.try_trigger_ibd(block)?;
                continue;
            }

            let BlockValidationFutures { block_task, mut virtual_state_task } = session.validate_and_insert_block(block.clone());

            let ancestor_batch = match block_task.await {
                Ok(_) => Default::default(),
                Err(RuleError::MissingParents(missing_parents)) => {
                    debug!("Block {} is orphan and has missing parents: {:?}", block.hash(), missing_parents);
                    if let Some(mut ancestor_batch) = self.process_orphan(&session, block.clone(), inv.known_within_range).await? {
                        // Block is not an orphan, retrying
                        let BlockValidationFutures { block_task: block_task_inner, virtual_state_task: virtual_state_task_inner } =
                            session.validate_and_insert_block(block.clone());
                        virtual_state_task = virtual_state_task_inner;
                        for block_task in ancestor_batch.block_tasks.take().unwrap() {
                            match block_task.await {
                                Ok(_) => {}
                                // We disconnect on invalidness even though this is not a direct relay from this peer, because
                                // current relay is a descendant of this block (i.e. this peer claims all its ancestors are valid)
                                Err(rule_error) => return Err(rule_error.into()),
                            }
                        }

                        match block_task_inner.await {
                            Ok(_) => match ancestor_batch.blocks.len() {
                                0 => debug!("Retried orphan block {} successfully", block.hash()),
                                n => {
                                    self.ctx.log_block_event(BlockLogEvent::Unorphaned(ancestor_batch.blocks[0].hash(), n));
                                    debug!("Unorphaned {} ancestors and retried orphan block {} successfully", n, block.hash())
                                }
                            },
                            Err(rule_error) => return Err(rule_error.into()),
                        }
                        ancestor_batch
                    } else {
                        continue;
                    }
                }
                Err(rule_error) => return Err(rule_error.into()),
            };

            // As a policy, we only relay blocks who stand a chance to enter past(virtual).
            // The only mining rule which permanently excludes a block is the merge depth bound
            // (as opposed to "max parents" and "mergeset size limit" rules)
            if broadcast {
                let msgs = ancestor_batch
                    .blocks
                    .iter()
                    .map(|b| make_message!(Payload::InvRelayBlock, InvRelayBlockMessage { hash: Some(b.hash().into()) }))
                    .collect();
                // we filter out the current peer to avoid sending it back invs we know it already has
                self.ctx.hub().broadcast_many(msgs, Some(self.router.key())).await;

                // The peer it came from is left out: it has the block
                self.ctx.tell_of_block(&block, false, Some(self.router.key())).await;
            }

            // We spawn post-processing as a separate task so that this loop
            // can continue processing the following relay blocks
            let ctx = self.ctx.clone();
            tokio::spawn(async move {
                ctx.on_new_block(&session, ancestor_batch, block, virtual_state_task).await;
                ctx.log_block_event(BlockLogEvent::Relay(inv.hash));
            });
        }
    }

    fn enqueue_orphan_roots(&mut self, _orphan: Hash, roots: Vec<Hash>, known_within_range: bool) {
        self.invs_route.enqueue_indirect_invs(roots, known_within_range)
    }

    async fn request_block(
        &mut self,
        requested_hash: Hash,
        request_id: u32,
    ) -> Result<Option<(Block, RequestScope<Hash>)>, ProtocolError> {
        // Note: the request scope is returned and should be captured until block processing is completed
        let Some(request_scope) = self.ctx.try_adding_block_request(requested_hash) else {
            return Ok(None);
        };
        self.router
            .enqueue(make_request!(
                Payload::RequestRelayBlocks,
                RequestRelayBlocksMessage { hashes: vec![requested_hash.into()] },
                request_id
            ))
            .await?;
        let msg = dequeue_with_timeout!(self.msg_route, Payload::Block)?;
        let block: Block = msg.try_into()?;
        if block.hash() != requested_hash {
            Err(ProtocolError::OtherOwned(format!("requested block hash {} but got block {}", requested_hash, block.hash())))
        } else {
            Ok(Some((block, request_scope)))
        }
    }

    /// Process the orphan block. Returns `Some(BlockProcessingBatch)` if the block has no missing roots, where
    /// the batch includes ancestor blocks and their consensus processing batch. This indicates a retry is recommended.
    async fn process_orphan(
        &mut self,
        consensus: &ConsensusProxy,
        block: Block,
        mut known_within_range: bool,
    ) -> Result<Option<BlockProcessingBatch>, ProtocolError> {
        // Return if the block has been orphaned from elsewhere already
        if self.ctx.is_known_orphan(block.hash()).await {
            return Ok(None);
        }

        /* We orphan a block if one of the following holds:
                1. It is known to be within orphan resolution range (no-op)
                2. It holds the IBD DAA score heuristic conditions (local op)
                3. We resolve its orphan range by interacting with the peer (peer op)

            Note that we check the conditions by the order of their cost and avoid making expensive calls if not needed.
        */
        let should_orphan = known_within_range || self.check_orphan_ibd_conditions(block.header.daa_score) || {
            // Inner scope to evaluate orphan resolution range and reassign the `known_within_range` variable
            known_within_range = self.check_orphan_resolution_range(consensus, block.hash(), self.msg_route.id()).await?;
            known_within_range
        };

        if should_orphan {
            let hash = block.hash();
            let orphan = block.clone();
            match self.ctx.add_orphan(consensus, block).await {
                // There is a sync gap between consensus and the orphan pool, meaning that consensus might have indicated
                // that this block is orphan, but by the time it got to the orphan pool we discovered it no longer has missing roots.
                // In such a case, the orphan pool will queue the known orphan ancestors to consensus and will return the block processing
                // batch.
                // We signal this to the caller by returning the batch of processed ancestors, indicating a consensus processing retry
                // should be performed for this block as well.
                Some(OrphanOutput::NoRoots(ancestor_batch)) => {
                    return Ok(Some(ancestor_batch));
                }
                Some(OrphanOutput::Roots(roots)) => {
                    self.ctx.log_block_event(BlockLogEvent::Orphaned(hash, roots.len()));
                    self.gap.is_above(orphan);
                    self.enqueue_orphan_roots(hash, roots, known_within_range)
                }
                None | Some(OrphanOutput::Unknown) => {}
            }
        } else {
            self.fetch_the_chain_under(consensus, block).await?;
        }
        Ok(None)
    }

    /// Has the chain under a block that cannot be joined to what is here fetched in bulk from
    /// this peer, when it is one to fetch (`fetches_the_chain_under`)
    async fn fetch_the_chain_under(&self, consensus: &ConsensusProxy, block: Block) -> Result<(), ProtocolError> {
        let sink = consensus.async_get_sink().await;
        let own_newest = consensus.async_get_header(sink).await.map(|header| header.blue_work);
        // A fixed point this node does not have, or has beside its chain, says that the node
        // is not on the network's chain
        let on_the_fixed_chain = match self.ctx.config.fixed_point.block() {
            Some(fixed) => consensus.async_is_chain_ancestor_of(fixed, sink).await.unwrap_or(false),
            None => true,
        };
        match own_newest {
            Ok(own_newest) if !fetches_the_chain_under(block.header.blue_work, own_newest, on_the_fixed_chain) => {
                debug!(
                    "Relay block {} is not joined to what is here and stands for no more work than this node's newest block ({} <= {}): left aside",
                    block.hash(),
                    block.header.blue_work,
                    own_newest
                );
                Ok(())
            }
            _ => self.try_trigger_ibd(block),
        }
    }

    /// Applies an heuristic to check whether we should store the orphan block in the orphan pool for IBD considerations.
    ///
    /// When IBD is going on it is guaranteed to sync all blocks in past(R) where R is the relay block triggering the
    /// IBD. Frequently, if the IBD is short and fast enough, R will be within short distance from the syncer tips once
    /// the IBD is over. However antipast(R) is usually not in orphan resolution range so these blocks will not be kept
    /// leading to another IBD and so on.
    ///
    /// By checking whether the current orphan DAA score is within the range (R - M/10, R + M/2)** we make sure that in this
    /// case we keep ~M/2 blocks in the orphan pool which are all unorphaned when IBD completes (see revalidate_orphans),
    /// and the node reaches full sync state asap. We use M/10 for the lower bound since we only want to cover anticone(R)
    /// in that region (which is expectedly small), whereas the M/2 upper bound is for covering the most early segment in
    /// future(R). Overall we avoid keeping more than ~M/2 in order to not enter the area where blocks start getting evicted
    /// from the orphan pool.
    ///
    /// **where R is the DAA score of R, and M is the orphans pool size limit
    fn check_orphan_ibd_conditions(&self, orphan_daa_score: u64) -> bool {
        if let Some(ibd_daa_score) = self.ctx.ibd_relay_daa_score() {
            let max_orphans = self.ctx.max_orphans() as u64;
            orphan_daa_score.saturating_add(max_orphans / 10) > ibd_daa_score
                && orphan_daa_score < ibd_daa_score.saturating_add(max_orphans / 2)
        } else {
            false
        }
    }

    /// Checks whether the given block hash is within orphan resolution range. This method sends a BlockLocator
    /// request to the peer with a limit of `ctx.orphan_resolution_range`. In the response, if we know one of the
    /// hashes, we should retrieve the given block via unorphaning.
    async fn check_orphan_resolution_range(
        &mut self,
        consensus: &ConsensusProxy,
        hash: Hash,
        request_id: u32,
    ) -> Result<bool, ProtocolError> {
        self.router
            .enqueue(make_request!(
                Payload::RequestBlockLocator,
                RequestBlockLocatorMessage { high_hash: Some(hash.into()), limit: self.ctx.orphan_resolution_range() },
                request_id
            ))
            .await?;
        let msg = dequeue_with_timeout!(self.msg_route, Payload::BlockLocator)?;
        let locator_hashes: Vec<Hash> = msg.try_into()?;
        // Locator hashes are sent from later to earlier, so it makes sense to query consensus in reverse. Technically
        // with current syncer-side implementations (in both go-kaspa and this codebase) we could query only the last one,
        // but we prefer not relying on such details for correctness
        //
        // The current syncer-side implementation sends a full locator even though it suffices to only send the
        // most early block. We keep it this way in order to allow future syncee-side implementations to do more
        // with the full incremental info and because it is only a small set of hashes.
        for h in locator_hashes.into_iter().rev() {
            if consensus.async_get_block_status(h).await.is_some_and(|s| s.has_block_body()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Stops fetching a gap one block at a time and has the chain under its newest block fetched in
    /// bulk from this peer, as for a block that could not be joined at all. What came one at a
    /// time waits in the orphan pool and is joined when the bulk is in
    async fn fetch_the_gap_in_bulk(&mut self, consensus: &ConsensusProxy) -> Result<(), ProtocolError> {
        let gap = std::mem::take(&mut self.gap);
        let missing = self.invs_route.missing().saturating_add(1);
        self.invs_route.forget_missing();
        let Some(newest) = gap.newest else { return Ok(()) };
        debug!(
            "{} blocks came one at a time from {} and {} more are missing under block {}: no longer fetched one at a time",
            gap.fetched,
            self.router,
            missing,
            newest.hash()
        );
        self.fetch_the_chain_under(consensus, newest).await
    }

    // Send the block to IBD flow via the dedicated job channel. If the channel has a pending job, we prefer
    // the block with higher blue work, since it is usually more recent
    fn try_trigger_ibd(&self, block: Block) -> Result<(), ProtocolError> {
        if self.ctx.leaves_the_chain_to_another_peer(&self.router) {
            return Ok(());
        }
        match self.ibd_sender.try_send(block.clone(), |b, c| if b.header.blue_work > c.header.blue_work { b } else { c }) {
            Ok(_) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Closed(_)) => Err(ProtocolError::ConnectionClosed), // This indicates that IBD flow has exited
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_is_fetched_for_more_work_or_by_a_node_off_the_fixed_chain() {
        let (less, more) = (BlueWorkType::from_u64(1_000), BlueWorkType::from_u64(1_001));
        // A node that is behind, or on the lesser of two branches, is sent a block of more work
        assert!(fetches_the_chain_under(more, less, true));
        // The end of a side branch: less work than this node's chain, or the same
        assert!(!fetches_the_chain_under(less, more, true));
        assert!(!fetches_the_chain_under(more, more, true));
        // A node that went on alone, with more work than the network's chain, comes over to it
        assert!(fetches_the_chain_under(less, more, false) && fetches_the_chain_under(more, more, false));
    }

    #[test]
    fn a_wide_gap_is_fetched_in_bulk() {
        // The block or two a node misses now and then come one at a time
        assert!(!fetches_the_gap_in_bulk(0, 1) && !fetches_the_gap_in_bulk(3, 16));
        assert!(!fetches_the_gap_in_bulk(ONE_AT_A_TIME_AT_MOST.saturating_sub(1), 1));
        // A gap that is wide: many blocks known to be missing at once
        assert!(fetches_the_gap_in_bulk(0, ONE_AT_A_TIME_AT_MOST.saturating_add(1)));
        // A gap that is deep: never many missing at once, and no end to them
        assert!(fetches_the_gap_in_bulk(ONE_AT_A_TIME_AT_MOST, 1));
        assert!(fetches_the_gap_in_bulk(usize::MAX, usize::MAX));
    }

    #[test]
    fn a_missing_block_waits_once_and_the_newest_block_above_a_gap_is_kept() {
        let (_sender, receiver) = tokio::sync::mpsc::channel(1);
        let mut route = TwoWayIncomingRoute::new(SharedIncomingRoute::new(IncomingRoute::new(receiver)));
        let (a, b, c): (Hash, Hash, Hash) = (1.into(), 2.into(), 3.into());
        route.enqueue_indirect_invs([a, b], true);
        // Named again by another child, and by the same child told of again
        route.enqueue_indirect_invs([b, c, a], true);
        route.enqueue_indirect_invs([a, b, c], true);
        assert_eq!(route.missing(), 3);
        // Once asked for, a block may wait again: it is asked for again if it did not come
        let first = futures::executor::block_on(route.dequeue()).unwrap();
        assert!(first.hash == a && first.is_orphan_root);
        route.enqueue_indirect_invs([a], true);
        assert_eq!(route.missing(), 3);
        route.forget_missing();
        assert_eq!(route.missing(), 0);
        route.enqueue_indirect_invs([a], true);
        assert_eq!(route.missing(), 1);

        let block = |work: u64| {
            let mut header = kaspa_consensus_core::header::Header::from_precomputed_hash(work.into(), vec![]);
            header.blue_work = BlueWorkType::from_u64(work);
            Block::from_header(header)
        };
        let mut gap = Gap::default();
        gap.is_above(block(5));
        gap.is_above(block(9));
        gap.is_above(block(7));
        assert_eq!(gap.newest.unwrap().header.blue_work, BlueWorkType::from_u64(9));
    }
}
