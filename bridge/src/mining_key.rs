//! Miners that give a mining key instead of an address.
//!
//! Every block reward is paid to a private address. A miner that names the same address in all its
//! blocks is paid privately all the same, but its blocks can be told to be by one miner. A mining
//! key (`dahbamine1...`, shown by the wallet) lets the bridge move on to a new address of the
//! miner's wallet every hour instead (`REWARD_ADDRESS_KEPT`: rewards are added up by address and
//! paid out every ten minutes, so an address kept that long is one coin a payout and not one a block).
//!
//! The key can see what the wallet receives, so it is kept in memory and nowhere else. From here
//! on the bridge knows such a miner by its wallet's first private address, which is what logs and
//! statistics show.
//!
//! On the main network a miner has to give a mining key. The test networks take a plain address
//! too.

use dahba_shielded::address::{KeptAddress, MiningKey, encode_address};
use kaspa_addresses::{Address, Prefix, Version};
use parking_lot::Mutex;
use std::{collections::HashMap, sync::LazyLock};

/// A miner that gave a mining key: the key, and the address its blocks name for the time being
struct Miner {
    key: MiningKey,
    kept: KeptAddress<dahba_shielded::orchard::Address>,
}

static KEYS: LazyLock<Mutex<HashMap<String, Miner>>> = LazyLock::new(Default::default);

/// If `text` is a mining key, remembers it and returns the address the bridge knows its miner by
pub fn register(text: &str) -> Option<String> {
    let (network, key) = MiningKey::decode(text)?;
    let name = encode_address(network, &key.default_address());
    // A miner that signs in again goes on with the address its blocks name
    KEYS.lock().entry(name.clone()).or_insert_with(|| Miner { key, kept: Default::default() });
    Some(name)
}

/// The same for what a miner signs in with: an address or a mining key, then optionally a dot and
/// more (its worker name). Anything else comes back as it was.
pub fn register_login(login: &str) -> String {
    let (first, rest) = login.split_once('.').map_or((login, None), |(first, rest)| (first, Some(rest)));
    match (register(first), rest) {
        (Some(name), Some(rest)) => format!("{name}.{rest}"),
        (Some(name), None) => name,
        (None, _) => login.to_string(),
    }
}

/// What a miner that signs in with an address on the main network is told
pub const MINING_KEY_NEEDED: &str = "On the main network, mine with your wallet's mining key (dahbamine1..., in the Dahba app under Settings), not an address. \
     An address would be in every block you find, so all your blocks could be told to be yours.";

/// Whether a miner known by this address may mine here: one that gave a mining key may, and one
/// that gave a plain address only on a test network
pub fn check_miner(miner: &str) -> Result<(), String> {
    if KEYS.lock().contains_key(miner) {
        return Ok(());
    }
    match Address::try_from(miner) {
        Ok(address) if address.prefix == Prefix::Mainnet => Err(MINING_KEY_NEEDED.to_string()),
        Ok(_) => Ok(()),
        Err(e) => Err(format!("Could not decode address {miner}: {e}")),
    }
}

/// The address the next block of `miner` names for its reward: one of its wallet's if the miner
/// gave a mining key, a new one every hour, and otherwise, on a test network, the address it gave
pub fn reward_address(miner: &str) -> Result<Address, String> {
    reward_address_at(miner, std::time::Instant::now())
}

