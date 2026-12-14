//! What a wallet needs of the chain to pass over the blocks that hold nothing for it.
//!
//! Nearly every chain block holds block rewards and nothing else, and a reward is a leaf of the
//! note commitment tree. A wallet that reads the chain block by block (`wallet_chain`) takes every
//! one of those leaves, to keep the paths of its own notes right: on December 6, 2026 that was
//! 770,000 blocks and 188 megabytes for a wallet restored from its phrase, of which 998 blocks
//! held a payment.
//!
//! A node that keeps the tree (every leaf and the root of every whole subtree) can tell a wallet
//! the two things the leaves in between would have told it:
//!
//! - the tree's right edge after them, which is all that adding the next leaf needs, and
//! - the roots of the subtrees that were still filling up when the wallet stopped reading, and
//!   are whole now. A note of the wallet whose path lacked a node lacked one of these. There is
//!   one a level at most and which they are follows from the tree's size alone ([`waited_for`]),
//!   so the question says nothing of which notes are the wallet's.
//!
//! So the node answers with the chain blocks that hold something a wallet may read (a payment, or
//! a coinbase output that is no reward into the pool), each as a wallet reads it anyway
//! (`WalletChainBlock`), and for each the edge and the roots that take the wallet's tree up to
//! it. Last, where the wallet stands after them: a chain block a little below the newest, from
//! which it reads on block by block.
//!
//! What is passed over is every reward that is somebody else's. A wallet that mines, or may have
//! mined, has to look at each reward and reads block by block.
//!
//! A node that gave a wrong edge or root leaves the wallet with paths that prove nothing: its
//! payments are refused. It cannot make a wallet lose funds.
//!
//! # The short form
//!
//! Of a private payment a wallet reads a sixth: what it spends, the leaves it adds, and of each
//! output as much as says whose note it is and what the note holds ([`ShortPayment`]). And of a
//! block that holds payments and none of the wallet's notes it needs no leaf at all, where the
//! node tells it the tree after the block as it tells the tree before ([`WalletSkipShortStep`]).
//! A wallet that asks for the short form gets these: on December 6, 2026 three megabytes for the
//! whole chain where the form before took eleven, and no work on the tree at all.

use crate::{
    shielded::{ACTION_SIZE, HEADER_SIZE, payload_size, proof_size},
    subnets::SUBNETWORK_ID_SHIELDED,
    wallet_chain::WalletChainBlock,
};
use borsh::{BorshDeserialize, BorshSerialize};
use kaspa_hashes::Hash;

/// The tree is this many levels high (leaves are at level zero)
pub const TREE_DEPTH: u8 = 32;

/// A node of the tree, as its bytes
pub type TreeNode = [u8; 32];

/// What a node says while its tree is not up to the chain yet: after an update that brought the
/// tree, and for a moment after a long stop. The wallet reads block by block meanwhile.
pub const STILL_BEING_MADE: &str = "the tree kept for wallets is still being made, ask again";

/// The subtrees that a tree of `size` leaves is waiting for and that are whole in a tree of
/// `later` leaves, by level and index within the level, from the leaves up.
///
/// At each level the one waited for is the subtree that holds the next leaf, or the first after
/// it, whichever is a right child: the node beside the path of every note in the left child next
/// to it. No other subtree beside a note's path is still open in a tree of that size.
pub fn waited_for(size: u64, later: u64) -> Vec<(u8, u64)> {
    (0..TREE_DEPTH)
        .map(|level| (level, (size >> level) | 1))
        // An index is at most 2^32 and a level under 32: nothing here overflows
        .filter(|&(level, index)| (index + 1) << level <= later)
        .collect()
}

/// The subtrees whose roots are the right edge of a tree of `size` leaves, from the leaves up:
/// at each level where one waits for its right neighbour, the whole subtree left of where the
/// next leaf goes. One for every bit set in `size`.
pub fn edge_of(size: u64) -> Vec<(u8, u64)> {
    (0..TREE_DEPTH).filter(|level| (size >> level) & 1 == 1).map(|level| (level, (size >> level) - 1)).collect()
}

/// Where a wallet's tree is taken to without the leaves between
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkipTree {
    /// How many leaves the tree has there
    pub size: u64,
    /// The roots of [`edge_of`] that size
    pub edge: Vec<TreeNode>,
    /// The roots of [`waited_for`] the size the wallet's tree has before, and this size
    pub roots: Vec<TreeNode>,
}

