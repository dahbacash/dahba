#![allow(clippy::arithmetic_side_effects)]

// public for benchmarks
#[doc(hidden)]
pub mod matrix;
#[cfg(feature = "wasm32-sdk")]
pub mod wasm;
#[doc(hidden)]
pub mod xoshiro;

use std::cmp::max;

use crate::matrix::Matrix;
use kaspa_consensus_core::{BlockLevel, hashing, header::Header};
use kaspa_hashes::PowHash;
use kaspa_math::Uint256;

/// State is an intermediate data structure with pre-computed values to speed up mining.
pub struct State {
    pub(crate) matrix: Matrix,
    pub(crate) target: Uint256,
    // PRE_POW_HASH || TIME || 32 zero byte padding; without NONCE
    pub(crate) hasher: PowHash,
}

impl State {
    #[inline]
    pub fn new(header: &Header) -> Self {
        let target = Uint256::from_compact_target_bits(header.bits);
        // Zero out the time and nonce.
        let pre_pow_hash = hashing::header::hash_override_nonce_time(header, 0, 0);
        // PRE_POW_HASH || TIME || 32 zero byte padding || NONCE
        let hasher = PowHash::new(pre_pow_hash, header.timestamp);
        let matrix = Matrix::generate(pre_pow_hash);

        Self { matrix, target, hasher }
    }

    #[inline]
    #[must_use]
    /// PRE_POW_HASH || TIME || 32 zero byte padding || NONCE
    pub fn calculate_pow(&self, nonce: u64) -> Uint256 {
        // Hasher already contains PRE_POW_HASH || TIME || 32 zero byte padding; so only the NONCE is missing
        let hash = self.hasher.clone().finalize_with_nonce(nonce);
        let hash = self.matrix.heavy_hash(hash);
        Uint256::from_le_bytes(hash.as_bytes())
    }

    #[inline]
    #[must_use]
    pub fn check_pow(&self, nonce: u64) -> (bool, Uint256) {
        let pow = self.calculate_pow(nonce);
        // The pow hash must be less or equal than the claimed target.
        (pow <= self.target, pow)
    }
}

pub fn calc_block_level(header: &Header, max_block_level: BlockLevel) -> BlockLevel {
    let (block_level, _) = calc_block_level_check_pow(header, max_block_level);
    block_level
}

pub fn calc_block_level_check_pow(header: &Header, max_block_level: BlockLevel) -> (BlockLevel, bool) {
    if header.parents_by_level.is_empty() {
        return (max_block_level, true); // Genesis has the max block level
    }

    let state = State::new(header);
    let (passed, pow) = state.check_pow(header.nonce);
    let block_level = calc_level_from_pow(pow, max_block_level);
    (block_level, passed)
}

pub fn calc_level_from_pow(pow: Uint256, max_block_level: BlockLevel) -> BlockLevel {
    let signed_block_level = max_block_level as i64 - pow.bits() as i64;
    max(signed_block_level, 0) as BlockLevel
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_hashes::{Hash, KHeavyHash};

    /// A header whose target one hash in 4,096 meets
    fn header() -> Header {
        Header::new_finalized(
            1,
            vec![vec![Hash::from_u64_word(7)]].try_into().unwrap(),
            1.into(),
            2.into(),
            3.into(),
            1_700_000_000_000,
            0x1f10_0000,
            0,
            5,
            9.into(),
            4,
            6.into(),
        )
    }

    /// What Kaspa's kHeavyHash gives for a nonce: the same steps, closed with Kaspa's own hash
    fn kaspa_pow(state: &State, nonce: u64) -> Uint256 {
        let hash = state.hasher.clone().finalize_with_nonce(nonce);
        Uint256::from_le_bytes(KHeavyHash::hash(Hash::from_bytes(state.matrix.product(hash))).as_bytes())
    }

    #[test]
    fn a_kaspa_miner_does_not_mine_dahba() {
        let state = State::new(&header());
        // Nonces a Kaspa machine would hand in for this header
        let kaspa_nonces: Vec<u64> = (0..).filter(|&nonce| kaspa_pow(&state, nonce) <= state.target).take(8).collect();
        assert!(kaspa_nonces.iter().all(|&nonce| !state.check_pow(nonce).0), "none of them is proof of work here");

        // Dahba's own search finds nonces just as often, and they are different ones
        let dahba_nonces: Vec<u64> = (0..).filter(|&nonce| state.check_pow(nonce).0).take(8).collect();
        assert!(dahba_nonces.iter().all(|nonce| !kaspa_nonces.contains(nonce)));
        assert!(*dahba_nonces.last().unwrap() < 8 * 4096 * 4, "about one nonce in 4,096 works");
        assert!(state.calculate_pow(dahba_nonces[0]) <= state.target);
    }
}
