use dahba_shielded::{incrementalmerkletree::Hashable, orchard::tree::MerkleHashOrchard};
use kaspa_consensus_core::wallet_skip::{TREE_DEPTH, TreeNode, edge_of};
use kaspa_database::prelude::{DB, StoreError, StoreResult};
use kaspa_database::registry::DatabaseStorePrefixes;
use kaspa_hashes::Hash;
use parking_lot::{Mutex, MutexGuard};
use rayon::prelude::*;
use rocksdb::{Direction, IteratorMode, ReadOptions, WriteBatch};
use std::sync::Arc;

/// A chain block as the tree's index knows it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalletTreeBlock {
    pub hash: Hash,
    /// How many leaves the tree has after the block
    pub size: u64,
    pub blue_score: u64,
    /// Whether the block holds something a wallet may read besides rewards into the pool
    pub holds: bool,
}

/// A chain block to add: its hash, blue score, whether it holds something for a wallet, and the
/// leaves it added to the tree, in the tree's order
pub type WalletTreeAddition = (Hash, u64, bool, Vec<TreeNode>);

/// The note commitment tree of the selected chain, kept so that a wallet can pass over the blocks
/// that hold nothing for it (`kaspa_consensus_core::wallet_skip`).
///
/// - Every leaf and the root of every whole subtree, by level and index within the level. A node
///   is written once, when its subtree is whole, and is what its leaves make: it changes only
///   when the chain moves off the blocks that paid those leaves.
/// - The chain blocks in order, each with the size of the tree after it, numbered from the first
///   block (number zero, an empty tree).
/// - Which of them hold something a wallet may read.
///
/// - Where a wallet asked for them (`kaspa_consensus_core::wallet_book`): the block rewards of
///   each chain block that pays any, by its number, up to a block of their own
///   ([`Self::rewards_tip`]). A node brought up to date has the tree of blocks whose rewards
///   it has yet to read; they follow behind until they are level.
///
/// It follows the chain when it is asked to (`Consensus::get_wallet_skip`): one writer at a time,
/// under [`Self::lock`], and each step in one write, so that what is read is always the tree of
/// one chain. Nothing of consensus reads it.
#[derive(Clone)]
pub struct DbWalletTreeStore {
    db: Arc<DB>,
    lock: Arc<Mutex<()>>,
    /// How many addresses a whole chunk of the book of rewards names, for the chunks counted
    /// since the node was started
    counted: Arc<Mutex<std::collections::HashMap<u64, u32>>>,
}

fn node_key(level: u8, index: u64) -> Vec<u8> {
    let mut key = Vec::with_capacity(10);
    key.push(DatabaseStorePrefixes::WalletTreeNodes as u8);
    key.push(level);
    key.extend_from_slice(&index.to_be_bytes());
    key
}

/// Numbers are written big end first: the database's order is then the chain's
fn numbered_key(prefix: DatabaseStorePrefixes, number: u64) -> Vec<u8> {
    let mut key = Vec::with_capacity(9);
    key.push(prefix as u8);
    key.extend_from_slice(&number.to_be_bytes());
    key
}

fn hash_key(hash: Hash) -> Vec<u8> {
    let mut key = Vec::with_capacity(33);
    key.push(DatabaseStorePrefixes::WalletTreeNumbers as u8);
    key.extend_from_slice(&hash.as_bytes());
    key
}

fn tip_key() -> Vec<u8> {
    vec![DatabaseStorePrefixes::WalletTreeTip as u8]
}

fn rewards_tip_key() -> Vec<u8> {
    vec![DatabaseStorePrefixes::WalletTreeRewardsTip as u8]
}

fn block_bytes(block: &WalletTreeBlock) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(49);
    bytes.extend_from_slice(&block.hash.as_bytes());
    bytes.extend_from_slice(&block.size.to_le_bytes());
    bytes.extend_from_slice(&block.blue_score.to_le_bytes());
    bytes.push(block.holds as u8);
    bytes
}

fn block_of(bytes: &[u8]) -> Option<WalletTreeBlock> {
    if bytes.len() != 49 {
        return None;
    }
    Some(WalletTreeBlock {
        hash: Hash::try_from_slice(&bytes[..32]).ok()?,
        size: u64::from_le_bytes(bytes[32..40].try_into().ok()?),
        blue_score: u64::from_le_bytes(bytes[40..48].try_into().ok()?),
        holds: bytes[48] != 0,
    })
}

