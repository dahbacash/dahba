//! What the wallet knows from the chain, and how one more chain block changes it.

use dahba_shielded::{
    orchard::{
        self,
        note::{ExtractedNoteCommitment, RandomSeed, Rho},
        value::NoteValue,
    },
    pool_version,
    reward::{reward_address, reward_note},
    scan,
};
use kaspa_consensus_core::{
    shielded::{ShieldedPayload, crosses_reward_anchor_interval, is_shielded_reward, payload_bundles},
    subnets::{SUBNETWORK_ID_COINBASE, SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    tx::{ScriptPublicKey, TransactionId, TransactionOutpoint},
    wallet_skip::{ShortAction, ShortPayment, WalletSkipTree},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcOptionalHeader, RpcOptionalTransaction};
use rayon::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
    sync::Mutex,
};

use crate::{
    keys::{HashBasedKey, KeyPath, Keys},
    memo::{self, Memos},
    tokens::{Moved, Owners, TokenActivity, Tokens},
    tree::{NoteTree, Parents},
};

/// How many mining rewards the history keeps. A wallet that mines gets one with every block it finds.
const ACTIVITY_KEPT: usize = 10_000;
/// How many payments the history keeps. They are kept apart from the rewards, so that a wallet
/// that mines does not lose its payments under them.
const PAYMENTS_KEPT: usize = 10_000;
/// How many of the wallet's own combinings the history keeps. A wallet that mines makes one every
/// few seconds, and they must not push the payments out either.
const COMBININGS_KEPT: usize = 1_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Utxo {
    pub amount: u64,
    pub script_public_key: ScriptPublicKey,
    /// DAA score of the chain block that accepted it
    pub daa_score: u64,
    pub is_coinbase: bool,
    pub path: KeyPath,
}

pub use crate::counted::Dormant;

/// What a counted coin's note is made from again, when the wallet makes it a note it can pay
/// with (`Wallet::wake_question`): the coinbase transaction and the output that pay it, and
/// which of the wallet's addresses they pay
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub transaction_id: Hash,
    pub output: u32,
    pub diversifier: [u8; 11],
}

/// The block rewards a wallet has yet to find: those of a long stretch of chain it passed over
/// (`Wallet::read_rewards_from_book`). The stretch's payments it has, and its tree is the
/// chain's; the rewards it takes from the node's book from the newest down, while it is open.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    /// The stretch: after this block
    pub low: Hash,
    /// up to this one
    pub high: Hash,
    /// The chunks of the book from this one up are read. `None`: none yet.
    pub read_from: Option<u64>,
    /// How many addresses the book has for the stretch, once the node has said, and how many
    /// of them the wallet has held against its key
    pub addresses: Option<u64>,
    pub held: u64,
    /// The private payments the wallet has applied since `low`, and for every nullifier they
    /// showed which of them it was: a reward found now that one of them spent is not counted,
    /// and that payment's line of the history is set right
    pub payments: Vec<OwedPayment>,
    pub spent: HashMap<[u8; 32], u32>,
}

/// A private payment the wallet applied while it owed itself rewards ([`Owed`]): what tells its
/// line of the history, once a reward is found that it spent
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedPayment {
    pub transaction_id: TransactionId,
    pub time: u64,
    pub daa_score: u64,
    /// What the coin's pool lost to it
    pub left_pool: i64,
    /// How many of its notes are the wallet's
    pub own_notes: u32,
    /// It has no public output
    pub plain: bool,
}

impl Owed {
    /// How much of the stretch's rewards is found: nothing at 0, all at 1
    pub fn part(&self) -> f64 {
        match self.addresses {
            Some(addresses) if addresses > 0 => (self.held as f64 / addresses as f64).min(1.0),
            Some(_) => 1.0,
            None => 0.0,
        }
    }
}

/// How many counted coins the wallet keeps what makes them notes again for: the ones worth the
/// most. The others it asks the node's book for, a chunk for each.
const MADE_KEPT: usize = 50_000;

/// A shielded note this wallet can spend, in plain serializable parts
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwnedNote {
    pub recipient: Vec<u8>,
    pub value: u64,
    pub rho: [u8; 32],
    pub rseed: [u8; 32],
    /// Index of its commitment in the note commitment tree
    pub position: u64,
    pub nullifier: [u8; 32],
}

impl OwnedNote {
    pub fn to_note(&self) -> Option<orchard::Note> {
        let recipient = Option::from(orchard::Address::from_raw_address_bytes(self.recipient.as_slice().try_into().ok()?))?;
        let rho = Option::from(Rho::from_bytes(&self.rho))?;
        let rseed = Option::from(RandomSeed::from_bytes(self.rseed, &rho))?;
        Option::from(orchard::Note::from_parts(recipient, NoteValue::from_raw(self.value), rho, rseed, pool_version().note_version()))
    }
}

/// A mining reward in the wallet's history. A state saved before payments were kept apart (see
/// [`Payment`]) also has its payments among these.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Activity {
    pub transaction_id: TransactionId,
    /// Milliseconds since the Unix epoch, from the accepting block
    pub time: u64,
    pub daa_score: u64,
    pub is_coinbase: bool,
    /// Change of the public balance, in sompi
    pub public: i64,
    /// Change of the private balance, in sompi
    pub private: i64,
}

/// A line of the wallet's history that is not a mining reward
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payment {
    pub transaction_id: TransactionId,
    /// Milliseconds since the Unix epoch, from the accepting block
    pub time: u64,
    pub daa_score: u64,
    /// Change of the public balance, in sompi
    pub public: i64,
    /// Change of the private balance, in sompi
    pub private: i64,
    /// Whether nothing left the wallet but the fee: the wallet turning pieces of its private
    /// balance into one
    pub combining: bool,
}

impl From<Activity> for Payment {
    fn from(line: Activity) -> Self {
        let Activity { transaction_id, time, daa_score, public, private, .. } = line;
        // What a line of before was is no longer known
        Self { transaction_id, time, daa_score, public, private, combining: false }
    }
}

/// What a line of the history was
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Sent,
    SentPrivately,
    Received,
    ReceivedPrivately,
    MovedToPrivate,
    MovedToPublic,
    Mined,
    Combined,
    /// A trade in a token's market: tokens for coins, or coins for tokens
    Swapped,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Sent,
        Kind::SentPrivately,
        Kind::Received,
        Kind::ReceivedPrivately,
        Kind::MovedToPrivate,
        Kind::MovedToPublic,
        Kind::Mined,
        Kind::Combined,
        Kind::Swapped,
    ];

    /// The name the screens ask for it by
    pub fn name(self) -> &'static str {
        match self {
            Kind::Sent => "sent",
            Kind::SentPrivately => "sent_privately",
            Kind::Received => "received",
            Kind::ReceivedPrivately => "received_privately",
            Kind::MovedToPrivate => "moved_to_private",
            Kind::MovedToPublic => "moved_to_public",
            Kind::Mined => "mined",
            Kind::Combined => "combined",
            Kind::Swapped => "swapped",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// What happened, in the words shown on screen
    pub fn words(self) -> &'static str {
        match self {
            Kind::Sent => "Sent",
            Kind::SentPrivately => "Sent privately",
            Kind::Received => "Received",
            Kind::ReceivedPrivately => "Received privately",
            Kind::MovedToPrivate => "Moved to private",
            Kind::MovedToPublic => "Moved to public",
            Kind::Mined => "Mined",
            Kind::Combined => "Combined",
            Kind::Swapped => "Swapped",
        }
    }

    /// Which way the coins went: "in", "out", "move" between the wallet's own balances, or
    /// "swap" for one thing in and another out
    pub fn direction(self) -> &'static str {
        match self {
            Kind::Received | Kind::ReceivedPrivately | Kind::Mined => "in",
            Kind::Sent | Kind::SentPrivately | Kind::Combined => "out",
            Kind::MovedToPrivate | Kind::MovedToPublic => "move",
            Kind::Swapped => "swap",
        }
    }
}

/// A line of the history as it is shown, whichever list it is kept in
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub transaction_id: TransactionId,
    /// Milliseconds since the Unix epoch, from the accepting block
    pub time: u64,
    pub daa_score: u64,
    pub kind: Kind,
    /// The amount the line is about, in sompi: what arrived, what left with its fee, what was moved,
    /// and for a combining the fee
    pub amount: u64,
    /// Whether that is an amount of the private balance
    pub private: bool,
    /// The token the line is about, where it is about one: `amount` is then of that token, in its
    /// smallest unit
    pub token: Option<Hash>,
    /// For a trade ([`Kind::Swapped`]): how the transaction changed the wallet's coins, in sompi.
    /// Negative for a buy, which paid coins for the tokens; positive for a sale.
    pub coins: Option<i64>,
}

impl Line {
    fn new(
        transaction_id: TransactionId,
        time: u64,
        daa_score: u64,
        public: i64,
        private: i64,
        is_coinbase: bool,
        combining: bool,
    ) -> Self {
        let (kind, amount, is_private) = match () {
            // A reward is paid into the private balance (older test chains paid the public one)
            _ if is_coinbase => (Kind::Mined, public.saturating_add(private), private > 0),
            _ if combining => (Kind::Combined, private, true),
            _ if public < 0 && private > 0 => (Kind::MovedToPrivate, private, true),
            _ if private < 0 && public > 0 => (Kind::MovedToPublic, public, false),
            _ if private > 0 => (Kind::ReceivedPrivately, private, true),
            _ if private < 0 => (Kind::SentPrivately, private, true),
            _ if public > 0 => (Kind::Received, public, false),
            _ => (Kind::Sent, public, false),
        };
        Self { transaction_id, time, daa_score, kind, amount: amount.unsigned_abs(), private: is_private, token: None, coins: None }
    }

    /// What one transaction did with a token. `coins`: how the same transaction changed the
    /// wallet's coins, where it did. Tokens one way and coins the other is a trade; coins the
    /// same way are the fee and what sits under a holding, and are not said.
    fn of_token(line: &TokenActivity, coins: Option<i64>) -> Self {
        let mut made = Self::new(line.transaction_id, line.time, line.daa_score, line.public, line.private, false, false);
        made.token = Some(line.token);
        let net = line.public.saturating_add(line.private);
        if let Some(coins) = coins.filter(|coins| (net > 0 && *coins < 0) || (net < 0 && *coins > 0)) {
            made.kind = Kind::Swapped;
            made.amount = net.unsigned_abs();
            made.private = false;
            made.coins = Some(coins);
        }
        made
    }
}

/// The amounts of a line as they are shown, in whole coins or whole tokens
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// What the line is about. For a trade: what came to the wallet.
    pub amount: String,
    /// The ticker of the token that is an amount of; `None` for the coin
    pub asset: Option<String>,
    /// For a trade: what was paid for it, and the ticker of the token that is of (`None`: the coin)
    pub paid: Option<(String, Option<String>)>,
}

