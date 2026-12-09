use super::{
    TransactionValidator, UnprovenShielded,
    errors::{TxResult, TxRuleError},
};
use crate::constants::{MAX_SOMPI, TX_VERSION_TOCCATA};
use dahba_shielded::{ShieldedBundle, ShieldedTxError};
use kaspa_consensus_core::shielded::{SHIELDED_RECORD_SPK_VERSION, SHIELDED_REWARD_SPK_VERSION};
use kaspa_consensus_core::subnets::{
    CoinbaseSubnetwork, NativeSubnetwork, SUBNETWORK_NAMESPACE_LEN, SUBNETWORK_ZERO_TAIL_LEN, ShieldedPoolsSubnetwork,
    ShieldedSubnetwork, Subnetwork,
};
use kaspa_consensus_core::tx::Transaction;
use kaspa_hashes::{Hash, HasherBase, ShieldedVerified};
use std::collections::HashSet;
use std::sync::atomic::Ordering;

impl TransactionValidator {
    /// Performs a variety of transaction validation checks which are independent of any
    /// context -- header or utxo. **Note** that any check performed here should be moved to
    /// header contextual validation if it becomes HF activation dependent. This is bcs we rely
    /// on checks here to be truly independent and avoid calling it multiple times wherever possible
    /// (e.g., BBT relies on mempool in isolation checks even though virtual daa score might have changed)   
    pub fn validate_tx_in_isolation(&self, tx: &Transaction) -> TxResult<()> {
        match self.validate_tx_in_isolation_deferring_proof(tx)? {
            Some(unproven) => self.verify_shielded(vec![unproven]).map_err(|(_, err)| err),
            None => Ok(()),
        }
    }

    /// The same checks, except that the proof and signatures of a shielded transaction are left for
    /// [`Self::verify_shielded`], which takes many at once: verifying the proofs of a block together
    /// costs a fraction of verifying them one by one. Returns `None` when nothing is left to verify,
    /// because the transaction is not shielded or because this node verified it before.
    pub fn validate_tx_in_isolation_deferring_proof(&self, tx: &Transaction) -> TxResult<Option<UnprovenShielded>> {
        self.check_transaction_inputs_in_isolation(tx)?;
        self.check_transaction_outputs_in_isolation(tx)?;
        self.check_coinbase_in_isolation(tx)?;

        check_transaction_output_value_ranges(tx)?;
        check_duplicate_transaction_inputs(tx)?;
        check_gas(tx)?;
        check_transaction_subnetwork(tx)?;
        check_transaction_version(tx)?;
        check_tx_version_specific_fields(tx)?;
        if !tx.is_shielded() {
            return Ok(None);
        }
        let (bundles, sighash) = dahba_shielded::check_structure(tx)?;
        let key = shielded_verified_key(tx, &sighash);
        Ok(if self.verified_shielded.lock().keys.contains(&key) { None } else { Some(UnprovenShielded { key, bundles, sighash }) })
    }

    /// Verifies the proofs and signatures of shielded transactions together. On failure, returns the
    /// position in `unproven` of one that is invalid, and why.
    pub fn verify_shielded(&self, unproven: Vec<UnprovenShielded>) -> Result<(), (usize, TxRuleError)> {
        if unproven.is_empty() {
            return Ok(());
        }
        self.shielded_verifications.fetch_add(unproven.len() as u64, Ordering::Relaxed);
        let all_valid = dahba_shielded::verify_batch(unproven.iter().flat_map(bundles_to_verify)).is_ok();
        for (index, unproven) in unproven.into_iter().enumerate() {
            // A failed batch does not say which one was bad, so then they are gone through one by one
            if !all_valid && let Err(err) = dahba_shielded::verify_batch(bundles_to_verify(&unproven)) {
                return Err((index, ShieldedTxError::from(err).into()));
            }
            self.verified_shielded.lock().insert(unproven.key);
        }
        Ok(())
    }

    fn check_transaction_inputs_in_isolation(&self, tx: &Transaction) -> TxResult<()> {
        self.check_transaction_inputs_count(tx)?;
        self.check_transaction_signature_scripts(tx)
    }

