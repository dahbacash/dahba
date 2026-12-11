//! Fixed points: blocks that the network's key has signed as final.
//!
//! A mined chain is only as hard to undo as the mining power behind it, and a young network has
//! little: whoever out-mines everybody else for a while can mine a second chain in private, from a
//! block of some minutes or hours ago, and have every node go over to it, which undoes the payments
//! of the chain that was. (Not for more than the finality depth, 12 hours, and never against the
//! rules: such a chain cannot pay its miners more, nor spend what is not its to spend.)
//!
//! Until the network's own mining power is defense enough, one key says which chain is the chain.
//! A node of the team's that holds the key signs, every two seconds, the block of its own chain
//! that is ten seconds old (`FixedPoint`), and the nodes pass the message on to each other. A node
//! that holds a fixed point follows no chain that the block is not on, however much work is in it
//! (`kaspa_consensus`'s search for the sink is where that is decided).
//!
//! What it is and is not:
//!
//! - It is a rule about which chain a node follows, not about which blocks are valid. A block of a
//!   chain that is turned down is still a block; nothing a node has stored changes.
//! - The key can end it and start it again. A message that names no block (`FixedPoint::is_off`)
//!   takes the place of the one before like any other, and from then on the nodes hold nothing
//!   final beyond what finality itself does, until a later message names a block again. So the key
//!   holder can stand back to see how the network does by itself, and step in again.
//! - As long as the key is in `Params::fixed_point_key`, the key holder has that say. A network
//!   that is to be nobody's takes the key out of its parameters in a release; from then on no node
//!   of that release listens to any message of this kind.
//! - The newest message wins, by its serial. The key holder could name a block that is not on the
//!   chain it named before, and the nodes would go over to it (within finality). That is the
//!   power this is: it is why the key is kept as the release key is.
//! - A node that hears nothing (the signing node is down) keeps the last block it was told. That
//!   block only gets older, so it stops nothing; the chain goes on as it would without.
//! - The signature is Schnorr over secp256k1, as a public address's is. It does not stand against a
//!   quantum computer; a key holder who fears one ends the fixed points or changes the key by a
//!   release.

use arc_swap::ArcSwapOption;
use kaspa_hashes::{Hash, ZERO_HASH};
use std::sync::Arc;

/// "DahbaFixedPoint", filled up with zeroes to the length of a BLAKE3 key: what is signed is the
/// BLAKE3 hash, under this key, of the network's first block, the serial and the block
const DOMAIN: [u8; blake3::KEY_LEN] = {
    let name = b"DahbaFixedPoint";
    let mut key = [0u8; blake3::KEY_LEN];
    let mut i = 0;
    while i < name.len() {
        key[i] = name[i];
        i += 1;
    }
    key
};

/// One message of the network's key: "this block is final", or "no block is, from now on"
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedPoint {
    /// Which of the key's messages this is. A message takes the place of every message with a
    /// lower serial and of none with a higher one. The signing node uses the time, in milliseconds.
    pub serial: u64,
    /// The block held final, or all zeroes for none
    pub block: Hash,
    pub signature: [u8; 64],
}