impl From<&Activity> for Line {
    fn from(line: &Activity) -> Self {
        Self::new(line.transaction_id, line.time, line.daa_score, line.public, line.private, line.is_coinbase, false)
    }
}

impl From<&Payment> for Line {
    fn from(line: &Payment) -> Self {
        Self::new(line.transaction_id, line.time, line.daa_score, line.public, line.private, false, line.combining)
    }
}

/// A part of the state that came after wallets were already saving theirs. A saved state is the
/// fields of [`State`] one after another, and one saved before this part existed ends where it would
/// start: read back, the part is then as it is for a wallet that has read nothing. So it has to be
/// the last field, and the next part to come goes after it.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct Added<T>(pub T);

impl<'de, T: Deserialize<'de> + Default> Deserialize<'de> for Added<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(T::deserialize(deserializer).unwrap_or_default()))
    }
}

impl<T> Deref for Added<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Added<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// The last chain block applied, and its DAA score
    pub cursor: Option<Hash>,
    pub daa_score: u64,
    pub utxos: HashMap<TransactionOutpoint, Utxo>,
    /// The wallet's unspent notes, by the nullifier that spending them reveals
    pub notes: HashMap<[u8; 32], OwnedNote>,
    /// The note commitment tree: its right edge, and what the wallet's own notes need to be proven
    /// in it. Block rewards add ten leaves a second, so the wallet does not keep the leaves. A spend
    /// is proven against the tree as of the newest anchor; the chain records one when it accepts a
    /// private transaction and otherwise every ten seconds or so, and a note past it has to wait.
    pub tree: NoteTree,
    /// The newest mining rewards of the wallet's history, oldest first. What else the history holds
    /// is in `payments`; read both through [`State::lines`].
    pub activity: Vec<Activity>,
    /// Index of the receive address the wallet currently shows. Earlier ones keep working.
    pub receive_index: u32,
    /// Whether the wallet began reading after the first block, because the node had dropped the
    /// blocks before. It then took the tree as it was at that block, so it proves spends like any
    /// other wallet, and read its public funds of before from the node's index. What it does not
    /// see is private funds paid before that block.
    pub partial: bool,
    /// The highest receive address index that was ever paid. Tells a wallet restored from its phrase
    /// how far its addresses were handed out, and limits how far ahead of it new ones are.
    pub paid_receive_index: Option<u32>,
    /// Index of the private address the wallet currently shows. Earlier ones keep working.
    pub private_index: u32,
    /// Blue score of the last chain block applied
    pub blue_score: u64,
    /// The hash-based keys of the wallet's public addresses, as they were made from the phrase.
    /// Not read from the chain, and kept when the chain is read again: making them is the slow
    /// part of opening a wallet. See `Wallet::watch_addresses` for what they are trusted with.
    pub hash_based_keys: HashMap<KeyPath, HashBasedKey>,
    /// The newest lines of the wallet's history that are not mining rewards, oldest first
    pub payments: Added<Vec<Payment>>,
    /// What the wallet knows of tokens (see [`Tokens`]). It came after `payments`, which wallets
    /// already save, so it stays after it.
    pub tokens: Added<Tokens>,
    /// The mined coins the wallet only counts (see [`Dormant`]). It came after `tokens`.
    pub dormant: Added<Dormant>,
    /// The block rewards the wallet has yet to find (see [`Owed`]). It came after `dormant`.
    pub owed: Added<Option<Owed>>,
    /// For the counted coins found in a node's book: what makes them notes again (see [`Made`]),
    /// by nullifier. It came after `owed`.
    pub made: Added<HashMap<[u8; 32], Made>>,
    /// The notes on the wallet's private payments (see [`crate::memo`]). It came after `made`.
    pub memos: Added<Memos>,
}

/// A state as the bytes a wallet saves, with the coins it only counts held beside them and not
/// in them: what a wallet puts aside to go back to (`crate::earlier`), and what an app writes
/// down of it. The coins share the memory of the wallet's own (see `crate::counted`), so a
/// wallet that counts millions keeps its earlier states for little more than they differ by.
/// Written out ([`Kept::bytes`]), it is the state as any wallet saves it.
#[derive(Debug)]
pub struct Kept {
    /// What is saved ahead of the counted coins, and after them
    head: Vec<u8>,
    tail: Vec<u8>,
    counted: Dormant,
}

/// The counted coins of a state that has none, as they are saved
const NONE_COUNTED: [u8; 16] = [0; 16];

impl Kept {
    pub(crate) fn of(state: &State) -> Option<Self> {
        /// The fields of a state ahead of `dormant`, in their order
        #[derive(Serialize)]
        struct Head<'a> {
            cursor: &'a Option<Hash>,
            daa_score: &'a u64,
            utxos: &'a HashMap<TransactionOutpoint, Utxo>,
            notes: &'a HashMap<[u8; 32], OwnedNote>,
            tree: &'a NoteTree,
            activity: &'a Vec<Activity>,
            receive_index: &'a u32,
            partial: &'a bool,
            paid_receive_index: &'a Option<u32>,
            private_index: &'a u32,
            blue_score: &'a u64,
            hash_based_keys: &'a HashMap<KeyPath, HashBasedKey>,
            payments: &'a Added<Vec<Payment>>,
            tokens: &'a Added<Tokens>,
        }
        /// And the ones after it
        #[derive(Serialize)]
        struct Tail<'a> {
            owed: &'a Added<Option<Owed>>,
            made: &'a Added<HashMap<[u8; 32], Made>>,
            memos: &'a Added<Memos>,
        }
        // Every field by its name: a field added to the state does not compile here until it
        // is in one of the two
        let State {
            cursor,
            daa_score,
            utxos,
            notes,
            tree,
            activity,
            receive_index,
            partial,
            paid_receive_index,
            private_index,
            blue_score,
            hash_based_keys,
            payments,
            tokens,
            dormant,
            owed,
            made,
            memos,
        } = state;
        let head = Head {
            cursor,
            daa_score,
            utxos,
            notes,
            tree,
            activity,
            receive_index,
            partial,
            paid_receive_index,
            private_index,
            blue_score,
            hash_based_keys,
            payments,
            tokens,
        };
        Some(Self { head: bincode::serialize(&head).ok()?, tail: bincode::serialize(&Tail { owed, made, memos }).ok()?, counted: dormant.aside() })
    }

    /// How many bytes it is, written out
    pub fn len(&self) -> usize {
        self.head.len() + NONE_COUNTED.len() + self.counted.len() * crate::counted::COIN_BYTES + self.tail.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// Writes it out after what `into` holds: the state as a wallet saves it
    pub fn write(&self, into: &mut Vec<u8>) -> bool {
        into.reserve(self.len());
        into.extend_from_slice(&self.head);
        if bincode::serialize_into(&mut *into, &self.counted).is_err() {
            return false;
        }
        into.extend_from_slice(&self.tail);
        true
    }

    /// The state as a wallet saves it
    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.write(&mut bytes);
        bytes
    }

    /// The state it is
    pub(crate) fn state(&self) -> Option<State> {
        use std::io::Read;
        let saved = self.head.as_slice().chain(NONE_COUNTED.as_slice()).chain(self.tail.as_slice());
        let mut state: State = bincode::deserialize_from(saved).ok()?;
        state.dormant.0 = self.counted.aside();
        Some(state)
    }

    /// From a state as a wallet saved it. Its counted coins use the memory of `beside`'s
    /// wherever the two hold the same: what an app wrote down of a wallet is, but for the
    /// coins found and spent since, what the wallet holds.
    pub fn read(saved: &[u8], beside: &State) -> Option<Self> {
        let mut state: State = bincode::deserialize(saved).ok()?;
        state.dormant.share_with(&beside.dormant);
        Self::of(&state)
    }
}

