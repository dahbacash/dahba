//! The keys of the peers that are reached as Tor onion services, kept by the address each stands
//! in under (`kaspa_utils::onion`), so that a node that starts again still knows how to reach them.
use kaspa_database::{
    prelude::{CachePolicy, StoreResult},
    prelude::{CachedDbAccess, DB, DirectDbWriter},
    registry::DatabaseStorePrefixes,
};
use kaspa_utils::{mem_size::MemSizeEstimator, onion::OnionKey};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv6Addr};
use std::{fmt::Display, sync::Arc};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct StoredOnionKey(pub [u8; 32]);

impl MemSizeEstimator for StoredOnionKey {}

#[derive(Eq, Hash, PartialEq, Debug, Copy, Clone)]
struct StandInKey([u8; 16]);

impl AsRef<[u8]> for StandInKey {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Display for StandInKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", Ipv6Addr::from(self.0))
    }
}

#[derive(Clone)]
pub struct DbOnionKeysStore {
    db: Arc<DB>,
    access: CachedDbAccess<StandInKey, StoredOnionKey>,
}

impl DbOnionKeysStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { db: Arc::clone(&db), access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::OnionKeys.into()) }
    }

    /// Every key that is kept. An entry that cannot be read is left out.
    pub fn keys(&self) -> Vec<OnionKey> {
        self.access.iterator().filter_map(|entry| entry.ok()).map(|(_, key)| OnionKey(key.0)).collect()
    }

    pub fn set(&mut self, key: OnionKey) -> StoreResult<()> {
        let IpAddr::V6(stand_in) = key.stand_in().0 else { unreachable!("a stand-in is an IPv6 address") };
        self.access.write(DirectDbWriter::new(&self.db), StandInKey(stand_in.octets()), StoredOnionKey(key.0))
    }

    pub fn remove(&mut self, stand_in: Ipv6Addr) -> StoreResult<()> {
        self.access.delete(DirectDbWriter::new(&self.db), StandInKey(stand_in.octets()))
    }
}
