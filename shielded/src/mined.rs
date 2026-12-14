//! The nullifiers of many block rewards of one wallet, made a batch at a time.
//!
//! A wallet that mined holds a coin for every reward, and where every block pays its miner a
//! coin of its own that is a coin for every block it found. To count one it needs the
//! nullifier that spending it will show. Made the plain way ([`reward_note`] and then
//! `Note::nullifier`), a nullifier costs a millisecond: the library works a note's commitment
//! out twice, and with every one of them the point of the address (a hash to the curve, twice),
//! the point `K` (another), and three multiplications of a point that is the same for every
//! note.
//!
//! Here the same nullifier is made from the same parts, with what does not change kept:
//!
//! - the points every note shares (the Sinsemilla table, `Q`, `R`, `K`) are made once, and
//!   `R` and `K` as tables that a multiplication reads 32 points from;
//! - what a note commitment hashes begins with the address and the amount, which rewards of one
//!   miner share: the hash is carried up to there once per address and amount;
//! - the commitment is made once, and the division that reads a point's coordinate is shared by
//!   the whole batch.
//!
//! What comes out is `DeriveNullifier` of the Zcash protocol (§ 4.16) for a note of this pool's
//! version, bit for bit what the library gives: `mined_nullifiers_are_the_library_s` holds the
//! two against each other, and the wallet holds one of every batch against the library as it
//! goes (`dahba_wallet::book`).
//!
//! Where the library would give no note (a seed that gives no key, once in 2^250), this gives
//! none either; where Sinsemilla's addition has no result (as rarely) this gives a wrong one,
//! which nobody can bring about and which the wallet's check of every batch would not hide.

use crate::pool_version;
use kaspa_consensus_core::{
    shielded::{SHIELDED_ADDRESS_SIZE, reward_note_seeds},
    tx::TransactionId,
};
use orchard::{
    Address,
    keys::FullViewingKey,
    note::NoteVersion,
};
use pasta_curves::{
    arithmetic::{CurveAffine, CurveExt},
    group::{
        Curve, Group, GroupEncoding,
        ff::{Field, FromUniformBytes, PrimeField},
    },
    pallas,
};
use std::{collections::HashMap, sync::OnceLock};
use zcash_spec::PrfExpand;

/// The bits of a Sinsemilla chunk
const K: usize = sinsemilla::K;

/// How many bits of what a note commitment hashes are the same for every note of one address
/// and amount: the address's two points and the amount
const SHARED_BITS: usize = 256 + 256 + 64;

/// How many whole chunks those bits fill, and how many bits are left over for the next chunk
const SHARED_CHUNKS: usize = SHARED_BITS / K;
const SHARED_LEFT: usize = SHARED_BITS % K;

/// The bits of a field element that are hashed
const BASE_BITS: usize = 255;

/// The chunks that differ from note to note: the bits left over, ρ and ψ, filled up with zeros
const OWN_CHUNKS: usize = (SHARED_LEFT + 2 * BASE_BITS).div_ceil(K);

/// A point that is multiplied often: for each byte of the number, the point times every value
/// the byte can have, so that a multiplication adds 32 points and doubles none
struct Table(Vec<pallas::Affine>);

impl Table {
    fn new(base: pallas::Point) -> Self {
        let mut points = Vec::with_capacity(32 * 255);
        let mut byte = base;
        for _ in 0..32 {
            let mut times = byte;
            for _ in 0..255 {
                points.push(times);
                times += byte;
            }
            // `times` is the point times 256 now: the next byte's one
            byte = times;
        }
        let mut table = vec![pallas::Affine::default(); points.len()];
        pallas::Point::batch_normalize(&points, &mut table);
        Self(table)
    }

    fn times(&self, number: &pallas::Scalar) -> pallas::Point {
        let mut sum = pallas::Point::identity();
        for (at, byte) in number.to_repr().iter().enumerate() {
            if *byte != 0 {
                sum += self.0[at * 255 + usize::from(*byte) - 1];
            }
        }
        sum
    }
}

