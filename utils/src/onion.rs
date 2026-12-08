//! Peers that are reached as Tor onion services.
//!
//! A node that hides its address behind Tor can still take connections: it runs an onion service,
//! and whoever knows the service's public key reaches it through Tor without learning where it
//! is. Such a peer has no IP address. So that everything that keeps peers by address goes on
//! working (the address store, the list of connected peers, bans), an onion peer stands in the
//! node's books under an address made from its key: `fd87:d87e:eb43::/48` (the range Bitcoin used
//! for the same purpose) followed by the first ten bytes of the key. That range is private by
//! its number and is never a peer's own address on the internet.
//!
//! The key itself is kept beside it, here: what goes over the wire to other nodes is the key, and
//! a connection is opened to the onion name the key gives.

use crate::networking::IpAddress;
use std::{
    collections::HashMap,
    format,
    net::{IpAddr, Ipv6Addr},
    string::String,
    sync::{LazyLock, RwLock},
};

pub const KEY_LEN: usize = 32;
const PREFIX: [u8; 6] = [0xfd, 0x87, 0xd8, 0x7e, 0xeb, 0x43];
/// The most keys that are kept. The address store keeps fewer addresses than this.
const KEYS_AT_MOST: usize = 16 * 1024;

/// The public key of an onion service (version 3): what its `.onion` name is made of
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct OnionKey(pub [u8; KEY_LEN]);

impl OnionKey {
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        Some(Self(bytes.try_into().ok()?))
    }

    /// The address this peer goes by in the node's books
    pub fn stand_in(&self) -> IpAddress {
        let mut octets = [0u8; 16];
        octets[..6].copy_from_slice(&PREFIX);
        octets[6..].copy_from_slice(&self.0[..10]);
        IpAddress::new(IpAddr::V6(Ipv6Addr::from(octets)))
    }

    /// The two bytes a name carries so that a mistyped one is told apart
    fn checksum(&self) -> [u8; 2] {
        use sha3::{Digest, Sha3_256};
        let mut hasher = Sha3_256::new();
        hasher.update(b".onion checksum");
        hasher.update(self.0);
        hasher.update([VERSION]);
        let hash = hasher.finalize();
        [hash[0], hash[1]]
    }

    /// The name the service is reached by: 56 letters and `.onion`
    pub fn name(&self) -> String {
        let mut bytes = [0u8; KEY_LEN + 3];
        bytes[..KEY_LEN].copy_from_slice(&self.0);
        bytes[KEY_LEN..KEY_LEN + 2].copy_from_slice(&self.checksum());
        bytes[KEY_LEN + 2] = VERSION;
        format!("{}.onion", base32(&bytes))
    }

    /// The key a name stands for, if it is the name of an onion service
    pub fn from_name(name: &str) -> Option<Self> {
        let letters = name.strip_suffix(".onion")?;
        if letters.len() != 56 {
            return None;
        }
        let mut bytes = [0u8; KEY_LEN + 3];
        let (mut held, mut bits, mut at) = (0u32, 0u32, 0usize);
        for letter in letters.bytes() {
            let value = match letter.to_ascii_lowercase() {
                letter @ b'a'..=b'z' => letter - b'a',
                digit @ b'2'..=b'7' => digit - b'2' + 26,
                _ => return None,
            };
            held = ((held << 5) | value as u32) & 0xfff;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                bytes[at] = (held >> bits) as u8;
                at += 1;
            }
        }
        let key = Self::from_slice(&bytes[..KEY_LEN])?;
        (bytes[KEY_LEN + 2] == VERSION && bytes[KEY_LEN..KEY_LEN + 2] == key.checksum()).then_some(key)
    }
}

/// The version of onion services in use, the third
const VERSION: u8 = 3;