impl FixedPoint {
    /// What is signed. The network's first block is part of it, so a message of one network says
    /// nothing on another, whatever their keys are.
    fn digest(network: Hash, serial: u64, block: Hash) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new_keyed(&DOMAIN);
        hasher.update(&network.as_bytes());
        hasher.update(&serial.to_le_bytes());
        hasher.update(&block.as_bytes());
        *hasher.finalize().as_bytes()
    }

    /// Signs "this block is final" (or, with no block, "none is") as message `serial` of the key.
    /// `network` is the hash of the network's first block. Errs if `secret` is not a key.
    pub fn sign(secret: &[u8; 32], network: Hash, serial: u64, block: Option<Hash>) -> Result<Self, secp256k1::Error> {
        let block = block.unwrap_or(ZERO_HASH);
        let key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, secret)?;
        let message = secp256k1::Message::from_digest(Self::digest(network, serial, block));
        // The same message always gets the same signature: nothing random goes into it
        let signature: [u8; 64] = *secp256k1::SECP256K1.sign_schnorr_no_aux_rand(&message, &key).as_ref();
        Ok(Self { serial, block, signature })
    }

    /// Whether the message was signed by `key` (a public key, 32 bytes) for the network whose
    /// first block is `network`
    pub fn is_signed_by(&self, key: &[u8; 32], network: Hash) -> bool {
        let Ok(key) = secp256k1::XOnlyPublicKey::from_slice(key) else { return false };
        let Ok(signature) = secp256k1::schnorr::Signature::from_slice(&self.signature) else { return false };
        let message = secp256k1::Message::from_digest(Self::digest(network, self.serial, self.block));
        signature.verify(&message, &key).is_ok()
    }

    /// The message that ends the fixed points: it names no block
    pub fn is_off(&self) -> bool {
        self.block == ZERO_HASH
    }

    /// The public key that goes with a secret one, as `Params::fixed_point_key` holds it
    pub fn public_key(secret: &[u8; 32]) -> Result<[u8; 32], secp256k1::Error> {
        Ok(secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, secret)?.x_only_public_key().0.serialize())
    }
}

/// The newest fixed point a node has been told, for all of the node's parts to read: the part that
/// talks to other nodes writes it (after checking the signature), the part that picks the chain
/// reads it. One for the whole program, however often its consensus is made anew. It is not
/// written down: a node that starts is told the newest one by the first peer it connects to.
#[derive(Clone, Debug, Default)]
pub struct FixedPointCell(Arc<ArcSwapOption<FixedPoint>>);

impl FixedPointCell {
    /// The newest message, whatever it says
    pub fn newest(&self) -> Option<FixedPoint> {
        self.0.load().as_deref().copied()
    }

    /// The block that is held final now, if one is
    pub fn block(&self) -> Option<Hash> {
        self.newest().filter(|point| !point.is_off()).map(|point| point.block)
    }

    /// Keeps `point` if it is newer than the one held, and says whether it was. The caller has
    /// checked the signature.
    pub fn take(&self, point: FixedPoint) -> bool {
        let mut taken = false;
        self.0.rcu(|held| {
            taken = held.as_ref().is_none_or(|held| held.serial < point.serial);
            if taken { Some(Arc::new(point)) } else { held.clone() }
        });
        taken
    }
}

/// What a node needs to sign fixed points itself (see `Config::fixed_point_signing`)
#[derive(Clone)]
pub struct FixedPointSigning {
    /// The secret key that goes with `Params::fixed_point_key`
    pub secret: [u8; 32],
    /// Sign "no block is final" in place of blocks: the fixed points are off while the signing node
    /// runs like this, and on again once it runs without
    pub off: bool,
}

