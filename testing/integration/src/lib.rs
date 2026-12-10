// Test code is exempt from the arithmetic-side-effects lint.
#![allow(clippy::arithmetic_side_effects)]

#[cfg(feature = "heap")]
#[global_allocator]
#[cfg(not(feature = "heap"))]
static ALLOC: dhat::Alloc = dhat::Alloc;

pub mod common;
pub mod tasks;

#[cfg(test)]
pub mod toy_token;

#[cfg(test)]
pub mod toy_token_tests;

#[cfg(test)]
pub mod private_token_tests;

#[cfg(test)]
pub mod consensus_integration_tests;

#[cfg(test)]
pub mod consensus_pipeline_tests;

#[cfg(test)]
pub mod shielded_tests;

#[cfg(test)]
pub mod wallet_tests;

#[cfg(test)]
pub mod wallet_token_tests;

#[cfg(test)]
pub mod market_tests;
#[cfg(test)]
pub mod keeper_tests;
#[cfg(test)]
pub mod signer_tests;

#[cfg(test)]
pub mod hidden_node_tests;

#[cfg(test)]
pub mod slow_link_tests;

#[cfg(test)]
pub mod speed_tests;

#[cfg(test)]
pub mod mining_tests;

#[cfg(test)]
pub mod checkpoint_tests;

#[cfg(test)]
pub mod levels_tests;

#[cfg(test)]
pub mod pooled_rewards_tests;

#[cfg(test)]
pub mod daemon_integration_tests;

#[cfg(test)]
#[cfg(feature = "devnet-prealloc")]
pub mod mempool_benchmarks;

#[cfg(test)]
#[cfg(feature = "devnet-prealloc")]
pub mod subscribe_benchmarks;

#[cfg(test)]
#[cfg(feature = "devnet-prealloc")]
pub mod rpc_perf_benchmarks;

#[cfg(test)]
pub mod rpc_tests;
