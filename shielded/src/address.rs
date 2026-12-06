//! Shielded addresses as text. They are written like every address of the network: its word, the
//! digit `1`, and a body in the address alphabet with a checksum (`dahba1z...`). The first letter of
//! the body tells the two kinds apart: `z` for a shielded address, `q` for a transparent one.

use kaspa_addresses::{Address as TextAddress, AddressError as TextError, Prefix, SEPARATOR, Version, decode_body, encode_body};
use kaspa_consensus_core::network::NetworkType;
use orchard::{
    Address,
    keys::{DiversifierIndex, IncomingViewingKey},
};
use rand::Rng;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("not an address of this network (expected it to start with {0}1)")]
    WrongPrefix(&'static str),
    #[error("not a private address (a private address starts with {0}1z)")]
    NotPrivate(&'static str),
    #[error("the address contains a character that is not allowed")]
    BadCharacter,
    #[error("the address is mistyped (checksum mismatch)")]
    BadChecksum,
    #[error("the address is not valid")]
    Invalid,
}

/// The word every address of a network starts with
pub fn prefix(network: NetworkType) -> &'static str {
    match network {
        NetworkType::Mainnet => "dahba",
        NetworkType::Testnet => "dahbatest",
        NetworkType::Simnet => "dahbasim",
        NetworkType::Devnet => "dahbadev",
    }
}

pub fn encode_address(network: NetworkType, address: &Address) -> String {
    TextAddress::new(network.into(), Version::Shielded, &address.to_raw_address_bytes()).to_string()
}

pub fn decode_address(network: NetworkType, text: &str) -> Result<Address, AddressError> {
    let word = prefix(network);
    let address = TextAddress::try_from(text.trim()).map_err(|err| match err {
        TextError::MissingPrefix | TextError::InvalidPrefix(_) => AddressError::WrongPrefix(word),
        TextError::DecodingError(_) => AddressError::BadCharacter,
        TextError::BadChecksum => AddressError::BadChecksum,
        _ => AddressError::Invalid,
    })?;
    if address.prefix != Prefix::from(network) {
        return Err(AddressError::WrongPrefix(word));
    }
    if address.version != Version::Shielded {
        return Err(AddressError::NotPrivate(word));
    }
    let raw: [u8; 43] = address.payload.as_slice().try_into().map_err(|_| AddressError::Invalid)?;
    Option::from(Address::from_raw_address_bytes(&raw)).ok_or(AddressError::Invalid)
}

/// What a miner is given instead of an address: the key from which a wallet's private addresses are
/// made. With it the miner names a new address in every block, so that no two of its blocks can be
/// told to be by the same miner, and the wallet finds every reward.
///
/// Whoever holds it can see what the wallet receives (not what it spends or sends), and cannot spend
/// anything. As text it is `dahbamine1` followed by its 64 bytes, in the alphabet and with the
/// checksum of addresses. Its own word keeps it from being taken for an address.
#[derive(Clone, Debug)]
pub struct MiningKey(IncomingViewingKey);

/// The prefix of mining keys on a network
pub fn mining_key_prefix(network: NetworkType) -> &'static str {
    match network {
        NetworkType::Mainnet => "dahbamine",
        NetworkType::Testnet => "dahbaminetest",
        NetworkType::Simnet => "dahbaminesim",
        NetworkType::Devnet => "dahbaminedev",
    }
}

impl MiningKey {
    pub fn new(key: IncomingViewingKey) -> Self {
        Self(key)
    }

    /// The wallet's first private address: the one it shows to be paid at
    pub fn default_address(&self) -> Address {
        self.0.address_at(0u32)
    }

    /// One of the wallet's 2^88 addresses, picked at random. All of them pay the same wallet and no
    /// two can be linked without the key.
    pub fn fresh_address(&self) -> Address {
        let mut index = [0u8; 11];
        crate::rng().fill_bytes(&mut index);
        self.0.address_at(DiversifierIndex::from(index))
    }

    pub fn encode(&self, network: NetworkType) -> String {
        let prefix = mining_key_prefix(network);
        format!("{prefix}{SEPARATOR}{}", encode_body(prefix, &self.0.to_bytes()))
    }

    /// Reads a mining key of any network, and says which network it is of. `None` if `text` is not one.
    pub fn decode(text: &str) -> Option<(NetworkType, Self)> {
        let (prefix, body) = text.trim().rsplit_once(SEPARATOR)?;
        let network = [NetworkType::Mainnet, NetworkType::Testnet, NetworkType::Simnet, NetworkType::Devnet]
            .into_iter()
            .find(|network| mining_key_prefix(*network) == prefix)?;
        let raw: [u8; 64] = decode_body(prefix, body).ok()?.try_into().ok()?;
        Some((network, Self(Option::from(IncomingViewingKey::from_bytes(&raw))?)))
    }
}
