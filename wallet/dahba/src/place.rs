//! The wallet's place at a node: what it has read of the chain, sealed with a key that only its
//! seed phrase gives, so that the same phrase typed in elsewhere reads on from there and not from
//! the first block (see `kaspa_consensus_core::wallet_place` for why, and for what the node
//! can and cannot do with it).
//!
//! From the phrase come a secret that lets its holder write the place, the name the node keeps it
//! under (a hash of that secret, so the name alone writes nothing), and the key it is sealed
//! with. Each is of one network and of one layout of what a wallet saves: a wallet of another
//! version, which saves another layout, has a place of its own and never reads this one.
//!
//! A place is filled up to one of a few sizes before it is sealed, so its length says little of
//! how much the wallet holds.

use crate::{Error, Wallet, keys::Keys, state::State};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use kaspa_consensus_core::{
    network::NetworkType,
    wallet_place::{PLACE_SIZE_LIMIT, place_name},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use rand::RngCore;
use zeroize::Zeroizing;

/// Which layout of [`State`] a place holds. To be raised with every change to what `State`
/// holds, a field added at its end too: a wallet of before would read a newer place without the
/// new field and leave it behind again without it, for the newer wallet to take over.
/// `the_layout_of_a_place_is_the_layout_of_the_state` fails when the state changed and this did not.
///
/// 2: with the block rewards a wallet still owes itself (`state::Owed`) and what it kept of the
/// mined coins it only counts (`state::Made`). From here on a wallet that counts coins, or has
/// rewards yet to read from the node's book, leaves a place as well: whoever opens it reads
/// on where that wallet was.
///
/// 3: with the notes on the wallet's private payments (`crate::memo`).
const LAYOUT: u8 = 3;
/// The layout of before, whose places a wallet still opens where the node keeps none of this
/// one: all it lacks is at the end of the state and is none in it. It leaves none of them.
const LAYOUT_BEFORE: u8 = 2;
const NONCE_LEN: usize = 24;
/// What sealing adds to the filled-up contents: the nonce before them, the tag after
const SEAL_ADDS: usize = NONCE_LEN + 16;
/// A place is filled up to a multiple of this ...
const STEP: usize = 4 * 1024;
/// ... and from this size on, of this
const LARGE_FROM: usize = 64 * 1024;
const LARGE_STEP: usize = 16 * 1024;
/// A place is of a state this far under what the wallet has read, where it has put one aside:
/// ten seconds of blocks, under the thirty blocks a wallet stays behind the newest one anyway.
/// Blocks that deep leave the chain only when the network was split.
const PLACE_DEPTH: u64 = 100;
/// A node knows of places from this revision of its API on. One of before hangs up at the call.
const PLACES_SINCE: (u16, u16) = (1, 4);
/// A wallet with more notes than this holds more than a node keeps, whatever else it holds: a
/// note is saved in more bytes than this divides by. Known without saving it to see.
const NOTES_AT_MOST: usize = PLACE_SIZE_LIMIT / 128;

/// Why a wallet leaves no place
#[derive(Debug, PartialEq, Eq)]
pub enum NoPlace {
    /// What it knows now is not all the chain holds for its phrase. It may be later.
    NotNow,
    /// It holds more than a node keeps, as a wallet that mines does
    TooLarge,
}

/// What a wallet leaves with a node
pub struct Place {
    /// The name the node keeps it under
    pub name: Hash,
    /// What lets the node take it: the name is its hash
    pub secret: Hash,
    /// The blue score the wallet had read up to. A node keeps the newest it was given.
    pub version: u64,
    pub sealed: Vec<u8>,
}

/// Whether a state saved in this many bytes is one a node keeps, sealed
fn fits_a_place(saved: usize) -> bool {
    saved.checked_add(4).is_some_and(|len| filled_len(len) + SEAL_ADDS <= PLACE_SIZE_LIMIT)
}

fn filled_len(len: usize) -> usize {
    let step = if len >= LARGE_FROM { LARGE_STEP } else { STEP };
    len.div_ceil(step).max(1) * step
}

impl Keys {
    fn place_key(&self, what: &[u8], layout: u8) -> Zeroizing<[u8; 32]> {
        let network = match self.network {
            NetworkType::Mainnet => 0,
            NetworkType::Testnet => 1,
            NetworkType::Devnet => 2,
            NetworkType::Simnet => 3,
        };
        Zeroizing::new(*blake3::Hasher::new_keyed(&self.place_root).update(what).update(&[network, layout]).finalize().as_bytes())
    }

    fn place_secret(&self) -> Hash {
        self.place_secret_of(LAYOUT)
    }

    fn place_secret_of(&self, layout: u8) -> Hash {
        Hash::from_bytes(*self.place_key(b"write", layout))
    }

    fn place_cipher(&self, layout: u8) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(self.place_key(b"seal", layout).as_slice().into())
    }

    /// Seals what a wallet saves, for the place called `name`. `None` for more than a node keeps.
    fn seal_place(&self, name: &Hash, saved: &[u8]) -> Option<Vec<u8>> {
        self.seal_place_of(LAYOUT, name, saved)
    }

    fn seal_place_of(&self, layout: u8, name: &Hash, saved: &[u8]) -> Option<Vec<u8>> {
        let len = u32::try_from(saved.len()).ok()?;
        if !fits_a_place(saved.len()) {
            return None;
        }
        let mut contents = Zeroizing::new(Vec::with_capacity(filled_len(4 + saved.len())));
        contents.extend_from_slice(&len.to_le_bytes());
        contents.extend_from_slice(saved);
        let filled = filled_len(contents.len());
        contents.resize(filled, 0);
        if contents.len() + SEAL_ADDS > PLACE_SIZE_LIMIT {
            return None;
        }
        let mut nonce = [0; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let sealed = self
            .place_cipher(layout)
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: contents.as_slice(), aad: &name.as_bytes() })
            .expect("encryption");
        Some([nonce.as_slice(), &sealed].concat())
    }

    /// What was sealed for the place called `name`, of this layout, if this phrase sealed it
    fn open_place(&self, layout: u8, name: &Hash, sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let (nonce, sealed) = sealed.split_at_checked(NONCE_LEN)?;
        let contents = self.place_cipher(layout).decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: &name.as_bytes() }).ok()?;
        let contents = Zeroizing::new(contents);
        let (len, saved) = contents.split_at_checked(4)?;
        let len = u32::from_le_bytes(len.try_into().expect("four bytes")) as usize;
        Some(Zeroizing::new(saved.get(..len)?.to_vec()))
    }
}