/// The same for a block made at `now`
fn reward_address_at(miner: &str, now: std::time::Instant) -> Result<Address, String> {
    check_miner(miner)?;
    let address = Address::try_from(miner).map_err(|e| format!("Could not decode address {miner}: {e}"))?;
    Ok(match KEYS.lock().get(miner) {
        Some(miner) => {
            let named = miner.kept.get_at(now, || miner.key.fresh_address());
            Address::new(address.prefix, Version::Shielded, &named.to_raw_address_bytes())
        }
        None => address,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dahba_shielded::orchard::keys::{FullViewingKey, Scope, SpendingKey};
    use kaspa_consensus_core::network::NetworkType;

    #[test]
    fn a_mining_key_gives_a_new_address_every_hour_and_an_address_gives_itself() {
        let spending_key: SpendingKey = Option::from(SpendingKey::from_bytes([9; 32])).unwrap();
        let viewing_key = FullViewingKey::from(&spending_key).to_ivk(Scope::External);
        let key = MiningKey::new(viewing_key.clone()).encode(NetworkType::Devnet);

        // The miner is known by its wallet's address, with or without a worker name
        let name = register(&key).unwrap();
        assert!(name.starts_with("dahbadev1z"));
        assert_eq!(register_login(&format!("{key}.rig1")), format!("{name}.rig1"));
        assert_eq!(register_login(&key), name);
        assert_eq!(register_login("someone.rig1"), "someone.rig1");

        // Block after block the same address, so that a payout is one coin: until the hour is over
        use dahba_shielded::address::REWARD_ADDRESS_KEPT;
        let start = std::time::Instant::now();
        let first = reward_address_at(&name, start).unwrap();
        assert_eq!(reward_address_at(&name, start + REWARD_ADDRESS_KEPT / 2).unwrap(), first);
        assert_eq!(reward_address_at(&name, start + REWARD_ADDRESS_KEPT - std::time::Duration::from_secs(1)).unwrap(), first);
        let second = reward_address_at(&name, start + REWARD_ADDRESS_KEPT).unwrap();
        assert_ne!(first, second);
        assert_eq!(reward_address_at(&name, start + REWARD_ADDRESS_KEPT + REWARD_ADDRESS_KEPT / 2).unwrap(), second);
        // A miner that signs in again, or with another machine, goes on with the same one
        assert_eq!(register_login(&format!("{key}.rig2")), format!("{name}.rig2"));
        assert_eq!(reward_address_at(&name, start + REWARD_ADDRESS_KEPT + REWARD_ADDRESS_KEPT / 2).unwrap(), second);
        for address in [&first, &second] {
            assert_eq!(address.version, Version::Shielded);
            assert!(address.to_string().starts_with("dahbadev1z"));
            let raw: [u8; 43] = address.payload.as_slice().try_into().unwrap();
            let address = Option::from(dahba_shielded::orchard::Address::from_raw_address_bytes(&raw)).unwrap();
            assert!(viewing_key.diversifier_index(&address).is_some(), "the wallet knows it as its own");
        }

        // An address without a key is named as it is, block after block
        let other: SpendingKey = Option::from(SpendingKey::from_bytes([8; 32])).unwrap();
        let plain = encode_address(NetworkType::Devnet, &FullViewingKey::from(&other).address_at(0u32, Scope::External));
        assert_eq!(register(&plain), None);
        assert_eq!(reward_address(&plain).unwrap().to_string(), plain);
        assert_eq!(reward_address(&plain).unwrap(), reward_address(&plain).unwrap());
        assert!(reward_address("nonsense").is_err());
    }

    #[test]
    fn the_main_network_takes_a_mining_key_and_no_address() {
        let spending_key: SpendingKey = Option::from(SpendingKey::from_bytes([7; 32])).unwrap();
        let viewing_key = FullViewingKey::from(&spending_key);
        let key = MiningKey::new(viewing_key.to_ivk(Scope::External)).encode(NetworkType::Mainnet);

        // A mining key: an address of the wallet's that is not the one the wallet shows
        let name = register(&key).unwrap();
        assert!(name.starts_with("dahba1z"));
        assert_eq!(check_miner(&name), Ok(()));
        assert_ne!(reward_address(&name).unwrap().to_string(), name);

        // A plain address, private or public, is turned away with a reason
        let plain = encode_address(NetworkType::Mainnet, &FullViewingKey::from(&spending_key).address_at(5u32, Scope::External));
        assert!(plain.starts_with("dahba1z"));
        assert_eq!(check_miner(&plain), Err(MINING_KEY_NEEDED.to_string()));
        assert_eq!(reward_address(&plain), Err(MINING_KEY_NEEDED.to_string()));
        let public = Address::new(Prefix::Mainnet, Version::PubKey, &[3; 32]).to_string();
        assert_eq!(check_miner(&public), Err(MINING_KEY_NEEDED.to_string()));

        // A test network still takes one
        let test = encode_address(NetworkType::Testnet, &viewing_key.address_at(5u32, Scope::External));
        assert_eq!(check_miner(&test), Ok(()));
        assert_eq!(reward_address(&test).unwrap().to_string(), test);
        assert!(check_miner("nonsense").is_err());
    }
}