impl State {
    /// The wallet's history, newest first: its mining rewards and its payments as one list
    pub fn lines(&self) -> impl Iterator<Item = Line> + '_ {
        let mut rewards = self.activity.iter().rev().peekable();
        let mut payments = self.payments.iter().rev().peekable();
        std::iter::from_fn(move || {
            // A block's reward is accepted ahead of its payments
            let reward_is_newer = match (rewards.peek(), payments.peek()) {
                (Some(reward), Some(payment)) => reward.daa_score > payment.daa_score,
                (reward, _) => reward.is_some(),
            };
            if reward_is_newer { rewards.next().map(Line::from) } else { payments.next().map(Line::from) }
        })
    }

    /// The wallet's whole history, newest first: what [`State::lines`] lists, and what the wallet
    /// did with tokens. A transaction that moved a token is one line, of that token: the coins it
    /// moved as well are its fee and what sits under a holding, or for a trade the coins of the
    /// trade, which the line says ([`Line::coins`]).
    pub fn lines_with_tokens(&self) -> impl Iterator<Item = Line> + '_ {
        let of_tokens: HashSet<TransactionId> = self.tokens.activity.iter().map(|line| line.transaction_id).collect();
        // How each of those transactions changed the wallet's coins, where it did
        let coins: HashMap<TransactionId, i64> = self
            .payments
            .iter()
            .filter(|payment| of_tokens.contains(&payment.transaction_id))
            .map(|payment| (payment.transaction_id, payment.public.saturating_add(payment.private)))
            .collect();
        let mut tokens = self.tokens.activity.iter().rev().peekable();
        // A reward moves no token
        let mut others = self.lines().filter(move |line| line.kind == Kind::Mined || !of_tokens.contains(&line.transaction_id)).peekable();
        std::iter::from_fn(move || {
            let token_is_newer = match (tokens.peek(), others.peek()) {
                (Some(token), Some(other)) => token.daa_score >= other.daa_score,
                (token, _) => token.is_some(),
            };
            if token_is_newer {
                tokens.next().map(|line| Line::of_token(line, coins.get(&line.transaction_id).copied()))
            } else {
                others.next()
            }
        })
    }

    /// A line's amounts as text, each with what it is of: a token by the ticker the wallet knows
    /// it by. A buy came to tokens and paid coins; a sale came to coins and paid tokens.
    pub fn shown(&self, line: &Line) -> Shown {
        let Some(id) = line.token else { return Shown { amount: crate::format_amount(line.amount), asset: None, paid: None } };
        let (ticker, tokens) = match self.tokens.known.get(&id) {
            Some(descriptor) => (descriptor.ticker.clone(), descriptor.format(line.amount)),
            // A token the wallet no longer knows anything of: by the start of its id, in its smallest unit
            None => (id.to_string().chars().take(6).collect(), line.amount.to_string()),
        };
        match line.coins {
            Some(coins) if coins > 0 => {
                Shown { amount: crate::format_amount(coins.unsigned_abs()), asset: None, paid: Some((tokens, Some(ticker))) }
            }
            Some(coins) => Shown { amount: tokens, asset: Some(ticker), paid: Some((crate::format_amount(coins.unsigned_abs()), None)) },
            None => Shown { amount: tokens, asset: Some(ticker), paid: None },
        }
    }

    /// The newest `limit` lines of the whole history that are of one of `kinds` (of any kind, if
    /// none is named), and whether the history holds more of them
    pub fn history(&self, kinds: &[Kind], limit: usize) -> (Vec<Line>, bool) {
        Self::newest(self.lines_with_tokens(), kinds, limit)
    }

    fn newest(lines: impl Iterator<Item = Line>, kinds: &[Kind], limit: usize) -> (Vec<Line>, bool) {
        let mut wanted = lines.filter(|line| kinds.is_empty() || kinds.contains(&line.kind));
        let lines: Vec<Line> = wanted.by_ref().take(limit).collect();
        let more = wanted.next().is_some();
        (lines, more)
    }

    /// The same, asked by the names of the kinds. A name this wallet does not know is a kind it has
    /// no lines of.
    pub fn history_named(&self, names: &[String], limit: usize) -> (Vec<Line>, bool) {
        let kinds: Vec<Kind> = names.iter().filter_map(|name| Kind::named(name)).collect();
        if kinds.is_empty() && !names.is_empty() {
            return (Vec::new(), false);
        }
        self.history(&kinds, limit)
    }

    /// The newest `limit` payments of coins: the lines that are neither mining rewards nor the
    /// wallet's own combinings, which a wallet that mines makes without end. What a transaction
    /// did with a token is not in them: a payment of a token is here by the coins it moved.
    pub fn recent_payments(&self, limit: usize) -> Vec<Line> {
        let kinds: Vec<Kind> = Kind::ALL.into_iter().filter(|kind| !matches!(kind, Kind::Mined | Kind::Combined)).collect();
        Self::newest(self.lines(), &kinds, limit).0
    }

    /// Counts the rewards found in a node's book (`crate::book`) for a stretch of chain the
    /// wallet passes over, before the stretch's payments are applied: one of them that a
    /// payment of the stretch spends leaves again with that payment. In the tree's order. Each
    /// is in the history as it is when its block is read.
    pub(crate) fn count_rewards(&mut self, found: &[crate::book::Found]) {
        self.count_unspent(found, None);
    }

    /// Counts rewards found in a node's book for a stretch the wallet passed over before
    /// ([`Owed`]): the ones no payment it has applied since has spent. Returns whether
    /// anything changed.
    pub(crate) fn count_owed(&mut self, found: &[crate::book::Found]) -> bool {
        let Some(owed) = self.owed.0.take() else { return false };
        let changed = self.count_unspent(found, Some(&owed));
        self.owed.0 = Some(owed);
        if changed {
            self.order_rewards();
        }
        changed
    }

    /// `spent`: for rewards of a stretch whose payments were applied before, the nullifiers
    /// those payments showed
    fn count_unspent(&mut self, found: &[crate::book::Found], spent: Option<&Owed>) -> bool {
        let (mut changed, mut paid) = (false, false);
        // Found a second time (the wallet went back to a state of before): in the history already
        let lines: HashSet<TransactionId> = match spent {
            Some(_) => self.activity.iter().filter(|line| line.is_coinbase).map(|line| line.transaction_id).collect(),
            None => HashSet::new(),
        };
        for found in found {
            if self.notes.contains_key(&found.nullifier) || self.dormant.value_of(&found.nullifier).is_some() {
                continue;
            }
            let spent_by = spent.and_then(|owed| owed.payments.get(*owed.spent.get(&found.nullifier)? as usize));
            if let Some(payment) = spent_by {
                // The first time it is found: a line that says it was mined is yet to come
                if !lines.contains(&found.transaction_id) {
                    self.spent_before(payment, found.value);
                    paid = true;
                }
            } else {
                changed = true;
                self.dormant.add(found.nullifier, found.position, found.value);
                let made = Made { transaction_id: found.transaction_id, output: found.output, diversifier: found.diversifier };
                self.made.insert(found.nullifier, made);
            }
            if lines.contains(&found.transaction_id) {
                continue;
            }
            changed = true;
            let private = i64::try_from(found.value).unwrap_or(i64::MAX);
            match self.activity.last_mut().filter(|line| line.is_coinbase && line.transaction_id == found.transaction_id) {
                // A coinbase transaction that pays the wallet twice is one line
                Some(line) => line.private = line.private.saturating_add(private),
                None => self.activity.push(Activity {
                    transaction_id: found.transaction_id,
                    time: found.time,
                    daa_score: found.daa_score,
                    is_coinbase: true,
                    public: 0,
                    private,
                }),
            }
        }
        if changed {
            self.keep_made();
        }
        if paid {
            self.trim_history(true);
        }
        changed
    }

    /// Sets right the line of a payment that the wallet applied before it knew a coin the
    /// payment spent, a reward of its own found since: the payment took that much more from the
    /// private balance than the line says. A payment that left the wallet nothing it knew then
    /// has no line yet.
    fn spent_before(&mut self, payment: &OwedPayment, value: u64) {
        let at = match self.payments.iter().rposition(|line| line.transaction_id == payment.transaction_id) {
            Some(at) => at,
            None => {
                // In the chain's order, after the lines of its block that are there
                let at = self.payments.partition_point(|line| line.daa_score <= payment.daa_score);
                let OwedPayment { transaction_id, time, daa_score, .. } = *payment;
                self.payments.insert(at, Payment { transaction_id, time, daa_score, public: 0, private: 0, combining: false });
                at
            }
        };
        let line = &mut self.payments[at];
        line.private = line.private.saturating_sub_unsigned(value);
        // As `apply_transaction` tells a combining
        let fee_only = payment.left_pool > 0 && payment.left_pool == line.private.saturating_neg();
        line.combining = line.public == 0 && line.private < 0 && fee_only && payment.own_notes == 1 && payment.plain;
        if line.public == 0 && line.private == 0 {
            self.payments.remove(at);
        }
    }

    /// Keeps what makes counted coins notes again for the coins that are still counted, and of
    /// those for the ones worth the most
    pub(crate) fn keep_made(&mut self) {
        let dormant = &self.dormant;
        self.made.retain(|nullifier, _| dormant.value_of(nullifier).is_some());
        if self.made.len() > MADE_KEPT {
            let mut worth: Vec<(u64, [u8; 32])> = self.made.keys().map(|nullifier| (dormant.value_of(nullifier).unwrap_or(0), *nullifier)).collect();
            worth.sort_unstable_by(|a, b| b.cmp(a));
            for (_, nullifier) in worth.into_iter().skip(MADE_KEPT) {
                self.made.remove(&nullifier);
            }
        }
    }

    /// Puts the rewards of the history in the chain's order, after a stretch whose rewards
    /// came from the book ahead of its blocks, and drops the oldest past what is kept
    pub(crate) fn order_rewards(&mut self) {
        // The sort keeps lines of one block in their order
        self.activity.sort_by_key(|line| line.daa_score);
        self.trim_history(false);
    }

    /// Turns the notes past the `most` that are worth the most into coins the wallet only counts
    /// (see [`Dormant`]): what a wallet does that kept a note for every block it mined and now
    /// keeps so many. Of notes worth the same the older stay notes. A note in `kept` stays one
    /// whatever it is worth: a payment on its way spends it. What the wallet holds is the same to
    /// the coin, the tree is the same tree, and the paths of the notes that stay are untouched.
    /// Returns how many were turned.
    pub(crate) fn count_past(&mut self, most: usize, kept: impl Fn(&[u8; 32]) -> bool) -> usize {
        if self.notes.len() <= most {
            return 0;
        }
        let mut order: Vec<(u64, u64, [u8; 32])> = self.notes.values().map(|note| (note.value, note.position, note.nullifier)).collect();
        order.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut turned = 0usize;
        for (value, position, nullifier) in order.into_iter().skip(most).filter(|(.., nullifier)| !kept(nullifier)) {
            self.notes.remove(&nullifier);
            self.tree.forget(position);
            self.dormant.add(nullifier, position, value);
            turned = turned.saturating_add(1);
        }
        // What they took is given back, or a wallet of many notes stays as heavy as it was
        self.notes.shrink_to_fit();
        self.tree.shrink();
        turned
    }

    /// Keeps the history to its sizes. `paid` says that a payment was just added.
    fn trim_history(&mut self, paid: bool) {
        if self.activity.len() > ACTIVITY_KEPT.saturating_mul(2) {
            // A state of before payments were kept apart has them among the rewards. They move over
            // before the oldest lines are dropped, and are not lost under the rewards.
            if self.activity.iter().any(|line| !line.is_coinbase) {
                let (rewards, old): (Vec<Activity>, Vec<Activity>) =
                    std::mem::take(&mut self.activity).into_iter().partition(|line| line.is_coinbase);
                self.activity = rewards;
                let mut payments: Vec<Payment> = old.into_iter().map(Payment::from).collect();
                payments.append(&mut self.payments);
                // The sort keeps lines of one block in their order
                payments.sort_by_key(|payment| payment.daa_score);
                *self.payments = payments;
                self.trim_payments();
            }
            if self.activity.len() > ACTIVITY_KEPT.saturating_mul(2) {
                self.activity.drain(..self.activity.len().saturating_sub(ACTIVITY_KEPT));
            }
        }
        if paid {
            self.trim_payments();
        }
    }

    fn trim_payments(&mut self) {
        for (combining, kept) in [(false, PAYMENTS_KEPT), (true, COMBININGS_KEPT)] {
            let count = self.payments.iter().filter(|payment| payment.combining == combining).count();
            if count > kept.saturating_mul(2) {
                let mut dropped = count.saturating_sub(kept);
                self.payments.retain(|payment| {
                    let drop = payment.combining == combining && dropped > 0;
                    dropped = dropped.saturating_sub(usize::from(drop));
                    !drop
                });
            }
        }
    }
}

/// A block reward as the wallet needs it: its note, the nullifier of a note that is the wallet's,
/// and the note's commitment. The nullifier is made here and not while the block is applied: it
/// takes several times as long as everything else a reward costs there, and a wallet that mines
/// owns a reward in a great many blocks.
///
/// For a reward that is the wallet's: the note and its nullifier. For any reward: the commitment.
type Reward = Option<(Option<(orchard::Note, [u8; 32])>, [u8; 32])>;

