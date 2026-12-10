use crate::{flow_context::FlowContext, flow_trait::Flow};
use kaspa_p2p_lib::{
    IncomingRoute, Router,
    common::ProtocolError,
    dequeue, make_message,
    pb::{WholeBlocksMessage, kaspad_message::Payload},
};
use std::sync::Arc;

/// Asks the peer to send new blocks whole, if this node takes them whole from too few peers yet,
/// and keeps what the peer asks of this node. When the connection ends another peer is asked in
/// this one's place (`FlowContext::whole_blocks_peer_left`).
pub struct WholeBlocksFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for WholeBlocksFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        let ended = self.start_impl().await;
        self.ctx.whole_blocks_peer_left(self.router.key()).await;
        ended
    }
}

impl WholeBlocksFlow {
    pub fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        if self.ctx.asks_whole_blocks_of(self.router.key()) {
            self.router.enqueue(make_message!(Payload::WholeBlocks, WholeBlocksMessage { wanted: true })).await?;
        }
        loop {
            let message = dequeue!(self.incoming_route, Payload::WholeBlocks)?;
            self.ctx.whole_blocks_wanted_by(self.router.key(), message.wanted);
        }
    }
}