impl std::fmt::Debug for FixedPointSigning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the key: this struct is part of the configuration, which is printed in places
        f.debug_struct("FixedPointSigning").field("off", &self.off).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: [u8; 32] = [7; 32];

    #[test]
    fn a_fixed_point_is_its_key_its_network_its_serial_and_its_block() {
        let (network, block) = (Hash::from_bytes([1; 32]), Hash::from_bytes([2; 32]));
        let key = FixedPoint::public_key(&SECRET).unwrap();
        let point = FixedPoint::sign(&SECRET, network, 5, Some(block)).unwrap();
        assert!(point.is_signed_by(&key, network) && !point.is_off());
        assert_eq!(point, FixedPoint::sign(&SECRET, network, 5, Some(block)).unwrap(), "signing is not random");

        assert!(!point.is_signed_by(&key, Hash::from_bytes([3; 32])), "another network");
        assert!(!point.is_signed_by(&FixedPoint::public_key(&[8; 32]).unwrap(), network), "another key");
        assert!(!point.is_signed_by(&[0; 32], network), "no key at all");
        assert!(!FixedPoint { serial: 6, ..point }.is_signed_by(&key, network), "another serial");
        assert!(!FixedPoint { block: Hash::from_bytes([4; 32]), ..point }.is_signed_by(&key, network), "another block");
        assert!(!FixedPoint { block: ZERO_HASH, ..point }.is_signed_by(&key, network), "a block's signature does not end the fixed points");
        assert!(FixedPoint::sign(&[0; 32], network, 5, Some(block)).is_err(), "all zeroes is not a key");

        let off = FixedPoint::sign(&SECRET, network, 6, None).unwrap();
        assert!(off.is_off() && off.is_signed_by(&key, network));
    }

    /// Each network that people use has a key of its own, and the networks made new for a test have
    /// the one whose secret is in the code
    #[test]
    fn each_network_has_its_key() {
        use crate::config::params::*;
        assert_eq!(FixedPoint::public_key(&LOCAL_FIXED_POINT_SECRET).unwrap(), LOCAL_FIXED_POINT_KEY);
        assert_eq!(SIMNET_PARAMS.fixed_point_key, Some(LOCAL_FIXED_POINT_KEY));
        assert_eq!(DEVNET_PARAMS.fixed_point_key, Some(LOCAL_FIXED_POINT_KEY));
        assert_eq!(MAINNET_PARAMS.fixed_point_key, Some(FIXED_POINT_KEY));
        assert_eq!(TESTNET_PARAMS.fixed_point_key, Some(TESTNET_FIXED_POINT_KEY));
        let keys = [FIXED_POINT_KEY, TESTNET_FIXED_POINT_KEY, LOCAL_FIXED_POINT_KEY];
        assert!(keys[0] != keys[1] && keys[0] != keys[2] && keys[1] != keys[2]);
        // Each is a key at all: a point on the curve
        assert!(keys.iter().all(|key| secp256k1::XOnlyPublicKey::from_slice(key).is_ok()));

        // What one network's key signs says nothing on another, and neither does the same key's message
        let (main, test) = (MAINNET_PARAMS.genesis.hash, TESTNET_PARAMS.genesis.hash);
        let point = FixedPoint::sign(&LOCAL_FIXED_POINT_SECRET, main, 1, Some(Hash::from_bytes([9; 32]))).unwrap();
        assert!(!point.is_signed_by(&FIXED_POINT_KEY, main) && !point.is_signed_by(&LOCAL_FIXED_POINT_KEY, test));
        assert!(point.is_signed_by(&LOCAL_FIXED_POINT_KEY, main));
    }

    #[test]
    fn the_newest_message_is_the_one_held() {
        let network = Hash::from_bytes([1; 32]);
        let point = |serial, block: Option<u8>| FixedPoint::sign(&SECRET, network, serial, block.map(|b| Hash::from_bytes([b; 32]))).unwrap();
        let cell = FixedPointCell::default();
        assert_eq!((cell.newest(), cell.block()), (None, None));

        assert!(cell.take(point(10, Some(2))));
        assert_eq!(cell.block(), Some(Hash::from_bytes([2; 32])));
        assert!(!cell.take(point(10, Some(3))), "the same serial again");
        assert!(!cell.take(point(9, Some(3))), "an older one");
        assert_eq!(cell.block(), Some(Hash::from_bytes([2; 32])));

        // Off, and on again: each is one more message
        assert!(cell.take(point(11, None)));
        assert_eq!(cell.block(), None);
        assert_eq!(cell.newest().map(|point| point.serial), Some(11));
        assert!(!cell.take(point(10, Some(2))), "a block of before the end does not come back");
        assert!(cell.take(point(12, Some(4))));
        assert_eq!(cell.block(), Some(Hash::from_bytes([4; 32])));

        // A copy of the cell is the same cell
        let copy = cell.clone();
        assert!(copy.take(point(13, Some(5))));
        assert_eq!(cell.block(), Some(Hash::from_bytes([5; 32])));
    }
}