/// The rewards of coinbase transactions, by transaction and output. Making a reward's note takes
/// most of a millisecond and every block pays one, so the wallet makes those of a stretch of chain
/// ahead of applying it, on all cores.
///
/// And with them what the stretch's leaves make of the tree's inner nodes ([`Rewards::with_tree`]):
/// the other thing that every block costs.
///
/// Where the stretch is one the wallet passes over what holds nothing for it
/// (`kaspa_consensus_core::wallet_skip`), its private payments are read ahead as well
/// ([`Rewards::with_payments`]), and the blocks of which the wallet adds no leaf are told apart
/// ([`Rewards::pass`]).
#[derive(Default)]
pub(crate) struct Rewards {
    made: HashMap<(TransactionId, u32), Reward>,
    parents: Parents,
    /// The private payments that were read ahead, by transaction
    paid: HashMap<TransactionId, Paid>,
    /// The tree after a chain block that adds no leaf of the wallet's, as the node gave it
    passed: HashMap<Hash, WalletSkipTree>,
    /// How many notes the wallet keeps before a reward of its own is only counted (see
    /// [`Dormant`]). `None`: every reward is kept as a note.
    pub(crate) awake_at_most: Option<usize>,
    /// The nullifiers of the private payments that were applied with these rewards, where the
    /// wallet asked for them (`Wallet::keep_spends`)
    pub(crate) spent: Option<Mutex<Vec<[u8; 32]>>>,
    /// The private payments that were applied with these rewards, each with the nullifiers it
    /// showed, where the wallet owes itself rewards ([`Owed`])
    pub(crate) owed: Option<Mutex<Vec<(OwedPayment, Vec<[u8; 32]>)>>>,
}

/// A private payment as the wallet reads it: what it spends, the leaves it adds to the tree, and
/// which of those are notes of the wallet's
pub(crate) struct Paid {
    /// What the coin's pool lost to it
    left_pool: i64,
    nullifiers: Vec<[u8; 32]>,
    commitments: Vec<[u8; 32]>,
    /// The outputs that are notes of the wallet's, by action: the note and the address it was sent to
    own: HashMap<usize, (orchard::Note, orchard::Address)>,
}

/// How many outputs are held against the wallet's keys at a time. They share work, and a batch
/// goes to one core: small enough that every core gets some of a stretch's.
const READ_AT_A_TIME: usize = 64;

impl Paid {
    /// What finds the notes of these actions. `None` for bytes consensus would not have taken.
    fn outputs(actions: &[ShortAction]) -> Option<Vec<scan::Output>> {
        actions.iter().map(|action| scan::output(action.nullifier, action.commitment, action.ephemeral_key, action.note)).collect()
    }

    fn new(
        left_pool: i64,
        actions: &[ShortAction],
        read: impl IntoIterator<Item = Option<(orchard::Note, orchard::Address)>>,
    ) -> Self {
        Self {
            left_pool,
            nullifiers: actions.iter().map(|action| *action.nullifier).collect(),
            commitments: actions.iter().map(|action| *action.commitment).collect(),
            own: read.into_iter().enumerate().filter_map(|(action, read)| Some((action, read?))).collect(),
        }
    }

    /// A payment as a transaction carries it
    fn of_whole(payload: &ShieldedPayload, keys: &Keys) -> Option<Self> {
        let actions: Vec<ShortAction> = ShortAction::of_whole(payload.actions()).collect();
        let read = scan::read(&keys.incoming_viewing_keys(), &Self::outputs(&actions)?);
        Some(Self::new(payload.value_balance(), &actions, read))
    }
}

fn reward(transaction_id: TransactionId, index: u32, script: &[u8], amount: u64, keys: &Keys) -> Reward {
    // Consensus pays no reward it cannot make a note of
    let note = reward_note(transaction_id, index, script, amount)?;
    let own = keys.owns(&note.recipient()).then(|| (note, note.nullifier(&keys.viewing_key).to_bytes()));
    Some((own, ExtractedNoteCommitment::from(note.commitment()).to_bytes()))
}

/// The same for a reward whose commitment the node gave (see `kaspa_consensus_core::wallet_chain`).
/// The commitment is most of what a reward costs to make, and for a reward that is somebody
/// else's it is all the wallet needs. Whether a reward is the wallet's it tells by the address,
/// and one that is, it makes itself all the same: what the node gave has to be what it finds.
/// `Err` where it is not: the node is not to be believed, and the wallet reads without its help.
fn reward_given(
    transaction_id: TransactionId,
    index: u32,
    script: &[u8],
    amount: u64,
    keys: &Keys,
    leaf: [u8; 32],
) -> Result<Reward, ()> {
    if !reward_address(script).is_some_and(|address| keys.owns(&address)) {
        return Ok(Some((None, leaf)));
    }
    match reward(transaction_id, index, script, amount, keys) {
        Some((own, commitment)) if commitment == leaf => Ok(Some((own, commitment))),
        _ => Err(()),
    }
}

/// The block reward outputs of a stretch of transactions: coinbase transaction, output, script, amount
fn reward_outputs<'a>(
    transactions: impl Iterator<Item = &'a RpcOptionalTransaction>,
) -> Vec<(TransactionId, u32, &'a ScriptPublicKey, u64)> {
    transactions
        .filter(|transaction| transaction.subnetwork_id == Some(SUBNETWORK_ID_COINBASE))
        .filter_map(|transaction| Some((transaction.verbose_data.as_ref()?.transaction_id?, &transaction.outputs)))
        .flat_map(|(id, outputs)| outputs.iter().enumerate().map(move |(index, output)| (id, index, output)))
        .filter_map(|(id, index, output)| Some((id, u32::try_from(index).ok()?, output.script_public_key.as_ref()?, output.value?)))
        .filter(|(_, _, script_public_key, _)| is_shielded_reward(script_public_key))
        .collect()
}

impl Rewards {
    pub(crate) fn of<'a>(transactions: impl Iterator<Item = &'a RpcOptionalTransaction>, keys: &Keys) -> Self {
        let made = reward_outputs(transactions)
            .par_iter()
            .map(|&(id, index, script_public_key, amount)| ((id, index), reward(id, index, script_public_key.script(), amount, keys)))
            .collect();
        Self { made, ..Default::default() }
    }

    /// Makes ahead, on all cores, the inner nodes that the leaves of `transactions` (the stretch
    /// these rewards are of, in the order it is applied) add to `tree`: a leaf for every reward,
    /// and for every output of a private transaction.
    pub(crate) fn with_tree<'a>(mut self, tree: &NoteTree, transactions: impl Iterator<Item = &'a RpcOptionalTransaction>) -> Self {
        let mut leaves = vec![];
        for transaction in transactions {
            let (Some(id), Some(subnetwork_id)) = (transaction.verbose_data.as_ref().and_then(|data| data.transaction_id), transaction.subnetwork_id)
            else {
                break;
            };
            if subnetwork_id == SUBNETWORK_ID_COINBASE {
                let outputs = (0u32..).zip(&transaction.outputs);
                leaves.extend(outputs.filter_map(|(index, _)| Some(self.made.get(&(id, index))?.as_ref()?.1)));
            } else if let Some(payload) = transaction.payload.as_ref() {
                let bundles = payload_bundles(&subnetwork_id, payload).unwrap_or_default();
                if let Some(bundle) = bundles.iter().find(|bundle| bundle.is_coin()) {
                    leaves.extend(bundle.payload.commitments().copied());
                }
            }
        }
        self.parents = tree.parents_of(&leaves);
        self
    }

    /// The same where the node gave the rewards' commitments, by coinbase transaction and output.
    /// A reward it gave none for is made as ever. `None` where a commitment it gave for a reward
    /// of this wallet is not the reward's.
    pub(crate) fn of_given<'a>(
        transactions: impl Iterator<Item = &'a RpcOptionalTransaction>,
        keys: &Keys,
        leaves: &HashMap<(TransactionId, u32), [u8; 32]>,
    ) -> Option<Self> {
        reward_outputs(transactions)
            .par_iter()
            .map(|&(id, index, script_public_key, amount)| {
                let made = match leaves.get(&(id, index)) {
                    Some(leaf) => reward_given(id, index, script_public_key.script(), amount, keys, *leaf).ok()?,
                    None => reward(id, index, script_public_key.script(), amount, keys),
                };
                Some(((id, index), made))
            })
            .collect::<Option<HashMap<_, _>>>()
            .map(|made| Self { made, ..Default::default() })
    }

    /// Reads ahead, on all cores, the private payments of `transactions`, which a node gave in
    /// the short form (`kaspa_consensus_core::wallet_skip::ShortPayment`): every one of them is
    /// held against the wallet's keys, which is nearly all that a payment costs the wallet.
    /// `None` where one of them is no such payment.
    pub(crate) fn with_payments<'a>(
        mut self,
        transactions: impl Iterator<Item = &'a RpcOptionalTransaction>,
        keys: &Keys,
    ) -> Option<Self> {
        let payments: Vec<(TransactionId, ShortPayment)> = transactions
            .filter(|transaction| transaction.subnetwork_id == Some(SUBNETWORK_ID_SHIELDED))
            .map(|transaction| {
                let id = transaction.verbose_data.as_ref()?.transaction_id?;
                Some((id, ShortPayment::parse(transaction.payload.as_ref()?)?))
            })
            .collect::<Option<_>>()?;
        // The outputs of them all, one after the other
        let actions: Vec<ShortAction> = payments.iter().flat_map(|(_, payment)| payment.actions()).collect();
        let outputs = Paid::outputs(&actions)?;
        let keys = keys.incoming_viewing_keys();
        let read: Vec<Vec<_>> = outputs.par_chunks(READ_AT_A_TIME).map(|outputs| scan::read(&keys, outputs)).collect();
        let mut read = read.into_iter().flatten();
        let mut actions = actions.as_slice();
        for (id, payment) in payments {
            let (own, rest) = actions.split_at(payment.actions().len());
            self.paid.insert(id, Paid::new(payment.value_balance(), own, read.by_ref().take(own.len())));
            actions = rest;
        }
        Some(self)
    }

    /// Whether a chain block of the stretch adds a leaf that is a note of the wallet's: a reward,
    /// or an output of a payment that was read ahead
    pub(crate) fn hold_a_note(&self, transactions: &[RpcOptionalTransaction]) -> bool {
        transactions.iter().any(|transaction| {
            // A transaction that moves the pools of tokens was not read ahead: whether a note of
            // its bundle for the coin's pool is the wallet's is seen when it is applied, with its leaves
            if transaction.subnetwork_id == Some(SUBNETWORK_ID_SHIELDED_POOLS) {
                return true;
            }
            let Some(id) = transaction.verbose_data.as_ref().and_then(|data| data.transaction_id) else { return true };
            let rewards =
                (0u32..).zip(&transaction.outputs).any(|(index, _)| matches!(self.made.get(&(id, index)), Some(Some((Some(_), _)))));
            rewards || self.paid.get(&id).is_some_and(|paid| !paid.own.is_empty())
        })
    }

    /// The wallet adds no leaf of the chain block `hash`: its tree is taken to `after`, the tree
    /// as the node says that block left it. Only for a block that holds no note of the wallet's
    /// ([`Self::hold_a_note`]).
    pub(crate) fn pass(&mut self, hash: Hash, after: WalletSkipTree) {
        self.passed.insert(hash, after);
    }
}