/// A chain block that holds something a wallet may read
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkipStep {
    /// The tree as the chain block before this one left it
    pub before: WalletSkipTree,
    /// The blue score of the chain block before this one: the wallet's rule for the tree's
    /// anchors goes by the step in blue score from each chain block to the next
    pub blue_score_before: u64,
    pub block: WalletChainBlock,
}

/// The chain block a wallet stands at after an answer: one that holds nothing for it
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkipEnd {
    pub hash: Hash,
    pub blue_score: u64,
    pub daa_score: u64,
    /// The tree as this block left it
    pub tree: WalletSkipTree,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkip {
    /// How many leaves the tree has after the block the wallet asked from. A wallet whose tree
    /// has another size there has not read what this node has, and takes nothing of the answer.
    pub size: u64,
    /// In chain order
    pub steps: Vec<WalletSkipStep>,
    /// None where there is more to come (the wallet asks again from the last step's block), and
    /// where the wallet is as near the newest block as this way takes it
    pub end: Option<WalletSkipEnd>,
}

/// A chain block that holds something a wallet may read, in the short form
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkipShortStep {
    /// The tree as the chain block before this one left it
    pub before: WalletSkipTree,
    /// The tree as this block left it, for a wallet that has none of its leaves: `roots` are
    /// those of [`waited_for`] the size before the block, and this size
    pub after: WalletSkipTree,
    /// As [`WalletSkipStep::blue_score_before`]
    pub blue_score_before: u64,
    /// With its payments in the short form ([`shorten_payments`])
    pub block: WalletChainBlock,
}

/// An answer in the short form
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WalletSkipShort {
    /// As [`WalletSkip::size`]
    pub size: u64,
    /// In chain order
    pub steps: Vec<WalletSkipShortStep>,
    /// As [`WalletSkip::end`]
    pub end: Option<WalletSkipEnd>,
}

/// How much of a note's ciphertext says whose the note is and what it holds: all but the memo,
/// which a wallet that has passed over its payments fetches apart, in the long form
pub const SHORT_NOTE_SIZE: usize = 52;

/// An action in the short form: nullifier (32) | cmx (32) | epk (32) | the start of the note
/// ciphertext ([`SHORT_NOTE_SIZE`])
pub const SHORT_ACTION_SIZE: usize = 3 * 32 + SHORT_NOTE_SIZE;

/// Where an action's ephemeral key is in a whole payload (`crate::shielded`): after the
/// nullifier, the note commitment, the value commitment and the spend key
const EPK_AT: usize = 4 * 32;

/// A private payment in the short form: the header of the whole payload (`crate::shielded`), then
/// its actions, each [`SHORT_ACTION_SIZE`] bytes
#[derive(Clone, Copy, Debug)]
pub struct ShortPayment<'a> {
    bytes: &'a [u8],
}

/// An action of a private payment, as much of it as a wallet reads
#[derive(Clone, Copy, Debug)]
pub struct ShortAction<'a> {
    pub nullifier: &'a [u8; 32],
    pub commitment: &'a [u8; 32],
    pub ephemeral_key: &'a [u8; 32],
    pub note: &'a [u8; SHORT_NOTE_SIZE],
}

impl<'a> ShortAction<'a> {
    /// `bytes` begin with a nullifier and a note commitment; the ephemeral key is at `epk_at`
    /// and the note ciphertext follows it
    fn at(bytes: &'a [u8], epk_at: usize) -> Self {
        let part = |at: usize, length: usize| &bytes[at..at + length];
        Self {
            nullifier: part(0, 32).try_into().expect("32 bytes"),
            commitment: part(32, 32).try_into().expect("32 bytes"),
            ephemeral_key: part(epk_at, 32).try_into().expect("32 bytes"),
            note: part(epk_at + 32, SHORT_NOTE_SIZE).try_into().expect("as many bytes"),
        }
    }

    /// The actions of a whole payload, as the short form has them
    pub fn of_whole(actions: impl Iterator<Item = &'a [u8]>) -> impl Iterator<Item = Self> {
        actions.filter(|action| action.len() == ACTION_SIZE).map(|action| Self::at(action, EPK_AT))
    }
}

