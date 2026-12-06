//! Block rewards.
//!
//! A miner names a shielded address in its block, and the reward is born inside the pool as a note
//! to that address. Receiver and amount are public (the address in the block, the amount by the
//! reward schedule), and the note's remaining parts are derived from the coinbase transaction that
//! pays it (`kaspa_consensus_core::shielded::reward_note_seeds`). So every node computes the same
//! note commitment and appends it to the tree: no proof, no ciphertext.
//!
//! Zcash's shielded coinbase (ZIP 213) reveals the same two things. It differs in carrying a proven
//! bundle in the coinbase transaction, which a chain of ten blocks a second, where a block's reward
//! is paid by a later block of another miner, has no time to make.
//!
//! What stays private is everything after: spending the note reveals a nullifier which nobody can
//! link to it. A miner who uses a fresh address for every block (any of the 2^88 addresses of its
//! wallet) cannot be linked across blocks either.

use crate::pool_version;
use kaspa_consensus_core::{
    shielded::{SHIELDED_ADDRESS_SIZE, reward_note_seeds},
    tx::{ScriptPublicKey, TransactionId},
};
use orchard::{
    Address, Note,
    keys::{FullViewingKey, Scope, SpendingKey},
    note::{ExtractedNoteCommitment, RandomSeed, Rho},
    value::NoteValue,
};

/// The script by which a block names `address` as the receiver of its reward
pub fn reward_script(address: &Address) -> ScriptPublicKey {
    kaspa_consensus_core::shielded::reward_script(&address.to_raw_address_bytes())
}

/// A reward script for block templates that are built to be looked at and never mined (fee
/// estimates, tests of the template path). Its key is public knowledge.
pub fn template_only_script() -> ScriptPublicKey {
    let key: SpendingKey = Option::from(SpendingKey::from_bytes([7; 32])).expect("a valid spending key");
    reward_script(&FullViewingKey::from(&key).address_at(0u32, Scope::External))
}

/// The address a reward script names, if it is a valid one
pub fn reward_address(script: &[u8]) -> Option<Address> {
    let raw: &[u8; SHIELDED_ADDRESS_SIZE] = script.try_into().ok()?;
    Option::from(Address::from_raw_address_bytes(raw))
}

/// The note that output `index` of the coinbase transaction `coinbase_id` pays, worth `value`, to the
/// address in `script`. `None` if the script is not an address. (The seeds derived for a reward give
/// no note about once in 2^250 tries; such a reward is never paid.)
pub fn reward_note(coinbase_id: TransactionId, index: u32, script: &[u8], value: u64) -> Option<Note> {
    let recipient = reward_address(script)?;
    let (rho, seed) = reward_note_seeds(coinbase_id, index);
    let rho = Option::from(Rho::from_bytes(&rho))?;
    let seed = Option::from(RandomSeed::from_bytes(seed, &rho))?;
    Option::from(Note::from_parts(recipient, NoteValue::from_raw(value), rho, seed, pool_version().note_version()))
}

/// The commitment of [`reward_note`], as the tree holds it
pub fn reward_commitment(coinbase_id: TransactionId, index: u32, script: &[u8], value: u64) -> Option<[u8; 32]> {
    reward_note(coinbase_id, index, script, value).map(|note| ExtractedNoteCommitment::from(note.commitment()).to_bytes())
}
