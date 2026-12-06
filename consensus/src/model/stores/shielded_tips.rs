use std::sync::Arc;

use kaspa_consensus_core::BlockHasher;
use kaspa_database::prelude::CachePolicy;
use kaspa_database::prelude::DB;
use kaspa_database::prelude::StoreError;
use kaspa_database::prelude::{BatchDbWriter, CachedDbAccess};
use kaspa_database::registry::DatabaseStorePrefixes;
use kaspa_hashes::Hash;
use rocksdb::WriteBatch;

pub trait ShieldedTipsStoreReader {
    fn get(&self, hash: Hash) -> Result<Hash, StoreError>;
}

/// For each UTXO-valid block, where in its UTXO set the tip record of the shielded pool lives: the
/// transaction id of [`ShieldedTip::outpoint`](kaspa_consensus_core::shielded::ShieldedTip::outpoint), or
/// the zero hash while the pool is empty. The tip itself is in the UTXO set.
#[derive(Clone)]
pub struct DbShieldedTipsStore {
    access: CachedDbAccess<Hash, Hash, BlockHasher>,
}

impl DbShieldedTipsStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::ShieldedTips.into()) }
    }

    pub fn set_batch(&self, batch: &mut WriteBatch, hash: Hash, tip_id: Hash) -> Result<(), StoreError> {
        self.access.write(BatchDbWriter::new(batch), hash, tip_id)
    }

    pub fn delete_batch(&self, batch: &mut WriteBatch, hash: Hash) -> Result<(), StoreError> {
        self.access.delete(BatchDbWriter::new(batch), hash)
    }
}

impl ShieldedTipsStoreReader for DbShieldedTipsStore {
    fn get(&self, hash: Hash) -> Result<Hash, StoreError> {
        self.access.read(hash)
    }
}
