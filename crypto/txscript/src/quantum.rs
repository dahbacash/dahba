//! The quantum-safe signatures of public addresses.
//!
//! A computer that breaks elliptic curves forges the Schnorr signature an ordinary address is
//! spent with. Two opcodes check signatures that such a computer does not break. Each is a United
//! States standard, and nothing here is invented: the opcode hands the transaction's signature
//! hash to a library.
//!
//! - `OpCheckSigSlhDsa`: SLH-DSA-SHA2-128s (FIPS 205), a signature made of SHA-256 hashes and
//!   nothing else. It rests on what mining and every address already rest on, so it is the one
//!   wallets hand out ([`Scheme::SlhDsa`]).
//! - `OpCheckSigMlDsa`: ML-DSA-44 (FIPS 204), a lattice signature: a third of the size, resting
//!   on newer mathematics ([`Scheme::MlDsa`]).
//!
//! A quantum-safe address is an ordinary script hash address whose script asks for two
//! signatures, the Schnorr one and one of these ([`quantum_safe_script`]). Spending needs both
//! keys, so it stays safe while either kind of signature holds: against a quantum computer because
//! of the second one, and against a flaw found in a much younger library because of Schnorr. Until
//! the funds are spent the chain shows neither key, only a hash of the script.

use crate::{
    opcodes::codes::{OpCheckSigMlDsa, OpCheckSigSlhDsa, OpCheckSigVerify},
    script_builder::{ScriptBuilder, ScriptBuilderResult},
};
use kaspa_txscript_errors::TxScriptError;
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa44};
use slh_dsa::Sha2_128s;

/// The context string of FIPS 204 and FIPS 205: a signature made for anything else is no
/// signature here
pub const SIGNATURE_CONTEXT: &[u8] = b"dahba-tx";

/// Bytes of an SLH-DSA-SHA2-128s public key
pub const SLH_DSA_PUBLIC_KEY_LEN: usize = 32;
/// Bytes of an SLH-DSA-SHA2-128s signature
pub const SLH_DSA_SIGNATURE_LEN: usize = 7856;
/// Bytes an SLH-DSA key pair is made from: the standard's three values of 16 bytes each
/// (`SK.seed`, `SK.prf`, `PK.seed`), in that order
pub const SLH_DSA_SEED_LEN: usize = 48;
/// What one check costs in signature operations. Measured (test `what_a_check_costs`, Apple M6):
/// 63 microseconds against 13 for a Schnorr check. Priced by time, so that a block full of these
/// checks takes a node no longer to verify than a block full of Schnorr ones. The time is that of
/// a processor with SHA-256 instructions, which those of the last years have. Without them the
/// check takes four times as long (250 microseconds on the same machine, `sha2` built without
/// them), and the most a block has room for, 100 checks, takes 25 ms.
pub const SLH_DSA_SIG_OPS: u16 = 5;

/// Bytes of an ML-DSA-44 public key
pub const ML_DSA_PUBLIC_KEY_LEN: usize = 1312;
/// Bytes of an ML-DSA-44 signature
pub const ML_DSA_SIGNATURE_LEN: usize = 2420;
/// Bytes of the seed an ML-DSA key pair is made from
pub const ML_DSA_SEED_LEN: usize = 32;
/// What one check costs in signature operations: 65 microseconds on the same machine
pub const ML_DSA_SIG_OPS: u16 = 5;

/// Which signature a quantum-safe address asks for beside the Schnorr one
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// SLH-DSA-SHA2-128s: hashes only. What wallets hand out.
    SlhDsa,
    /// ML-DSA-44: a lattice. Smaller; addresses made with it stay spendable.
    MlDsa,
}

impl Scheme {
    pub const ALL: [Self; 2] = [Self::SlhDsa, Self::MlDsa];

    pub const fn public_key_len(self) -> usize {
        match self {
            Self::SlhDsa => SLH_DSA_PUBLIC_KEY_LEN,
            Self::MlDsa => ML_DSA_PUBLIC_KEY_LEN,
        }
    }

