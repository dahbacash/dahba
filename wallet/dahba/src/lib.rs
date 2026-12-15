//! The Dahba wallet engine.
//!
//! One seed phrase holds two balances: a public one (ordinary addresses and UTXOs) and a private one
//! (shielded notes). The wallet follows the chain through a node's RPC, block by block, picking out
//! what belongs to it, and builds the four kinds of payment between public and private funds.
//!
//! Tokens are held by the same phrase, on the same two sides: [`token`] is the rules every token
//! follows, [`tokens`] what the wallet reads of them from the chain, [`token_send`] their payments.

mod book;
mod chain_place;
mod counted;
mod earlier;
mod handed;
mod keys;
mod lean;
pub mod market;
mod memo;
mod pace;
mod place;
mod send;
mod state;
mod steps;
pub mod token;
mod token_send;
mod tokens;
mod tree;
mod vault;

pub use book::{BookSays, FillAnswer, FillQuestion, WakeAnswer, WakeQuestion};
pub use chain_place::ChainPlaceLeft;
pub use dahba_shielded::address::{KeptAddress, REWARD_ADDRESS_KEPT};
pub use handed::Handed;
pub use keys::{HashBasedKey, KeyPath, new_phrase};
pub use market::{Market, Payout, Terms, Trade};
pub use memo::{MEMO_LEN, Memo, MemoAnswer, MemoQuestion, Memos};
pub use pace::{Pace, between_saves, rest_after_combining, rest_after_refusals};
pub use place::{NoPlace, Place};
pub use send::{
    Destination, FEE_WENT_UP, FromBoth, MAX_SPENDS, MAX_TRANSACTIONS, NO_ANSWER, Plan, PrivateTo, Source, Unsealed, only_brought, sent_in_part,
};
pub use state::{Activity, Added, Dormant, Kept, Kind, Line, Made, Owed, OwnedNote, Payment, State, Utxo};
pub use steps::{Brought, Forecast, TokenFrom, TokenStep};
pub use token_send::{CARRY, BuiltCoins, BuiltTokens, MAX_TOKEN_SPENDS, MarketMove, ProvenCoins, ProvenTokens, RESERVE_COINS, TokenPlan};
pub use tokens::{Holding, MarketAt, MarketStep, Noted, TokenActivity, TokenBalance, TokenPool, Tokens};
pub use vault::Vault;

use dahba_shielded::{address::MiningKey, orchard::circuit::ProvingKey};
use kaspa_addresses::{Address, Version};
use kaspa_consensus_core::{
    config::params::Params,
    network::{NetworkId, NetworkType},
    tx::TransactionOutpoint,
    wallet_skip::{self, WalletSkipEnd, WalletSkipShort, WalletSkipTree},
};
use kaspa_rpc_core::{
    GetVirtualChainFromBlockV2Response, GetWalletChainResponse, GetWalletSkipResponse, RpcChainBlockAcceptedTransactions, RpcDataVerbosityLevel, RpcError,
    RpcOptionalTransaction, api::rpc::RpcApi,
};
use kaspa_txscript::{extract_script_pub_key_address, pay_to_address_script, pay_to_script_hash_script, quantum::Scheme};
use book::{Book, Found};
use earlier::Earlier;
use keys::Keys;
use rayon::prelude::*;
use state::{Rewards, Scripts};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
    time::Duration,
};
use thiserror::Error;
use tokens::Owners;
use tree::NoteTree;
// The clock of the browser where the wallet runs in one, the system's everywhere else
use web_time::Instant;

/// How many receive addresses past the current one are watched, and how far past the last paid
/// address the current one may be. The two together mean a wallet restored from its phrase finds
/// every payment: it reads on from each paid address it finds to the ones the old wallet could
/// have handed out after it.
const LOOKAHEAD: u32 = 20;
/// How long funds used by a payment stay set aside while it has not shown up on the chain
const PENDING_TIMEOUT: Duration = Duration::from_secs(120);
/// How many nullifiers a wallet keeps at most where it was asked to keep those of every payment
/// it applies (`Wallet::keep_spends`): 64 MB of them. It is what a wallet restored from its
/// phrase keeps for the minutes its mined coins are counted, and every private payment the
/// chain ever took adds to it.
const SPENDS_AT_MOST: usize = 2_000_000;

#[derive(Debug, Error)]
pub enum Error {
    #[error("That seed phrase is not valid. Check the words and their order.")]
    BadSeedPhrase,
    #[error("A seed phrase has 12 or 24 words.")]
    BadWordCount,
    #[error("This computer could not make a safe seed phrase. Try again.")]
    NoRandomness,
    #[error("Wrong password.")]
    WrongPassword,
    #[error("The wallet file is damaged.")]
    CorruptFile,
    #[error("That address is not valid on this network.")]
    BadAddress,
    #[error("Not enough funds. This needs {needed} and {available} is available.")]
    InsufficientFunds { needed: String, available: String },
    #[error("The amount must be more than zero.")]
    ZeroAmount,
    #[error("This payment is too large for one transaction. Send it in smaller parts.")]
    TooLarge,
    #[error(
        "Your private funds are in {pieces} pieces, and one payment can use {MAX_SPENDS} of them. You can send up to {most} at once. Combine the pieces to send more."
    )]
    TooManyPieces { pieces: usize, most: String },
    #[error("There is nothing to combine: fewer than two pieces of private funds can be spent right now.")]
    NothingToCombine,
    #[error("This amount is too small for a public payment. Send a larger amount.")]
    TooSmall,
    #[error(
        "Your last {LOOKAHEAD} addresses were never paid. Use one of them first, so that your seed phrase can always find your funds."
    )]
    TooManyUnusedAddresses,
    #[error("The node gave an incomplete answer. The wallet will read the chain again.")]
    IncompleteNodeAnswer,
    #[error("The node said: {0}")]
    Node(String),
    #[error("Could not build the transaction: {0}")]
    Build(String),
    #[error("Tokens are not on for this wallet yet.")]
    TokensOff,
    #[error("This wallet does not know that token.")]
    UnknownToken,
    #[error("Not enough {ticker}. This needs {needed} and {available} is available.")]
    NotEnoughToken { ticker: String, needed: String, available: String },
    #[error("Your {ticker} is in several pieces, and one payment cannot use them all. You can send up to {most} at once.")]
    TokenInPieces { ticker: String, most: String },
    #[error("The public side of {ticker} holds its private tokens in several pieces. You can make up to {most} public at once.")]
    ReserveInPieces { ticker: String, most: String },
    #[error("Not enough private coins. This needs {needed} for the fee and what the tokens sit on, and {available} is available.")]
    NotEnoughPrivateCoins { needed: String, available: String },
    #[error("Your private coins are in pieces too small to pay for this. Combine them first.")]
    PrivateCoinsInPieces,
    #[error("A token's name has 1 to 32 letters, with no space at either end.")]
    BadTokenName,
    #[error("A ticker has 1 to 12 capital letters or digits.")]
    BadTicker,
    #[error("The supply must be more than zero, and what the chain can count.")]
    BadSupply,
    #[error("A token counts in 18 decimals at most.")]
    BadDecimals,
    #[error("The creator fee is 3% at most.")]
    BadMarketTerms,
    #[error("This token is not traded here.")]
    NoMarket,
    #[error("That is too little to trade.")]
    TradeTooSmall,
    #[error("The pool holds no {0} yet. It gets some when {0} is swapped the other way.")]
    MarketHoldsNone(String),
    #[error("There are no fees to pay out yet.")]
    NoFeesOwed,
    #[error("The fees are too small to pay out yet.")]
    FeesTooSmall,
    #[error("This wallet does not know the address of the token's creator.")]
    UnknownCreator,
    #[error("Only the wallet that launched this market can move what is in it.")]
    NoKeeper,
    #[error("That note is empty or too long.")]
    BadNote,
    #[error("That note is too long. A note holds {MEMO_LEN} letters, or fewer where they are not plain ones.")]
    MemoTooLong,
    #[error("A note goes only with a payment to a private address. Anybody could read it on a public one.")]
    MemoInPublic,
}

impl From<token::DescriptorError> for Error {
    fn from(err: token::DescriptorError) -> Self {
        match err {
            token::DescriptorError::Name => Error::BadTokenName,
            token::DescriptorError::Ticker => Error::BadTicker,
            token::DescriptorError::Supply => Error::BadSupply,
            token::DescriptorError::Decimals => Error::BadDecimals,
            token::DescriptorError::Market => Error::BadMarketTerms,
        }
    }
}

impl From<RpcError> for Error {
    fn from(err: RpcError) -> Self {
        Error::Node(err.to_string())
    }
}

/// Whether the node's refusal to continue from a block means it does not have that block: it
/// dropped it as too old, or it runs another chain. The node's words for the two cases are matched,
/// since they arrive as text over a connection.
fn block_is_gone(err: &RpcError) -> bool {
    let text = err.to_string();
    text.contains("cannot find header") || text.contains("retention root")
}

/// Whether a node has the chain from its first block `first` on, so that a wallet with no history
/// reads all of it there. A node that joined through a later block of the chain (a pruning proof),
/// or that dropped its old blocks, does not: a wallet restored on it would begin at the node's
/// oldest block and leave private funds of before unseen (`Wallet::start_late`). `None` where the
/// node does not say (it is busy, or the connection dropped): asked again later.
///
/// For an app that has a second node to ask: it reads through that one where its own falls short.
pub async fn holds_the_chain_from(rpc: &impl RpcApi, first: kaspa_hashes::Hash) -> Option<bool> {
    // The question a wallet with no history asks first, without what the blocks hold
    match rpc.get_virtual_chain_from_block(first, false, None).await {
        Ok(_) => Some(true),
        Err(err) if block_is_gone(&err) => Some(false),
        Err(_) => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Balance {
    pub public: u64,
    /// The part of `public` that can be spent now: not freshly mined, not already in a payment
    pub public_spendable: u64,
    pub private: u64,
    /// The part of `private` that can be spent now: not just mined, not already in a payment
    pub private_spendable: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Reserved {
    Utxo(TransactionOutpoint),
    Note([u8; 32]),
}

/// How an app hands back the state it wrote down of this wallet a while ago (see
/// [`Wallet::settled`]). Asked only when the wallet has to step back and has nothing put aside.
pub type ReadSaved = Box<dyn Fn() -> Option<Saved> + Send + Sync>;

/// A state of the wallet as an app writes it down ([`Wallet::settled`]) and hands it back
/// ([`Wallet::go_back_to_saved`]): [`Kept::bytes`] is what goes to the file, [`Wallet::saved`]
/// reads the file back. Held in memory it shares the wallet's counted coins.
pub type Saved = std::sync::Arc<Kept>;

/// Why a wallet stepped back in what it had read of the chain
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A block it had read left the chain
    BlockLeft,
    /// The node does not know the block it had read to, or no longer keeps it
    BlockUnknown,
    /// A block came with less than all that is in it
    HalfABlock,
    /// Its tree was not the chain's
    Tree,
    /// It was saved before the wallet looked for tokens
    Tokens,
    /// A saved key was not the one the phrase gives
    Keys,
    /// It was paid at an address it did not watch yet
    Address,
    /// The app asked for it
    Asked,
}

impl std::fmt::Display for Why {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::BlockLeft => "a block it had read left the chain",
            Self::BlockUnknown => "the node does not have the block it had read to",
            Self::HalfABlock => "a block came with less than all that is in it",
            Self::Tree => "its tree was not the chain's",
            Self::Tokens => "it was saved before the wallet looked for tokens",
            Self::Keys => "a saved key was not the one the phrase gives",
            Self::Address => "it was paid at an address it did not watch yet",
            Self::Asked => "the app asked for it",
        })
    }
}

/// A step back in what a wallet had read of the chain: why, the blue score it had read to, and
/// the one it reads on from. Zero: it reads the chain from its first block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SteppedBack {
    pub why: Why,
    pub from: u64,
    pub to: u64,
}

/// How many steps back a wallet notes for whoever follows it ([`Wallet::stepped_back`])
const STEPS_NOTED: usize = 16;

/// See [`Wallet::reward_addresses`]
pub struct RewardAddresses {
    key: MiningKey,
    network: NetworkType,
}

impl RewardAddresses {
    /// A private address of the wallet that no block has named yet
    pub fn next(&self) -> Address {
        Address::new(self.network.into(), Version::Shielded, &self.key.fresh_address().to_raw_address_bytes())
    }

    /// As many such addresses at once. They tell nobody whose they are and show nobody anything,
    /// unlike the key that makes them: they can be kept where the key must not be.
    pub fn many(&self, count: usize) -> Vec<Address> {
        (0..count).into_par_iter().map(|_| self.next()).collect()
    }
}