fn broken(what: &str) -> StoreError {
    StoreError::DataInconsistency(format!("the wallet tree index: {what}"))
}

fn decode(node: &TreeNode) -> StoreResult<MerkleHashOrchard> {
    Option::from(MerkleHashOrchard::from_bytes(node)).ok_or_else(|| broken("a leaf that is no node of the tree"))
}

impl DbWalletTreeStore {
    pub fn new(db: Arc<DB>) -> Self {
        Self { db, lock: Default::default(), counted: Default::default() }
    }

    /// How many addresses the chunk of the book names, if it was counted
    pub fn counted(&self, chunk: u64) -> Option<u32> {
        self.counted.lock().get(&chunk).copied()
    }

    pub fn count(&self, chunk: u64, addresses: u32) {
        self.counted.lock().insert(chunk, addresses);
    }

    /// Forgets the counts of the chunks that hold a block numbered `number` or more
    fn count_again_from(&self, number: u64) {
        self.counted.lock().retain(|chunk, _| chunk.saturating_add(1).saturating_mul(kaspa_consensus_core::wallet_book::CHUNK) <= number);
    }

    /// What a wallet that asks for the addresses of this chunk of the book is told, where the
    /// chunk was whole when it was made and that was kept: its addresses in the short form,
    /// and its lines where they are few enough to go along. A whole chunk no longer changes,
    /// and making this of one reads the rewards of all its blocks.
    pub fn chunk_told(&self, chunk: u64) -> StoreResult<Option<(Vec<u8>, Vec<u8>)>> {
        let Some(bytes) = self.get(&numbered_key(DatabaseStorePrefixes::WalletTreeRewardChunks, chunk))? else { return Ok(None) };
        let told = bytes.split_at_checked(4).and_then(|(len, rest)| {
            let (addresses, lines) = rest.split_at_checked(u32::from_le_bytes(len.try_into().ok()?) as usize)?;
            Some((addresses.to_vec(), lines.to_vec()))
        });
        Ok(Some(told.ok_or_else(|| broken("what is told of a chunk of rewards"))?))
    }

    /// Keeps what is told of a whole chunk (see [`Self::chunk_told`])
    pub fn keep_chunk_told(&self, chunk: u64, addresses: &[u8], lines: &[u8]) -> StoreResult<()> {
        let len = u32::try_from(addresses.len()).map_err(|_| broken("a chunk with too many addresses"))?;
        self.db.put(numbered_key(DatabaseStorePrefixes::WalletTreeRewardChunks, chunk), [len.to_le_bytes().as_slice(), addresses, lines].concat())?;
        Ok(())
    }

    /// In a write: what is told of the chunks from the one that holds the block `number` on is
    /// no longer kept
    fn chunks_told_go(batch: &mut WriteBatch, number: u64) {
        batch.delete_range(
            numbered_key(DatabaseStorePrefixes::WalletTreeRewardChunks, number / kaspa_consensus_core::wallet_book::CHUNK),
            vec![DatabaseStorePrefixes::WalletTreeRewardChunks as u8 + 1],
        );
    }

