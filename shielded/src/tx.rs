//! Shielded transactions as a whole: the stateless consensus check, and the wallet-side step that
//! proves and signs one.

use std::collections::HashSet;

use kaspa_consensus_core::{
    constants::MAX_SOMPI,
    errors::tx::TxRuleError,
    hashing::tx::shielded_sighash,
    shielded::{ShieldedPayloadError, pool_bundles},
    subnets::{SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    tx::Transaction,
};
use kaspa_hashes::Hash;
use orchard::{
    Bundle, Proof,
    builder::{BuildError, InProgress, Unauthorized, UnauthorizedBundle},
    circuit::ProvingKey,
    keys::SpendAuthorizingKey,
};
use thiserror::Error;

use crate::{
    ShieldedBundle, VerifyError,
    encoding::{DecodeError, decode, encode, encode_unauthorized},
    rng, verify_batch,
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ShieldedTxError {
    #[error(transparent)]
    Payload(#[from] ShieldedPayloadError),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("shielded value balance {0} is out of range")]
    ValueBalanceOutOfRange(i64),
    #[error("shielded transaction reveals the same nullifier twice")]
    DuplicateNullifier,
    #[error("transaction is not a shielded one")]
    NotShielded,
    #[error(transparent)]
    Verify(#[from] VerifyError),
}

impl From<ShieldedTxError> for TxRuleError {
    fn from(err: ShieldedTxError) -> Self {
        TxRuleError::InvalidShielded(err.to_string())
    }
}

/// Everything about a shielded transaction that can be checked without any chain state: the payload
/// is a well-formed bundle or list of bundles, and the proof and signatures of each are valid for
/// this exact transaction.
pub fn check_in_isolation(tx: &Transaction) -> Result<(), ShieldedTxError> {
    let (bundles, sighash) = check_structure(tx)?;
    Ok(verify_batch(bundles.iter().map(|bundle| (bundle, sighash)))?)
}

/// [`check_in_isolation`] without its expensive part. Returns the bundles and the hash their
/// signatures must commit to, which remain to be verified ([`crate::verify_batch`] does many at once
/// for a fraction of the cost of one at a time).
pub fn check_structure(tx: &Transaction) -> Result<(Vec<ShieldedBundle>, [u8; 32]), ShieldedTxError> {
    let bundles = pool_bundles(tx)?;
    if bundles.is_empty() {
        return Err(ShieldedTxError::NotShielded);
    }
    let mut nullifiers = HashSet::new();
    for bundle in &bundles {
        let balance = bundle.payload.value_balance();
        // Coins are bounded by their supply. A token counts in whole numbers a script can hold and
        // negate, which leaves out one value.
        if if bundle.is_coin() { balance.unsigned_abs() > MAX_SOMPI } else { balance == i64::MIN } {
            return Err(ShieldedTxError::ValueBalanceOutOfRange(balance));
        }
        // One set of nullifiers serves all pools, so none may come twice in the whole transaction
        if !bundle.payload.nullifiers().all(|nullifier| nullifiers.insert(nullifier)) {
            return Err(ShieldedTxError::DuplicateNullifier);
        }
    }
    let decoded = bundles.iter().map(|bundle| decode(&bundle.payload)).collect::<Result<_, _>>()?;
    Ok((decoded, shielded_sighash(tx, &bundles).as_bytes()))
}

/// Wallet side. Turns `tx` into a shielded transaction carrying `bundle`: proves the bundle, signs it
/// over the transaction, and stores it as the payload. The transparent inputs and outputs must be
/// final before this call, and transparent inputs are signed after it, since each side's signatures
/// cover the other side.
pub fn seal_transaction(
    tx: &mut Transaction,
    bundle: UnauthorizedBundle<i64>,
    proving_key: &ProvingKey,
    spend_keys: &[SpendAuthorizingKey],
) -> Result<(), BuildError> {
    tx.subnetwork_id = SUBNETWORK_ID_SHIELDED;
    tx.payload = encode_unauthorized(&bundle);
    let sighash = shielded_sighash(tx, &pool_bundles(tx).expect("just encoded")).as_bytes();
    let bundle = bundle.create_proof(proving_key, rng())?.apply_signatures(rng(), sighash, spend_keys)?;
    tx.payload = encode(&bundle);
    tx.finalize();
    Ok(())
}

/// A bundle whose proof is made and whose signatures are still to come. The proof says nothing of
/// the transaction it goes into, the signatures do: so a bundle can be proven before the rest of
/// its transaction is known.
pub type ProvenBundle = Bundle<InProgress<Proof, Unauthorized>, i64>;

/// Proves a bundle: the slow part of sealing it.
pub fn prove_bundle(bundle: UnauthorizedBundle<i64>, proving_key: &ProvingKey) -> Result<ProvenBundle, BuildError> {
    bundle.create_proof(proving_key, rng())
}

/// A bundle on its way into a transaction: as it was built, or proven already ([`prove_bundle`])
pub enum BundleToSeal {
    Built(UnauthorizedBundle<i64>),
    Proven(ProvenBundle),
}

impl From<UnauthorizedBundle<i64>> for BundleToSeal {
    fn from(bundle: UnauthorizedBundle<i64>) -> Self {
        Self::Built(bundle)
    }
}

impl BundleToSeal {
    /// How many actions it has
    pub fn actions(&self) -> usize {
        match self {
            Self::Built(bundle) => bundle.actions().len(),
            Self::Proven(bundle) => bundle.actions().len(),
        }
    }

    fn encode_unauthorized(&self) -> Vec<u8> {
        match self {
            Self::Built(bundle) => encode_unauthorized(bundle),
            Self::Proven(bundle) => encode_unauthorized(bundle),
        }
    }

    fn proven(self, proving_key: &ProvingKey) -> Result<ProvenBundle, BuildError> {
        match self {
            Self::Built(bundle) => prove_bundle(bundle, proving_key),
            Self::Proven(bundle) => Ok(bundle),
        }
    }
}

/// One bundle of a transaction that carries a list: the pool it is for (zeroes for the coin's own, a
/// token's covenant id for that token's), and the keys that sign its spends.
pub struct PoolBundleToSeal<'a> {
    pub pool: Hash,
    pub bundle: BundleToSeal,
    pub spend_keys: &'a [SpendAuthorizingKey],
}

/// [`seal_transaction`] for a transaction that carries a list of bundles, each for a pool of its own.
/// Puts them in the order the layout asks for; no pool may come twice. A bundle that comes proven
/// already is only signed.
pub fn seal_pools_transaction(
    tx: &mut Transaction,
    mut bundles: Vec<PoolBundleToSeal>,
    proving_key: &ProvingKey,
) -> Result<(), BuildError> {
    bundles.sort_by_key(|bundle| bundle.pool.as_bytes());
    let pools: Vec<Hash> = bundles.iter().map(|bundle| bundle.pool).collect();
    let payload = |encoded: Vec<Vec<u8>>| {
        let mut payload = vec![u8::try_from(pools.len()).expect("the wallet never builds this many bundles")];
        for (pool, encoded) in pools.iter().zip(encoded) {
            payload.extend_from_slice(&pool.as_bytes());
            payload.extend_from_slice(&encoded);
        }
        payload
    };
    tx.subnetwork_id = SUBNETWORK_ID_SHIELDED_POOLS;
    tx.payload = payload(bundles.iter().map(|bundle| bundle.bundle.encode_unauthorized()).collect());
    let sighash = shielded_sighash(tx, &pool_bundles(tx).expect("just encoded, each pool once")).as_bytes();
    let mut encoded = Vec::with_capacity(bundles.len());
    for bundle in bundles {
        let proven = bundle.bundle.proven(proving_key)?;
        encoded.push(encode(&proven.apply_signatures(rng(), sighash, bundle.spend_keys)?));
    }
    tx.payload = payload(encoded);
    tx.finalize();
    Ok(())
}