pub struct Wallet {
    keys: Keys,
    params: Params,
    scripts: Scripts,
    /// The same addresses as the holdings of a token name their owner
    owners: Owners,
    pub state: State,
    /// Funds used by payments that were sent but are not on the chain yet
    reserved: HashMap<Reserved, Instant>,
    /// How far behind the newest block the wallet reads (see [`Wallet::stay_behind`])
    confirmations: u64,
    /// For a wallet made new that has read nothing yet: the node's newest block when its seed
    /// phrase was made (see [`Wallet::made_new`]), and how often the node failed to say where to begin
    made_at: Option<(kaspa_hashes::Hash, u8)>,
    /// For a wallet made new, for as long as it is open: the block that was newest when its
    /// phrase was made ([`Self::made_new`]), or the one it began at ([`Self::begin_below`]).
    /// Nothing under it is this wallet's, so a wallet that has to go back with nothing put aside
    /// gets past the chain of before once more, in place of reading it from its first block
    began: Option<kaspa_hashes::Hash>,
    /// What the wallet knew a little while ago, to go back to when blocks it read leave the chain
    earlier: Earlier,
    /// Whether the node is asked the lean way (see [`Lean`])
    lean: Lean,
    /// Whether the blocks that hold nothing for the wallet are passed over (see [`Skip`])
    skip: Skip,
    /// What finds the wallet's block rewards in a node's book of them (see [`book`]), and makes
    /// the coins it only counts into notes
    book: Arc<Book>,
    /// From how long a stretch on the wallet reads the rewards after ([`Self::owe_rewards_from`])
    owes_from: u64,
    /// How many notes the wallet keeps before a reward of its own is only counted (see
    /// [`Self::keep_awake_at_most`])
    awake_at_most: Option<usize>,
    /// Whether the notes a state holds past those are turned into counted coins whenever the
    /// wallet takes a state (see [`Self::count_past`])
    turns_past: bool,
    /// The nullifiers of every private payment the wallet has applied since it was asked to
    /// keep them (see [`Self::keep_spends`])
    spends: Option<HashSet<[u8; 32]>>,
    /// What the wallet was told to keep of tokens: payments with a note, and the moves of markets
    /// (`keep_noted`, `keep_steps`). Said here and not in the state alone: a state that takes the
    /// place of the one before (a step back when a block left the chain, a reading anew) does not
    /// carry it, and a keeper that forgot it would never hear of a payout it was asked for.
    keeps: (bool, bool),
    /// Reads back the state the app wrote down a while ago, from deep in the chain: what the
    /// wallet goes back to when it has nothing put aside (see [`Self::go_back_to_saved`])
    saved: Option<ReadSaved>,
    /// Whether what `saved` reads back is of no use any more: the app throws it away
    saved_is_stale: bool,
    /// The last steps back, oldest first (see [`Self::stepped_back`])
    stepped: Vec<SteppedBack>,
    /// The reserves of the token last traded, as the node had them then where the wallet's own
    /// read of the chain is behind it (see [`Self::follow_market`])
    newer: Option<tokens::NewerReserves>,
}

impl Wallet {
    /// Where the wallet sends its own public change
    const CHANGE: KeyPath = KeyPath { change: true, index: 0 };

    pub fn new(phrase: &str, network: NetworkType, state: State) -> Result<Self, Error> {
        Self::open(phrase, network, state, true)
    }

    /// As [`Self::new`], for a wallet that looks for no tokens, as on the main network. For tests
    /// of what a wallet does there: they run on test networks, and every one of those has tokens.
    #[doc(hidden)]
    pub fn new_without_tokens(phrase: &str, network: NetworkType, state: State) -> Result<Self, Error> {
        Self::open(phrase, network, state, false)
    }

    fn open(phrase: &str, network: NetworkType, state: State, tokens: bool) -> Result<Self, Error> {
        let keys = Keys::from_phrase(phrase, network)?;
        // What an earlier session made (see `watch_addresses`)
        for (path, key) in &state.hash_based_keys {
            keys.recall(*path, key);
        }
        // The test network is the one kind that comes in numbered versions
        let network_id = match network {
            NetworkType::Testnet => NetworkId::with_suffix(network, 10),
            _ => NetworkId::new(network),
        };
        let mut params = Params::from(network_id);
        if !tokens {
            params.token_pools_activation = kaspa_consensus_core::config::params::ForkActivation::never();
        }
        let (scripts, owners) = (Scripts::new(), Owners::new());
        let book = Arc::new(keys.book());
        let mut wallet = Self {
            keys,
            params,
            scripts,
            owners,
            state,
            reserved: HashMap::new(),
            confirmations: 0,
            made_at: None,
            began: None,
            earlier: Earlier::default(),
            lean: Lean::default(),
            skip: Skip::default(),
            book,
            owes_from: book::OWES_FROM,
            awake_at_most: None,
            turns_past: false,
            spends: None,
            keeps: (false, false),
            saved: None,
            saved_is_stale: false,
            stepped: Vec::new(),
            newer: None,
        };
        wallet.watch_addresses();
        // What was saved before the wallet looked for tokens, on a network that has them: the
        // chain is read again, once. A wallet that began after the first block cannot (see `tokens_on`).
        if wallet.follows_tokens() && !wallet.state.tokens.followed && wallet.state.cursor.is_some() && !wallet.state.partial {
            if wallet.params.token_pools_activation.is_active(wallet.state.daa_score) {
                wallet.read_anew(Why::Tokens);
            } else {
                // The network has no tokens yet where this wallet has read to, so there was none
                // to miss: it looks for them from here on, and reads nothing twice
                wallet.state.tokens.followed = true;
            }
        }
        Ok(wallet)
    }

    /// Watches every receive address up to the current one and `LOOKAHEAD` further, and the change address.
    ///
    /// The hash-based key of an address takes milliseconds to make, tens of them in a browser,
    /// and a wallet watches more than twenty addresses. So the keys are made on all cores, and
    /// once: they are saved with the wallet's state, and a wallet that opens again finds its funds
    /// by the saved ones. The two addresses it hands out are the exception, the one it shows and
    /// the one its change goes to: their keys are made from the phrase in every session (see
    /// `Keys::public_address`), since coins paid to an address with a wrong key in it are lost.
    fn watch_addresses(&mut self) {
        let handed_out = [KeyPath { change: false, index: self.state.receive_index }, Self::CHANGE];
        let watched: HashSet<KeyPath> = self.scripts.values().copied().collect();
        let receive = (0..=self.state.receive_index.saturating_add(LOOKAHEAD)).map(|index| KeyPath { change: false, index });
        let new: Vec<KeyPath> = receive.chain([Self::CHANGE]).filter(|path| !watched.contains(path)).collect();
        let make = |&path: &KeyPath| drop(self.keys.public_script(Scheme::SlhDsa, path));
        rayon::join(
            || handed_out.par_iter().for_each(|&path| drop(self.keys.public_address(path))),
            || new.par_iter().filter(|&&path| !handed_out.contains(&path)).for_each(make),
        );
        // A saved key that is not the one the phrase gives. Nothing that was saved is believed any
        // more, and the chain is read again, for the addresses as they are.
        let saved = &self.state.hash_based_keys;
        if handed_out.iter().any(|path| saved.get(path).is_some_and(|saved| *saved != self.keys.hash_based_key(*path))) {
            self.state.hash_based_keys.clear();
            self.keys.forget_recalled();
            self.scripts.clear();
            self.owners.clear();
            self.read_anew(Why::Keys);
            return self.watch_addresses();
        }
        for path in new {
            self.state.hash_based_keys.insert(path, self.keys.hash_based_key(path));
            let script = pay_to_script_hash_script(&self.keys.public_script(Scheme::SlhDsa, path));
            // The kinds of address handed out before (see `Keys`)
            let earlier = self.keys.earlier_public_addresses(path);
            for script in std::iter::once(script).chain(earlier.iter().map(pay_to_address_script)) {
                self.owners.insert(token::owner_of(&script), path);
                self.scripts.insert(script, path);
            }
        }
    }

    /// Makes the wallet read the chain this many blocks behind its newest one. On a network with many
    /// miners the newest few blocks of the chain change places all the time, and a wallet that had
    /// read one of them has to read the whole chain again. A second's worth of blocks avoids that.
    /// Zero, the default, suits a chain where blocks only come when asked for. [`Pace`] says how
    /// many blocks suit the chain as it is right now.
    pub fn stay_behind(&mut self, blocks: u64) {
        self.confirmations = blocks;
    }

    pub fn network(&self) -> NetworkType {
        self.keys.network
    }

    /// The first block of this wallet's chain, where a wallet with no history begins to read
    /// (see [`holds_the_chain_from`])
    pub fn first_block(&self) -> kaspa_hashes::Hash {
        self.params.genesis.hash
    }

    /// The current public address to receive at
    pub fn public_address(&self) -> Address {
        self.keys.public_address(KeyPath { change: false, index: self.state.receive_index })
    }

    /// The wallet's public address of a number, whether or not the wallet has moved on to it:
    /// for a program that hands out addresses by number and keeps count itself (see the
    /// `dahba-signer` crate). A wallet app only finds coins up to a few addresses past the last
    /// one that was paid.
    pub fn public_address_at(&self, index: u32) -> Address {
        self.keys.public_address(KeyPath { change: false, index })
    }

    /// The one address the change of every public payment of this wallet goes to
    pub fn change_address(&self) -> Address {
        self.keys.public_address(Self::CHANGE)
    }

    /// The wallet's first public address: the same in every app that holds the phrase, whatever
    /// address each of them has moved on to
    pub fn first_public_address(&self) -> Address {
        self.keys.public_address(KeyPath { change: false, index: 0 })
    }

    /// The current public address as the kinds handed out before: the one with a lattice
    /// signature, and the Schnorr key itself. Funds paid to them still count and are spent.
    pub fn earlier_public_addresses(&self) -> [Address; 2] {
        self.keys.earlier_public_addresses(KeyPath { change: false, index: self.state.receive_index })
    }

    /// Moves on to a fresh public address. Earlier ones keep working. Refused once the current
    /// address is `LOOKAHEAD` past the last one that was paid: a wallet restored from the phrase
    /// would not look further than that.
    pub fn next_public_address(&mut self) -> Result<Address, Error> {
        let last_paid = self.state.paid_receive_index.unwrap_or(0);
        if self.state.receive_index >= last_paid.saturating_add(LOOKAHEAD) {
            return Err(Error::TooManyUnusedAddresses);
        }
        self.state.receive_index = self.state.receive_index.saturating_add(1);
        self.watch_addresses();
        Ok(self.public_address())
    }

    /// The current private address to receive at, as text
    pub fn private_address(&self) -> String {
        dahba_shielded::address::encode_address(self.keys.network, &self.keys.private_address_at(self.state.private_index))
    }

    /// Moves on to a fresh private address. Earlier ones keep working: the wallet finds a payment
    /// to any of them, so unlike public addresses there is no limit to how many are handed out.
    pub fn next_private_address(&mut self) -> String {
        self.state.private_index = self.state.private_index.saturating_add(1);
        self.private_address()
    }

    /// Makes the addresses blocks name to pay this wallet their reward: private addresses of the
    /// wallet which nothing but its key links to it or to one another. A miner names one for an
    /// hour and then the next ([`KeptAddress`]). Keeps working after the wallet is locked.
    pub fn reward_addresses(&self) -> RewardAddresses {
        RewardAddresses { key: self.keys.mining_key(), network: self.keys.network }
    }

    /// The key to give a miner that is not this wallet (the pool bridge), as text. It makes reward
    /// addresses like [`Self::reward_addresses`]. Its holder can see what the wallet receives and
    /// cannot spend anything.
    pub fn mining_key(&self) -> String {
        self.keys.mining_key().encode(self.keys.network)
    }

    /// Whether the chain has an anchor that covers the note, so that spending it can be proven
    fn is_anchored(&self, note: &OwnedNote) -> bool {
        note.position < self.state.tree.anchored()
    }

    /// The private funds that can be spent now: not in a payment, and anchored
    fn spendable_notes(&self) -> impl Iterator<Item = &OwnedNote> {
        self.state.notes.values().filter(|note| self.is_anchored(note) && !self.is_reserved(Reserved::Note(note.nullifier)))
    }

    /// How many separate pieces the spendable private funds are in. Every block reward is a piece.
    pub fn private_pieces(&self) -> usize {
        self.spendable_notes().count()
    }

    fn is_reserved(&self, item: Reserved) -> bool {
        self.reserved.contains_key(&item)
    }

    fn is_mature(&self, utxo: &Utxo) -> bool {
        !utxo.is_coinbase || utxo.daa_score.saturating_add(self.params.coinbase_maturity()) <= self.state.daa_score
    }

    pub fn balance(&self) -> Balance {
        let mut balance = Balance::default();
        for (outpoint, utxo) in &self.state.utxos {
            balance.public = balance.public.saturating_add(utxo.amount);
            if self.is_mature(utxo) && !self.is_reserved(Reserved::Utxo(*outpoint)) {
                balance.public_spendable = balance.public_spendable.saturating_add(utxo.amount);
            }
        }
        for note in self.state.notes.values() {
            balance.private = balance.private.saturating_add(note.value);
        }
        // The mined coins the wallet only counts: its own, and not to be paid from here
        balance.private = balance.private.saturating_add(self.state.dormant.total());
        balance.private_spendable = self.spendable_notes().fold(0, |total, note| total.saturating_add(note.value));
        balance
    }

