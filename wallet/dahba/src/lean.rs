//! The chain as a node hands it to wallets (`get_wallet_chain`, see
//! `kaspa_consensus_core::wallet_chain`), put into the shape the wallet reads the chain in.
//!
//! The wallet reads one shape whichever way it asked: the general answer's. A record of the lean
//! answer holds exactly the fields the wallet reads of that, so it becomes one with everything
//! else left out, and the rewards' leaves go beside it.

use kaspa_consensus_core::{
    tx::TransactionId,
    wallet_chain::{WalletChainBlock, WalletChainTransaction, decode},
};
use kaspa_rpc_core::{
    RpcChainBlockAcceptedTransactions, RpcCovenantBinding, RpcNullableCovenantBinding, RpcOptionalHeader, RpcOptionalTransaction,
    RpcOptionalTransactionInput, RpcOptionalTransactionOutput, RpcOptionalTransactionVerboseData,
};
use std::collections::HashMap;

/// A stretch of the chain read the lean way
pub(crate) struct Stretch {
    pub blocks: Vec<RpcChainBlockAcceptedTransactions>,
    /// The leaf the node gave for a block reward, by coinbase transaction and output
    pub leaves: HashMap<(TransactionId, u32), [u8; 32]>,
}

/// What the node sent, or `None` for bytes that are no such answer
pub(crate) fn stretch(bytes: &[u8]) -> Option<Stretch> {
    let records = decode(bytes)?;
    let mut leaves = HashMap::new();
    let blocks = records.into_iter().map(|record| block(record, &mut leaves)).collect();
    Some(Stretch { blocks, leaves })
}

/// A chain block's record as the wallet applies a block, its rewards' leaves put into `leaves`
pub(crate) fn block(record: WalletChainBlock, leaves: &mut HashMap<(TransactionId, u32), [u8; 32]>) -> RpcChainBlockAcceptedTransactions {
    let WalletChainBlock { hash, blue_score, daa_score, timestamp, transactions } = record;
    RpcChainBlockAcceptedTransactions {
        chain_block_header: RpcOptionalHeader {
            hash: Some(hash),
            blue_score: Some(blue_score),
            daa_score: Some(daa_score),
            timestamp: Some(timestamp),
            ..Default::default()
        },
        accepted_transactions: transactions.into_iter().map(|transaction| read(transaction, leaves)).collect(),
    }
}

fn read(transaction: WalletChainTransaction, leaves: &mut HashMap<(TransactionId, u32), [u8; 32]>) -> RpcOptionalTransaction {
    let WalletChainTransaction { id, subnetwork_id, inputs, outputs, payload } = transaction;
    for (index, output) in outputs.iter().enumerate() {
        if let (Some(leaf), Ok(index)) = (output.leaf, u32::try_from(index)) {
            leaves.insert((id, index), leaf);
        }
    }
    RpcOptionalTransaction {
        version: None,
        inputs: inputs
            .into_iter()
            .map(|input| RpcOptionalTransactionInput {
                previous_outpoint: Some(input.previous_outpoint.into()),
                signature_script: Some(input.signature_script),
                sequence: None,
                sig_op_count: None,
                compute_budget: None,
                verbose_data: None,
            })
            .collect(),
        outputs: outputs
            .into_iter()
            .map(|output| RpcOptionalTransactionOutput {
                value: Some(output.value),
                script_public_key: Some(output.script_public_key),
                verbose_data: None,
                covenant: Some(RpcNullableCovenantBinding(output.covenant.map(RpcCovenantBinding))),
            })
            .collect(),
        lock_time: None,
        subnetwork_id: Some(subnetwork_id),
        gas: None,
        payload: Some(payload),
        storage_mass: None,
        verbose_data: Some(RpcOptionalTransactionVerboseData {
            transaction_id: Some(id),
            hash: None,
            compute_mass: None,
            block_hash: None,
            block_time: None,
        }),
    }
}