impl Wallet {
    /// The name a node keeps the place under that a wallet of before left for this phrase
    /// (see `LAYOUT_BEFORE`): asked for where the node keeps none under [`Self::place_name`]
    pub fn place_name_before(&self) -> Hash {
        place_name(&self.keys.place_secret_of(LAYOUT_BEFORE))
    }

    /// The name a node keeps this wallet's place under
    pub fn place_name(&self) -> Hash {
        place_name(&self.keys.place_secret())
    }

    /// What the wallet leaves with a node, so that its phrase typed in elsewhere reads on from
    /// here. It is the newest of what the wallet put aside to go back to (see `Earlier`) that
    /// stands on blocks which no longer leave the chain. A wallet that has put nothing aside
    /// that deep leaves nothing yet: ten seconds of blocks after it was opened it has. A wallet
    /// made new leaves the chain's place it began at, which is that deep from the start. Should
    /// the block leave the chain after all, the place is of no use to who asks for it
    /// (`place_holds`), until the next one takes its place.
    ///
    /// Not where what it knows is less than all the chain holds for its phrase up to there, so
    /// that nobody may read on from it: a wallet that has read nothing, one that began after the
    /// first block on a node that had dropped the blocks before, one that passes over block
    /// rewards while a second wallet still looks at them, one made new that is not yet where it
    /// was made, and one that did not look for tokens on a network that has them. And not for a
    /// wallet that holds more than a node keeps.
    pub fn place(&self) -> Result<Place, NoPlace> {
        let made_new = self.begins_where_made() || self.passes_to_where_made();
        // One that passes over rewards may lack some of its own, unless it takes them from the node's book
        // nor one that has the rewards of a long stretch yet to read from it
        // One that has the rewards of a long stretch yet to read from the book leaves a place:
        // it says which, and whoever opens it reads them on
        let lacks_rewards = self.skip.allowed && !self.skip.book;
        if self.state.cursor.is_none() || self.state.partial || lacks_rewards || made_new || !self.knows_of_tokens(&self.state) {
            return Err(NoPlace::NotNow);
        }
        if self.state.notes.len() > NOTES_AT_MOST {
            return Err(NoPlace::TooLarge);
        }
        let name = self.place_name();
        // Only what stands deep in the chain. What the wallet knows now stands on the newest
        // blocks, which change places all the time: a place on one that left the chain is of no
        // use to whoever takes it (`place_holds`), and it would have taken the stead of a good
        // one. One restore in three, minutes after a wallet was made, read the whole chain so.
        let (version, saved) = self.earlier.settled(self.state.blue_score.saturating_sub(PLACE_DEPTH)).ok_or(NoPlace::NotNow)?;
        // Written out only where it can fit: a wallet that counts millions of coins is told so by its size
        let sealed = match fits_a_place(saved.len()).then(|| self.keys.seal_place(&name, &saved.bytes())).flatten() {
            Some(sealed) => sealed,
            // What was put aside while the wallet owed itself the block rewards of a long stretch
            // holds every private payment it passed over, more than a node keeps. What it knows
            // once they are found is small again, and that is put aside then: too large is only
            // a wallet that is so with nothing owed.
            None if self.state.owed.is_some() => return Err(NoPlace::NotNow),
            None if bincode::serialized_size(&self.state).is_ok_and(|len| usize::try_from(len).is_ok_and(fits_a_place)) => {
                return Err(NoPlace::NotNow);
            }
            None => return Err(NoPlace::TooLarge),
        };
        Ok(Place { name, secret: self.keys.place_secret(), version, sealed })
    }

