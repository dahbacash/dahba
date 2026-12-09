//! Shielded transactions.
//!
//! A shielded transaction is an ordinary transaction on the
//! [`SUBNETWORK_ID_SHIELDED`](crate::subnets::SUBNETWORK_ID_SHIELDED) subnetwork whose payload is one
//! Orchard bundle in the fixed layout below. This module knows the layout and nothing about the
//! cryptography, which lives in the `dahba-shielded` crate.
//!
//! ```text
//! header   action count (1) | flags (1) | value balance (8, signed LE) | anchor (32)
//! actions  nullifier (32) | cmx (32) | cv_net (32) | rk (32) | epk (32)
//!          | note ciphertext (580) | outgoing ciphertext (80) | spend signature (64)
//! binding signature (64)
//! proof    (2720 + 2272 per action)
//! ```
//!
//! The value balance is the net amount leaving the pool: it is added to the transparent inputs when
//! positive and to the transparent outputs when negative.
//!
//! The pool keeps its state in the UTXO set as records no transaction can spend: one per nullifier, one
//! per anchor, and a single tip record with the tree frontier and the pool balance. Living there, the
//! state is reorged, committed to in headers, pruned and synced by the code that already does so for
//! UTXOs. See `DESIGN.md`.
//!
//! # Token pools
//!
//! A token (a covenant id, see KIP-20) has a shielded pool of its own, named by that id. It runs on
//! the same proofs as the coin's pool and is kept apart from it by its own note commitment tree, its
//! own anchors and its own balance, so a note of one pool can never be spent in another. Nullifiers
//! are one set for all pools. A transaction on the
//! [`SUBNETWORK_ID_SHIELDED_POOLS`](crate::subnets::SUBNETWORK_ID_SHIELDED_POOLS) subnetwork carries
//! a list of bundles, each for one pool:
//!
//! ```text
//! bundle count (1) | bundles: pool (32) | bundle (the layout above)
//! ```
//!
//! The coin's own pool is named by 32 zero bytes. The names rise strictly, so no pool comes twice and
//! the coin's bundle, if there is one, comes first. Only the coin's bundle moves coins: the value
//! balance of a token's bundle counts that token.
//!
//! A bundle may move a token into or out of its pool (a value balance other than zero) only in a
//! transaction that spends an output of that token, so that the token's own script rules on the
//! move; the script reads the amount with `OpCovPoolBalance`. What a private holding of a token is
//! worth in public is therefore the token's business: its script decides what has to be locked for
//! a payment into the pool and what a payment out of it releases. The pool of a token is opened by
//! the first bundle that pays into it and takes no bundle before that.
//!
//! The UTXO set holds, for a token pool: a tip record keyed by the pool and its own contents, four
//! pointer records which together say where that tip record is, and one record per anchor.

use crate::{
    subnets::{SUBNETWORK_ID_SHIELDED, SUBNETWORK_ID_SHIELDED_POOLS, SubnetworkId},
    tx::{ScriptPublicKey, ScriptVec, Transaction, TransactionId, TransactionOutpoint, UtxoEntry},
    utxo::utxo_view::UtxoView,
};
use kaspa_hashes::{Hash, HasherBase, ShieldedRecord, ShieldedRewardRho, ShieldedRewardSeed, ZERO_HASH};
use serde::{Deserialize, Serialize};
use smallvec::{SmallVec, smallvec};
use thiserror::Error;

pub const HEADER_SIZE: usize = 42;
pub const ENC_CIPHERTEXT_SIZE: usize = 580;
pub const OUT_CIPHERTEXT_SIZE: usize = 80;
pub const SIGNATURE_SIZE: usize = 64;
/// The part of an action that says what it does; the rest is its signature.
pub const ACTION_EFFECT_SIZE: usize = 5 * 32 + ENC_CIPHERTEXT_SIZE + OUT_CIPHERTEXT_SIZE;
pub const ACTION_SIZE: usize = ACTION_EFFECT_SIZE + SIGNATURE_SIZE;

pub const fn proof_size(actions: usize) -> usize {
    2720 + 2272 * actions
}

pub const fn payload_size(actions: usize) -> usize {
    HEADER_SIZE + actions * ACTION_SIZE + SIGNATURE_SIZE + proof_size(actions)
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ShieldedPayloadError {
    #[error("shielded payload has no actions")]
    NoActions,
    #[error("shielded payload with {0} actions should be {1} bytes long but is {2}")]
    WrongLength(usize, usize, usize),
    #[error("shielded payload has no bundles")]
    NoBundles,
    #[error("shielded payload ends inside bundle {0}")]
    Truncated(usize),
    #[error("shielded payload goes on for {0} bytes after its last bundle")]
    TrailingBytes(usize),
    #[error("bundle {0} of the shielded payload is not for a pool after the one before it")]
    PoolsOutOfOrder(usize),
}

/// A length-checked view over one shielded bundle: the whole payload of a transaction on the shielded
/// subnetwork, or one of the bundles of a transaction that carries a list (see [`pool_bundles`]).
#[derive(Clone, Copy, Debug)]
pub struct ShieldedPayload<'a> {
    bytes: &'a [u8],
    actions: usize,
}

