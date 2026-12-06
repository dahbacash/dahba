//! The pool's state rules. The state itself lives in the UTXO set as the records described in
//! `kaspa_consensus_core::shielded`; this module reads and advances it.

use incrementalmerkletree::{Hashable, Position, frontier::Frontier};
use kaspa_consensus_core::{
    errors::tx::TxRuleError,
    shielded::{PoolBundle, ShieldedPayload, ShieldedTip, nullifier_outpoint, pool_anchor_outpoint},
    utxo::utxo_view::UtxoView,
};
use orchard::{
    note::ExtractedNoteCommitment,
    tree::{MerkleHashOrchard, MerklePath},
};
use thiserror::Error;

const TREE_DEPTH: u8 = 32;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PoolError {
    #[error("shielded anchor is not a known tree root")]
    UnknownAnchor,
    #[error("shielded note was already spent")]
    NullifierSpent,
    #[error("shielded bundle takes more out of the pool than the pool holds")]
    PoolUnderflow,
    #[error("shielded pool balance overflows")]
    PoolOverflow,
    #[error("shielded bundle is for the pool of a token that nothing was paid into yet")]
    PoolNotOpen,
    #[error("shielded note commitment tree is full")]
    TreeFull,
    #[error("shielded note commitment is malformed")]
    BadCommitment,
    #[error("stored shielded tip is corrupt")]
    CorruptTip,
}

impl From<PoolError> for TxRuleError {
    fn from(err: PoolError) -> Self {
        match err {
            PoolError::NullifierSpent => TxRuleError::ShieldedNoteSpent,
            err => TxRuleError::InvalidShielded(err.to_string()),
        }
    }
}

/// The root of the empty tree. Always a valid anchor: a bundle that spends nothing has to name one,
/// and before the first shielded transaction there is no other.
pub fn empty_anchor() -> [u8; 32] {
    Frontier::<MerkleHashOrchard, TREE_DEPTH>::empty().root().to_bytes()
}

/// Checks a bundle against the state of its pool seen through `view`: its anchor is a root that pool
/// has had, and none of its notes is spent. Each transaction of a block passes this alone; a block is
/// separately required not to reveal a nullifier twice.
///
/// The anchor is what holds a note to its pool. A spend is proven against a root, the roots of each
/// pool are recorded under that pool's name, and so a note can only be spent where it was made.
pub fn check_in_utxo_context(bundle: &PoolBundle, view: &impl UtxoView) -> Result<(), PoolError> {
    let anchor = bundle.payload.anchor();
    if *anchor != empty_anchor() && view.get(&pool_anchor_outpoint(bundle.pool, anchor)).is_none() {
        return Err(PoolError::UnknownAnchor);
    }
    if bundle.payload.nullifiers().any(|nullifier| view.get(&nullifier_outpoint(nullifier)).is_some()) {
        return Err(PoolError::NullifierSpent);
    }
    Ok(())
}

/// The Merkle path of `commitments[index]` in a tree holding exactly `commitments`, which is what a
/// spend of that note is proven with. Rebuilds the whole tree, so it suits tests and small wallets.
pub fn merkle_path(commitments: &[[u8; 32]], index: usize) -> Option<MerklePath> {
    let mut layer = commitments.iter().map(|bytes| Option::from(MerkleHashOrchard::from_bytes(bytes))).collect::<Option<Vec<_>>>()?;
    layer.get(index)?;
    let mut position = index;
    let mut path = Vec::with_capacity(TREE_DEPTH as usize);
    for level in 0..TREE_DEPTH {
        let empty = MerkleHashOrchard::empty_root(level.into());
        path.push(layer.get(position ^ 1).copied().unwrap_or(empty));
        layer =
            layer.chunks(2).map(|pair| MerkleHashOrchard::combine(level.into(), &pair[0], pair.get(1).unwrap_or(&empty))).collect();
        position >>= 1;
    }
    Some(MerklePath::from_parts(u32::try_from(index).ok()?, path.try_into().ok()?))
}

