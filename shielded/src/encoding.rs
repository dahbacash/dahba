//! Bundles to and from the payload layout of `kaspa_consensus_core::shielded`.

use kaspa_consensus_core::shielded::{
    ACTION_EFFECT_SIZE, ACTION_SIZE, ENC_CIPHERTEXT_SIZE, OUT_CIPHERTEXT_SIZE, SIGNATURE_SIZE, ShieldedPayload, payload_size,
    proof_size,
};
use nonempty::NonEmpty;
use orchard::{
    Action, Anchor, Bundle, Proof,
    bundle::{Authorization, Authorized, Flags},
    note::{ExtractedNoteCommitment, Nullifier, TransmittedNoteCiphertext},
    note_encryption::NoteBytesData,
    primitives::redpallas::{Signature, SpendAuth, VerificationKey},
    value::ValueCommitment,
};
use thiserror::Error;

use crate::{ShieldedBundle, pool_version};

// The layout in consensus-core is written without the orchard crate; hold it to orchard's sizes.
const _: () = assert!(ENC_CIPHERTEXT_SIZE == orchard::note_encryption::ENC_CIPHERTEXT_SIZE);
const _: () = assert!(proof_size(1) == Proof::expected_proof_size(1));
const _: () = assert!(proof_size(3) == Proof::expected_proof_size(3));

#[derive(Debug, Error, PartialEq, Eq)]
#[error("shielded bundle has an invalid {0}")]
pub struct DecodeError(pub &'static str);

/// Writes a bundle in the payload layout, taking the parts that authorize it from the caller.
fn encode_with<A: Authorization>(
    bundle: &Bundle<A, i64>,
    spend_signature: impl Fn(&A::SpendAuth) -> [u8; SIGNATURE_SIZE],
    binding_signature: [u8; SIGNATURE_SIZE],
    proof: &[u8],
) -> Vec<u8> {
    let actions = bundle.actions().len();
    let mut bytes = Vec::with_capacity(payload_size(actions));
    bytes.push(u8::try_from(actions).expect("the wallet never builds this many actions"));
    bytes.push(bundle.flag_byte());
    bytes.extend_from_slice(&bundle.value_balance().to_le_bytes());
    bytes.extend_from_slice(&bundle.anchor().to_bytes());
    for action in bundle.actions() {
        let note = action.encrypted_note();
        bytes.extend_from_slice(&action.nullifier().to_bytes());
        bytes.extend_from_slice(&action.cmx().to_bytes());
        bytes.extend_from_slice(&action.cv_net().to_bytes());
        bytes.extend_from_slice(&<[u8; 32]>::from(action.rk()));
        bytes.extend_from_slice(&note.epk_bytes);
        bytes.extend_from_slice(&note.enc_ciphertext.0);
        bytes.extend_from_slice(&note.out_ciphertext);
        bytes.extend_from_slice(&spend_signature(action.authorization()));
    }
    bytes.extend_from_slice(&binding_signature);
    bytes.extend_from_slice(proof);
    bytes
}

pub fn encode(bundle: &ShieldedBundle) -> Vec<u8> {
    let authorization = bundle.authorization();
    encode_with(bundle, |signature| signature.into(), authorization.binding_signature().into(), authorization.proof().as_ref())
}

/// The payload of a bundle that is not proven or signed yet: the real effects, with zeroes where the
/// proof and signatures will go. Good for computing the hash to sign and nothing else.
pub(crate) fn encode_unauthorized<A: Authorization>(bundle: &Bundle<A, i64>) -> Vec<u8> {
    encode_with(bundle, |_| [0; SIGNATURE_SIZE], [0; SIGNATURE_SIZE], &vec![0; proof_size(bundle.actions().len())])
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    bytes[at..at.checked_add(N).expect("offsets are small")].try_into().expect("the slice has length N")
}

fn decode_action(bytes: &[u8]) -> Result<Action<Signature<SpendAuth>>, DecodeError> {
    debug_assert_eq!(bytes.len(), ACTION_SIZE);
    let nullifier = Option::from(Nullifier::from_bytes(&array(bytes, 0))).ok_or(DecodeError("nullifier"))?;
    let cmx = Option::from(ExtractedNoteCommitment::from_bytes(&array(bytes, 32))).ok_or(DecodeError("note commitment"))?;
    let cv_net = Option::from(ValueCommitment::from_bytes(&array(bytes, 64))).ok_or(DecodeError("value commitment"))?;
    let rk = VerificationKey::try_from(array::<32>(bytes, 96)).map_err(|_| DecodeError("spend key"))?;
    let encrypted_note = TransmittedNoteCiphertext {
        epk_bytes: array(bytes, 128),
        enc_ciphertext: NoteBytesData(array(bytes, 160)),
        out_ciphertext: array(bytes, ACTION_EFFECT_SIZE.checked_sub(OUT_CIPHERTEXT_SIZE).expect("layout")),
    };
    let signature = Signature::from(array::<SIGNATURE_SIZE>(bytes, ACTION_EFFECT_SIZE));
    Action::from_parts(nullifier, rk, cmx, encrypted_note, cv_net, signature).map_err(|_| DecodeError("action"))
}

/// Decodes a payload into a bundle of this chain's pool version. Every field has exactly one valid
/// encoding, so `encode(decode(payload))` gives the payload back.
pub fn decode(payload: &ShieldedPayload) -> Result<ShieldedBundle, DecodeError> {
    let actions = payload.actions().map(decode_action).collect::<Result<Vec<_>, _>>()?;
    let actions = NonEmpty::from_vec(actions).ok_or(DecodeError("action count"))?;
    let flags = Flags::from_byte(payload.flags(), pool_version()).ok_or(DecodeError("flag byte"))?;
    let anchor = Option::from(Anchor::from_bytes(*payload.anchor())).ok_or(DecodeError("anchor"))?;
    let authorization = Authorized::from_parts(Proof::new(payload.proof().to_vec()), Signature::from(*payload.binding_signature()));
    Bundle::try_from_parts(actions, flags, payload.value_balance(), anchor, authorization, pool_version())
        .map_err(|_| DecodeError("proof size or flags"))
}
