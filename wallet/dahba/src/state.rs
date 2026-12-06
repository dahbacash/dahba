//! What the wallet knows from the chain, and how one more chain block changes it.

use dahba_shielded::{
    encoding::decode,
    orchard::{
        self,
        note::{ExtractedNoteCommitment, RandomSeed, Rho},
        value::NoteValue,
    },
    pool_version,
    reward::reward_note,
};
use kaspa_consensus_core::{
    shielded::{crosses_reward_anchor_interval, is_shielded_reward, payload_bundles},
    subnets::{SUBNETWORK_ID_COINBASE, SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS},
    tx::{ScriptPublicKey, TransactionId, TransactionOutpoint},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcOptionalHeader, RpcOptionalTransaction};
use rayon::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
};

use crate::{
    keys::{HashBasedKey, KeyPath, Keys},
    tokens::{Moved, Owners, Tokens},
    tree::NoteTree,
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
}

impl Kind {
    pub const ALL: [Kind; 8] = [
        Kind::Sent,
        Kind::SentPrivately,
        Kind::Received,
        Kind::ReceivedPrivately,
        Kind::MovedToPrivate,
        Kind::MovedToPublic,
        Kind::Mined,
        Kind::Combined,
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
        }
    }

    /// Which way the coins went: "in", "out", or "move" between the wallet's own balances
    pub fn direction(self) -> &'static str {
        match self {
            Kind::Received | Kind::ReceivedPrivately | Kind::Mined => "in",
            Kind::Sent | Kind::SentPrivately | Kind::Combined => "out",
            Kind::MovedToPrivate | Kind::MovedToPublic => "move",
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
        Self { transaction_id, time, daa_score, kind, amount: amount.unsigned_abs(), private: is_private }
    }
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

    /// The newest `limit` lines of the history that are of one of `kinds` (of any kind, if none is
    /// named), and whether the history holds more of them
    pub fn history(&self, kinds: &[Kind], limit: usize) -> (Vec<Line>, bool) {
        let mut wanted = self.lines().filter(|line| kinds.is_empty() || kinds.contains(&line.kind));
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

    /// The newest `limit` payments: the lines that are neither mining rewards nor the wallet's own
    /// combinings, which a wallet that mines makes without end
    pub fn recent_payments(&self, limit: usize) -> Vec<Line> {
        let kinds: Vec<Kind> = Kind::ALL.into_iter().filter(|kind| !matches!(kind, Kind::Mined | Kind::Combined)).collect();
        self.history(&kinds, limit).0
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

/// A block reward as the wallet needs it: its note, and whether the note is the wallet's
type Reward = Option<(orchard::Note, bool, [u8; 32])>;

/// The rewards of coinbase transactions, by transaction and output. Making a reward's note takes
/// most of a millisecond and every block pays one, so the wallet makes those of a stretch of chain
/// ahead of applying it, on all cores.
#[derive(Default)]
pub(crate) struct Rewards(HashMap<(TransactionId, u32), Reward>);

fn reward(transaction_id: TransactionId, index: u32, script: &[u8], amount: u64, keys: &Keys) -> Reward {
    // Consensus pays no reward it cannot make a note of
    let note = reward_note(transaction_id, index, script, amount)?;
    Some((note, keys.owns(&note.recipient()), ExtractedNoteCommitment::from(note.commitment()).to_bytes()))
}

impl Rewards {
    pub(crate) fn of<'a>(transactions: impl Iterator<Item = &'a RpcOptionalTransaction>, keys: &Keys) -> Self {
        let outputs: Vec<_> = transactions
            .filter(|transaction| transaction.subnetwork_id == Some(SUBNETWORK_ID_COINBASE))
            .filter_map(|transaction| Some((transaction.verbose_data.as_ref()?.transaction_id?, &transaction.outputs)))
            .flat_map(|(id, outputs)| outputs.iter().enumerate().map(move |(index, output)| (id, index, output)))
            .filter_map(|(id, index, output)| {
                Some((id, u32::try_from(index).ok()?, output.script_public_key.as_ref()?, output.value?))
            })
            .filter(|(_, _, script_public_key, _)| is_shielded_reward(script_public_key))
            .collect();
        Self(
            outputs
                .par_iter()
                .map(|&(id, index, script_public_key, amount)| {
                    ((id, index), reward(id, index, script_public_key.script(), amount, keys))
                })
                .collect(),
        )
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
        for transaction in transactions {
            match self.apply_transaction(transaction, daa_score, time, keys, scripts, owners, rewards, &mut token_pools) {
                Some(is_private) => took_private_transaction |= is_private,
                None => return false,
            }
        }
        // The pool of a token gets an anchor from every chain block in which it took a bundle
        // (`seal_token_pool` in the node)
        self.tokens.set_anchors(&token_pools);
        // The rule by which consensus makes the new tree root an anchor (`seal_shielded` in the node).
        // The block before this one in the chain is its selected parent, so the difference of their
        // blue scores is the number of blue blocks it merged.
        let moved = self.tree.size() > leaves_before;
        let merged = blue_score.saturating_sub(self.blue_score);
        if moved && (took_private_transaction || crosses_reward_anchor_interval(blue_score, merged)) {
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
                let reward = match rewards.0.get(&(transaction_id, index)) {
                    Some(reward) => *reward,
                    None => reward(transaction_id, index, script_public_key.script(), amount, keys),
                };
                // No note, no leaf
                let Some((note, own, commitment)) = reward else { continue };
                let position = self.tree.append(&commitment, own)?;
                if own {
                    let nullifier = note.nullifier(&keys.viewing_key).to_bytes();
                    let recipient = note.recipient().to_raw_address_bytes().to_vec();
                    let (rho, rseed) = (note.rho().to_bytes(), *note.rseed().as_bytes());
                    self.notes.insert(nullifier, OwnedNote { recipient, value: amount, rho, rseed, position, nullifier });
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
            let paid = self.tokens.apply_public(transaction, transaction_id, daa_score, owners, &mut moved)?;
            self.paid_receive_index = self.paid_receive_index.max(paid);
        }

        // The bundle for the coin's own pool: the whole payload of a private transaction, or one of the
        // list of a transaction that also moves the pools of tokens. Those hold no coins and their
        // notes are in trees of their own.
        let is_private = subnetwork_id == SUBNETWORK_ID_SHIELDED || subnetwork_id == SUBNETWORK_ID_SHIELDED_POOLS;
        let bundles = match is_private {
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
        self.tokens.record(moved, transaction_id, time, daa_score);
        // What the coin's pool lost to this transaction: the fee of one that is private on both sides
        let mut left_pool = None;
        // How many of its notes are the wallet's
        let mut own_notes = 0usize;
        if let Some(payload) = coin_bundle.map(|bundle| bundle.payload) {
            let bundle = decode(&payload).ok()?;
            left_pool = Some(payload.value_balance());

            for nullifier in payload.nullifiers() {
                if let Some(note) = self.notes.remove(nullifier) {
                    self.tree.forget(note.position);
                    private = private.checked_sub_unsigned(note.value)?;
                }
            }

            // Every output is a leaf, and the wallet's own are kept track of from here on
            let mut own: HashMap<usize, _> = bundle
                .decrypt_outputs_with_keys(&keys.incoming_viewing_keys())
                .into_iter()
                .map(|(action, _, note, recipient, _)| (action, (note, recipient)))
                .collect();
            for (action, commitment) in payload.commitments().enumerate() {
                let own = own.remove(&action);
                let position = self.tree.append(commitment, own.is_some())?;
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
            self.payments.push(Payment { transaction_id, time, daa_score, public, private, combining });
        }
        // Whether the coin's pool took a bundle, which is what makes its new tree root an anchor
        Some(coin_bundle.is_some())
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