    /// The furthest of the wallet's receive addresses that these transactions pay, if it is past
    /// the current one
    fn paid_past_current<'a>(&self, transactions: impl Iterator<Item = &'a RpcOptionalTransaction>) -> Option<u32> {
        transactions
            .flat_map(|transaction| transaction.outputs.iter())
            .filter_map(|output| self.scripts.get(output.script_public_key.as_ref()?))
            .filter(|path| !path.change)
            .map(|path| path.index)
            .max()
            .filter(|&index| index > self.state.receive_index)
    }

    /// Moves the current address up to the furthest one these transactions pay, and the watch
    /// with it, until they pay nothing past the current address
    fn move_up_to_what_is_paid<'a>(&mut self, transactions: impl Iterator<Item = &'a RpcOptionalTransaction> + Clone) {
        while let Some(index) = self.paid_past_current(transactions.clone()) {
            self.state.receive_index = index;
            self.watch_addresses();
        }
    }

    /// Forgets everything read from the chain, so that the next sync reads it again
    fn rescan(&mut self) {
        // What was put aside was read the same way, and so was what the app wrote down
        self.earlier.clear();
        self.saved_is_stale = self.saved.is_some();
        // Which addresses were paid is read again with the rest
        self.state = State {
            receive_index: self.state.receive_index,
            private_index: self.state.private_index,
            hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
            // What notes said stays true. Those yet to be fetched the wallet comes by again.
            memos: state::Added(std::mem::take(&mut *self.state.memos).words_alone()),
            ..Default::default()
        };
    }

    /// Tells the state what the wallet keeps of tokens, before anything is read into it: whatever
    /// state it is by now
    fn keep_what_is_kept(&mut self) {
        let (noted, steps) = self.keeps;
        self.state.tokens.keeps_noted = noted;
        self.state.tokens.keeps_steps = steps;
        self.look_for_memos();
    }

    /// Goes back to what the wallet knew a little while ago, and reads on from there: for when
    /// what it knows now holds a block that left the chain, or half of a block. Only where nothing
    /// was put aside does it read the chain from its first block (see [`Earlier`]). The addresses
    /// handed out since then stay handed out.
    fn go_back(&mut self, why: Why) {
        let from = self.state.blue_score;
        match self.earlier.back_from(self.state.cursor).or_else(|| self.saved_before()) {
            Some(earlier) => {
                self.state = State {
                    receive_index: self.state.receive_index,
                    private_index: self.state.private_index,
                    hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
                    // What notes said stays true, and what is yet to be fetched is fetched
                    // where it is still in the chain
                    memos: std::mem::take(&mut self.state.memos),
                    ..earlier
                };
                // One the app wrote down before the wallet kept so many notes holds them all
                self.turn_past();
            }
            None => {
                self.rescan();
                // A wallet made new, whose first block left the chain before anything deeper
                // was put aside: it is left `BEGIN_UNDER` blocks under the block it was made at,
                // a second's worth, and on a network with several miners blocks that deep change
                // places now and then. Nothing of before is this wallet's, so it is taken to where it was made
                // once more, as when it was new: by then that is far under the newest block.
                if let Some(began) = self.began {
                    self.made_at = Some((began, 0));
                }
            }
        }
        self.note_step(why, from);
    }

    /// Forgets everything read from the chain (see `rescan`), and notes why
    fn read_anew(&mut self, why: Why) {
        let from = self.state.blue_score;
        self.rescan();
        self.note_step(why, from);
    }

    /// Notes a step back from `from` to where the wallet stands now, for whoever follows it
    fn note_step(&mut self, why: Why, from: u64) {
        if self.stepped.len() == STEPS_NOTED {
            self.stepped.remove(0);
        }
        self.stepped.push(SteppedBack { why, from, to: self.state.blue_score });
    }

    /// The state the app wrote down a while ago ([`Self::go_back_to_saved`]), for a wallet that
    /// has to go back and has nothing put aside: one that has just opened, or one whose every
    /// state put aside stood on blocks that left the chain. Only a state that stands under where
    /// the wallet is, on another block than the one it cannot go on from, and that was read the
    /// way this wallet reads. Anything else is of no use, and the app is told to throw it away.
    fn saved_before(&mut self) -> Option<State> {
        let read = self.saved.as_ref()?;
        let now = &self.state;
        let fits = |saved: &State| {
            saved.cursor.is_some()
                && saved.cursor != now.cursor
                && saved.blue_score < now.blue_score
                && saved.tree.size() <= now.tree.size()
                && saved.partial == now.partial
                && saved.tokens.followed == now.tokens.followed
        };
        let saved = read().and_then(|saved| saved.state()).filter(fits);
        self.saved_is_stale = saved.is_none();
        saved
    }

    /// Hands the wallet the way to read back a state the app wrote down of it a while ago
    /// ([`Self::settled`]), to go back to when it has nothing put aside. Why: what a wallet puts
    /// aside is in memory, so one that has just opened has nothing, and the first state it puts
    /// aside stands right under the newest block. When a block it had read left the chain then,
    /// it read the whole chain again, which is minutes for a wallet that mines. `read` is asked each time anew, so it gives
    /// whatever the app has written down by then.
    pub fn go_back_to_saved(&mut self, read: ReadSaved) {
        self.saved = Some(read);
        self.saved_is_stale = false;
    }

    /// A state of this wallet from at least `under` blocks under where it has read to, as the
    /// bytes a wallet saves, and the blue score it stands at: deep enough to stay in the chain
    /// when the newest blocks change places. For the app to write down beside what it saves,
    /// and to hand back through [`Self::go_back_to_saved`] the next time the wallet opens.
    /// `None` until the wallet has read on that far from a state it put aside.
    pub fn settled(&self, under: u64) -> Option<(u64, Saved)> {
        self.earlier.settled(self.state.blue_score.saturating_sub(under)).map(|(blue_score, kept)| (blue_score, kept.clone()))
    }

    /// What an app wrote down of this wallet ([`Self::settled`]), read back from its bytes, to
    /// hand to [`Self::go_back_to_saved`]. `None` for bytes that are no state.
    pub fn saved(&self, written: &[u8]) -> Option<Saved> {
        Kept::read(written, &self.state).map(std::sync::Arc::new)
    }

    /// Whether what the app wrote down ([`Self::settled`]) is of no use any more: the wallet has
    /// read the chain anew, or has taken over another wallet's reading, or found it unfit. The
    /// app throws it away and says so ([`Self::forget_saved`]), and writes down the next one
    /// when there is one.
    pub fn saved_is_stale(&self) -> bool {
        self.saved_is_stale
    }

    /// Says that the app has thrown away what it wrote down (see [`Self::saved_is_stale`])
    pub fn forget_saved(&mut self) {
        self.saved_is_stale = false;
    }

    /// The steps back since this was last asked, oldest first: for the app's log
    pub fn stepped_back(&mut self) -> Vec<SteppedBack> {
        std::mem::take(&mut self.stepped)
    }

    /// Says that the wallet's seed phrase was made just now, when `newest` was the node's newest
    /// block. Nothing on the chain up to then can be this wallet's, so it does not read it (see
    /// [`Self::begin_where_made`]). Only ever for a phrase the app made itself and has shown to
    /// nobody before: a wallet restored from a phrase reads everything, or it would miss its funds.
    pub fn made_new(&mut self, newest: kaspa_hashes::Hash) {
        if self.state.cursor.is_none() {
            self.made_at = Some((newest, 0));
            self.began = Some(newest);
        }
    }

    /// Says that this wallet's phrase was made by this app, in an earlier run of it, when `block`
    /// was the node's newest ([`Self::made_new`] was said then, and the app wrote the block down).
    /// Nothing under it is this wallet's, so one that has to go back with nothing put aside gets
    /// past the chain of before once more. Without this it read the chain from its first block,
    /// and on a network where blocks are mined that is hours: what a wallet knows of where it was
    /// made was gone with the page that made it.
    pub fn was_made_at(&mut self, block: kaspa_hashes::Hash) {
        self.began = Some(block);
        if self.state.cursor.is_none() {
            self.made_at = Some((block, 0));
        }
    }

    /// Whether [`Self::begin_where_made`] is still to be done, before the wallet asks what to read.
    /// Not on a network with tokens: a wallet follows the pool of a token from the pool's first
    /// block, which it knows for the first by having read every block before (see `tokens`).
    pub fn begins_where_made(&self) -> bool {
        self.made_at.is_some() && self.state.cursor.is_none() && !self.follows_tokens()
    }

    /// The block a wallet made new is to begin under ([`Self::made_new`]), for as long as it has
    /// not begun: an app whose own node is still fetching the chain waits until the node has it
    pub fn made_at(&self) -> Option<kaspa_hashes::Hash> {
        self.made_at.filter(|_| self.begins_where_made()).map(|(newest, _)| newest)
    }

    /// Gives up beginning where the wallet was made: it reads from the first block like any other
    pub fn read_everything(&mut self) {
        self.made_at = None;
    }

    /// [`Self::begin_where_made`] for a node that may not be able to say yet (one that is still
    /// fetching the chain): a try that fails is not counted, and is made again later
    pub async fn try_begin_where_made(&mut self, rpc: &impl RpcApi) -> Result<(), Error> {
        let Some((newest, _)) = self.made_at.filter(|_| self.begins_where_made()) else { return Ok(()) };
        self.begin_below(rpc, newest).await?;
        self.made_at = None;
        Ok(())
    }

    /// Begins a wallet made new where the chain was when its phrase was made, in place of the
    /// first block. Where the node cannot say where that is, the wallet asks again the next time,
    /// and after `BEGIN_TRIES` times reads from the first block like any other.
    pub async fn begin_where_made(&mut self, rpc: &impl RpcApi) -> Result<(), Error> {
        let Some((newest, tries)) = self.made_at.filter(|_| self.begins_where_made()) else { return Ok(()) };
        match self.begin_below(rpc, newest).await {
            Ok(_) => self.made_at = None,
            Err(err) => {
                self.made_at = Some((newest, tries.saturating_add(1))).filter(|(_, tries)| *tries < BEGIN_TRIES);
                return Err(err);
            }
        }
        Ok(())
    }

    /// Begins a wallet with no history at a block of the chain a little under `block`, with the
    /// note commitment tree as it was there, like [`Self::start_late`] does at the node's oldest
    /// block. From there on it follows the tree like a wallet that read every block, and can spend
    /// whatever it receives. It sees nothing of before, which is right for a wallet whose phrase
    /// did not exist then, and for no other. Returns false, with nothing changed, where the chain
    /// is too short to begin anywhere but at its first block.
    ///
    /// Why under `block`: the newest blocks change places all the time, and a tree taken from the
    /// node cannot be taken back below its first block. Had that one left the chain, the wallet
    /// would read the whole chain after all (see `sync_apply`). So it goes down `BEGIN_UNDER`
    /// blocks, and on to the first that is in the chain.
    pub async fn begin_below(&mut self, rpc: &impl RpcApi, mut block: kaspa_hashes::Hash) -> Result<bool, Error> {
        for under in 0..BEGIN_UNDER_AT_MOST {
            if block == self.params.genesis.hash {
                return Ok(false);
            }
            let data = rpc.get_block(block, false).await?.verbose_data.ok_or(Error::IncompleteNodeAnswer)?;
            if under >= BEGIN_UNDER && data.is_chain_block {
                let pool = rpc.get_shielded_frontier(Some(block)).await?;
                let tree = NoteTree::from_frontier(&pool.frontier).ok_or(Error::IncompleteNodeAnswer)?;
                self.state = State {
                    cursor: Some(pool.block_hash),
                    daa_score: pool.daa_score,
                    blue_score: pool.blue_score,
                    tree,
                    receive_index: self.state.receive_index,
                    private_index: self.state.private_index,
                    hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
                    ..Default::default()
                };
                self.began = Some(pool.block_hash);
                return Ok(true);
            }
            block = data.selected_parent_hash;
        }
        Err(Error::IncompleteNodeAnswer)
    }

    /// Starts a wallet with no history on a node that has dropped the first blocks: at the node's
    /// oldest block, with the note commitment tree as it was there. The wallet then follows the
    /// tree like one that read every block, and can spend any private funds it receives from there
    /// on. Its public funds of before come from the node's index. Private funds paid before that
    /// block stay unseen (`State::partial`); a node that has the chain from the first block shows them.
    async fn start_late(&mut self, rpc: &impl RpcApi) -> Result<(), Error> {
        let oldest = rpc.get_block_dag_info().await?.pruning_point_hash;
        let pool = rpc.get_shielded_frontier(Some(oldest)).await?;
        let tree = NoteTree::from_frontier(&pool.frontier).ok_or(Error::IncompleteNodeAnswer)?;
        self.state = State {
            cursor: Some(pool.block_hash),
            daa_score: pool.daa_score,
            blue_score: pool.blue_score,
            tree,
            partial: true,
            receive_index: self.state.receive_index,
            private_index: self.state.private_index,
            hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
            ..Default::default()
        };
        self.read_public_funds(rpc).await
    }

    /// Reads the wallet's unspent public funds from the node's index of them, as they are now.
    /// The blocks read after this bring nothing twice: an output is kept by where it was made. A
    /// node without the index (`--utxoindex`) leaves funds of before the wallet's first block unseen.
    ///
    /// The index is as of the node's newest block and the wallet reads on from an older one. For
    /// a wallet that stays behind, an output that was made and spent within the blocks it has not
    /// read yet shows from the block that made it until the block that spent it is read too: a
    /// few seconds, once, when such a wallet starts.
    async fn read_public_funds(&mut self, rpc: &impl RpcApi) -> Result<(), Error> {
        loop {
            let prefix = self.keys.network.into();
            let addresses = self.scripts.keys().filter_map(|script| extract_script_pub_key_address(script, prefix).ok()).collect();
            let entries = match rpc.get_utxos_by_addresses(addresses).await {
                Ok(entries) => entries,
                Err(RpcError::NoUtxoIndex) => return Ok(()),
                Err(err) if err.to_string().contains("--utxoindex") => return Ok(()),
                Err(err) => return Err(err.into()),
            };
            for entry in entries {
                let script_public_key = entry.utxo_entry.script_public_key;
                let Some(&path) = self.scripts.get(&script_public_key) else { continue };
                let outpoint = TransactionOutpoint::new(entry.outpoint.transaction_id, entry.outpoint.index);
                let (amount, daa_score, is_coinbase) =
                    (entry.utxo_entry.amount, entry.utxo_entry.block_daa_score, entry.utxo_entry.is_coinbase);
                self.state.utxos.insert(outpoint, Utxo { amount, script_public_key, daa_score, is_coinbase, path });
                if !path.change {
                    self.state.paid_receive_index = self.state.paid_receive_index.max(Some(path.index));
                }
            }
            // Funds at an address past the current one: the wallet had handed out more addresses
            // before it was restored. Move up to it and look further ahead.
            match self.state.paid_receive_index.filter(|&index| index > self.state.receive_index) {
                Some(index) => {
                    self.state.receive_index = index;
                    self.watch_addresses();
                }
                None => return Ok(()),
            }
        }
    }

    /// Catches up with the node's chain. Returns whether anything changed.
    pub async fn sync(&mut self, rpc: &impl RpcApi) -> Result<bool, Error> {
        let mut changed = false;
        loop {
            let (read, more) = self.sync_step(rpc).await?;
            changed |= read;
            if !more {
                break;
            }
        }
        // The rewards of a long stretch it took at once: all of them, before it says it has caught up
        while let Some(question) = self.fill_question() {
            let answer = Self::fill_ask(rpc, &question).await;
            if answer.is_nothing() {
                break;
            }
            changed |= self.fill_apply(answer);
        }
        Ok(changed)
    }

    /// One step of catching up: one question to the node, and what it answered applied. Returns
    /// whether anything changed, and whether there is more to read. [`Self::sync`] is this until
    /// there is no more; a wallet far from the node takes the steps one by one, to show how far
    /// it is in between.
    pub async fn sync_step(&mut self, rpc: &impl RpcApi) -> Result<(bool, bool), Error> {
        if self.begins_where_made() {
            self.begin_where_made(rpc).await?;
            return Ok((true, true));
        }
        let question = self.sync_question();
        let answer = Self::sync_ask(rpc, &question).await;
        self.sync_apply(rpc, answer).await
    }

    /// What the next step of catching up asks the node. The three parts of a step are apart so
    /// that the wallet can be let go while the node answers ([`Self::sync_ask`] needs no wallet):
    /// in a browser the screens ask the same wallet for the balances, and a node can take long.
    pub fn sync_question(&self) -> SyncQuestion {
        // A wallet with no history starts at the first block
        let start = self.state.cursor.unwrap_or(self.params.genesis.hash);
        let behind = Some(self.confirmations).filter(|blocks| *blocks > 0);
        // Passing over what holds nothing for this wallet: not before a wallet made new has begun
        // where the chain was. One made new on a network with tokens passes over the chain of
        // before it was made instead, and that question says up to where.
        let up_to = self.made_at.filter(|_| self.passes_to_where_made()).map(|(newest, _)| newest);
        let skip = up_to.is_some() || (self.skip.allowed && self.skip.due && self.made_at.is_none());
        // The rewards of what is passed over, from the node's book: not for a wallet made new
        // that gets past the chain of before it was made, where none can be its own
        let book = (skip && self.skip.book && up_to.is_none()).then(|| self.book.clone());
        // A long stretch is taken at once and its rewards read after, where the wallet owes
        // itself none yet, or only those of the stretch that ends here and none of them read
        let owes = match self.state.owed.as_ref() {
            Some(owed) => owed.read_from.is_none() && Some(owed.high) == self.state.cursor,
            None => true,
        };
        let owes = owes.then_some((self.state.blue_score, self.owes_from));
        SyncQuestion { cursor: self.state.cursor, start, behind, lean: self.lean.asks(), skip, up_to, book, owes }
    }

    /// Whether this wallet, made new on a network with tokens, still has the chain of before it
    /// was made to get past. It cannot begin where it was made ([`Self::begins_where_made`]): it
    /// follows every token's market from the market's first block. Nothing in those blocks can be
    /// its own, a block reward least of all, so it passes over the ones that hold rewards and
    /// nothing else, whatever the app said of rewards ([`Self::pass_over_rewards`]), and is left
    /// under the block it was made at. From there it reads block by block. A node that cannot
    /// answer that way is read block by block from the first.
    pub fn passes_to_where_made(&self) -> bool {
        self.made_at.is_some() && self.follows_tokens()
    }

    /// Says whether a block reward can be this wallet's. Where none can (`true`: its mining key
    /// was never given out, and what it has read of the chain paid it none), the wallet does not
    /// read the blocks that hold rewards and nothing else, which is nearly all of them: it asks
    /// its node for the others and for what takes its tree past the rest (`wallet_skip`). A
    /// wallet that passes over a reward of its own does not find it until it reads the chain
    /// again from its first block, so: only ever where the app knows.
    pub fn pass_over_rewards(&mut self, yes: bool) {
        self.skip = Skip { allowed: yes, due: yes, passed: self.skip.passed, refused: 0, book: false };
    }

    /// Has the wallet pass over the blocks that hold rewards and nothing else all the same
    /// where a reward may be its own (`true`): it takes the rewards of those blocks from the
    /// node's book of them (`kaspa_consensus_core::wallet_book`), each address held against its
    /// key, and counts the ones that are its own. What it knows is then all the chain holds for
    /// its phrase, as when it reads every block. A node that has no book is read block by block.
    pub fn read_rewards_from_book(&mut self, yes: bool) {
        self.skip = Skip { allowed: yes, due: yes, passed: self.skip.passed, refused: 0, book: yes };
    }

    /// Whether the wallet takes its rewards from a node's book ([`Self::read_rewards_from_book`])
    pub fn reads_rewards_from_book(&self) -> bool {
        self.skip.book
    }

    /// Whether a node that says this revision of its API has a book of block rewards
    pub fn node_has_book(revision: (u16, u16)) -> bool {
        revision >= book::BOOK_SINCE
    }

    /// From how long a stretch on (in blocks, by blue score) the wallet takes what it passes
    /// over at once and reads the stretch's rewards from the book after, the newest first
    /// ([`Self::fill_question`]). A shorter one it takes with its rewards.
    pub fn owe_rewards_from(&mut self, blocks: u64) {
        self.owes_from = blocks;
    }

    /// Whether a node that says this revision of its API answers a wallet that passes over
    pub fn node_can_pass_over(revision: (u16, u16)) -> bool {
        revision >= SKIP_SINCE
    }

    /// Whether this node answers a wallet that passes over (`get_wallet_skip`)
    pub async fn node_passes_over(rpc: &impl RpcApi) -> bool {
        rpc.get_server_info().await.is_ok_and(|node| (node.rpc_api_version, node.rpc_api_revision) >= SKIP_SINCE)
    }

    /// A second wallet of the same phrase, which holds `state`. For the wallet that reads every
    /// block while this one passes over block rewards: an app cannot know that no reward is this
    /// phrase's (it may mine in another app), so it shows the payments at once from the wallet
    /// that passes over, and has a second one look at every reward behind it (see
    /// [`Self::take_from`]). Both watch the addresses either has handed out.
    pub fn beside(&self, mut state: State) -> Wallet {
        state.receive_index = state.receive_index.max(self.state.receive_index);
        state.private_index = state.private_index.max(self.state.private_index);
        for (path, key) in &self.state.hash_based_keys {
            state.hash_based_keys.entry(*path).or_insert_with(|| key.clone());
        }
        let mut wallet = Wallet {
            keys: self.keys.again(),
            params: self.params.clone(),
            scripts: self.scripts.clone(),
            owners: self.owners.clone(),
            state,
            reserved: HashMap::new(),
            confirmations: self.confirmations,
            made_at: None,
            began: None,
            earlier: Earlier::default(),
            lean: Lean::default(),
            skip: Skip::default(),
            book: Arc::new(self.keys.book()),
            owes_from: self.owes_from,
            awake_at_most: self.awake_at_most,
            turns_past: self.turns_past,
            spends: None,
            keeps: (false, false),
            saved: None,
            saved_is_stale: false,
            stepped: Vec::new(),
            newer: None,
        };
        wallet.watch_addresses();
        wallet.turn_past();
        wallet
    }

    /// Watches the addresses another wallet of the same phrase has handed out since, and reads
    /// as far behind the newest block as it does
    pub fn keep_up_with(&mut self, other: &Wallet) {
        self.confirmations = other.confirmations;
        self.state.private_index = self.state.private_index.max(other.state.private_index);
        if other.state.receive_index > self.state.receive_index {
            self.state.receive_index = other.state.receive_index;
            self.watch_addresses();
        }
    }

    /// Takes over what a second wallet of the same phrase has read of the chain (see
    /// [`Self::beside`]): all of it, block rewards too. What this wallet has sent and is not on
    /// the chain yet stays put aside, and the addresses it has handed out stay handed out.
    pub fn take_from(&mut self, other: Wallet) {
        let Wallet { mut state, earlier, lean, .. } = other;
        let mut keys = std::mem::take(&mut self.state.hash_based_keys);
        keys.extend(state.hash_based_keys.iter().map(|(path, key)| (*path, key.clone())));
        let mut memos = std::mem::take(&mut self.state.memos);
        memos.add(std::mem::take(&mut *state.memos));
        self.state = State {
            receive_index: state.receive_index.max(self.state.receive_index),
            private_index: state.private_index.max(self.state.private_index),
            hash_based_keys: keys,
            memos,
            ..state
        };
        // What it put aside to go back to, and what it knows of its node, are of this state.
        // What the app wrote down is of the one before.
        self.earlier = earlier;
        self.saved_is_stale = self.saved.is_some();
        self.lean = lean;
        self.skip = Skip { passed: self.skip.passed, ..Skip::default() };
        self.watch_addresses();
        self.turn_past();
    }

    /// How many leaves of the tree this wallet passed over since it was opened: block rewards of
    /// others, which it would have read one by one
    pub fn passed_over(&self) -> u64 {
        self.skip.passed
    }

    /// Whether the wallet passes over the blocks that hold rewards and nothing else
    pub fn passes_over_rewards(&self) -> bool {
        self.skip.allowed
    }

    /// Whether the history the wallet holds has a block reward in it
    pub fn mined(&self) -> bool {
        self.state.activity.iter().any(|activity| activity.is_coinbase)
    }

    /// Has the wallet read the chain again from its first block. The addresses it handed out
    /// stay handed out, and what it sent and is not on the chain yet stays put aside.
    pub fn read_again(&mut self) {
        self.read_anew(Why::Asked);
        self.lean.owe();
        self.skip = Skip { allowed: self.skip.allowed, due: self.skip.allowed, passed: self.skip.passed, refused: 0, book: self.skip.book };
    }

    /// Has the wallet keep at most this many notes before a reward of its own is only counted
    /// (see `state::Dormant`): what an app sets whose engine cannot hold a note for every block
    /// a miner found. The notes it has stay notes. `None`, as a wallet starts: every reward is
    /// a note.
    pub fn keep_awake_at_most(&mut self, most: Option<usize>) {
        self.awake_at_most = most;
    }

    /// [`Self::keep_awake_at_most`] for a wallet that may hold more notes than that already,
    /// because it kept a note for every reward before: the notes past the most that are worth
    /// the most are turned into counted coins, now and whenever the wallet goes back to a state
    /// of before or takes one over. What it holds stays the same to the coin; what it can pay
    /// with is the notes that stay. `None` keeps every reward as a note again and turns nothing
    /// back: a counted coin becomes a note when the chain is read again ([`Self::read_again`]).
    /// Returns how many notes were turned now.
    pub fn count_past(&mut self, most: Option<usize>) -> usize {
        self.awake_at_most = most;
        self.turns_past = most.is_some();
        self.turn_past()
    }

    /// Turns the notes past the ones the wallet keeps into counted coins, where it was told to
    /// ([`Self::count_past`]). A note a payment on its way spends stays a note.
    fn turn_past(&mut self) -> usize {
        let Some(most) = self.awake_at_most.filter(|_| self.turns_past) else { return 0 };
        let reserved = &self.reserved;
        self.state.count_past(most, |nullifier| reserved.contains_key(&Reserved::Note(*nullifier)))
    }

    /// How many mined coins the wallet only counts
    pub fn counted_only(&self) -> usize {
        self.state.dormant.len()
    }

    /// Has the wallet keep the nullifier of every private payment it applies from here on
    /// (`Some`, with the ones it kept before), or stop keeping them (`None`). They are what
    /// tells a second wallet of the phrase, which reads every block behind this one (see
    /// [`Self::beside`]), that a coin it has just found was spent further up the chain: this
    /// wallet has read those blocks already, without knowing the coin. See [`Self::found_beside`].
    pub fn keep_spends(&mut self, kept: Option<HashSet<[u8; 32]>>) {
        self.spends = kept;
    }

    /// The nullifiers kept (see [`Self::keep_spends`])
    pub fn spends(&self) -> Option<&HashSet<[u8; 32]>> {
        self.spends.as_ref()
    }

    /// What `other`, a second wallet of this phrase that reads every block behind this one,
    /// has found so far that this wallet does not hold and that nothing on the chain has spent
    /// since: what this wallet's private balance is short of for now. `None` where this wallet
    /// has not kept the spends ([`Self::keep_spends`]), which is what makes it exact.
    ///
    /// Exact once this wallet has read up to the newest block: every payment above where
    /// `other` has read to is then one this wallet has applied, with its nullifiers kept; what
    /// was spent below that, `other` has taken out itself. It never says more than the chain
    /// holds for the phrase, and it only grows as `other` reads on, but for what is spent
    /// meanwhile.
    pub fn found_beside(&self, other: &Wallet) -> Option<u64> {
        let spends = self.spends.as_ref()?;
        let theirs = &other.state;
        let found = theirs.notes.values().fold(theirs.dormant.total(), |total, note| total.saturating_add(note.value));
        let worth = |nullifier: &[u8; 32]| theirs.notes.get(nullifier).map(|note| note.value).or_else(|| theirs.dormant.value_of(nullifier));
        // What is spent further up, and what this wallet holds itself. No coin is in both: this
        // wallet takes out what it sees spent.
        let known = spends.iter().chain(self.state.notes.keys()).chain(self.state.dormant.nullifiers());
        let not_new = known.filter_map(worth).fold(0u64, |total, value| total.saturating_add(value));
        Some(found.saturating_sub(not_new))
    }

    /// Whether an answer to this question still fits: the wallet has read no further and has not
    /// started over since it was asked
    pub fn asks(&self, question: &SyncQuestion) -> bool {
        self.state.cursor == question.cursor
    }

    /// Whether the wallet asks its node the lean way (see [`Lean`])
    pub fn asks_lean(&self) -> bool {
        !matches!(self.lean, Lean::Off { .. })
    }

    /// Has the wallet ask the general way alone, as it does of a node from before the lean way
    pub fn ask_the_general_way(&mut self) {
        self.lean = Lean::Off { again: None };
    }

    /// Asks the node a step's question: the lean way where the node knows it, which is a third of
    /// the bytes and spares the wallet most of its work (see `kaspa_consensus_core::wallet_chain`),
    /// else the general way, which every node knows.
    ///
    /// Which of the two a node knows it says itself (`get_server_info`), and a wallet that does
    /// not know yet asks that first: a node from before the lean way does not answer a call it
    /// does not know, it hangs up.
    pub async fn sync_ask(rpc: &impl RpcApi, question: &SyncQuestion) -> SyncAnswer {
        if question.skip {
            // A node of before the call hangs up at it: asked only where the node says it knows it.
            // A wallet made new is left under the block it was made at: that far below the newest.
            // Both asked at once, as every question is a trip to the node and back.
            let (node, behind) = futures::join!(rpc.get_server_info(), Self::behind_of(rpc, question.up_to, question.behind));
            let revision = node.ok().map(|node| (node.rpc_api_version, node.rpc_api_revision));
            if let Some(book) = &question.book {
                // A node of before the book is read block by block
                let (true, Some(behind)) = (revision.is_some_and(|revision| revision >= book::BOOK_SINCE), behind) else {
                    return SyncAnswer::Skip(None);
                };
                let start = question.start;
                // The answer that passes over is asked for once for the stretch, and kept while
                // the stretch's rewards are found: a little of that with every question
                let owes = question.owes;
                let step = book
                    .work(rpc, start, async || {
                        let answer = rpc.get_wallet_skip_short(start, behind).await.ok()?;
                        let skip = (!answer.removed).then(|| wallet_skip::decode_short(&answer.skip)).flatten();
                        // Where the answer leaves the wallet, and how far that is: an answer
                        // the node cut short is of a long stretch
                        let to = skip.as_ref().and_then(|skip| match &skip.end {
                            Some(end) => Some((end.hash, Some(end.blue_score))),
                            None => skip.steps.last().map(|step| (step.block.hash, None)),
                        });
                        let owing = match (owes, to) {
                            (Some((from, least)), Some((_, to))) => to.is_none_or(|to| to.saturating_sub(from) >= least),
                            _ => false,
                        };
                        Some((answer, to.map(|(hash, _)| hash), owing))
                    })
                    .await;
                return match step {
                    book::Step::More => SyncAnswer::Reading,
                    book::Step::Done(answer, found) => SyncAnswer::SkipWithRewards(answer, found),
                    book::Step::Owing(answer) => SyncAnswer::SkipOwing(answer),
                    book::Step::Failed | book::Step::Gone => SyncAnswer::Skip(None),
                };
            }
            let knows = revision.is_some_and(|revision| revision >= SKIP_SINCE);
            let answer = match (knows, behind) {
                (true, Some(behind)) => rpc.get_wallet_skip_short(question.start, behind).await.ok(),
                _ => None,
            };
            return SyncAnswer::Skip(answer);
        }
        let (lean, mut found) = match question.lean {
            Some(lean) => (lean, None),
            None => match rpc.get_server_info().await {
                Ok(node) => {
                    let knows = (node.rpc_api_version, node.rpc_api_revision) >= LEAN_SINCE;
                    (knows, Some(knows))
                }
                // Not told: the general way this once, and asked again at the next step
                Err(_) => (false, None),
            },
        };
        if lean {
            match rpc.get_wallet_chain(question.start, question.behind).await {
                Ok(lean) => return SyncAnswer::Lean(Ok(lean)),
                // The same news either way of asking
                Err(err) if block_is_gone(&err) => return SyncAnswer::Lean(Err(err)),
                // Whatever else went wrong, the general way is asked: if that works, it was the lean way
                Err(_) => found = None,
            }
        }
        let general = rpc.get_virtual_chain_from_block_v2(question.start, Some(RpcDataVerbosityLevel::Full), question.behind).await;
        if lean && general.is_ok() {
            found = Some(false);
        }
        SyncAnswer::General { found, answer: general }
    }

    /// How far below the node's newest block a wallet has to be left: `behind`, and for a wallet
    /// made new no less than takes it under `made`, the block that was newest when its phrase was
    /// made. `None` where the node cannot say where that block stands.
    async fn behind_of(rpc: &impl RpcApi, made: Option<kaspa_hashes::Hash>, behind: Option<u64>) -> Option<Option<u64>> {
        let Some(made) = made else { return Some(behind) };
        // Calls every node knows
        let (made, newest) = futures::join!(rpc.get_block(made, false), rpc.get_sink_blue_score());
        let (made, newest) = (made.ok()?.header.blue_score, newest.ok()?);
        let under = newest.saturating_sub(made).saturating_add(u64::from(BEGIN_UNDER));
        Some(Some(under.max(behind.unwrap_or(0))))
    }

    /// Applies the node's answer to the question this wallet asked last ([`Self::asks`] tells
    /// whether it still is that wallet). Returns what [`Self::sync_step`] returns.
    pub async fn sync_apply(&mut self, rpc: &impl RpcApi, answer: SyncAnswer) -> Result<(bool, bool), Error> {
        self.keep_what_is_kept();
        // A wallet with no history starts at the first block, and from there on looks for tokens
        // where the network has them
        if self.state.cursor.is_none() {
            self.state.tokens.followed = self.follows_tokens();
        }
        let (removed, read) = match answer {
            SyncAnswer::Skip(answer) => return Ok(self.pass_over(answer, None, false)),
            SyncAnswer::SkipWithRewards(answer, found) => return Ok(self.pass_over(Some(answer), Some(found), false)),
            SyncAnswer::SkipOwing(answer) => return Ok(self.pass_over(Some(answer), Some(Vec::new()), true)),
            // The book of rewards is being read: nothing new yet, and more to come
            SyncAnswer::Reading => return Ok((false, true)),
            SyncAnswer::Lean(Ok(GetWalletChainResponse { removed, blocks, .. })) => match lean::stretch(&blocks) {
                Some(stretch) => {
                    self.lean.answered();
                    (removed, Read::Lean(stretch))
                }
                // Not what a node sends: the general way from here on
                None => {
                    self.lean = Lean::Off { again: None };
                    return Ok((false, true));
                }
            },
            SyncAnswer::Lean(Err(err)) => (false, Read::Failed(err)),
            SyncAnswer::General { found, answer } => {
                // The node does not know the lean way. It may be another one later (a server is
                // brought up to date while a wallet stays open): asked again after a while.
                if found == Some(false) && self.lean.asks() != Some(false) {
                    self.lean = Lean::Off { again: Some(Instant::now()) };
                }
                match answer {
                    Ok(GetVirtualChainFromBlockV2Response {
                        removed_chain_block_hashes, chain_block_accepted_transactions, ..
                    }) => (!removed_chain_block_hashes.is_empty(), Read::General(chain_block_accepted_transactions)),
                    Err(err) => (false, Read::Failed(err)),
                }
            }
        };
        let (blocks, leaves) = match read {
            Read::Lean(lean::Stretch { blocks, leaves }) => (Arc::new(blocks), Some(leaves)),
            Read::General(blocks) => (blocks, None),
            Read::Failed(err) if block_is_gone(&err) => {
                match self.state.cursor {
                    // A block of the newest few that this node never had, or no longer has. What
                    // was put aside is deeper in the chain, and any node knows that.
                    Some(_) => self.go_back(Why::BlockUnknown),
                    // ...or, where the node no longer has that one, at the oldest block it has
                    None => self.start_late(rpc).await?,
                }
                return Ok((true, true));
            }
            // Anything else passes (the node is still catching up, the connection dropped), and
            // what the wallet has read stays good
            Read::Failed(err) => return Err(err.into()),
        };
        // The chain moved off blocks the wallet already applied
        if removed {
            self.go_back(Why::BlockLeft);
            return Ok((true, true));
        }
        if blocks.is_empty() {
            let now = Instant::now();
            self.reserved.retain(|_, since| now.duration_since(*since) < PENDING_TIMEOUT);
            return Ok((false, false));
        }
        let before = self.state.cursor;
        let blocks = blocks.as_slice();
        // A payment to an address past the current one: this wallet was restored from its phrase
        // and had handed out more addresses before. It is looked for before the stretch is applied,
        // and the watch moved up to it and further ahead, until the stretch pays nothing past the
        // current address. So nothing that was read has to be read again: an address can only have
        // been handed out within `LOOKAHEAD` of one that was paid before, which is what was watched
        // all along, and what this stretch pays is found whatever its order.
        self.move_up_to_what_is_paid(blocks.iter().flat_map(|block| block.accepted_transactions.iter()));
        let transactions = || blocks.iter().flat_map(|block| block.accepted_transactions.iter());
        let rewards = match &leaves {
            None => Rewards::of(transactions(), &self.keys),
            Some(leaves) => match Rewards::of_given(transactions(), &self.keys, leaves) {
                Some(rewards) => rewards,
                // The node gave a leaf for a reward of this wallet that is not the reward's. Nothing
                // of this stretch was applied: it is asked for again, the general way.
                None => {
                    self.lean = Lean::Off { again: None };
                    return Ok((false, true));
                }
            },
        };
        let rewards = self.told(rewards.with_tree(&self.state.tree, transactions()));
        let owners = self.state.tokens.followed.then_some(&self.owners);
        for block in blocks.iter() {
            let (header, transactions) = (&block.chain_block_header, &block.accepted_transactions);
            if !self.state.apply_block(header, transactions, &self.keys, &self.scripts, owners, &rewards) {
                self.go_back(Why::HalfABlock);
                return Err(Error::IncompleteNodeAnswer);
            }
        }
        if self.state.cursor == before {
            return Err(Error::IncompleteNodeAnswer);
        }
        self.keep_spent(&rewards);
        // Paid past the current address after all: a holding of a token names its owner in a way
        // the look ahead of this stretch does not read. Move up to it, watch further ahead, and read
        // again, since the blocks read so far were not searched for the addresses now watched.
        if let Some(index) = self.state.paid_receive_index.filter(|&index| index > self.state.receive_index) {
            self.state.receive_index = index;
            self.watch_addresses();
            self.read_anew(Why::Address);
        }
        // What was read with the node's leaves is held against the chain before it is built on
        if leaves.is_some() {
            self.lean.read(blocks.len());
            // Still far behind after a long stretch: the rest may be passed over
            if blocks.len() >= Lean::LONG {
                self.skip.due = self.skip.allowed;
                self.skip.refused = 0;
            }
            if self.lean.check_is_due() && !self.tree_is_the_chains(rpc).await {
                // The node's leaves, or what it gave to pass over them, made a tree that is not the
                // chain's. No funds are at stake, a payment proven against it would simply be
                // turned down; the wallet reads again, every leaf its own work.
                self.lean = Lean::Off { again: None };
                self.skip = Skip::default();
                self.read_anew(Why::Tree);
                return Ok((true, true));
            }
        }
        self.earlier.keep(&self.state);
        Ok((true, true))
    }

    /// Takes the node's answer to the question that passes over the blocks which hold nothing for
    /// this wallet (`kaspa_consensus_core::wallet_skip`). Returns what [`Self::sync_step`] returns.
    ///
    /// The blocks it names are applied as any block is, and between them the tree is moved on
    /// with what the node gave. Their payments come in the short form and are held against the
    /// wallet's keys all at once, on all cores; and of a block that holds no note of the wallet's
    /// no leaf is added: the tree is moved past it too. All of it or none: an answer that does
    /// not hold together leaves the wallet as it was, to read on block by block. What the wallet
    /// ends with is held against the chain's tree once it has read the last stretch
    /// (`tree_is_the_chains`).
    ///
    /// `found`: for a wallet that takes its rewards from the node's book
    /// ([`Self::read_rewards_from_book`]), the rewards of the blocks the answer passes over that
    /// are its own. They are counted before the answer's blocks are applied: one that a payment
    /// of the stretch spends leaves with that payment.
    ///
    /// `owing`: the stretch is a long one, taken without its rewards, which the wallet owes
    /// itself from here on (`state::Owed`) and reads from the book after.
    fn pass_over(&mut self, answer: Option<GetWalletSkipResponse>, found: Option<Vec<Found>>, owing: bool) -> (bool, bool) {
        // Asked once; again only after another long stretch read block by block
        self.skip.due = false;
        // Without the rewards of what it passes over, such a wallet passes over nothing
        let answer = answer.filter(|_| !self.skip.book || found.is_some() || self.passes_to_where_made());
        // A node that does not know the question, or could not answer now: its tree is a moment
        // behind the chain (it was just started), or another wallet's question has it. That
        // passes in a second or two and reading block by block takes many, so it is asked
        // again at once, a few times.
        let Some(GetWalletSkipResponse { removed, skip }) = answer else {
            self.skip.refused = self.skip.refused.saturating_add(1);
            self.skip.due = self.skip.refused <= Skip::ASKS_AGAIN;
            if !self.skip.due {
                // A wallet made new reads on block by block as well
                self.made_at = None;
            }
            return (false, true);
        };
        self.skip.refused = 0;
        if removed {
            self.go_back(Why::BlockLeft);
            return (true, true);
        }
        // An answer that is not taken ends the passing over of a wallet made new: it reads on
        // block by block from where it is
        let made = self.made_at.take();
        let Some(WalletSkipShort { size, steps, end }) = wallet_skip::decode_short(&skip) else { return (false, true) };
        if size != self.state.tree.size() || (steps.is_empty() && end.is_none()) {
            return (false, true);
        }
        let mut leaves = HashMap::new();
        let steps: Vec<(WalletSkipTree, WalletSkipTree, u64, RpcChainBlockAcceptedTransactions)> = steps
            .into_iter()
            .map(|step| (step.before, step.after, step.blue_score_before, lean::block(step.block, &mut leaves)))
            .collect();
        // Addresses handed out before this wallet was restored, found by what was paid to them.
        // They stay watched whatever becomes of the answer.
        self.move_up_to_what_is_paid(steps.iter().flat_map(|(_, _, _, block)| block.accepted_transactions.iter()));
        let transactions = || steps.iter().flat_map(|(_, _, _, block)| block.accepted_transactions.iter());
        let passed = (|| {
            let mut rewards = self.told(Rewards::of_given(transactions(), &self.keys, &leaves)?.with_payments(transactions(), &self.keys)?);
            if owing && rewards.owed.is_none() {
                rewards.owed = Some(Default::default());
            }
            let mut state = self.state.clone();
            let low = state.cursor.unwrap_or(self.params.genesis.hash);
            if let Some(found) = &found {
                state.count_rewards(found);
            }
            let mut passed = 0u64;
            // Tokens are looked for in the blocks the answer names as in any block: every block
            // that holds a transaction is one of them
            let owners = state.tokens.followed.then_some(&self.owners);
            for (tree, after, blue_score_before, block) in steps.iter() {
                // The leaves of a block are added only where one of them is a note of this wallet
                if !rewards.hold_a_note(&block.accepted_transactions) {
                    passed += after.size.saturating_sub(tree.size);
                    rewards.pass(block.chain_block_header.hash?, after.clone());
                }
                passed += tree.size.saturating_sub(state.tree.size());
                state.tree.jump(tree.size, &tree.edge, &tree.roots)?;
                // The anchors of the tree go by the step in blue score from the block before
                state.blue_score = *blue_score_before;
                state
                    .apply_block(&block.chain_block_header, &block.accepted_transactions, &self.keys, &self.scripts, owners, &rewards)
                    .then_some(())?;
            }
            if let Some(WalletSkipEnd { hash, blue_score, daa_score, tree }) = &end {
                passed += tree.size.saturating_sub(state.tree.size());
                state.tree.jump(tree.size, &tree.edge, &tree.roots)?;
                state.cursor = Some(*hash);
                state.blue_score = *blue_score;
                state.daa_score = *daa_score;
            }
            if found.as_ref().is_some_and(|found| !found.is_empty()) {
                state.order_rewards();
            }
            // The notes of the wallet's payments in it did not come with them. A wallet made new
            // has none in what it passes over.
            if made.is_none() {
                state.owe_memos(low, self.before_any_memo().1, steps.iter().map(|(_, _, _, block)| block));
            }
            if let (true, Some(high)) = (owing, state.cursor.filter(|high| *high != low)) {
                match state.owed.as_mut().filter(|owed| owed.read_from.is_none() && owed.high == low) {
                    // The stretch goes on from the one before, none of whose rewards are read
                    Some(owed) => owed.high = high,
                    None => state.owed.0 = Some(Owed { low, high, ..Owed::default() }),
                }
            }
            (state.cursor != self.state.cursor).then_some((state, passed, rewards))
        })();
        // Nothing of an answer that does not hold together is taken
        let Some((state, passed, rewards)) = passed else { return (false, true) };
        self.state = state;
        self.keep_spent(&rewards);
        self.skip.passed += passed;
        // More of it to come where the answer was cut short
        self.skip.due = end.is_none();
        // A wallet made new goes on passing over until it is left under where it was made
        self.made_at = made.filter(|_| end.is_none());
        self.lean.owe();
        // Paid past the current address after all, as in `sync_apply`: a holding of a token names
        // its owner in a way the look ahead does not read. Watched from here on, and passed over
        // again from the first block, since what was read was not searched for those addresses.
        if let Some(index) = self.state.paid_receive_index.filter(|&index| index > self.state.receive_index) {
            self.state.receive_index = index;
            self.watch_addresses();
            self.read_anew(Why::Address);
            self.skip.due = self.skip.allowed;
            return (true, true);
        }
        // Where the answer ends the wallet stands two anchor intervals under the newest block: the
        // place to go back to when a block it reads from here on leaves the chain
        match end {
            Some(_) => self.earlier.keep_now(&self.state),
            None => self.earlier.keep(&self.state),
        }
        (true, true)
    }

    /// Tells the rewards of a stretch what the wallet wants of the blocks it applies with them:
    /// from how many notes on a reward of its own is only counted, and whether the nullifiers of
    /// the payments are kept
    fn told(&self, mut rewards: Rewards) -> Rewards {
        rewards.awake_at_most = self.awake_at_most;
        rewards.spent = self.spends.is_some().then(Default::default);
        // While the wallet owes itself rewards: one found later that a payment of these blocks
        // spent is not counted
        rewards.owed = self.state.owed.is_some().then(Default::default);
        rewards
    }

    /// Keeps the nullifiers of the payments of a stretch that was applied (see [`Self::keep_spends`]).
    /// Past [`SPENDS_AT_MOST`] none are kept any more: whoever asked is told so by [`Self::spends`].
    fn keep_spent(&mut self, rewards: &Rewards) {
        if let (Some(owed), Some(paid)) = (self.state.owed.as_mut(), rewards.owed.as_ref()) {
            for (payment, shown) in paid.lock().expect("nothing fails with it held").drain(..) {
                let number = owed.payments.len() as u32;
                owed.payments.push(payment);
                owed.spent.extend(shown.into_iter().map(|nullifier| (nullifier, number)));
            }
            // More payments than a wallet keeps the nullifiers of: what it owes itself it
            // finds by reading every block, as wallets did before nodes had a book
            if owed.spent.len() > SPENDS_AT_MOST {
                self.skip = Skip::default();
                self.read_anew(Why::Asked);
                self.lean.owe();
                return;
            }
        }
        let (Some(spends), Some(spent)) = (self.spends.as_mut(), rewards.spent.as_ref()) else { return };
        spends.extend(spent.lock().expect("nothing fails with it held").drain(..));
        if spends.len() > SPENDS_AT_MOST {
            self.spends = None;
        }
    }

    /// Whether the note commitment tree the wallet has at the block it has read to is the one the
    /// chain has there, which every block header commits to and any node can be asked for
    /// (`get_shielded_frontier`). True as well where the node cannot say for that block (it keeps
    /// the tree's edge for the last day and a half of blocks): the question then stays due.
    async fn tree_is_the_chains(&mut self, rpc: &impl RpcApi) -> bool {
        let Some(same) = self.tree_is_the_chains_now(rpc).await else { return true };
        self.lean.checked();
        same
    }

    /// Whether the note commitment tree the wallet has at the block it has read to is the one
    /// the chain has there. `None` where the node cannot say for that block, or the wallet has
    /// read nothing. For who has to know before it hands the tree on: the program that leaves
    /// the chain's places, which every wallet made new builds on.
    pub async fn tree_is_the_chains_now(&self, rpc: &impl RpcApi) -> Option<bool> {
        let cursor = self.state.cursor?;
        let pool = rpc.get_shielded_frontier(Some(cursor)).await.ok()?;
        if pool.block_hash != cursor {
            return None;
        }
        let ours = (self.state.tree.size(), self.state.tree.root());
        Some(NoteTree::from_frontier(&pool.frontier).is_some_and(|theirs| (theirs.size(), theirs.root()) == ours))
    }
}