/// What every note shares
struct Shared {
    /// Sinsemilla's table: a point for every value a chunk can have
    chunks: Vec<pallas::Affine>,
    /// Where the hash of a note commitment begins
    begins: pallas::Point,
    /// The point a commitment's randomness multiplies, and the one a nullifier's number does
    blinds: Table,
    nullifies: Table,
    /// The point of an address whose own would be the identity
    no_address: pallas::Point,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| {
        let chunks = sinsemilla::SINSEMILLA_S.iter().map(|(x, y)| pallas::Affine::from_xy(*x, *y).expect("a point of the table")).collect();
        // As `sinsemilla::CommitDomain::new("z.cash:Orchard-NoteCommit")` makes them
        let begins = pallas::Point::hash_to_curve(sinsemilla::Q_PERSONALIZATION)(b"z.cash:Orchard-NoteCommit-M");
        let blinds = pallas::Point::hash_to_curve("z.cash:Orchard-NoteCommit-r")(&[]);
        let nullifies = pallas::Point::hash_to_curve("z.cash:Orchard")(b"K");
        let no_address = pallas::Point::hash_to_curve("z.cash:Orchard-gd")(&[]);
        Shared { chunks, begins, blinds: Table::new(blinds), nullifies: Table::new(nullifies), no_address }
    })
}

/// Bits in the order Sinsemilla takes them, kept in words
#[derive(Clone, Copy)]
struct Bits {
    words: [u64; 9],
    len: usize,
}

impl Bits {
    fn new() -> Self {
        Self { words: [0; 9], len: 0 }
    }

    /// The first `bits` bits of `bytes`, each byte's lowest bit first
    fn push(&mut self, bytes: &[u8], bits: usize) {
        for at in 0..bits {
            if bytes[at / 8] >> (at % 8) & 1 == 1 {
                self.words[self.len / 64] |= 1 << (self.len % 64);
            }
            self.len += 1;
        }
    }

    /// The chunk that begins at bit `at`
    fn chunk(&self, at: usize) -> usize {
        let (word, bit) = (at / 64, at % 64);
        let mut chunk = self.words[word] >> bit;
        if bit + K > 64 && word + 1 < self.words.len() {
            chunk |= self.words[word + 1] << (64 - bit);
        }
        (chunk & ((1 << K) - 1)) as usize
    }
}

/// One step of Sinsemilla's hash: the sum so far twice, and the chunk's point
fn step(sum: pallas::Point, chunk: usize) -> pallas::Point {
    sum.double() + shared().chunks[chunk]
}

/// What the notes of one address and amount share
struct Begun {
    /// The address's two points as the note commitment hashes them
    address_point: [u8; 32],
    key_point: [u8; 32],
    amount: [u8; 8],
    /// The hash up to the last whole chunk of them, and the bits left over
    sum: pallas::Point,
    left: Bits,
}

impl Begun {
    /// `None` for bytes that are no address
    fn new(address: &[u8; SHIELDED_ADDRESS_SIZE], value: u64) -> Option<Self> {
        // The library says whether these bytes are an address (its key is a point, and not the identity)
        Option::<Address>::from(Address::from_raw_address_bytes(address))?;
        // The address's point: its diversifier hashed to the curve (`diversify_hash`)
        let point = pallas::Point::hash_to_curve("z.cash:Orchard-gd")(&address[..11]);
        let point = if bool::from(point.is_identity()) { shared().no_address } else { point };
        let address_point = point.to_bytes();
        let key_point: [u8; 32] = address[11..].try_into().expect("an address is that long");
        let amount = value.to_le_bytes();
        let mut bits = Bits::new();
        bits.push(&address_point, 256);
        bits.push(&key_point, 256);
        bits.push(&amount, 64);
        let mut sum = shared().begins;
        for chunk in 0..SHARED_CHUNKS {
            sum = step(sum, bits.chunk(chunk * K));
        }
        let mut left = Bits::new();
        for at in SHARED_CHUNKS * K..SHARED_BITS {
            let bit = [(bits.words[at / 64] >> (at % 64) & 1) as u8];
            left.push(&bit, 1);
        }
        Some(Self { address_point, key_point, amount, sum, left })
    }
}

/// A block reward: what its note is made from
#[derive(Clone, Copy, Debug)]
pub struct Mined<'a> {
    /// The coinbase transaction that pays it, and which of its outputs
    pub coinbase_id: TransactionId,
    pub index: u32,
    /// The address the output names
    pub address: &'a [u8; SHIELDED_ADDRESS_SIZE],
    pub value: u64,
}

/// A wallet's key for the nullifiers of the rewards it mined
pub struct MinedKey {
    nullifying: pallas::Base,
}

impl MinedKey {
    pub fn new(viewing: &FullViewingKey) -> Self {
        // A viewing key's bytes: the key that checks spends, the one that makes nullifiers, the
        // one that blinds addresses
        let nullifying: [u8; 32] = viewing.to_bytes()[32..64].try_into().expect("a viewing key is that long");
        let nullifying = Option::from(pallas::Base::from_repr(nullifying)).expect("a viewing key holds a field element there");
        Self { nullifying }
    }

