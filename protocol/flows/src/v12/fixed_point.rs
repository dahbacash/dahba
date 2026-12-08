use crate::{flow_context::FlowContext, flow_trait::Flow};
use kaspa_consensus_core::fixed_point::FixedPoint;
use kaspa_p2p_lib::{
    IncomingRoute, Router,
    common::ProtocolError,
    dequeue, make_message,
    pb::{FixedPointMessage, kaspad_message::Payload},
};
use std::sync::Arc;

/// Tells the peer the newest fixed point this node holds as the connection opens, and takes the
/// ones the peer sends. One that is newer than the node's own is kept and passed on to the other
/// peers (`FlowContext::take_fixed_point`); one that the network's key did not sign ends the
/// connection.
pub struct FixedPointFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for FixedPointFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        self.start_impl().await
    }
}

impl FixedPointFlow {
    pub fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        if let Some(held) = self.ctx.config.fixed_point.newest() {
            self.router.enqueue(make_message!(Payload::FixedPoint, FixedPointMessage::from(&held))).await?;
        }
        loop {
            let message = dequeue!(self.incoming_route, Payload::FixedPoint)?;
            let point: FixedPoint = message.try_into()?;
            self.ctx.take_fixed_point(point, Some(self.router.key())).await?;
        }
    }
}
