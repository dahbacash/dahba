//! The chain's place: what a wallet that owns nothing has read of the chain up to a block.
//!
//! A wallet made new has nothing to find in the chain of before. On a network with tokens it
//! still needs what that chain left behind for everybody: the note commitment tree, the reserves
//! and the market of every token, and the tree of every token's pool. Read off the chain, that
//! is work which grows with the chain for ever, however much of it the wallet passes over
//! (`Wallet::passes_to_where_made`).
//!
//! It is the same for every wallet, so one program reads it for all of them: a wallet of a phrase
//! that nobody is paid at, which runs beside a node and leaves what it has read there every few
//! seconds (the `placer`). A wallet made new asks the node for the newest of these under the
//! block it was made at (`kaspa_consensus_core::wallet_place::chain_place_name`), and reads on
//! from there block by block, as a wallet does that was closed for a moment.
//!
//! Nothing in it is anybody's: it holds no key, no address, no note and no holding with an owner.
//! A node that hands out a wrong one costs a wallet what a wrong tree costs it anywhere: the tree
//! is held against the chain's before it is built on (`tree_is_the_chains`), and a wallet whose
//! tree is not the chain's reads the chain itself.

use crate::{
    Wallet,
    state::{Added, State},
    token::Descriptor,
    tokens::{Holding, TokenPool, Tokens},
    tree::NoteTree,
};
use kaspa_consensus_core::{
    network::NetworkType,
    tx::{ScriptPublicKey, TransactionOutpoint},
    wallet_place::chain_place_name,
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Which layout a chain's place is written in: its first byte. To be raised with every change
/// to what it holds, or to how a tree, a holding or a token is saved. A wallet that reads another
/// layout than the one it finds takes nothing, and passes over the chain as before there were any.
const LAYOUT: u8 = 1;

/// A node hands out the chain's places from this revision of its API on
const CHAIN_PLACES_SINCE: (u16, u16) = (1, 4);

/// How far under the block a wallet was made at the place it takes has to be, in blue score: the
/// newest blocks change places, and what it was made at may not have been in the chain
const UNDER_MADE: u64 = 10;

/// A wallet whose place is this far under where it was made (five minutes of blocks) or further
/// goes on passing over what lies between, in place of reading it block by block: its phrase
/// was written down slowly, or its page was closed before it had read anything
const FAR_UNDER_MADE: u64 = 3_000;

#[derive(Serialize, Deserialize)]
struct ChainPlace {
    /// The chain block it was read up to
    cursor: Hash,
    blue_score: u64,
    daa_score: u64,
    /// The note commitment tree of the coin's pool there
    tree: NoteTree,
    /// On a network that has tokens: what is everybody's of them
    tokens: Option<ChainTokens>,
}

#[derive(Default, Serialize, Deserialize)]
struct ChainTokens {
    known: HashMap<Hash, Descriptor>,
    /// Every unspent reserve and every market: the holdings that have no owner
    holdings: HashMap<TransactionOutpoint, Holding>,
    /// The tree of every token's pool, and whether it was followed from the pool's first payment
    pools: HashMap<Hash, (bool, NoteTree)>,
    creators: HashMap<Hash, ScriptPublicKey>,
}

fn network_byte(network: NetworkType) -> u8 {
    match network {
        NetworkType::Mainnet => 0,
        NetworkType::Testnet => 1,
        NetworkType::Devnet => 2,
        NetworkType::Simnet => 3,
    }
}

impl ChainPlace {
    /// What is everybody's of a state. `None` for a state that holds something of its wallet's
    /// own, or that is not all the chain has up to its block.
    fn of(state: &State, with_tokens: bool) -> Option<Self> {
        let tokens = &state.tokens;
        let owns = !state.notes.is_empty()
            || !state.utxos.is_empty()
            || tokens.holdings.values().any(|holding| holding.path.is_some())
            || tokens.pools.values().any(|pool| !pool.notes.is_empty());
        if owns || state.partial || with_tokens != tokens.followed {
            return None;
        }
        Some(Self {
            cursor: state.cursor?,
            blue_score: state.blue_score,
            daa_score: state.daa_score,
            tree: state.tree.clone(),
            tokens: with_tokens.then(|| ChainTokens {
                known: tokens.known.clone(),
                holdings: tokens.holdings.clone(),
                pools: tokens.pools.iter().map(|(id, pool)| (*id, (pool.followed, pool.tree.clone()))).collect(),
                creators: tokens.creators.0.clone(),
            }),
        })
    }

    fn write(&self, network: NetworkType) -> Option<Vec<u8>> {
        let mut bytes = vec![LAYOUT, network_byte(network)];
        bincode::serialize_into(&mut bytes, self).ok()?;
        Some(bytes)
    }

    fn read(network: NetworkType, bytes: &[u8]) -> Option<Self> {
        let (head, rest) = bytes.split_at_checked(2)?;
        (head == [LAYOUT, network_byte(network)]).then(|| bincode::deserialize(rest).ok())?
    }

    /// The state of a wallet that has read this much and owns nothing of it
    fn into_state(self) -> State {
        let tokens = match self.tokens {
            None => Tokens::default(),
            Some(ChainTokens { known, holdings, pools, creators }) => Tokens {
                followed: true,
                known,
                // An owner is never taken from a place: what a wallet owns it finds itself
                holdings: holdings.into_iter().filter(|(_, holding)| holding.path.is_none()).collect(),
                pools: pools
                    .into_iter()
                    .map(|(id, (followed, tree))| (id, TokenPool { followed, tree, notes: HashMap::new() }))
                    .collect(),
                creators: Added(creators),
                ..Tokens::default()
            },
        };
        State {
            cursor: Some(self.cursor),
            blue_score: self.blue_score,
            daa_score: self.daa_score,
            tree: self.tree,
            tokens: Added(tokens),
            ..State::default()
        }
    }
}

/// A chain's place as a program beside a node leaves it: the blue score and the block it was read
/// up to, and its bytes
pub struct ChainPlaceLeft {
    pub blue_score: u64,
    pub cursor: Hash,
    pub bytes: Vec<u8>,
}

impl Wallet {
    /// What this wallet has read of the chain, for any wallet made new to read on from. `None`
    /// for a wallet that owns something, which is no wallet to leave one, and for one that has
    /// not read all the chain holds up to its block.
    pub fn chain_place(&self) -> Option<ChainPlaceLeft> {
        let place = ChainPlace::of(&self.state, self.follows_tokens())?;
        Some(ChainPlaceLeft { blue_score: place.blue_score, cursor: place.cursor, bytes: place.write(self.keys.network)? })
    }

    /// The state a chain's place holds, for the program that leaves them to go on from the last
    /// one it left. `None` for bytes that are no such place of this network and layout.
    pub fn chain_place_state(network: NetworkType, bytes: &[u8]) -> Option<State> {
        ChainPlace::read(network, bytes).map(ChainPlace::into_state)
    }

    /// Whether a node that says this revision of its API can be asked for the chain's places
    pub fn node_knows_chain_places(revision: (u16, u16)) -> bool {
        revision >= CHAIN_PLACES_SINCE
    }

    /// The block this wallet was made at, for as long as it has the chain of before to get past
    /// ([`Self::passes_to_where_made`]): the one a chain's place has to be under
    pub fn made_block(&self) -> Option<Hash> {
        self.made_at.filter(|_| self.passes_to_where_made() && self.state.cursor.is_none()).map(|(made, _)| made)
    }

    /// Asks the node for the newest chain's place under `made`, the block a wallet was made at.
    /// Returns its bytes and the blue score it has to be at or under. `None` where the node has
    /// none that old, keeps none, or could not be asked: the wallet passes over the chain itself.
    pub async fn ask_for_chain_place(rpc: &impl RpcApi, made: Hash) -> Option<(Vec<u8>, u64)> {
        let made = rpc.get_block(made, false).await.ok()?.header.blue_score;
        let under = made.checked_sub(UNDER_MADE).filter(|under| *under > 0)?;
        let answer = rpc.get_wallet_place_under(chain_place_name(), under).await.ok()?;
        Some((answer.place, under)).filter(|(place, _)| !place.is_empty())
    }

    /// Begins a wallet made new at a chain's place the node handed out, in place of passing over
    /// the chain of before it was made. `made` is the block the place was asked for
    /// ([`Self::made_block`]) and `under` the blue score the place has to be at or under, so
    /// that the wallet stands under the block it was made at and misses nothing of its own.
    /// Returns whether it took it; a wallet that did not is as it was.
    ///
    /// The node says the block of a place it hands out is in its chain. Should that block leave
    /// the chain all the same, the wallet goes back to the place and from there to nothing, and
    /// reads the chain itself.
    pub fn take_chain_place(&mut self, bytes: &[u8], made: Hash, under: u64) -> bool {
        if self.made_block() != Some(made) {
            return false;
        }
        let Some(place) = ChainPlace::read(self.keys.network, bytes) else { return false };
        if place.blue_score > under || place.tokens.is_some() != self.follows_tokens() {
            return false;
        }
        let near = under.saturating_sub(place.blue_score) < FAR_UNDER_MADE;
        self.state = State {
            receive_index: self.state.receive_index,
            private_index: self.state.private_index,
            hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
            ..place.into_state()
        };
        // Near where it was made it reads on block by block. From further under it passes over
        // what lies between, as it would have from the first block (`passes_to_where_made`).
        if near {
            self.made_at = None;
        }
        // What to go back to when a block read from here on leaves the chain, and what the
        // wallet leaves as its first place: deep in the chain, where what it has read since is not
        self.earlier.keep_given(&self.state, true);
        // The tree is the node's word: held against the chain's before it is built on
        self.lean.owe();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::OwnedNote;

    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const OTHER: &str = "legal winner thank year wave sausage worth useful legal winner thank yellow";

    fn read_to(blue_score: u64) -> State {
        let mut state = State { cursor: Some(Hash::from_u64_word(blue_score)), blue_score, daa_score: blue_score + 7, ..State::default() };
        state.tokens.followed = true;
        state
    }

    /// A state with a token known, a pool followed and a market held, none of it anybody's
    fn with_tokens(blue_score: u64) -> State {
        let mut state = read_to(blue_score);
        let token = Hash::from_u64_word(99);
        state.tokens.pools.insert(token, TokenPool { followed: true, ..TokenPool::default() });
        state.tokens.creators.insert(token, ScriptPublicKey::from_vec(0, vec![1, 2, 3]));
        state
    }

    #[test]
    fn a_wallet_made_new_reads_on_from_what_a_wallet_that_owns_nothing_left() {
        let keeper = Wallet::new(OTHER, NetworkType::Mainnet, with_tokens(5_000)).unwrap();
        let left = keeper.chain_place().expect("it owns nothing");
        assert_eq!((left.blue_score, left.cursor), (5_000, Hash::from_u64_word(5_000)));

        let made = Hash::from_u64_word(1);
        let mut wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        // Only a wallet made new takes one
        assert!(wallet.made_block().is_none() && !wallet.take_chain_place(&left.bytes, made, 6_000));
        wallet.made_new(made);
        assert_eq!(wallet.made_block(), Some(made));
        // Not one that is past where it was made
        assert!(!wallet.take_chain_place(&left.bytes, made, 4_999));
        // Nor one that was asked for another wallet
        assert!(!wallet.take_chain_place(&left.bytes, Hash::from_u64_word(2), 6_000));
        assert!(wallet.state.cursor.is_none() && wallet.passes_to_where_made());
        // Nor bytes that are something else, another layout, or another network's
        assert!(!wallet.take_chain_place(&[], made, 6_000));
        assert!(!wallet.take_chain_place(&[LAYOUT + 1, 0], made, 6_000));
        let mut other_layout = left.bytes.clone();
        other_layout[0] += 1;
        assert!(!wallet.take_chain_place(&other_layout, made, 6_000));
        let testnet = Wallet::new(OTHER, NetworkType::Testnet, with_tokens(5_000)).unwrap().chain_place().unwrap();
        assert!(!wallet.take_chain_place(&testnet.bytes, made, 6_000));

        let keys = wallet.state.hash_based_keys.len();
        assert!(wallet.take_chain_place(&left.bytes, made, 5_000));
        let state = &wallet.state;
        assert_eq!((state.cursor, state.blue_score, state.daa_score), (Some(left.cursor), 5_000, 5_007));
        assert!(state.tokens.followed && state.tokens.pools.len() == 1 && state.tokens.creators.len() == 1);
        // Its own keys stay, and it no longer has the chain of before to get past
        assert_eq!(state.hash_based_keys.len(), keys);
        assert!(!wallet.passes_to_where_made() && wallet.made_block().is_none() && !wallet.sync_question().skip);
        // It has something to go back to, and leaves a place of its own from here on
        assert_eq!(wallet.earlier.kept(), vec![5_000]);
        assert_eq!(wallet.place().map(|place| place.version).ok(), Some(5_000));
        // A second one is not taken
        assert!(!wallet.take_chain_place(&left.bytes, made, 6_000));

        // A place far under where the wallet was made: it passes over what lies between
        let mut slow = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        slow.made_new(made);
        assert!(slow.take_chain_place(&left.bytes, made, 5_000 + FAR_UNDER_MADE));
        assert!(slow.passes_to_where_made() && slow.made_block().is_none());
        let question = slow.sync_question();
        assert!(question.skip && question.up_to == Some(made) && question.start == left.cursor);
        // And leaves no place of its own before it is there
        assert!(slow.place().is_err());
    }

    /// The saved length of a place that holds one of everything. A change here means a tree, a
    /// holding or a token is saved another way, and `LAYOUT` has to go up: the program that
    /// leaves the places and the wallets that take them are not updated at the same time.
    #[test]
    fn the_layout_of_a_chain_s_place_is_the_layout_of_what_it_holds() {
        let descriptor = crate::token::tests::descriptor();
        let id = descriptor.id();
        let mut state = with_tokens(1);
        let (reserve, coins) = descriptor.launch_states().remove(0);
        state.tokens.holdings.insert(
            TransactionOutpoint::new(Hash::from_u64_word(5), 1),
            Holding { token: id, state: reserve, coins, daa_score: 1, path: None },
        );
        state.tokens.known.insert(id, descriptor);
        let place = ChainPlace::of(&state, true).unwrap();
        assert_eq!((LAYOUT, place.write(NetworkType::Mainnet).unwrap().len()), (1, ONE_OF_EACH_LEN));
    }
    const ONE_OF_EACH_LEN: usize = 609;

    #[test]
    fn nothing_that_is_somebody_s_goes_into_a_chain_s_place() {
        let open = |state: State| Wallet::new(OTHER, NetworkType::Mainnet, state).unwrap();
        // Nothing read, or not all of it
        assert!(open(State::default()).chain_place().is_none());
        assert!(open(State { partial: true, ..read_to(500) }).chain_place().is_none());
        // A note of the wallet's own
        let mut state = read_to(500);
        let note = OwnedNote { recipient: vec![], value: 1, rho: [0; 32], rseed: [0; 32], position: 0, nullifier: [1; 32] };
        state.notes.insert([1; 32], note.clone());
        assert!(open(state).chain_place().is_none());
        // Or one in the pool of a token
        let mut state = with_tokens(500);
        state.tokens.pools.values_mut().for_each(|pool| {
            pool.notes.insert([1; 32], note.clone());
        });
        assert!(open(state).chain_place().is_none());
        // What a place holds is read back as it was left, by the program that left it
        let left = open(with_tokens(700)).chain_place().unwrap();
        let state = Wallet::chain_place_state(NetworkType::Mainnet, &left.bytes).unwrap();
        assert_eq!((state.cursor, state.blue_score, state.tokens.pools.len()), (Some(left.cursor), 700, 1));
        assert!(Wallet::chain_place_state(NetworkType::Testnet, &left.bytes).is_none());
        // On a network without tokens it holds none, and is not for a wallet of one that has them
        let plain = Wallet::new_without_tokens(OTHER, NetworkType::Mainnet, State { cursor: Some(Hash::from_u64_word(3)), ..State::default() })
            .unwrap()
            .chain_place()
            .unwrap();
        let mut wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        wallet.made_new(Hash::from_u64_word(1));
        assert!(!wallet.take_chain_place(&plain.bytes, Hash::from_u64_word(1), 6_000));
    }
}
