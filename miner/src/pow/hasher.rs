use crate::Hash;

#[derive(Clone, Copy)]
pub(super) struct PowHasher([u64; 25]);

#[derive(Clone, Copy)]
pub(super) struct HeavyHasher;

impl PowHasher {
    // The initial state of `cSHAKE256("ProofOfWorkHash")`
    // [10] -> 1123092876221303310 ^ 0x04(padding byte) = 1123092876221303306
    // [16] -> 10306167911662716186 ^ 0x8000000000000000(final padding) = 1082795874807940378
    #[rustfmt::skip]
    const INITIAL_STATE: [u64; 25] = [
        1242148031264380989, 3008272977830772284, 2188519011337848018, 1992179434288343456, 8876506674959887717,
        5399642050693751366, 1745875063082670864, 8605242046444978844, 17936695144567157056, 3343109343542796272,
        1123092876221303306, 4963925045340115282, 17037383077651887893, 16629644495023626889, 12833675776649114147,
        3784524041015224902, 1082795874807940378, 13952716920571277634, 13411128033953605860, 15060696040649351053,
        9928834659948351306, 5237849264682708699, 12825353012139217522, 6706187291358897596, 196324915476054915,
    ];
    #[inline(always)]
    pub(super) fn new(pre_pow_hash: Hash, timestamp: u64) -> Self {
        let mut start = Self::INITIAL_STATE;
        for (&pre_pow_word, state_word) in pre_pow_hash.0.iter().zip(start.iter_mut()) {
            *state_word ^= pre_pow_word;
        }
        start[4] ^= timestamp;
        Self(start)
    }

    #[inline(always)]
    pub(super) fn finalize_with_nonce(mut self, nonce: u64) -> Hash {
        self.0[9] ^= nonce;
        super::keccak::f1600(&mut self.0);
        Hash::new(self.0[..4].try_into().unwrap())
    }
}

impl HeavyHasher {
    /// "DahbaHeavyHash", filled up with zeroes to the length of a BLAKE3 key.
    ///
    /// This is the one step where Dahba differs from Kaspa, which hashes with cSHAKE256("HeavyHash") here.
    /// The node's side of it is `DahbaHeavyHash` in `crypto/hashes/src/pow_hashers.rs`.
    pub(super) const KEY: [u8; blake3::KEY_LEN] = {
        let name = b"DahbaHeavyHash";
        let mut key = [0u8; blake3::KEY_LEN];
        let mut i = 0;
        while i < name.len() {
            key[i] = name[i];
            i += 1;
        }
        key
    };

    #[inline(always)]
    pub(super) fn hash(in_hash: Hash) -> Hash {
        Hash::from_le_bytes(*blake3::keyed_hash(&Self::KEY, &in_hash.to_le_bytes()).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use crate::pow::hasher::{HeavyHasher, PowHasher};
    use crate::Hash;
    use sha3::digest::{ExtendableOutput, Update, XofReader};
    use sha3::{CShake256, CShake256Core};

    const PROOF_OF_WORK_DOMAIN: &[u8] = b"ProofOfWorkHash";

    #[test]
    fn test_pow_hash() {
        let timestamp: u64 = 5435345234;
        let nonce: u64 = 432432432;
        let pre_pow_hash = Hash::from_le_bytes([42; 32]);
        let hasher = PowHasher::new(pre_pow_hash, timestamp);
        let hash1 = hasher.finalize_with_nonce(nonce);

        let hasher = CShake256::from_core(CShake256Core::new(PROOF_OF_WORK_DOMAIN))
            .chain(pre_pow_hash.to_le_bytes())
            .chain(timestamp.to_le_bytes())
            .chain([0u8; 32])
            .chain(nonce.to_le_bytes());
        let mut hash2 = [0u8; 32];
        hasher.finalize_xof().read(&mut hash2);
        assert_eq!(Hash::from_le_bytes(hash2), hash1);
    }

    #[test]
    fn test_heavy_hash() {
        let mut key = [0u8; 32];
        key[..14].copy_from_slice(b"DahbaHeavyHash");
        assert_eq!(HeavyHasher::KEY, key);

        let val = Hash::from_le_bytes([42; 32]);
        assert_eq!(HeavyHasher::hash(val).to_le_bytes(), *blake3::keyed_hash(&key, &[42; 32]).as_bytes());
    }
}

#[cfg(all(test, feature = "bench"))]
mod benches {
    extern crate test;

    use self::test::{black_box, Bencher};
    use super::{HeavyHasher, PowHasher};
    use crate::Hash;

    #[bench]
    pub fn bench_pow_hash(bh: &mut Bencher) {
        let timestamp: u64 = 5435345234;
        let mut nonce: u64 = 432432432;
        let pre_pow_hash = Hash::from_le_bytes([42; 32]);
        let mut hasher = PowHasher::new(pre_pow_hash, timestamp);

        bh.iter(|| {
            for _ in 0..100 {
                black_box(&mut hasher);
                black_box(&mut nonce);
                black_box(hasher.finalize_with_nonce(nonce));
            }
        });
    }

    #[bench]
    pub fn bench_heavy_hash(bh: &mut Bencher) {
        let mut data = Hash::from_le_bytes([42; 32]);
        bh.iter(|| {
            for _ in 0..100 {
                black_box(&mut data);
                black_box(HeavyHasher::hash(data));
            }
        });
    }
}