impl<'a> ShieldedPayload<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, ShieldedPayloadError> {
        let actions = *bytes.first().ok_or(ShieldedPayloadError::NoActions)? as usize;
        if actions == 0 {
            return Err(ShieldedPayloadError::NoActions);
        }
        if bytes.len() != payload_size(actions) {
            return Err(ShieldedPayloadError::WrongLength(actions, payload_size(actions), bytes.len()));
        }
        Ok(Self { bytes, actions })
    }

    pub fn action_count(&self) -> usize {
        self.actions
    }

    pub fn flags(&self) -> u8 {
        self.bytes[1]
    }

    pub fn value_balance(&self) -> i64 {
        i64::from_le_bytes(self.bytes[2..10].try_into().unwrap())
    }

    /// The amount the bundle takes out of the pool, which the transaction spends like an input
    pub fn unshielded(&self) -> u64 {
        u64::try_from(self.value_balance()).unwrap_or(0)
    }

    /// The amount the bundle puts into the pool, which the transaction pays like an output
    pub fn shielded(&self) -> u64 {
        if self.value_balance() < 0 { self.value_balance().unsigned_abs() } else { 0 }
    }

    pub fn anchor(&self) -> &'a [u8; 32] {
        self.bytes[10..HEADER_SIZE].try_into().unwrap()
    }

    /// The actions, each [`ACTION_SIZE`] bytes.
    pub fn actions(&self) -> impl ExactSizeIterator<Item = &'a [u8]> + use<'a> {
        self.bytes[HEADER_SIZE..self.actions_end()].chunks_exact(ACTION_SIZE)
    }

    pub fn nullifiers(&self) -> impl ExactSizeIterator<Item = &'a [u8; 32]> + use<'a> {
        self.actions().map(|action| action[..32].try_into().unwrap())
    }

    /// The note commitments, in the order they are appended to the tree.
    pub fn commitments(&self) -> impl ExactSizeIterator<Item = &'a [u8; 32]> + use<'a> {
        self.actions().map(|action| action[32..64].try_into().unwrap())
    }

    pub fn binding_signature(&self) -> &'a [u8; SIGNATURE_SIZE] {
        let start = self.actions_end();
        self.bytes[start..start + SIGNATURE_SIZE].try_into().unwrap()
    }

    pub fn proof(&self) -> &'a [u8] {
        &self.bytes[self.actions_end() + SIGNATURE_SIZE..]
    }

    /// Feeds the hasher everything the bundle does and nothing that authorizes it (no signatures, no
    /// proof), so that the result can be signed.
    pub fn write_effects(&self, hasher: &mut impl HasherBase) {
        hasher.update(&self.bytes[..HEADER_SIZE]);
        for action in self.actions() {
            hasher.update(&action[..ACTION_EFFECT_SIZE]);
        }
    }

    fn actions_end(&self) -> usize {
        HEADER_SIZE + self.actions * ACTION_SIZE
    }
}

/// The name of the coin's own pool in a list of bundles. Every other name is the covenant id of a
/// token, whose pool it is.
pub const COIN_POOL: Hash = ZERO_HASH;

/// One bundle of a transaction and the pool it moves
#[derive(Clone, Copy, Debug)]
pub struct PoolBundle<'a> {
    pub pool: Hash,
    pub payload: ShieldedPayload<'a>,
}

impl PoolBundle<'_> {
    pub fn is_coin(&self) -> bool {
        self.pool == COIN_POOL
    }
}

pub type PoolBundles<'a> = SmallVec<[PoolBundle<'a>; 2]>;

/// The bundles `tx` carries, in the order of its payload: one for the coin's pool, a list, or none
/// if it is not a shielded transaction.
pub fn pool_bundles(tx: &Transaction) -> Result<PoolBundles<'_>, ShieldedPayloadError> {
    payload_bundles(&tx.subnetwork_id, &tx.payload)
}

/// [`pool_bundles`] from the two fields of a transaction that say them, for a caller that holds a
/// transaction in another form.
pub fn payload_bundles<'a>(subnetwork_id: &SubnetworkId, payload: &'a [u8]) -> Result<PoolBundles<'a>, ShieldedPayloadError> {
    if *subnetwork_id == SUBNETWORK_ID_SHIELDED_POOLS {
        parse_bundle_list(payload)
    } else if *subnetwork_id == SUBNETWORK_ID_SHIELDED {
        Ok(smallvec![PoolBundle { pool: COIN_POOL, payload: ShieldedPayload::parse(payload)? }])
    } else {
        Ok(PoolBundles::new())
    }
}

fn parse_bundle_list(bytes: &[u8]) -> Result<PoolBundles<'_>, ShieldedPayloadError> {
    let (&count, mut rest) = bytes.split_first().ok_or(ShieldedPayloadError::NoBundles)?;
    if count == 0 {
        return Err(ShieldedPayloadError::NoBundles);
    }
    let mut bundles = PoolBundles::with_capacity(count as usize);
    for index in 0..count as usize {
        let (pool, bundle) = rest.split_first_chunk::<32>().ok_or(ShieldedPayloadError::Truncated(index))?;
        // A bundle says how long it is in its first byte, the action count
        let actions = *bundle.first().ok_or(ShieldedPayloadError::Truncated(index))? as usize;
        let (bundle, after) = bundle.split_at_checked(payload_size(actions)).ok_or(ShieldedPayloadError::Truncated(index))?;
        // Strictly rising names: no pool comes twice, and a list can be written in one way only
        if bundles.last().is_some_and(|last: &PoolBundle| last.pool.as_bytes() >= *pool) {
            return Err(ShieldedPayloadError::PoolsOutOfOrder(index));
        }
        bundles.push(PoolBundle { pool: Hash::from_bytes(*pool), payload: ShieldedPayload::parse(bundle)? });
        rest = after;
    }
    if !rest.is_empty() {
        return Err(ShieldedPayloadError::TrailingBytes(rest.len()));
    }
    Ok(bundles)
}

/// The bundle of `tx` that moves the coin's own pool, if it has one. Only this bundle takes coins
/// from the transaction or gives it coins.
pub fn coin_bundle(tx: &Transaction) -> Result<Option<ShieldedPayload<'_>>, ShieldedPayloadError> {
    // Zeroes sort first, so in a list the coin's bundle leads
    Ok(pool_bundles(tx)?.first().filter(|bundle| bundle.is_coin()).map(|bundle| bundle.payload))
}

/// How much of the token `pool` leaves its shielded pool in `tx`, which is negative when the
/// transaction pays the token into the pool, and zero when it has no bundle for that pool. This is
/// what a token's script reads to keep its public side in step (`OpCovPoolBalance`).
pub fn token_pool_balance(tx: &Transaction, pool: Hash) -> i64 {
    if pool == COIN_POOL || !tx.has_pool_sections() {
        return 0;
    }
    // A payload that does not parse is turned down by validation in isolation, before any script runs
    pool_bundles(tx)
        .ok()
        .and_then(|bundles| bundles.iter().find(|bundle| bundle.pool == pool).map(|b| b.payload.value_balance()))
        .unwrap_or(0)
}

/// How many actions the bundles of `tx` declare, which is what its mass is priced by. Read off the
/// payload as it stands, so the count is there for a malformed payload too (validation in isolation
/// turns such a transaction down).
pub fn declared_actions(tx: &Transaction) -> u64 {
    if !tx.has_pool_sections() {
        return if tx.is_shielded() { tx.payload.first().copied().unwrap_or(0) as u64 } else { 0 };
    }
    let mut actions = 0;
    let mut rest = tx.payload.get(1..).unwrap_or_default();
    for _ in 0..tx.payload.first().copied().unwrap_or(0) {
        let Some(&count) = rest.get(32) else { break };
        actions += count as u64;
        rest = rest.get(32 + payload_size(count as usize)..).unwrap_or_default();
    }
    actions
}

