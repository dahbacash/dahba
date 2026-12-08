//! The places wallets leave with this node (see `kaspa_consensus_core::wallet_place`): a folder
//! of files, one per place, and the other nodes that keep places with this one.
//!
//! Several nodes stand behind one address, and a wallet reaches whichever answers. So a place
//! left with one is passed on to the others, and one asked for is looked for with the others
//! too: the newest any of them holds is the answer, and is kept here from then on. A node that
//! cannot be reached is done without.
//!
//! Anybody can leave a place, under any name they make a secret for. What bounds it: the size of
//! one place, and how much the folder holds in all. When the folder is full, the places that were
//! left longest ago go: a wallet that is open leaves its place anew every few minutes, so what
//! goes first is of wallets nobody opened for the longest time, and whoever fills the folder
//! with places of no wallet finds them gone once wallets come again. A wallet whose place is gone
//! reads the chain.

use kaspa_consensus_core::wallet_place::{CHAIN_PLACES_DIR, PLACE_SIZE_LIMIT, chain_place_of};
use kaspa_core::{debug, info, warn};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{WalletPlaceRequest, WalletPlaceResponse, api::rpc::RpcApi};
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

/// How much the folder holds at most. It is on the disk the chain is on, which must never fill.
pub const HOLDS_AT_MOST: u64 = 256 * 1024 * 1024;
/// A full folder is brought down to this part of what it may hold, so that the clearing, which
/// looks at every file, is not done for every place that comes
const CLEARED_TO: (u64, u64) = (3, 4);
/// How long another node has to answer a question before the wallet is answered without it
const OTHERS_ANSWER_WITHIN: Duration = Duration::from_millis(700);
/// How long another node has to take a place that is passed on
const OTHERS_TAKE_WITHIN: Duration = Duration::from_secs(5);
/// A name seldom stands for more nodes than this
const OTHERS_AT_MOST: usize = 8;
/// The version is written before the place
const VERSION_LEN: usize = 8;

pub struct WalletPlaces {
    dir: PathBuf,
    with: Vec<String>,
    holds_at_most: u64,
    /// Bytes in the folder. Held while a file is written: one at a time.
    holds: Mutex<u64>,
    /// The connections to the other nodes, kept between calls
    others: tokio::sync::Mutex<HashMap<SocketAddr, KaspaRpcClient>>,
    /// What this node calls itself when it passes a call on. Never 0.
    id: u64,
    /// The addresses among the other nodes' that turned out to be this node's own
    own: Mutex<HashSet<SocketAddr>>,
}

/// What a node answers a call it passed on itself: the names of the others stand for it too
pub const OWN_CALL: &str = "This node made the call itself.";