    pub const fn signature_len(self) -> usize {
        match self {
            Self::SlhDsa => SLH_DSA_SIGNATURE_LEN,
            Self::MlDsa => ML_DSA_SIGNATURE_LEN,
        }
    }

    pub const fn seed_len(self) -> usize {
        match self {
            Self::SlhDsa => SLH_DSA_SEED_LEN,
            Self::MlDsa => ML_DSA_SEED_LEN,
        }
    }

    /// What one check of the scheme costs in signature operations
    pub const fn check_sig_ops(self) -> u16 {
        match self {
            Self::SlhDsa => SLH_DSA_SIG_OPS,
            Self::MlDsa => ML_DSA_SIG_OPS,
        }
    }

    /// The signature operations an input that spends such an address declares: one Schnorr check
    /// and the scheme's own
    pub const fn sig_ops(self) -> u8 {
        1 + self.check_sig_ops() as u8
    }

    const fn opcode(self) -> u8 {
        match self {
            Self::SlhDsa => OpCheckSigSlhDsa,
            Self::MlDsa => OpCheckSigMlDsa,
        }
    }

    /// The public key of the key pair made from `seed`, which has to be [`Self::seed_len`] long
    pub fn public_key(self, seed: &[u8]) -> Vec<u8> {
        match self {
            Self::SlhDsa => slh_dsa_public_key(seed.try_into().expect("a seed of the scheme's length")),
            Self::MlDsa => ml_dsa_public_key(seed.try_into().expect("a seed of the scheme's length")),
        }
    }

    /// Signs `message` with the key pair made from `seed`, which has to be [`Self::seed_len`] long
    pub fn sign(self, seed: &[u8], message: &[u8]) -> Vec<u8> {
        match self {
            Self::SlhDsa => slh_dsa_sign(seed.try_into().expect("a seed of the scheme's length"), message),
            Self::MlDsa => ml_dsa_sign(seed.try_into().expect("a seed of the scheme's length"), message),
        }
    }

    pub fn verify(self, key: &[u8], signature: &[u8], message: &[u8]) -> Result<bool, TxScriptError> {
        match self {
            Self::SlhDsa => slh_dsa_verify(key, signature, message),
            Self::MlDsa => ml_dsa_verify(key, signature, message),
        }
    }
}

/// Whether `signature` is `key`'s SLH-DSA-SHA2-128s signature of `message`. A key or a signature
/// of the wrong length is an error, as a malformed Schnorr key is; any other signature that does
/// not verify is `false`. Every key and every signature of the right length has one reading: both
/// are rows of hashes.
pub fn slh_dsa_verify(key: &[u8], signature: &[u8], message: &[u8]) -> Result<bool, TxScriptError> {
    let key = slh_dsa::VerifyingKey::<Sha2_128s>::try_from(key).map_err(|_| TxScriptError::PubKeyFormat)?;
    let signature = slh_dsa::Signature::<Sha2_128s>::try_from(signature)
        .map_err(|_| TxScriptError::MalformedPush(SLH_DSA_SIGNATURE_LEN, signature.len()))?;
    Ok(key.try_verify_with_context(message, SIGNATURE_CONTEXT, &signature).is_ok())
}

fn slh_dsa_key(seed: &[u8; SLH_DSA_SEED_LEN]) -> slh_dsa::SigningKey<Sha2_128s> {
    // The standard's key generation from its three given values (`slh_keygen_internal`)
    slh_dsa::SigningKey::slh_keygen_internal(&seed[..16], &seed[16..32], &seed[32..])
}

/// The public key of the key pair made from `seed`
pub fn slh_dsa_public_key(seed: &[u8; SLH_DSA_SEED_LEN]) -> Vec<u8> {
    slh_dsa_key(seed).as_ref().to_bytes().to_vec()
}

/// Signs `message` with the key pair made from `seed`. The same message always gets the same
/// signature (the standard's deterministic variant): no random number is drawn, so a weak
/// generator cannot leak the key.
pub fn slh_dsa_sign(seed: &[u8; SLH_DSA_SEED_LEN], message: &[u8]) -> Vec<u8> {
    // Signing only fails for a context longer than 255 bytes
    slh_dsa_key(seed).try_sign_with_context(message, SIGNATURE_CONTEXT, None).expect("the context is short").to_bytes().to_vec()
}