/// Script version marking a UTXO entry as a shielded pool record. Transaction outputs may not use it
/// and inputs may not spend it.
pub const SHIELDED_RECORD_SPK_VERSION: u16 = u16::MAX;

pub fn is_shielded_record(entry: &UtxoEntry) -> bool {
    entry.script_public_key.version() == SHIELDED_RECORD_SPK_VERSION
}

/// Script version of a block reward: the script is the [`SHIELDED_ADDRESS_SIZE`] raw bytes of the
/// shielded address the reward is for. A miner names it in the coinbase payload and the coinbase
/// outputs of later blocks carry it; no other output may. Such an output never becomes a UTXO: the
/// chain block that accepts the coinbase turns it into a note of the pool (see [`reward_note_seeds`]).
pub const SHIELDED_REWARD_SPK_VERSION: u16 = u16::MAX - 1;

/// The length of a raw shielded address
pub const SHIELDED_ADDRESS_SIZE: usize = 43;

/// How far apart, in blue score, the chain blocks are that make the tree root an anchor without
/// having accepted a shielded transaction (ten seconds of blocks). Rewards entered the tree with
/// every chain block before they were added up, and an anchor record for each would grow the UTXO
/// set forever for nothing; with this a reward can be spent at the latest one interval after it
/// was paid.
pub const REWARD_ANCHOR_INTERVAL: u64 = 100;

pub fn is_shielded_reward(script_public_key: &ScriptPublicKey) -> bool {
    script_public_key.version() == SHIELDED_REWARD_SPK_VERSION
}

/// The script naming `address` as the receiver of a block reward
pub fn reward_script(address: &[u8; SHIELDED_ADDRESS_SIZE]) -> ScriptPublicKey {
    ScriptPublicKey::new(SHIELDED_REWARD_SPK_VERSION, ScriptVec::from_slice(address))
}

/// Whether a chain block with this blue score and this many blue blocks in its mergeset is one of
/// those which anchor the tree root every [`REWARD_ANCHOR_INTERVAL`]: its selected parent was still
/// before a multiple of the interval which the block itself has reached.
pub fn crosses_reward_anchor_interval(blue_score: u64, mergeset_blues: u64) -> bool {
    let selected_parent_blue_score = blue_score.saturating_sub(mergeset_blues);
    blue_score / REWARD_ANCHOR_INTERVAL != selected_parent_blue_score / REWARD_ANCHOR_INTERVAL
}

/// What makes the note of a block reward one of a kind: the `rho` and the random seed of the note
/// paid by output `index` of the coinbase transaction `coinbase_id`. Both are public, as are the
/// receiver and the amount, so every node arrives at the same note commitment without a proof.
///
/// `rho` is 254 bits of the hash, which is always a canonical element of the field the pool works in.
/// A chain accepts a coinbase transaction once and its id commits to the blue score of its block, so
/// no two rewards of one chain share a `rho`.
pub fn reward_note_seeds(coinbase_id: TransactionId, index: u32) -> ([u8; 32], [u8; 32]) {
    let mut rho = ShieldedRewardRho::new();
    rho.update(coinbase_id.as_bytes());
    rho.update(index.to_le_bytes());
    let mut rho = rho.finalize().as_bytes();
    rho[31] &= 0x3f;

    let mut seed = ShieldedRewardSeed::new();
    seed.update(coinbase_id.as_bytes());
    seed.update(index.to_le_bytes());
    (rho, seed.finalize().as_bytes())
}

/// No transaction has this many outputs, so a record can never share an outpoint with one.
const RECORD_INDEX: u32 = u32::MAX;

fn record_outpoint(kind: u8, parts: &[&[u8]]) -> TransactionOutpoint {
    let mut hasher = ShieldedRecord::new();
    hasher.update([kind]);
    for part in parts {
        hasher.update(part);
    }
    TransactionOutpoint::new(hasher.finalize(), RECORD_INDEX)
}

fn record_entry(amount: u64, script: &[u8], daa_score: u64) -> UtxoEntry {
    UtxoEntry::new(amount, ScriptPublicKey::new(SHIELDED_RECORD_SPK_VERSION, ScriptVec::from_slice(script)), daa_score, false, None)
}

/// Where the record of a revealed nullifier lives. The nullifier is spent if and only if it is there.
/// One set serves every pool: a note is made from the nullifier its action reveals, so with one set
/// no two notes of the chain are alike, in whichever pools they are.
pub fn nullifier_outpoint(nullifier: &[u8; 32]) -> TransactionOutpoint {
    record_outpoint(0, &[nullifier])
}

/// The nullifier records a transaction creates once accepted, for the bundles of all its pools; none
/// unless it is a well-formed shielded transaction. Two transactions that share one conflict exactly
/// like two that spend the same output.
pub fn nullifier_outpoints(tx: &Transaction) -> Vec<TransactionOutpoint> {
    match pool_bundles(tx) {
        Ok(bundles) => bundles.iter().flat_map(|bundle| bundle.payload.nullifiers()).map(nullifier_outpoint).collect(),
        Err(_) => Vec::new(),
    }
}

/// Where the record of a tree root of the coin's pool lives. A spend may be proven against the root
/// if and only if it is there.
pub fn anchor_outpoint(root: &[u8; 32]) -> TransactionOutpoint {
    record_outpoint(1, &[root])
}

/// Where the record of a tree root of `pool` lives. A token's roots are kept under the token's name,
/// which is what holds a note to the pool it was made in: its spend is proven against a root, and
/// only the roots of the bundle's own pool are looked up.
pub fn pool_anchor_outpoint(pool: Hash, root: &[u8; 32]) -> TransactionOutpoint {
    if pool == COIN_POOL { anchor_outpoint(root) } else { record_outpoint(5, &[&pool.as_bytes(), root]) }
}

/// The outpoint of the tip record with the given id (the transaction id of [`ShieldedTip::outpoint`]).
pub fn tip_outpoint(tip_id: Hash) -> TransactionOutpoint {
    TransactionOutpoint::new(tip_id, RECORD_INDEX)
}

/// The entry stored at a nullifier or anchor outpoint.
pub fn marker_entry(daa_score: u64) -> UtxoEntry {
    record_entry(0, &[], daa_score)
}