    fn check_transaction_outputs_in_isolation(&self, tx: &Transaction) -> TxResult<()> {
        self.check_transaction_outputs_count(tx)?;
        self.check_transaction_script_public_keys(tx)
    }

    fn check_coinbase_in_isolation(&self, tx: &Transaction) -> TxResult<()> {
        if !tx.is_coinbase() {
            return Ok(());
        }
        if !tx.inputs.is_empty() {
            return Err(TxRuleError::CoinbaseHasInputs(tx.inputs.len()));
        }

        if tx.storage_mass() > 0 {
            return Err(TxRuleError::CoinbaseNonZeroMassCommitment);
        }

        // What a coinbase transaction pays is checked to the output where its block is (see
        // `verify_coinbase_transaction`). Here it only has to be no larger than any can be: the
        // list of rewards owed when it is paid out, which is longer than the blocks one block merges.
        let outputs_limit = kaspa_consensus_core::shielded::payout_outputs_limit(self.ghostdag_k as u64);
        if tx.outputs.len() as u64 > outputs_limit {
            return Err(TxRuleError::CoinbaseTooManyOutputs(tx.outputs.len(), outputs_limit));
        }

        for (i, output) in tx.outputs.iter().enumerate() {
            if output.script_public_key.script().len() > self.coinbase_payload_script_public_key_max_len as usize {
                return Err(TxRuleError::CoinbaseScriptPublicKeyTooLong(i));
            }
        }
        Ok(())
    }

    fn check_transaction_outputs_count(&self, tx: &Transaction) -> TxResult<()> {
        if tx.is_coinbase() {
            // We already check coinbase outputs count vs. Ghostdag K + 2
            return Ok(());
        }
        if tx.outputs.len() > self.max_tx_outputs {
            return Err(TxRuleError::TooManyOutputs(tx.outputs.len(), self.max_tx_inputs));
        }

        Ok(())
    }

    fn check_transaction_inputs_count(&self, tx: &Transaction) -> TxResult<()> {
        // A shielded transaction may be funded entirely from the pool
        if !tx.is_coinbase() && !tx.is_shielded() && tx.inputs.is_empty() {
            return Err(TxRuleError::NoTxInputs);
        }

        if tx.inputs.len() > self.max_tx_inputs {
            return Err(TxRuleError::TooManyInputs(tx.inputs.len(), self.max_tx_inputs));
        }

        Ok(())
    }

    // The main purpose of this check is to avoid overflows when calculating transaction mass later.
    fn check_transaction_signature_scripts(&self, tx: &Transaction) -> TxResult<()> {
        let max_signature_script_len = self.max_signature_script_len;
        if let Some(i) = tx.inputs.iter().position(|input| input.signature_script.len() > max_signature_script_len) {
            return Err(TxRuleError::TooBigSignatureScript(i, max_signature_script_len));
        }

        Ok(())
    }

    // The main purpose of this check is to avoid overflows when calculating transaction mass later.
    fn check_transaction_script_public_keys(&self, tx: &Transaction) -> TxResult<()> {
        if let Some(i) = tx.outputs.iter().position(|out| out.script_public_key.script().len() > self.max_script_public_key_len) {
            return Err(TxRuleError::TooBigScriptPublicKey(i, self.max_script_public_key_len));
        }

        // Only consensus itself creates shielded pool records, and only a coinbase transaction pays
        // block rewards
        let reserved = |version| version == SHIELDED_RECORD_SPK_VERSION || version == SHIELDED_REWARD_SPK_VERSION && !tx.is_coinbase();
        if let Some(i) = tx.outputs.iter().position(|out| reserved(out.script_public_key.version())) {
            return Err(TxRuleError::ReservedScriptPublicKeyVersion(i));
        }

        Ok(())
    }
}

/// The bundles of a transaction, each with the one hash of that transaction, which all of them sign
fn bundles_to_verify(unproven: &UnprovenShielded) -> impl Iterator<Item = (&ShieldedBundle, [u8; 32])> {
    unproven.bundles.iter().map(|bundle| (bundle, unproven.sighash))
}

