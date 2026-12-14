//! Telling which of the pool's notes are a wallet's, many at a time.
//!
//! A wallet holds its key against every output of every private payment: there is no other way
//! to know a note is its own, and that is the pool's privacy. It is nearly all a wallet does
//! while it reads a chain with many payments. Done for many outputs at once, the outputs share
//! most of the work (`zcash_note_encryption::batch`), and the batches do not depend on each
//! other: a wallet gives one to each processor core.
//!
//! What is read of an output is what says whose the note is and what it holds: its ephemeral key
//! and the first [`NOTE_SIZE`] bytes of its ciphertext. The rest of the ciphertext is the memo:
//! the note a payment can carry for its two sides, which the wallet reads apart, of its own
//! payments alone.

use orchard::{
    Address, Note,
    keys::{IncomingViewingKey, PreparedIncomingViewingKey},
    note::{ExtractedNoteCommitment, Nullifier},
    note_encryption::{CompactAction, IronwoodDomain},
};
use zcash_note_encryption::{EphemeralKeyBytes, batch};

/// How many bytes of a note's ciphertext say whose it is and what it holds
pub const NOTE_SIZE: usize = 52;

/// An output of a private payment, as much of it as finds and reads its note. Of this chain's one
/// pool version ([`crate::pool_version`]): a note of another is not read.
pub type Output = (IronwoodDomain, CompactAction);

/// The output of an action: the nullifier the action reveals (the note is bound to it), the
/// note's commitment, the ephemeral key and the start of the note ciphertext. `None` for bytes
/// consensus would not have taken.
pub fn output(nullifier: &[u8; 32], commitment: &[u8; 32], ephemeral_key: &[u8; 32], note: &[u8; NOTE_SIZE]) -> Option<Output> {
    let nullifier = Option::from(Nullifier::from_bytes(nullifier))?;
    let commitment = Option::from(ExtractedNoteCommitment::from_bytes(commitment))?;
    let action = CompactAction::from_parts(nullifier, commitment, EphemeralKeyBytes(*ephemeral_key), *note);
    Some((IronwoodDomain::for_compact_action(&action), action))
}

/// The notes among `outputs` that one of `keys` reads, in the outputs' order: the note and the
/// address it was sent to
pub fn read(keys: &[IncomingViewingKey], outputs: &[Output]) -> Vec<Option<(Note, Address)>> {
    let keys: Vec<PreparedIncomingViewingKey> = keys.iter().map(PreparedIncomingViewingKey::new).collect();
    batch::try_compact_note_decryption(&keys, outputs).into_iter().map(|read| read.map(|(found, _)| found)).collect()
}