/// The head of the pool: its balance and the rightmost path of the note commitment tree, in the
/// encoding of the `dahba-shielded` crate. Empty before the first shielded transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShieldedTip {
    pub pool_balance: u64,
    pub frontier: Vec<u8>,
}

impl ShieldedTip {
    pub fn is_empty(&self) -> bool {
        self.frontier.is_empty()
    }

    /// The tip record is keyed by its own contents, so a UTXO set holds at most one and two different
    /// tips can never be mistaken for the same entry.
    pub fn outpoint(&self) -> TransactionOutpoint {
        record_outpoint(2, &[&self.pool_balance.to_le_bytes(), &self.frontier])
    }

    pub fn entry(&self, daa_score: u64) -> UtxoEntry {
        record_entry(self.pool_balance, &self.frontier, daa_score)
    }

    /// Recovers the tip from a UTXO set entry, if that entry is the tip record.
    pub fn from_utxo(outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Option<Self> {
        if !is_shielded_record(entry) || entry.script_public_key.script().is_empty() {
            return None;
        }
        let tip = Self { pool_balance: entry.amount, frontier: entry.script_public_key.script().to_vec() };
        (tip.outpoint() == *outpoint).then_some(tip)
    }

    /// Where the tip record of the token pool `pool` lives when this is its head: keyed, like the
    /// coin's, by its own contents, and by the pool.
    pub fn token_outpoint(&self, pool: Hash) -> TransactionOutpoint {
        record_outpoint(3, &[&pool.as_bytes(), &self.pool_balance.to_le_bytes(), &self.frontier])
    }

    /// The tip record of a token pool. The balance counts the token, so it is written in the script
    /// with the frontier and not in the amount, which counts coins in every entry of the UTXO set.
    pub fn token_entry(&self, daa_score: u64) -> UtxoEntry {
        record_entry(0, &[&self.pool_balance.to_le_bytes()[..], &self.frontier[..]].concat(), daa_score)
    }

    /// Recovers the tip of the token pool `pool` from a UTXO set entry, if that entry is its tip record.
    pub fn from_token_utxo(pool: Hash, outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Option<Self> {
        if !is_shielded_record(entry) {
            return None;
        }
        let (balance, frontier) = entry.script_public_key.script().split_first_chunk::<8>()?;
        let tip = Self { pool_balance: u64::from_le_bytes(*balance), frontier: frontier.to_vec() };
        (tip.token_outpoint(pool) == *outpoint).then_some(tip)
    }
}

/// A token pool's tip record is found through its pointer: the id of the tip record (the transaction
/// id of [`ShieldedTip::token_outpoint`]), in this many records of 64 bits each.
///
/// A pointer record sits where the pool's name alone leads and says its 64 bits in the DAA score
/// field of its entry, and in nothing else. The code that carries UTXO sets through reorgs tells two
/// entries at one outpoint apart by that field (see `UtxoDiff`), so written like this two different
/// pointers are never taken for the same entry.
pub const TOKEN_POINTER_PARTS: usize = 4;

pub fn token_pointer_outpoint(pool: Hash, part: usize) -> TransactionOutpoint {
    record_outpoint(4, &[&pool.as_bytes(), &[part as u8]])
}

pub fn token_pointer_entry(part: u64) -> UtxoEntry {
    record_entry(0, &[], part)
}

/// Reads the pointer of a token pool: where its tip record is in the UTXO set seen through `view`.
/// `None` for a pool no transaction has moved yet.
pub fn token_tip_outpoint(pool: Hash, view: &impl UtxoView) -> Option<TransactionOutpoint> {
    let mut parts = [0; TOKEN_POINTER_PARTS];
    for (index, part) in parts.iter_mut().enumerate() {
        *part = view.get(&token_pointer_outpoint(pool, index))?.block_daa_score;
    }
    Some(tip_outpoint(Hash::from_le_u64(parts)))
}

/// Whether a chain block with this blue score and this many blue blocks in its mergeset is one of
/// those which pay out the rewards owed every `interval` of blue score (the network's
/// `Params::reward_payout_interval`): its selected parent was still before a multiple of the
/// interval which the block itself has reached.
pub fn crosses_reward_payout_interval(blue_score: u64, mergeset_blues: u64, interval: u64) -> bool {
    let selected_parent_blue_score = blue_score.saturating_sub(mergeset_blues);
    blue_score / interval != selected_parent_blue_score / interval
}

/// The block rewards that chain blocks have worked out and no coinbase transaction has paid yet.
///
/// Every block pays its miner, ten a second, and paid one by one a miner with a large part of
/// the blocks holds a quarter of a million coins after a day, each to be proven by itself when it
/// is spent. So the rewards are added up here, by the script they are owed to and in the order
/// the scripts first came, and a chain block pays the whole list out in its coinbase transaction
/// every `Params::reward_payout_interval` of blue score. A miner that keeps one address for that
/// long is paid one coin for all the blocks it found meanwhile.
///
/// The list holds so many scripts and no more ([`REWARD_SCRIPTS_AT_MOST`]). A full one is not paid
/// out whole: the scripts owed the least are paid and the rest stay ([`OwedRewards::take_payout`]).
/// So a miner that names a new address in every block is paid block by block as it was before
/// the rewards were added up, and the miners that keep theirs are still paid once an interval,
/// however many addresses the others fill the list with.
///
/// `unassigned` is what the block that wrote the record is owed for the red blocks it merged.
/// It is under no script yet: the state a block leaves must not depend on who mined the block
/// (a block template is handed to any miner), so the next chain block puts it on the list under
/// the script of its selected parent's miner.
///
/// The list is a record of the UTXO set, so it is committed to, reverted and synced with it. Like
/// the tip of a token pool it is keyed by its own contents and found through a pointer (see
/// [`owed_rewards_outpoint`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwedRewards {
    pub unassigned: u64,
    pub owed: Vec<(ScriptPublicKey, u64)>,
}

impl OwedRewards {
    /// Adds `amount` to what `script` is owed. `None`, with nothing changed, if the sum would not
    /// fit, which no chain's rewards come near.
    pub fn add(&mut self, script: &ScriptPublicKey, amount: u64) -> Option<()> {
        if amount == 0 {
            return Some(());
        }
        match self.owed.iter_mut().find(|(owed_to, _)| owed_to == script) {
            Some((_, owed)) => *owed = owed.checked_add(amount)?,
            None => self.owed.push((script.clone(), amount)),
        }
        Some(())
    }

