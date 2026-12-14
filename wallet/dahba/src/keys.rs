//! Everything a wallet owns comes from one seed phrase: its public addresses (BIP 32/44, like a Kaspa
//! wallet but under Dahba's own coin type) and its private address (ZIP 32, like a Zcash wallet).
//!
//! A public address is quantum-safe: the hash of a script that asks for two signatures, the
//! Schnorr one of the BIP 44 key and a hash-based one, SLH-DSA (`kaspa_txscript::quantum`). The
//! SLH-DSA keys come from the seed through hashes alone, so nothing a quantum computer learns from
//! a Schnorr key leads to them.
//!
//! Two kinds of address were handed out before and are still found and spent: the same script
//! with a lattice signature (ML-DSA) in place of the hash-based one, and before that the Schnorr
//! key itself.

use dahba_shielded::{
    address::MiningKey,
    orchard::{
        self,
        keys::{FullViewingKey, IncomingViewingKey, Scope, SpendingKey},
    },
};
use kaspa_addresses::{Address, Version};
use kaspa_bip32::{ChildNumber, DerivationPath, ExtendedPrivateKey, Language, Mnemonic};
use kaspa_consensus_core::{network::NetworkType, tx::ScriptPublicKey};
use kaspa_txscript::{
    extract_script_pub_key_address, pay_to_script_hash_script,
    quantum::{Scheme, quantum_safe_script},
    script_class::ScriptClass,
};
use rand::{RngCore, rngs::OsRng};
use secp256k1::{SECP256K1, SecretKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::Mutex,
};
use zeroize::Zeroizing;

use crate::Error;

/// "DAH" in ASCII. Not Kaspa's coin type, so a seed phrase used in both gives unrelated keys.
const COIN_TYPE: u32 = 0x44_41_48;

/// What the SLH-DSA keys of the public addresses are derived under (BLAKE3's key derivation).
/// Never change it: the addresses of every wallet follow from it.
const HASH_BASED_KEYS_CONTEXT: &str = "Dahba 2026-12-04 hash-based public address keys";

/// The same for the ML-DSA keys of the addresses handed out before. Never change it either.
/// What a wallet's place is named and sealed with (see `crate::place`)
const PLACE_CONTEXT: &str = "Dahba 2026-12-07 wallet place";
const LATTICE_KEYS_CONTEXT: &str = "Dahba 2026-12-04 quantum-safe public address keys";

/// Which public address: `change` selects the wallet's internal chain
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyPath {
    pub change: bool,
    pub index: u32,
}

/// The SLH-DSA public key of a public address
pub type HashBasedKey = [u8; 32];

/// The second key of a quantum-safe address, as its script holds it: what the script pushes last,
/// before the opcode that checks it
pub(crate) fn second_key(scheme: Scheme, script: &[u8]) -> Option<&[u8]> {
    let (_, keys) = script.split_last()?;
    keys.get(keys.len().checked_sub(scheme.public_key_len())?..)
}

pub(crate) struct Keys {
    pub network: NetworkType,
    account: ExtendedPrivateKey<SecretKey>,
    /// What the SLH-DSA key of every public address is made from
    hash_based_root: Zeroizing<[u8; 32]>,
    /// What the ML-DSA key of every address of the kind before is made from
    lattice_root: Zeroizing<[u8; 32]>,
    /// What the wallet's place at a node is named and sealed with
    pub(crate) place_root: Zeroizing<[u8; 32]>,
    /// The scripts of the quantum-safe addresses known so far. An SLH-DSA key takes milliseconds
    /// to make, tens of them in a browser.
    scripts: Mutex<HashMap<(Scheme, KeyPath), Vec<u8>>>,
    /// The addresses whose hash-based key was made from the phrase since the wallet opened. The
    /// key of any other came from what an earlier session saved (see [`Keys::recall`]).
    made_here: Mutex<HashSet<KeyPath>>,
    pub spending_key: SpendingKey,
    pub viewing_key: FullViewingKey,
    /// The key every private address of the wallet is made from, and by which the wallet knows a
    /// block reward as its own
    pub(crate) receiving_key: IncomingViewingKey,
}