impl<'a> ShortPayment<'a> {
    /// None for bytes that are no payment in the short form
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let actions = *bytes.first()? as usize;
        (actions > 0 && bytes.len() == HEADER_SIZE + actions * SHORT_ACTION_SIZE).then_some(Self { bytes })
    }

    /// The net amount leaving the pool
    pub fn value_balance(&self) -> i64 {
        i64::from_le_bytes(self.bytes[2..10].try_into().expect("eight bytes"))
    }

    /// In the order their note commitments are added to the tree
    pub fn actions(&self) -> impl ExactSizeIterator<Item = ShortAction<'a>> + use<'a> {
        self.bytes[HEADER_SIZE..].chunks_exact(SHORT_ACTION_SIZE).map(|action| ShortAction::at(action, 64))
    }
}

/// Puts the private payments of a block that goes to a wallet into the short form: whole ones,
/// and ones whose proof was left out ([`leave_proofs_out`]). Anything else stays as it is.
pub fn shorten_payments(block: &mut WalletChainBlock) {
    for transaction in block.transactions.iter_mut().filter(|transaction| transaction.subnetwork_id == SUBNETWORK_ID_SHIELDED) {
        let payload = &transaction.payload;
        let Some(&actions) = payload.first() else { continue };
        let actions = actions as usize;
        let whole = payload_size(actions);
        if actions == 0 || (payload.len() != whole && payload.len() + proof_size(actions) != whole) {
            continue;
        }
        let mut short = Vec::with_capacity(HEADER_SIZE + actions * SHORT_ACTION_SIZE);
        short.extend_from_slice(&payload[..HEADER_SIZE]);
        for action in payload[HEADER_SIZE..HEADER_SIZE + actions * ACTION_SIZE].chunks_exact(ACTION_SIZE) {
            short.extend_from_slice(&action[..64]);
            short.extend_from_slice(&action[EPK_AT..EPK_AT + 32 + SHORT_NOTE_SIZE]);
        }
        transaction.payload = short;
    }
}

/// How many bytes of a private payment's payload a wallet is sent: all but the proof, which ends
/// it. None for a payload that is not one such payment.
fn without_proof(payload: &[u8]) -> Option<usize> {
    let actions = *payload.first()? as usize;
    (actions > 0 && payload.len() == payload_size(actions)).then(|| payload.len() - proof_size(actions))
}

/// Takes the proofs out of the private payments of a block that goes to a wallet.
///
/// A proof says to a node that a payment is in order. A wallet reads what the node took into the
/// chain and never looks at one, and a proof is three quarters of a payment's bytes: on December
/// 6, 2026 the payments of the whole chain were 38 megabytes with their proofs.
pub fn leave_proofs_out(block: &mut WalletChainBlock) {
    for transaction in block.transactions.iter_mut().filter(|transaction| transaction.subnetwork_id == SUBNETWORK_ID_SHIELDED) {
        if let Some(kept) = without_proof(&transaction.payload) {
            transaction.payload.truncate(kept);
        }
    }
}

/// Gives the payments of a block back their length ([`leave_proofs_out`]), with zeroes where the
/// proofs were: a wallet reads a payment by the places of its parts
pub fn make_room_for_proofs(block: &mut WalletChainBlock) {
    for transaction in block.transactions.iter_mut().filter(|transaction| transaction.subnetwork_id == SUBNETWORK_ID_SHIELDED) {
        let Some(&actions) = transaction.payload.first() else { continue };
        let whole = payload_size(actions as usize);
        if actions > 0 && transaction.payload.len() + proof_size(actions as usize) == whole {
            transaction.payload.resize(whole, 0);
        }
    }
}

/// An answer, as the node sends it
pub fn encode(skip: &WalletSkip) -> Vec<u8> {
    borsh::to_vec(skip).expect("writing into memory does not fail")
}

/// What `encode` wrote. None for bytes that are something else.
pub fn decode(bytes: &[u8]) -> Option<WalletSkip> {
    borsh::from_slice(bytes).ok()
}

/// An answer in the short form, as the node sends it
pub fn encode_short(skip: &WalletSkipShort) -> Vec<u8> {
    borsh::to_vec(skip).expect("writing into memory does not fail")
}