    /// All that is owed, the unassigned part with it
    pub fn total(&self) -> u64 {
        self.owed.iter().fold(self.unassigned, |total, (_, amount)| total.saturating_add(*amount))
    }

    /// Whether the list holds as many scripts as it may (`at_most`, on a chain
    /// [`REWARD_SCRIPTS_AT_MOST`]) before the next chain block pays some of it, whatever its blue
    /// score. A chain block adds one script at most for each blue block it merges, which bounds
    /// the record and the coinbase transaction that pays it (see [`payout_outputs_limit`]).
    pub fn is_full(&self, at_most: usize) -> bool {
        self.owed.len() >= at_most
    }

    /// Takes off the list what the coinbase transaction of a chain block pays, in the order of
    /// the list: all of it where the block is one of those that pay the list out (`whole`), and
    /// nothing at any other block unless the list is full. From a full list everything is taken
    /// but the half of `at_most` scripts that are owed the most (of two owed the same, the one
    /// that came first stays).
    pub fn take_payout(&mut self, whole: bool, at_most: usize) -> Vec<(ScriptPublicKey, u64)> {
        if whole {
            return std::mem::take(&mut self.owed);
        }
        if !self.is_full(at_most) {
            return Vec::new();
        }
        let mut by_amount: Vec<usize> = (0..self.owed.len()).collect();
        by_amount.sort_by_key(|&place| (std::cmp::Reverse(self.owed[place].1), place));
        let mut stays = vec![false; self.owed.len()];
        by_amount.into_iter().take(at_most / 2).for_each(|place| stays[place] = true);
        let (mut kept, mut paid) = (Vec::new(), Vec::new());
        for (entry, stays) in std::mem::take(&mut self.owed).into_iter().zip(stays) {
            if stays { kept.push(entry) } else { paid.push(entry) }
        }
        self.owed = kept;
        paid
    }

    /// The record's contents: the unassigned amount, then for each script its amount, its version
    /// and its length (all little endian, the length in two bytes) and the script
    fn encode(&self) -> Vec<u8> {
        let mut bytes = self.unassigned.to_le_bytes().to_vec();
        for (script, amount) in &self.owed {
            bytes.extend(amount.to_le_bytes());
            bytes.extend(script.version().to_le_bytes());
            bytes.extend((script.script().len() as u16).to_le_bytes());
            bytes.extend(script.script());
        }
        bytes
    }

    fn decode(mut bytes: &[u8]) -> Option<Self> {
        let unassigned;
        (unassigned, bytes) = bytes.split_first_chunk::<8>()?;
        let mut rewards = Self { unassigned: u64::from_le_bytes(*unassigned), owed: Vec::new() };
        while !bytes.is_empty() {
            let (amount, version, length);
            (amount, bytes) = bytes.split_first_chunk::<8>()?;
            (version, bytes) = bytes.split_first_chunk::<2>()?;
            (length, bytes) = bytes.split_first_chunk::<2>()?;
            let script;
            (script, bytes) = bytes.split_at_checked(u16::from_le_bytes(*length) as usize)?;
            rewards.owed.push((
                ScriptPublicKey::new(u16::from_le_bytes(*version), ScriptVec::from_slice(script)),
                u64::from_le_bytes(*amount),
            ));
        }
        Some(rewards)
    }

    pub fn outpoint(&self) -> TransactionOutpoint {
        record_outpoint(6, &[&self.encode()])
    }

    /// The amount of the entry is zero: these coins are in nobody's hands yet, and the amount of
    /// an entry counts coins that are
    pub fn entry(&self, daa_score: u64) -> UtxoEntry {
        record_entry(0, &self.encode(), daa_score)
    }