    /// The nullifier of each of these rewards, were it the wallet's: what `reward_note` and
    /// `Note::nullifier` give. `None` for one that is no note. Whether a reward is the wallet's
    /// is not asked here.
    pub fn nullifiers(&self, rewards: &[Mined<'_>]) -> Vec<Option<[u8; 32]>> {
        let mut begun: HashMap<(&[u8; SHIELDED_ADDRESS_SIZE], u64), Option<Begun>> = HashMap::new();
        let points: Vec<Option<pallas::Point>> = rewards
            .iter()
            .map(|reward| {
                let begun = begun.entry((reward.address, reward.value)).or_insert_with(|| Begun::new(reward.address, reward.value));
                self.point(begun.as_ref()?, reward)
            })
            .collect();
        // One division for all of them
        let made: Vec<pallas::Point> = points.iter().flatten().copied().collect();
        let mut plain = vec![pallas::Affine::default(); made.len()];
        pallas::Point::batch_normalize(&made, &mut plain);
        let mut plain = plain.into_iter();
        points
            .iter()
            .map(|point| {
                point.as_ref()?;
                let point = plain.next().expect("one for each that was made");
                // A point's first coordinate, and zero for the identity (`extract_p`)
                let first = Option::from(point.coordinates()).map_or(pallas::Base::ZERO, |both: pasta_curves::arithmetic::Coordinates<pallas::Affine>| *both.x());
                Some(first.to_repr())
            })
            .collect()
    }

    /// The point whose first coordinate is the reward's nullifier
    fn point(&self, begun: &Begun, reward: &Mined<'_>) -> Option<pallas::Point> {
        let (rho_bytes, seed) = reward_note_seeds(reward.coinbase_id, reward.index);
        // ρ is a field element, and the seed gives a key to encrypt with: or there is no note
        let rho: pallas::Base = Option::from(pallas::Base::from_repr(rho_bytes))?;
        let encrypts = pallas::Scalar::from_uniform_bytes(&PrfExpand::ORCHARD_ESK.with(&seed, &rho_bytes));
        if bool::from(encrypts.is_zero()) {
            return None;
        }
        let psi = pallas::Base::from_uniform_bytes(&PrfExpand::PSI.with(&seed, &rho_bytes));
        let psi_bytes = psi.to_repr();
        // The randomness of the commitment, as this pool's notes make it
        let blinding = match pool_version().note_version() {
            NoteVersion::V2 => pallas::Scalar::from_uniform_bytes(&PrfExpand::ORCHARD_RCM.with(&seed, &rho_bytes)),
            NoteVersion::V3 => {
                let mut hash = blake2b_simd::Params::new().hash_length(64).personal(b"Zcash_ExpandSeed").to_state();
                hash.update(&seed);
                hash.update(&[0x0B]);
                hash.update(&begun.address_point);
                hash.update(&begun.key_point);
                hash.update(&begun.amount);
                hash.update(&rho_bytes);
                hash.update(&psi_bytes);
                pallas::Scalar::from_uniform_bytes(hash.finalize().as_array())
            }
        };
        // The commitment: the hash carried on over ρ and ψ, and the randomness times its point
        let mut bits = begun.left;
        bits.push(&rho_bytes, BASE_BITS);
        bits.push(&psi_bytes, BASE_BITS);
        let mut sum = begun.sum;
        for chunk in 0..OWN_CHUNKS {
            sum = step(sum, bits.chunk(chunk * K));
        }
        let commitment = sum + shared().blinds.times(&blinding);
        // The nullifier's number: the key and ρ hashed, and ψ; read as a number of the other field
        let hashed = poseidon::Hash::<_, poseidon::P128Pow5T3, poseidon::ConstantLength<2>, 3, 2>::init().hash([self.nullifying, rho]);
        let number: pallas::Scalar = Option::from(pallas::Scalar::from_repr((hashed + psi).to_repr()))?;
        Some(shared().nullifies.times(&number) + commitment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reward::reward_note;
    use orchard::keys::{Scope, SpendingKey};

    fn viewing(seed: u8) -> FullViewingKey {
        FullViewingKey::from(&Option::<SpendingKey>::from(SpendingKey::from_bytes([seed; 32])).expect("a spending key"))
    }

    fn id(number: u64) -> TransactionId {
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&number.to_le_bytes());
        bytes[8..16].copy_from_slice(&number.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
        TransactionId::from_bytes(bytes)
    }

    #[test]
    fn mined_nullifiers_are_the_library_s() {
        let (mine, theirs) = (viewing(7), viewing(9));
        // Addresses of the wallet's and of another, several rewards to each, the amounts a
        // block has paid and some it never will
        let addresses: Vec<[u8; SHIELDED_ADDRESS_SIZE]> = (0u32..6)
            .map(|at| mine.address_at(at, Scope::External).to_raw_address_bytes())
            .chain((0u32..3).map(|at| theirs.address_at(at, Scope::External).to_raw_address_bytes()))
            .collect();
        let values = [539_000_000u64, 179_500_000, 665_000_000_000_000, 1, 0, u64::MAX];
        let mut rewards = Vec::new();
        for number in 0..600u64 {
            let address = &addresses[(number % addresses.len() as u64) as usize];
            let value = values[(number / 7 % values.len() as u64) as usize];
            rewards.push(Mined { coinbase_id: id(number / 3), index: (number % 5) as u32, address, value });
        }
        let key = MinedKey::new(&mine);
        let made = key.nullifiers(&rewards);
        assert_eq!(made.len(), rewards.len());
        for (reward, made) in rewards.iter().zip(&made) {
            let note = reward_note(reward.coinbase_id, reward.index, reward.address, reward.value).expect("a note");
            assert_eq!(*made, Some(note.nullifier(&mine).to_bytes()), "{reward:?}");
        }
        // A batch of one, and none
        assert_eq!(key.nullifiers(&rewards[..1]), made[..1]);
        assert!(key.nullifiers(&[]).is_empty());
        // Another wallet's key gives other nullifiers for the same rewards
        let other = MinedKey::new(&theirs).nullifiers(&rewards[..9]);
        for ((reward, other), made) in rewards.iter().zip(&other).zip(&made) {
            let note = reward_note(reward.coinbase_id, reward.index, reward.address, reward.value).expect("a note");
            assert_eq!(*other, Some(note.nullifier(&theirs).to_bytes()));
            assert_ne!(other, made);
        }
    }

    #[test]
    fn bytes_that_are_no_address_give_no_nullifier() {
        let mine = viewing(7);
        let good = mine.address_at(0u32, Scope::External).to_raw_address_bytes();
        // No point has this for its bytes
        let mut bad = good;
        bad[11..].copy_from_slice(&[0xff; 32]);
        assert!(reward_note(id(1), 0, &bad, 5).is_none());
        let rewards = [
            Mined { coinbase_id: id(1), index: 0, address: &bad, value: 5 },
            Mined { coinbase_id: id(1), index: 0, address: &good, value: 5 },
        ];
        let made = MinedKey::new(&mine).nullifiers(&rewards);
        assert_eq!(made[0], None);
        assert_eq!(made[1], Some(reward_note(id(1), 0, &good, 5).expect("a note").nullifier(&mine).to_bytes()));
    }

    /// A measurement, not a test: what a nullifier costs each way, on one core.
    /// `cargo test --release -p dahba-shielded what_a_mined_nullifier_costs -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, run by name"]
    fn what_a_mined_nullifier_costs() {
        use std::time::Instant;
        let mine = viewing(7);
        let key = MinedKey::new(&mine);
        // One address many times, as a miner that keeps its address is paid; and an address a reward
        for (what, addresses) in [("one address", 1u32), ("an address a reward", 4_096)] {
            let addresses: Vec<[u8; SHIELDED_ADDRESS_SIZE]> = (0..addresses).map(|at| mine.address_at(at, Scope::External).to_raw_address_bytes()).collect();
            let rewards: Vec<Mined<'_>> =
                (0..4_096u64).map(|number| Mined { coinbase_id: id(number), index: 0, address: &addresses[number as usize % addresses.len()], value: 179_500_000 }).collect();
            let began = Instant::now();
            let made = key.nullifiers(&rewards);
            let batch = began.elapsed();
            let began = Instant::now();
            let plain: Vec<Option<[u8; 32]>> =
                rewards[..512].iter().map(|reward| reward_note(reward.coinbase_id, reward.index, reward.address, reward.value).map(|note| note.nullifier(&mine).to_bytes())).collect();
            let library = began.elapsed();
            assert_eq!(made[..512], plain[..]);
            println!(
                "{what}: {:.1} µs a nullifier here, {:.1} µs the library's way",
                batch.as_secs_f64() * 1e6 / rewards.len() as f64,
                library.as_secs_f64() * 1e6 / plain.len() as f64
            );
        }
    }

    #[test]
    fn a_table_multiplies_as_the_curve_does() {
        let base = pallas::Point::hash_to_curve("z.cash:Orchard")(b"K");
        let table = Table::new(base);
        for number in [pallas::Scalar::ZERO, pallas::Scalar::ONE, -pallas::Scalar::ONE, pallas::Scalar::from(0x1_00ff_0100u64), pallas::Scalar::from(u64::MAX).square()] {
            assert_eq!(table.times(&number), base * number);
        }
    }
}