/// Whether `signature` is `key`'s ML-DSA-44 signature of `message`. A key or a signature of the
/// wrong length is an error, as a malformed Schnorr key is; any other signature that does not
/// verify, a non-canonical encoding of a valid one included, is `false`.
pub fn ml_dsa_verify(key: &[u8], signature: &[u8], message: &[u8]) -> Result<bool, TxScriptError> {
    let key = EncodedVerifyingKey::<MlDsa44>::try_from(key).map_err(|_| TxScriptError::PubKeyFormat)?;
    let signature = EncodedSignature::<MlDsa44>::try_from(signature)
        .map_err(|_| TxScriptError::MalformedPush(ML_DSA_SIGNATURE_LEN, signature.len()))?;
    let Some(signature) = ml_dsa::Signature::<MlDsa44>::decode(&signature) else {
        return Ok(false);
    };
    Ok(ml_dsa::VerifyingKey::<MlDsa44>::decode(&key).verify_with_context(message, SIGNATURE_CONTEXT, &signature))
}

/// The public key of the key pair made from `seed`
pub fn ml_dsa_public_key(seed: &[u8; ML_DSA_SEED_LEN]) -> Vec<u8> {
    ml_dsa::SigningKey::<MlDsa44>::from_seed(&(*seed).into()).verifying_key().encode().to_vec()
}

/// Signs `message` with the key pair made from `seed`. The same message always gets the same
/// signature: no random number is drawn, so a weak generator cannot leak the key.
pub fn ml_dsa_sign(seed: &[u8; ML_DSA_SEED_LEN], message: &[u8]) -> Vec<u8> {
    let key = ml_dsa::SigningKey::<MlDsa44>::from_seed(&(*seed).into());
    // Signing only fails for a context longer than 255 bytes
    key.expanded_key().sign_deterministic(message, SIGNATURE_CONTEXT).expect("the context is short").encode().to_vec()
}

/// The script of a quantum-safe address: both a Schnorr signature and one of `scheme` have to be
/// given. The address is this script's hash (`pay_to_script_hash_script`).
pub fn quantum_safe_script(scheme: Scheme, schnorr_public_key: &[u8; 32], public_key: &[u8]) -> ScriptBuilderResult<Vec<u8>> {
    Ok(ScriptBuilder::new()
        .add_data(schnorr_public_key)?
        .add_op(OpCheckSigVerify)?
        .add_data(public_key)?
        .add_op(scheme.opcode())?
        .drain())
}

/// The signature script that spends a quantum-safe address. Each signature is followed by its
/// signature hash type, as everywhere.
pub fn quantum_safe_signature_script(script: &[u8], schnorr_signature: &[u8], signature: &[u8]) -> ScriptBuilderResult<Vec<u8>> {
    Ok(ScriptBuilder::new().add_data(signature)?.add_data(schnorr_signature)?.add_data(script)?.drain())
}