/// What a step of catching up read, whichever way it asked
enum Read {
    Lean(lean::Stretch),
    General(Arc<Vec<RpcChainBlockAcceptedTransactions>>),
    Failed(RpcError),
}

/// Whether the wallet asks its node the lean way, and when it last held what it read that way
/// against the chain.
///
/// The lean way takes the leaves of other people's rewards from the node. A node that gave wrong
/// ones would leave the wallet with a tree that is not the chain's. So the wallet compares its tree
/// with the chain's: when it has caught up after a long stretch, and now and then while it follows.
#[derive(Default)]
enum Lean {
    /// Not known yet whether the node knows the lean way: it is asked (`sync_ask`)
    #[default]
    Unknown,
    /// Asked the lean way. `owed`: a long stretch was read since the last comparison.
    On { checked: Option<Instant>, owed: bool, last: usize },
    /// The general way. `again`: since when, where it is because the node does not know the lean
    /// way; the node is asked again what it knows after [`Self::AGAIN`]. `None` where the node gave
    /// something that did not hold: the general way for as long as this wallet is open.
    Off { again: Option<Instant> },
}

/// The node's API version and revision from which it knows the lean way (`RPC_API_REVISION`)
const LEAN_SINCE: (u16, u16) = (1, 1);
/// The same for the question that passes over the blocks which hold nothing for a wallet
/// in the short form, which is the one this wallet reads
const SKIP_SINCE: (u16, u16) = (1, 3);

