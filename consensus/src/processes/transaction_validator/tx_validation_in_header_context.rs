//! Groups transaction validations that depend on the containing header and/or
//! its past headers (but do not depend on UTXO state or other transactions in
//! the containing block)

use super::{
    TransactionValidator,
    errors::{TxResult, TxRuleError},
};
use crate::constants::LOCK_TIME_THRESHOLD;
use kaspa_consensus_core::tx::Transaction;

pub(crate) enum LockTimeType {
    Finalized,
    DaaScore,
    Time,
}

pub(crate) enum LockTimeArg {
    Finalized,
    DaaScore(u64),
    MedianTime(u64),
}

impl TransactionValidator {
    pub(crate) fn validate_tx_in_header_context_with_args(
        &self,
        tx: &Transaction,
        ctx_daa_score: u64,
        ctx_block_time: u64,
    ) -> TxResult<()> {
        self.check_token_pools_are_on(tx, ctx_daa_score)?;
        self.validate_tx_in_header_context(
            tx,
            match Self::get_lock_time_type(tx) {
                LockTimeType::Finalized => LockTimeArg::Finalized,
                LockTimeType::DaaScore => LockTimeArg::DaaScore(ctx_daa_score),
                LockTimeType::Time => LockTimeArg::MedianTime(ctx_block_time),
            },
        )
    }

    pub(crate) fn validate_tx_in_header_context(&self, tx: &Transaction, lock_time_arg: LockTimeArg) -> TxResult<()> {
        self.check_tx_is_finalized(tx, lock_time_arg)
    }

    /// A transaction that carries a list of shielded bundles is as unknown as it ever was until token
    /// pools are on (see `Params::token_pools_activation`): it is turned down with the same error.
    /// `ctx_daa_score` is the DAA score of the block the transaction is in, or of the virtual block
    /// for one that is not in a block yet. A block asks this of its transactions before anything
    /// else (`BlockBodyProcessor::validate_body_in_isolation`), so a block that holds one too early is
    /// invalid just as it was before the list had a meaning, and no proof is looked at to say so.
    pub(crate) fn check_token_pools_are_on(&self, tx: &Transaction, ctx_daa_score: u64) -> TxResult<()> {
        if tx.has_pool_sections() && !self.token_pools_activation.is_active(ctx_daa_score) {
            return Err(TxRuleError::SubnetworksDisabled(tx.subnetwork_id));
        }
        Ok(())
    }

    pub(crate) fn get_lock_time_type(tx: &Transaction) -> LockTimeType {
        match tx.lock_time {
            // Lock time of zero means the transaction is finalized.
            0 => LockTimeType::Finalized,

            // The lock time field of a transaction is either a block DAA score at
            // which the transaction is finalized or a timestamp depending on if the
            // value is before the LOCK_TIME_THRESHOLD. When it is under the
            // threshold it is a DAA score
            t if t < LOCK_TIME_THRESHOLD => LockTimeType::DaaScore,

            // ..and when equal or above the threshold it represents time
            _t => LockTimeType::Time,
        }
    }

    fn check_tx_is_finalized(&self, tx: &Transaction, lock_time_arg: LockTimeArg) -> TxResult<()> {
        let block_time_or_daa_score = match lock_time_arg {
            LockTimeArg::Finalized => return Ok(()),
            LockTimeArg::DaaScore(ctx_daa_score) => ctx_daa_score,
            LockTimeArg::MedianTime(ctx_block_time) => ctx_block_time,
        };

        if tx.lock_time < block_time_or_daa_score {
            return Ok(());
        }

        // At this point, the transaction's lock time hasn't occurred yet, but
        // the transaction might still be finalized if the sequence number
        // for all transaction inputs is maxed out.
        for (i, input) in tx.inputs.iter().enumerate() {
            if input.sequence != u64::MAX {
                return Err(TxRuleError::NotFinalized(i));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{DEVNET_PARAMS, MAINNET_PARAMS, SIMNET_PARAMS, TESTNET_PARAMS};
    use kaspa_consensus_core::{
        config::params::{ForkActivation, Params},
        mass::MassCalculator,
        subnets::{SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    };

    /// The validator a node of the network with these parameters runs
    fn validator(params: &Params) -> TransactionValidator {
        TransactionValidator::new(
            params.max_tx_inputs,
            params.max_tx_outputs,
            params.max_signature_script_len,
            params.max_script_public_key_len,
            params.coinbase_payload_script_public_key_max_len,
            params.coinbase_maturity(),
            params.ghostdag_k(),
            Default::default(),
            MassCalculator::new(0, 0, 0),
            params.mass_per_sig_op,
            params.token_pools_activation,
        )
    }

    /// A transaction that carries a list of shielded bundles may be in a block only from the DAA score
    /// the network's parameters name. Until then it is the unknown subnetwork it always was.
    #[test]
    fn a_list_of_bundles_waits_for_token_pools() {
        let list = Transaction::new(1, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED_POOLS, 0, vec![]);
        let single = Transaction::new(0, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, vec![]);
        let plain = Transaction::new(0, vec![], vec![], 0, Default::default(), 0, vec![]);
        let refused = Err(TxRuleError::SubnetworksDisabled(SUBNETWORK_ID_SHIELDED_POOLS));

        // The main network: from the score its parameters name, and in no block before it
        let from = crate::params::TOKEN_POOLS_FROM;
        assert_eq!(MAINNET_PARAMS.token_pools_activation, ForkActivation::new(from));
        let mainnet = validator(&MAINNET_PARAMS);
        for daa_score in [0, 1, 1_000_000, from - 1, from, from + 1, u64::MAX / 2, u64::MAX - 1] {
            let list_is = if daa_score < from { refused.clone() } else { Ok(()) };
            assert_eq!(mainnet.validate_tx_in_header_context_with_args(&list, daa_score, 0), list_is);
            assert_eq!(mainnet.validate_tx_in_header_context_with_args(&single, daa_score, 0), Ok(()));
            assert_eq!(mainnet.validate_tx_in_header_context_with_args(&plain, daa_score, 0), Ok(()));
        }

        // The test networks: from the first block
        for params in [&TESTNET_PARAMS, &SIMNET_PARAMS, &DEVNET_PARAMS] {
            assert_eq!(validator(params).validate_tx_in_header_context_with_args(&list, 0, 0), Ok(()));
        }

        // A network that never has them
        let mut params = MAINNET_PARAMS.clone();
        params.token_pools_activation = ForkActivation::never();
        assert_eq!(validator(&params).validate_tx_in_header_context_with_args(&list, u64::MAX - 1, 0), refused);

        // A network that names a score: not in a block before it, in any block from it on
        let mut params = MAINNET_PARAMS.clone();
        params.token_pools_activation = ForkActivation::new(500);
        let scheduled = validator(&params);
        assert_eq!(scheduled.validate_tx_in_header_context_with_args(&list, 499, 0), refused);
        assert_eq!(scheduled.validate_tx_in_header_context_with_args(&list, 500, 0), Ok(()));
        assert_eq!(scheduled.validate_tx_in_header_context_with_args(&list, 501, 0), Ok(()));
        assert_eq!(scheduled.validate_tx_in_header_context_with_args(&single, 499, 0), Ok(()));
    }
}
