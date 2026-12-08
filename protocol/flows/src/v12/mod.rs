//! Protocol version 12: version 11 and the fixed points (see `kaspa_consensus_core::fixed_point`)

pub(crate) mod fixed_point;

use crate::{flow_context::FlowContext, flow_trait::Flow, v10};
use fixed_point::FixedPointFlow;
use kaspa_p2p_lib::{KaspadMessagePayloadType, Router};
use std::sync::Arc;

pub fn register(ctx: FlowContext, router: Arc<Router>) -> Vec<Box<dyn Flow>> {
    let mut flows = v10::register_flows(ctx.clone(), router.clone(), true);
    let incoming = router.subscribe(vec![KaspadMessagePayloadType::FixedPoint]);
    flows.push(Box::new(FixedPointFlow::new(ctx, router, incoming)));
    flows
}
