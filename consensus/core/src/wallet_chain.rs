//! What a wallet reads of the chain, and nothing else: one record per chain block.
//!
//! A wallet follows the chain block by block. The general answer to "what happened since this
//! block" (`get_virtual_chain_from_block_v2`) carries far more than a wallet reads: parents and
//! roots in every header, a UTXO entry with an address for every input, about 750 bytes a block of
//! which a wallet uses a third. And it leaves the wallet to work out the note commitment of every
//! block reward, whoever it is for, because that commitment is the next leaf of the tree the
//! wallet follows: most of a wallet's processor time while it reads.
//!
//! These records hold what the wallet reads, and for each reward the leaf the node already knows
//! how to make. A wallet checks what it is given: a reward of its own it works out itself and
//! compares, and the tree it ends up with it compares with the node's (`get_shielded_frontier`),
//! which every block header commits to. A node that hands out wrong leaves makes the wallet's
//! tree differ from the chain's, which the wallet sees there; it cannot make a wallet lose funds.
//!
//! The order is the order of the chain: the transactions a chain block accepted, the coinbase of
//! its selected parent first, then those of the blocks it merged, as consensus took them. That is
//! the order in which their leaves entered the tree.

use crate::{
    subnets::SubnetworkId,
    tx::{CovenantBinding, ScriptPublicKey, TransactionId, TransactionOutpoint},
};
use borsh::{BorshDeserialize, BorshSerialize};
use kaspa_hashes::Hash;

/// A chain block, as a wallet reads it. Every chain block of the stretch asked for is there,
/// also one that accepted nothing: the wallet's rule for the tree's anchors goes by the step in
/// blue score from each chain block to the next.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletChainBlock {
    pub hash: Hash,
    pub blue_score: u64,
    pub daa_score: u64,
    /// The block's own time, in milliseconds
    pub timestamp: u64,
    /// The transactions the block accepted, in the order consensus took them
    pub transactions: Vec<WalletChainTransaction>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletChainTransaction {
    pub id: TransactionId,
    pub subnetwork_id: SubnetworkId,
    pub inputs: Vec<WalletChainInput>,
    pub outputs: Vec<WalletChainOutput>,
    /// Left empty for a coinbase, whose payload no wallet reads
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletChainInput {
    pub previous_outpoint: TransactionOutpoint,
    pub signature_script: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletChainOutput {
    pub value: u64,
    pub script_public_key: ScriptPublicKey,
    pub covenant: Option<CovenantBinding>,
    /// For a block reward paid into the shielded pool: the note commitment consensus added to the
    /// tree for it. None for any other output, and for a reward that got no leaf (an address that
    /// is none).
    pub leaf: Option<[u8; 32]>,
}

/// The records of a stretch of the chain, as the node sends them
pub fn encode(blocks: &[WalletChainBlock]) -> Vec<u8> {
    borsh::to_vec(blocks).expect("writing into memory does not fail")
}

/// What `encode` wrote. None for bytes that are something else.
pub fn decode(bytes: &[u8]) -> Option<Vec<WalletChainBlock>> {
    borsh::from_slice(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subnets::SUBNETWORK_ID_COINBASE;

    #[test]
    fn records_come_back_as_they_were_written() {
        let block = WalletChainBlock {
            hash: Hash::from_u64_word(7),
            blue_score: 12,
            daa_score: 13,
            timestamp: 1_700_000_000_000,
            transactions: vec![WalletChainTransaction {
                id: Hash::from_u64_word(9),
                subnetwork_id: SUBNETWORK_ID_COINBASE,
                inputs: vec![WalletChainInput {
                    previous_outpoint: TransactionOutpoint::new(Hash::from_u64_word(3), 1),
                    signature_script: vec![1, 2, 3],
                }],
                outputs: vec![WalletChainOutput {
                    value: 5,
                    script_public_key: ScriptPublicKey::from_vec(0, vec![4; 43]),
                    covenant: None,
                    leaf: Some([8; 32]),
                }],
                payload: vec![],
            }],
        };
        let empty = WalletChainBlock { transactions: vec![], ..block.clone() };
        let blocks = vec![block, empty];
        assert_eq!(decode(&encode(&blocks)), Some(blocks));
        assert_eq!(decode(&[1, 2, 3]), None);
        assert_eq!(decode(&encode(&[])), Some(vec![]));
    }
}
