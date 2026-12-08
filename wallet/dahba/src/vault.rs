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
#[derive(Clone)]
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
}
