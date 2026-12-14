//! Dahba's private side: the shielded pool.
//!
//! All cryptography comes from the `orchard` crate. This crate adds what a node and a wallet need
//! around it:
//!
//! - [`encoding`]: bundles to and from transaction payload bytes.
//! - [`check_in_isolation`]: the stateless check of a shielded transaction (well-formed, proof and
//!   signatures valid). [`check_structure`] and [`verify_batch`] are its two halves, for checking
//!   the proofs of many transactions together.
//! - [`check_in_utxo_context`] and [`PoolHead`]: the pool's state rules.
//! - [`reward`]: block rewards, which are born in the pool as notes.
//! - [`mined`]: the nullifiers of many block rewards of one wallet, a batch at a time.
//! - [`seal_transaction`]: the wallet-side step that proves and signs.
//! - [`address`]: private addresses as text.
//! - [`spending_key_from_seed`] and [`merkle_path`]: what a wallet needs to own and spend notes.
//!
//! See `DESIGN.md` at the repository root for how this fits the block DAG.

pub mod address;
pub mod encoding;
pub mod mined;
mod pool;
pub mod reward;
pub mod scan;
mod tx;
mod verify;

#[cfg(test)]
mod tests;

pub use incrementalmerkletree;
pub use orchard;
pub use pool::{PoolError, PoolHead, check_in_utxo_context, empty_anchor, merkle_path};
pub use tx::{
    BundleToSeal, PoolBundleToSeal, ProvenBundle, ShieldedTxError, check_in_isolation, check_structure, prove_bundle,
    seal_pools_transaction, seal_transaction,
};
pub use verify::{VerifyError, verify_batch, verify_bundle, verifying_key};

use orchard::bundle::{Authorized, BundleVersion};
use rand::{rand_core::UnwrapErr, rngs::SysRng};

/// The operating system's random number generator, in the version of the `rand` traits that `orchard`
/// takes (the rest of the workspace is on an older one).
pub fn rng() -> UnwrapErr<SysRng> {
    UnwrapErr(SysRng)
}

/// The shielded spending key of a wallet, derived from its seed the way Zcash wallets do (ZIP 32).
/// Fails only for a seed of the wrong length.
pub fn spending_key_from_seed(seed: &[u8], coin_type: u32) -> Option<orchard::keys::SpendingKey> {
    orchard::keys::SpendingKey::from_zip32_seed(seed, coin_type, zip32::AccountId::ZERO).ok()
}

/// A fully proven and signed shielded bundle, as carried by a transaction.
///
/// The value balance is the net amount leaving the pool: negative when the transaction shields
/// funds, positive when it unshields.
pub type ShieldedBundle = orchard::Bundle<Authorized, i64>;

/// The one pool this chain runs: Zcash's newest (Ironwood, version 3 notes, on the circuit that
/// carries the NU6.2 soundness fix). There is no history to stay compatible with, so no older version
/// is ever accepted.
pub const fn pool_version() -> BundleVersion {
    BundleVersion::ironwood_v3()
}
