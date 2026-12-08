use kaspa_consensus_core::BlockHasher;
use kaspa_database::prelude::CachePolicy;
use kaspa_database::prelude::DB;
use kaspa_database::prelude::StoreError;
use kaspa_database::prelude::{BatchDbWriter, CachedDbAccess, DirectDbWriter};
use kaspa_database::registry::DatabaseStorePrefixes;
use kaspa_hashes::Hash;
use rocksdb::WriteBatch;
use std::sync::Arc;

/// The leaves of the rewards a chain block accepted, in the order `get_wallet_chain` meets them:
/// by merged block, by accepted transaction, by output. None for a reward that got no leaf.
pub type WalletLeaves = Vec<Option<[u8; 32]>>;

pub trait WalletLeavesStoreReader {
    fn get(&self, hash: Hash) -> Result<Arc<WalletLeaves>, StoreError>;
}

pub trait WalletLeavesStore: WalletLeavesStoreReader {
    fn insert(&self, hash: Hash, leaves: Arc<WalletLeaves>) -> Result<(), StoreError>;
    fn delete(&self, hash: Hash) -> Result<(), StoreError>;
}

/// For a chain block, the note commitments of the block rewards it accepted into the shielded
/// pool, as wallets are given them (`get_wallet_chain`). One takes most of a millisecond to work
/// out, so each is worked out once, the first time a wallet asks for its block, and kept here.
///
/// What a chain block accepted never changes, so neither does its record: writing one again writes
/// the same value. Records go when pruning removes the block's acceptance data.
#[derive(Clone)]
pub struct DbWalletLeavesStore {
    db: Arc<DB>,
    access: CachedDbAccess<Hash, Arc<WalletLeaves>, BlockHasher>,
}

impl DbWalletLeavesStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { db: Arc::clone(&db), access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::WalletLeaves.into()) }
    }

    pub fn clone_with_new_cache(&self, cache_policy: CachePolicy) -> Self {
        Self::new(Arc::clone(&self.db), cache_policy)
    }

    pub fn delete_batch(&self, batch: &mut WriteBatch, hash: Hash) -> Result<(), StoreError> {
        self.access.delete(BatchDbWriter::new(batch), hash)
    }
}

impl WalletLeavesStoreReader for DbWalletLeavesStore {
    fn get(&self, hash: Hash) -> Result<Arc<WalletLeaves>, StoreError> {
        self.access.read(hash)
    }
}

impl WalletLeavesStore for DbWalletLeavesStore {
    /// Writes over a record that is there: it holds the same leaves, or it is one to be replaced
    fn insert(&self, hash: Hash, leaves: Arc<WalletLeaves>) -> Result<(), StoreError> {
        self.access.write(DirectDbWriter::new(&self.db), hash, leaves)
    }

    fn delete(&self, hash: Hash) -> Result<(), StoreError> {
        self.access.delete(DirectDbWriter::new(&self.db), hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_database::{create_temp_db, prelude::ConnBuilder, prelude::StoreResultExt};

    #[test]
    fn wallet_leaves_are_kept_and_deleted() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbWalletLeavesStore::new(db.clone(), CachePolicy::Count(2));
        let (first, second, empty) = (Hash::from_u64_word(1), Hash::from_u64_word(2), Hash::from_u64_word(3));
        let leaves: Arc<WalletLeaves> = Arc::new(vec![Some([7; 32]), None, Some([9; 32])]);

        assert!(store.get(first).optional().unwrap().is_none());
        store.insert(first, leaves.clone()).unwrap();
        store.insert(second, Arc::new(vec![None])).unwrap();
        store.insert(empty, Arc::new(vec![])).unwrap();
        assert_eq!(store.get(first).unwrap(), leaves);

        // What the database holds, past the cache: the order and the gaps as they were written
        let uncached = store.clone_with_new_cache(CachePolicy::Empty);
        assert_eq!(uncached.get(first).unwrap(), leaves);
        assert_eq!(*uncached.get(second).unwrap(), vec![None]);
        assert!(uncached.get(empty).unwrap().is_empty());

        // A record written again is replaced
        store.insert(second, Arc::new(vec![Some([1; 32])])).unwrap();
        assert_eq!(*uncached.get(second).unwrap(), vec![Some([1; 32])]);

        // Deleted in a batch, as pruning does, and directly
        let mut batch = WriteBatch::default();
        store.delete_batch(&mut batch, first).unwrap();
        db.write(batch).unwrap();
        store.delete(second).unwrap();
        for store in [&store, &uncached] {
            assert!(store.get(first).optional().unwrap().is_none());
            assert!(store.get(second).optional().unwrap().is_none());
            assert!(store.get(empty).unwrap().is_empty());
        }
    }
}
