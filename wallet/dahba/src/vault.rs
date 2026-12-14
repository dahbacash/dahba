//! Password encryption for what the wallet keeps on disk: Argon2id turns the password into a key,
//! XChaCha20-Poly1305 encrypts with it.

use argon2::Argon2;
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadInPlace, KeyInit},
};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::Error;

const MAGIC: &[u8; 6] = b"DAHBA1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
/// Where the salt ends and the nonce starts
const SALT_END: usize = MAGIC.len() + SALT_LEN;
/// Where the sealed contents start
const SEALED_BEGINS: usize = SALT_END + NONCE_LEN;
/// What sealing adds after them
const TAG_LEN: usize = 16;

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

    /// Seals what `write` puts after what the file begins with, there where it was written: a
    /// wallet that mined saves hundreds of megabytes, and [`Self::seal`] holds them three times
    /// over. `size`: about how many bytes `write` writes. The file is one that `seal` makes.
    pub fn seal_from(&self, size: usize, write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut nonce = [0; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let mut file = Vec::with_capacity(SEALED_BEGINS + size + TAG_LEN);
        file.extend_from_slice(MAGIC);
        file.extend_from_slice(&self.salt);
        file.extend_from_slice(&nonce);
        write(&mut file);
        let tag = self.cipher().encrypt_in_place_detached(XNonce::from_slice(&nonce), b"", &mut file[SEALED_BEGINS..]).expect("encryption");
        file.extend_from_slice(&tag);
        file
    }

    /// Opens a sealed file where it is, and gives back its bytes as the contents: what
    /// [`Self::unseal`] gives, without holding the file a second time
    pub fn unseal_whole(&self, mut file: Vec<u8>) -> Result<Vec<u8>, Error> {
        let end = file.len().checked_sub(TAG_LEN).filter(|end| *end >= SEALED_BEGINS).ok_or(Error::CorruptFile)?;
        let nonce = *XNonce::from_slice(&file[SALT_END..SEALED_BEGINS]);
        let tag = *chacha20poly1305::Tag::from_slice(&file[end..]);
        self.cipher().decrypt_in_place_detached(&nonce, b"", &mut file[SEALED_BEGINS..end], &tag).map_err(|_| Error::WrongPassword)?;
        file.truncate(end);
        file.drain(..SEALED_BEGINS);
        Ok(file)
    }

    pub fn unseal(&self, file: &[u8]) -> Result<Vec<u8>, Error> {
        let (nonce, ciphertext) = file.get(SALT_END..).and_then(|body| body.split_at_checked(NONCE_LEN)).ok_or(Error::CorruptFile)?;
        self.cipher().decrypt(XNonce::from_slice(nonce), ciphertext).map_err(|_| Error::WrongPassword)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sealed_where_it_is_written_is_the_file_that_sealing_makes() {
        let vault = Vault::derive("a password", [7; SALT_LEN]);
        let contents: Vec<u8> = (0..100_000u32).flat_map(|number| number.to_le_bytes()).collect();
        let (sealed, in_place) = (vault.seal(&contents), vault.seal_from(contents.len(), |file| file.extend_from_slice(&contents)));
        assert_eq!(sealed.len(), in_place.len());
        // Either way of opening opens either file
        for file in [&sealed, &in_place] {
            assert_eq!(vault.unseal(file).unwrap(), contents);
            assert_eq!(vault.unseal_whole(file.clone()).unwrap(), contents);
            assert_eq!(Vault::open("a password", file).unwrap().1, contents);
        }
        // Nothing sealed, and a file that was changed or cut short
        assert_eq!(vault.unseal_whole(vault.seal_from(0, |_| ())).unwrap(), Vec::<u8>::new());
        let mut changed = in_place.clone();
        changed[SEALED_BEGINS + 5] ^= 1;
        assert!(vault.unseal_whole(changed).is_err());
        assert!(vault.unseal_whole(in_place[..SEALED_BEGINS + 3].to_vec()).is_err());
        assert!(Vault::derive("another", [7; SALT_LEN]).unseal_whole(in_place).is_err());
    }
}