/// The wallet's scripts, to recognize its outputs by
pub(crate) type Scripts = HashMap<ScriptPublicKey, KeyPath>;

impl State {
    /// Applies the transactions accepted by one chain block, in the order consensus accepted them.
    /// Returns false if the node's answer lacks a field the wallet needs; the state is then
    /// half-updated and must be thrown away. `owners` is there on a network that has tokens: the
    /// wallet's addresses as the holdings of a token name them.
    pub(crate) fn apply_block(
        &mut self,
        header: &RpcOptionalHeader,
        transactions: &[RpcOptionalTransaction],
        keys: &Keys,
        scripts: &Scripts,
        owners: Option<&Owners>,
        rewards: &Rewards,
    ) -> bool {
        let (Some(hash), Some(daa_score), Some(time), Some(blue_score)) =
            (header.hash, header.daa_score, header.timestamp, header.blue_score)
        else {
            return false;
        };
        let leaves_before = self.tree.size();
        let payments_before = self.payments.len();
        let mut took_private_transaction = false;
        let mut token_pools = HashSet::new();
        // A block of which the wallet adds no leaf: none is a note of its own, and the node gave
        // the tree after it
        let after = rewards.passed.get(&hash);
        let mut leaves = 0u64;
        for transaction in transactions {
            let leaves = after.is_some().then_some(&mut leaves);
            match self.apply_transaction(transaction, daa_score, time, keys, scripts, owners, rewards, &mut token_pools, leaves) {
                Some(is_private) => took_private_transaction |= is_private,
                None => return false,
            }
        }
        if let Some(after) = after {
            // As many leaves as the block has, or the tree is not this block's
            if self.tree.size().checked_add(leaves) != Some(after.size)
                || self.tree.jump(after.size, &after.edge, &after.roots).is_none()
            {
                return false;
            }
        }
        // The pool of a token gets an anchor from every chain block in which it took a bundle
        // (`seal_token_pool` in the node)
        self.tokens.set_anchors(&token_pools);
        // The rule by which consensus makes the tree root an anchor (`seal_shielded` in the node): at
        // a block that took a private transaction, and at the block that reaches the interval,
        // whether or not that one moved the tree itself (rewards that are added up enter the tree at
        // the block after a payout, and are anchored by the next block that reaches the interval).
        // The block before this one in the chain is its selected parent, so the difference of their
        // blue scores is the number of blue blocks it merged.
        let moved = self.tree.size() > leaves_before;
        let merged = blue_score.saturating_sub(self.blue_score);
        if (moved && took_private_transaction) || crosses_reward_anchor_interval(blue_score, merged) {
            self.tree.set_anchor();
        }
        self.trim_history(self.payments.len() > payments_before);
        self.cursor = Some(hash);
        self.daa_score = daa_score;
        self.blue_score = blue_score;
        true
    }

