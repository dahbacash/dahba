use std::sync::OnceLock;

use orchard::{
    Bundle,
    bundle::{Authorization, BatchValidator},
    circuit::VerifyingKey,
};
use thiserror::Error;

use crate::{ShieldedBundle, pool_version, rng};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("shielded bundle is not for this chain's pool version")]
    WrongPoolVersion,
    #[error("shielded bundle flags are not supported by the verifying key")]
    UnsupportedFlags,
    #[error("a shielded proof or signature is invalid")]
    Invalid,
}

/// The verifying key for [`pool_version`]. Built once on first use, which takes a few seconds; a node
/// calls this as it starts, so that the first shielded transaction does not wait for it.
pub fn verifying_key() -> &'static VerifyingKey {
    static KEY: OnceLock<VerifyingKey> = OnceLock::new();
    KEY.get_or_init(|| VerifyingKey::build(pool_version().circuit_version()))
}

pub(crate) fn ensure_pool_version<A: Authorization>(bundle: &Bundle<A, i64>) -> Result<(), VerifyError> {
    if bundle.bundle_version() == pool_version() { Ok(()) } else { Err(VerifyError::WrongPoolVersion) }
}

/// Checks the proof and every signature of each bundle in one batch.
///
/// `sighash` is the hash of the whole transaction the bundle sits in; the
/// bundle's signatures must commit to it. A failure does not say which bundle
/// was bad; verify them one at a time with [`verify_bundle`] to find out.
pub fn verify_batch<'a>(bundles: impl IntoIterator<Item = (&'a ShieldedBundle, [u8; 32])>) -> Result<(), VerifyError> {
    let mut batch = BatchValidator::new(verifying_key());
    for (bundle, sighash) in bundles {
        ensure_pool_version(bundle)?;
        batch.add_bundle(bundle, sighash).map_err(|_| VerifyError::UnsupportedFlags)?;
    }
    if batch.validate(rng()) { Ok(()) } else { Err(VerifyError::Invalid) }
}

/// [`verify_batch`] for a single bundle.
pub fn verify_bundle(bundle: &ShieldedBundle, sighash: [u8; 32]) -> Result<(), VerifyError> {
    verify_batch([(bundle, sighash)])
}