fn check_duplicate_transaction_inputs(tx: &Transaction) -> TxResult<()> {
    let mut existing = HashSet::new();
    for input in &tx.inputs {
        if !existing.insert(input.previous_outpoint) {
            return Err(TxRuleError::TxDuplicateInputs);
        }
    }
    Ok(())
}

const ZEROES_19: &[u8; 19] = &[0; 19];

fn check_gas(tx: &Transaction) -> TxResult<()> {
    if tx.gas == 0 {
        return Ok(());
    }

    if tx.version < TX_VERSION_TOCCATA {
        return Err(TxRuleError::TxHasGas("gas is only allowed for Toccata-or-newer tx versions"));
    }

    // Only post-Toccata non-system lanes may carry gas; reserved system lanes
    // have a 19-byte zero suffix and must remain gas-free.
    if !matches!(tx.subnetwork_id.as_bytes(), [_x, rest @ ..] if rest == ZEROES_19) {
        return Ok(());
    }

    Err(TxRuleError::TxHasGas("native / system subnetworks must use zero gas"))
}

fn check_transaction_version(tx: &Transaction) -> TxResult<()> {
    if tx.version > TX_VERSION_TOCCATA {
        return Err(TxRuleError::UnknownTxVersion(tx.version));
    }
    Ok(())
}

fn check_transaction_output_value_ranges(tx: &Transaction) -> TxResult<()> {
    let mut total: u64 = 0;
    for (i, output) in tx.outputs.iter().enumerate() {
        if output.value == 0 {
            return Err(TxRuleError::TxOutZero(i));
        }

        if output.value > MAX_SOMPI {
            return Err(TxRuleError::TxOutTooHigh(i));
        }

        if let Some(new_total) = total.checked_add(output.value) {
            total = new_total
        } else {
            return Err(TxRuleError::OutputsValueOverflow);
        }

        if total > MAX_SOMPI {
            return Err(TxRuleError::TotalTxOutTooHigh);
        }
    }

    Ok(())
}

fn check_transaction_subnetwork(tx: &Transaction) -> TxResult<()> {
    const ZEROES_16: &[u8; SUBNETWORK_ZERO_TAIL_LEN] = &[0; SUBNETWORK_ZERO_TAIL_LEN];

    // KIP-21 subnetwork ID shape, checked in priority order:
    // - `[x, 0×19]` (19-byte zero suffix): reserved system ID. Only NATIVE and
    //   COINBASE first bytes are valid; every other `x` is reserved for future
    //   system use and rejected.
    // - `[namespace (4 bytes), 0×16]`: user lane. Any first byte is allowed.
    //   Since the 19-suffix case is handled above, at least one of
    //   `bytes[1..4]` is non-zero, so the namespace is never all-zero here.
    //   Gated behind the Toccata HF.
    // - Any other shape: rejected.
    match tx.subnetwork_id.as_bytes() {
        // Native and coinbase (reserved) subnetwork IDs are always allowed
        [NativeSubnetwork::FIRST_BYTE, rest @ ..] | [CoinbaseSubnetwork::FIRST_BYTE, rest @ ..] if rest == ZEROES_19 => Ok(()),
        // The shielded subnetwork carries a shielded bundle as its payload
        [ShieldedSubnetwork::FIRST_BYTE, rest @ ..] if rest == ZEROES_19 => Ok(()),
        // The shielded pools subnetwork carries a list of them. A block may hold such a transaction
        // only once token pools are on, which is a matter of the block's DAA score and so checked
        // where that is at hand (`check_token_pools_are_on`).
        [ShieldedPoolsSubnetwork::FIRST_BYTE, rest @ ..] if rest == ZEROES_19 => Ok(()),
        [_x, rest @ ..] if rest == ZEROES_19 => Err(TxRuleError::SubnetworksDisabled(tx.subnetwork_id)),
        bytes if tx.version >= TX_VERSION_TOCCATA && &bytes[SUBNETWORK_NAMESPACE_LEN..] == ZEROES_16 => Ok(()),
        _ => Err(TxRuleError::SubnetworksDisabled(tx.subnetwork_id)),
    }
}

