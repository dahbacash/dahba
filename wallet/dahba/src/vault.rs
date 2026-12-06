//! Password encryption for what the wallet keeps on disk: Argon2id turns the password into a key,
//! XChaCha20-Poly1305 encrypts with it.

use argon2::Argon2;
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit},
};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::Error;

const MAGIC: &[u8; 6] = b"DAHBA1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
/// Where the salt ends and the nonce starts
const SALT_END: usize = MAGIC.len() + SALT_LEN;

/// The key of an unlocked wallet. Deriving it is slow on purpose, so it is done once per unlock and
/// kept for saving. It is wiped from memory when the wallet locks.
pub struct Vault {
    salt: [u8; SALT_LEN],
    key: Zeroizing<[u8; 32]>,
}

impl Vault {
    fn derive(password: &str, salt: [u8; SALT_LEN]) -> Self {
        let mut key = Zeroizing::new([0; 32]);
        Argon2::default().hash_password_into(password.as_bytes(), &salt, key.as_mut()).expect("valid Argon2 parameters");
        Self { salt, key }
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(self.key.as_slice().into())
    }

    /// A vault for a new wallet
    pub fn create(password: &str) -> Self {
        let mut salt = [0; SALT_LEN];
        rand::thread_rng().fill_bytes(&mut salt);
        Self::derive(password, salt)
    }

    /// The vault which sealed `file`, if `password` is right
    pub fn open(password: &str, file: &[u8]) -> Result<(Self, Vec<u8>), Error> {
        let salt = file.get(MAGIC.len()..SALT_END).filter(|_| file.starts_with(MAGIC)).ok_or(Error::CorruptFile)?;
        let vault = Self::derive(password, salt.try_into().expect("checked length"));
        let contents = vault.unseal(file)?;
        Ok((vault, contents))
    }

    pub fn seal(&self, contents: &[u8]) -> Vec<u8> {
        let mut nonce = [0; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ciphertext = self.cipher().encrypt(XNonce::from_slice(&nonce), contents).expect("encryption");
        [MAGIC.as_slice(), &self.salt, &nonce, &ciphertext].concat()
    }

    pub fn unseal(&self, file: &[u8]) -> Result<Vec<u8>, Error> {
        let (nonce, ciphertext) = file.get(SALT_END..).and_then(|body| body.split_at_checked(NONCE_LEN)).ok_or(Error::CorruptFile)?;
        self.cipher().decrypt(XNonce::from_slice(nonce), ciphertext).map_err(|_| Error::WrongPassword)
    }

    /// Hands an open wallet on to the app's next run, which then needs no password: the key, sealed
    /// under a key made for this one handing-over. The two halves go separate ways (the sealed key
    /// through a file, the one-time key never near a disk), and either alone opens nothing.
    pub fn hand_on(&self) -> (Vec<u8>, OneTimeKey) {
        let mut once = Zeroizing::new([0; 32]);
        rand::thread_rng().fill_bytes(once.as_mut());
        let carrier = Self { salt: [0; SALT_LEN], key: once };
        (carrier.seal(self.key.as_slice()), OneTimeKey(carrier.key))
    }

    /// The vault which sealed `file`, from the two halves `hand_on` gave in place of the password
    pub fn handed_on(sealed: &[u8], once: &OneTimeKey, file: &[u8]) -> Result<(Self, Vec<u8>), Error> {
        let carrier = Self { salt: [0; SALT_LEN], key: once.0.clone() };
        let key = Zeroizing::new(carrier.unseal(sealed)?);
        let key: [u8; 32] = key.as_slice().try_into().map_err(|_| Error::CorruptFile)?;
        let salt = file.get(MAGIC.len()..SALT_END).filter(|_| file.starts_with(MAGIC)).ok_or(Error::CorruptFile)?;
        let vault = Self { salt: salt.try_into().expect("checked length"), key: Zeroizing::new(key) };
        let contents = vault.unseal(file)?;
        Ok((vault, contents))
    }
}

/// The key one handing-over of an open wallet is sealed under (`Vault::hand_on`). It is wiped from
/// memory when it is dropped.
pub struct OneTimeKey(Zeroizing<[u8; 32]>);

impl OneTimeKey {
    /// As text, for a variable of the next run
    pub fn to_text(&self) -> Zeroizing<String> {
        Zeroizing::new(self.0.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let mut key = Zeroizing::new([0; 32]);
        if text.len() != 64 || !text.is_ascii() {
            return None;
        }
        for (byte, pair) in key.iter_mut().zip(text.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An open wallet is handed on in two halves, and the wallet file opens with both and with
    /// nothing less
    #[test]
    fn a_handed_on_wallet_opens_with_both_halves_only() {
        let vault = Vault::create("correct horse battery");
        let file = vault.seal(b"the seed phrase");
        let (sealed, once) = vault.hand_on();
        let once = OneTimeKey::from_text(&once.to_text()).expect("the key reads back from its text");
        let (opened, contents) = Vault::handed_on(&sealed, &once, &file).unwrap();
        assert_eq!(contents, b"the seed phrase");
        // What it opened is the same vault: it reads what the first one seals, and the other way round
        assert_eq!(opened.unseal(&vault.seal(b"later")).unwrap(), b"later");
        assert_eq!(vault.unseal(&opened.seal(b"later still")).unwrap(), b"later still");

        // The key of another handing-over, or the sealed half of another wallet, opens nothing
        let (_, another) = vault.hand_on();
        assert!(Vault::handed_on(&sealed, &another, &file).is_err());
        let (of_another_wallet, its_key) = Vault::create("another password").hand_on();
        assert!(Vault::handed_on(&of_another_wallet, &its_key, &file).is_err());
        // Each handing-over is sealed anew
        assert_ne!(vault.hand_on().0, sealed);
        for text in ["", "zz", &"g".repeat(64), &"0".repeat(63), &"é".repeat(32)] {
            assert!(OneTimeKey::from_text(text).is_none(), "{text:?} is no key");
        }
    }
}
