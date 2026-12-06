//! The Dahba wallet engine.
//!
//! One seed phrase holds two balances: a public one (ordinary addresses and UTXOs) and a private one
//! (shielded notes). The wallet follows the chain through a node's RPC, block by block, picking out
//! what belongs to it, and builds the four kinds of payment between public and private funds.
//!
//! Tokens are held by the same phrase, on the same two sides: [`token`] is the rules every token
//! follows, [`tokens`] what the wallet reads of them from the chain, [`token_send`] their payments.

mod keys;
pub mod market;
mod pace;
mod send;
mod state;
pub mod token;
mod token_send;
mod tokens;
mod tree;
mod vault;

pub use keys::{HashBasedKey, KeyPath, new_phrase};
pub use market::{Market, Payout, Terms, Trade};
pub use pace::Pace;
pub use send::{Destination, MAX_SPENDS, MAX_TRANSACTIONS, Plan, Source, Unsealed};
pub use state::{Activity, Added, Kind, Line, OwnedNote, Payment, State, Utxo};
pub use token_send::{CARRY, MAX_TOKEN_SPENDS, MarketMove, RESERVE_COINS, TokenPlan};
pub use tokens::{Holding, MarketAt, TokenActivity, TokenBalance, TokenPool, Tokens};
pub use vault::{OneTimeKey, Vault};

use dahba_shielded::{address::MiningKey, orchard::circuit::ProvingKey};
use kaspa_addresses::{Address, Version};
use kaspa_consensus_core::{
    config::params::Params,
    network::{NetworkId, NetworkType},
    tx::TransactionOutpoint,
};
use kaspa_rpc_core::{GetVirtualChainFromBlockV2Response, RpcDataVerbosityLevel, RpcError, RpcOptionalTransaction, api::rpc::RpcApi};
use kaspa_txscript::{extract_script_pub_key_address, pay_to_address_script, pay_to_script_hash_script, quantum::Scheme};
use keys::Keys;
use rayon::prelude::*;
use state::{Rewards, Scripts};
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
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
    #[error("There are no fees to pay out yet.")]
    NoFeesOwed,
    #[error("The fees are too small to pay out yet.")]
    FeesTooSmall,
    #[error("This wallet does not know the address of the token's creator.")]
    UnknownCreator,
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
}

impl Wallet {
    /// Where the wallet sends its own public change
    const CHANGE: KeyPath = KeyPath { change: true, index: 0 };

    pub fn new(phrase: &str, network: NetworkType, state: State) -> Result<Self, Error> {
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
        let params = Params::from(network_id);
        let (scripts, owners) = (Scripts::new(), Owners::new());
        let mut wallet = Self { keys, params, scripts, owners, state, reserved: HashMap::new(), confirmations: 0, made_at: None };
        wallet.watch_addresses();
        // What was saved before the wallet looked for tokens, on a network that has them: the
        // chain is read again, once. A wallet that began after the first block cannot (see `tokens_on`).
        if wallet.follows_tokens() && !wallet.state.tokens.followed && wallet.state.cursor.is_some() && !wallet.state.partial {
            wallet.rescan();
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
            self.rescan();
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

    /// The current public address to receive at
    pub fn public_address(&self) -> Address {
        self.keys.public_address(KeyPath { change: false, index: self.state.receive_index })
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

    /// Makes the addresses blocks name to pay this wallet their reward: a new one of the wallet's
    /// private addresses for every block, so that its blocks cannot be told to be by the same miner.
    /// Keeps working after the wallet is locked.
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
        // Which addresses were paid is read again with the rest
        self.state = State {
            receive_index: self.state.receive_index,
            private_index: self.state.private_index,
            hash_based_keys: std::mem::take(&mut self.state.hash_based_keys),
            ..Default::default()
        };
    }

    /// Says that the wallet's seed phrase was made just now, when `newest` was the node's newest
    /// block. Nothing on the chain up to then can be this wallet's, so it does not read it (see
    /// [`Self::begin_where_made`]). Only ever for a phrase the app made itself and has shown to
    /// nobody before: a wallet restored from a phrase reads everything, or it would miss its funds.
    pub fn made_new(&mut self, newest: kaspa_hashes::Hash) {
        if self.state.cursor.is_none() {
            self.made_at = Some((newest, 0));
        }
    }

    /// Whether [`Self::begin_where_made`] is still to be done, before the wallet asks what to read.
    /// Not on a network with tokens: a wallet follows the pool of a token from the pool's first
    /// block, which it knows for the first by having read every block before (see `tokens`).
    pub fn begins_where_made(&self) -> bool {
        self.made_at.is_some() && self.state.cursor.is_none() && !self.follows_tokens()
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
                return Ok(changed);
            }
        }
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
        SyncQuestion { cursor: self.state.cursor, start, behind: Some(self.confirmations).filter(|blocks| *blocks > 0) }
    }

    /// Whether an answer to this question still fits: the wallet has read no further and has not
    /// started over since it was asked
    pub fn asks(&self, question: &SyncQuestion) -> bool {
        self.state.cursor == question.cursor
    }