/// What `encode_short` wrote. None for bytes that are something else.
pub fn decode_short(bytes: &[u8]) -> Option<WalletSkipShort> {
    borsh::from_slice(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The subtrees still open beside the path of any leaf of a tree of `size` leaves: for each
    /// leaf and each level, the subtree beside its path, where it lies right of the path and is
    /// not whole
    fn open_beside_a_path(size: u64) -> Vec<(u8, u64)> {
        let mut open: Vec<(u8, u64)> = (0..size)
            .flat_map(|leaf| (0..TREE_DEPTH).map(move |level| (level, (leaf >> level) ^ 1)))
            .filter(|&(level, index)| index & 1 == 1 && (index + 1) << level > size)
            .collect();
        open.sort_unstable();
        open.dedup();
        open
    }

    #[test]
    fn what_is_waited_for_is_all_that_is_open_beside_a_path() {
        for size in 0..300u64 {
            let waited: Vec<(u8, u64)> = (0..TREE_DEPTH).map(|level| (level, (size >> level) | 1)).collect();
            for open in open_beside_a_path(size) {
                assert!(waited.contains(&open), "size {size}: {open:?} is open and not waited for");
            }
            // Of those, the ones whole at a later size, and no others
            for later in [size, size + 1, size + 7, size + 64, size + 1000] {
                let whole = waited_for(size, later);
                for &(level, index) in &waited {
                    assert_eq!(whole.contains(&(level, index)), (index + 1) << level <= later, "size {size}, later {later}");
                }
            }
        }
    }

    #[test]
    fn an_edge_has_a_root_for_every_bit_of_the_size() {
        assert!(edge_of(0).is_empty());
        assert_eq!(edge_of(1), vec![(0, 0)]);
        // 6 leaves: 4 and 5, then 0 to 3
        assert_eq!(edge_of(6), vec![(1, 2), (2, 0)]);
        // 13 leaves: the last alone, then leaves 8 to 11, then 0 to 7
        assert_eq!(edge_of(13), vec![(0, 12), (2, 2), (3, 0)]);
        for size in 0..500u64 {
            let edge = edge_of(size);
            assert_eq!(edge.len(), size.count_ones() as usize);
            // Whole, side by side, and together all the leaves
            let leaves: u64 = edge.iter().map(|&(level, _)| 1u64 << level).sum();
            assert_eq!(leaves, size);
            assert!(edge.iter().all(|&(level, index)| (index + 1) << level <= size));
        }
    }

    #[test]
    fn a_payment_goes_without_its_proof_and_gets_its_length_back() {
        use crate::wallet_chain::WalletChainTransaction;
        let payment = |subnetwork_id, payload: Vec<u8>| WalletChainTransaction {
            id: Default::default(),
            subnetwork_id,
            inputs: vec![],
            outputs: vec![],
            payload,
        };
        let two: Vec<u8> = std::iter::once(2u8).chain((1..payload_size(2)).map(|byte| byte as u8 | 1)).collect();
        let other = vec![2u8; 100];
        let mut block = WalletChainBlock {
            hash: Hash::from_u64_word(7),
            blue_score: 9,
            daa_score: 10,
            timestamp: 11,
            transactions: vec![
                payment(SUBNETWORK_ID_SHIELDED, two.clone()),
                // Not a payment's length, and not on the payments' subnetwork: left as they are
                payment(SUBNETWORK_ID_SHIELDED, other.clone()),
                payment(crate::subnets::SUBNETWORK_ID_NATIVE, two.clone()),
            ],
        };
        leave_proofs_out(&mut block);
        let kept = payload_size(2) - proof_size(2);
        assert_eq!(block.transactions[0].payload, two[..kept]);
        assert_eq!(block.transactions[1].payload, other);
        assert_eq!(block.transactions[2].payload, two);
        make_room_for_proofs(&mut block);
        assert_eq!(block.transactions[0].payload[..kept], two[..kept]);
        assert_eq!(block.transactions[0].payload.len(), two.len());
        assert!(block.transactions[0].payload[kept..].iter().all(|byte| *byte == 0));
        assert_eq!(block.transactions[1].payload, other);
        assert_eq!(block.transactions[2].payload, two);
    }

    #[test]
    fn a_short_payment_holds_what_a_wallet_reads_of_the_whole_one() {
        use crate::{shielded::ShieldedPayload, wallet_chain::WalletChainTransaction};
        // Every byte tells where it is from
        let whole: Vec<u8> = std::iter::once(3u8).chain((1..payload_size(3)).map(|at| (at * 31 % 251) as u8)).collect();
        let payment = |subnetwork_id, payload: Vec<u8>| WalletChainTransaction {
            id: Default::default(),
            subnetwork_id,
            inputs: vec![],
            outputs: vec![],
            payload,
        };
        let without_proof = whole[..payload_size(3) - proof_size(3)].to_vec();
        let other = vec![3u8; 100];
        let mut block = WalletChainBlock {
            hash: Hash::from_u64_word(7),
            blue_score: 9,
            daa_score: 10,
            timestamp: 11,
            transactions: vec![
                payment(SUBNETWORK_ID_SHIELDED, whole.clone()),
                payment(SUBNETWORK_ID_SHIELDED, without_proof),
                payment(SUBNETWORK_ID_SHIELDED, other.clone()),
                payment(crate::subnets::SUBNETWORK_ID_NATIVE, whole.clone()),
            ],
        };
        shorten_payments(&mut block);
        assert_eq!(block.transactions[0].payload.len(), HEADER_SIZE + 3 * SHORT_ACTION_SIZE);
        assert_eq!(block.transactions[1].payload, block.transactions[0].payload);
        assert_eq!(block.transactions[2].payload, other);
        assert_eq!(block.transactions[3].payload, whole);
        // Shortened once
        let once = block.clone();
        shorten_payments(&mut block);
        assert_eq!(block, once);

        let parsed = ShieldedPayload::parse(&whole).unwrap();
        let short = ShortPayment::parse(&block.transactions[0].payload).unwrap();
        assert_eq!(short.value_balance(), parsed.value_balance());
        assert_eq!(short.actions().len(), 3);
        for ((action, of_whole), bytes) in short.actions().zip(ShortAction::of_whole(parsed.actions())).zip(parsed.actions()) {
            assert_eq!(action.nullifier, &bytes[..32]);
            assert_eq!(action.commitment, &bytes[32..64]);
            assert_eq!(action.ephemeral_key, &bytes[128..160]);
            assert_eq!(action.note, &bytes[160..160 + SHORT_NOTE_SIZE]);
            assert_eq!(
                (of_whole.nullifier, of_whole.commitment, of_whole.ephemeral_key, of_whole.note),
                (action.nullifier, action.commitment, action.ephemeral_key, action.note)
            );
        }
        assert!(short.actions().map(|action| action.nullifier).eq(parsed.nullifiers()));
        assert!(short.actions().map(|action| action.commitment).eq(parsed.commitments()));
        assert!(ShortPayment::parse(&whole).is_none());
        assert!(ShortPayment::parse(&[]).is_none());
        assert!(ShortPayment::parse(&[0u8; HEADER_SIZE]).is_none());
    }

    #[test]
    fn a_short_answer_reads_back() {
        let tree = WalletSkipTree { size: 13, edge: vec![[1; 32], [2; 32], [3; 32]], roots: vec![[4; 32]] };
        let block = WalletChainBlock { hash: Hash::from_u64_word(7), blue_score: 9, daa_score: 10, timestamp: 11, transactions: vec![] };
        let after = WalletSkipTree { size: 15, edge: vec![[5; 32]; 4], roots: vec![] };
        let skip = WalletSkipShort {
            size: 5,
            steps: vec![WalletSkipShortStep { before: tree.clone(), after, blue_score_before: 8, block }],
            end: Some(WalletSkipEnd { hash: Hash::from_u64_word(8), blue_score: 20, daa_score: 21, tree }),
        };
        assert_eq!(decode_short(&encode_short(&skip)), Some(skip));
        assert_eq!(decode_short(&encode_short(&WalletSkipShort::default())), Some(WalletSkipShort::default()));
    }

    #[test]
    fn an_answer_reads_back() {
        let tree = WalletSkipTree { size: 13, edge: vec![[1; 32], [2; 32], [3; 32]], roots: vec![[4; 32]] };
        let block =
            WalletChainBlock { hash: Hash::from_u64_word(7), blue_score: 9, daa_score: 10, timestamp: 11, transactions: vec![] };
        let skip = WalletSkip {
            size: 5,
            steps: vec![WalletSkipStep { before: tree.clone(), blue_score_before: 8, block }],
            end: Some(WalletSkipEnd { hash: Hash::from_u64_word(8), blue_score: 20, daa_score: 21, tree }),
        };
        assert_eq!(decode(&encode(&skip)), Some(skip));
        assert_eq!(decode(&encode(&WalletSkip::default())), Some(WalletSkip::default()));
        assert_eq!(decode(&[1, 2, 3]), None);
    }
}