/// A new seed phrase of 12 or 24 words.
///
/// Whoever can guess the random bytes behind a phrase owns the wallet, so they come straight from
/// the operating system's generator: no generator of our own stands in between, and there is
/// nothing weaker to fall back on. When the system cannot give them, no phrase is made.
pub fn new_phrase(words: usize) -> Result<String, Error> {
    let length = match words {
        12 => 16,
        24 => 32,
        _ => return Err(Error::BadWordCount),
    };
    let mut entropy = Zeroizing::new(vec![0; length]);
    OsRng.try_fill_bytes(&mut entropy).map_err(|_| Error::NoRandomness)?;
    if !looks_random(&entropy) {
        return Err(Error::NoRandomness);
    }
    phrase_of(&entropy)
}

/// The BIP 39 phrase which stands for these random bytes: every bit of them is in its words
fn phrase_of(entropy: &[u8]) -> Result<String, Error> {
    let mnemonic = Mnemonic::from_entropy(entropy.to_vec(), Language::English).map_err(|_| Error::NoRandomness)?;
    Ok(mnemonic.phrase().to_owned())
}

/// Whether the bytes could have come from a working generator. One that is stuck, or a buffer
/// which was never filled, repeats itself: fewer than a quarter of the bytes are different. For
/// real random bytes the odds of that are below one in a trillion trillion.
fn looks_random(bytes: &[u8]) -> bool {
    bytes.iter().collect::<HashSet<_>>().len() >= bytes.len() / 4
}