/// Whether the wallet passes over the blocks that hold block rewards and nothing else
/// (`kaspa_consensus_core::wallet_skip`)
#[derive(Clone, Copy, Default)]
struct Skip {
    /// No block reward can be this wallet's, the app said ([`Wallet::pass_over_rewards`])
    allowed: bool,
    /// The next question is that one: the first of a wallet that was opened, and the one after a
    /// long stretch read block by block
    due: bool,
    /// How many leaves of the tree were passed over since the wallet was opened
    passed: u64,
    /// How many times in a row the node gave no answer to the question
    refused: u8,
    /// A reward may be this wallet's, and it takes those of the blocks it passes over from the
    /// node's book of them ([`Wallet::read_rewards_from_book`])
    book: bool,
}

impl Skip {
    /// How many times a node that gave no answer is asked again before the wallet reads on
    /// block by block
    const ASKS_AGAIN: u8 = 3;
}

impl Lean {
    /// A stretch of this many blocks or more is one of a wallet still catching up
    const LONG: usize = 500;
    /// How often a wallet that follows the chain compares
    const EVERY: Duration = Duration::from_secs(20);

    /// After how long a node that did not know the lean way is asked again what it knows
    const AGAIN: Duration = Duration::from_secs(600);

    /// Whether the next question is asked the lean way. `None`: what the node knows is asked first.
    fn asks(&self) -> Option<bool> {
        match self {
            Self::Unknown => None,
            Self::On { .. } => Some(true),
            Self::Off { again: Some(since) } if since.elapsed() >= Self::AGAIN => None,
            Self::Off { .. } => Some(false),
        }
    }