    /// Recovers the list from a UTXO set entry, if that entry is its record
    pub fn from_utxo(outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Option<Self> {
        if !is_shielded_record(entry) {
            return None;
        }
        let rewards = Self::decode(entry.script_public_key.script())?;
        (rewards.outpoint() == *outpoint).then_some(rewards)
    }
}

/// How many scripts the list of rewards owed holds before the next chain block pays some of it
/// ([`OwedRewards::is_full`]).
///
/// The list is one record of the UTXO set, written anew by every chain block that adds to it, and
/// a node keeps what every block wrote for as long as it keeps blocks (a million of them). So the
/// record has to stay small whoever mines: at this many scripts it is under two thousand bytes,
/// about what the pool's own record took in every block when each block paid its rewards by
/// itself. The sixteen miners owed the most are paid once an interval whatever the others do, and
/// so is every miner as long as fewer than this many addresses are named between two payouts.
pub const REWARD_SCRIPTS_AT_MOST: usize = 32;

/// The most outputs a coinbase transaction can have: those of a list of rewards owed that was one
/// script short of full when a chain block added a script for each block it merged (`k` and its
/// selected parent) and the next one for the red blocks of that. Before rewards were added up a
/// coinbase transaction paid the blocks its own block merged, which are fewer.
pub const fn payout_outputs_limit(ghostdag_k: u64) -> u64 {
    REWARD_SCRIPTS_AT_MOST as u64 + ghostdag_k + 2
}

/// The record of the rewards owed is found through its pointer, written as the pointer of a token
/// pool's tip is (see [`TOKEN_POINTER_PARTS`]): the id of the record in this many records of 64
/// bits each, which say them in the DAA score field of their entry.
pub fn owed_pointer_outpoint(part: usize) -> TransactionOutpoint {
    record_outpoint(7, &[&[part as u8]])
}

/// Where the record of the rewards owed is in the UTXO set seen through `view`. `None` on a chain
/// that has not added up a reward yet.
pub fn owed_rewards_outpoint(view: &impl UtxoView) -> Option<TransactionOutpoint> {
    let mut parts = [0; TOKEN_POINTER_PARTS];
    for (index, part) in parts.iter_mut().enumerate() {
        *part = view.get(&owed_pointer_outpoint(index))?.block_daa_score;
    }
    Some(tip_outpoint(Hash::from_le_u64(parts)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rewards owed are added up by script in the order the scripts came, and the record says
    /// them back as they were: found by its own contents, and by nothing else.
    #[test]
    fn rewards_owed_are_added_up_by_script_and_read_back() {
        let (alice, bob) = (reward_script(&[1; SHIELDED_ADDRESS_SIZE]), reward_script(&[2; SHIELDED_ADDRESS_SIZE]));
        let public = ScriptPublicKey::new(0, ScriptVec::from_slice(&[0x20, 7, 7, 0xac]));
        let mut owed = OwedRewards::default();
        assert_eq!((owed.total(), owed.is_full(REWARD_SCRIPTS_AT_MOST)), (0, false));
        for (script, amount) in [(&alice, 500), (&bob, 300), (&alice, 20), (&public, 1), (&bob, 0), (&alice, 5)] {
            owed.add(script, amount).unwrap();
        }
        owed.unassigned = 40;
        assert_eq!(owed.owed, vec![(alice.clone(), 525), (bob.clone(), 300), (public.clone(), 1)]);
        assert_eq!(owed.total(), 866);
        // A sum that does not fit changes nothing
        assert_eq!(owed.add(&alice, u64::MAX), None);
        assert_eq!(owed.owed[0], (alice.clone(), 525));
        // A script owed nothing is not on the list
        let mut none = OwedRewards::default();
        none.add(&alice, 0).unwrap();
        assert!(none.owed.is_empty());

        let (outpoint, entry) = (owed.outpoint(), owed.entry(77));
        assert_eq!(entry.amount, 0, "coins that are owed are in no entry's amount");
        assert_eq!(OwedRewards::from_utxo(&outpoint, &entry), Some(owed.clone()));
        assert_eq!(OwedRewards::from_utxo(&OwedRewards::default().outpoint(), &entry), None, "the key must match the contents");
        assert_eq!(OwedRewards::from_utxo(&outpoint, &marker_entry(77)), None);
        let empty = OwedRewards::default();
        assert_eq!(OwedRewards::from_utxo(&empty.outpoint(), &empty.entry(1)), Some(empty.clone()));
        assert_ne!(empty.outpoint(), owed.outpoint());
        // The order of the scripts is part of it: it is the order they are paid in
        let mut other = owed.clone();
        other.owed.swap(0, 1);
        assert_ne!(other.outpoint(), owed.outpoint());
        // Cut short, it is no list
        let script = entry.script_public_key.script();
        assert_eq!(OwedRewards::decode(&script[..script.len() - 1]), None);
        assert_eq!(OwedRewards::decode(&script[..7]), None);

        // Full at so many scripts, however much each is owed
        let mut full = OwedRewards::default();
        for i in 0..REWARD_SCRIPTS_AT_MOST {
            assert!(!full.is_full(REWARD_SCRIPTS_AT_MOST));
            full.add(&reward_script(&[i as u8; SHIELDED_ADDRESS_SIZE]), 1).unwrap();
        }
        assert!(full.is_full(REWARD_SCRIPTS_AT_MOST) && !full.is_full(REWARD_SCRIPTS_AT_MOST + 1));
        assert!(full.entry(9).script_public_key.script().len() < 2_000, "the record of a full list stays small");
        assert_eq!(OwedRewards::from_utxo(&full.outpoint(), &full.entry(9)), Some(full));

        // Paid out by the chain block that reaches a multiple of the interval, and by no other
        assert!(crosses_reward_payout_interval(6_000, 1, 6_000));
        assert!(crosses_reward_payout_interval(6_002, 3, 6_000));
        assert!(!crosses_reward_payout_interval(6_001, 1, 6_000));
        assert!(!crosses_reward_payout_interval(11_999, 5, 6_000));
        assert!(crosses_reward_payout_interval(12_000, 1, 6_000));
    }

    /// At a block that pays the list out all of it is taken, at any other nothing, unless the list
    /// is full: then the scripts owed the least are taken and as many as half a full list stay.
    #[test]
    fn a_full_list_pays_the_scripts_owed_the_least_and_keeps_the_rest() {
        let script = |name: u8| reward_script(&[name; SHIELDED_ADDRESS_SIZE]);
        let list = |amounts: &[u64]| OwedRewards {
            unassigned: 9,
            owed: amounts.iter().enumerate().map(|(name, amount)| (script(name as u8), *amount)).collect(),
        };
        let names = |entries: &[(ScriptPublicKey, u64)]| entries.iter().map(|(script, _)| script.script()[0]).collect::<Vec<_>>();

        // Not full: nothing, whatever is owed
        let mut owed = list(&[5, 900, 1]);
        assert!(owed.take_payout(false, 4).is_empty());
        assert_eq!(owed, list(&[5, 900, 1]));
        // A block that pays the list out takes all of it, full or not, in the order of the list
        assert_eq!(owed.take_payout(true, 4), list(&[5, 900, 1]).owed);
        assert_eq!(owed, OwedRewards { unassigned: 9, owed: vec![] });

        // Full at four scripts: the two owed the most stay where they were, the others are paid in
        // the order they came. Two miners that kept their address, four blocks under new ones.
        let mut owed = list(&[1, 700, 1, 1, 300, 1]);
        let paid = owed.take_payout(false, 4);
        assert_eq!(names(&paid), vec![0, 2, 3, 5]);
        assert_eq!((names(&owed.owed), owed.unassigned), (vec![1, 4], 9));
        assert_eq!(paid.iter().map(|(_, amount)| amount).sum::<u64>() + owed.total(), 1 + 700 + 1 + 1 + 300 + 1 + 9);
        // Of scripts owed the same, those that came first stay
        let mut owed = list(&[2, 2, 2, 2, 2]);
        assert_eq!(names(&owed.take_payout(false, 4)), vec![2, 3, 4]);
        assert_eq!(names(&owed.owed), vec![0, 1]);
        // A list that is full at an odd number keeps the smaller half
        let mut owed = list(&[3, 1, 2]);
        assert_eq!(names(&owed.take_payout(false, 3)), vec![1, 2]);
    }

    #[test]
    fn payload_layout() {
        assert_eq!(ShieldedPayload::parse(&[]).unwrap_err(), ShieldedPayloadError::NoActions);
        assert_eq!(ShieldedPayload::parse(&[0; 100]).unwrap_err(), ShieldedPayloadError::NoActions);

        let mut bytes = vec![0u8; payload_size(2)];
        bytes[0] = 2;
        bytes[1] = 3;
        bytes[2..10].copy_from_slice(&(-5000i64).to_le_bytes());
        bytes[10..42].fill(7);
        bytes[HEADER_SIZE..HEADER_SIZE + 32].fill(1); // first nullifier
        bytes[HEADER_SIZE + ACTION_SIZE + 32..HEADER_SIZE + ACTION_SIZE + 64].fill(2); // second commitment
        let payload = ShieldedPayload::parse(&bytes).unwrap();
        assert_eq!(payload.action_count(), 2);
        assert_eq!(payload.flags(), 3);
        assert_eq!(payload.value_balance(), -5000);
        assert_eq!(payload.anchor(), &[7; 32]);
        assert_eq!(payload.nullifiers().collect::<Vec<_>>(), [&[1; 32], &[0; 32]]);
        assert_eq!(payload.commitments().collect::<Vec<_>>(), [&[0; 32], &[2; 32]]);
        assert_eq!(payload.proof().len(), proof_size(2));

        bytes.push(0);
        assert_eq!(
            ShieldedPayload::parse(&bytes).unwrap_err(),
            ShieldedPayloadError::WrongLength(2, payload_size(2), payload_size(2) + 1)
        );
    }

    /// A bundle as far as its layout goes: the action count, the value balance, and a nullifier of
    /// its own in each action
    fn bundle_bytes(actions: u8, value_balance: i64, nullifier: u8) -> Vec<u8> {
        let mut bytes = vec![0u8; payload_size(actions as usize)];
        bytes[0] = actions;
        bytes[2..10].copy_from_slice(&value_balance.to_le_bytes());
        for action in 0..actions {
            bytes[HEADER_SIZE + action as usize * ACTION_SIZE..][..32].fill(nullifier + action);
        }
        bytes
    }

    fn list_payload(bundles: &[([u8; 32], Vec<u8>)]) -> Vec<u8> {
        let mut payload = vec![bundles.len() as u8];
        for (pool, bundle) in bundles {
            payload.extend_from_slice(pool);
            payload.extend_from_slice(bundle);
        }
        payload
    }

    fn list_tx(payload: Vec<u8>) -> Transaction {
        Transaction::new(1, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED_POOLS, 0, payload)
    }

    #[test]
    fn a_list_of_bundles() {
        let (coin, token, other) = ([0; 32], [5; 32], [9; 32]);
        let list = [(coin, bundle_bytes(2, 300, 1)), (token, bundle_bytes(1, -70, 10)), (other, bundle_bytes(3, 0, 20))];
        let tx = list_tx(list_payload(&list));
        let bundles = pool_bundles(&tx).unwrap();
        assert_eq!(bundles.iter().map(|bundle| bundle.pool.as_bytes()).collect::<Vec<_>>(), [coin, token, other]);
        assert_eq!(bundles.iter().map(|bundle| bundle.payload.action_count()).collect::<Vec<_>>(), [2, 1, 3]);
        assert!(bundles[0].is_coin() && !bundles[1].is_coin());
        assert_eq!(declared_actions(&tx), 6);
        assert_eq!(nullifier_outpoints(&tx).len(), 6, "the nullifiers of every pool");

        // Coins move by the coin's bundle alone, and a script reads the bundle of its own token
        assert_eq!(coin_bundle(&tx).unwrap().unwrap().value_balance(), 300);
        assert_eq!(token_pool_balance(&tx, Hash::from_bytes(token)), -70);
        assert_eq!(token_pool_balance(&tx, Hash::from_bytes(other)), 0);
        assert_eq!(token_pool_balance(&tx, Hash::from_bytes([7; 32])), 0, "no bundle for this token");
        assert_eq!(token_pool_balance(&tx, COIN_POOL), 0, "the coin is no token");

        // A list needs no bundle for the coin
        let tokens_only = list_tx(list_payload(&list[1..]));
        assert_eq!(pool_bundles(&tokens_only).unwrap().len(), 2);
        assert!(coin_bundle(&tokens_only).unwrap().is_none());

        // The same bundle as the whole payload of a transaction of the older kind is the coin's
        let single = Transaction::new(0, vec![], vec![], 0, SUBNETWORK_ID_SHIELDED, 0, list[1].1.clone());
        let bundles = pool_bundles(&single).unwrap();
        assert!(bundles.len() == 1 && bundles[0].is_coin());
        assert_eq!(coin_bundle(&single).unwrap().unwrap().value_balance(), -70);
        assert_eq!(token_pool_balance(&single, Hash::from_bytes(token)), 0);
        assert_eq!(declared_actions(&single), 1);

        // A transaction of any other kind carries none, whatever its payload says
        let plain = Transaction::new(0, vec![], vec![], 0, Default::default(), 0, list_payload(&list));
        assert!(pool_bundles(&plain).unwrap().is_empty());
        assert!(coin_bundle(&plain).unwrap().is_none());
        assert_eq!((declared_actions(&plain), nullifier_outpoints(&plain).len()), (0, 0));
    }

    #[test]
    fn a_list_of_bundles_is_written_in_one_way() {
        use ShieldedPayloadError::*;
        let (token, other) = ([5; 32], [9; 32]);
        let parse = |payload: Vec<u8>| pool_bundles(&list_tx(payload)).map(|bundles| bundles.len());
        let good = list_payload(&[(token, bundle_bytes(1, 0, 1)), (other, bundle_bytes(2, 0, 5))]);
        assert_eq!(parse(good.clone()), Ok(2));

        assert_eq!(parse(vec![]), Err(NoBundles));
        assert_eq!(parse(vec![0]), Err(NoBundles));
        assert_eq!(parse(list_payload(&[(token, bundle_bytes(0, 0, 1))])), Err(NoActions));

        // Each pool once, the names rising: so the coin's bundle is the first or is not there
        let twice = list_payload(&[(token, bundle_bytes(1, 0, 1)), (token, bundle_bytes(1, 0, 5))]);
        assert_eq!(parse(twice), Err(PoolsOutOfOrder(1)));
        let falling = list_payload(&[(other, bundle_bytes(1, 0, 1)), (token, bundle_bytes(1, 0, 5))]);
        assert_eq!(parse(falling), Err(PoolsOutOfOrder(1)));
        let coin_last = list_payload(&[(token, bundle_bytes(1, 0, 1)), ([0; 32], bundle_bytes(1, 0, 5))]);
        assert_eq!(parse(coin_last), Err(PoolsOutOfOrder(1)));
        // Names are compared as the 32 bytes they are, first byte first
        let (low, high) = ([[0; 31].as_slice(), &[9]].concat(), [[1].as_slice(), &[0; 31]].concat());
        let by_bytes = |a: &[u8], b: &[u8]| {
            parse(list_payload(&[(a.try_into().unwrap(), bundle_bytes(1, 0, 1)), (b.try_into().unwrap(), bundle_bytes(1, 0, 5))]))
        };
        assert_eq!(by_bytes(&low, &high), Ok(2));
        assert_eq!(by_bytes(&high, &low), Err(PoolsOutOfOrder(1)));

        // Exactly as long as its bundles say
        assert_eq!(parse(good[..good.len() - 1].to_vec()), Err(Truncated(1)));
        assert_eq!(parse(good[..1 + 32].to_vec()), Err(Truncated(0)));
        assert_eq!(parse(good[..1 + 20].to_vec()), Err(Truncated(0)));
        assert_eq!(parse([good.clone(), vec![0; 3]].concat()), Err(TrailingBytes(3)));
        let mut one_more = good.clone();
        one_more[0] = 3;
        assert_eq!(parse(one_more), Err(Truncated(2)));
        let mut one_less = good.clone();
        one_less[0] = 1;
        assert_eq!(parse(one_less), Err(TrailingBytes(32 + payload_size(2))));

        // The count the mass is priced by is there whatever the payload holds
        for payload in [vec![], vec![255], vec![255; 40], good[..good.len() - 1].to_vec(), [vec![9], vec![255; 9000]].concat()] {
            declared_actions(&list_tx(payload));
        }
        assert_eq!(declared_actions(&list_tx(good)), 3);
    }

    #[test]
    fn token_pool_records() {
        use crate::utxo::utxo_collection::UtxoCollection;
        let (pool, other) = (Hash::from_bytes([5; 32]), Hash::from_bytes([6; 32]));
        let tip = ShieldedTip { pool_balance: 5, frontier: vec![9; 40] };

        // The tip record: keyed by the pool and its contents, and never the coin's
        assert_ne!(tip.token_outpoint(pool), tip.outpoint());
        assert_ne!(tip.token_outpoint(pool), tip.token_outpoint(other));
        assert_ne!(ShieldedTip { pool_balance: 6, ..tip.clone() }.token_outpoint(pool), tip.token_outpoint(pool));
        let entry = tip.token_entry(77);
        assert_eq!(entry.amount, 0, "tokens are not coins: the UTXO set's coin total is left alone");
        assert_eq!(ShieldedTip::from_token_utxo(pool, &tip.token_outpoint(pool), &entry), Some(tip.clone()));
        assert_eq!(ShieldedTip::from_token_utxo(other, &tip.token_outpoint(pool), &entry), None, "another pool's");
        assert_eq!(ShieldedTip::from_token_utxo(pool, &tip.token_outpoint(pool), &marker_entry(77)), None);
        assert_eq!(ShieldedTip::from_utxo(&tip.token_outpoint(pool), &entry), None, "not taken for the coin's tip");
        assert_eq!(ShieldedTip::from_token_utxo(pool, &tip.outpoint(), &tip.entry(77)), None, "nor the coin's tip for a token's");

        // Anchors are kept by pool
        assert_eq!(pool_anchor_outpoint(COIN_POOL, &[1; 32]), anchor_outpoint(&[1; 32]));
        assert_ne!(pool_anchor_outpoint(pool, &[1; 32]), anchor_outpoint(&[1; 32]));
        assert_ne!(pool_anchor_outpoint(pool, &[1; 32]), pool_anchor_outpoint(other, &[1; 32]));

        // The pointer: four records under the pool's name which together are the id of the tip record
        let mut utxos = UtxoCollection::new();
        assert_eq!(token_tip_outpoint(pool, &utxos), None);
        let parts = tip.token_outpoint(pool).transaction_id.to_le_u64();
        for (index, part) in parts.into_iter().enumerate() {
            assert_eq!(token_tip_outpoint(pool, &utxos), None, "all four or none");
            let entry = token_pointer_entry(part);
            assert_eq!((entry.amount, entry.block_daa_score, entry.script_public_key.script().len()), (0, part, 0));
            utxos.insert(token_pointer_outpoint(pool, index), entry);
        }
        assert_eq!(token_tip_outpoint(pool, &utxos), Some(tip.token_outpoint(pool)));
        assert_eq!(token_tip_outpoint(other, &utxos), None);
        let outpoints: std::collections::HashSet<_> = (0..TOKEN_POINTER_PARTS)
            .flat_map(|part| [token_pointer_outpoint(pool, part), token_pointer_outpoint(other, part)])
            .collect();
        assert_eq!(outpoints.len(), 2 * TOKEN_POINTER_PARTS);
    }

    #[test]
    fn reward_seeds_differ_by_coinbase_and_output() {
        let (rho, seed) = reward_note_seeds(Hash::from_bytes([3; 32]), 0);
        assert_ne!(rho, seed);
        assert_eq!(rho[31] & 0xc0, 0, "below 2^254, so a canonical field element");
        assert_eq!(reward_note_seeds(Hash::from_bytes([3; 32]), 0), (rho, seed));
        assert_ne!(reward_note_seeds(Hash::from_bytes([3; 32]), 1).0, rho);
        assert_ne!(reward_note_seeds(Hash::from_bytes([4; 32]), 0).0, rho);
    }

    #[test]
    fn the_reward_anchor_interval_is_crossed_once() {
        // A selected parent at 99 and a block at 100 or beyond: the block reaches the multiple
        assert!(crosses_reward_anchor_interval(REWARD_ANCHOR_INTERVAL, 1));
        assert!(crosses_reward_anchor_interval(REWARD_ANCHOR_INTERVAL + 2, 3));
        // Its child does not, nor does anything on the way to the next multiple
        assert!(!crosses_reward_anchor_interval(REWARD_ANCHOR_INTERVAL + 1, 1));
        assert!(!crosses_reward_anchor_interval(2 * REWARD_ANCHOR_INTERVAL - 1, 5));
        assert!(!crosses_reward_anchor_interval(1, 1));
    }

    #[test]
    fn records_do_not_collide() {
        let tip = ShieldedTip { pool_balance: 5, frontier: vec![9; 40] };
        let outpoints = [nullifier_outpoint(&[1; 32]), anchor_outpoint(&[1; 32]), tip.outpoint()];
        assert_ne!(outpoints[0], outpoints[1]);
        assert_ne!(outpoints[1], outpoints[2]);

        assert_eq!(ShieldedTip::from_utxo(&tip.outpoint(), &tip.entry(77)), Some(tip.clone()));
        assert_eq!(ShieldedTip::from_utxo(&outpoints[0], &marker_entry(77)), None);
        assert_eq!(ShieldedTip::from_utxo(&outpoints[0], &tip.entry(77)), None, "the key must match the contents");
        assert_ne!(ShieldedTip { pool_balance: 6, ..tip.clone() }.outpoint(), tip.outpoint());
    }
}