impl Keys {
    pub fn from_phrase(phrase: &str, network: NetworkType) -> Result<Self, Error> {
        let phrase = Zeroizing::new(phrase.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
        let mnemonic = Mnemonic::new(phrase.as_str(), Language::English).map_err(|_| Error::BadSeedPhrase)?;
        let seed = mnemonic.to_seed("");
        let path = DerivationPath::from_str(&format!("m/44'/{COIN_TYPE}'/0'")).expect("a valid path");
        let account = ExtendedPrivateKey::<SecretKey>::new(seed.as_bytes())
            .and_then(|master| master.derive_path(&path))
            .map_err(|_| Error::BadSeedPhrase)?;
        let hash_based_root = Zeroizing::new(blake3::derive_key(HASH_BASED_KEYS_CONTEXT, seed.as_bytes()));
        let lattice_root = Zeroizing::new(blake3::derive_key(LATTICE_KEYS_CONTEXT, seed.as_bytes()));
        let place_root = Zeroizing::new(blake3::derive_key(PLACE_CONTEXT, seed.as_bytes()));
        let spending_key = dahba_shielded::spending_key_from_seed(seed.as_bytes(), COIN_TYPE).ok_or(Error::BadSeedPhrase)?;
        let viewing_key = FullViewingKey::from(&spending_key);
        let receiving_key = viewing_key.to_ivk(Scope::External);
        let (scripts, made_here) = (Mutex::new(HashMap::new()), Mutex::new(HashSet::new()));
        Ok(Self { network, account, hash_based_root, lattice_root, place_root, scripts, made_here, spending_key, viewing_key, receiving_key })
    }

    pub fn secret_key(&self, path: KeyPath) -> SecretKey {
        let child = |index, key: &ExtendedPrivateKey<SecretKey>| {
            key.derive_child(ChildNumber::new(index, false).expect("a small index")).expect("derivation does not fail in practice")
        };
        *child(path.index, &child(u32::from(path.change), &self.account)).private_key()
    }

    /// What the quantum-safe key pair of a public address is made from: as many bytes as the
    /// scheme asks for, drawn from the scheme's own root by the address's place in the wallet
    pub fn quantum_safe_seed(&self, scheme: Scheme, path: KeyPath) -> Zeroizing<Vec<u8>> {
        let mut which = [0; 5];
        which[0] = u8::from(path.change);
        which[1..].copy_from_slice(&path.index.to_le_bytes());
        let root = match scheme {
            Scheme::SlhDsa => &self.hash_based_root,
            Scheme::MlDsa => &self.lattice_root,
        };
        let mut seed = Zeroizing::new(vec![0; scheme.seed_len()]);
        // The first 32 bytes of this are BLAKE3's keyed hash, which the ML-DSA seeds have been from the start
        blake3::Hasher::new_keyed(root).update(&which).finalize_xof().fill(&mut seed);
        seed
    }

    /// The script of a quantum-safe address whose second key is `key`
    fn script_with(&self, scheme: Scheme, path: KeyPath, key: &[u8]) -> Vec<u8> {
        let (schnorr, _) = self.secret_key(path).x_only_public_key(SECP256K1);
        quantum_safe_script(scheme, &schnorr.serialize(), key).expect("keys of fixed, valid sizes")
    }

    /// Makes the script of a quantum-safe address from the phrase, whatever is known of it so far
    fn make_script(&self, scheme: Scheme, path: KeyPath) -> Vec<u8> {
        let script = self.script_with(scheme, path, &scheme.public_key(&self.quantum_safe_seed(scheme, path)));
        self.scripts.lock().expect("no panic while held").insert((scheme, path), script.clone());
        if scheme == Scheme::SlhDsa {
            self.made_here.lock().expect("no panic while held").insert(path);
        }
        script
    }

    /// The script a quantum-safe address is the hash of: it asks for the address's two signatures.
    /// For finding the wallet's funds and for spending them, where a wrong script does nothing.
    pub fn public_script(&self, scheme: Scheme, path: KeyPath) -> Vec<u8> {
        let known = self.scripts.lock().expect("no panic while held").get(&(scheme, path)).cloned();
        known.unwrap_or_else(|| self.make_script(scheme, path))
    }

    /// The hash-based key of an address, as its script has it. A wallet saves it, and one that
    /// opens later gives it back through [`Keys::recall`].
    pub fn hash_based_key(&self, path: KeyPath) -> HashBasedKey {
        second_key(Scheme::SlhDsa, &self.public_script(Scheme::SlhDsa, path))
            .and_then(|key| key.try_into().ok())
            .expect("the script was made with a key of this length")
    }

    /// Takes the hash-based key of an address from what an earlier session saved, so that this
    /// one does not make it again. A key made from the phrase since is not replaced.
    pub fn recall(&self, path: KeyPath, key: &HashBasedKey) {
        let script = self.script_with(Scheme::SlhDsa, path, key);
        self.scripts.lock().expect("no panic while held").entry((Scheme::SlhDsa, path)).or_insert(script);
    }

    /// The same keys once more, for a second wallet of the same phrase. The hash-based keys made
    /// so far go with them: making one takes tens of milliseconds in a browser.
    pub fn again(&self) -> Self {
        Self {
            network: self.network,
            account: self.account.clone(),
            hash_based_root: self.hash_based_root.clone(),
            lattice_root: self.lattice_root.clone(),
            place_root: self.place_root.clone(),
            scripts: Mutex::new(self.scripts.lock().expect("no panic while held").clone()),
            made_here: Mutex::new(self.made_here.lock().expect("no panic while held").clone()),
            spending_key: self.spending_key.clone(),
            viewing_key: self.viewing_key.clone(),
            receiving_key: self.receiving_key.clone(),
        }
    }

    /// Drops every key which came from what was saved
    pub fn forget_recalled(&self) {
        let made_here = self.made_here.lock().expect("no panic while held");
        self.scripts
            .lock()
            .expect("no panic while held")
            .retain(|(scheme, path), _| *scheme != Scheme::SlhDsa || made_here.contains(path));
    }

    /// The addresses whose hash-based key was made from the phrase since the wallet opened
    #[cfg(test)]
    pub fn made_here(&self) -> HashSet<KeyPath> {
        self.made_here.lock().expect("no panic while held").clone()
    }

    fn script_address(&self, script: &[u8]) -> Address {
        extract_script_pub_key_address(&pay_to_script_hash_script(script), self.network.into()).expect("a script hash has an address")
    }

    /// A public address of the wallet. The chain sees its keys only when its funds are spent.
    ///
    /// Its hash-based key is one made from the phrase since the wallet opened, never one that
    /// was saved: this is the address the wallet shows and pays its change to, and coins paid to
    /// an address with a wrong key in it could never be spent.
    pub fn public_address(&self, path: KeyPath) -> Address {
        let made_here = self.made_here.lock().expect("no panic while held").contains(&path);
        let script = if made_here { self.public_script(Scheme::SlhDsa, path) } else { self.make_script(Scheme::SlhDsa, path) };
        self.script_address(&script)
    }

    /// The addresses the same place in the wallet had before: the one whose script asks for a
    /// lattice signature, and before that the Schnorr key itself. No longer handed out; funds paid
    /// to one are still found and spent.
    pub fn earlier_public_addresses(&self, path: KeyPath) -> [Address; 2] {
        let (public_key, _) = self.secret_key(path).x_only_public_key(SECP256K1);
        let lattice = self.script_address(&self.public_script(Scheme::MlDsa, path));
        [lattice, Address::new(self.network.into(), Version::PubKey, &public_key.serialize())]
    }

    /// Which signature beside the Schnorr one spends the wallet's funds at this script: none for
    /// the earliest kind of address
    pub fn scheme_of(&self, path: KeyPath, script: &ScriptPublicKey) -> Option<Scheme> {
        if ScriptClass::from_script(script) != ScriptClass::ScriptHash {
            return None;
        }
        let is = |scheme| pay_to_script_hash_script(&self.public_script(scheme, path)) == *script;
        Some(if is(Scheme::SlhDsa) { Scheme::SlhDsa } else { Scheme::MlDsa })
    }

    /// The wallet's first private address
    pub fn private_address(&self) -> orchard::Address {
        self.private_address_at(0)
    }

    /// One of the wallet's private addresses. They all pay the same balance, and nobody but the
    /// wallet can tell that two of them belong together.
    pub fn private_address_at(&self, index: u32) -> orchard::Address {
        self.viewing_key.address_at(index, Scope::External)
    }

    /// Where the wallet sends its own private change
    pub fn private_change_address(&self) -> orchard::Address {
        self.viewing_key.address_at(0u32, Scope::Internal)
    }

    /// Whether a private address is one of this wallet's. Its many addresses look unrelated to
    /// everyone else.
    pub fn owns(&self, address: &orchard::Address) -> bool {
        self.receiving_key.diversifier_index(address).is_some()
    }

    /// What a miner needs to pay this wallet at addresses of its own, a new one every hour (see [`MiningKey`])
    pub fn mining_key(&self) -> MiningKey {
        MiningKey::new(self.receiving_key.clone())
    }

    /// What finds this wallet's block rewards in a node's book of them
    pub fn book(&self) -> crate::book::Book {
        crate::book::Book::new(self.receiving_key.clone(), self.viewing_key.clone())
    }

    /// The keys that find this wallet's notes on the chain: payments in, and its own change
    pub fn incoming_viewing_keys(&self) -> [IncomingViewingKey; 2] {
        [self.viewing_key.to_ivk(Scope::External), self.viewing_key.to_ivk(Scope::Internal)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_phrase_has_the_asked_length_and_opens_a_wallet() {
        for words in [12, 24] {
            let phrase = new_phrase(words).unwrap();
            assert_eq!(phrase.split(' ').count(), words);
            assert!(Keys::from_phrase(&phrase, NetworkType::Simnet).is_ok());
        }
        assert!(matches!(new_phrase(18), Err(Error::BadWordCount)));
    }

    /// Fixed for good: a wallet restored years from now has to arrive at the same addresses
    #[test]
    fn public_addresses_follow_from_the_phrase() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let keys = Keys::from_phrase(phrase, NetworkType::Mainnet).unwrap();
        let first = KeyPath { change: false, index: 0 };
        let address = keys.public_address(first).to_string();
        assert!(address.starts_with("dahba1q") && address.len() == 67, "{address}");
        assert_eq!(address, FIRST_ADDRESS);
        let [lattice, key] = keys.earlier_public_addresses(first).map(|address| address.to_string());
        assert_eq!(lattice, FIRST_LATTICE_ADDRESS);
        assert_eq!(key, FIRST_KEY_ADDRESS);

        // Every place in the wallet has its own keys of every kind
        let mut scripts = HashSet::new();
        let mut seeds = HashSet::new();
        for scheme in Scheme::ALL {
            for change in [false, true] {
                for index in 0..4 {
                    let path = KeyPath { change, index };
                    let script = keys.public_script(scheme, path);
                    assert_eq!(keys.scheme_of(path, &pay_to_script_hash_script(&script)), Some(scheme));
                    assert!(scripts.insert(script));
                    assert!(seeds.insert(keys.quantum_safe_seed(scheme, path).to_vec()));
                }
            }
        }
        // No seed of one kind is the start of a seed of the other
        assert!(seeds.iter().all(|seed| seeds.iter().all(|other| seed == other || !other.starts_with(&seed[..32]))));
        // And another phrase shares none of them
        let other =
            Keys::from_phrase("legal winner thank year wave sausage worth useful legal winner thank yellow", NetworkType::Mainnet)
                .unwrap();
        assert!(Scheme::ALL.iter().all(|&scheme| !seeds.contains(&*other.quantum_safe_seed(scheme, first))));
    }

    const FIRST_ADDRESS: &str = "dahba1qgkv8cgq2p3sh29kc5rvqukef9w5keejqwngw30kcpsy0asu2xesv4jlzc257";
    const FIRST_LATTICE_ADDRESS: &str = "dahba1qg3gjl2fcf8vg5j0wz2rda23qn52e0vua0e5l75r8uxtucvg69nry98yjtk4n";
    const FIRST_KEY_ADDRESS: &str = "dahba1qzavvy60j0d33dnk56cngrn5rfes4sc0rexqg0txjpf2wz7vlch8xvnhypf2l";

    #[test]
    fn new_phrases_never_repeat_and_use_the_whole_word_list() {
        for (words, rounds) in [(12, 8000), (24, 4000)] {
            let mut phrases = HashSet::new();
            let mut used = HashSet::new();
            for _ in 0..rounds {
                let phrase = new_phrase(words).unwrap();
                used.extend(phrase.split(' ').map(str::to_owned));
                assert!(phrases.insert(phrase), "the same phrase came twice");
            }
            assert_eq!(used.len(), 2048, "{words}-word phrases leave words of the list out");
        }
    }

    /// The test vectors of BIP 39: another wallet which follows the standard reads the same phrase
    #[test]
    fn a_phrase_is_the_standard_one_for_its_bytes() {
        let cases: [(&[u8], &str); 4] = [
            (&[0x00; 16], "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"),
            (&[0x7f; 16], "legal winner thank year wave sausage worth useful legal winner thank yellow"),
            (
                &[0x80; 32],
                "letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic avoid letter \
                 advice cage absurd amount doctor acoustic bless",
            ),
            (&[0xff; 32], "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo vote"),
        ];
        for (entropy, phrase) in cases {
            assert_eq!(phrase_of(entropy).unwrap(), phrase);
        }
    }

    #[test]
    fn bytes_of_a_stuck_generator_are_refused() {
        assert!(!looks_random(&[0; 16]));
        assert!(!looks_random(&[0xff; 32]));
        assert!(!looks_random(&[1, 2, 3].repeat(11)[..32]));
        assert!(looks_random(&(0..16).collect::<Vec<u8>>()));
    }
}