    /// The node answered the lean way
    fn answered(&mut self) {
        if matches!(self, Self::Unknown | Self::Off { again: Some(_) }) {
            *self = Self::On { checked: None, owed: true, last: 0 };
        }
    }

    /// A stretch of `blocks` was read the lean way
    fn read(&mut self, blocks: usize) {
        let (checked, owed) = match self {
            Self::On { checked, owed, .. } => (*checked, *owed),
            _ => (None, true),
        };
        *self = Self::On { checked, owed: owed || blocks >= Self::LONG, last: blocks };
    }

    /// Whether the tree is to be compared now: once the wallet has caught up after reading a long
    /// stretch (the first short one after it), and every so often
    fn check_is_due(&self) -> bool {
        match self {
            Self::On { checked, owed, last } => (*owed && *last < Self::LONG) || checked.is_none_or(|at| at.elapsed() >= Self::EVERY),
            _ => false,
        }
    }

    /// The tree was moved on by what the node gave: it is compared once the wallet has caught up
    fn owe(&mut self) {
        if let Self::On { checked, last, .. } = self {
            *self = Self::On { checked: *checked, owed: true, last: *last };
        }
    }

    /// The tree was compared just now
    fn checked(&mut self) {
        if let Self::On { last, .. } = self {
            *self = Self::On { checked: Some(Instant::now()), owed: false, last: *last };
        }
    }
}

/// How many blocks under the newest one of its day a wallet made new begins (see
/// `Wallet::begin_below`): each is one question to the node, and the wallet waits for them once
const BEGIN_UNDER: u32 = 10;
/// How far down it looks for a block of the chain before it gives up
const BEGIN_UNDER_AT_MOST: u32 = 200;
/// How many times a node may fail to say where a wallet made new begins
const BEGIN_TRIES: u8 = 3;

/// What one step of catching up asks the node: the chain from the block the wallet has read to
pub struct SyncQuestion {
    cursor: Option<kaspa_hashes::Hash>,
    start: kaspa_hashes::Hash,
    behind: Option<u64>,
    /// Whether it is asked the lean way. `None`: the node is asked first whether it knows it.
    lean: Option<bool>,
    /// Whether it asks for what lets the wallet pass over the blocks that hold nothing for it
    skip: bool,
    /// For a wallet made new that passes over the chain of before: the block it was made at,
    /// under which the answer has to leave it
    up_to: Option<kaspa_hashes::Hash>,
    /// For a wallet that takes the rewards of what it passes over from the node's book
    book: Option<Arc<Book>>,
    /// Where such a wallet may take a long stretch at once and read its rewards after: the
    /// blue score it stands at, and from how many blocks on a stretch is a long one
    owes: Option<(u64, u64)>,
}

/// The node's answer to a [`SyncQuestion`]
pub enum SyncAnswer {
    /// To the question that passes over what holds nothing for the wallet. `None` from a node
    /// that does not know it, or could not answer.
    Skip(Option<GetWalletSkipResponse>),
    /// The same for a wallet that takes its rewards from the node's book, with the rewards of
    /// the blocks passed over that are its own
    SkipWithRewards(GetWalletSkipResponse, Vec<Found>),
    /// The same of a long stretch: taken now, its rewards read from the book after
    SkipOwing(GetWalletSkipResponse),
    /// The book is being read for the stretch: the question is asked again
    Reading,
    /// To the lean way of asking
    Lean(Result<GetWalletChainResponse, RpcError>),
    /// To the general way. `found`: what the asking found out about the node, `Some(false)` that
    /// it does not know the lean way.
    General { found: Option<bool>, answer: Result<GetVirtualChainFromBlockV2Response, RpcError> },
}

/// The key private payments are proven with. Building it takes a few seconds, once per run.
pub(crate) fn proving_key() -> &'static ProvingKey {
    static KEY: OnceLock<ProvingKey> = OnceLock::new();
    KEY.get_or_init(|| ProvingKey::build(dahba_shielded::pool_version().circuit_version()))
}

/// Builds the proving key now, so that the first private payment does not wait for it
pub fn warm_up() {
    proving_key();
}