/// RFC 4648 base 32 in small letters. 35 bytes give 56 letters with nothing to pad.
fn base32(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut text = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut held, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        held = (held << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            text.push(LETTERS[((held >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        text.push(LETTERS[((held << (5 - bits)) & 31) as usize] as char);
    }
    text
}

/// Whether `ip` is in the range onion peers stand in under
/// Whether a connection runs through an onion service: one this node made to a peer that is
/// one, or one that came in through this node's own service, which hands it on from this machine
pub fn is_link(peer: IpAddr, outbound: bool) -> bool {
    if outbound { is_stand_in(peer) } else { peer.is_loopback() && own().is_some() }
}

/// Two nodes behind Tor can each connect to the other's onion service, and one connection is
/// enough. Kept is the one made by the node whose service has the lower address, which both work
/// out alike. `peer` is the address the other node's service stands in under; the answer is
/// whether the connection this node made is the one to keep.
pub fn own_dial_is_kept(peer: IpAddr) -> bool {
    own().is_none_or(|(own, _)| own.stand_in().0 < peer)
}

pub fn is_stand_in(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(ip) if ip.octets()[..6] == PREFIX)
}

static KEYS: LazyLock<RwLock<HashMap<Ipv6Addr, OnionKey>>> = LazyLock::new(Default::default);
static OWN: RwLock<Option<(OnionKey, u16)>> = RwLock::new(None);

/// Keeps the key of an onion peer and gives the address it stands in under. None when another
/// key already stands in under that address (the first one stays), or when no more are kept.
pub fn remember(key: OnionKey) -> Option<IpAddress> {
    let stand_in = key.stand_in();
    let IpAddr::V6(ip) = stand_in.0 else { unreachable!("a stand-in is an IPv6 address") };
    let mut keys = KEYS.write().unwrap();
    match keys.get(&ip) {
        Some(known) => (*known == key).then_some(stand_in),
        None if keys.len() >= KEYS_AT_MOST => None,
        None => {
            keys.insert(ip, key);
            Some(stand_in)
        }
    }
}

/// The key of the onion peer that stands in under `ip`
pub fn key_of(ip: IpAddr) -> Option<OnionKey> {
    match ip {
        IpAddr::V6(ip) => KEYS.read().unwrap().get(&ip).copied(),
        IpAddr::V4(_) => None,
    }
}

/// Lets go of the key that stands in under `ip`
pub fn forget(ip: IpAddr) {
    if let IpAddr::V6(ip) = ip {
        KEYS.write().unwrap().remove(&ip);
    }
}

/// The onion service this process runs for its own node, and the port it answers on
pub fn own() -> Option<(OnionKey, u16)> {
    *OWN.read().unwrap()
}

pub fn set_own(own: Option<(OnionKey, u16)>) {
    *OWN.write().unwrap() = own;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{string::ToString, vec::Vec};

    /// The name of a key, against one worked out apart from this code, by the rule in Tor's
    /// specification (rend-spec-v3, "Encoding onion addresses"): base 32 of the key, two bytes of
    /// SHA3-256(".onion checksum" | key | 3), and the version 3
    #[test]
    fn a_key_gives_its_onion_name() {
        let key = OnionKey::from_slice(&hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")).unwrap();
        assert_eq!(key.name(), "25njqamcweflpvkl73j4szahhihoc4xt3ktcgjnpaingr5yhkenl5sid.onion");
        assert_eq!(key.name().len(), 56 + ".onion".len());
        assert_eq!(OnionKey::from_name(&key.name()), Some(key));
        assert_eq!(OnionKey::from_name(&key.name().to_uppercase().replace(".ONION", ".onion")), Some(key));
        // One letter off, and a name that is not one
        assert_eq!(OnionKey::from_name("25njqamcweflpvkl73j4szahhihoc4xt3ktcgjnpaingr5yhkenl5sie.onion"), None);
        assert_eq!(OnionKey::from_name("35njqamcweflpvkl73j4szahhihoc4xt3ktcgjnpaingr5yhkenl5sid.onion"), None);
        assert_eq!(OnionKey::from_name("seed.dahba.cash"), None);
        assert!(OnionKey::from_slice(&[0u8; 31]).is_none());
    }

    /// Of two connections between two nodes behind Tor both keep the same one: the one made by
    /// the node whose service has the lower address. (The only test that sets this node's service.)
    #[test]
    fn two_nodes_keep_the_same_connection() {
        let (low, high) = (OnionKey([1; 32]), OnionKey([2; 32]));
        let loopback = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        // Without a service nothing comes in through Tor
        assert!(own_dial_is_kept(high.stand_in().0));
        assert!(!is_link(loopback, false));
        set_own(Some((low, 26111)));
        assert!(own_dial_is_kept(high.stand_in().0));
        assert!(is_link(loopback, false) && !is_link(loopback, true));
        assert!(is_link(high.stand_in().0, true) && !is_link(high.stand_in().0, false));
        set_own(Some((high, 26111)));
        assert!(!own_dial_is_kept(low.stand_in().0));
        set_own(None);
    }

    #[test]
    fn an_onion_peer_stands_in_under_a_private_address() {
        let key = OnionKey([7u8; 32]);
        let stand_in = key.stand_in();
        assert_eq!(stand_in.to_string(), "fd87:d87e:eb43:707:707:707:707:707");
        assert!(is_stand_in(stand_in.0));
        assert!(!stand_in.is_publicly_routable(), "never taken for an address on the internet");
        assert!(!is_stand_in("fd87:d87e:eb44::1".parse().unwrap()));
        assert!(!is_stand_in("10.0.0.1".parse().unwrap()));

        assert_eq!(remember(key), Some(stand_in));
        assert_eq!(remember(key), Some(stand_in), "known already");
        assert_eq!(key_of(stand_in.0), Some(key));
        // Another key whose first ten bytes are the same would stand in under the same address
        let mut other = [7u8; 32];
        other[31] = 9;
        assert_eq!(remember(OnionKey(other)), None, "the first one stays");
        assert_eq!(key_of(stand_in.0), Some(key));
        forget(stand_in.0);
        assert_eq!(key_of(stand_in.0), None);
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
    }
}
