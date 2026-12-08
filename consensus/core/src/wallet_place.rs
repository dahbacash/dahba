//! A wallet's place: what it has read of the chain, sealed by the wallet with a key made from its
//! seed phrase, and kept by a node under a name.
//!
//! A wallet restored from its phrase has to find what the chain holds for it. Private payments
//! name nobody, so it holds its keys against every one of them, and against every block reward:
//! work that grows with the chain for ever. A wallet that is open has done that work. It leaves
//! the result with the node now and then, and the same phrase typed into another browser asks for
//! it and reads on from there, as a wallet does that was closed for a while.
//!
//! What the node holds is bytes it cannot read, under a name it cannot link to an address or to a
//! payment. The name is made from a secret which only the phrase gives (`place_name`), and a
//! place is written by whoever shows that secret, so nobody else can put another in its stead.
//! A node that loses a place, hands out an old one or none takes nothing from the wallet but
//! time: it then reads the chain, as it did before there were places.

use kaspa_hashes::Hash;

/// The largest place a node keeps, in bytes as sealed. A wallet that holds a few hundred notes
/// is well under it; one that mines holds a note for every block it found and is far over, and
/// keeps no place.
pub const PLACE_SIZE_LIMIT: usize = 256 * 1024;

const NAME_CONTEXT: &str = "Dahba 2026-12-07 wallet place name";

/// The name a place is kept under: a one-way hash of the secret that writes it
pub fn place_name(secret: &Hash) -> Hash {
    Hash::from_bytes(blake3::derive_key(NAME_CONTEXT, &secret.as_bytes()))
}

const CHAIN_NAME_CONTEXT: &str = "Dahba 2026-12-07 chain place name";

/// The name the chain's places are asked for under: what a wallet that owns nothing has read of
/// the chain up to a block, which is the same for every wallet and holds nothing of anybody's
/// (see `dahba_wallet::chain_place`). A wallet made new begins at one in place of the chain's
/// first block. They are left by a program beside the node (`dahba-placer`), in a folder of the
/// node's own, and never through a call: no secret gives this name ([`place_name`]), so nobody
/// can write one from outside.
pub fn chain_place_name() -> Hash {
    Hash::from_bytes(blake3::derive_key(CHAIN_NAME_CONTEXT, &[]))
}

/// The folder the chain's places are in, inside a node's folder of places
pub const CHAIN_PLACES_DIR: &str = "chain";

/// The file of the chain's place that was read up to the chain block `cursor`, of that blue
/// score: what the node needs of a place is in its name, and names sort oldest first
pub fn chain_place_file(blue_score: u64, cursor: &Hash) -> String {
    format!("{blue_score:020}-{cursor}")
}

/// What [`chain_place_file`] named. `None` for any other file.
pub fn chain_place_of(file: &str) -> Option<(u64, Hash)> {
    let (blue_score, cursor) = file.split_once('-')?;
    if blue_score.len() != 20 || cursor.len() != 64 {
        return None;
    }
    Some((blue_score.parse().ok()?, cursor.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name every wallet asks for and every node answers to: it does not change, or the
    /// wallets of before find no place at the nodes of after
    #[test]
    fn the_name_of_the_chain_s_places_stays() {
        assert_eq!(chain_place_name().to_string(), "1bcbcdbe9bec2e812b384eba40f6eefea4a7ef417067b80de73247d22b822b08");
    }

    #[test]
    fn the_file_of_a_chain_s_place_says_where_it_was_read_up_to() {
        let cursor = Hash::from_bytes([7; 32]);
        let file = chain_place_file(1_234_567, &cursor);
        assert_eq!(chain_place_of(&file), Some((1_234_567, cursor)));
        // Oldest first by name
        assert!(chain_place_file(999, &cursor) < chain_place_file(1_000, &cursor));
        // A file still being written, and anything else in the folder, is no place
        assert_eq!(chain_place_of(&format!("{file}.part")), None);
        assert_eq!(chain_place_of("notes.txt"), None);
        assert_eq!(chain_place_of(&file[1..]), None);
        // And no secret is known for the name they are asked for under
        assert_ne!(chain_place_name(), place_name(&Hash::from_bytes([0; 32])));
        assert_eq!(chain_place_name(), chain_place_name());
    }

    #[test]
    fn a_name_is_of_its_secret_alone() {
        let (one, other) = (Hash::from_bytes([1; 32]), Hash::from_bytes([2; 32]));
        assert_eq!(place_name(&one), place_name(&one));
        assert_ne!(place_name(&one), place_name(&other));
        assert_ne!(place_name(&one), one);
    }
}