    /// Held by whoever brings the index up to date or reads several things of it that have to be
    /// of one chain
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock()
    }

    /// The same, for one who does not wait longer than this for it
    pub fn lock_within(&self, wait: std::time::Duration) -> Option<MutexGuard<'_, ()>> {
        self.lock.try_lock_for(wait)
    }

    fn get(&self, key: &[u8]) -> StoreResult<Option<Vec<u8>>> {
        Ok(self.db.get_pinned(key)?.map(|bytes| bytes.to_vec()))
    }

    /// The number of the newest chain block the index has. None for an index never begun.
    pub fn tip(&self) -> StoreResult<Option<u64>> {
        match self.get(&tip_key())? {
            Some(bytes) => Ok(Some(u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| broken("its tip"))?))),
            None => Ok(None),
        }
    }

    /// The chain block of this number
    pub fn block(&self, number: u64) -> StoreResult<Option<WalletTreeBlock>> {
        match self.get(&numbered_key(DatabaseStorePrefixes::WalletTreeBlocks, number))? {
            Some(bytes) => Ok(Some(block_of(&bytes).ok_or_else(|| broken("a block's record"))?)),
            None => Ok(None),
        }
    }

    /// The number of a chain block. None for a block that is not on the chain the index has.
    pub fn number_of(&self, hash: Hash) -> StoreResult<Option<u64>> {
        match self.get(&hash_key(hash))? {
            Some(bytes) => Ok(Some(u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| broken("a block's number"))?))),
            None => Ok(None),
        }
    }

    /// The roots of these whole subtrees, by level and index. An error if one is not there:
    /// asked for subtrees that are whole in the tree the index has, all are.
    pub fn nodes(&self, wanted: &[(u8, u64)]) -> StoreResult<Vec<TreeNode>> {
        wanted
            .iter()
            .map(|&(level, index)| {
                let bytes = self.get(&node_key(level, index))?.ok_or_else(|| broken("a node is missing"))?;
                bytes.as_slice().try_into().map_err(|_| broken("a node's record"))
            })
            .collect()
    }

    /// The numbers of the chain blocks after `after` and up to `last` that hold something for a
    /// wallet, in chain order, `limit` at most
    pub fn holding(&self, after: u64, last: u64, limit: usize) -> StoreResult<Vec<u64>> {
        let prefix = [DatabaseStorePrefixes::WalletTreeHolding as u8];
        let mut options = ReadOptions::default();
        options.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let from = numbered_key(DatabaseStorePrefixes::WalletTreeHolding, after.saturating_add(1));
        let mut numbers = Vec::new();
        for item in self.db.iterator_opt(IteratorMode::From(&from, Direction::Forward), options) {
            let (key, _) = item?;
            let number = u64::from_be_bytes(key.get(1..9).and_then(|bytes| bytes.try_into().ok()).ok_or_else(|| broken("a key"))?);
            if number > last || numbers.len() >= limit {
                break;
            }
            numbers.push(number);
        }
        Ok(numbers)
    }

    /// Begins the index at the chain's first block: number zero, an empty tree. Whatever an
    /// index held before is removed.
    pub fn begin(&self, first: Hash, blue_score: u64) -> StoreResult<()> {
        self.count_again_from(0);
        let mut batch = WriteBatch::default();
        for prefix in [
            DatabaseStorePrefixes::WalletTreeNodes,
            DatabaseStorePrefixes::WalletTreeBlocks,
            DatabaseStorePrefixes::WalletTreeNumbers,
            DatabaseStorePrefixes::WalletTreeHolding,
        ] {
            batch.delete_range(vec![prefix as u8], vec![prefix as u8 + 1]);
        }
        // The rewards kept beside it go with it, and are kept again from the first block where
        // they were kept before
        batch.delete_range(vec![DatabaseStorePrefixes::WalletTreeRewards as u8], vec![DatabaseStorePrefixes::WalletTreeRewards as u8 + 1]);
        Self::chunks_told_go(&mut batch, 0);
        if self.rewards_tip()?.is_some() {
            batch.put(rewards_tip_key(), 0u64.to_le_bytes());
        }
        let block = WalletTreeBlock { hash: first, size: 0, blue_score, holds: false };
        batch.put(numbered_key(DatabaseStorePrefixes::WalletTreeBlocks, 0), block_bytes(&block));
        batch.put(hash_key(first), 0u64.to_le_bytes());
        batch.put(tip_key(), 0u64.to_le_bytes());
        self.db.write(batch)?;
        Ok(())
    }

    /// Adds the chain blocks that follow the newest one the index has, in one write
    pub fn add(&self, blocks: &[WalletTreeAddition]) -> StoreResult<()> {
        if blocks.is_empty() {
            return Ok(());
        }
        let mut number = self.tip()?.ok_or_else(|| broken("not begun"))?;
        let mut size = self.block(number)?.ok_or_else(|| broken("its newest block"))?.size;
        let mut batch = WriteBatch::default();

        // The inner nodes that the leaves of all these blocks make, level by level on all cores:
        // at each level the whole subtrees side by side, the first of them at `first`
        let first_leaf = size;
        let leaves: Vec<&TreeNode> = blocks.iter().flat_map(|(_, _, _, leaves)| leaves.iter()).collect();
        if (first_leaf + leaves.len() as u64) >> TREE_DEPTH != 0 {
            return Err(broken("the tree is full"));
        }
        let mut row: Vec<MerkleHashOrchard> = leaves.iter().map(|leaf| decode(leaf)).collect::<StoreResult<_>>()?;
        let mut first = first_leaf;
        for level in 0..TREE_DEPTH {
            if row.is_empty() {
                break;
            }
            for (node, index) in row.iter().zip(first..) {
                batch.put(node_key(level, index), node.to_bytes());
            }
            // A row that begins with a right child: its left neighbour is whole already
            let mut pairs: Vec<(MerkleHashOrchard, MerkleHashOrchard)> = Vec::with_capacity(row.len() / 2 + 1);
            let mut rest = row.as_slice();
            if first & 1 == 1 {
                let left = self.nodes(&[(level, first - 1)])?;
                pairs.push((decode(&left[0])?, row[0]));
                rest = &row[1..];
            }
            pairs.extend(rest.chunks_exact(2).map(|pair| (pair[0], pair[1])));
            row = pairs.par_iter().map(|(left, right)| MerkleHashOrchard::combine(level.into(), left, right)).collect();
            first >>= 1;
        }

        for (hash, blue_score, holds, leaves) in blocks {
            number = number.checked_add(1).ok_or_else(|| broken("too many blocks"))?;
            size += leaves.len() as u64;
            let block = WalletTreeBlock { hash: *hash, size, blue_score: *blue_score, holds: *holds };
            batch.put(numbered_key(DatabaseStorePrefixes::WalletTreeBlocks, number), block_bytes(&block));
            batch.put(hash_key(*hash), number.to_le_bytes());
            if *holds {
                batch.put(numbered_key(DatabaseStorePrefixes::WalletTreeHolding, number), b"");
            }
        }
        batch.put(tip_key(), number.to_le_bytes());
        self.db.write(batch)?;
        Ok(())
    }

    /// Takes the newest chain blocks out again, down to the one of this number, in one write: the
    /// chain moved off them. The tree is then the one it was after that block.
    pub fn go_back_to(&self, number: u64) -> StoreResult<()> {
        let tip = self.tip()?.ok_or_else(|| broken("not begun"))?;
        if number >= tip {
            return Ok(());
        }
        self.count_again_from(number);
        let old = self.block(tip)?.ok_or_else(|| broken("its newest block"))?.size;
        let new = self.block(number)?.ok_or_else(|| broken("a block to go back to"))?.size;
        let mut batch = WriteBatch::default();
        // A subtree is whole, and its root kept, where it ends within the tree's size
        for level in 0..TREE_DEPTH {
            for index in (new >> level)..(old >> level) {
                batch.delete(node_key(level, index));
            }
        }
        for gone in (number + 1)..=tip {
            let block = self.block(gone)?.ok_or_else(|| broken("a block to take out"))?;
            batch.delete(numbered_key(DatabaseStorePrefixes::WalletTreeBlocks, gone));
            batch.delete(numbered_key(DatabaseStorePrefixes::WalletTreeHolding, gone));
            batch.delete(numbered_key(DatabaseStorePrefixes::WalletTreeRewards, gone));
            batch.delete(hash_key(block.hash));
        }
        if self.rewards_tip()?.is_some_and(|kept| kept > number) {
            batch.put(rewards_tip_key(), number.to_le_bytes());
        }
        Self::chunks_told_go(&mut batch, number + 1);
        batch.put(tip_key(), number.to_le_bytes());
        self.db.write(batch)?;
        Ok(())
    }

    /// The right edge of a tree of `size` leaves, as a wallet takes it
    pub fn edge(&self, size: u64) -> StoreResult<Vec<TreeNode>> {
        self.nodes(&edge_of(size))
    }

    /// What is kept under `prefix` from the key `from` on, in the database's order, while `takes`
    /// says so of a key (without the prefix's first byte)
    fn run(&self, prefix: &[u8], from: &[u8], mut takes: impl FnMut(&[u8], &[u8]) -> StoreResult<bool>) -> StoreResult<()> {
        let mut options = ReadOptions::default();
        options.set_iterate_range(rocksdb::PrefixRange(prefix));
        for item in self.db.iterator_opt(IteratorMode::From(from, Direction::Forward), options) {
            let (key, value) = item?;
            if !takes(&key[1..], &value)? {
                break;
            }
        }
        Ok(())
    }

    /// The chain blocks numbered `first` up to `last`, in order: as many as the index has
    pub fn blocks(&self, first: u64, last: u64) -> StoreResult<Vec<WalletTreeBlock>> {
        let mut blocks = Vec::new();
        let from = numbered_key(DatabaseStorePrefixes::WalletTreeBlocks, first);
        self.run(&[DatabaseStorePrefixes::WalletTreeBlocks as u8], &from, |key, value| {
            let number = u64::from_be_bytes(key.try_into().map_err(|_| broken("a key"))?);
            if number > last {
                return Ok(false);
            }
            blocks.push(block_of(value).ok_or_else(|| broken("a block's record"))?);
            Ok(true)
        })?;
        Ok(blocks)
    }

    /// The whole nodes of a level from the one at `first` on, `count` at most, one after the
    /// other: as many as the index has
    pub fn nodes_from(&self, level: u8, first: u64, count: u64) -> StoreResult<Vec<u8>> {
        let mut nodes = Vec::new();
        let end = first.saturating_add(count);
        self.run(&[DatabaseStorePrefixes::WalletTreeNodes as u8, level], &node_key(level, first), |key, value| {
            let index = u64::from_be_bytes(key.get(1..9).and_then(|bytes| bytes.try_into().ok()).ok_or_else(|| broken("a key"))?);
            if index >= end || value.len() != 32 {
                return Ok(false);
            }
            nodes.extend_from_slice(value);
            Ok(true)
        })?;
        Ok(nodes)
    }

    /// The number of the newest chain block whose rewards are kept (`kaspa_consensus_core::
    /// wallet_book`). `None` where none are kept: no wallet asked this node for them yet.
    pub fn rewards_tip(&self) -> StoreResult<Option<u64>> {
        match self.get(&rewards_tip_key())? {
            Some(bytes) => Ok(Some(u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| broken("its rewards' tip"))?))),
            None => Ok(None),
        }
    }

    /// Begins keeping rewards, from the chain's first block on
    pub fn begin_rewards(&self) -> StoreResult<()> {
        let mut batch = WriteBatch::default();
        batch.delete_range(vec![DatabaseStorePrefixes::WalletTreeRewards as u8], vec![DatabaseStorePrefixes::WalletTreeRewards as u8 + 1]);
        Self::chunks_told_go(&mut batch, 0);
        batch.put(rewards_tip_key(), 0u64.to_le_bytes());
        self.db.write(batch)?;
        Ok(())
    }

    /// Keeps the rewards of the chain blocks after the newest one whose rewards are kept, up to
    /// the block `last`, in one write: by number, a record for each block that pays any
    pub fn add_rewards(&self, last: u64, rewards: &[(u64, Vec<u8>)]) -> StoreResult<()> {
        let kept = self.rewards_tip()?.ok_or_else(|| broken("its rewards are not begun"))?;
        if last < kept || rewards.iter().any(|(number, _)| *number <= kept || *number > last) {
            return Err(broken("rewards out of their order"));
        }
        let mut batch = WriteBatch::default();
        for (number, record) in rewards {
            batch.put(numbered_key(DatabaseStorePrefixes::WalletTreeRewards, *number), record);
        }
        batch.put(rewards_tip_key(), last.to_le_bytes());
        self.db.write(batch)?;
        Ok(())
    }

    /// The rewards kept of the chain blocks numbered `first` up to `last`: by number, for each
    /// block that pays any
    pub fn rewards(&self, first: u64, last: u64) -> StoreResult<Vec<(u64, Vec<u8>)>> {
        let mut rewards = Vec::new();
        let from = numbered_key(DatabaseStorePrefixes::WalletTreeRewards, first);
        self.run(&[DatabaseStorePrefixes::WalletTreeRewards as u8], &from, |key, value| {
            let number = u64::from_be_bytes(key.try_into().map_err(|_| broken("a key"))?);
            if number > last {
                return Ok(false);
            }
            rewards.push((number, value.to_vec()));
            Ok(true)
        })?;
        Ok(rewards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::wallet_skip::waited_for;
    use kaspa_database::{create_temp_db, prelude::ConnBuilder};
    use std::collections::HashMap;

    /// A valid node that is different for every `i`
    fn leaf(i: u64) -> TreeNode {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&i.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
        bytes[8] = 1;
        bytes
    }

    /// The root of every whole subtree of `leaves`, worked out the plain way
    fn whole_subtrees(leaves: &[TreeNode]) -> HashMap<(u8, u64), TreeNode> {
        let mut roots = HashMap::new();
        let mut row: Vec<MerkleHashOrchard> = leaves.iter().map(|leaf| decode(leaf).unwrap()).collect();
        for level in 0..TREE_DEPTH {
            for (index, node) in row.iter().enumerate() {
                roots.insert((level, index as u64), node.to_bytes());
            }
            row = row.chunks_exact(2).map(|pair| MerkleHashOrchard::combine(level.into(), &pair[0], &pair[1])).collect();
            if row.is_empty() {
                break;
            }
        }
        roots
    }

    /// Everything the index holds of a tree of these leaves is what the leaves make, and it
    /// holds nothing past them
    fn holds_the_tree_of(store: &DbWalletTreeStore, leaves: &[TreeNode]) {
        let expected = whole_subtrees(leaves);
        for (&(level, index), root) in &expected {
            assert_eq!(store.nodes(&[(level, index)]).unwrap()[0], *root, "level {level}, index {index}");
        }
        let size = leaves.len() as u64;
        for level in 0..TREE_DEPTH {
            assert!(store.nodes(&[(level, size >> level)]).is_err(), "a node past the tree at level {level}");
        }
        assert_eq!(store.edge(size).unwrap().len(), size.count_ones() as usize);
    }

    #[test]
    fn the_index_follows_a_chain_and_goes_back() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbWalletTreeStore::new(db);
        assert_eq!(store.tip().unwrap(), None);
        let first = Hash::from_u64_word(1000);
        store.begin(first, 0).unwrap();
        assert_eq!((store.tip().unwrap(), store.number_of(first).unwrap()), (Some(0), Some(0)));
        assert_eq!(store.block(0).unwrap().unwrap().size, 0);

        // Blocks of zero to five leaves, added a few at a time; every seventh holds something
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut leaves: Vec<TreeNode> = vec![];
        let mut sizes = vec![0u64];
        let mut number = 0u64;
        let mut add = |store: &DbWalletTreeStore, leaves: &mut Vec<TreeNode>, sizes: &mut Vec<u64>, number: &mut u64, salt: u64, count: u64| {
            let mut blocks = vec![];
            for _ in 0..count {
                *number += 1;
                let own: Vec<TreeNode> = (0..next() % 6).map(|i| leaf(salt + *number * 100 + i)).collect();
                leaves.extend(&own);
                sizes.push(leaves.len() as u64);
                blocks.push((Hash::from_u64_word(salt + *number), *number * 3, *number % 7 == 0, own));
            }
            store.add(&blocks).unwrap();
        };
        for count in [1, 4, 9, 2, 30, 1, 1, 17] {
            add(&store, &mut leaves, &mut sizes, &mut number, 0, count);
            holds_the_tree_of(&store, &leaves);
        }
        assert_eq!(store.tip().unwrap(), Some(65));
        for (number, size) in sizes.iter().enumerate() {
            let block = store.block(number as u64).unwrap().unwrap();
            assert_eq!((block.size, block.holds), (*size, number > 0 && number % 7 == 0));
            assert_eq!(store.number_of(block.hash).unwrap(), Some(number as u64));
        }
        assert_eq!(store.holding(0, 65, 100).unwrap(), vec![7, 14, 21, 28, 35, 42, 49, 56, 63]);
        assert_eq!(store.holding(7, 30, 100).unwrap(), vec![14, 21, 28]);
        assert_eq!(store.holding(7, 65, 2).unwrap(), vec![14, 21]);

        // What a wallet is told between any two sizes is what the leaves make
        let all = whole_subtrees(&leaves);
        let size = leaves.len() as u64;
        for from in (0..size).step_by(5) {
            let wanted = waited_for(from, size);
            assert_eq!(store.nodes(&wanted).unwrap(), wanted.iter().map(|key| all[key]).collect::<Vec<_>>());
        }

        // The chain moves off the newest 25 blocks and goes another way
        let gone = store.block(50).unwrap().unwrap().hash;
        store.go_back_to(40).unwrap();
        leaves.truncate(sizes[40] as usize);
        sizes.truncate(41);
        number = 40;
        assert_eq!(store.tip().unwrap(), Some(40));
        assert_eq!(store.number_of(gone).unwrap(), None);
        assert_eq!(store.block(41).unwrap(), None);
        assert_eq!(store.holding(0, 100, 100).unwrap(), vec![7, 14, 21, 28, 35]);
        holds_the_tree_of(&store, &leaves);
        for count in [3, 20] {
            add(&store, &mut leaves, &mut sizes, &mut number, 5000, count);
            holds_the_tree_of(&store, &leaves);
        }
        // Going back to where it is changes nothing
        store.go_back_to(63).unwrap();
        holds_the_tree_of(&store, &leaves);

        // Begun again, nothing of the old index is left
        store.begin(first, 0).unwrap();
        holds_the_tree_of(&store, &[]);
        assert!(store.holding(0, 100, 100).unwrap().is_empty());
        assert_eq!(store.number_of(Hash::from_u64_word(1)).unwrap(), None);
    }
}