    /// Applies one accepted transaction. Returns whether it carries a bundle for the coin's own pool,
    /// or `None` if the node's answer lacks a field. The pools of tokens it carries a bundle for are
    /// added to `token_pools`.
    ///
    /// `passed`: the wallet adds no leaf of this block (`Rewards::pass`); the leaves the
    /// transaction has are counted there instead. `None` then for a transaction with a note of
    /// the wallet's, whose leaf it has to add.
    #[allow(clippy::too_many_arguments)]
    fn apply_transaction(
        &mut self,
        transaction: &RpcOptionalTransaction,
        daa_score: u64,
        time: u64,
        keys: &Keys,
        scripts: &Scripts,
        owners: Option<&Owners>,
        rewards: &Rewards,
        token_pools: &mut HashSet<Hash>,
        mut passed: Option<&mut u64>,
    ) -> Option<bool> {
        let transaction_id = transaction.verbose_data.as_ref()?.transaction_id?;
        let subnetwork_id = transaction.subnetwork_id?;
        let is_coinbase = subnetwork_id == SUBNETWORK_ID_COINBASE;
        let (mut public, mut private) = (0i64, 0i64);

        for input in &transaction.inputs {
            let outpoint = input.previous_outpoint.as_ref()?;
            let outpoint = TransactionOutpoint::new(outpoint.transaction_id?, outpoint.index?);
            if let Some(utxo) = self.utxos.remove(&outpoint) {
                public = public.checked_sub_unsigned(utxo.amount)?;
            }
        }

        for (index, output) in transaction.outputs.iter().enumerate() {
            let (amount, script_public_key) = (output.value?, output.script_public_key.clone()?);
            // A block reward: a note in the pool, made by every node from what the coinbase output
            // says. Whoever it is for, its commitment is the next leaf of the tree.
            if is_coinbase && is_shielded_reward(&script_public_key) {
                let index = u32::try_from(index).ok()?;
                let reward = match rewards.made.get(&(transaction_id, index)) {
                    Some(reward) => *reward,
                    None => reward(transaction_id, index, script_public_key.script(), amount, keys),
                };
                // No note, no leaf
                let Some((own, commitment)) = reward else { continue };
                // A wallet with this many notes only counts the next reward of its own: no path is kept for it
                let counted = own.is_some() && rewards.awake_at_most.is_some_and(|most| self.notes.len() >= most);
                let position = match passed.as_deref_mut() {
                    None => self.tree.append_with(&commitment, own.is_some() && !counted, &rewards.parents)?,
                    Some(passed) => {
                        *passed = passed.checked_add(1)?;
                        // A note of the wallet's has a place in the tree
                        own.is_none().then_some(0)?
                    }
                };
                if let Some((note, nullifier)) = own {
                    if counted {
                        self.dormant.add(nullifier, position, amount);
                    } else {
                        let recipient = note.recipient().to_raw_address_bytes().to_vec();
                        let (rho, rseed) = (note.rho().to_bytes(), *note.rseed().as_bytes());
                        self.notes.insert(nullifier, OwnedNote { recipient, value: amount, rho, rseed, position, nullifier });
                    }
                    private = private.checked_add_unsigned(amount)?;
                }
                continue;
            }
            if let Some(&path) = scripts.get(&script_public_key) {
                let outpoint = TransactionOutpoint::new(transaction_id, u32::try_from(index).ok()?);
                self.utxos.insert(outpoint, Utxo { amount, script_public_key, daa_score, is_coinbase, path });
                public = public.checked_add_unsigned(amount)?;
                if !path.change {
                    self.paid_receive_index = self.paid_receive_index.max(Some(path.index));
                }
            }
        }

        // The public side of tokens: the holdings this spends and the ones it makes
        let mut moved = Moved::default();
        if let Some(owners) = owners {
            let paid = self.tokens.apply_public(transaction, transaction_id, daa_score, time, owners, &mut moved)?;
            self.paid_receive_index = self.paid_receive_index.max(paid);
        }

        // The bundle for the coin's own pool: the whole payload of a private transaction, or one of the
        // list of a transaction that also moves the pools of tokens. Those hold no coins and their
        // notes are in trees of their own.
        let is_private = subnetwork_id == SUBNETWORK_ID_SHIELDED || subnetwork_id == SUBNETWORK_ID_SHIELDED_POOLS;
        // A payment that was read ahead of the stretch: the payload it came in is not looked at again
        let ahead = rewards.paid.get(&transaction_id);
        let bundles = match is_private && ahead.is_none() {
            // Consensus only accepts well-formed bundles
            true => payload_bundles(&subnetwork_id, transaction.payload.as_ref()?).ok()?,
            false => Default::default(),
        };
        let coin_bundle = bundles.iter().find(|bundle| bundle.is_coin()).copied();
        if owners.is_some() {
            for bundle in bundles.iter().filter(|bundle| !bundle.is_coin()) {
                // A wallet that began after the first block has not seen the notes of before
                if self.tokens.apply_bundle(bundle.pool, &bundle.payload, keys, !self.partial, &mut moved)? {
                    token_pools.insert(bundle.pool);
                }
            }
        }
        // Whether a token moved in a way that may have a note with it
        let token_may_say = moved.may_say();
        self.tokens.record(moved, transaction_id, time, daa_score);
        // What the coin's pool lost to this transaction: the fee of one that is private on both sides
        let mut left_pool = None;
        // The nullifiers it shows, for a wallet that owes itself rewards
        let mut shown = None;
        // How many of its notes are the wallet's
        let mut own_notes = 0usize;
        let read = match (ahead, coin_bundle) {
            (None, Some(bundle)) => Some(Paid::of_whole(&bundle.payload, keys)?),
            _ => None,
        };
        if let Some(paid) = ahead.or(read.as_ref()) {
            left_pool = Some(paid.left_pool);

            if let Some(spent) = &rewards.spent {
                spent.lock().expect("nothing fails with it held").extend(paid.nullifiers.iter().copied());
            }
            shown = rewards.owed.is_some().then(|| paid.nullifiers.clone());
            for nullifier in &paid.nullifiers {
                if let Some(note) = self.notes.remove(nullifier) {
                    self.tree.forget(note.position);
                    private = private.checked_sub_unsigned(note.value)?;
                } else if let Some(value) = self.dormant.spend(nullifier) {
                    private = private.checked_sub_unsigned(value)?;
                }
            }

            // Every output is a leaf, and the wallet's own are kept track of from here on
            for (action, commitment) in paid.commitments.iter().enumerate() {
                let own = paid.own.get(&action).copied();
                let position = match passed.as_deref_mut() {
                    None => self.tree.append_with(commitment, own.is_some(), &rewards.parents)?,
                    Some(passed) => {
                        *passed = passed.checked_add(1)?;
                        own.is_none().then_some(0)?
                    }
                };
                if let Some((note, recipient)) = own {
                    let (value, nullifier) = (note.value().inner(), note.nullifier(&keys.viewing_key).to_bytes());
                    let recipient = recipient.to_raw_address_bytes().to_vec();
                    let (rho, rseed) = (note.rho().to_bytes(), *note.rseed().as_bytes());
                    self.notes.insert(nullifier, OwnedNote { recipient, value, rho, rseed, position, nullifier });
                    private = private.checked_add_unsigned(value)?;
                    own_notes = own_notes.saturating_add(1);
                }
            }
        }

        if let (Some(owed), Some(shown), Some(left_pool)) = (&rewards.owed, shown, left_pool) {
            let plain = transaction.outputs.is_empty();
            let payment = OwedPayment { transaction_id, time, daa_score, left_pool, own_notes: own_notes as u32, plain };
            owed.lock().expect("nothing fails with it held").push((payment, shown));
        }
        let mut coins_may_say = false;
        if is_coinbase && (public != 0 || private != 0) {
            self.activity.push(Activity { transaction_id, time, daa_score, is_coinbase, public, private });
        } else if public != 0 || private != 0 {
            // A private transaction pays its fee out of the pool. Where that is all the wallet's
            // private balance lost, nothing public moved and what came back is one note, nobody was
            // paid: the wallet turned pieces into one. (A payment to an address of its own comes
            // back as two notes, the payment and the change, and stays a payment sent.)
            // "Nothing public moved" is the whole transaction's: a payment to somebody else's public
            // address also takes out of the pool exactly what the wallet's private balance loses,
            // and has a public output where a combining has none.
            let fee_only = left_pool.is_some_and(|fee| fee > 0 && fee == private.saturating_neg());
            let combining = public == 0 && private < 0 && fee_only && own_notes == 1 && transaction.outputs.is_empty();
            let payment = Payment { transaction_id, time, daa_score, public, private, combining };
            coins_may_say = memo::may_say(&payment, !transaction.outputs.is_empty());
            self.payments.push(payment);
        }
        // The note on a private payment of the wallet's, read from the whole payment. What the
        // node gave in the short form has none, and the wallet fetches it after (`crate::memo`).
        if (coins_may_say || token_may_say) && !bundles.is_empty() {
            if let Some(words) = memo::of_payment(&bundles, keys) {
                self.memos.keep(transaction_id, daa_score, words);
            }
        }
        // Whether the coin's pool took a bundle, which is what makes its new tree root an anchor
        Some(ahead.is_some() || coin_bundle.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reward(daa_score: u64) -> Activity {
        Activity {
            transaction_id: Hash::from_u64_word(daa_score),
            time: daa_score * 100,
            daa_score,
            is_coinbase: true,
            public: 0,
            private: 500,
        }
    }

    fn payment(daa_score: u64, public: i64, private: i64, combining: bool) -> Payment {
        Payment { transaction_id: Hash::from_u64_word(daa_score), time: daa_score * 100, daa_score, public, private, combining }
    }

    /// A state as a wallet that mines and pays has it: a reward with every block, and now and then
    /// a payment or a combining, added the way `apply_block` adds them
    fn mined(blocks: u64, pays: impl Fn(u64) -> Option<Payment>) -> State {
        let mut state = State::default();
        for block in 1..=blocks {
            state.activity.push(reward(block));
            let paid = pays(block);
            let was_paid = paid.is_some();
            state.payments.extend(paid);
            state.trim_history(was_paid);
        }
        state
    }

    /// Prints what reading a stretch of chain costs a wallet that mined every block of it. A
    /// measurement, not a test:
    /// `cargo test --release -p dahba-wallet reading_own_rewards_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, run by name"]
    fn reading_own_rewards_cost() {
        use kaspa_consensus_core::{network::NetworkType, shielded::reward_script};
        use kaspa_rpc_core::{RpcOptionalTransactionOutput, RpcOptionalTransactionVerboseData};
        const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";
        let keys = Keys::from_phrase(PHRASE, NetworkType::Mainnet).unwrap();
        let mining = keys.mining_key();
        let count = 3_000u64;
        let transactions: Vec<RpcOptionalTransaction> = (1..=count)
            .map(|block| RpcOptionalTransaction {
                version: None,
                inputs: vec![],
                outputs: vec![RpcOptionalTransactionOutput {
                    value: Some(500_000_000),
                    script_public_key: Some(reward_script(&mining.fresh_address().to_raw_address_bytes())),
                    verbose_data: None,
                    covenant: None,
                }],
                lock_time: None,
                subnetwork_id: Some(SUBNETWORK_ID_COINBASE),
                gas: None,
                payload: None,
                storage_mass: None,
                verbose_data: Some(RpcOptionalTransactionVerboseData {
                    transaction_id: Some(Hash::from_u64_word(block)),
                    hash: None,
                    compute_mass: None,
                    block_hash: None,
                    block_time: None,
                }),
            })
            .collect();
        let started = std::time::Instant::now();
        let rewards = Rewards::of(transactions.iter(), &keys);
        let ahead = started.elapsed();
        let mut state = State::default();
        let started = std::time::Instant::now();
        for (block, transaction) in (1..=count).zip(&transactions) {
            let header = RpcOptionalHeader {
                hash: Some(Hash::from_u64_word(block)),
                daa_score: Some(block),
                timestamp: Some(block),
                blue_score: Some(block),
                ..Default::default()
            };
            assert!(state.apply_block(&header, std::slice::from_ref(transaction), &keys, &Scripts::new(), None, &rewards));
        }
        let applied = started.elapsed();
        assert_eq!(state.notes.len() as u64, count);
        let per_block = |time: std::time::Duration| time.as_secs_f64() * 1e6 / count as f64;
        println!(
            "{count} blocks, every reward the wallet's: {:.0} microseconds a block ahead on all cores, {:.0} one after another; {:.0} blocks a second; {} KB to save",
            per_block(ahead),
            per_block(applied),
            count as f64 / (ahead + applied).as_secs_f64(),
            bincode::serialize(&state).unwrap().len() / 1024
        );
    }

    /// A coinbase transaction that pays one reward to `address`, as the wallet reads it
    fn coinbase(block: u64, address: &orchard::Address) -> RpcOptionalTransaction {
        use kaspa_consensus_core::shielded::reward_script;
        use kaspa_rpc_core::{RpcOptionalTransactionOutput, RpcOptionalTransactionVerboseData};
        RpcOptionalTransaction {
            version: None,
            inputs: vec![],
            outputs: vec![RpcOptionalTransactionOutput {
                value: Some(500_000_000),
                script_public_key: Some(reward_script(&address.to_raw_address_bytes())),
                verbose_data: None,
                covenant: None,
            }],
            lock_time: None,
            subnetwork_id: Some(SUBNETWORK_ID_COINBASE),
            gas: None,
            payload: None,
            storage_mass: None,
            verbose_data: Some(RpcOptionalTransactionVerboseData {
                transaction_id: Some(Hash::from_u64_word(block)),
                hash: None,
                compute_mass: None,
                block_hash: None,
                block_time: None,
            }),
        }
    }

    /// The leaves a node gives for the rewards of `transactions` (`get_wallet_chain`)
    fn leaves_of(transactions: &[RpcOptionalTransaction]) -> HashMap<(TransactionId, u32), [u8; 32]> {
        transactions
            .iter()
            .map(|transaction| {
                let id = transaction.verbose_data.as_ref().unwrap().transaction_id.unwrap();
                let output = &transaction.outputs[0];
                let script = output.script_public_key.as_ref().unwrap().script();
                ((id, 0), dahba_shielded::reward::reward_commitment(id, 0, script, output.value.unwrap()).unwrap())
            })
            .collect()
    }

    fn read(transactions: &[RpcOptionalTransaction], keys: &Keys, rewards: &Rewards) -> State {
        let mut state = State::default();
        for (block, transaction) in (1u64..).zip(transactions) {
            let header = RpcOptionalHeader {
                hash: Some(Hash::from_u64_word(block)),
                daa_score: Some(block),
                timestamp: Some(block),
                blue_score: Some(block),
                ..Default::default()
            };
            assert!(state.apply_block(&header, std::slice::from_ref(transaction), keys, &Scripts::new(), None, rewards));
        }
        state
    }

    const ONE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";
    const OTHER: &str = "letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic avoid letter advice cage absurd amount doctor acoustic bless";

    /// Rewards read with the leaves a node gave end as rewards the wallet made itself: the same
    /// tree, the same notes. A leaf that is not the reward's is found out: at once for a reward
    /// of the wallet's own, by the tree for anybody else's.
    #[test]
    fn rewards_read_with_the_nodes_leaves() {
        use kaspa_consensus_core::network::NetworkType;
        let keys = Keys::from_phrase(ONE, NetworkType::Mainnet).unwrap();
        let (own, others) = (keys.mining_key(), Keys::from_phrase(OTHER, NetworkType::Mainnet).unwrap().mining_key());
        let transactions: Vec<RpcOptionalTransaction> =
            (1..=40u64).map(|block| coinbase(block, &if block % 4 == 0 { own.fresh_address() } else { others.fresh_address() })).collect();
        let leaves = leaves_of(&transactions);

        let made = read(&transactions, &keys, &Rewards::of(transactions.iter(), &keys));
        let given = read(&transactions, &keys, &Rewards::of_given(transactions.iter(), &keys, &leaves).unwrap());
        assert_eq!(made.notes.len(), 10);
        // And with the tree's inner nodes made ahead: every one the stretch needs, and the same tree
        let ahead = Rewards::of_given(transactions.iter(), &keys, &leaves).unwrap().with_tree(&NoteTree::default(), transactions.iter());
        assert_eq!(ahead.parents.len(), 38);
        assert_eq!(read(&transactions, &keys, &ahead).tree, made.tree);
        assert_eq!(given.notes.keys().collect::<HashSet<_>>(), made.notes.keys().collect::<HashSet<_>>());
        assert_eq!((given.tree.size(), given.tree.root()), (made.tree.size(), made.tree.root()));
        assert_eq!(given.tree.anchored(), made.tree.anchored());

        // A reward the node gave no leaf for is made as ever
        let some: HashMap<_, _> = leaves.iter().filter(|((id, _), _)| *id != Hash::from_u64_word(4)).map(|(key, leaf)| (*key, *leaf)).collect();
        let partly = read(&transactions, &keys, &Rewards::of_given(transactions.iter(), &keys, &some).unwrap());
        assert_eq!(partly.tree.root(), made.tree.root());

        // A wrong leaf for a reward of the wallet's own
        let mut wrong = leaves.clone();
        wrong.insert((Hash::from_u64_word(4), 0), leaves[&(Hash::from_u64_word(5), 0)]);
        assert!(Rewards::of_given(transactions.iter(), &keys, &wrong).is_none());

        // A wrong leaf for somebody else's: read, and the tree is not the chain's
        let mut wrong = leaves.clone();
        wrong.insert((Hash::from_u64_word(5), 0), leaves[&(Hash::from_u64_word(6), 0)]);
        let misled = read(&transactions, &keys, &Rewards::of_given(transactions.iter(), &keys, &wrong).unwrap());
        assert_eq!(misled.tree.size(), made.tree.size());
        assert_ne!(misled.tree.root(), made.tree.root());
    }

    /// A wallet that keeps so many notes only counts the rewards of its own past them: they are
    /// in what it holds to the coin, they add the same leaves to the tree, no path is kept for
    /// them, and one that is spent is taken out. What it saves for one is a seventh of a note.
    #[test]
    fn rewards_past_the_notes_a_wallet_keeps_are_counted() {
        use kaspa_consensus_core::network::NetworkType;
        let keys = Keys::from_phrase(ONE, NetworkType::Mainnet).unwrap();
        let (own, others) = (keys.mining_key(), Keys::from_phrase(OTHER, NetworkType::Mainnet).unwrap().mining_key());
        // Three blocks in four are the wallet's
        let transactions: Vec<RpcOptionalTransaction> =
            (1..=40u64).map(|block| coinbase(block, &if block % 4 == 0 { others.fresh_address() } else { own.fresh_address() })).collect();
        let worth = |state: &State| state.notes.values().map(|note| note.value).sum::<u64>() + state.dormant.total();

        let every = read(&transactions, &keys, &Rewards::of(transactions.iter(), &keys));
        assert_eq!((every.notes.len(), every.dormant.len()), (30, 0));
        let few = Rewards { awake_at_most: Some(4), ..Rewards::of(transactions.iter(), &keys) };
        let mut counting = read(&transactions, &keys, &few);
        assert_eq!((counting.notes.len(), counting.dormant.len()), (4, 26));
        assert_eq!((worth(&counting), counting.dormant.total()), (worth(&every), 26 * 500_000_000));
        // The same tree, and what is kept of it is the paths of four notes
        assert_eq!((counting.tree.size(), counting.tree.root()), (every.tree.size(), every.tree.root()));
        assert!(counting.tree.kept() < every.tree.kept() / 2, "{} of {} kept", counting.tree.kept(), every.tree.kept());
        // The first four are the notes, and every other one is counted by the nullifier it has as a note
        let notes: HashSet<[u8; 32]> = counting.notes.keys().copied().collect();
        let counted: HashSet<[u8; 32]> = counting.dormant.nullifiers().copied().collect();
        assert!(notes.is_disjoint(&counted));
        assert_eq!(notes.union(&counted).copied().collect::<HashSet<_>>(), every.notes.keys().copied().collect::<HashSet<_>>());
        assert!(notes.iter().all(|nullifier| every.notes[nullifier].position < 6));
        let one = *counted.iter().next().unwrap();
        assert_eq!(counting.dormant.value_of(&one), Some(500_000_000));

        // Saved, and read back as it was
        let saved = bincode::serialize(&counting).unwrap();
        let back: State = bincode::deserialize(&saved).unwrap();
        assert_eq!((back.dormant.len(), back.dormant.total(), back.notes.len()), (26, counting.dormant.total(), 4));
        assert_eq!(*back.dormant, *counting.dormant);
        // 48 bytes for one, where a note with its path is some 350
        assert_eq!(bincode::serialize(&*counting.dormant).unwrap().len() / 26, 48);
        // Put aside, its counted coins are held beside its bytes and not in them. Written out
        // it is the state as it is saved, byte for byte, and read again it is the same state.
        let mut full = counting.clone();
        let counted = *full.dormant.nullifiers().next().unwrap();
        full.owed.0 = Some(Owed { low: Hash::from_u64_word(1), high: Hash::from_u64_word(2), held: 3, ..Default::default() });
        full.made.insert(counted, Made { transaction_id: Hash::from_u64_word(9), output: 1, diversifier: [4; 11] });
        full.payments.push(Payment { transaction_id: Hash::from_u64_word(8), time: 1, daa_score: 2, public: 3, private: -4, combining: false });
        let (kept, saved) = (Kept::of(&full).unwrap(), bincode::serialize(&full).unwrap());
        assert_eq!((kept.len(), kept.bytes()), (saved.len(), saved.clone()));
        let same = |state: &State| {
            (state.cursor, state.blue_score, state.notes.len(), state.activity.len(), state.payments.0.clone(), state.owed.0.clone(), state.made.0.clone())
                == (full.cursor, full.blue_score, full.notes.len(), full.activity.len(), full.payments.0.clone(), full.owed.0.clone(), full.made.0.clone())
                && state.tree == full.tree
                && *state.dormant == *full.dormant
        };
        assert!(same(&kept.state().unwrap()));
        // What the wallet does with its coins after leaves what was put aside as it was
        let mut later = full.clone();
        assert_eq!(later.dormant.spend(&counted), Some(500_000_000));
        later.dormant.add([9; 32], 1_000_000, 7);
        assert!(same(&kept.state().unwrap()) && kept.bytes() == saved);
        // Read back from what an app wrote down, beside the wallet as it is by then
        let read = Kept::read(&saved, &later).unwrap();
        assert!(same(&read.state().unwrap()) && read.len() == saved.len());
        assert_eq!(bincode::deserialize::<State>(&read.bytes()).unwrap().dormant.0, full.dormant.0);
        assert!(Kept::read(&saved[..40], &later).is_none());
        // What a wallet of before saved has none, and is read as ever
        let before = &bincode::serialize(&every).unwrap();
        let before: State = bincode::deserialize(&before[..before.len() - 16]).unwrap();
        assert_eq!((before.notes.len(), before.dormant.len()), (30, 0));

        // One that is spent leaves what the wallet holds, once
        assert_eq!(counting.dormant.spend(&one), Some(500_000_000));
        assert_eq!(counting.dormant.spend(&one), None);
        assert_eq!((counting.dormant.len(), worth(&counting)), (25, worth(&every) - 500_000_000));
        // And one that is counted twice is counted once
        counting.dormant.add(one, 7, 500_000_000);
        counting.dormant.add(one, 7, 500_000_000);
        assert_eq!(worth(&counting), worth(&every));
    }

    /// A wallet that kept a note for every reward, and now keeps so many: the ones worth the most
    /// stay notes, of those worth the same the older ones, and so does one a payment on its way
    /// spends. The rest are counted. It holds the same to the coin, the tree is the same tree, and
    /// the path of every note that stays still leads to its root.
    #[test]
    fn the_notes_past_the_ones_kept_become_counted_coins() {
        use kaspa_consensus_core::network::NetworkType;
        let keys = Keys::from_phrase(ONE, NetworkType::Mainnet).unwrap();
        let (own, others) = (keys.mining_key(), Keys::from_phrase(OTHER, NetworkType::Mainnet).unwrap().mining_key());
        let transactions: Vec<RpcOptionalTransaction> =
            (1..=40u64).map(|block| coinbase(block, &if block % 4 == 0 { others.fresh_address() } else { own.fresh_address() })).collect();
        let worth = |state: &State| state.notes.values().map(|note| note.value).sum::<u64>() + state.dormant.total();
        let mut every = read(&transactions, &keys, &Rewards::of(transactions.iter(), &keys));
        every.tree.set_anchor();
        let mut oldest_first: Vec<&OwnedNote> = every.notes.values().collect();
        oldest_first.sort_by_key(|note| note.position);
        let oldest_first: Vec<[u8; 32]> = oldest_first.into_iter().map(|note| note.nullifier).collect();
        // Where the path of each leads, from the leaf the chain holds for it
        let leads_to = |state: &State, leaves: &HashMap<[u8; 32], ExtractedNoteCommitment>, nullifier: &[u8; 32]| {
            state.tree.witness(state.notes[nullifier].position).map(|path| path.root(leaves[nullifier]).to_bytes())
        };
        let leaves: HashMap<[u8; 32], ExtractedNoteCommitment> =
            every.notes.iter().map(|(nullifier, note)| (*nullifier, note.to_note().unwrap().commitment().into())).collect();
        let root = every.tree.root().unwrap();
        assert!(oldest_first.iter().all(|nullifier| leads_to(&every, &leaves, nullifier) == Some(root)));
        // Three are worth more than the others, and a payment on its way spends a fourth
        let (rich, in_use) = ([oldest_first[7], oldest_first[19], oldest_first[28]], oldest_first[25]);
        for nullifier in &rich {
            every.notes.get_mut(nullifier).unwrap().value = 900_000_000;
        }

        let mut turned = every.clone();
        assert_eq!(turned.count_past(30, |_| false), 0, "a wallet with no more notes than it keeps turns none");
        assert_eq!(turned.count_past(5, |nullifier| *nullifier == in_use), 24);
        let stay: HashSet<[u8; 32]> = rich.into_iter().chain([oldest_first[0], oldest_first[1], in_use]).collect();
        assert_eq!(turned.notes.keys().copied().collect::<HashSet<_>>(), stay);
        assert_eq!((turned.dormant.len(), worth(&turned)), (24, worth(&every)));
        assert_eq!(turned.dormant.value_of(&oldest_first[2]), Some(500_000_000));
        assert_eq!((turned.tree.size(), turned.tree.root()), (every.tree.size(), every.tree.root()));
        // Six notes far apart share little of their paths: what is kept of the tree is theirs alone
        assert!(turned.tree.kept() <= 6 * 32 && turned.tree.kept() < every.tree.kept(), "{} of {} kept", turned.tree.kept(), every.tree.kept());
        assert!(stay.iter().all(|nullifier| leads_to(&turned, &leaves, nullifier) == Some(root)));
        // Asked again, it turns none: the one too many is the one in use
        assert_eq!(turned.count_past(5, |nullifier| *nullifier == in_use), 0);
        // With the payment landed or given up, that one is counted as well
        assert_eq!(turned.count_past(5, |_| false), 1);
        assert_eq!((turned.notes.len(), turned.dormant.len(), worth(&turned)), (5, 25, worth(&every)));

        // It is saved as a wallet that counted them as they came is, and takes less
        let (saved, before) = (bincode::serialize(&turned).unwrap(), bincode::serialize(&every).unwrap());
        let back: State = bincode::deserialize(&saved).unwrap();
        assert_eq!((back.notes.len(), *back.dormant == *turned.dormant, back.tree == turned.tree), (5, true, true));
        assert!(saved.len() < before.len() * 2 / 3, "{} bytes, {} before", saved.len(), before.len());
        // One that is spent leaves what the wallet holds, a note or a counted coin alike
        assert_eq!(turned.dormant.spend(&oldest_first[2]), Some(500_000_000));
        assert_eq!(worth(&turned), worth(&every) - 500_000_000);
    }

    /// What turning the notes of a wallet that mined a great deal costs, and what it saves:
    /// `cargo test --release -p dahba-wallet turning_many_notes_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, run by name"]
    fn turning_many_notes_cost() {
        // A chain of this many rewards, of which the wallet mined more than one in four
        const LEAVES: u64 = 1_000_000;
        let mut state = State::default();
        for word in 0..LEAVES {
            let mut leaf = [0; 32];
            leaf[..8].copy_from_slice(&word.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
            leaf[8] = 1;
            let own = word % 7 < 2;
            let position = state.tree.append(&leaf, own).unwrap();
            if own {
                let mut nullifier = [0; 32];
                nullifier[..8].copy_from_slice(&word.to_le_bytes());
                let note = OwnedNote { recipient: vec![0; 43], value: 179_500_000, rho: [0; 32], rseed: [0; 32], position, nullifier };
                state.notes.insert(nullifier, note);
            }
        }
        state.tree.set_anchor();
        let (notes, before) = (state.notes.len(), bincode::serialize(&state).unwrap().len());
        let started = std::time::Instant::now();
        let turned = state.count_past(notes / 7, |_| false);
        let took = started.elapsed();
        let after = bincode::serialize(&state).unwrap().len();
        println!(
            "{notes} notes, {before} bytes saved ({} a note); {turned} turned in {took:?}; {} notes and {} counted, {after} bytes saved",
            before / notes,
            state.notes.len(),
            state.dormant.len()
        );
    }

    /// What reading other people's rewards costs, made by the wallet and with the node's leaves:
    /// `cargo test --release -p dahba-wallet reading_others_rewards_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, run by name"]
    fn reading_others_rewards_cost() {
        use kaspa_consensus_core::network::NetworkType;
        let keys = Keys::from_phrase(ONE, NetworkType::Mainnet).unwrap();
        let others = Keys::from_phrase(OTHER, NetworkType::Mainnet).unwrap().mining_key();
        let count = 20_000u64;
        let transactions: Vec<RpcOptionalTransaction> = (1..=count).map(|block| coinbase(block, &others.fresh_address())).collect();
        let leaves = leaves_of(&transactions);
        for given in [false, true] {
            let started = std::time::Instant::now();
            let rewards = match given {
                true => Rewards::of_given(transactions.iter(), &keys, &leaves).unwrap(),
                false => Rewards::of(transactions.iter(), &keys),
            };
            let rewards = rewards.with_tree(&NoteTree::default(), transactions.iter());
            let ahead = started.elapsed();
            let started = std::time::Instant::now();
            let state = read(&transactions, &keys, &rewards);
            let applied = started.elapsed();
            assert_eq!(state.tree.size(), count);
            let per_block = |time: std::time::Duration| time.as_secs_f64() * 1e6 / count as f64;
            println!(
                "{count} blocks, no reward the wallet's, leaves {}: {:.1} microseconds a block ahead on all cores, {:.1} one after another; {:.0} blocks a second",
                if given { "from the node" } else { "made by the wallet" },
                per_block(ahead),
                per_block(applied),
                count as f64 / (ahead + applied).as_secs_f64(),
            );
        }
    }

    #[test]
    fn a_line_says_what_it_was() {
        let said = |public, private, combining| {
            let line = Line::from(&payment(1, public, private, combining));
            (line.kind, line.amount, line.private)
        };
        assert_eq!(said(-1010, 0, false), (Kind::Sent, 1010, false));
        assert_eq!(said(0, -1010, false), (Kind::SentPrivately, 1010, true));
        assert_eq!(said(700, 0, false), (Kind::Received, 700, false));
        assert_eq!(said(0, 700, false), (Kind::ReceivedPrivately, 700, true));
        assert_eq!(said(-1010, 1000, false), (Kind::MovedToPrivate, 1000, true));
        assert_eq!(said(1000, -1010, false), (Kind::MovedToPublic, 1000, false));
        assert_eq!(said(0, -10, true), (Kind::Combined, 10, true));
        let line = Line::from(&reward(1));
        assert_eq!((line.kind, line.amount, line.private), (Kind::Mined, 500, true));
        for kind in Kind::ALL {
            assert_eq!(Kind::named(kind.name()), Some(kind));
        }
    }

    #[test]
    fn what_was_done_with_a_token_is_a_line_of_the_token() {
        let token = Hash::from_u64_word(77);
        let of_token = |daa_score: u64, public: i64, private: i64| crate::tokens::TokenActivity {
            transaction_id: Hash::from_u64_word(daa_score),
            time: daa_score * 100,
            daa_score,
            token,
            public,
            private,
            launch: false,
        };
        let mut state = mined(30, |block| match block {
            // A payment of coins, the coins a payment of the token took with it, the coins a buy
            // paid and the coins a sale brought
            4 => Some(payment(block, -1010, 0, false)),
            8 => Some(payment(block, -1_0002, 0, false)),
            12 => Some(payment(block, -5_000_030, 0, false)),
            16 => Some(payment(block, 2_499_970, 0, false)),
            _ => None,
        });
        // A deposit that came with no coins of the wallet's, a payment, a buy, a sale, a move
        state.tokens.activity = vec![of_token(6, 300, 0), of_token(8, -150, 0), of_token(12, 40, 0), of_token(16, -20, 0), of_token(20, -70, 70)];
        let said: Vec<_> = state
            .lines_with_tokens()
            .filter(|line| line.kind != Kind::Mined)
            .map(|line| (line.daa_score, line.kind, line.amount, line.token.is_some(), line.coins))
            .collect();
        assert_eq!(
            said,
            [
                (20, Kind::MovedToPrivate, 70, true, None),
                (16, Kind::Swapped, 20, true, Some(2_499_970)),
                (12, Kind::Swapped, 40, true, Some(-5_000_030)),
                // The coins that went with it are not a line of their own
                (8, Kind::Sent, 150, true, None),
                (6, Kind::Received, 300, true, None),
                (4, Kind::Sent, 1010, false, None),
            ]
        );
        // Newest first among the rewards too, and asked for by kind
        let scores: Vec<u64> = state.lines_with_tokens().map(|line| line.daa_score).collect();
        assert!(scores.windows(2).all(|pair| pair[0] >= pair[1]));
        assert_eq!(scores.len(), 30 + 6);
        let (swaps, more) = state.history_named(&["swapped".to_string()], 1);
        assert_eq!((swaps[0].daa_score, more), (16, true));
        assert_eq!(state.history(&[Kind::Sent], 50).0.len(), 2);
        // The payments the screens see a landing in are the ones of coins, as they were
        let recent: Vec<_> = state.recent_payments(200).iter().map(|line| (line.daa_score, line.token)).collect();
        assert_eq!(recent, [(16, None), (12, None), (8, None), (4, None)]);
    }

    #[test]
    fn payments_are_not_lost_under_mining_rewards() {
        // One payment early on, then far more rewards than the history keeps
        let state = mined(55_000, |block| (block == 10).then(|| payment(block, -1010, 0, false)));
        assert!(state.activity.len() <= ACTIVITY_KEPT * 2);
        let (sent, more) = state.history(&[Kind::Sent], 50);
        assert_eq!((sent.len(), sent[0].daa_score, more), (1, 10, false));
        // Of every kind together, the newest lines are rewards and there are more
        let (newest, more) = state.history(&[], 200);
        assert!(newest.len() == 200 && more && newest.iter().all(|line| line.kind == Kind::Mined));
        assert_eq!(newest[0].daa_score, 55_000);
        assert_eq!(state.recent_payments(200).len(), 1);
    }

    #[test]
    fn the_history_is_one_list_newest_first() {
        let state = mined(30, |block| match block {
            5 => Some(payment(block, 700, 0, false)),
            20 => Some(payment(block, 0, -10, true)),
            _ => None,
        });
        let scores: Vec<(u64, Kind)> = state.lines().map(|line| (line.daa_score, line.kind)).collect();
        assert_eq!(scores.len(), 32);
        assert!(scores.windows(2).all(|pair| pair[0].0 >= pair[1].0));
        // A block's payment is listed above the block's reward
        assert_eq!(&scores[10..12], &[(20, Kind::Combined), (20, Kind::Mined)]);
        let (lines, more) = state.history(&[Kind::Received, Kind::Combined], 1);
        assert_eq!((lines[0].kind, more), (Kind::Combined, true));
        assert_eq!(state.history_named(&["received".to_string()], 5).0.len(), 1);
        assert!(state.history_named(&["of a later version".to_string()], 5).0.is_empty());
        assert_eq!(state.history_named(&[], 5).0.len(), 5);
    }

    #[test]
    fn combinings_do_not_push_payments_out() {
        // A wallet that mines combines every few blocks, and paid once at the start
        let state = mined(40_000, |block| match block {
            3 => Some(payment(block, 0, -5010, false)),
            _ if block % 10 == 0 => Some(payment(block, 0, -10, true)),
            _ => None,
        });
        let combinings = state.payments.iter().filter(|payment| payment.combining).count();
        assert!((COMBININGS_KEPT..=COMBININGS_KEPT * 2).contains(&combinings), "{combinings}");
        assert_eq!(state.history(&[Kind::SentPrivately], 50).0.len(), 1);
        // The combinings kept are the newest
        assert_eq!(state.history(&[Kind::Combined], 1).0[0].daa_score, 40_000);
        // What the overview carries is the payment, under a thousand combinings and all the rewards
        assert_eq!(state.recent_payments(200).iter().map(|line| line.kind).collect::<Vec<_>>(), [Kind::SentPrivately]);
    }

    #[test]
    fn a_state_saved_before_payments_were_kept_apart() {
        // What such a state looks like: its payments are among the rewards, and it ends where the
        // payments would start
        let mut old = State::default();
        for block in 1..=100 {
            old.activity.push(reward(block));
            if block == 40 {
                old.activity.push(Activity { is_coinbase: false, public: -1010, private: 0, ..reward(block) });
            }
        }
        let saved = bincode::serialize(&old).unwrap();
        let before = &saved[..saved.len() - 8];
        let mut state: State = bincode::deserialize(before).unwrap();
        assert_eq!((state.activity.len(), state.payments.len()), (101, 0));
        // An app of before reads what this one saves: it stops where its own fields end
        let with_payments = bincode::serialize(&mined(5, |block| Some(payment(block, 700, 0, false)))).unwrap();
        assert!(bincode::deserialize::<(Option<Hash>, u64)>(&with_payments).is_ok());
        assert_eq!(bincode::deserialize::<State>(&with_payments).unwrap().payments.len(), 5);

        // Its payment shows as one at once
        let (sent, _) = state.history(&[Kind::Sent], 50);
        assert_eq!((sent.len(), sent[0].daa_score), (1, 40));
        // and moves to the payments before the rewards would push it out
        for block in 101..=30_000 {
            state.activity.push(reward(block));
            state.trim_history(false);
        }
        assert!(state.activity.iter().all(|line| line.is_coinbase));
        assert_eq!(state.payments.len(), 1);
        let (sent, _) = state.history(&[Kind::Sent], 50);
        assert_eq!((sent.len(), sent[0].daa_score), (1, 40));
    }
}