/// How long [`quantum_safe_signature_script`] is, for working out a fee before signing
pub fn quantum_safe_signature_script_len(scheme: Scheme) -> usize {
    let script = quantum_safe_script(scheme, &[0; 32], &vec![0; scheme.public_key_len()]).expect("a script of fixed, valid sizes");
    quantum_safe_signature_script(&script, &[0; 65], &vec![0; scheme.signature_len() + 1]).expect("pushes of fixed, valid sizes").len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineCtx, EngineFlags, TxScriptEngine, caches::Cache, pay_to_script_hash_script};
    use kaspa_consensus_core::{
        hashing::{
            sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
            sighash_type::SIG_HASH_ALL,
        },
        mass::ScriptUnits,
        sign::sign_input,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{PopulatedTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry},
    };

    const SCHNORR: [u8; 32] = [9; 32];

    /// The seed of the address the tests spend, and that of another key pair
    fn seed(scheme: Scheme) -> Vec<u8> {
        vec![7; scheme.seed_len()]
    }

    fn another_seed(scheme: Scheme) -> Vec<u8> {
        vec![8; scheme.seed_len()]
    }

    /// A transaction that spends funds at the quantum-safe address of [`SCHNORR`] and [`seed`],
    /// unsigned, and those funds
    fn spend(scheme: Scheme) -> (Transaction, UtxoEntry, Vec<u8>) {
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &SCHNORR).unwrap();
        let script =
            quantum_safe_script(scheme, &keypair.x_only_public_key().0.serialize(), &scheme.public_key(&seed(scheme))).unwrap();
        let address_script = pay_to_script_hash_script(&script);
        let outpoint = TransactionOutpoint::new(TransactionId::from_bytes([3; 32]), 0);
        let input = TransactionInput::new(outpoint, vec![], 0, scheme.sig_ops());
        let output = TransactionOutput::new(900, address_script.clone());
        let transaction = Transaction::new(0, vec![input], vec![output], 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        (transaction, UtxoEntry::new(1000, address_script, 0, false, None), script)
    }

    /// The two signatures of the spend, each with its hash type
    fn signatures(
        scheme: Scheme,
        transaction: &Transaction,
        entry: &UtxoEntry,
        schnorr: &[u8; 32],
        seed: &[u8],
    ) -> (Vec<u8>, Vec<u8>) {
        let populated = PopulatedTransaction::new(transaction, vec![entry.clone()]);
        let hash = calc_schnorr_signature_hash(&populated, 0, SIG_HASH_ALL, &SigHashReusedValuesUnsync::new());
        let mut second = scheme.sign(seed, &hash.as_bytes());
        second.push(SIG_HASH_ALL.to_u8());
        (sign_input(&populated, 0, schnorr, SIG_HASH_ALL)[1..].to_vec(), second)
    }

    /// Runs the spend's script as a node does, within what its declared signature operations allow
    fn run(transaction: &Transaction, entry: &UtxoEntry) -> Result<ScriptUnits, TxScriptError> {
        let populated = PopulatedTransaction::new(transaction, vec![entry.clone()]);
        let (cache, reused_values) = (Cache::new(10), SigHashReusedValuesUnsync::new());
        let input = &transaction.inputs[0];
        let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &populated,
            input,
            0,
            entry,
            EngineCtx::new(&cache).with_reused(&reused_values),
            EngineFlags::default(),
            input.compute_commit.allowed_script_units(),
        );
        vm.execute().map(|()| vm.used_script_units())
    }

    #[test]
    fn a_quantum_safe_address_is_spent_with_both_signatures() {
        for scheme in Scheme::ALL {
            let (mut transaction, entry, script) = spend(scheme);
            let (schnorr, second) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &schnorr, &second).unwrap();
            assert_eq!(transaction.inputs[0].signature_script.len(), quantum_safe_signature_script_len(scheme));
            let used = run(&transaction, &entry).expect("both signatures are there");
            // The two checks, and hashing the script, which stays inside what every input gets for free
            let checks = EngineFlags::default().sigop_script_units.0 * u64::from(scheme.sig_ops());
            assert!(used.0 > checks && used <= transaction.inputs[0].compute_commit.allowed_script_units(), "{scheme:?} {used:?}");

            // Declaring one signature operation fewer does not pay for the second check
            transaction.inputs[0] = TransactionInput::new(
                transaction.inputs[0].previous_outpoint,
                transaction.inputs[0].signature_script.clone(),
                0,
                scheme.sig_ops() - 1,
            );
            let (schnorr, second) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &schnorr, &second).unwrap();
            assert!(matches!(run(&transaction, &entry), Err(TxScriptError::ExceededCommittedScriptUnits { .. })), "{scheme:?}");
        }
    }

    #[test]
    fn the_sizes_wallets_count_on() {
        // A payment out of one address carries this much signature data
        assert_eq!(quantum_safe_signature_script_len(Scheme::SlhDsa), 7995);
        assert_eq!(quantum_safe_signature_script_len(Scheme::MlDsa), 3843);
        assert_eq!((Scheme::SlhDsa.sig_ops(), Scheme::MlDsa.sig_ops()), (6, 6));
    }

    #[test]
    fn one_signature_alone_spends_nothing() {
        for scheme in Scheme::ALL {
            let (mut transaction, entry, script) = spend(scheme);
            let (schnorr, second) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            let mut with = |schnorr: &[u8], second: &[u8]| {
                transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, schnorr, second).unwrap();
                run(&transaction, &entry)
            };
            assert!(with(&schnorr, &second).is_ok());

            // What a quantum computer could do: forge the Schnorr signature, and no more. An empty
            // second signature, one of another key, and one of this key for another hash type.
            assert_eq!(with(&schnorr, &[]), Err(TxScriptError::EvalFalse));
            let (_, of_another_key) = signatures(scheme, &spend(scheme).0, &entry, &SCHNORR, &another_seed(scheme));
            assert_eq!(with(&schnorr, &of_another_key), Err(TxScriptError::EvalFalse));
            let mut another_hash_type = second.clone();
            *another_hash_type.last_mut().unwrap() = 0b10000001;
            assert_eq!(with(&schnorr, &another_hash_type), Err(TxScriptError::EvalFalse));
            let mut changed = second.clone();
            changed[100] ^= 1;
            assert_eq!(with(&schnorr, &changed), Err(TxScriptError::EvalFalse));

            // And the other way around: a flaw in the second signature alone does not spend either
            let (of_another_schnorr_key, _) = signatures(scheme, &spend(scheme).0, &entry, &[10; 32], &seed(scheme));
            assert_eq!(with(&of_another_schnorr_key, &second), Err(TxScriptError::VerifyError));
            assert_eq!(with(&[], &second), Err(TxScriptError::VerifyError));
        }
    }

    #[test]
    fn a_signature_of_the_other_scheme_spends_nothing() {
        // The script names its check: a key and a signature of the other kind are of the wrong
        // lengths for it, which ends the script as a malformed Schnorr key does
        for (scheme, other) in [(Scheme::SlhDsa, Scheme::MlDsa), (Scheme::MlDsa, Scheme::SlhDsa)] {
            let (mut transaction, entry, script) = spend(scheme);
            let (schnorr, _) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            let (_, of_the_other) = signatures(other, &transaction, &entry, &SCHNORR, &seed(other));
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &schnorr, &of_the_other).unwrap();
            assert_eq!(
                run(&transaction, &entry),
                Err(TxScriptError::MalformedPush(scheme.signature_len(), other.signature_len())),
                "{scheme:?}"
            );
        }
    }

    #[test]
    fn signatures_do_not_carry_over_to_another_transaction() {
        for scheme in Scheme::ALL {
            let (mut transaction, entry, script) = spend(scheme);
            let (schnorr, second) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            // The same funds, paid somewhere else
            transaction.outputs[0].value -= 1;
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &schnorr, &second).unwrap();
            assert_eq!(run(&transaction, &entry), Err(TxScriptError::VerifyError));
            // With a Schnorr signature forged for the new transaction, the second one still stops it
            let (forged, _) = signatures(scheme, &transaction, &entry, &SCHNORR, &seed(scheme));
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &forged, &second).unwrap();
            assert_eq!(run(&transaction, &entry), Err(TxScriptError::EvalFalse));
        }
    }

    #[test]
    fn another_script_does_not_spend_the_address() {
        for scheme in Scheme::ALL {
            let (mut transaction, entry, _) = spend(scheme);
            // A script with the spender's own keys in it hashes to another address
            let own = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[10; 32]).unwrap();
            let script =
                quantum_safe_script(scheme, &own.x_only_public_key().0.serialize(), &scheme.public_key(&another_seed(scheme)))
                    .unwrap();
            let (schnorr, second) = signatures(scheme, &transaction, &entry, &[10; 32], &another_seed(scheme));
            transaction.inputs[0].signature_script = quantum_safe_signature_script(&script, &schnorr, &second).unwrap();
            assert_eq!(run(&transaction, &entry), Err(TxScriptError::EvalFalse));
        }
    }

    #[test]
    fn sizes_are_the_standards() {
        for scheme in Scheme::ALL {
            assert_eq!(scheme.public_key(&seed(scheme)).len(), scheme.public_key_len());
            assert_eq!(scheme.sign(&seed(scheme), b"message").len(), scheme.signature_len());
        }
    }

    /// Fixed for good: the keys of every wallet's addresses follow from these functions, so a
    /// newer library that made other keys from the same seed would lose them their funds
    #[test]
    fn a_seed_makes_the_same_key_and_signature_for_good() {
        let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let slh_dsa = Scheme::SlhDsa;
        assert_eq!(hex(&slh_dsa.public_key(&seed(slh_dsa))), SLH_DSA_KEY);
        assert_eq!(blake3::hash(&slh_dsa.sign(&seed(slh_dsa), b"message")).to_hex().as_str(), SLH_DSA_SIGNATURE_HASH);
        let ml_dsa = Scheme::MlDsa;
        assert_eq!(blake3::hash(&ml_dsa.public_key(&seed(ml_dsa))).to_hex().as_str(), ML_DSA_KEY_HASH);
        assert_eq!(blake3::hash(&ml_dsa.sign(&seed(ml_dsa), b"message")).to_hex().as_str(), ML_DSA_SIGNATURE_HASH);
    }

    const SLH_DSA_KEY: &str = "0707070707070707070707070707070722c5a3d06cfe50f5fcb1a95181931787";
    const SLH_DSA_SIGNATURE_HASH: &str = "5f818a5ce4b068dcc0e422544c0452b5ee5c04382d8794a9c363be9fc4f1befd";
    const ML_DSA_KEY_HASH: &str = "039ab1ce49c408ca388fbf1662918bef8a2c869c87a6944f5eb4bb2d1a72c0d1";
    const ML_DSA_SIGNATURE_HASH: &str = "57c2cc12ba3ea42b71065155eaec34362787ea6d8298528eed61eb7a8516d99e";

    #[test]
    fn a_signature_holds_for_its_key_and_message_alone() {
        for scheme in Scheme::ALL {
            let key = scheme.public_key(&seed(scheme));
            let signature = scheme.sign(&seed(scheme), b"message");
            assert_eq!(scheme.verify(&key, &signature, b"message"), Ok(true));
            assert_eq!(scheme.verify(&key, &signature, b"massage"), Ok(false));
            assert_eq!(scheme.verify(&scheme.public_key(&another_seed(scheme)), &signature, b"message"), Ok(false));
            // Signing draws no random number
            assert_eq!(signature, scheme.sign(&seed(scheme), b"message"));
        }
    }

    #[test]
    fn every_changed_bit_of_a_signature_is_refused() {
        for scheme in Scheme::ALL {
            let key = scheme.public_key(&seed(scheme));
            let signature = scheme.sign(&seed(scheme), b"message");
            // One bit in every 64th byte, and each bit of the first and the last bytes. ML-DSA: the
            // challenge at the start, the response in the middle and the hints at the end.
            // SLH-DSA: the randomizer at the start, then hash after hash to the last tree's path.
            let bytes = (0..signature.len()).step_by(64).chain(0..8).chain(signature.len() - 96..signature.len());
            for byte in bytes {
                for bit in 0..8 {
                    let mut changed = signature.clone();
                    changed[byte] ^= 1 << bit;
                    assert_eq!(scheme.verify(&key, &changed, b"message"), Ok(false), "{scheme:?} byte {byte} bit {bit}");
                }
            }
        }
    }

    #[test]
    fn wrong_lengths_are_errors() {
        for scheme in Scheme::ALL {
            let key = scheme.public_key(&seed(scheme));
            let signature = scheme.sign(&seed(scheme), b"message");
            assert_eq!(scheme.verify(&key[1..], &signature, b"message"), Err(TxScriptError::PubKeyFormat));
            let mut longer = key.clone();
            longer.push(0);
            assert_eq!(scheme.verify(&longer, &signature, b"message"), Err(TxScriptError::PubKeyFormat));
            assert_eq!(
                scheme.verify(&key, &signature[1..], b"message"),
                Err(TxScriptError::MalformedPush(scheme.signature_len(), scheme.signature_len() - 1))
            );
            let mut longer = signature.clone();
            longer.push(0);
            assert_eq!(
                scheme.verify(&key, &longer, b"message"),
                Err(TxScriptError::MalformedPush(scheme.signature_len(), scheme.signature_len() + 1))
            );
        }
    }

    /// The numbers the damaged signatures of the two tests below are picked by
    fn spread(round: u8) -> impl Iterator<Item = u64> {
        (0..600u16)
            .map(move |n| u64::from_le_bytes(blake3::hash(&[round, 1, n as u8, (n >> 8) as u8]).as_bytes()[..8].try_into().unwrap()))
    }

    /// The library consensus uses, held against one written by other people from the same
    /// standard: the same seed gives the same key and the same signatures, each takes the
    /// other's signatures, and they agree on every damaged one.
    #[test]
    fn a_second_library_agrees_on_ml_dsa() {
        use fips204::{
            ml_dsa_44,
            traits::{KeyGen, SerDes, Signer, Verifier},
        };
        let mut damaged_and_refused = 0;
        for round in 0u8..24 {
            let seed = *blake3::hash(&[round]).as_bytes();
            let message = blake3::hash(&[round, round]);
            let (their_key, their_secret) = ml_dsa_44::KG::keygen_from_seed(&seed);
            let key = ml_dsa_public_key(&seed);
            assert_eq!(key, their_key.clone().into_bytes());

            let signature = ml_dsa_sign(&seed, message.as_bytes());
            // All zeroes in place of the random number is the standard's deterministic signing
            let theirs = their_secret.try_sign_with_seed(&[0; 32], message.as_bytes(), SIGNATURE_CONTEXT).unwrap();
            assert_eq!(signature, theirs);
            assert_eq!(ml_dsa_verify(&key, &theirs, message.as_bytes()), Ok(true));
            assert!(their_key.verify(message.as_bytes(), &signature.clone().try_into().unwrap(), SIGNATURE_CONTEXT));

            // Damage spread over the whole signature, thickest in the hints at its end, where
            // one library of the two has had a flaw before
            for (n, random) in spread(round).enumerate() {
                let byte = match n % 3 {
                    0 => signature.len() - 1 - (random as usize % 84),
                    _ => random as usize % signature.len(),
                };
                let mut changed = signature.clone();
                changed[byte] ^= 1 << ((random >> 32) % 8);
                let ours = ml_dsa_verify(&key, &changed, message.as_bytes()).unwrap();
                assert_eq!(ours, their_key.verify(message.as_bytes(), &changed.try_into().unwrap(), SIGNATURE_CONTEXT), "byte {byte}");
                assert!(!ours, "a changed signature was taken: byte {byte}");
                damaged_and_refused += 1;
            }
        }
        assert_eq!(damaged_and_refused, 24 * 600);
    }

    /// The same for the hash-based signature, against the `fips205` crate
    #[test]
    fn a_second_library_agrees_on_slh_dsa() {
        use fips205::{
            slh_dsa_sha2_128s,
            traits::{KeyGen, SerDes, Signer, Verifier},
        };
        let mut damaged_and_refused = 0;
        for round in 0u8..12 {
            let mut seed = [0; SLH_DSA_SEED_LEN];
            blake3::Hasher::new().update(&[round]).finalize_xof().fill(&mut seed);
            let message = blake3::hash(&[round, round]);
            let part = |n: usize| -> [u8; 16] { seed[16 * n..16 * (n + 1)].try_into().unwrap() };
            let (their_key, their_secret) = slh_dsa_sha2_128s::KG::keygen_from_seed(&part(0), &part(1), &part(2));
            let key = slh_dsa_public_key(&seed);
            assert_eq!(key, their_key.clone().into_bytes());

            let signature = slh_dsa_sign(&seed, message.as_bytes());
            // Not hedged is the standard's deterministic signing
            let theirs = their_secret.try_sign(message.as_bytes(), SIGNATURE_CONTEXT, false).unwrap();
            assert_eq!(signature, theirs);
            assert_eq!(slh_dsa_verify(&key, &theirs, message.as_bytes()), Ok(true));
            assert!(their_key.verify(message.as_bytes(), &signature.clone().try_into().unwrap(), SIGNATURE_CONTEXT));
            // Neither takes it for another message or under another context
            assert_eq!(slh_dsa_verify(&key, &signature, &[round]), Ok(false));
            assert!(!their_key.verify(message.as_bytes(), &theirs, b"another-use"));

            for random in spread(round) {
                let byte = random as usize % signature.len();
                let mut changed = signature.clone();
                changed[byte] ^= 1 << ((random >> 32) % 8);
                let ours = slh_dsa_verify(&key, &changed, message.as_bytes()).unwrap();
                assert_eq!(ours, their_key.verify(message.as_bytes(), &changed.try_into().unwrap(), SIGNATURE_CONTEXT), "byte {byte}");
                assert!(!ours, "a changed signature was taken: byte {byte}");
                damaged_and_refused += 1;
            }
        }
        assert_eq!(damaged_and_refused, 12 * 600);
    }

    /// What a check costs next to a Schnorr check, which is what [`SLH_DSA_SIG_OPS`] and
    /// [`ML_DSA_SIG_OPS`] rest on.
    /// Run by hand: `cargo test --release -p kaspa-txscript --lib what_a_check_costs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn what_a_check_costs() {
        use std::{hint::black_box, time::Instant};
        const ROUNDS: u32 = 5000;
        let message = [5u8; 32];

        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &SCHNORR).unwrap();
        let (public_key, digest) = (keypair.x_only_public_key().0.serialize(), secp256k1::Message::from_digest(message));
        let schnorr_signature = *keypair.sign_schnorr(digest).as_ref();
        let start = Instant::now();
        for _ in 0..ROUNDS {
            let key = secp256k1::XOnlyPublicKey::from_slice(black_box(&public_key)).unwrap();
            let signature = secp256k1::schnorr::Signature::from_slice(black_box(&schnorr_signature)).unwrap();
            assert!(signature.verify(&digest, &key).is_ok());
        }
        println!("Schnorr check {:?}", start.elapsed() / ROUNDS);

        for scheme in Scheme::ALL {
            let seed = seed(scheme);
            let key = scheme.public_key(&seed);
            let signature = scheme.sign(&seed, &message);
            let start = Instant::now();
            for _ in 0..ROUNDS {
                assert_eq!(scheme.verify(black_box(&key), black_box(&signature), &message), Ok(true));
            }
            let check = start.elapsed() / ROUNDS;
            let start = Instant::now();
            for _ in 0..50 {
                black_box(scheme.sign(black_box(&seed), &message));
            }
            let sign = start.elapsed() / 50;
            let start = Instant::now();
            for _ in 0..50 {
                black_box(scheme.public_key(black_box(&seed)));
            }
            let make = start.elapsed() / 50;
            println!("{scheme:?}: check {check:?}, signing {sign:?}, making a key {make:?}");
        }
    }

    #[test]
    fn a_signature_made_for_another_use_is_refused() {
        let ml_dsa = ml_dsa::SigningKey::<MlDsa44>::from_seed(&[7; 32].into());
        let elsewhere = ml_dsa.expanded_key().sign_deterministic(b"message", b"another-use").unwrap().encode().to_vec();
        assert_eq!(ml_dsa_verify(&ml_dsa_public_key(&[7; 32]), &elsewhere, b"message"), Ok(false));

        let elsewhere = slh_dsa_key(&[7; 48]).try_sign_with_context(b"message", b"another-use", None).unwrap().to_bytes().to_vec();
        assert_eq!(slh_dsa_verify(&slh_dsa_public_key(&[7; 48]), &elsewhere, b"message"), Ok(false));
    }
}