    /// Whether a node that says this revision of its API can be asked for places at all
    pub fn node_knows_places(revision: (u16, u16)) -> bool {
        revision >= PLACES_SINCE
    }

    /// Asks the node for the place kept under `name`: `Ok(None)` where it keeps none for it,
    /// `Err` where it keeps no places or could not be asked
    pub async fn ask_for_place(rpc: &impl RpcApi, name: Hash) -> Result<Option<Vec<u8>>, Error> {
        let answer = rpc.get_wallet_place(name).await?;
        Ok(Some(answer.place).filter(|place| !place.is_empty()))
    }

    /// Whether the block a place was read up to is in the node's chain. A place is as old as the
    /// wallet that left it, and the block it stood on may have left the chain since: reading on
    /// from there would be reading the whole chain after all, with a detour.
    pub async fn place_holds(rpc: &impl RpcApi, state: &State) -> bool {
        let Some(cursor) = state.cursor else { return false };
        rpc.get_block(cursor, false).await.ok().and_then(|block| block.verbose_data).is_some_and(|data| data.is_chain_block)
    }

    /// Leaves a place with the node. Returns the version the node holds after it, which is a
    /// newer one where another wallet of the same phrase had read further.
    pub async fn leave_place(rpc: &impl RpcApi, place: Place) -> Result<u64, Error> {
        Ok(rpc.put_wallet_place(place.name, place.secret, place.version, place.sealed).await?.version)
    }