impl WalletPlaces {
    /// Every place in the folder: when it was left, how long its file is, and the file. What a
    /// write that was cut off left behind is cleared away.
    fn files(dir: &Path) -> io::Result<Vec<(SystemTime, u64, PathBuf)>> {
        let mut files = vec![];
        for part in fs::read_dir(dir)? {
            let part = part?.path();
            // The places of wallets are in folders named by two letters of their names. What
            // else is in the folder (the chain's places) is not theirs, and is left alone.
            let of_wallets = part.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.len() == 2);
            if !part.is_dir() || !of_wallets {
                continue;
            }
            for file in fs::read_dir(part)? {
                let file = file?.path();
                if file.extension().is_some() {
                    let _ = fs::remove_file(file);
                    continue;
                }
                let data = fs::metadata(&file)?;
                files.push((data.modified().unwrap_or(SystemTime::UNIX_EPOCH), data.len(), file));
            }
        }
        Ok(files)
    }

    pub fn open(dir: &Path, with: &[String], holds_at_most: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let files = Self::files(dir)?;
        let (holds, places) = (files.iter().map(|(_, len, _)| len).sum::<u64>(), files.len());
        info!("Wallet places: {places} kept in {} ({} MB){}", dir.display(), holds / 1_000_000, match with {
            [] => String::new(),
            with => format!(", together with {}", with.join(", ")),
        });
        Ok(Self {
            dir: dir.to_owned(),
            with: with.to_vec(),
            holds_at_most,
            holds: Mutex::new(holds),
            others: tokio::sync::Mutex::new(HashMap::new()),
            id: rand::random::<u64>() | 1,
            own: Mutex::new(HashSet::new()),
        })
    }

    fn file(&self, name: &Hash) -> PathBuf {
        let name = name.to_string();
        self.dir.join(&name[..2]).join(name)
    }

    /// The chain's places a program beside this node left in its folder (`dahba-placer`, see
    /// `kaspa_consensus_core::wallet_place::chain_place_name`), of those read up to `under` blue
    /// score or less: blue score, block and file, newest first. None where no such program runs.
    pub fn chain_places(&self, under: u64) -> Vec<(u64, Hash, PathBuf)> {
        let Ok(entries) = fs::read_dir(self.dir.join(CHAIN_PLACES_DIR)) else { return Vec::new() };
        let mut places: Vec<(u64, Hash, PathBuf)> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let (blue_score, cursor) = chain_place_of(entry.file_name().to_str()?)?;
                (blue_score <= under).then(|| (blue_score, cursor, entry.path()))
            })
            .collect();
        places.sort_unstable_by(|one, other| other.0.cmp(&one.0));
        places
    }

    /// The place kept under `name`, and its version
    pub fn read(&self, name: &Hash) -> Option<(u64, Vec<u8>)> {
        let mut file = fs::read(self.file(name)).ok()?;
        let version = u64::from_le_bytes(file.get(..VERSION_LEN)?.try_into().expect("eight bytes"));
        file.drain(..VERSION_LEN);
        Some((version, file))
    }

    fn version(&self, name: &Hash) -> Option<u64> {
        use io::Read;
        let mut version = [0; VERSION_LEN];
        fs::File::open(self.file(name)).ok()?.read_exact(&mut version).ok()?;
        Some(u64::from_le_bytes(version))
    }

    /// Makes room for `more` bytes in a folder that is full: the places left longest ago go,
    /// but never the one in `keep`
    fn clear(&self, holds: &mut u64, more: u64, keep: &Path) -> io::Result<()> {
        let mut files = Self::files(&self.dir)?;
        files.sort();
        // Counted anew while every file is looked at anyway
        *holds = files.iter().map(|(_, len, _)| len).sum();
        let down_to = (self.holds_at_most / CLEARED_TO.1 * CLEARED_TO.0).min(self.holds_at_most.saturating_sub(more));
        let mut gone = 0u64;
        for (_, len, file) in files.iter().filter(|(_, _, file)| file != keep) {
            if *holds <= down_to {
                break;
            }
            if fs::remove_file(file).is_ok() {
                *holds -= len;
                gone += 1;
            }
        }
        info!("Wallet places: the folder was full, the {gone} left longest ago are gone ({} MB kept)", *holds / 1_000_000);
        Ok(())
    }

    /// Keeps `place` under `name` if it is newer than what is kept there. Returns the version
    /// kept after it, and whether that is this one.
    pub fn write(&self, name: &Hash, version: u64, place: &[u8]) -> io::Result<(u64, bool)> {
        let mut holds = self.holds.lock().expect("no panic while held");
        let file = self.file(name);
        let had = fs::metadata(&file).map(|file| file.len()).unwrap_or(0);
        if let Some(kept) = self.version(name).filter(|kept| *kept >= version) {
            return Ok((kept, false));
        }
        let len = (VERSION_LEN + place.len()) as u64;
        if (*holds + len).saturating_sub(had) > self.holds_at_most {
            self.clear(&mut holds, len.saturating_sub(had), &file)?;
        }
        // Written beside it and put in its stead, so that a place is never half of one
        fs::create_dir_all(file.parent().expect("inside the folder"))?;
        let new = file.with_extension("new");
        let mut to = fs::File::create(&new)?;
        to.write_all(&version.to_le_bytes())?;
        to.write_all(place)?;
        to.sync_data()?;
        fs::rename(new, &file)?;
        *holds = (*holds + len).saturating_sub(had);
        Ok((version, true))
    }

    /// Whether there are other nodes to ask and to tell
    pub fn shared(&self) -> bool {
        !self.with.is_empty()
    }

    /// Whether a call that names its sender by `relay` is one this node passed on itself
    pub fn is_own(&self, relay: u64) -> bool {
        relay == self.id
    }

    /// The other nodes that keep places with this one: every address the names stand for that
    /// did not turn out to be this node's own
    async fn others(&self) -> Vec<SocketAddr> {
        let mut others = vec![];
        for name in &self.with {
            let Ok(addresses) = tokio::net::lookup_host(name.as_str()).await else { continue };
            let own = self.own.lock().expect("no panic while held");
            for address in addresses {
                if !own.contains(&address) && !others.contains(&address) && others.len() < OTHERS_AT_MOST {
                    others.push(address);
                }
            }
        }
        others
    }

    /// Makes the call at another node, over a connection that is kept for the next. `Ok(None)`
    /// where the address is this node's own, `Err` where the node gave no answer in time.
    async fn call(&self, other: SocketAddr, request: WalletPlaceRequest, within: Duration) -> Result<Option<WalletPlaceResponse>, ()> {
        let made = async {
            let client = {
                let mut others = self.others.lock().await;
                match others.get(&other).filter(|client| client.is_connected()) {
                    Some(client) => client.clone(),
                    None => {
                        let client = KaspaRpcClient::new(WrpcEncoding::SerdeJson, Some(&format!("ws://{other}")), None, None, None).ok()?;
                        let options = ConnectOptions {
                            block_async_connect: true,
                            strategy: ConnectStrategy::Fallback,
                            connect_timeout: Some(within),
                            ..Default::default()
                        };
                        client.connect(Some(options)).await.ok()?;
                        others.insert(other, client.clone());
                        client
                    }
                }
            };
            match client.wallet_place_call(None, request).await {
                Ok(answer) => Some(Some(answer)),
                // This node's own address: not called again
                Err(err) if err.to_string().contains(OWN_CALL) => {
                    self.own.lock().expect("no panic while held").insert(other);
                    Some(None)
                }
                Err(_) => None,
            }
        };
        let answer = tokio::time::timeout(within, made).await.ok().flatten();
        let Some(answer) = answer else {
            debug!("Wallet places: {other} did not answer");
            if let Some(client) = self.others.lock().await.remove(&other) {
                let _ = client.disconnect().await;
            }
            return Err(());
        };
        if answer.is_none()
            && let Some(client) = self.others.lock().await.remove(&other)
        {
            let _ = client.disconnect().await;
        }
        Ok(answer)
    }

    /// The newest place the other nodes keep under `name`
    pub async fn newest_elsewhere(&self, name: Hash) -> Option<(u64, Vec<u8>)> {
        let request = WalletPlaceRequest { name, secret: None, version: 0, place: vec![], relay: self.id };
        let asked = self.others().await.into_iter().map(|other| self.call(other, request.clone(), OTHERS_ANSWER_WITHIN));
        futures::future::join_all(asked)
            .await
            .into_iter()
            .filter_map(|answer| answer.ok().flatten())
            .filter(|answer| !answer.place.is_empty() && answer.place.len() <= PLACE_SIZE_LIMIT)
            .max_by_key(|answer| answer.version)
            .map(|answer| (answer.version, answer.place))
    }

    /// Passes a place that was left here on to the other nodes, without anybody waiting for it
    pub fn pass_on(self: &Arc<Self>, request: WalletPlaceRequest) {
        let places = self.clone();
        tokio::spawn(async move {
            let request = WalletPlaceRequest { relay: places.id, ..request };
            for other in places.others().await {
                if places.call(other, request.clone(), OTHERS_TAKE_WITHIN).await.is_err() {
                    warn!("Wallet places: a place could not be passed on to {other}");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dahba-places-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn holds(places: &WalletPlaces) -> u64 {
        *places.holds.lock().unwrap()
    }

    #[test]
    fn the_newest_place_is_kept_and_found_again_after_a_restart() {
        let dir = folder("kept");
        let places = WalletPlaces::open(&dir, &[], HOLDS_AT_MOST).unwrap();
        let (name, other) = (Hash::from_bytes([1; 32]), Hash::from_bytes([2; 32]));
        assert!(places.read(&name).is_none());
        assert_eq!(places.write(&name, 10, b"first").unwrap(), (10, true));
        assert_eq!(places.read(&name), Some((10, b"first".to_vec())));
        // An older one, and the same once more, change nothing
        assert_eq!(places.write(&name, 9, b"older").unwrap(), (10, false));
        assert_eq!(places.write(&name, 10, b"again").unwrap(), (10, false));
        assert_eq!(places.read(&name), Some((10, b"first".to_vec())));
        assert_eq!(places.write(&name, 11, b"a longer second").unwrap(), (11, true));
        assert_eq!(places.write(&other, 1, b"of another wallet").unwrap(), (1, true));
        assert_eq!(places.read(&name), Some((11, b"a longer second".to_vec())));
        // A shorter one after a longer
        assert_eq!(places.write(&name, 12, b"short").unwrap(), (12, true));
        let held = holds(&places);
        assert_eq!(held as usize, 2 * VERSION_LEN + b"short".len() + b"of another wallet".len());

        // Half a write lying about is cleared away, and the count of what is held is the same
        fs::write(places.file(&name).with_extension("new"), b"cut off").unwrap();
        let again = WalletPlaces::open(&dir, &[], HOLDS_AT_MOST).unwrap();
        assert_eq!(holds(&again), held);
        assert_eq!(again.read(&name), Some((12, b"short".to_vec())));
        assert_eq!(again.read(&other), Some((1, b"of another wallet".to_vec())));
        assert!(!places.file(&name).with_extension("new").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_folder_lets_go_of_the_places_left_longest_ago() {
        let dir = folder("full");
        // Room for ten places of 92 bytes and their versions
        let places = WalletPlaces::open(&dir, &[], 1000).unwrap();
        let name = |i: u8| Hash::from_bytes([i; 32]);
        let left_at = |i: u8, ago: u64| {
            let at = SystemTime::now() - Duration::from_secs(ago);
            fs::File::options().write(true).open(places.file(&name(i))).unwrap().set_modified(at).unwrap();
        };
        for i in 0..10 {
            assert_eq!(places.write(&name(i), 1, &[i; 92]).unwrap(), (1, true));
            // Left one after the other, by the clock of the files
            left_at(i, 1000 - u64::from(i) * 10);
        }
        assert_eq!(holds(&places), 1000);
        // A newer one of a name that is kept takes no more room, and nothing goes
        assert_eq!(places.write(&name(0), 2, &[0; 92]).unwrap(), (2, true));
        assert!((0..10).all(|i| places.read(&name(i)).is_some()));

        // One more: the folder goes down to three quarters, by the oldest, and takes it
        assert_eq!(places.write(&name(10), 1, &[10; 92]).unwrap(), (1, true));
        let kept: Vec<u8> = (0..=10).filter(|i| places.read(&name(*i)).is_some()).collect();
        assert_eq!(kept, [0, 4, 5, 6, 7, 8, 9, 10], "the first was left anew a moment ago, and stays");
        assert_eq!(holds(&places), 800);
        assert_eq!(holds(&WalletPlaces::open(&dir, &[], 1000).unwrap()), 800);
        let _ = fs::remove_dir_all(&dir);
    }
}
