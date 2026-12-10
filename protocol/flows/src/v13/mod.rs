//! Protocol version 13: version 12 and new blocks sent whole (see `crate::flowcontext::whole_blocks`)

pub(crate) mod whole_blocks;

use crate::{flow_context::FlowContext, flow_trait::Flow, v12};
use kaspa_p2p_lib::{KaspadMessagePayloadType, Router};
use std::sync::Arc;
use whole_blocks::WholeBlocksFlow;

pub fn register(ctx: FlowContext, router: Arc<Router>) -> Vec<Box<dyn Flow>> {
    let mut flows = v12::register(ctx.clone(), router.clone());
    let incoming = router.subscribe(vec![KaspadMessagePayloadType::WholeBlocks]);
    flows.push(Box::new(WholeBlocksFlow::new(ctx, router, incoming)));
    flows
}