    /// What a place the node handed out holds, if this wallet's phrase sealed it and it is further
    /// than the wallet has read itself. The caller makes sure of the block it was read up to
    /// (`State::cursor`) before the wallet takes it: a place is as old as the wallet that left it.
    pub fn open_place(&self, sealed: &[u8]) -> Option<State> {
        let saved = [(LAYOUT, self.place_name()), (LAYOUT_BEFORE, self.place_name_before())]
            .into_iter()
            .find_map(|(layout, name)| self.keys.open_place(layout, &name, sealed))?;
        let state: State = bincode::deserialize(&saved).ok()?;
        (state.cursor.is_some() && !state.partial && state.blue_score > self.state.blue_score && self.knows_of_tokens(&state))
            .then_some(state)
    }

    /// Whether what was read looked for tokens wherever this network has them: nobody reads on
    /// from what did not, it would never find the tokens of before
    fn knows_of_tokens(&self, state: &State) -> bool {
        state.tokens.followed || !self.follows_tokens()
    }

    /// Reads on from a place (see [`Self::open_place`]) and no longer from where the wallet was.
    /// What it has sent and is not on the chain yet stays put aside, and the addresses it has
    /// handed out stay handed out.
    pub fn take_place(&mut self, state: State) {
        let other = self.beside(state);
        self.take_from(other);
        // A place of this wallet's stands above the block it was made at: nothing is left to get past
        self.made_at = None;
        // What to go back to when a block read from here on leaves the chain: without it, that
        // would be the first block
        self.earlier.keep_given(&self.state, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const OTHER: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    fn keys(phrase: &str, network: NetworkType) -> Keys {
        Keys::from_phrase(phrase, network).unwrap()
    }

    #[test]
    fn a_place_opens_for_its_phrase_on_its_network_and_for_nothing_else() {
        let mine = keys(PHRASE, NetworkType::Mainnet);
        let name = place_name(&mine.place_secret());
        let saved = vec![7; 10_000];
        let sealed = mine.seal_place(&name, &saved).unwrap();
        assert_eq!(*mine.open_place(LAYOUT, &name, &sealed).unwrap(), saved);
        // The same phrase in another wallet
        assert_eq!(*keys(PHRASE, NetworkType::Mainnet).open_place(LAYOUT, &name, &sealed).unwrap(), saved);

        // Another phrase, another network, another name: nothing
        assert!(keys(OTHER, NetworkType::Mainnet).open_place(LAYOUT, &name, &sealed).is_none());
        let on_testnet = keys(PHRASE, NetworkType::Testnet);
        assert!(on_testnet.open_place(LAYOUT, &name, &sealed).is_none());
        assert_ne!(on_testnet.place_secret(), mine.place_secret());
        assert!(mine.open_place(LAYOUT, &Hash::from_bytes([9; 32]), &sealed).is_none());
        // A place that was changed on the way, or cut short
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(mine.open_place(LAYOUT, &name, &changed).is_none());
        assert!(mine.open_place(LAYOUT, &name, &sealed[..sealed.len() - 1]).is_none());
        assert!(mine.open_place(LAYOUT, &name, &[]).is_none());

        // Sealed anew every time, and the secret is not the name
        assert_ne!(mine.seal_place(&name, &saved).unwrap(), sealed);
        assert_ne!(mine.place_secret(), name);
    }

    #[test]
    fn a_place_is_filled_up_and_kept_under_what_a_node_takes() {
        let mine = keys(PHRASE, NetworkType::Mainnet);
        let name = place_name(&mine.place_secret());
        let len = |saved: usize| mine.seal_place(&name, &vec![1; saved]).map(|sealed| sealed.len());
        // Whatever a small wallet holds, its place is one size
        assert_eq!(len(0), Some(STEP + SEAL_ADDS));
        assert_eq!(len(1), len(STEP - 4));
        assert_eq!(len(STEP - 3), Some(2 * STEP + SEAL_ADDS));
        assert_eq!(len(LARGE_FROM), Some(LARGE_FROM + LARGE_STEP + SEAL_ADDS));
        // The largest that fits, and one byte more
        let most = PLACE_SIZE_LIMIT - LARGE_STEP - 4;
        assert!(len(most).is_some_and(|len| len <= PLACE_SIZE_LIMIT));
        assert_eq!(*mine.open_place(LAYOUT, &name, &mine.seal_place(&name, &vec![1; most]).unwrap()).unwrap(), vec![1; most]);
        assert_eq!(len(PLACE_SIZE_LIMIT), None);
    }

    /// What a wallet leaves is the newest it put aside that is deep enough, read back by another
    /// wallet of the phrase that is not as far; one that reads no rewards itself leaves nothing
    #[test]
    fn a_wallet_leaves_a_settled_state_and_another_of_its_phrase_reads_on_from_it() {
        let read_to = |blue_score: u64| State { cursor: Some(Hash::from_u64_word(blue_score)), blue_score, ..State::default() };
        let open = |phrase: &str, state: State| Wallet::new_without_tokens(phrase, NetworkType::Mainnet, state).unwrap();
        assert_eq!(open(PHRASE, State::default()).place().err(), Some(NoPlace::NotNow));
        assert_eq!(open(PHRASE, State { partial: true, ..read_to(500) }).place().err(), Some(NoPlace::NotNow));

        // Nothing put aside: nothing is left, since what it knows now stands on the newest blocks
        let mut wallet = open(PHRASE, read_to(5_000));
        assert_eq!(wallet.place().err(), Some(NoPlace::NotNow));
        // Put aside 50 blocks ago, which is not deep enough, and 1,000 blocks ago, which is
        wallet.earlier.keep(&read_to(4_000));
        wallet.earlier.keep_now(&read_to(4_950));
        let place = wallet.place().unwrap();
        assert_eq!((place.version, place.name), (4_000, wallet.place_name()));
        assert_eq!(place_name(&place.secret), place.name);

        let mut restored = open(PHRASE, State::default());
        assert_eq!(restored.place_name(), place.name);
        let state = restored.open_place(&place.sealed).expect("the phrase opens it");
        assert_eq!((state.blue_score, state.cursor), (4_000, Some(Hash::from_u64_word(4_000))));
        restored.take_place(state);
        assert_eq!(restored.state.blue_score, 4_000);
        assert_eq!(restored.earlier.kept(), vec![4_000]);
        // As far as the place, or further: no use for it
        assert!(restored.open_place(&place.sealed).is_none());
        assert!(open(PHRASE, read_to(4_500)).open_place(&place.sealed).is_none());
        assert!(open(OTHER, State::default()).open_place(&place.sealed).is_none());

        // While it passes over block rewards it may lack some of its own
        wallet.pass_over_rewards(true);
        assert_eq!(wallet.place().err(), Some(NoPlace::NotNow));
        wallet.pass_over_rewards(false);
        assert!(wallet.place().is_ok());
        // Not where it takes them from the node's book: with the rewards it has yet to read
        // from it, which its place says, for whoever opens it to read on
        let owing = State { owed: crate::state::Added(Some(crate::state::Owed { low: Hash::from_u64_word(1), high: Hash::from_u64_word(4_000), ..Default::default() })), ..read_to(4_960) };
        let mut owes = open(PHRASE, State { blue_score: 5_100, cursor: Some(Hash::from_u64_word(5_100)), ..owing.clone() });
        owes.read_rewards_from_book(true);
        owes.earlier.keep_now(&owing);
        let place = owes.place().unwrap();
        assert_eq!(place.version, 4_960);
        let opened = open(PHRASE, State::default()).open_place(&place.sealed).expect("the phrase opens it");
        assert_eq!(opened.owed.0.map(|owed| (owed.low, owed.high)), Some((Hash::from_u64_word(1), Hash::from_u64_word(4_000))));

        // What it puts aside while it owes holds every private payment it passed over, which on
        // a chain in use is more than a node keeps. Nothing is left then, and the wallet is not
        // told it is too large: it asks again, and leaves what it knows once the rewards are found
        let mut large = owing.clone();
        large.owed.0.as_mut().unwrap().spent = (0..10_000u64).map(|number| (Hash::from_u64_word(number).as_bytes(), 0)).collect();
        let mut owes = open(PHRASE, State { blue_score: 5_100, cursor: Some(Hash::from_u64_word(5_100)), ..large.clone() });
        owes.read_rewards_from_book(true);
        owes.earlier.keep_now(&large);
        assert_eq!(owes.place().err(), Some(NoPlace::NotNow));
        // All found, and the large state is still the one that is deep enough
        owes.state.owed.0 = None;
        assert_eq!(owes.place().err(), Some(NoPlace::NotNow));
        // What it found at that block is put aside in the stead of what it had there
        owes.earlier.keep_found(&State { owed: Default::default(), ..large.clone() }, true);
        assert_eq!(owes.place().map(|place| place.version).ok(), Some(4_960));
        // Too large is a wallet that holds more than a node keeps with nothing owed
        let mut heavy = read_to(4_960);
        heavy.made.0 = (0..5_000u64)
            .map(|number| (Hash::from_u64_word(number).as_bytes(), crate::state::Made { transaction_id: Hash::from_u64_word(number), output: 0, diversifier: [0; 11] }))
            .collect();
        let mut holds = open(PHRASE, State { blue_score: 5_100, cursor: Some(Hash::from_u64_word(5_100)), ..heavy.clone() });
        holds.read_rewards_from_book(true);
        holds.earlier.keep_now(&heavy);
        assert_eq!(holds.place().err(), Some(NoPlace::TooLarge));

        // A place a wallet of the layout before left is under another name, sealed with another
        // key: opened as well, and nothing a wallet leaves now is under that name
        let before = open(PHRASE, State::default());
        assert_ne!(before.place_name_before(), before.place_name());
        let saved = bincode::serialize(&read_to(3_000)).unwrap();
        let sealed = before.keys.seal_place_of(LAYOUT_BEFORE, &before.place_name_before(), &saved[..saved.len() - 17]).unwrap();
        assert_eq!(before.open_place(&sealed).map(|state| state.blue_score), Some(3_000));
        assert!(before.keys.open_place(LAYOUT, &before.place_name(), &sealed).is_none());

        // On a network with tokens nobody reads on from what did not look for them
        let with_tokens = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        assert!(with_tokens.follows_tokens() && with_tokens.open_place(&place.sealed).is_none());
        let mut looked = read_to(6_000);
        looked.tokens.followed = true;
        let mut further = open(PHRASE, State { cursor: Some(Hash::from_u64_word(6_500)), blue_score: 6_500, ..looked.clone() });
        further.earlier.keep(&looked);
        let place = further.place().unwrap();
        assert_eq!(with_tokens.open_place(&place.sealed).map(|state| state.blue_score), Some(6_000));
        // And a wallet made new there leaves none before it stands where it was made
        let mut new = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        new.made_new(Hash::from_u64_word(1));
        new.state = looked;
        assert!(new.passes_to_where_made());
        assert_eq!(new.place().err(), Some(NoPlace::NotNow));
    }

    /// A wallet's state as saved bytes has this length while nothing was added to it or taken
    /// from it. A change here means `LAYOUT` has to go up.
    #[test]
    fn the_layout_of_a_place_is_the_layout_of_the_state() {
        assert_eq!((LAYOUT, bincode::serialize(&State::default()).unwrap().len()), (3, EMPTY_STATE_LEN));
    }
    const EMPTY_STATE_LEN: usize = 164 + 16 + 9 + 17;
}
