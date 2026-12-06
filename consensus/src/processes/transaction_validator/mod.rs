pub mod errors;
pub mod tx_validation_in_header_context;
pub mod tx_validation_in_isolation;
pub mod tx_validation_in_utxo_context;
use std::{
    collections::{HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use kaspa_txscript::{
    SigCacheKey,
    caches::{Cache, TxScriptCacheCounters},
};

use dahba_shielded::ShieldedBundle;
use kaspa_consensus_core::{KType, config::params::ForkActivation, mass::MassCalculator};
use kaspa_hashes::Hash;
use parking_lot::Mutex;

/// A shielded transaction whose cheap checks passed and whose proof and signatures are yet to be
/// verified
pub struct UnprovenShielded {
    key: Hash,
    /// The bundles of the transaction: one, or the list of a transaction that names a pool for each
    bundles: Vec<ShieldedBundle>,
    sighash: [u8; 32],
}

/// Shielded bundles this node has verified, so that it does not verify them again: a transaction is
/// usually seen twice, when it arrives and in a block. Keyed by a hash of everything verification
/// reads (see `shielded_verified_key`), and bounded: the oldest are forgotten first.
#[derive(Default)]
struct VerifiedShielded {
    keys: HashSet<Hash>,
    order: VecDeque<Hash>,
}

impl VerifiedShielded {
    const CAPACITY: usize = 20_000;

    fn insert(&mut self, key: Hash) {
        if self.keys.insert(key) {
            self.order.push_back(key);
            if self.order.len() > Self::CAPACITY
                && let Some(oldest) = self.order.pop_front()
            {
                self.keys.remove(&oldest);
            }
        }
    }
}

#[derive(Clone)]
pub struct TransactionValidator {
    max_tx_inputs: usize,
    max_tx_outputs: usize,
    max_signature_script_len: usize,
    max_script_public_key_len: usize,
    coinbase_payload_script_public_key_max_len: u8,
    coinbase_maturity: u64,
    ghostdag_k: KType,
    sig_cache: Cache<SigCacheKey, bool>,
    mass_per_sig_op: u64,
    /// From when tokens have shielded pools (see `Params::token_pools_activation`)
    token_pools_activation: ForkActivation,

    pub(crate) mass_calculator: MassCalculator,
    verified_shielded: Arc<Mutex<VerifiedShielded>>,
    shielded_verifications: Arc<AtomicU64>,
}

impl TransactionValidator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        max_tx_inputs: usize,
        max_tx_outputs: usize,
        max_signature_script_len: usize,
        max_script_public_key_len: usize,
        coinbase_payload_script_public_key_max_len: u8,
        coinbase_maturity: u64,
        ghostdag_k: KType,
        counters: Arc<TxScriptCacheCounters>,
        mass_calculator: MassCalculator,
        mass_per_sig_op: u64,
        token_pools_activation: ForkActivation,
    ) -> Self {
        Self {
            max_tx_inputs,
            max_tx_outputs,
            max_signature_script_len,
            max_script_public_key_len,
            coinbase_payload_script_public_key_max_len,
            coinbase_maturity,
            ghostdag_k,
            sig_cache: Cache::with_counters(10_000, counters),
            mass_calculator,
            mass_per_sig_op,
            token_pools_activation,
            verified_shielded: Default::default(),
            shielded_verifications: Default::default(),
        }
    }

    pub fn new_for_tests(
        max_tx_inputs: usize,
        max_tx_outputs: usize,
        max_signature_script_len: usize,
        max_script_public_key_len: usize,
        coinbase_payload_script_public_key_max_len: u8,
        coinbase_maturity: u64,
        ghostdag_k: KType,
        counters: Arc<TxScriptCacheCounters>,
    ) -> Self {
        Self {
            max_tx_inputs,
            max_tx_outputs,
            max_signature_script_len,
            max_script_public_key_len,
            coinbase_payload_script_public_key_max_len,
            coinbase_maturity,
            ghostdag_k,
            sig_cache: Cache::with_counters(10_000, counters),
            mass_calculator: MassCalculator::new(0, 0, 0),
            mass_per_sig_op: 0,
            token_pools_activation: ForkActivation::always(),
            verified_shielded: Default::default(),
            shielded_verifications: Default::default(),
        }
    }
}

impl TransactionValidator {
    /// How many shielded bundles this node has verified so far. One it remembers is not verified, or
    /// counted, again.
    pub fn shielded_verifications(&self) -> u64 {
        self.shielded_verifications.load(Ordering::Relaxed)
    }
}