/// Formats an amount of sompi as coins, without trailing zeroes
pub fn format_amount(sompi: u64) -> String {
    let (whole, fraction) = (sompi / 100_000_000, sompi % 100_000_000);
    if fraction == 0 { whole.to_string() } else { format!("{whole}.{}", format!("{fraction:08}").trim_end_matches('0')) }
}

/// Parses an amount of coins into sompi. At most eight decimals.
pub fn parse_amount(text: &str) -> Option<u64> {
    let text = text.trim().replace(',', "");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty() && fraction.is_empty()
        || fraction.len() > 8
        || !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let whole: u64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let fraction: u64 = format!("{fraction:0<8}").parse().ok()?;
    whole.checked_mul(100_000_000)?.checked_add(fraction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::errors::consensus::ConsensusError;
    use kaspa_rpc_core::RpcOptionalTransactionOutput;

    const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";

    /// A node that gives no answer to the question that passes over (its tree is a moment
    /// behind, or busy) is asked again at once, a few times, before the wallet reads on block by
    /// block; and an answer starts the count over
    #[test]
    fn a_node_that_gave_no_answer_is_asked_again() {
        let mut wallet = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        assert!(!wallet.sync_question().skip);
        wallet.pass_over_rewards(true);
        for _ in 0..Skip::ASKS_AGAIN {
            assert!(wallet.sync_question().skip);
            assert_eq!(wallet.pass_over(None, None, false), (false, true));
        }
        // Once more, and it reads block by block
        assert!(wallet.sync_question().skip);
        assert_eq!(wallet.pass_over(None, None, false), (false, true));
        assert!(!wallet.sync_question().skip);
        assert!(wallet.passes_over_rewards());

        // An answer in between: nothing to pass over yet, from the first block
        wallet.pass_over_rewards(true);
        assert_eq!(wallet.pass_over(None, None, false), (false, true));
        let nothing = wallet_skip::encode_short(&WalletSkipShort::default());
        assert_eq!(wallet.pass_over(Some(GetWalletSkipResponse { removed: false, skip: nothing }), None, false), (false, true));
        assert!(!wallet.sync_question().skip);
        assert_eq!(wallet.skip.refused, 0);
    }

    #[test]
    fn only_a_missing_block_makes_the_wallet_read_again() {
        // What a node answers when the wallet's last block is unknown to it, or too old
        assert!(block_is_gone(&RpcError::from(ConsensusError::HeaderNotFound(7.into()))));
        assert!(block_is_gone(&RpcError::from(ConsensusError::General("the queried hash does not have retention root on its chain"))));
        // The same, having travelled over a connection as text
        assert!(block_is_gone(&RpcError::General(RpcError::from(ConsensusError::HeaderNotFound(7.into())).to_string())));
        // Trouble that passes
        assert!(!block_is_gone(&RpcError::ConsensusInTransitionalIbdState));
        assert!(!block_is_gone(&RpcError::General("connection closed".into())));
    }

    #[test]
    fn new_addresses_stay_within_reach_of_the_seed_phrase() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        let first = wallet.public_address();
        for _ in 0..LOOKAHEAD {
            wallet.next_public_address().unwrap();
        }
        assert_ne!(wallet.public_address(), first);
        // A restored wallet watches this far and no further
        let restored = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        assert!(restored.scripts.contains_key(&pay_to_address_script(&wallet.public_address())));
        assert!(matches!(wallet.next_public_address(), Err(Error::TooManyUnusedAddresses)));
        // Once the current address is paid, twenty more can follow
        wallet.state.paid_receive_index = Some(wallet.state.receive_index);
        for _ in 0..LOOKAHEAD {
            wallet.next_public_address().unwrap();
        }
        assert!(matches!(wallet.next_public_address(), Err(Error::TooManyUnusedAddresses)));
    }

    /// The keys a wallet saved spare the next session the work of making them, and are believed
    /// no further than that
    #[test]
    fn saved_keys_find_funds_and_never_make_an_address() {
        let fresh = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        let paths: HashSet<KeyPath> = fresh.scripts.values().copied().collect();
        assert_eq!(paths.len(), LOOKAHEAD as usize + 2);
        assert_eq!(fresh.state.hash_based_keys.keys().copied().collect::<HashSet<_>>(), paths);
        // A wallet with nothing saved makes every key from the phrase
        assert_eq!(fresh.keys.made_here(), paths);

        // The next session watches the same scripts, and makes two keys: those of the addresses it hands out
        let handed_out = HashSet::from([KeyPath { change: false, index: 0 }, Wallet::CHANGE]);
        let again = Wallet::new(PHRASE, NetworkType::Simnet, fresh.state.clone()).unwrap();
        assert_eq!(again.scripts, fresh.scripts);
        assert_eq!(again.state.hash_based_keys, fresh.state.hash_based_keys);
        assert_eq!(again.public_address(), fresh.public_address());
        // Funds at any other address are known as the wallet's, and spent, by the saved key
        let other = KeyPath { change: false, index: 5 };
        let script = pay_to_script_hash_script(&again.keys.public_script(Scheme::SlhDsa, other));
        assert_eq!(again.scripts.get(&script), Some(&other));
        assert_eq!(again.keys.scheme_of(other, &script), Some(Scheme::SlhDsa));
        assert_eq!(again.keys.made_here(), handed_out);

        // Reading the chain again keeps the keys
        let mut reread = Wallet::new(PHRASE, NetworkType::Simnet, fresh.state.clone()).unwrap();
        reread.rescan();
        assert_eq!(reread.state.hash_based_keys, fresh.state.hash_based_keys);

        // A saved key that is wrong for an address the wallet hands out is found as the wallet
        // opens. Everything is then made from the phrase, and the chain is read again.
        let read = Some(kaspa_hashes::Hash::from_u64_word(7));
        // A state that has read some of the chain, tokens and all
        let read_state = || {
            let tokens = Added(Tokens { followed: true, ..Default::default() });
            State { cursor: read, tokens, ..fresh.state.clone() }
        };
        for path in handed_out {
            let mut state = read_state();
            state.hash_based_keys.get_mut(&path).unwrap()[0] ^= 1;
            let wallet = Wallet::new(PHRASE, NetworkType::Simnet, state).unwrap();
            assert_eq!(wallet.scripts, fresh.scripts);
            assert_eq!(wallet.state.hash_based_keys, fresh.state.hash_based_keys);
            assert_eq!(wallet.public_address(), fresh.public_address());
            assert_eq!(wallet.keys.made_here(), paths);
            assert_eq!(wallet.state.cursor, None);
        }

        // One that is wrong for an address further on is found when the wallet moves on to that
        // address, before the address is shown
        let mut state = read_state();
        state.hash_based_keys.get_mut(&KeyPath { change: false, index: 2 }).unwrap()[0] ^= 1;
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, state).unwrap();
        let mut right = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        assert_ne!(wallet.scripts, right.scripts);
        assert_eq!(wallet.next_public_address().unwrap(), right.next_public_address().unwrap());
        assert_eq!(wallet.state.cursor, read);
        assert_eq!(wallet.next_public_address().unwrap(), right.next_public_address().unwrap());
        assert_eq!(wallet.scripts, right.scripts);
        assert_eq!(wallet.state.hash_based_keys, right.state.hash_based_keys);
        assert_eq!(wallet.state.cursor, None);
    }

    /// A restored wallet that meets payments to addresses it had handed out before moves up to
    /// them as it reads, and does not start the chain over
    #[test]
    fn a_payment_past_the_current_address_moves_the_wallet_up_and_reads_nothing_again() {
        // The wallet as it was: it went on to a new address each time the last one was paid
        let mut before = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        while before.state.receive_index < 3 * LOOKAHEAD {
            before.state.paid_receive_index = Some(before.state.receive_index);
            before.next_public_address().unwrap();
        }
        let paying = |path: KeyPath| RpcOptionalTransaction {
            version: None,
            inputs: vec![],
            outputs: vec![RpcOptionalTransactionOutput {
                value: Some(1),
                script_public_key: Some(pay_to_address_script(&before.keys.public_address(path))),
                verbose_data: None,
                covenant: None,
            }],
            lock_time: None,
            subnetwork_id: None,
            gas: None,
            payload: None,
            storage_mass: None,
            verbose_data: None,
        };
        let pays = |index: u32| paying(KeyPath { change: false, index });
        // One stretch of the chain, with the furthest payment first: only the nearest is within
        // the look ahead of a wallet that starts at its first address
        let stretch = [pays(3 * LOOKAHEAD), pays(2 * LOOKAHEAD), pays(LOOKAHEAD)];

        let read = Some(kaspa_hashes::Hash::from_u64_word(7));
        let mut restored = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        restored.state.cursor = read;
        assert_eq!(restored.paid_past_current(stretch.iter()), Some(LOOKAHEAD));
        restored.move_up_to_what_is_paid(stretch.iter());
        assert_eq!(restored.state.receive_index, 3 * LOOKAHEAD);
        assert_eq!(restored.public_address(), before.public_address());
        assert_eq!(restored.paid_past_current(stretch.iter()), None);
        // It watches as far ahead of that address as the wallet it was could have gone
        let furthest = KeyPath { change: false, index: 4 * LOOKAHEAD };
        assert!(restored.scripts.values().any(|path| *path == furthest));
        // What it had read stays read
        assert_eq!(restored.state.cursor, read);

        // Change, and what is paid at or before the current address, move nothing
        let mut settled = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        assert_eq!(settled.paid_past_current([pays(0), paying(Wallet::CHANGE)].iter()), None);
        settled.move_up_to_what_is_paid([pays(0)].iter());
        assert_eq!(settled.state.receive_index, 0);
    }

    /// Going back is to the newest of what was put aside, with what the wallet handed out since
    /// kept. With nothing put aside that is of use, it is reading from the first block.
    /// A wallet made new that has to go back with nothing put aside is taken to where it was made
    /// once more: it does not read the chain from its first block. With something put aside it
    /// steps back to that, as any wallet does. A wallet that was not made new reads from the
    /// first block.
    #[test]
    fn a_wallet_made_new_that_must_go_back_is_taken_to_where_it_was_made_again() {
        let block = |word: u64| Some(kaspa_hashes::Hash::from_u64_word(word));
        // On a network with tokens the wallet passes over the chain of before it was made
        let mut wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        assert!(wallet.follows_tokens());
        wallet.made_new(block(5).unwrap());
        assert!(wallet.passes_to_where_made());
        // As the passing over leaves it: under where it was made, with that one state put aside
        wallet.made_at = None;
        (wallet.state.cursor, wallet.state.blue_score) = (block(4), 490);
        wallet.earlier.keep_now(&wallet.state);
        assert!(!wallet.passes_to_where_made());
        // The block it stands on left the chain: what was put aside stands on the same block
        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.cursor, wallet.state.blue_score), (None, 0));
        assert!(wallet.passes_to_where_made(), "it is to read the chain from its first block");
        let question = wallet.sync_question();
        assert!(question.skip && question.up_to == block(5));
        assert_eq!(wallet.stepped_back().len(), 1);

        // Taken there again and read on for a while: what was put aside comes first
        wallet.made_at = None;
        (wallet.state.cursor, wallet.state.blue_score) = (block(7), 700);
        wallet.earlier.keep_now(&wallet.state);
        (wallet.state.cursor, wallet.state.blue_score) = (block(9), 900);
        wallet.go_back(Why::BlockUnknown);
        assert_eq!((wallet.state.cursor, wallet.state.blue_score), (block(7), 700));
        assert!(!wallet.passes_to_where_made());

        // Opened in a later run of the app, which wrote down where it was made: with what it
        // read then, it is no wallet that begins anywhere...
        let read = State { cursor: block(9), blue_score: 900, ..wallet.state.clone() };
        let mut later = Wallet::new(PHRASE, NetworkType::Mainnet, read).unwrap();
        later.was_made_at(block(5).unwrap());
        assert!(!later.passes_to_where_made() && later.made_block().is_none());
        // ...until the block it had read to left the chain, with nothing put aside in this run
        later.go_back(Why::BlockLeft);
        assert_eq!(later.state.cursor, None);
        assert!(later.passes_to_where_made());
        assert_eq!(later.made_block(), block(5), "it asks for the chain's place under where it was made");
        // A place of its own, which the node kept, ends that: it stands above where it was made
        later.take_place(State { cursor: block(8), blue_score: 800, ..later.state.clone() });
        assert!(!later.passes_to_where_made());
        assert_eq!(later.state.cursor, block(8));
        // One that had read nothing when the app closed begins as it did when it was new
        let mut unread = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        unread.was_made_at(block(5).unwrap());
        assert_eq!(unread.made_block(), block(5));

        // On a network without tokens it begins under where it was made, and does so again
        let mut plain = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        plain.params.token_pools_activation = kaspa_consensus_core::config::params::ForkActivation::never();
        plain.made_new(block(5).unwrap());
        assert_eq!(plain.made_at(), block(5));
        plain.made_at = None;
        (plain.state.cursor, plain.state.blue_score) = (block(4), 490);
        plain.go_back(Why::BlockLeft);
        assert!(plain.begins_where_made());
        assert_eq!(plain.made_at(), block(5));

        // A wallet that read from the first block has nowhere else to begin
        let mut restored = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        (restored.state.cursor, restored.state.blue_score) = (block(5), 500);
        restored.go_back(Why::BlockLeft);
        assert_eq!(restored.state.cursor, None);
        assert!(!restored.begins_where_made() && !restored.passes_to_where_made());
    }

    #[test]
    fn going_back_takes_what_was_put_aside_and_keeps_the_addresses() {
        let block = |word: u64| Some(kaspa_hashes::Hash::from_u64_word(word));
        let mut wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        (wallet.state.cursor, wallet.state.blue_score, wallet.state.daa_score) = (block(7), 700, 690);
        wallet.earlier.keep(&wallet.state);
        // It reads on, and hands out an address of each kind
        (wallet.state.cursor, wallet.state.blue_score, wallet.state.daa_score) = (block(9), 900, 890);
        wallet.earlier.keep(&wallet.state);
        assert_eq!(wallet.earlier.kept(), [700], "the next is put aside a minute later at the earliest");
        let public = wallet.next_public_address().unwrap();
        let private = wallet.next_private_address();
        let keys = wallet.state.hash_based_keys.clone();

        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.cursor, wallet.state.blue_score, wallet.state.daa_score), (block(7), 700, 690));
        assert_eq!((wallet.public_address(), wallet.private_address()), (public.clone(), private.clone()));
        assert_eq!(wallet.state.hash_based_keys, keys);
        // It reads on, and blocks leave the chain once more: back to the same
        (wallet.state.cursor, wallet.state.blue_score) = (block(8), 800);
        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.cursor, wallet.state.blue_score), (block(7), 700));

        // If it cannot go on from there either, there is only the first block
        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.cursor, wallet.state.blue_score), (None, 0));
        assert_eq!((wallet.public_address(), wallet.private_address()), (public, private));
        assert_eq!(wallet.state.hash_based_keys, keys);

        // Reading from the first block throws away what was put aside: it was read the same way
        (wallet.state.cursor, wallet.state.blue_score) = (block(7), 700);
        wallet.earlier.keep(&wallet.state);
        wallet.rescan();
        assert!(wallet.earlier.kept().is_empty());
    }

    /// A wallet told to keep so many notes turns the ones past them into counted coins, the ones
    /// worth the least: at once, and again whenever it takes a state that holds them all. That is
    /// one it put aside, one the app wrote down before, a second wallet's to begin from, and one
    /// it takes over. A note a payment on its way spends stays a note. It holds the same throughout.
    #[test]
    fn a_wallet_that_keeps_so_many_notes_counts_the_rest_whatever_state_it_takes() {
        let block = |word: u64| Some(kaspa_hashes::Hash::from_u64_word(word));
        let mut wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        (wallet.state.cursor, wallet.state.blue_score) = (block(7), 700);
        // Ten notes, worth 100 to 1,000
        let nullifiers: Vec<[u8; 32]> = (1..=10u64)
            .map(|word| {
                let mut leaf = [0; 32];
                leaf[..8].copy_from_slice(&word.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
                leaf[8] = 1;
                let position = wallet.state.tree.append(&leaf, true).unwrap();
                let nullifier = [word as u8; 32];
                let note = OwnedNote { recipient: vec![], value: word * 100, rho: [0; 32], rseed: [0; 32], position, nullifier };
                wallet.state.notes.insert(nullifier, note);
                nullifier
            })
            .collect();
        let whole = wallet.state.clone();
        let holds = |wallet: &Wallet| (wallet.state.notes.len(), wallet.counted_only(), wallet.balance().private);
        assert_eq!(holds(&wallet), (10, 0, 5_500));
        wallet.earlier.keep_now(&wallet.state);

        // The smallest is in a payment on its way: it stays, with the four worth the most
        wallet.reserved.insert(Reserved::Note(nullifiers[0]), Instant::now());
        assert_eq!(wallet.count_past(Some(4)), 5);
        assert_eq!(holds(&wallet), (5, 5, 5_500));
        let kept = |wallet: &Wallet| {
            let mut values: Vec<u64> = wallet.state.notes.values().map(|note| note.value).collect();
            values.sort_unstable();
            values
        };
        assert_eq!(kept(&wallet), [100, 700, 800, 900, 1_000]);
        assert_eq!(wallet.state.tree.root(), whole.tree.root());
        wallet.reserved.clear();

        // It reads on and a block leaves the chain: what it put aside holds all ten
        (wallet.state.cursor, wallet.state.blue_score) = (block(9), 900);
        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.blue_score, holds(&wallet)), (700, (4, 6, 5_500)));
        assert_eq!(kept(&wallet), [700, 800, 900, 1_000]);

        // Opened anew with nothing put aside, it goes back to what the app wrote down before
        wallet.earlier.clear();
        let written = wallet.saved(&bincode::serialize(&State { cursor: block(5), blue_score: 500, ..whole.clone() }).unwrap()).unwrap();
        wallet.go_back_to_saved(Box::new(move || Some(written.clone())));
        (wallet.state.cursor, wallet.state.blue_score) = (block(9), 900);
        wallet.go_back(Why::BlockLeft);
        assert_eq!((wallet.state.blue_score, holds(&wallet)), (500, (4, 6, 5_500)));

        // A second wallet that begins from all ten keeps as many, and so does what is taken over
        let second = wallet.beside(whole.clone());
        assert_eq!(holds(&second), (4, 6, 5_500));
        let mut every = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        every.state = State { cursor: block(8), blue_score: 800, ..whole.clone() };
        assert_eq!(holds(&every), (10, 0, 5_500), "a wallet that was told nothing keeps every note");
        wallet.take_from(every);
        assert_eq!((wallet.state.blue_score, holds(&wallet)), (800, (4, 6, 5_500)));

        // Told to keep every note again, it turns nothing back by itself
        assert_eq!(wallet.count_past(None), 0);
        assert_eq!(holds(&wallet), (4, 6, 5_500));
    }

    /// Only a wallet that was said to be new, has read nothing, and is on a network without
    /// tokens begins anywhere but at the first block
    #[test]
    fn only_a_wallet_made_new_skips_the_chain_of_before() {
        let newest = kaspa_hashes::Hash::from_u64_word(9);
        let genesis = |wallet: &Wallet| wallet.params.genesis.hash;
        // Restored, or opened again: it reads from the first block
        let restored = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        assert!(!restored.begins_where_made());
        assert_eq!(restored.sync_question().start, genesis(&restored));
        // Made new
        let mut new = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        new.made_new(newest);
        assert!(new.begins_where_made());
        // Reading the chain again changes nothing while it has not begun
        new.rescan();
        assert!(new.begins_where_made());
        // Once it has read, it is a wallet like any other, also when it reads again
        new.state.cursor = Some(newest);
        assert!(!new.begins_where_made());
        new.made_at = None;
        new.rescan();
        assert!(!new.begins_where_made());
        // One that has read already cannot be said to be new
        let mut read = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        read.state.cursor = Some(newest);
        read.made_new(newest);
        read.rescan();
        assert!(!read.begins_where_made());
        // Where the network has tokens, every wallet reads from the first block. One made new
        // passes over what holds nothing on the way, up to where it was made, whatever the app
        // said of rewards.
        let mut with_tokens = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        assert!(!with_tokens.passes_to_where_made() && !with_tokens.sync_question().skip);
        with_tokens.made_new(newest);
        assert!(with_tokens.follows_tokens() && !with_tokens.begins_where_made() && with_tokens.passes_to_where_made());
        let question = with_tokens.sync_question();
        assert!(question.skip && question.up_to == Some(newest) && question.start == genesis(&with_tokens));
        // A node that gives no answer is asked a few times, and then read block by block
        for _ in 0..=Skip::ASKS_AGAIN {
            assert!(with_tokens.passes_to_where_made());
            assert_eq!(with_tokens.pass_over(None, None, false), (false, true));
        }
        assert!(!with_tokens.passes_to_where_made() && !with_tokens.sync_question().skip);
        // And so is one whose answer does not hold together
        let mut with_tokens = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        with_tokens.made_new(newest);
        let nothing = GetWalletSkipResponse { removed: false, skip: vec![1, 2, 3] };
        assert_eq!(with_tokens.pass_over(Some(nothing), None, false), (false, true));
        assert!(!with_tokens.passes_to_where_made() && !with_tokens.sync_question().skip);
        // Without tokens it begins where it was made, as before
        assert!(!new_wallet_without_tokens_passes(newest));
    }

    fn new_wallet_without_tokens_passes(newest: kaspa_hashes::Hash) -> bool {
        let mut wallet = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        wallet.made_new(newest);
        wallet.passes_to_where_made() || wallet.sync_question().skip
    }

    #[test]
    fn new_private_addresses_differ_and_all_belong_to_the_wallet() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        let mut seen = std::collections::HashSet::from([wallet.private_address()]);
        for index in 1..=50u32 {
            assert!(seen.insert(wallet.next_private_address()), "the same private address came twice");
            // The key which reads the wallet's incoming payments knows the address as its own
            let address = wallet.keys.private_address_at(index);
            assert!(wallet.keys.incoming_viewing_keys()[0].diversifier_index(&address).is_some());
        }
        // Reading the chain again keeps the address which is shown
        let shown = wallet.private_address();
        wallet.rescan();
        assert_eq!(wallet.private_address(), shown);
        // Another wallet does not know these addresses
        let other = Wallet::new(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            NetworkType::Simnet,
            State::default(),
        )
        .unwrap();
        assert!(other.keys.incoming_viewing_keys()[0].diversifier_index(&wallet.keys.private_address_at(7)).is_none());
    }

    #[test]
    fn a_wallet_with_part_of_the_chain_is_held_back_by_nothing_but_its_funds() {
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, State { partial: true, ..Default::default() }).unwrap();
        for source in [Source::Private, Source::Public] {
            let to_self = wallet.own_destination(source);
            assert!(matches!(wallet.plan(source, to_self, 1, 1.0), Err(Error::InsufficientFunds { .. })));
        }
    }

    /// A keeper's wallet goes on keeping payments with a note and the moves of markets after its
    /// state was replaced: by a reading anew, and by a state that was put aside and taken up again
    /// (written down and read back, which leaves both words out).
    #[test]
    fn what_a_wallet_keeps_of_tokens_outlasts_a_new_state() {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        wallet.keep_noted();
        wallet.keep_steps();
        assert!(wallet.state.tokens.keeps_noted && wallet.state.tokens.keeps_steps);
        // A block left the chain and nothing was put aside: everything is read anew
        wallet.go_back(Why::BlockLeft);
        assert!(!wallet.state.tokens.keeps_noted && !wallet.state.tokens.keeps_steps, "a new state says nothing of it by itself");
        wallet.keep_what_is_kept();
        assert!(wallet.state.tokens.keeps_noted && wallet.state.tokens.keeps_steps);
        // What was put aside comes back as it was written down
        wallet.state = bincode::deserialize(&bincode::serialize(&wallet.state).unwrap()).unwrap();
        assert!(!wallet.state.tokens.keeps_noted && !wallet.state.tokens.keeps_steps);
        wallet.keep_what_is_kept();
        assert!(wallet.state.tokens.keeps_noted && wallet.state.tokens.keeps_steps);
        // A wallet that keeps neither is told so as well
        let mut other = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        other.state.tokens.keeps_steps = true;
        other.keep_what_is_kept();
        assert!(!other.state.tokens.keeps_noted && !other.state.tokens.keeps_steps);
    }

    /// What a wallet saved before it knew of tokens still opens, and where the network has tokens
    /// the chain is read again for them, once
    #[test]
    fn a_state_saved_before_tokens_is_read_and_brought_up_to_date() {
        let read = Some(kaspa_hashes::Hash::from_u64_word(7));
        let fresh = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        let mut state = State { cursor: read, daa_score: 5, receive_index: 3, ..fresh.state.clone() };
        state.tokens.followed = true;
        state.tokens.known.insert(kaspa_hashes::Hash::from_u64_word(9), token::tests::descriptor());

        // As both apps save it: the fields one after another. An older wallet saved all but the last.
        let saved = bincode::serialize(&state).unwrap();
        let before_tokens = &saved[..saved.len() - bincode::serialize(&state.tokens).unwrap().len()];
        let now: State = bincode::deserialize(&saved).unwrap();
        assert!(now.tokens.followed && now.tokens.known.len() == 1);
        let old: State = bincode::deserialize(before_tokens).unwrap();
        assert_eq!((old.cursor, old.daa_score, old.receive_index), (read, 5, 3));
        assert_eq!(old.hash_based_keys, state.hash_based_keys);
        assert!(!old.tokens.followed && old.tokens.known.is_empty());
        // And a wallet from before tokens reads what this one saves: it stops where its own fields end
        assert!(saved.starts_with(before_tokens));

        // Where the network gets tokens at a block the wallet has not read to yet, nothing is read
        // again: it looks for them from where it is
        let wallet = Wallet::new(PHRASE, NetworkType::Mainnet, old.clone()).unwrap();
        assert_eq!((wallet.state.cursor, wallet.state.daa_score), (read, 5));
        assert!(wallet.state.tokens.followed && !wallet.tokens_on());
        // ...and one that has read past that block reads again
        let past = kaspa_consensus_core::config::params::TOKEN_POOLS_FROM + 1;
        let wallet = Wallet::new(PHRASE, NetworkType::Mainnet, State { daa_score: past, ..old.clone() }).unwrap();
        assert_eq!(wallet.state.cursor, None);

        // Where the network has tokens, the old state is read again from the first block
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, old.clone()).unwrap();
        assert_eq!(wallet.state.cursor, None);
        assert_eq!(wallet.state.receive_index, 3);
        assert!(!wallet.tokens_on(), "nothing is read yet");
        // One that looked for tokens all along is kept as it is, and so is any state where there are none
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, now).unwrap();
        assert_eq!(wallet.state.cursor, read);
        assert!(wallet.tokens_on());
        let wallet = Wallet::new_without_tokens(PHRASE, NetworkType::Mainnet, old.clone()).unwrap();
        assert_eq!(wallet.state.cursor, read);
        assert!(!wallet.follows_tokens() && !wallet.tokens_on());
        // A wallet that began after the first block cannot read from it again, and shows no tokens
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, State { partial: true, ..old }).unwrap();
        assert_eq!(wallet.state.cursor, read);
        assert!(!wallet.tokens_on());
    }

    #[test]
    fn every_network_has_a_wallet() {
        for network in [NetworkType::Mainnet, NetworkType::Testnet, NetworkType::Simnet, NetworkType::Devnet] {
            let wallet = Wallet::new(PHRASE, network, State::default()).unwrap();
            assert!(wallet.private_address().starts_with(dahba_shielded::address::prefix(network)));
        }
    }
}