/// The decoded [`ShieldedTip`]: what accepted bundles are applied to, in consensus order.
#[derive(Clone, Debug)]
pub struct PoolHead {
    pool_balance: u64,
    tree: Frontier<MerkleHashOrchard, TREE_DEPTH>,
}

impl PoolHead {
    pub fn from_tip(tip: &ShieldedTip) -> Result<Self, PoolError> {
        let tree = if tip.frontier.is_empty() {
            Frontier::empty()
        } else {
            let mut hashes = tip.frontier.get(8..).ok_or(PoolError::CorruptTip)?.chunks_exact(32);
            if !hashes.remainder().is_empty() {
                return Err(PoolError::CorruptTip);
            }
            let position = u64::from_le_bytes(tip.frontier[..8].try_into().expect("checked above"));
            let mut hashes = hashes.by_ref().map(|bytes| Option::from(MerkleHashOrchard::from_bytes(bytes.try_into().expect("32"))));
            let leaf = hashes.next().flatten().ok_or(PoolError::CorruptTip)?;
            let ommers = hashes.collect::<Option<Vec<_>>>().ok_or(PoolError::CorruptTip)?;
            Frontier::from_parts(Position::from(position), leaf, ommers).map_err(|_| PoolError::CorruptTip)?
        };
        Ok(Self { pool_balance: tip.pool_balance, tree })
    }

    pub fn to_tip(&self) -> ShieldedTip {
        let mut frontier = Vec::new();
        if let Some(tree) = self.tree.value() {
            frontier.extend_from_slice(&u64::from(tree.position()).to_le_bytes());
            frontier.extend_from_slice(&tree.leaf().to_bytes());
            tree.ommers().iter().for_each(|ommer| frontier.extend_from_slice(&ommer.to_bytes()));
        }
        ShieldedTip { pool_balance: self.pool_balance, frontier }
    }

    /// The current tree root.
    pub fn root(&self) -> [u8; 32] {
        self.tree.root().to_bytes()
    }

    /// The pool balance a bundle with this value balance would leave. The pool never pays out more
    /// than was paid in, whatever the proofs say.
    pub fn balance_after(&self, value_balance: i64) -> Result<u64, PoolError> {
        if value_balance >= 0 {
            self.pool_balance.checked_sub(value_balance.unsigned_abs()).ok_or(PoolError::PoolUnderflow)
        } else {
            self.pool_balance.checked_add(value_balance.unsigned_abs()).ok_or(PoolError::PoolOverflow)
        }
    }

    /// Adds a block reward: `value` more in the pool and the commitment of its note in the tree.
    /// Returns false, leaving everything as it was, if the tree is full or the commitment malformed;
    /// that reward is then never paid.
    pub fn add_reward(&mut self, value: u64, commitment: &[u8; 32]) -> bool {
        let Some(commitment) = Option::from(ExtractedNoteCommitment::from_bytes(commitment)) else { return false };
        let Some(pool_balance) = self.pool_balance.checked_add(value) else { return false };
        // A full tree refuses the leaf without changing
        if !self.tree.append(MerkleHashOrchard::from_cmx(&commitment)) {
            return false;
        }
        self.pool_balance = pool_balance;
        true
    }

    /// Applies an accepted bundle: moves the balance and appends its note commitments. On error
    /// nothing changes.
    pub fn apply(&mut self, payload: &ShieldedPayload) -> Result<(), PoolError> {
        let pool_balance = self.balance_after(payload.value_balance())?;
        let mut tree = self.tree.clone();
        for commitment in payload.commitments() {
            let commitment = Option::from(ExtractedNoteCommitment::from_bytes(commitment)).ok_or(PoolError::BadCommitment)?;
            if !tree.append(MerkleHashOrchard::from_cmx(&commitment)) {
                return Err(PoolError::TreeFull);
            }
        }
        self.pool_balance = pool_balance;
        self.tree = tree;
        Ok(())
    }
}