    /// Asks the node a step's question
    pub async fn sync_ask(rpc: &impl RpcApi, question: &SyncQuestion) -> SyncAnswer {
        rpc.get_virtual_chain_from_block_v2(question.start, Some(RpcDataVerbosityLevel::Full), question.behind).await
    }

    /// Applies the node's answer to the question this wallet asked last ([`Self::asks`] tells
    /// whether it still is that wallet). Returns what [`Self::sync_step`] returns.
    pub async fn sync_apply(&mut self, rpc: &impl RpcApi, answer: SyncAnswer) -> Result<(bool, bool), Error> {
        // A wallet with no history starts at the first block, and from there on looks for tokens
        // where the network has them
        if self.state.cursor.is_none() {
            self.state.tokens.followed = self.follows_tokens();
        }
        let response = match answer {
            Ok(response) => response,
            Err(err) if block_is_gone(&err) => {
                match self.state.cursor {
                    Some(_) => self.rescan(),
                    // ...or, where the node no longer has that one, at the oldest block it has
                    None => self.start_late(rpc).await?,
                }
                return Ok((true, true));
            }
            // Anything else passes (the node is still catching up, the connection dropped), and
            // what the wallet has read stays good
            Err(err) => return Err(err.into()),
        };
        // The chain moved off blocks the wallet already applied. Rare, and reading again is simple and correct.
        if !response.removed_chain_block_hashes.is_empty() {
            self.rescan();
            return Ok((true, true));
        }
        if response.added_chain_block_hashes.is_empty() {
            let now = Instant::now();
            self.reserved.retain(|_, since| now.duration_since(*since) < PENDING_TIMEOUT);
            return Ok((false, false));
        }
        let before = self.state.cursor;
        let blocks = &response.chain_block_accepted_transactions;
        // A payment to an address past the current one: this wallet was restored from its phrase
        // and had handed out more addresses before. It is looked for before the stretch is applied,
        // and the watch moved up to it and further ahead, until the stretch pays nothing past the
        // current address. So nothing that was read has to be read again: an address can only have
        // been handed out within `LOOKAHEAD` of one that was paid before, which is what was watched
        // all along, and what this stretch pays is found whatever its order.
        self.move_up_to_what_is_paid(blocks.iter().flat_map(|block| block.accepted_transactions.iter()));
        let rewards = Rewards::of(blocks.iter().flat_map(|block| block.accepted_transactions.iter()), &self.keys);
        let owners = self.state.tokens.followed.then_some(&self.owners);
        for block in blocks.iter() {
            let (header, transactions) = (&block.chain_block_header, &block.accepted_transactions);
            if !self.state.apply_block(header, transactions, &self.keys, &self.scripts, owners, &rewards) {
                self.rescan();
                return Err(Error::IncompleteNodeAnswer);
            }
        }
        if self.state.cursor == before {
            return Err(Error::IncompleteNodeAnswer);
        }
        // Paid past the current address after all: a holding of a token names its owner in a way
        // the look ahead of this stretch does not read. Move up to it, watch further ahead, and read
        // again, since the blocks read so far were not searched for the addresses now watched.
        if let Some(index) = self.state.paid_receive_index.filter(|&index| index > self.state.receive_index) {
            self.state.receive_index = index;
            self.watch_addresses();
            self.rescan();
        }
        Ok((true, true))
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
}

/// The node's answer to a [`SyncQuestion`]
pub type SyncAnswer = Result<GetVirtualChainFromBlockV2Response, RpcError>;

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

    /// Only a wallet that was said to be new, has read nothing, and is on a network without
    /// tokens begins anywhere but at the first block
    #[test]
    fn only_a_wallet_made_new_skips_the_chain_of_before() {
        let newest = kaspa_hashes::Hash::from_u64_word(9);
        let genesis = |wallet: &Wallet| wallet.params.genesis.hash;
        // Restored, or opened again: it reads from the first block
        let restored = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        assert!(!restored.begins_where_made());
        assert_eq!(restored.sync_question().start, genesis(&restored));
        // Made new
        let mut new = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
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
        let mut read = Wallet::new(PHRASE, NetworkType::Mainnet, State::default()).unwrap();
        read.state.cursor = Some(newest);
        read.made_new(newest);
        read.rescan();
        assert!(!read.begins_where_made());
        // Where the network has tokens, every wallet reads from the first block
        let mut with_tokens = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        with_tokens.made_new(newest);
        assert!(with_tokens.follows_tokens() && !with_tokens.begins_where_made());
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

        // Where the network has tokens, the old state is read again from the first block
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, old.clone()).unwrap();
        assert_eq!(wallet.state.cursor, None);
        assert_eq!(wallet.state.receive_index, 3);
        assert!(!wallet.tokens_on(), "nothing is read yet");
        // One that looked for tokens all along is kept as it is, and so is any state where there are none
        let wallet = Wallet::new(PHRASE, NetworkType::Simnet, now).unwrap();
        assert_eq!(wallet.state.cursor, read);
        assert!(wallet.tokens_on());
        let wallet = Wallet::new(PHRASE, NetworkType::Mainnet, old.clone()).unwrap();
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