/// Checks that the payload of a shielded transaction is a well-formed bundle whose proof and
/// signatures are valid for this transaction
/// What a verified bundle is remembered by: a hash of everything verification reads. The signing
/// hash covers the transaction and what the bundle does; the payload adds the proof and signatures.
/// It is computed here, from the bytes at hand, so nothing a peer says can stand in for it.
fn shielded_verified_key(tx: &Transaction, sighash: &[u8; 32]) -> Hash {
    let mut hasher = ShieldedVerified::new();
    hasher.update(sighash).update(&tx.payload);
    hasher.finalize()
}

fn check_tx_version_specific_fields(tx: &Transaction) -> TxResult<()> {
    if tx.version > 0 {
        for (i, input) in tx.inputs.iter().enumerate() {
            if let Some(sig_op_count) = input.compute_commit.sig_op_count() {
                return Err(TxRuleError::SigopCountInV1(i, sig_op_count));
            }
        }
    } else {
        for (i, input) in tx.inputs.iter().enumerate() {
            if let Some(compute_budget) = input.compute_commit.compute_budget() {
                return Err(TxRuleError::ComputeBudgetInV0(i, compute_budget));
            }
        }

        for (i, output) in tx.outputs.iter().enumerate() {
            if output.covenant.is_some() {
                return Err(TxRuleError::CovenantBindingInV0(i));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use kaspa_consensus_core::{
        constants::{TX_VERSION, TX_VERSION_TOCCATA},
        subnets::{SUBNETWORK_ID_COINBASE, SUBNETWORK_ID_NATIVE, SubnetworkId},
        tx::{
            ComputeCommit, ScriptPublicKey, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput,
            scriptvec,
        },
    };
    use kaspa_core::assert_match;

    use crate::{
        params::MAINNET_PARAMS,
        processes::transaction_validator::{TransactionValidator, errors::TxRuleError},
    };

    #[test]
    fn validate_tx_in_isolation_test() {
        let mut params = MAINNET_PARAMS.clone();
        params.max_tx_inputs = 10;
        params.max_tx_outputs = 15;
        let tv = TransactionValidator::new_for_tests(
            params.max_tx_inputs,
            params.max_tx_outputs,
            params.max_signature_script_len,
            params.max_script_public_key_len,
            params.coinbase_payload_script_public_key_max_len,
            params.coinbase_maturity(),
            params.ghostdag_k(),
            Default::default(),
        );

        let valid_cb = Transaction::new(
            0,
            vec![],
            vec![TransactionOutput {
                value: 0x12a05f200,
                script_public_key: ScriptPublicKey::new(
                    0,
                    scriptvec!(
                        0xa9, 0x14, 0xda, 0x17, 0x45, 0xe9, 0xb5, 0x49, 0xbd, 0x0b, 0xfa, 0x1a, 0x56, 0x99, 0x71, 0xc7, 0x7e, 0xba,
                        0x30, 0xcd, 0x5a, 0x4b, 0x87
                    ),
                ),
                covenant: None,
            }],
            0,
            SUBNETWORK_ID_COINBASE,
            0,
            vec![9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );

        tv.validate_tx_in_isolation(&valid_cb).unwrap();

        let valid_tx = Transaction::new(
            0,
            vec![TransactionInput {
                previous_outpoint: TransactionOutpoint {
                    transaction_id: TransactionId::from_slice(&[
                        0x03, 0x2e, 0x38, 0xe9, 0xc0, 0xa8, 0x4c, 0x60, 0x46, 0xd6, 0x87, 0xd1, 0x05, 0x56, 0xdc, 0xac, 0xc4, 0x1d,
                        0x27, 0x5e, 0xc5, 0x5f, 0xc0, 0x07, 0x79, 0xac, 0x88, 0xfd, 0xf3, 0x57, 0xa1, 0x87,
                    ]),
                    index: 0,
                },
                signature_script: vec![
                    0x49, // OP_DATA_73
                    0x30, 0x46, 0x02, 0x21, 0x00, 0xc3, 0x52, 0xd3, 0xdd, 0x99, 0x3a, 0x98, 0x1b, 0xeb, 0xa4, 0xa6, 0x3a, 0xd1, 0x5c,
                    0x20, 0x92, 0x75, 0xca, 0x94, 0x70, 0xab, 0xfc, 0xd5, 0x7d, 0xa9, 0x3b, 0x58, 0xe4, 0xeb, 0x5d, 0xce, 0x82, 0x02,
                    0x21, 0x00, 0x84, 0x07, 0x92, 0xbc, 0x1f, 0x45, 0x60, 0x62, 0x81, 0x9f, 0x15, 0xd3, 0x3e, 0xe7, 0x05, 0x5c, 0xf7,
                    0xb5, 0xee, 0x1a, 0xf1, 0xeb, 0xcc, 0x60, 0x28, 0xd9, 0xcd, 0xb1, 0xc3, 0xaf, 0x77, 0x48,
                    0x01, // 73-byte signature
                    0x41, // OP_DATA_65
                    0x04, 0xf4, 0x6d, 0xb5, 0xe9, 0xd6, 0x1a, 0x9d, 0xc2, 0x7b, 0x8d, 0x64, 0xad, 0x23, 0xe7, 0x38, 0x3a, 0x4e, 0x6c,
                    0xa1, 0x64, 0x59, 0x3c, 0x25, 0x27, 0xc0, 0x38, 0xc0, 0x85, 0x7e, 0xb6, 0x7e, 0xe8, 0xe8, 0x25, 0xdc, 0xa6, 0x50,
                    0x46, 0xb8, 0x2c, 0x93, 0x31, 0x58, 0x6c, 0x82, 0xe0, 0xfd, 0x1f, 0x63, 0x3f, 0x25, 0xf8, 0x7c, 0x16, 0x1b, 0xc6,
                    0xf8, 0xa6, 0x30, 0x12, 0x1d, 0xf2, 0xb3, 0xd3, // 65-byte pubkey
                ],
                sequence: u64::MAX,
                compute_commit: ComputeCommit::SigopCount(0.into()),
            }],
            vec![
                TransactionOutput {
                    value: 0x2123e300,
                    script_public_key: ScriptPublicKey::new(
                        0,
                        scriptvec!(
                            0x76, // OP_DUP
                            0xa9, // OP_HASH160
                            0x14, // OP_DATA_20
                            0xc3, 0x98, 0xef, 0xa9, 0xc3, 0x92, 0xba, 0x60, 0x13, 0xc5, 0xe0, 0x4e, 0xe7, 0x29, 0x75, 0x5e, 0xf7,
                            0xf5, 0x8b, 0x32, 0x88, // OP_EQUALVERIFY
                            0xac  // OP_CHECKSIG
                        ),
                    ),
                    covenant: None,
                },
                TransactionOutput {
                    value: 0x108e20f00,
                    script_public_key: ScriptPublicKey::new(
                        0,
                        scriptvec!(
                            0x76, // OP_DUP
                            0xa9, // OP_HASH160
                            0x14, // OP_DATA_20
                            0x94, 0x8c, 0x76, 0x5a, 0x69, 0x14, 0xd4, 0x3f, 0x2a, 0x7a, 0xc1, 0x77, 0xda, 0x2c, 0x2f, 0x6b, 0x52,
                            0xde, 0x3d, 0x7c, 0x88, // OP_EQUALVERIFY
                            0xac  // OP_CHECKSIG
                        ),
                    ),
                    covenant: None,
                },
            ],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        );

        tv.validate_tx_in_isolation(&valid_tx).unwrap();

        let mut tx: Transaction = valid_tx.clone();
        tx.subnetwork_id = SubnetworkId::from_byte(5);
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::SubnetworksDisabled(_)));

        // The shielded pools subnetwork is known here, but only to transactions which carry a valid list
        // of bundles. Whether a block may hold one yet is checked with the block's DAA score at hand
        // (`check_token_pools_are_on`).
        let mut tx: Transaction = valid_tx.clone();
        tx.subnetwork_id = SubnetworkId::from_byte(4);
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::InvalidShielded(_)));

        // The shielded subnetwork is open, but only to transactions which carry a valid bundle
        let mut tx: Transaction = valid_tx.clone();
        tx.subnetwork_id = SubnetworkId::from_byte(3);
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::InvalidShielded(_)));
        tx.inputs = vec![];
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::InvalidShielded(_)));

        // Outputs cannot pose as shielded pool records
        let mut tx: Transaction = valid_tx.clone();
        tx.outputs[0].script_public_key = ScriptPublicKey::new(u16::MAX, scriptvec![]);
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::ReservedScriptPublicKeyVersion(0)));

        // Nor as block rewards, which only a coinbase transaction pays
        let reward = kaspa_consensus_core::shielded::reward_script(&[7; 43]);
        let mut tx: Transaction = valid_tx.clone();
        tx.outputs[0].script_public_key = reward.clone();
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::ReservedScriptPublicKeyVersion(0)));
        let mut cb = valid_cb.clone();
        cb.outputs[0].script_public_key = reward;
        tv.validate_tx_in_isolation(&cb).unwrap();
        cb.outputs[0].script_public_key = ScriptPublicKey::new(u16::MAX, scriptvec![]);
        assert_match!(tv.validate_tx_in_isolation(&cb), Err(TxRuleError::ReservedScriptPublicKeyVersion(0)));

        let mut tx = valid_tx.clone();
        tx.inputs = vec![];
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::NoTxInputs));

        let mut tx = valid_tx.clone();
        tx.inputs = (0..params.max_tx_inputs + 1).map(|_| valid_tx.inputs[0].clone()).collect();
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TooManyInputs(_, _)));

        let mut tx = valid_tx.clone();
        tx.inputs[0].signature_script = vec![0; params.max_signature_script_len + 1];
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TooBigSignatureScript(_, _)));

        let mut tx = valid_tx.clone();
        tx.outputs = (0..params.max_tx_outputs + 1).map(|_| valid_tx.outputs[0].clone()).collect();
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TooManyOutputs(_, _)));

        let mut tx = valid_tx.clone();
        tx.outputs[0].script_public_key = ScriptPublicKey::new(0, scriptvec![0u8; params.max_script_public_key_len + 1]);
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TooBigScriptPublicKey(_, _)));

        let mut tx = valid_tx.clone();
        tx.inputs.push(tx.inputs[0].clone());
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TxDuplicateInputs));

        let mut tx = valid_tx.clone();
        tx.gas = 1;
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::TxHasGas(_)));

        let mut tx = valid_tx.clone();
        tx.payload = vec![0];
        assert_match!(tv.validate_tx_in_isolation(&tx), Ok(()));

        let mut tx = valid_tx.clone();
        tx.version = 1;
        tx.inputs[0].compute_commit = ComputeCommit::SigopCount(1.into());
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::SigopCountInV1(_, _)));

        let mut tx = valid_tx.clone();
        tx.version = 0;
        tx.inputs[0].compute_commit = ComputeCommit::ComputeBudget(1.into());
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::ComputeBudgetInV0(_, _)));

        let mut tx = valid_tx;
        tx.version = TX_VERSION_TOCCATA + 1;
        assert_match!(tv.validate_tx_in_isolation(&tx), Err(TxRuleError::UnknownTxVersion(_)));
    }

    #[test]
    fn check_transaction_subnetwork_shape() {
        use kaspa_consensus_core::subnets::{SUBNETWORK_ID_SIZE, SUBNETWORK_NAMESPACE_LEN, SUBNETWORK_ZERO_TAIL_LEN, SubnetworkId};
        use kaspa_consensus_core::tx::TransactionOutpoint;

        fn sid(namespace: [u8; SUBNETWORK_NAMESPACE_LEN], tail: [u8; SUBNETWORK_ZERO_TAIL_LEN]) -> SubnetworkId {
            let mut bytes = [0u8; SUBNETWORK_ID_SIZE];
            bytes[..SUBNETWORK_NAMESPACE_LEN].copy_from_slice(&namespace);
            bytes[SUBNETWORK_NAMESPACE_LEN..].copy_from_slice(&tail);
            SubnetworkId::from_bytes(bytes)
        }

        fn tx_with(subnetwork_id: SubnetworkId, version: u16) -> Transaction {
            // Minimal tx: one input + one output so only the subnetwork check is exercised here.
            let input = TransactionInput {
                previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::from_slice(&[0u8; 32]), index: 0 },
                signature_script: vec![],
                sequence: 0,
                compute_commit: ComputeCommit::SigopCount(0.into()),
            };
            let output = TransactionOutput { value: 1, script_public_key: ScriptPublicKey::new(0, scriptvec!(0u8)), covenant: None };
            Transaction::new(version, vec![input], vec![output], 0, subnetwork_id, 0, vec![])
        }

        // Reserved IDs (19-byte zero suffix): native/coinbase only, allowed at any version.
        for version in [TX_VERSION, TX_VERSION_TOCCATA] {
            super::check_transaction_subnetwork(&tx_with(SUBNETWORK_ID_NATIVE, version)).unwrap();
            super::check_transaction_subnetwork(&tx_with(SUBNETWORK_ID_COINBASE, version)).unwrap();
        }

        // [x, 0×19] for any x ∉ {NATIVE, COINBASE} → rejected at every version.
        // The 19-suffix shape is reserved for system use; only the two system
        // first bytes are valid. A namespace of `[x, 0, 0, 0]` must NOT sneak
        // through to the user-lane arm.
        for byte in [0x02u8, 0x07, 0xff] {
            let reserved_shape = SubnetworkId::from_byte(byte);
            for version in [TX_VERSION, TX_VERSION_TOCCATA] {
                assert_match!(
                    super::check_transaction_subnetwork(&tx_with(reserved_shape, version)),
                    Err(TxRuleError::SubnetworksDisabled(_))
                );
            }
        }

        // User lane [namespace, 0×16] with a non-zero byte in bytes[1..4]
        // — any first byte (including native/coinbase) is accepted post-cov-HF.
        for namespace in [[0x11, 0x22, 0x33, 0x44], [0x00, 0x00, 0x00, 0x01], [0xde, 0xad, 0xbe, 0xef], [0x07, 0x01, 0, 0]] {
            let lane = sid(namespace, [0; SUBNETWORK_ZERO_TAIL_LEN]);
            super::check_transaction_subnetwork(&tx_with(lane, TX_VERSION_TOCCATA)).unwrap();
            // Pre-HF: user lanes are forbidden.
            assert_match!(super::check_transaction_subnetwork(&tx_with(lane, TX_VERSION)), Err(TxRuleError::SubnetworksDisabled(_)));
        }

        // Non-zero tail → rejected even post-HF.
        let mut dirty_tail = [0u8; SUBNETWORK_ZERO_TAIL_LEN];
        dirty_tail[0] = 1;
        let tail_byte_set = sid([0x11, 0, 0, 0], dirty_tail);
        assert_match!(
            super::check_transaction_subnetwork(&tx_with(tail_byte_set, TX_VERSION_TOCCATA)),
            Err(TxRuleError::SubnetworksDisabled(_))
        );
        let mut dirty_tail_last = [0u8; SUBNETWORK_ZERO_TAIL_LEN];
        *dirty_tail_last.last_mut().unwrap() = 0xff;
        let tail_last_set = sid([0, 0, 0, 1], dirty_tail_last);
        assert_match!(
            super::check_transaction_subnetwork(&tx_with(tail_last_set, TX_VERSION_TOCCATA)),
            Err(TxRuleError::SubnetworksDisabled(_))
        );

        let user_lane = sid([0, 0, 0, 1], [0; SUBNETWORK_ZERO_TAIL_LEN]);
        let reserved_shape = SubnetworkId::from_byte(2);
        for (subnetwork_id, version, gas_allowed) in [
            (SUBNETWORK_ID_NATIVE, TX_VERSION_TOCCATA, false),
            (SUBNETWORK_ID_COINBASE, TX_VERSION_TOCCATA, false),
            (reserved_shape, TX_VERSION_TOCCATA, false),
            (user_lane, TX_VERSION, false),
            (user_lane, TX_VERSION_TOCCATA, true),
        ] {
            let mut tx = tx_with(subnetwork_id, version);
            tx.gas = 1;
            assert_match!((super::check_gas(&tx), gas_allowed), (Ok(()), true) | (Err(TxRuleError::TxHasGas(_)), false));
        }
    }
}
