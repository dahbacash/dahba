//! Tokens: the rules every Dahba token follows, and what a wallet reads of one from the chain.
//!
//! Nothing here is a rule of the chain. A token is a script, written in what the chain already runs,
//! and the chain keeps it honest. What the chain gives a token:
//!
//! - **An id nobody can forge.** The chain tracks which outputs descend from the transaction that
//!   launched a token (`TransactionOutput::covenant`), and nobody can put that id on an output except by
//!   spending one that carries it.
//! - **A private market of its own**, named by that id, and one fact about it a script can read: how much
//!   of the token a transaction moves into or out of the market (`OpCovPoolBalance`).
//!
//! The rest is these rules.
//!
//! - **A holding is one output.** Its script is `<amount> <price> <owner> <what the token is> <the rules>`,
//!   behind a script hash. Amount and price are 8 bytes each. Price 0 means not for sale.
//! - **The owner is an address**, any kind of it: 32 bytes, the hash of the address's script. The owner
//!   moves a holding by spending coins of that address in the same transaction. The address signs for
//!   the whole transaction as it does for any payment, so a token is held by the same keys as coins
//!   are, the quantum-safe ones included, and by whatever kinds of address come later.
//! - **Or it is bought.** A holding with a price can be taken by anyone whose transaction pays the owner
//!   that price, at the output with the holding's own position among the inputs.
//! - **Nothing is made or lost.** The token inputs of a transaction (one or two) and its token outputs
//!   (one or two) hold the same total, no output holds less than nothing, and every output is again a
//!   holding of the same token under the same rules.
//! - **A reserve** is a holding whose owner is the token itself (the owner field holds the token's id).
//!   It stands for the tokens that are private right now. Anyone may spend a reserve, because the rules
//!   leave nothing to take: what the reserves of a transaction hold going in, less what they hold going
//!   out, is exactly what the transaction takes out of the token's pool, and the coins they sit on never
//!   go down.
//!
//! - **A market** is a holding whose owner is [`MARKET`], a word no address hashes to. A token
//!   launched into one trades against coins there and nowhere needs to move to later. The tokens in
//!   the market are the holding's amount; the coins are the ones the holding sits on. Anyone may
//!   spend it, and the rules hold whoever does to the market's price: tokens times coins never goes
//!   down, every trade leaves a fee in the market, and the fees leave it only to the platform and to
//!   whoever launched the token. See [`crate::market`] for the same sums in plain code. (A token's
//!   pool is another thing: its private side.)
//! - **A market beside the supply.** A token can also be launched with its supply in one holding and
//!   its market in a second one that holds coins and no tokens: a token that stands for something
//!   kept elsewhere, where whoever keeps it hands the tokens out. Such a market sells its coins for
//!   the token. With no tokens in it there is no price, so its price counts virtual tokens on top of
//!   the ones it holds, as the other kind counts virtual coins: they set the price it starts at, and
//!   since nobody can take a token out that was never put in, its coins never sell for less.
//!   Whoever launched it (the creator's address) may move coins and tokens into and out of such a
//!   market as they see fit: the coins in it were theirs. No other market has anyone who can.
//!
//! So at any time the reserves hold what the private pool holds, and the public holdings, the market
//! and the reserves together are the supply.
//!
//! **What the token is** ([`Descriptor`]) rides in every holding: its name, its ticker, its supply, and
//! where it was launched. No script reads it. It is there for wallets: the id of a token commits to its
//! launch, a launch by these rules makes one holding, and the descriptor says which. So from any one
//! holding, or from a private payment that carries the descriptor as its note, a wallet works the id out
//! again and knows three things without asking anybody: the name it shows is the token's own, the supply
//! is what was launched, and every holding of that id follows these rules.

use kaspa_addresses::{Address, Prefix, Version};
use kaspa_consensus_core::{
    hashing::covenant_id::covenant_id,
    tx::{ScriptPublicKey, TransactionOutpoint, TransactionOutput},
};
use kaspa_hashes::Hash;
use kaspa_txscript::{
    opcodes::codes::*,
    pay_to_address_script, pay_to_script_hash_script,
    script_builder::{ScriptBuilder, ScriptBuilderResult},
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// The longest name of a token, in bytes
pub const NAME_LEN: usize = 32;
/// The longest ticker of a token, in bytes
pub const TICKER_LEN: usize = 12;
/// The most decimals a token counts in
pub const MAX_DECIMALS: u8 = 18;
/// The descriptor in bytes: its version, where the token was launched (36), the coins its first holding
/// sat on (8), the supply (8), the first owner (32), the decimals (1), the ticker, the name, and 32 bytes
/// kept for later
pub const DESCRIPTOR_LEN: usize = 1 + 36 + 8 + 8 + 32 + 1 + TICKER_LEN + NAME_LEN + 32 + MARKET_TERMS_LEN;
/// What a descriptor ends with, the terms of the token's market: who launched the token (32), their
/// part of every trade (2), the coins the market's price counts on top of the ones it holds (8), the
/// tokens it counts on top of the ones it holds (8), and the coins of a market launched beside the
/// supply (8). The rules read the first four out of the descriptor a holding carries, so they are
/// numbers as a script reads them: the lowest byte first.
const MARKET_TERMS_LEN: usize = 32 + 2 + 8 + 8 + 8;
const CREATOR_AT: usize = DESCRIPTOR_LEN - MARKET_TERMS_LEN;
const CREATOR_FEE_AT: usize = CREATOR_AT + 32;
const VIRTUAL_COINS_AT: usize = CREATOR_FEE_AT + 2;
const VIRTUAL_TOKENS_AT: usize = VIRTUAL_COINS_AT + 8;
const DESCRIPTOR_VERSION: u8 = 3;

/// The owner of a token's market. No address has a script that hashes to this, so no key opens a market:
/// the rules alone say what a transaction may do with one.
pub const MARKET: [u8; 32] = *b"DAH token market: no one owns it";
/// What every trade in a market leaves there for the platform, in hundredths of a percent of the coins
/// it moves
pub const PLATFORM_FEE_BPS: u16 = 100;
/// The most whoever launches a token can ask of every trade, in hundredths of a percent
pub const MAX_CREATOR_FEE_BPS: u16 = 300;
/// The most coins a market's price counts on top of the ones it holds, in sompi: a billion coins. Far
/// more than any market starts at, and far enough under what a script can count that the sums of a
/// trade cannot run over.
pub const MAX_VIRTUAL_COINS: u64 = 100_000_000_000_000_000;

/// Where the platform's part of every market's fees is paid: the public address of the Purity fee
/// wallet, `dahba1qtx984rrf3dvgpqhnl4djpk04g2ny9dhmsddnkee3hgxc2v0zvw5uqm05thll` on the main network
/// and the same script on every other. This is the script hash that address stands for.
///
/// The rules of every token commit to it ([`rules`]), so it cannot change for a token once that token
/// is launched, and another address here means other rules, and other ids, for every token after.
const PLATFORM: [u8; 32] = [
    0xcc, 0x53, 0xd4, 0x63, 0x4c, 0x5a, 0xc4, 0x04, 0x17, 0x9f, 0xea, 0xd9, 0x06, 0xcf, 0xaa, 0x15, 0x32, 0x15, 0xb7, 0xdc, 0x1a,
    0xd9, 0xdb, 0x39, 0x8d, 0xd0, 0x6c, 0x29, 0x8f, 0x13, 0x1d, 0x4e,
];

/// The script that pays the platform ([`PLATFORM`])
pub fn platform_script() -> ScriptPublicKey {
    pay_to_address_script(&Address::new(Prefix::Mainnet, Version::ScriptHash, &PLATFORM))
}

/// What comes before a descriptor where it travels outside a script: in the launch transaction's
/// payload, and in the note of a private payment
pub(crate) const DESCRIPTOR_MARK: [u8; 5] = *b"DAHT\x01";

/// What comes before the note of a token payment in its transaction's payload
const NOTE_MARK: [u8; 5] = *b"DAHN\x01";
/// The longest note a token payment carries, in bytes: room for an address of any other chain and
/// a word that says which
pub const MAX_NOTE_LEN: usize = 96;

/// The payload of a public payment of a token that carries `note`: a few bytes for whoever is
/// paid, in the open. A payment to the keeper of a token that stands for something kept elsewhere
/// says there where that something is to be paid out. `None` for no note, or one too long.
pub fn note_payload(note: &[u8]) -> Option<Vec<u8>> {
    (!note.is_empty() && note.len() <= MAX_NOTE_LEN).then(|| [&NOTE_MARK[..], note].concat())
}

/// The note a transaction's payload carries, where it carries one
pub fn read_note(payload: &[u8]) -> Option<&[u8]> {
    payload.strip_prefix(&NOTE_MARK[..]).filter(|note| !note.is_empty() && note.len() <= MAX_NOTE_LEN)
}

/// What a transaction input that spends a holding commits to spend on its script, in compute budget
/// units. The rules hash a holding's script up to four times, which comes to half again what every
/// input is given for free; two units on top leave room. The sums of a market add next to nothing to
/// that. A test measures it.
pub const TOKEN_INPUT_BUDGET: u16 = 2;

/// What one holding says: how much, for how much, whose
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TokenState {
    pub amount: i64,
    /// Coins (in sompi) the owner asks for the whole holding; 0 = not for sale. A market is never for
    /// sale: it counts the fees it owes here.
    pub price: i64,
    /// The owner: the hash of an address's script ([`owner_of`]), the token's id for a reserve, or
    /// [`MARKET`] for the market the token trades in
    pub owner: [u8; 32],
}

impl TokenState {
    pub fn new(amount: i64, owner: [u8; 32]) -> Self {
        Self { amount, price: 0, owner }
    }

    pub fn for_sale(self, price: i64) -> Self {
        Self { price, ..self }
    }

    /// A reserve of token `id`: a holding whose owner is the token itself
    pub fn reserve(amount: i64, id: Hash) -> Self {
        Self::new(amount, id.as_bytes())
    }

    pub fn is_reserve_of(&self, id: Hash) -> bool {
        self.owner == id.as_bytes()
    }

    /// The market of a token: the `tokens` in it, and how much of the coins it sits on are `fees` owed
    /// to the platform and to whoever launched the token (kept where another holding keeps its price)
    pub fn market(tokens: i64, fees: i64) -> Self {
        Self { amount: tokens, price: fees, owner: MARKET }
    }

    pub fn is_market(&self) -> bool {
        self.owner == MARKET
    }

    /// The state nothing holds: what stands in a spend for an output or an input that is not there
    const NOBODY: Self = Self { amount: 0, price: 0, owner: [0; 32] };
}

/// The owner field of the holdings an address owns: the hash of its script as a script reads it
/// (`OpTxInputSpk`: the version, then the script)
pub fn owner_of(script_public_key: &ScriptPublicKey) -> [u8; 32] {
    let mut state = blake2b_simd::Params::new().hash_length(32).to_state();
    state.update(&script_public_key.version().to_be_bytes()).update(script_public_key.script());
    state.finalize().as_bytes().try_into().expect("a hash of 32 bytes")
}

/// What a token is, fixed at its launch
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Descriptor {
    /// The first input of the launch transaction
    pub launch_outpoint: TransactionOutpoint,
    /// The coins the first holding sat on
    pub launch_coins: u64,
    /// How many there are, in the token's smallest unit. No more can be made.
    pub supply: u64,
    /// Who held the supply at the launch
    pub launch_owner: [u8; 32],
    /// How many decimals the token counts in
    pub decimals: u8,
    pub ticker: String,
    pub name: String,
    /// Kept for later (the hash of more to know about the token); zeros now
    pub extra: [u8; 32],
    /// Who launched it, as an owner hash ([`owner_of`]), for a token launched into a market
    /// (`launch_owner` is [`MARKET`]): the creator's part of the market's fees is paid there. Zeros for a
    /// token with no market.
    pub creator: [u8; 32],
    /// The creator's part of every trade in the market, in hundredths of a percent: at most
    /// [`MAX_CREATOR_FEE_BPS`], and nothing for a token with no market
    pub creator_fee_bps: u16,
    /// Coins the market's price counts on top of the ones it holds, in sompi: they set the price the
    /// market starts at. At most [`MAX_VIRTUAL_COINS`], and nothing for a token with no market.
    pub virtual_coins: u64,
    /// Tokens the market's price counts on top of the ones it holds, in the token's smallest unit:
    /// for a market launched beside the supply (`pool_coins`), which starts with no tokens in it,
    /// they set the price its coins start at. Nothing for any other token.
    pub virtual_tokens: u64,
    /// The coins of a market launched beside the supply, in sompi: the launch then makes a second
    /// holding, the market, with these coins and no tokens, while the supply goes to `launch_owner`.
    /// Nothing for a token with no market and for one launched into its market.
    pub pool_coins: u64,
}

/// Why a token cannot be described as asked
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorError {
    Name,
    Ticker,
    Supply,
    Decimals,
    /// The terms of its market: a fee or virtual coins past the most there can be, or any of them
    /// for a token that is not launched into a market
    Market,
}

fn padded<const N: usize>(text: &str) -> [u8; N] {
    let mut bytes = [0; N];
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    bytes
}

fn unpadded(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last.saturating_add(1));
    std::str::from_utf8(&bytes[..end]).ok().map(str::to_owned)
}

impl Descriptor {
    /// Checks what a descriptor says the way every wallet does before it shows a token: a name of 1 to
    /// 32 bytes with no control characters and no space at either end, a ticker of 1 to 12 capital
    /// letters and digits, a supply above zero that a script can count, at most 18 decimals, and
    /// market terms within their bounds (none at all for a token that is not launched into a market)
    pub fn check(&self) -> Result<(), DescriptorError> {
        let name_ok = !self.name.is_empty()
            && self.name.len() <= NAME_LEN
            && self.name.trim() == self.name
            && !self.name.chars().any(char::is_control);
        if !name_ok {
            return Err(DescriptorError::Name);
        }
        let ticker_ok = !self.ticker.is_empty()
            && self.ticker.len() <= TICKER_LEN
            && self.ticker.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        if !ticker_ok {
            return Err(DescriptorError::Ticker);
        }
        if self.supply == 0 || i64::try_from(self.supply).is_err() {
            return Err(DescriptorError::Supply);
        }
        if self.decimals > MAX_DECIMALS {
            return Err(DescriptorError::Decimals);
        }
        let terms_ok = self.creator_fee_bps <= MAX_CREATOR_FEE_BPS && self.virtual_coins <= MAX_VIRTUAL_COINS;
        let market_ok = if self.launch_owner == MARKET {
            terms_ok && self.virtual_tokens == 0 && self.pool_coins == 0
        } else if self.pool_coins > 0 {
            // A market with no tokens in it has a price only by the virtual ones. With them every
            // amount the rules add up stays one a script can count.
            let countable = self.supply.checked_add(self.virtual_tokens).is_some_and(|most| i64::try_from(most).is_ok());
            // Its fees are tokens, and all the platform's: whoever launched it has no part
            let no_part = self.creator_fee_bps == 0;
            terms_ok && no_part && self.virtual_tokens > 0 && countable && i64::try_from(self.pool_coins).is_ok()
        } else {
            self.creator == [0; 32]
                && self.creator_fee_bps == 0
                && self.virtual_coins == 0
                && self.virtual_tokens == 0
                && self.pool_coins == 0
        };
        if !market_ok {
            return Err(DescriptorError::Market);
        }
        Ok(())
    }

    /// Whether the token has a market to trade in: it was launched into one, or with one beside
    /// its supply
    pub fn has_market(&self) -> bool {
        self.launch_owner == MARKET || self.pool_coins > 0
    }

    /// The position of the launch's output that is the token's market, for a token that has one:
    /// the first holding for a token launched into its market, the one after the supply for a
    /// market launched beside it
    pub fn market_output(&self) -> Option<u32> {
        match (self.launch_owner == MARKET, self.pool_coins > 0) {
            (true, _) => Some(LAUNCH_OUTPUT),
            (false, true) => Some(LAUNCH_OUTPUT.saturating_add(1)),
            (false, false) => None,
        }
    }

    /// The descriptor as it rides in a holding. Only one that passes [`Self::check`] has bytes.
    pub fn to_bytes(&self) -> [u8; DESCRIPTOR_LEN] {
        debug_assert!(self.check().is_ok());
        let mut bytes = Vec::with_capacity(DESCRIPTOR_LEN);
        bytes.push(DESCRIPTOR_VERSION);
        bytes.extend_from_slice(&self.launch_outpoint.transaction_id.as_bytes());
        bytes.extend_from_slice(&self.launch_outpoint.index.to_le_bytes());
        bytes.extend_from_slice(&self.launch_coins.to_le_bytes());
        bytes.extend_from_slice(&self.supply.to_le_bytes());
        bytes.extend_from_slice(&self.launch_owner);
        bytes.push(self.decimals);
        bytes.extend_from_slice(&padded::<TICKER_LEN>(&self.ticker));
        bytes.extend_from_slice(&padded::<NAME_LEN>(&self.name));
        bytes.extend_from_slice(&self.extra);
        bytes.extend_from_slice(&self.creator);
        bytes.extend_from_slice(&self.creator_fee_bps.to_le_bytes());
        bytes.extend_from_slice(&self.virtual_coins.to_le_bytes());
        bytes.extend_from_slice(&self.virtual_tokens.to_le_bytes());
        bytes.extend_from_slice(&self.pool_coins.to_le_bytes());
        bytes.try_into().expect("the parts add up to the length")
    }

    /// Reads a descriptor, and answers only with one that passes [`Self::check`] and reads back as the
    /// same bytes: a token has one descriptor, to the byte
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; DESCRIPTOR_LEN] = bytes.try_into().ok()?;
        let (version, rest) = bytes.split_first()?;
        if *version != DESCRIPTOR_VERSION {
            return None;
        }
        let (transaction_id, rest) = rest.split_at(32);
        let (index, rest) = rest.split_at(4);
        let (launch_coins, rest) = rest.split_at(8);
        let (supply, rest) = rest.split_at(8);
        let (launch_owner, rest) = rest.split_at(32);
        let (decimals, rest) = rest.split_first()?;
        let (ticker, rest) = rest.split_at(TICKER_LEN);
        let (name, rest) = rest.split_at(NAME_LEN);
        let (extra, rest) = rest.split_at(32);
        let (creator, rest) = rest.split_at(32);
        let (creator_fee_bps, rest) = rest.split_at(2);
        let (virtual_coins, rest) = rest.split_at(8);
        let (virtual_tokens, pool_coins) = rest.split_at(8);
        let descriptor = Self {
            launch_outpoint: TransactionOutpoint::new(
                Hash::from_bytes(transaction_id.try_into().ok()?),
                u32::from_le_bytes(index.try_into().ok()?),
            ),
            launch_coins: u64::from_le_bytes(launch_coins.try_into().ok()?),
            supply: u64::from_le_bytes(supply.try_into().ok()?),
            launch_owner: launch_owner.try_into().ok()?,
            decimals: *decimals,
            ticker: unpadded(ticker)?,
            name: unpadded(name)?,
            extra: extra.try_into().ok()?,
            creator: creator.try_into().ok()?,
            creator_fee_bps: u16::from_le_bytes(creator_fee_bps.try_into().ok()?),
            virtual_coins: u64::from_le_bytes(virtual_coins.try_into().ok()?),
            virtual_tokens: u64::from_le_bytes(virtual_tokens.try_into().ok()?),
            pool_coins: u64::from_le_bytes(pool_coins.try_into().ok()?),
        };
        (descriptor.check().is_ok() && descriptor.to_bytes() == *bytes).then_some(descriptor)
    }

    /// The descriptor as it travels outside a script: after a mark that says what follows
    pub fn to_marked_bytes(&self) -> Vec<u8> {
        [&DESCRIPTOR_MARK[..], &self.to_bytes()[..]].concat()
    }

    /// Reads a descriptor from the start of `bytes`, where one is marked there. What follows it is not
    /// looked at (the note of a private payment is longer than a descriptor).
    pub fn from_marked_bytes(bytes: &[u8]) -> Option<Self> {
        let rest = bytes.strip_prefix(&DESCRIPTOR_MARK[..])?;
        Self::from_bytes(rest.get(..DESCRIPTOR_LEN)?)
    }

    /// What a launch says in its payload: the descriptor after its mark and, for a token with a
    /// market, the script of the address `creator` names. A holding names the creator by a hash, and
    /// whoever pays a market's fees out has to pay the creator at the script itself: this is where
    /// anyone can read it.
    pub fn to_launch_payload(&self, creator_script: Option<&ScriptPublicKey>) -> Vec<u8> {
        let mut payload = self.to_marked_bytes();
        let said = creator_script.filter(|script| self.has_market() && owner_of(script) == self.creator);
        if let Some((script, len)) = said.and_then(|script| Some((script, u8::try_from(script.script().len()).ok()?))) {
            payload.extend_from_slice(&script.version().to_le_bytes());
            payload.push(len);
            payload.extend_from_slice(script.script());
        }
        payload
    }

    /// The script of the creator's address, where the payload of the token's launch says it. Only the
    /// one `creator` names is answered.
    pub fn creator_script(&self, launch_payload: &[u8]) -> Option<ScriptPublicKey> {
        let rest = launch_payload.strip_prefix(&DESCRIPTOR_MARK[..])?.get(DESCRIPTOR_LEN..)?;
        let (version, rest) = rest.split_at_checked(2)?;
        let (len, rest) = rest.split_first()?;
        let script = ScriptPublicKey::from_vec(u16::from_le_bytes(version.try_into().ok()?), rest.get(..usize::from(*len))?.to_vec());
        (owner_of(&script) == self.creator).then_some(script)
    }

    /// What every holding of the token ends with: the descriptor, and the rules
    pub fn tail(&self) -> Vec<u8> {
        tail_of(&self.to_bytes())
    }

    /// The state of the holding the launch gives the supply to
    pub fn launch_state(&self) -> TokenState {
        // `check` holds the supply to what an amount can be
        TokenState::new(i64::try_from(self.supply).unwrap_or(i64::MAX), self.launch_owner)
    }

    /// The holdings the launch makes, each with the coins it sits on, in the order of the launch's
    /// outputs: the supply, and after it the market of a token launched with one beside its supply
    pub fn launch_states(&self) -> Vec<(TokenState, u64)> {
        let mut states = vec![(self.launch_state(), self.launch_coins)];
        if self.launch_owner != MARKET && self.pool_coins > 0 {
            states.push((TokenState::market(0, 0), self.pool_coins));
        }
        states
    }

    /// The first output the launch transaction binds to the token: the supply
    pub fn launch_output(&self) -> TransactionOutput {
        TransactionOutput::new(self.launch_coins, holding_spk(&self.launch_state(), &self.tail()))
    }

    /// The id of the token this describes. The chain gives a token the id of its launch: where it was
    /// launched from, and the outputs it was launched into. A token whose id is this one was launched
    /// into the holdings the descriptor says and no other, under these rules, so every holding of it
    /// follows them.
    pub fn id(&self) -> Hash {
        let tail = self.tail();
        let outputs: Vec<TransactionOutput> =
            self.launch_states().iter().map(|(state, coins)| TransactionOutput::new(*coins, holding_spk(state, &tail))).collect();
        let bound: Vec<(u32, &TransactionOutput)> = (LAUNCH_OUTPUT..).zip(outputs.iter()).collect();
        covenant_id(self.launch_outpoint, bound.into_iter())
    }

    /// An amount of the token as text, in whole tokens, without trailing zeroes
    pub fn format(&self, amount: u64) -> String {
        format_units(amount, self.decimals)
    }

    /// Reads an amount of whole tokens, with no more decimals than the token has
    pub fn parse(&self, text: &str) -> Option<u64> {
        parse_units(text, self.decimals)
    }
}

/// How many of the smallest unit make one whole token of a token that counts in `decimals`
fn unit(decimals: u8) -> u64 {
    // No token counts in more decimals than fit (`Descriptor::check`)
    10u64.checked_pow(u32::from(decimals)).unwrap_or(1)
}

/// An amount in a token's smallest unit as text, in whole tokens, without trailing zeroes
pub fn format_units(amount: u64, decimals: u8) -> String {
    let unit = unit(decimals);
    let (whole, fraction) = (amount.checked_div(unit).unwrap_or(amount), amount.checked_rem(unit).unwrap_or(0));
    match fraction {
        0 => whole.to_string(),
        _ => format!("{whole}.{}", format!("{fraction:0width$}", width = usize::from(decimals)).trim_end_matches('0')),
    }
}

/// Reads an amount of whole tokens into the token's smallest unit: no more decimals than the token
/// counts in, and no more than a script can count
pub fn parse_units(text: &str, decimals: u8) -> Option<u64> {
    let text = text.trim().replace(',', "");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty() && fraction.is_empty()
        || fraction.len() > usize::from(decimals)
        || !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let whole: u64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let fraction: u64 = match decimals {
        0 => 0,
        decimals => format!("{fraction:0<width$}", width = usize::from(decimals)).parse().ok()?,
    };
    let amount = whole.checked_mul(unit(decimals))?.checked_add(fraction)?;
    i64::try_from(amount).is_ok().then_some(amount)
}

/// The position of the launch transaction's output that is the token's first holding
pub const LAUNCH_OUTPUT: u32 = 0;

/// The rules with one of their checks taken out. Only the tests use anything but `Nothing`: a check that
/// can be taken out without a cheat getting through is a check nobody has seen work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Without {
    Nothing,
    /// "The owner spends coins of the owning address in the same transaction"
    OwnerSpends,
    /// "A holding with price 0 is not for sale"
    ForSale,
    /// "The buyer pays at least the price"
    Price,
    /// "The price is paid to the owner"
    Payee,
    /// "No token output holds less than nothing"
    PositiveAmounts,
    /// "What goes out is what came in"
    EqualTotals,
    /// "The reserves move by what the transaction moves out of the token's pool"
    ReserveMatchesPool,
    /// "The coins the reserves sit on do not go down"
    ReserveCoins,
    /// "A transaction makes no market and ends none"
    OneMarket,
    /// "The market goes on as the first token output"
    MarketFirst,
    /// "Tokens times coins does not go down"
    MarketPrice,
    /// "A trade leaves its fee in the market"
    MarketFee,
    /// "A transaction that pays the fees out trades nothing"
    PayoutTradesNothing,
    /// "The platform is paid at least its part"
    PlatformPaid,
    /// "The platform's part is paid to the platform"
    PlatformPayee,
    /// "The creator is paid at least their part"
    CreatorPaid,
    /// "The creator's part is paid to the creator"
    CreatorPayee,
    /// "Who moves a market as its keeper spends coins of the creator's address"
    KeeperSpends,
    /// "Only a market launched beside the supply has a keeper"
    KeeperBesideSupply,
    /// "The fees a market owes in tokens are tokens it holds"
    FeesHeld,
}

const P2SH_PREFIX: [u8; 4] = [0, 0, OpBlake2b, OpData32];
const P2SH_SUFFIX: [u8; 1] = [OpEqual];

/// Pushes the id of the token this input spends a holding of (zeros when the output carries none)
fn own_id(b: &mut ScriptBuilder) -> ScriptBuilderResult<()> {
    b.add_op(OpTxInputIndex)?.add_op(OpInputCovenantId)?;
    Ok(())
}

/// Pushes what the holding being spent ends with, descriptor and rules: the last `tail_len` bytes of
/// this input's signature script, which ends with the script being run
fn own_tail(b: &mut ScriptBuilder, tail_len: i64) -> ScriptBuilderResult<()> {
    b.add_op(OpTxInputIndex)?
        .add_op(OpTxInputIndex)?
        .add_op(OpTxInputScriptSigLen)?
        .add_op(OpDup)?
        .add_i64(tail_len)?
        .add_op(OpSub)?
        .add_op(OpSwap)?
        .add_op(OpTxInputScriptSigSubstr)?;
    Ok(())
}

/// Pushes `len` bytes of the descriptor the holding being spent carries, from byte `at` on, read out
/// of this input's signature script like [`own_tail`]
fn own_descriptor_part(b: &mut ScriptBuilder, tail_len: i64, at: usize, len: usize) -> ScriptBuilderResult<()> {
    // The descriptor starts two bytes into the tail: after its push opcode and its length
    let from_end = tail_len.saturating_sub(2).saturating_sub(i64::try_from(at).expect("inside a descriptor"));
    b.add_op(OpTxInputIndex)?
        .add_op(OpTxInputIndex)?
        .add_op(OpTxInputScriptSigLen)?
        .add_i64(from_end)?
        .add_op(OpSub)?
        .add_op(OpDup)?
        .add_i64(i64::try_from(len).expect("inside a descriptor"))?
        .add_op(OpAdd)?
        .add_op(OpTxInputScriptSigSubstr)?;
    Ok(())
}

/// Pushes a copy of the item `depth` places under the top of the stack
fn pick(b: &mut ScriptBuilder, depth: i64) -> ScriptBuilderResult<()> {
    match depth {
        0 => b.add_op(OpDup)?,
        1 => b.add_op(OpOver)?,
        _ => b.add_i64(depth)?.add_op(OpPick)?,
    };
    Ok(())
}

// Where the states the spender hands over sit once it is settled who may spend, counted from the top
// of the stack: `[output 2] [output 1] [other input] [own]`, each `amount price owner`
const OWN_PRICE: i64 = 1;
const OWN_AMOUNT: i64 = 2;
const OTHER_OWNER: i64 = 3;
const OUT1_OWNER: i64 = 6;
const OUT1_PRICE: i64 = 7;
const OUT1_AMOUNT: i64 = 8;
const OUT2_OWNER: i64 = 9;

/// A transaction makes no market and ends none: as many of its token inputs are a market (one, or none)
/// as of its token outputs. So a token has the market it was launched into, or it has none, for good.
/// An input or an output that is not there counts for nothing, whatever the spender says of it.
/// Leaves the stack as it finds it. Whether this input is the market is on top of the other stack, and
/// stays there.
fn one_market(b: &mut ScriptBuilder, without: Without) -> ScriptBuilderResult<()> {
    b.add_op(OpFromAltStack)?.add_op(OpDup)?.add_op(OpToAltStack)?;
    b.add_data(&MARKET)?;
    // [own is the market] [MARKET]
    b.add_op(OpDup)?;
    pick(b, OTHER_OWNER.saturating_add(3))?;
    b.add_op(OpEqual)?;
    own_id(b)?;
    b.add_op(OpCovInputCount)?.add_i64(2)?.add_op(OpEqual)?.add_op(OpBoolAnd)?;
    b.add_op(OpRot)?.add_op(OpAdd)?;
    // [MARKET] [markets that come in]
    b.add_op(OpOver)?;
    pick(b, OUT1_OWNER.saturating_add(3))?;
    b.add_op(OpEqual)?;
    b.add_op(OpRot)?;
    pick(b, OUT2_OWNER.saturating_add(3))?;
    b.add_op(OpEqual)?;
    own_id(b)?;
    b.add_op(OpCovOutputCount)?.add_i64(2)?.add_op(OpEqual)?.add_op(OpBoolAnd)?;
    b.add_op(OpAdd)?;
    // [markets that come in] [markets that go out]
    b.add_op(check(without, Without::OneMarket, OpNumEqualVerify, Op2Drop))?;
    Ok(())
}

/// `[q, r]` -> `[q, or q + 1 where r is above zero]`: what `OpMulDivMod` leaves, rounded up
fn rounded_up(b: &mut ScriptBuilder) -> ScriptBuilderResult<()> {
    b.add_i64(0)?.add_op(OpGreaterThan)?.add_op(OpAdd)?;
    Ok(())
}

/// What the market is held to when it is spent, in its own input's run. Takes whether this input is the
/// market off the other stack, and under it whether its keeper moves it, and leaves the stack as it
/// finds it.
///
/// T tokens and A coins, F of them fees owed, so R = A - F coins trade; V virtual coins and W
/// virtual tokens on top. The same with a dash for the market as the first token output leaves it.
fn market_terms(b: &mut ScriptBuilder, tail_len: i64, without: Without) -> ScriptBuilderResult<()> {
    let check = |taken_out: Without, checked: u8, instead: u8| check(without, taken_out, checked, instead);
    // Pushes whether the market's fees are counted in tokens: so it is for a market launched beside
    // the supply, which is the one that counts virtual tokens. Else they are counted in coins.
    let in_tokens = |b: &mut ScriptBuilder| -> ScriptBuilderResult<()> {
        own_descriptor_part(b, tail_len, VIRTUAL_TOKENS_AT, 8)?;
        b.add_i64(0)?.add_op(OpGreaterThan)?;
        Ok(())
    };
    b.add_op(OpFromAltStack)?.add_op(OpIf)?;

    // The market goes on as the first token output (and, there being one market, as no other)
    pick(b, OUT1_OWNER)?;
    b.add_op(OpOver)?.add_op(check(Without::MarketFirst, OpEqualVerify, Op2Drop))?;

    // That is all its keeper is held to. Whether the keeper moves it is next on the other stack.
    b.add_op(OpFromAltStack)?.add_op(OpNot)?.add_op(OpIf)?;

    // [R] [R'] [T] [T']: the coins and the tokens that trade, before and after. The fees owed are
    // coins of the market's, or they are tokens of it, and those do not trade.
    //
    // R' is not held to anything by itself: the price check lets coins leave only for tokens that
    // come in. A market launched with the whole supply cannot fall under the coins it was launched
    // on, because no more tokens can come back than left. A market launched beside the supply sells
    // its coins, and for no less than its starting price: tokens leave it only as far as they came in.
    b.add_op(OpTxInputIndex)?.add_op(OpTxInputAmount)?;
    pick(b, OWN_PRICE.saturating_add(1))?;
    in_tokens(b)?;
    b.add_op(OpNot)?.add_op(OpMul)?.add_op(OpSub)?;
    own_id(b)?;
    b.add_i64(0)?.add_op(OpCovOutputIdx)?.add_op(OpTxOutputAmount)?;
    pick(b, OUT1_PRICE.saturating_add(2))?;
    in_tokens(b)?;
    b.add_op(OpNot)?.add_op(OpMul)?.add_op(OpSub)?;
    pick(b, OWN_AMOUNT.saturating_add(2))?;
    pick(b, OWN_PRICE.saturating_add(3))?;
    in_tokens(b)?;
    b.add_op(OpMul)?.add_op(OpSub)?;
    pick(b, OUT1_AMOUNT.saturating_add(3))?;
    pick(b, OUT1_PRICE.saturating_add(4))?;
    in_tokens(b)?;
    b.add_op(OpMul)?.add_op(OpSub)?;
    // Fees owed in tokens are tokens the market holds: no fewer than none trade. (Fees owed in
    // coins that it does not hold leave fewer than no coins to trade, and the price check refuses
    // to count with those. And no state says fees of less than nothing: `state_to_spk`.)
    b.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?.add_op(check(Without::FeesHeld, OpVerify, OpDrop))?;

    // What the transaction moves, in what the fee is counted in: |T' - T| tokens, or |R' - R| coins.
    // Kept on the other stack for the fee.
    b.add_op(Op2Dup)?.add_op(OpSub)?.add_op(OpAbs)?;
    in_tokens(b)?;
    b.add_op(OpMul)?;
    pick(b, 4)?;
    pick(b, 4)?;
    b.add_op(OpSub)?.add_op(OpAbs)?;
    in_tokens(b)?;
    b.add_op(OpNot)?.add_op(OpMul)?;
    b.add_op(OpAdd)?.add_op(OpToAltStack)?;

    // Tokens times coins does not go down, each counted with its virtual ones: T' + W is at least
    // (T + W) * (R + V) / (R' + V), rounded up. One check for a buy, for a sale, and for a
    // transaction that trades nothing.
    own_descriptor_part(b, tail_len, VIRTUAL_TOKENS_AT, 8)?;
    b.add_op(OpAdd)?.add_op(OpSwap)?;
    own_descriptor_part(b, tail_len, VIRTUAL_TOKENS_AT, 8)?;
    b.add_op(OpAdd)?;
    // [R] [R'] [T' + W] [T + W]
    b.add_op(OpRot)?;
    own_descriptor_part(b, tail_len, VIRTUAL_COINS_AT, 8)?;
    b.add_op(OpAdd)?;
    b.add_i64(3)?.add_op(OpRoll)?;
    own_descriptor_part(b, tail_len, VIRTUAL_COINS_AT, 8)?;
    b.add_op(OpAdd)?;
    // [T' + W] [T + W] [R' + V] [R + V]
    b.add_op(OpSwap)?.add_op(OpMulDivMod)?;
    rounded_up(b)?;
    b.add_op(OpGreaterThanOrEqual)?.add_op(check(Without::MarketPrice, OpVerify, OpDrop))?;

    // [F' - F]
    pick(b, OUT1_PRICE)?;
    pick(b, OWN_PRICE.saturating_add(1))?;
    b.add_op(OpSub)?;
    b.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?;
    b.add_op(OpIf)?;
    {
        // The fees owed do not go down: a trade, or nothing. What it adds to them is at least the fee
        // on what it moves, times (the platform's part + the creator's) / 10,000, rounded up.
        b.add_op(OpFromAltStack)?;
        own_descriptor_part(b, tail_len, CREATOR_FEE_AT, 2)?;
        b.add_i64(i64::from(PLATFORM_FEE_BPS))?.add_op(OpAdd)?;
        b.add_i64(10_000)?.add_op(OpMulDivMod)?;
        rounded_up(b)?;
        b.add_op(OpGreaterThanOrEqual)?.add_op(check(Without::MarketFee, OpVerify, OpDrop))?;
    }
    b.add_op(OpElse)?;
    {
        // The fees owed go down: they are paid out, and the transaction trades nothing (so by the
        // check above neither the coins nor the tokens that trade go down)
        b.add_op(OpFromAltStack)?.add_i64(0)?.add_op(check(Without::PayoutTradesNothing, OpNumEqualVerify, Op2Drop))?;
        b.add_op(OpNegate)?;
        in_tokens(b)?;
        b.add_op(OpIf)?;
        {
            // Fees in tokens: what leaves the market is what is paid, by the totals, and it leaves
            // in the transaction's other token output. That one is the platform's.
            b.add_op(OpDrop)?;
            pick(b, OUT2_OWNER)?;
            b.add_data(&owner_of(&platform_script()))?;
            b.add_op(check(Without::PlatformPayee, OpEqualVerify, Op2Drop))?;
        }
        b.add_op(OpElse)?;
        {
            // Fees in coins. [the creator's part] [the platform's part] of what is paid out: the
            // creator's is its share of the whole fee rounded down, the platform's is the rest
            b.add_op(OpDup)?;
            own_descriptor_part(b, tail_len, CREATOR_FEE_AT, 2)?;
            b.add_op(OpDup)?.add_i64(i64::from(PLATFORM_FEE_BPS))?.add_op(OpAdd)?;
            b.add_op(OpMulDivMod)?.add_op(OpDrop)?;
            b.add_op(OpTuck)?.add_op(OpSub)?;
            // The output after the market's pays the platform its part
            own_id(b)?;
            b.add_i64(0)?.add_op(OpCovOutputIdx)?.add_op(Op1Add)?;
            b.add_op(OpTuck)?.add_op(OpTxOutputAmount)?;
            b.add_op(OpLessThanOrEqual)?.add_op(check(Without::PlatformPaid, OpVerify, OpDrop))?;
            b.add_op(OpDup)?.add_op(OpTxOutputSpk)?.add_op(OpBlake2b)?;
            b.add_data(&owner_of(&platform_script()))?;
            b.add_op(check(Without::PlatformPayee, OpEqualVerify, Op2Drop))?;
            // and, where the creator has a part, the output after that pays it to the creator
            b.add_op(OpOver)?.add_i64(0)?.add_op(OpGreaterThan)?;
            b.add_op(OpIf)?;
            {
                b.add_op(Op1Add)?;
                b.add_op(OpTuck)?.add_op(OpTxOutputAmount)?;
                b.add_op(OpLessThanOrEqual)?.add_op(check(Without::CreatorPaid, OpVerify, OpDrop))?;
                b.add_op(OpTxOutputSpk)?.add_op(OpBlake2b)?;
                own_descriptor_part(b, tail_len, CREATOR_AT, 32)?;
                b.add_op(check(Without::CreatorPayee, OpEqualVerify, Op2Drop))?;
            }
            b.add_op(OpElse)?;
            b.add_op(Op2Drop)?;
            b.add_op(OpEndIf)?;
        }
        b.add_op(OpEndIf)?;
    }
    b.add_op(OpEndIf)?;

    // The end of what anyone but the keeper is held to
    b.add_op(OpEndIf)?;

    b.add_op(OpElse)?;
    // Not the market: nothing to hold it to, and no keeper
    b.add_op(OpFromAltStack)?.add_op(OpDrop)?;
    b.add_op(OpEndIf)?;
    Ok(())
}

/// `[amount, price, owner]` -> `[the script public key of a holding of this token in that state]`
fn state_to_spk(b: &mut ScriptBuilder, tail_len: i64) -> ScriptBuilderResult<()> {
    // The owner is exactly 32 bytes, so the state can only ever be three plain pushes
    b.add_op(OpSize)?.add_i64(32)?.add_op(OpEqualVerify)?;
    b.add_data(&[OpData32])?.add_op(OpSwap)?.add_op(OpCat)?;
    // The price is not negative
    b.add_op(OpSwap)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?.add_op(OpVerify)?;
    b.add_i64(8)?.add_op(OpNum2Bin)?.add_data(&[OpData8])?.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?;
    b.add_i64(8)?.add_op(OpNum2Bin)?.add_data(&[OpData8])?.add_op(OpSwap)?.add_op(OpCat)?;
    b.add_op(OpSwap)?.add_op(OpCat)?;
    own_tail(b, tail_len)?;
    b.add_op(OpCat)?.add_op(OpBlake2b)?;
    b.add_data(&P2SH_PREFIX)?.add_op(OpSwap)?.add_op(OpCat)?.add_data(&P2SH_SUFFIX)?.add_op(OpCat)?;
    Ok(())
}

/// A check, or what leaves the stack the same without checking
fn check(without: Without, taken_out: Without, check: u8, instead: u8) -> u8 {
    if without == taken_out { instead } else { check }
}

/// `[the position of an input, when the owner spends] [amount price owner] [flag]` -> `[amount price owner]`:
/// the owner spends coins of the owning address at that input (flag 1), or the holding is for sale and the
/// buyer pays (flag 0)
fn who_may_spend(b: &mut ScriptBuilder, without: Without) -> ScriptBuilderResult<()> {
    b.add_op(OpIf)?;
    {
        // The input named spends an output of the address that owns this holding. That address signed
        // for this whole transaction, or the input would not be in it.
        b.add_op(OpDup)?.add_i64(4)?.add_op(OpRoll)?.add_op(OpTxInputSpk)?.add_op(OpBlake2b)?;
        b.add_op(check(without, Without::OwnerSpends, OpEqualVerify, Op2Drop))?;
    }
    b.add_op(OpElse)?;
    {
        // Or the holding is for sale and the output at this input's position pays the owner the price
        b.add_op(OpOver)?.add_op(OpDup)?.add_i64(0)?.add_op(OpGreaterThan)?.add_op(check(
            without,
            Without::ForSale,
            OpVerify,
            OpDrop,
        ))?;
        b.add_op(OpTxInputIndex)?.add_op(OpTxOutputAmount)?.add_op(OpSwap)?.add_op(OpGreaterThanOrEqual)?;
        b.add_op(check(without, Without::Price, OpVerify, OpDrop))?;
        b.add_op(OpDup)?.add_op(OpTxInputIndex)?.add_op(OpTxOutputSpk)?.add_op(OpBlake2b)?;
        b.add_op(check(without, Without::Payee, OpEqualVerify, Op2Drop))?;
    }
    b.add_op(OpEndIf)?;
    Ok(())
}

/// `[amount price owner coins]` -> `[amount price owner]`, and the three running totals on the other stack
/// (all tokens, tokens in reserves, coins under reserves; each what came in less what goes out) moved by
/// this holding, which sits on `coins`. A reserve is a holding whose owner is the token itself.
fn tally(b: &mut ScriptBuilder, comes_in: bool) -> ScriptBuilderResult<()> {
    // `[total, part]` -> `[total + part]` for what comes in, `[total - part]` for what goes out
    let onto_total = |b: &mut ScriptBuilder| b.add_op(if comes_in { OpAdd } else { OpSub }).map(|_| ());
    // The same with the total on top: `[part, total]`
    let under_total = |b: &mut ScriptBuilder| {
        if !comes_in {
            b.add_op(OpSwap)?;
        }
        onto_total(b)
    };
    b.add_op(OpOver)?;
    own_id(b)?;
    b.add_op(OpEqual)?; // 1 for a reserve, 0 for any other holding
    b.add_op(OpTuck)?.add_op(OpMul)?.add_op(OpFromAltStack)?;
    under_total(b)?; // coins under reserves
    b.add_op(OpSwap)?.add_i64(4)?.add_op(OpPick)?.add_op(OpMul)?.add_op(OpFromAltStack)?;
    under_total(b)?; // tokens in reserves
    b.add_op(OpFromAltStack)?.add_i64(5)?.add_op(OpPick)?;
    onto_total(b)?; // all tokens
    b.add_op(OpToAltStack)?.add_op(OpToAltStack)?.add_op(OpToAltStack)?;
    Ok(())
}

/// The rules, for a holding that ends with `tail_len` bytes of descriptor and rules
fn rules_with_len(tail_len: i64, without: Without) -> ScriptBuilderResult<Vec<u8>> {
    let mut b = ScriptBuilder::new();
    let check = |taken_out: Without, checked: u8, instead: u8| check(without, taken_out, checked, instead);
    // Stack: [output 2: amount price owner] [output 1: amount price owner] [other input: amount price owner]
    //        [the position of the owner's input, when the owner spends] [flag] [own amount] [own price] [own owner]
    // On the other stack, three running totals start at nothing: all tokens, tokens in reserves, coins
    // under reserves.
    for _ in 0..3 {
        b.add_i64(0)?.add_op(OpToAltStack)?;
    }

    // 1. Who may spend. Anyone, if this is a reserve or the token's market: what follows leaves nothing
    //    to take from either. Or the keeper of a market launched beside the supply, who is held to less.
    b.add_i64(3)?.add_op(OpRoll)?;
    b.add_op(OpOver)?.add_op(OpDup)?;
    own_id(&mut b)?;
    b.add_op(OpEqual)?;
    b.add_op(OpSwap)?.add_data(&MARKET)?.add_op(OpEqual)?;
    // [flag] [this is a reserve] [this is the market]
    b.add_op(OpTuck)?.add_op(OpBoolOr)?;
    b.add_op(OpIf)?;
    {
        // [the position of the keeper's input, when the keeper moves it] [amount price owner] [flag] [this is the market]
        b.add_op(OpSwap)?;
        b.add_op(OpIf)?;
        {
            // The flag says the keeper moves it: the input named spends coins of the address that
            // launched the token, which signed for this whole transaction,
            b.add_i64(4)?.add_op(OpRoll)?.add_op(OpTxInputSpk)?.add_op(OpBlake2b)?;
            own_descriptor_part(&mut b, tail_len, CREATOR_AT, 32)?;
            b.add_op(check(Without::KeeperSpends, OpEqualVerify, Op2Drop))?;
            // and the market is one launched beside the supply: it counts virtual tokens. The coins in
            // any other market are not its creator's to take.
            own_descriptor_part(&mut b, tail_len, VIRTUAL_TOKENS_AT, 8)?;
            b.add_i64(0)?.add_op(OpGreaterThan)?.add_op(check(Without::KeeperBesideSupply, OpVerify, OpDrop))?;
            b.add_i64(1)?.add_op(OpToAltStack)?;
        }
        b.add_op(OpElse)?;
        b.add_i64(0)?.add_op(OpToAltStack)?;
        b.add_op(OpEndIf)?;
    }
    b.add_op(OpElse)?;
    {
        // Any other holding: its owner spends, or it is bought. It is no market and has no keeper.
        b.add_op(OpDrop)?;
        b.add_i64(0)?.add_op(OpToAltStack)?;
        who_may_spend(&mut b, without)?;
        b.add_i64(0)?;
    }
    b.add_op(OpEndIf)?;
    // Whether this is the market is kept on top of the other stack, for what the market is held to,
    // and whether its keeper moves it under that
    b.add_op(OpToAltStack)?;

    // 1a. The market the token trades in, for a token that has one
    one_market(&mut b, without)?;
    market_terms(&mut b, tail_len, without)?;

    b.add_op(OpTxInputIndex)?.add_op(OpTxInputAmount)?;
    tally(&mut b, true)?;
    b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;

    // 2a. What comes in besides: the other token input, when there is one
    own_id(&mut b)?;
    b.add_op(OpCovInputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?.add_op(Op3Dup)?;
        state_to_spk(&mut b, tail_len)?;
        // The other input's position: the two positions added, less this one
        own_id(&mut b)?;
        b.add_i64(0)?.add_op(OpCovInputIdx)?;
        own_id(&mut b)?;
        b.add_i64(1)?.add_op(OpCovInputIdx)?;
        b.add_op(OpAdd)?.add_op(OpTxInputIndex)?.add_op(OpSub)?;
        b.add_op(OpTuck)?.add_op(OpTxInputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpTxInputAmount)?;
        tally(&mut b, true)?;
    }
    b.add_op(OpElse)?;
    b.add_i64(1)?.add_op(OpEqualVerify)?;
    b.add_op(OpEndIf)?;
    b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;

    // 2b. What goes out: one token output, or two. None holds less than nothing.
    let goes_out = |b: &mut ScriptBuilder, nth: i64| -> ScriptBuilderResult<()> {
        b.add_i64(2)?.add_op(OpPick)?.add_i64(0)?.add_op(OpGreaterThanOrEqual)?;
        b.add_op(check(Without::PositiveAmounts, OpVerify, OpDrop))?;
        b.add_op(Op3Dup)?;
        state_to_spk(b, tail_len)?;
        own_id(b)?;
        b.add_i64(nth)?.add_op(OpCovOutputIdx)?;
        b.add_op(OpTuck)?.add_op(OpTxOutputSpk)?.add_op(OpEqualVerify)?;
        b.add_op(OpTxOutputAmount)?;
        tally(b, false)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;
        Ok(())
    };
    goes_out(&mut b, 0)?;
    own_id(&mut b)?;
    b.add_op(OpCovOutputCount)?.add_op(OpDup)?.add_i64(2)?.add_op(OpEqual)?;
    b.add_op(OpIf)?;
    {
        b.add_op(OpDrop)?;
        goes_out(&mut b, 1)?;
    }
    b.add_op(OpElse)?;
    {
        b.add_i64(1)?.add_op(OpEqualVerify)?;
        b.add_op(OpDrop)?.add_op(OpDrop)?.add_op(OpDrop)?;
    }
    b.add_op(OpEndIf)?;

    // 2c. No coins left the reserves,
    b.add_op(OpFromAltStack)?.add_i64(0)?.add_op(OpLessThanOrEqual)?;
    b.add_op(check(Without::ReserveCoins, OpVerify, OpDrop))?;
    // the reserves gave up exactly what this transaction takes out of the token's pool,
    b.add_op(OpFromAltStack)?;
    own_id(&mut b)?;
    b.add_op(OpCovPoolBalance)?;
    b.add_op(check(Without::ReserveMatchesPool, OpNumEqualVerify, Op2Drop))?;
    // and in equals out
    b.add_op(OpFromAltStack)?;
    if without == Without::EqualTotals {
        b.add_op(OpDrop)?.add_op(OpTrue)?;
    } else {
        b.add_i64(0)?.add_op(OpNumEqual)?;
    }
    Ok(b.drain())
}

/// How many bytes of a holding's script come before the rules: the descriptor's push and the opcode
/// that takes it off the stack again
const BEFORE_RULES: usize = 2 + DESCRIPTOR_LEN + 1;

pub(crate) fn rules_without(without: Without) -> Vec<u8> {
    // The rules name the length of what a holding ends with (to read it out of the signature script),
    // themselves included. The number takes the same three bytes for any length from 128 to 32,767.
    let draft = rules_with_len(1000, without).expect("the rules build");
    let tail_len = BEFORE_RULES.saturating_add(draft.len());
    let rules = rules_with_len(i64::try_from(tail_len).expect("a short script"), without).expect("the rules build");
    assert_eq!(rules.len(), draft.len());
    assert!((128..=32_767).contains(&tail_len));
    rules
}

/// The rules of every token. The same bytes for all of them.
pub fn rules() -> &'static [u8] {
    static RULES: OnceLock<Vec<u8>> = OnceLock::new();
    RULES.get_or_init(|| rules_without(Without::Nothing))
}

fn tail_with(descriptor: &[u8; DESCRIPTOR_LEN], rules: &[u8]) -> Vec<u8> {
    let mut tail = Vec::with_capacity(BEFORE_RULES.saturating_add(rules.len()));
    tail.extend_from_slice(&[OpPushData1, u8::try_from(DESCRIPTOR_LEN).expect("a descriptor is shorter than 256 bytes")]);
    tail.extend_from_slice(descriptor);
    tail.push(OpDrop);
    tail.extend_from_slice(rules);
    tail
}

fn tail_of(descriptor: &[u8; DESCRIPTOR_LEN]) -> Vec<u8> {
    tail_with(descriptor, rules())
}

/// A number as the script's `OpNum2Bin` writes it into 8 bytes: little endian, the sign in the top bit
fn num8(value: i64) -> [u8; 8] {
    let mut bytes = value.unsigned_abs().to_le_bytes();
    if value < 0 {
        bytes[7] |= 0x80;
    }
    bytes
}

/// The reverse of [`num8`]
fn from_num8(bytes: [u8; 8]) -> i64 {
    let negative = bytes[7] & 0x80 != 0;
    let mut magnitude = bytes;
    magnitude[7] &= 0x7f;
    let magnitude = i64::from_le_bytes(magnitude);
    if negative { magnitude.saturating_neg() } else { magnitude }
}

/// How long the state at the start of a holding's script is: three pushes
const STATE_LEN: usize = 1 + 8 + 1 + 8 + 1 + 32;

/// The whole script of one holding: its state, then what every holding of the token ends with
pub fn holding_script(state: &TokenState, tail: &[u8]) -> Vec<u8> {
    let mut script = Vec::with_capacity(STATE_LEN.saturating_add(tail.len()));
    script.push(OpData8);
    script.extend_from_slice(&num8(state.amount));
    script.push(OpData8);
    script.extend_from_slice(&num8(state.price));
    script.push(OpData32);
    script.extend_from_slice(&state.owner);
    script.extend_from_slice(tail);
    script
}

pub fn holding_spk(state: &TokenState, tail: &[u8]) -> ScriptPublicKey {
    pay_to_script_hash_script(&holding_script(state, tail))
}

/// How a token input is opened
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    /// By its owner, who spends coins of the owning address at this input of the transaction
    ByOwner { input: u16 },
    /// By paying the owner the price
    Bought,
    /// By nobody in particular: a reserve asks no one
    Reserve,
    /// By whoever trades in the token's market or pays its fees out: a market asks no one either
    Market,
    /// By the keeper of a market launched beside the supply, who spends coins of the address that
    /// launched the token at this input of the transaction, and moves the market as they see fit
    Keeper { input: u16 },
}

/// The signature script of an input that spends the holding `own` of a token whose holdings end with
/// `tail`. `outputs` are the states of the transaction's outputs of that token, in their order (one or
/// two), and `other` is the state of its other input of that token, when there is one: the script
/// cannot see them by itself, so the spender hands them over, and the script checks each against the
/// transaction.
pub fn spend_script(outputs: &[TokenState], other: Option<TokenState>, opened: Opened, own: &TokenState, tail: &[u8]) -> Vec<u8> {
    let mut b = ScriptBuilder::new();
    let second = outputs.get(1).unwrap_or(&TokenState::NOBODY);
    let first = outputs.first().unwrap_or(&TokenState::NOBODY);
    for state in [second, first, &other.unwrap_or(TokenState::NOBODY)] {
        b.add_i64(state.amount).expect("a number").add_i64(state.price).expect("a number");
        b.add_data_with_push_opcode(&state.owner).expect("32 bytes");
    }
    if let Opened::ByOwner { input } | Opened::Keeper { input } = opened {
        b.add_i64(i64::from(input)).expect("a number");
    }
    b.add_i64(i64::from(matches!(opened, Opened::ByOwner { .. } | Opened::Keeper { .. }))).expect("a number");
    b.add_data_with_push_opcode(&holding_script(own, tail)).expect("a script of a few hundred bytes");
    b.drain()
}

/// One push of a script that only pushes
enum Push<'a> {
    Number(i64),
    Data(&'a [u8]),
}

impl Push<'_> {
    /// The push as the number a script would read it as
    fn number(&self) -> Option<i64> {
        match self {
            Push::Number(number) => Some(*number),
            Push::Data(data) if data.len() <= 8 => {
                let mut bytes = [0u8; 8];
                bytes[..data.len()].copy_from_slice(data);
                let negative = data.last().is_some_and(|last| last & 0x80 != 0);
                if let (true, Some(last)) = (negative, data.len().checked_sub(1)) {
                    bytes[last] &= 0x7f;
                }
                let magnitude = i64::try_from(u64::from_le_bytes(bytes)).ok()?;
                Some(if negative { magnitude.saturating_neg() } else { magnitude })
            }
            Push::Data(_) => None,
        }
    }

    fn data(&self) -> Option<&[u8]> {
        match self {
            Push::Data(data) => Some(data),
            Push::Number(_) => None,
        }
    }
}

/// The pushes of a script that does nothing but push, as a signature script does
#[allow(non_upper_case_globals)]
fn pushes(script: &[u8]) -> Option<Vec<Push<'_>>> {
    let mut pushes = Vec::new();
    let mut rest = script;
    while let Some((&opcode, after)) = rest.split_first() {
        let (length, after) = match opcode {
            Op0 => (0, after),
            OpData1..=OpData75 => (usize::from(opcode), after),
            OpPushData1 => (usize::from(*after.first()?), after.get(1..)?),
            OpPushData2 => (usize::from(u16::from_le_bytes(after.get(..2)?.try_into().ok()?)), after.get(2..)?),
            OpPushData4 => (usize::try_from(u32::from_le_bytes(after.get(..4)?.try_into().ok()?)).ok()?, after.get(4..)?),
            Op1Negate => {
                pushes.push(Push::Number(-1));
                rest = after;
                continue;
            }
            Op1..=Op16 => {
                pushes.push(Push::Number(i64::from(opcode.checked_sub(Op1)?).saturating_add(1)));
                rest = after;
                continue;
            }
            _ => return None,
        };
        pushes.push(Push::Data(after.get(..length)?));
        rest = after.get(length..)?;
    }
    Some(pushes)
}

fn state_of(amount: &Push, price: &Push, owner: &Push) -> Option<TokenState> {
    Some(TokenState { amount: amount.number()?, price: price.number()?, owner: owner.data()?.try_into().ok()? })
}

/// What a holding's script says, read back: its state, and the token it is a holding of. Answers only
/// for a holding under these rules, to the byte.
pub fn read_holding(script: &[u8]) -> Option<(TokenState, Descriptor)> {
    let (state, tail) = script.split_at_checked(STATE_LEN)?;
    // Three pushes: 8 bytes, 8 bytes, 32 bytes
    let (amount, rest) = state.strip_prefix(&[OpData8])?.split_at_checked(8)?;
    let (price, rest) = rest.strip_prefix(&[OpData8])?.split_at_checked(8)?;
    let owner: [u8; 32] = rest.strip_prefix(&[OpData32])?.try_into().ok()?;
    let descriptor = Descriptor::from_bytes(tail.get(2..BEFORE_RULES.checked_sub(1)?)?)?;
    let state = TokenState { amount: from_num8(amount.try_into().ok()?), price: from_num8(price.try_into().ok()?), owner };
    (tail == descriptor.tail()).then_some((state, descriptor))
}

/// What the signature script of an input that spends a holding tells whoever reads the chain
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spend {
    /// The token the holding is of
    pub descriptor: Descriptor,
    /// The holding that is spent
    pub own: TokenState,
    /// The states of the transaction's outputs of that token, in their order
    pub outputs: Vec<TokenState>,
}

/// Reads the signature script of an input that spends a holding under these rules. `outputs` is how
/// many outputs of the token the transaction has (one or two). The chain took the transaction, so the
/// states it answers are the ones those outputs hold.
pub fn read_spend(signature_script: &[u8], outputs: usize) -> Option<Spend> {
    let pushes = pushes(signature_script)?;
    let [second @ .., _other_amount, _other_price, _other_owner] = pushes.get(..9)? else { return None };
    let [second_amount, second_price, second_owner, first_amount, first_price, first_owner] = second else { return None };
    let (own, descriptor) = read_holding(pushes.last()?.data()?)?;
    let first = state_of(first_amount, first_price, first_owner)?;
    let outputs = match outputs {
        1 => vec![first],
        2 => vec![first, state_of(second_amount, second_price, second_owner)?],
        _ => return None,
    };
    Some(Spend { descriptor, own, outputs })
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
pub(crate) mod tests {
    use super::*;
    use kaspa_consensus_core::{
        constants::TX_VERSION_TOCCATA,
        hashing::sighash::SigHashReusedValuesUnsync,
        mass::ComputeBudget,
        shielded::payload_size,
        subnets::{SUBNETWORK_ID_NATIVE, SUBNETWORK_ID_SHIELDED_POOLS},
        tx::{CovenantBinding, PopulatedTransaction, Transaction, TransactionInput, UtxoEntry},
    };
    use kaspa_txscript::{EngineCtx, EngineFlags, TxScriptEngine, caches::Cache, covenants::CovenantsContext};

    const COIN: u64 = 100_000_000;
    const CARRY: u64 = COIN;

    /// An address, of the size the wallet's own are: the hash of a script. Its coins are never opened
    /// here: what matters to a token is which address an input spends, and the chain sees to it that
    /// only the address's keys can put such an input into a transaction.
    fn address(seed: u8) -> ScriptPublicKey {
        pay_to_script_hash_script(&[OpData1, seed, OpDrop, OpTrue])
    }

    pub(crate) fn descriptor() -> Descriptor {
        Descriptor {
            launch_outpoint: TransactionOutpoint::new(Hash::from_u64_word(77), 3),
            launch_coins: CARRY,
            supply: 1_000_000,
            launch_owner: owner_of(&address(1)),
            decimals: 2,
            ticker: "TOY".into(),
            name: "Toy token".into(),
            extra: [0; 32],
            creator: [0; 32],
            creator_fee_bps: 0,
            virtual_coins: 0,
            virtual_tokens: 0,
            pool_coins: 0,
        }
    }

    /// A token launched with a market beside its supply: ten billion of 6 decimals held by whoever
    /// hands them out, and a market of 500 million coins that starts at 0.0001 of the token a coin
    /// (it counts 50,000 tokens that are not there)
    pub(crate) fn pooled() -> Descriptor {
        Descriptor {
            supply: 10_000_000_000 * 1_000_000,
            launch_owner: owner_of(&address(5)),
            decimals: 6,
            ticker: "USDC".into(),
            name: "USD Coin".into(),
            creator: owner_of(&address(5)),
            virtual_tokens: 50_000 * 1_000_000,
            pool_coins: 500_000_000 * COIN,
            ..descriptor()
        }
    }

    /// A token launched into a market: a billion of 8 decimals on one coin, priced as if 3,000 more
    /// were there, 2% of every trade to whoever launched it
    fn traded() -> Descriptor {
        Descriptor {
            supply: 100_000_000_000_000_000,
            launch_owner: MARKET,
            decimals: 8,
            ticker: "GEM".into(),
            name: "Gem".into(),
            creator: owner_of(&address(7)),
            creator_fee_bps: 200,
            virtual_coins: 3_000 * COIN,
            ..descriptor()
        }
    }

    #[derive(Clone)]
    enum In {
        /// A holding in `state`, sitting on coins, and how it is opened
        Token(TokenState, u64, Opened),
        /// Coins of an address
        Coins(ScriptPublicKey, u64),
    }

    #[derive(Clone)]
    enum Out {
        Token(TokenState, u64),
        Coins(ScriptPublicKey, u64),
    }

    /// A transaction of the token, written as asked: one that breaks the rules is written all the same,
    /// and it is the rules that refuse it. `market` is what it takes out of the token's private market.
    fn write(tail: &[u8], id: Hash, ins: &[In], outs: &[Out], pool: i64) -> (Transaction, Vec<UtxoEntry>) {
        let token_ins: Vec<(usize, TokenState)> = ins
            .iter()
            .enumerate()
            .filter_map(|(i, input)| if let In::Token(state, ..) = input { Some((i, *state)) } else { None })
            .collect();
        let out_states: Vec<TokenState> =
            outs.iter().filter_map(|o| if let Out::Token(state, _) = o { Some(*state) } else { None }).collect();
        let entries: Vec<UtxoEntry> = ins
            .iter()
            .map(|input| match input {
                In::Token(state, coins, _) => UtxoEntry::new(*coins, holding_spk(state, tail), 0, false, Some(id)),
                In::Coins(spk, coins) => UtxoEntry::new(*coins, spk.clone(), 0, false, None),
            })
            .collect();
        let inputs = ins
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let outpoint = TransactionOutpoint::new(Hash::from_u64_word(1000 + i as u64), 0);
                let script = match input {
                    In::Token(state, _, opened) => {
                        let other = token_ins.iter().find(|(j, _)| *j != i).map(|(_, state)| *state);
                        spend_script(&out_states, other, *opened, state, tail)
                    }
                    In::Coins(..) => vec![],
                };
                TransactionInput::new_with_mass(outpoint, script, 0, ComputeBudget(TOKEN_INPUT_BUDGET).into())
            })
            .collect();
        let from_input = token_ins.first().map_or(0, |(i, _)| *i as u16);
        let outputs = outs
            .iter()
            .map(|out| match out {
                Out::Token(state, coins) => {
                    let mut output = TransactionOutput::new(*coins, holding_spk(state, tail));
                    output.covenant = Some(CovenantBinding { authorizing_input: from_input, covenant_id: id });
                    output
                }
                Out::Coins(spk, coins) => TransactionOutput::new(*coins, spk.clone()),
            })
            .collect();
        let mut tx = Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        if pool != 0 {
            // The outline of a private part: the right size, the amount a script reads, zeros for the rest
            let mut bundle = vec![0; payload_size(2)];
            bundle[0] = 2;
            bundle[2..10].copy_from_slice(&pool.to_le_bytes());
            tx.subnetwork_id = SUBNETWORK_ID_SHIELDED_POOLS;
            tx.payload = [&[1u8][..], &id.as_bytes()[..], &bundle[..]].concat();
        }
        tx.finalize();
        (tx, entries)
    }

    /// Runs the scripts of every token input as a node does, and answers the most script units one
    /// used: a holding's input, and the market's
    fn run(tx: &Transaction, entries: &[UtxoEntry]) -> Result<(u64, u64), String> {
        let populated = PopulatedTransaction::new(tx, entries.to_vec());
        let covenants = CovenantsContext::from_tx(&populated).map_err(|e| format!("covenants: {e}"))?;
        let (cache, reused) = (Cache::new(10), SigHashReusedValuesUnsync::new());
        let mut most = (0, 0);
        for (i, input) in tx.inputs.iter().enumerate() {
            if input.signature_script.is_empty() {
                continue;
            }
            let is_market = read_spend(&input.signature_script, 1).is_some_and(|spend| spend.own.is_market());
            let ctx = EngineCtx::new(&cache).with_reused(&reused).with_covenants_ctx(&covenants).with_token_pools(true);
            let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
                &populated,
                input,
                i,
                &entries[i],
                ctx,
                EngineFlags::default(),
                input.compute_commit.allowed_script_units(),
            );
            vm.execute().map_err(|e| format!("input {i}: {e}"))?;
            let used = vm.used_script_units().0;
            most = if is_market { (most.0, most.1.max(used)) } else { (most.0.max(used), most.1) };
        }
        Ok(most)
    }

    /// One thing somebody tries: a transaction, whether these rules take it, and the check that stops it
    /// when they do not
    struct Try {
        name: &'static str,
        ins: Vec<In>,
        outs: Vec<Out>,
        pool: i64,
        /// The check that refuses it; `Nothing` for what the rules take
        stopped_by: Without,
    }

    /// Everything the rules are there to allow, and every cheat they are there to stop
    fn tries(id: Hash) -> Vec<Try> {
        let (alice, bob) = (address(1), address(2));
        let (a, b) = (owner_of(&alice), owner_of(&bob));
        let by_owner = |input| Opened::ByOwner { input };
        let holding = |amount, owner| TokenState::new(amount, owner);
        let reserve = |amount| TokenState::reserve(amount, id);
        let t = |name, ins: Vec<In>, outs: Vec<Out>, pool, stopped_by| Try { name, ins, outs, pool, stopped_by };
        vec![
            t(
                "Alice pays Bob 300 and keeps the rest",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(holding(300, b), CARRY), Out::Token(holding(700, a), CARRY), Out::Coins(alice.clone(), 3 * COIN)],
                0,
                Without::Nothing,
            ),
            t(
                "Alice joins two holdings into one",
                vec![
                    In::Token(holding(700, a), CARRY, by_owner(2)),
                    In::Token(holding(50, a), CARRY, by_owner(2)),
                    In::Coins(alice.clone(), COIN),
                ],
                vec![Out::Token(holding(750, a), CARRY), Out::Coins(alice.clone(), 2 * COIN)],
                0,
                Without::Nothing,
            ),
            t(
                "Bob moves Alice's holding with coins of his own address",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 5 * COIN)],
                0,
                Without::OwnerSpends,
            ),
            t(
                "Bob names the holding itself as the owner's input",
                vec![In::Token(holding(1000, a), CARRY, by_owner(0)), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 5 * COIN)],
                0,
                Without::OwnerSpends,
            ),
            t(
                "Alice pays out more than she has",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(holding(600, b), CARRY), Out::Token(holding(700, a), CARRY), Out::Coins(alice.clone(), 3 * COIN)],
                0,
                Without::EqualTotals,
            ),
            t(
                "Alice lets tokens vanish",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(holding(600, b), CARRY), Out::Coins(alice.clone(), 4 * COIN)],
                0,
                Without::EqualTotals,
            ),
            t(
                "Alice pays 1100 and owes herself 100",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(holding(1100, b), CARRY), Out::Token(holding(-100, a), CARRY), Out::Coins(alice.clone(), 3 * COIN)],
                0,
                Without::PositiveAmounts,
            ),
            t(
                "Bob buys Alice's holding for its price",
                vec![In::Token(holding(1000, a).for_sale(40 * COIN as i64), CARRY, Opened::Bought), In::Coins(bob.clone(), 50 * COIN)],
                vec![Out::Coins(alice.clone(), 40 * COIN), Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 9 * COIN)],
                0,
                Without::Nothing,
            ),
            t(
                "Bob takes a holding that is not for sale",
                vec![In::Token(holding(1000, a), CARRY, Opened::Bought), In::Coins(bob.clone(), 50 * COIN)],
                vec![Out::Coins(alice.clone(), 0), Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 50 * COIN)],
                0,
                Without::ForSale,
            ),
            t(
                "Bob pays less than the price",
                vec![In::Token(holding(1000, a).for_sale(40 * COIN as i64), CARRY, Opened::Bought), In::Coins(bob.clone(), 50 * COIN)],
                vec![Out::Coins(alice.clone(), 39 * COIN), Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 10 * COIN)],
                0,
                Without::Price,
            ),
            t(
                "Bob pays the price to himself",
                vec![In::Token(holding(1000, a).for_sale(40 * COIN as i64), CARRY, Opened::Bought), In::Coins(bob.clone(), 50 * COIN)],
                vec![Out::Coins(bob.clone(), 40 * COIN), Out::Token(holding(1000, b), CARRY), Out::Coins(bob.clone(), 9 * COIN)],
                0,
                Without::Payee,
            ),
            t(
                "Alice makes 400 private, into a first reserve",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(reserve(400), CARRY), Out::Token(holding(600, a), CARRY), Out::Coins(alice.clone(), 3 * COIN)],
                -400,
                Without::Nothing,
            ),
            t(
                "Alice makes 400 private, into the reserve that is there",
                vec![
                    In::Token(holding(1000, a), CARRY, by_owner(2)),
                    In::Token(reserve(250), CARRY, Opened::Reserve),
                    In::Coins(alice.clone(), 5 * COIN),
                ],
                vec![Out::Token(reserve(650), CARRY), Out::Token(holding(600, a), CARRY), Out::Coins(alice.clone(), 4 * COIN)],
                -400,
                Without::Nothing,
            ),
            t(
                "Bob takes 100 public out of the reserve, with private tokens of his own",
                vec![In::Token(reserve(650), CARRY, Opened::Reserve), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(reserve(550), CARRY), Out::Token(holding(100, b), CARRY), Out::Coins(bob.clone(), 3 * COIN)],
                100,
                Without::Nothing,
            ),
            t(
                "Bob takes 100 out of the reserve and no private tokens pay for it",
                vec![In::Token(reserve(650), CARRY, Opened::Reserve), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(reserve(550), CARRY), Out::Token(holding(100, b), CARRY), Out::Coins(bob.clone(), 3 * COIN)],
                0,
                Without::ReserveMatchesPool,
            ),
            t(
                "Bob takes 100 out of the reserve for 60 private tokens",
                vec![In::Token(reserve(650), CARRY, Opened::Reserve), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(reserve(550), CARRY), Out::Token(holding(100, b), CARRY), Out::Coins(bob.clone(), 3 * COIN)],
                60,
                Without::ReserveMatchesPool,
            ),
            t(
                "Alice makes 400 private and keeps them public too",
                vec![In::Token(holding(1000, a), CARRY, by_owner(1)), In::Coins(alice.clone(), 5 * COIN)],
                vec![Out::Token(holding(1000, a), CARRY), Out::Coins(alice.clone(), 5 * COIN)],
                -400,
                Without::ReserveMatchesPool,
            ),
            t(
                "Bob takes the coins a reserve sits on",
                vec![In::Token(reserve(650), 10 * COIN, Opened::Reserve), In::Coins(bob.clone(), 5 * COIN)],
                vec![Out::Token(reserve(650), CARRY), Out::Coins(bob.clone(), 14 * COIN)],
                0,
                Without::ReserveCoins,
            ),
            t(
                "Anyone joins two reserves into one",
                vec![
                    In::Token(reserve(650), CARRY, Opened::Reserve),
                    In::Token(reserve(50), CARRY, Opened::Reserve),
                    In::Coins(bob.clone(), 5 * COIN),
                ],
                vec![Out::Token(reserve(700), 2 * CARRY), Out::Coins(bob.clone(), 4 * COIN)],
                0,
                Without::Nothing,
            ),
        ]
    }

    /// Puts every try to the rules of the token `descriptor` describes. What the rules are there to
    /// allow has to be taken; a cheat has to be refused, and taken once its one check is out of the
    /// rules with nothing else changed, so that the check is what stops it. Answers the most script
    /// units a token input used (a holding's, the market's), and the checks that stopped something.
    fn judge(descriptor: &Descriptor, tries: Vec<Try>) -> ((u64, u64), std::collections::HashSet<String>) {
        let (id, tail) = (descriptor.id(), descriptor.tail());
        let (mut most, mut stopped) = ((0, 0), std::collections::HashSet::new());
        for case in tries {
            let (tx, entries) = write(&tail, id, &case.ins, &case.outs, case.pool);
            match (case.stopped_by, run(&tx, &entries)) {
                (Without::Nothing, Ok(used)) => most = (most.0.max(used.0), most.1.max(used.1)),
                (Without::Nothing, Err(reason)) => panic!("{}: refused: {reason}", case.name),
                (_, Ok(_)) => panic!("{}: taken, and it breaks the rules", case.name),
                (check, Err(_)) => {
                    let weak = tail_with(&descriptor.to_bytes(), &rules_without(check));
                    let (tx, entries) = write(&weak, id, &case.ins, &case.outs, case.pool);
                    if let Err(reason) = run(&tx, &entries) {
                        panic!("{}: refused, and not by {check:?}: {reason}", case.name);
                    }
                    stopped.insert(format!("{check:?}"));
                }
            }
        }
        (most, stopped)
    }

    /// What an input commits to spend on its script, in script units
    fn allowed(budget: u16) -> u64 {
        TransactionInput::new_with_mass(Default::default(), vec![], 0, ComputeBudget(budget).into())
            .compute_commit
            .allowed_script_units()
            .0
    }

    #[test]
    fn the_rules_take_what_they_allow_and_every_check_stops_its_cheat() {
        let descriptor = descriptor();
        println!(
            "the rules are a script of {} bytes, a holding's script is {}",
            rules().len(),
            holding_script(&descriptor.launch_state(), &descriptor.tail()).len()
        );
        let ((most, _), mut stopped) = judge(&descriptor, tries(descriptor.id()));
        let gem = traded();
        let ((most_beside_a_market, most_market), stopped_at_a_market) = judge(&gem, market_tries(&gem));
        stopped.extend(stopped_at_a_market);
        // A market launched beside the supply: what it allows, and the cheats that are its own
        let usdc = pooled();
        let ((most_beside_a_pool, most_pool), stopped_at_a_pool) = judge(&usdc, pool_tries(&usdc));
        stopped.extend(stopped_at_a_pool);
        let (most_beside_a_market, most_market) = (most_beside_a_market.max(most_beside_a_pool), most_market.max(most_pool));

        // Every check there is has stopped something
        for check in [
            Without::OwnerSpends,
            Without::ForSale,
            Without::Price,
            Without::Payee,
            Without::PositiveAmounts,
            Without::EqualTotals,
            Without::ReserveMatchesPool,
            Without::ReserveCoins,
            Without::OneMarket,
            Without::MarketFirst,
            Without::MarketPrice,
            Without::MarketFee,
            Without::FeesHeld,
            Without::PayoutTradesNothing,
            Without::PlatformPaid,
            Without::PlatformPayee,
            Without::CreatorPaid,
            Without::CreatorPayee,
            Without::KeeperSpends,
            Without::KeeperBesideSupply,
        ] {
            assert!(stopped.contains(&format!("{check:?}")), "no cheat was stopped by {check:?}");
            // And the rules without it are other rules: they are the same length, and not the same bytes
            assert_eq!(rules_without(check).len(), rules().len());
            assert_ne!(rules_without(check), rules());
        }
        // What an input commits to spend on its script covers the most the rules use, with room: every
        // transaction above ran within it, and the heaviest left a third of it unused
        let (most, allowed) = (most.max(most_beside_a_market), allowed(TOKEN_INPUT_BUDGET));
        println!("a holding uses at most {most} script units, a market {most_market}, of the {allowed} an input is allowed");
        assert!(most.max(most_market).saturating_mul(3) < allowed.saturating_mul(2), "{most} and {most_market} of {allowed}");
    }

    /// The platform's part is paid to the fee wallet's address, on whatever network
    #[test]
    fn the_platform_is_paid_at_its_address() {
        let script = platform_script();
        for address in [
            "dahba1qtx984rrf3dvgpqhnl4djpk04g2ny9dhmsddnkee3hgxc2v0zvw5uqm05thll",
            "dahbatest1qtx984rrf3dvgpqhnl4djpk04g2ny9dhmsddnkee3hgxc2v0zvw5uq85tapwe",
        ] {
            let address = Address::try_from(address).expect("an address");
            assert_eq!(pay_to_address_script(&address), script);
        }
        assert_eq!((script.version(), script.script().len()), (0, 35));
        assert_eq!(script.script().get(2..34), Some(PLATFORM.as_slice()));
    }

    /// What a market is there to allow, and every cheat its checks are there to stop
    fn market_tries(descriptor: &Descriptor) -> Vec<Try> {
        use crate::market::Market;
        let (bob, platform, creator) = (address(2), platform_script(), address(7));
        let b = owner_of(&bob);
        let holding = |amount: u64, owner| TokenState::new(amount as i64, owner);
        let market_in = |market: &Market| In::Token(market.state(), market.coins, Opened::Market);
        let market_out = |market: &Market| Out::Token(market.state(), market.coins);
        let t = |name, ins: Vec<In>, outs: Vec<Out>, stopped_by| Try { name, ins, outs, pool: 0, stopped_by };

        // The market as launched, a first buy, and the market everything else starts from: fees are owed
        // in it and tokens are out
        let launched = Market::at_launch(descriptor).expect("a token with a market");
        let bought = launched.buy(50 * COIN).expect("a buy");
        let market = bought.next;
        let more = market.buy(20 * COIN).expect("a buy");
        let sold = market.sell(bought.tokens / 2).expect("a sale");
        let sold_out = market.sell(bought.tokens).expect("a sale");
        let paid = market.payout().expect("fees to pay out");
        let bobs = In::Token(holding(bought.tokens, b), CARRY, Opened::ByOwner { input: 2 });
        let coins = |coins| In::Coins(bob.clone(), coins * COIN);
        let change = |coins| Out::Coins(bob.clone(), coins);
        // A buy that leaves one sompi less than its fee, and a sale that does
        let short = |from: &Market, to: &Market| {
            let fees = from.fees + from.fee_on(to.reserve().abs_diff(from.reserve())).unwrap() - 1;
            Market { fees, coins: to.reserve() + fees, ..*to }
        };
        // A payout that buys too: the fees leave, and coins come in for tokens with no fee on them
        let reserve = market.reserve() + 20 * COIN;
        let slipped = Market { tokens: market.tokens_at(reserve).unwrap(), coins: reserve, fees: 0, ..market };
        let payout = |platform_paid: (ScriptPublicKey, u64), creator_paid: (ScriptPublicKey, u64)| {
            vec![
                market_out(&paid.next),
                Out::Coins(platform_paid.0, platform_paid.1),
                Out::Coins(creator_paid.0, creator_paid.1),
                change(4 * COIN),
            ]
        };
        let (to_platform, to_creator) = ((platform.clone(), paid.platform), (creator.clone(), paid.creator));

        vec![
            t(
                "Bob buys from the market as it was launched",
                vec![market_in(&launched), coins(60)],
                vec![market_out(&bought.next), Out::Token(holding(bought.tokens, b), CARRY), change(8 * COIN)],
                Without::Nothing,
            ),
            t(
                "Bob buys more",
                vec![market_in(&market), coins(30)],
                vec![market_out(&more.next), Out::Token(holding(more.tokens, b), CARRY), change(8 * COIN)],
                Without::Nothing,
            ),
            t(
                "Bob sells half of what he has",
                vec![market_in(&market), bobs.clone(), coins(5)],
                vec![
                    market_out(&sold.next),
                    Out::Token(holding(bought.tokens - sold.tokens, b), CARRY),
                    change(4 * COIN + sold.coins),
                ],
                Without::Nothing,
            ),
            t(
                "Bob sells all he has",
                vec![market_in(&market), bobs.clone(), coins(5)],
                vec![market_out(&sold_out.next), change(5 * COIN + sold_out.coins)],
                Without::Nothing,
            ),
            t(
                "Anyone spends the market and trades nothing",
                vec![market_in(&market), coins(5)],
                vec![market_out(&market), change(4 * COIN)],
                Without::Nothing,
            ),
            t(
                "Anyone has the fees paid out, to the platform and to whoever launched the token",
                vec![market_in(&market), coins(5)],
                payout(to_platform.clone(), to_creator.clone()),
                Without::Nothing,
            ),
            t(
                "Whoever launched the token takes the coins out of its market, as the keeper of a market beside the supply may",
                vec![In::Token(market.state(), market.coins, Opened::Keeper { input: 1 }), In::Coins(creator.clone(), 5 * COIN)],
                vec![Out::Token(TokenState::market(market.tokens as i64, 0), CARRY), Out::Coins(creator.clone(), market.coins)],
                Without::KeeperBesideSupply,
            ),
            t(
                "Bob makes a market of his own out of his holding",
                vec![In::Token(holding(bought.tokens, b), CARRY, Opened::ByOwner { input: 1 }), coins(5)],
                vec![Out::Token(TokenState::market(bought.tokens as i64, 0), CARRY), change(4 * COIN)],
                Without::OneMarket,
            ),
            t(
                "Bob takes what is in the market and leaves an empty one behind",
                vec![market_in(&launched), coins(5)],
                vec![
                    Out::Token(holding(launched.tokens, b), launched.coins),
                    Out::Token(TokenState::market(0, 0), CARRY),
                    change(3 * COIN),
                ],
                Without::MarketFirst,
            ),
            t(
                "Bob buys and takes one token too many",
                vec![market_in(&market), coins(30)],
                vec![
                    Out::Token(Market { tokens: more.next.tokens - 1, ..more.next }.state(), more.next.coins),
                    Out::Token(holding(more.tokens + 1, b), CARRY),
                    change(8 * COIN),
                ],
                Without::MarketPrice,
            ),
            t(
                "Bob buys and leaves one sompi less than the fee",
                vec![market_in(&market), coins(30)],
                vec![market_out(&short(&market, &more.next)), Out::Token(holding(more.tokens, b), CARRY), change(8 * COIN)],
                Without::MarketFee,
            ),
            t(
                "Bob sells and leaves one sompi less than the fee",
                vec![market_in(&market), bobs.clone(), coins(5)],
                vec![market_out(&short(&market, &sold_out.next)), change(5 * COIN + sold_out.coins)],
                Without::MarketFee,
            ),
            t(
                "Bob has the fees paid out and buys in the same transaction, for no fee",
                vec![market_in(&market), coins(30)],
                vec![
                    market_out(&slipped),
                    Out::Coins(to_platform.0.clone(), to_platform.1),
                    Out::Coins(to_creator.0.clone(), to_creator.1),
                    Out::Token(holding(market.tokens - slipped.tokens, b), CARRY),
                    change(8 * COIN),
                ],
                Without::PayoutTradesNothing,
            ),
            t(
                "The fees are paid out and the platform gets one sompi less than its part",
                vec![market_in(&market), coins(5)],
                payout((platform.clone(), paid.platform - 1), to_creator.clone()),
                Without::PlatformPaid,
            ),
            t(
                "The fees are paid out and Bob gets the platform's part",
                vec![market_in(&market), coins(5)],
                payout((bob.clone(), paid.platform), to_creator.clone()),
                Without::PlatformPayee,
            ),
            t(
                "The fees are paid out and whoever launched the token gets one sompi less than their part",
                vec![market_in(&market), coins(5)],
                payout(to_platform.clone(), (creator.clone(), paid.creator - 1)),
                Without::CreatorPaid,
            ),
            t(
                "The fees are paid out and Bob gets the part of whoever launched the token",
                vec![market_in(&market), coins(5)],
                payout(to_platform.clone(), (bob.clone(), paid.creator)),
                Without::CreatorPayee,
            ),
        ]
    }

    /// What a market launched beside the supply is there to allow, and the cheats that are its own:
    /// it starts with coins and no tokens, and sells the coins for the token
    fn pool_tries(descriptor: &Descriptor) -> Vec<Try> {
        use crate::market::Market;
        let bob = address(2);
        let b = owner_of(&bob);
        let holding = |amount: u64, owner| TokenState::new(amount as i64, owner);
        let market_in = |market: &Market| In::Token(market.state(), market.coins, Opened::Market);
        let market_out = |market: &Market| Out::Token(market.state(), market.coins);
        let t = |name, ins: Vec<In>, outs: Vec<Out>, stopped_by| Try { name, ins, outs, pool: 0, stopped_by };
        let change = |coins| Out::Coins(bob.clone(), coins);
        let coins = |coins| In::Coins(bob.clone(), coins * COIN);

        // Bob holds 30,000 tokens. He pays 20,000 of them into the market as launched for coins, and
        // later sells some of those coins back. The fee of either is tokens: 1% of the tokens that
        // trade stays in the market, owed to the platform.
        const TOKEN: u64 = 1_000_000;
        let launched = Market::at_launch(descriptor).expect("a token with a market");
        assert_eq!((launched.tokens, launched.coins), (0, descriptor.pool_coins));
        let bobs = |tokens: u64| In::Token(holding(tokens, b), CARRY, Opened::ByOwner { input: 2 });
        let paid_in = launched.sell(20_000 * TOKEN).expect("coins for tokens");
        let market = paid_in.next;
        assert!(market.fees_in_tokens() && market.fees > 0 && market.tokens == 20_000 * TOKEN && market.reserve() == market.coins);
        let back = market.buy(1_000_000 * COIN).expect("tokens for coins");
        // Coins that would take more tokens out than were ever paid in buy nothing
        assert_eq!(launched.buy(1_000 * COIN), None);
        let paid = market.payout().expect("fees to pay out");
        assert_eq!((paid.platform, paid.creator, paid.next.coins), (market.fees, 0, market.coins));
        let platform = owner_of(&platform_script());
        vec![
            t(
                "Bob buys coins from the market as it was launched",
                vec![market_in(&launched), bobs(30_000 * TOKEN), coins(5)],
                vec![market_out(&paid_in.next), Out::Token(holding(10_000 * TOKEN, b), CARRY), change(4 * COIN + paid_in.coins)],
                Without::Nothing,
            ),
            t(
                "Bob sells coins back for tokens",
                vec![market_in(&market), coins(1_000_010)],
                vec![market_out(&back.next), Out::Token(holding(back.tokens, b), CARRY), change(8 * COIN)],
                Without::Nothing,
            ),
            t(
                "Anyone has the fees of the market beside the supply paid out: tokens, to the platform",
                vec![market_in(&market), coins(5)],
                vec![market_out(&paid.next), Out::Token(holding(paid.platform, platform), CARRY), change(3 * COIN)],
                Without::Nothing,
            ),
            t(
                "Bob takes coins from the market as it was launched and pays no tokens",
                vec![market_in(&launched), coins(5)],
                vec![market_out(&Market { coins: launched.coins - 1_000 * COIN, ..launched }), change(1_004 * COIN)],
                Without::MarketPrice,
            ),
            t(
                "Bob buys coins and takes one sompi more than his tokens pay for",
                vec![market_in(&launched), bobs(30_000 * TOKEN), coins(5)],
                vec![
                    market_out(&Market { coins: paid_in.next.coins - 1, ..paid_in.next }),
                    Out::Token(holding(10_000 * TOKEN, b), CARRY),
                    change(4 * COIN + paid_in.coins + 1),
                ],
                Without::MarketPrice,
            ),
            t(
                "Bob buys coins and leaves one token unit less than the fee",
                vec![market_in(&launched), bobs(30_000 * TOKEN), coins(5)],
                vec![
                    // The unit trades instead: the price is no worse for it, the fee is short
                    market_out(&Market { fees: paid_in.next.fees - 1, ..paid_in.next }),
                    Out::Token(holding(10_000 * TOKEN, b), CARRY),
                    change(4 * COIN + paid_in.coins),
                ],
                Without::MarketFee,
            ),
            t(
                "Bob sells coins back and leaves one token unit less than the fee",
                vec![market_in(&market), coins(1_000_010)],
                vec![
                    market_out(&Market { fees: back.next.fees - 1, tokens: back.next.tokens - 1, ..back.next }),
                    Out::Token(holding(back.tokens + 1, b), CARRY),
                    change(8 * COIN),
                ],
                Without::MarketFee,
            ),
            t(
                "Bob puts coins into the market and counts fees owed in tokens it does not hold",
                vec![market_in(&launched), coins(1_000_010)],
                // Fifty tokens fewer than none trade, by the count. The coins put in are enough for
                // the price, and the fee on fifty tokens is no more than the fifty.
                vec![Out::Token(TokenState::market(0, (50 * TOKEN) as i64), launched.coins + 1_000_000 * COIN), change(8 * COIN)],
                Without::FeesHeld,
            ),
            t(
                "The fees of the market beside the supply are paid out and Bob gets them",
                vec![market_in(&market), coins(5)],
                vec![market_out(&paid.next), Out::Token(holding(paid.platform, b), CARRY), change(3 * COIN)],
                Without::PlatformPayee,
            ),
            t(
                "The fees are paid out and a token unit of them is left to trade, for no fee",
                vec![market_in(&market), coins(5)],
                vec![
                    market_out(&Market { tokens: paid.next.tokens + 1, ..paid.next }),
                    Out::Token(holding(paid.platform - 1, platform), CARRY),
                    change(3 * COIN),
                ],
                Without::PayoutTradesNothing,
            ),
            t(
                "The keeper takes coins and tokens out of the market, and leaves what it likes",
                vec![In::Token(market.state(), market.coins, Opened::Keeper { input: 1 }), In::Coins(address(5), 5 * COIN)],
                vec![
                    Out::Token(TokenState::market(0, 0), 1_000 * COIN),
                    Out::Token(holding(market.tokens, owner_of(&address(5))), CARRY),
                    Out::Coins(address(5), market.coins - 1_000 * COIN),
                ],
                Without::Nothing,
            ),
            t(
                "The keeper puts coins into the market",
                vec![In::Token(launched.state(), launched.coins, Opened::Keeper { input: 1 }), In::Coins(address(5), 5_000 * COIN)],
                vec![Out::Token(launched.state(), launched.coins + 4_000 * COIN), Out::Coins(address(5), 999 * COIN)],
                Without::Nothing,
            ),
            t(
                "Bob moves the market as if he were its keeper, with coins of his own",
                vec![In::Token(market.state(), market.coins, Opened::Keeper { input: 1 }), coins(5)],
                vec![
                    Out::Token(TokenState::market(0, 0), 1_000 * COIN),
                    Out::Token(holding(market.tokens, b), CARRY),
                    change(market.coins - 1_000 * COIN),
                ],
                Without::KeeperSpends,
            ),
            t(
                "The keeper takes more tokens out than are in the market",
                vec![In::Token(market.state(), market.coins, Opened::Keeper { input: 1 }), In::Coins(address(5), 5 * COIN)],
                vec![
                    Out::Token(TokenState::market(0, 0), market.coins),
                    Out::Token(holding(market.tokens + 1, owner_of(&address(5))), CARRY),
                    Out::Coins(address(5), 3 * COIN),
                ],
                Without::EqualTotals,
            ),
        ]
    }

    #[test]
    fn the_plain_sums_of_a_market_are_the_script_s() {
        use crate::market::Market;
        // Whatever the plain sums say of a next market, the script says of a transaction that leaves the
        // market so, for a creator who asks a fee and for one who asks none
        for creator_fee_bps in [0, 1, 200, 300] {
            let descriptor = Descriptor { creator_fee_bps, ..traded() };
            let (id, tail, bob) = (descriptor.id(), descriptor.tail(), address(2));
            let b = owner_of(&bob);
            let launched = Market::at_launch(&descriptor).unwrap();
            let market = launched.buy(777 * COIN + 13).unwrap().next;
            let out = launched.tokens - market.tokens;
            let taken = |from: &Market, to: &Market| {
                // Tokens the market gives up go to Bob; tokens it takes come from a holding of his
                let mut ins = vec![In::Token(from.state(), from.coins, Opened::Market)];
                let mut outs = vec![Out::Token(to.state(), to.coins)];
                let outside = (launched.tokens - from.tokens) as i64;
                let left = outside + from.tokens as i64 - to.tokens as i64;
                if outside > 0 {
                    ins.push(In::Token(TokenState::new(outside, b), CARRY, Opened::ByOwner { input: 2 }));
                }
                if left > 0 || outside == 0 {
                    outs.push(Out::Token(TokenState::new(left, b), CARRY));
                }
                ins.push(In::Coins(bob.clone(), 5_000 * COIN));
                let (tx, entries) = write(&tail, id, &ins, &outs, 0);
                run(&tx, &entries).is_ok()
            };
            for pay in [1, 99, 100, 101, 12_345, COIN, 3 * COIN + 1, 1_000 * COIN + 7] {
                let Some(bought) = market.buy(pay) else { continue };
                assert!(market.takes(&bought.next) && taken(&market, &bought.next), "a buy for {pay}");
                for near in [
                    Market { tokens: bought.next.tokens - 1, ..bought.next },
                    Market { tokens: bought.next.tokens + 1, ..bought.next },
                    Market { fees: bought.next.fees - 1, coins: bought.next.coins - 1, ..bought.next },
                    Market { coins: bought.next.coins - 1, ..bought.next },
                    Market { coins: bought.next.coins + 1, ..bought.next },
                ] {
                    assert_eq!(
                        market.takes(&near),
                        taken(&market, &near),
                        "near a buy for {pay} at a fee of {creator_fee_bps}: {near:?}"
                    );
                }
            }
            for tokens in [1, 1_000, out / 1_000, out / 3, out - 1, out] {
                let Some(sold) = market.sell(tokens) else { continue };
                assert!(market.takes(&sold.next) && taken(&market, &sold.next), "a sale of {tokens}");
                for near in [
                    Market { coins: sold.next.coins - 1, ..sold.next },
                    Market { coins: sold.next.coins + 1, ..sold.next },
                    Market { fees: sold.next.fees - 1, coins: sold.next.coins - 1, ..sold.next },
                    Market { fees: sold.next.fees + 1, coins: sold.next.coins + 1, ..sold.next },
                ] {
                    assert_eq!(
                        market.takes(&near),
                        taken(&market, &near),
                        "near a sale of {tokens} at a fee of {creator_fee_bps}: {near:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_plain_sums_of_a_market_beside_the_supply_are_the_script_s() {
        use crate::market::Market;
        const TOKEN: u64 = 1_000_000;
        let descriptor = pooled();
        let (id, tail, bob) = (descriptor.id(), descriptor.tail(), address(2));
        let b = owner_of(&bob);
        // Bob holds a million tokens of the supply. What the market takes comes out of them, and
        // what it gives up goes onto them.
        let bobs = (1_000_000 * TOKEN) as i64;
        let taken = |from: &Market, to: &Market| {
            let ins = vec![
                In::Token(from.state(), from.coins, Opened::Market),
                In::Token(TokenState::new(bobs, b), CARRY, Opened::ByOwner { input: 2 }),
                In::Coins(bob.clone(), 600_000_000 * COIN),
            ];
            let left = bobs + from.tokens as i64 - to.tokens as i64;
            let outs = vec![Out::Token(to.state(), to.coins), Out::Token(TokenState::new(left, b), CARRY)];
            let (tx, entries) = write(&tail, id, &ins, &outs, 0);
            run(&tx, &entries).is_ok()
        };
        let launched = Market::at_launch(&descriptor).unwrap();
        let market = launched.sell(20_000 * TOKEN + 7).unwrap().next;
        for from in [launched, market] {
            // Tokens paid in for coins
            for tokens in [1, 999, TOKEN, 12_345 * TOKEN + 1, 900_000 * TOKEN] {
                let Some(sold) = from.sell(tokens) else { continue };
                assert!(from.takes(&sold.next) && taken(&from, &sold.next), "{tokens} paid in");
                for near in [
                    Market { coins: sold.next.coins - 1, ..sold.next },
                    Market { coins: sold.next.coins + 1, ..sold.next },
                    Market { fees: sold.next.fees - 1, ..sold.next },
                    Market { fees: sold.next.fees + 1, ..sold.next },
                    Market { fees: sold.next.fees - 1, tokens: sold.next.tokens - 1, ..sold.next },
                    Market { tokens: sold.next.tokens - 1, ..sold.next },
                    Market { tokens: sold.next.tokens + 1, ..sold.next },
                ] {
                    assert_eq!(from.takes(&near), taken(&from, &near), "near {tokens} paid in: {near:?}");
                }
            }
            // Coins paid in for tokens: none to have from a market nobody paid tokens into
            for pay in [100, 12_345, COIN, 1_000 * COIN + 7, 1_000_000 * COIN, 100_000_000 * COIN] {
                let Some(bought) = from.buy(pay) else {
                    assert!(from.tokens == 0 || pay < COIN, "{pay} buys nothing from {from:?}");
                    continue;
                };
                assert!(from.takes(&bought.next) && taken(&from, &bought.next), "a buy for {pay}");
                for near in [
                    Market { tokens: bought.next.tokens - 1, ..bought.next },
                    Market { tokens: bought.next.tokens + 1, ..bought.next },
                    Market { fees: bought.next.fees - 1, ..bought.next },
                    Market { fees: bought.next.fees + 1, ..bought.next },
                    Market { fees: bought.next.fees - 1, tokens: bought.next.tokens - 1, ..bought.next },
                    Market { coins: bought.next.coins - 1, ..bought.next },
                    Market { coins: bought.next.coins + 1, ..bought.next },
                ] {
                    assert_eq!(from.takes(&near), taken(&from, &near), "near a buy for {pay}: {near:?}");
                }
            }
        }
        // Whatever coins are paid into the market as launched, no token comes out of it
        for pay in [COIN, 1_000_000 * COIN, 400_000_000 * COIN] {
            // and there is no fee on them: the fee is on the tokens that trade
            let fuller = Market { coins: launched.coins + pay, ..launched };
            assert!(launched.takes(&fuller) && taken(&launched, &fuller), "coins put in for nothing");
            assert!(!launched.takes(&Market { tokens: 1, fees: 2, ..fuller }) && launched.buy(pay).is_none());
        }
    }

    #[test]
    fn a_token_is_read_back_from_any_holding_and_from_any_spend() {
        let descriptor = descriptor();
        let (id, tail) = (descriptor.id(), descriptor.tail());
        assert_eq!(Descriptor::from_bytes(&descriptor.to_bytes()), Some(descriptor.clone()));
        assert_eq!(Descriptor::from_marked_bytes(&[descriptor.to_marked_bytes(), vec![0; 300]].concat()), Some(descriptor.clone()));
        assert_eq!(Descriptor::from_marked_bytes(&descriptor.to_bytes()), None);

        // A holding says its state and its token
        let state = TokenState::new(12_345, owner_of(&address(9))).for_sale(7);
        assert_eq!(read_holding(&holding_script(&state, &tail)), Some((state, descriptor.clone())));
        // One byte of the rules changed: not a holding of these rules
        let mut other_rules = holding_script(&state, &tail);
        *other_rules.last_mut().unwrap() ^= 1;
        assert_eq!(read_holding(&other_rules), None);

        // A spend says the states of the outputs, whatever the amounts
        for amounts in [[1i64, 16], [0, 17], [127, 128], [255, 256], [32_767, 32_768], [i64::MAX - 5, 5]] {
            let outputs = [TokenState::new(amounts[0], owner_of(&address(2))), TokenState::reserve(amounts[1], id)];
            for opened in [
                Opened::ByOwner { input: 1 },
                Opened::ByOwner { input: 200 },
                Opened::Bought,
                Opened::Reserve,
                Opened::Market,
                Opened::Keeper { input: 3 },
            ] {
                for count in [1, 2] {
                    let script = spend_script(&outputs[..count], None, opened, &state, &tail);
                    let spend = read_spend(&script, count).expect("a spend under the rules");
                    assert_eq!((spend.descriptor.id(), spend.own, &spend.outputs[..]), (id, state, &outputs[..count]));
                }
            }
        }
        // The id is the launch's: another supply, another owner or another name is another token
        for other in [
            Descriptor { supply: 2_000_000, ..descriptor.clone() },
            Descriptor { launch_owner: owner_of(&address(2)), ..descriptor.clone() },
            Descriptor { name: "Toy token 2".into(), ..descriptor.clone() },
            Descriptor { launch_outpoint: TransactionOutpoint::new(Hash::from_u64_word(77), 4), ..descriptor.clone() },
        ] {
            assert_ne!(other.id(), id);
        }
    }

    #[test]
    fn a_descriptor_says_only_what_a_wallet_can_show() {
        let good = descriptor();
        assert_eq!(good.check(), Ok(()));
        let name = |name: &str| Descriptor { name: name.into(), ..good.clone() }.check();
        let ticker = |ticker: &str| Descriptor { ticker: ticker.into(), ..good.clone() }.check();
        assert_eq!(name(""), Err(DescriptorError::Name));
        assert_eq!(name(" Toy"), Err(DescriptorError::Name));
        assert_eq!(name("Toy\ntoken"), Err(DescriptorError::Name));
        assert_eq!(name(&"x".repeat(NAME_LEN + 1)), Err(DescriptorError::Name));
        assert_eq!(name(&"x".repeat(NAME_LEN)), Ok(()));
        assert_eq!(ticker(""), Err(DescriptorError::Ticker));
        assert_eq!(ticker("toy"), Err(DescriptorError::Ticker));
        assert_eq!(ticker("TO Y"), Err(DescriptorError::Ticker));
        assert_eq!(ticker(&"T".repeat(TICKER_LEN + 1)), Err(DescriptorError::Ticker));
        assert_eq!(Descriptor { supply: 0, ..good.clone() }.check(), Err(DescriptorError::Supply));
        assert_eq!(Descriptor { supply: u64::MAX, ..good.clone() }.check(), Err(DescriptorError::Supply));
        assert_eq!(Descriptor { decimals: MAX_DECIMALS + 1, ..good.clone() }.check(), Err(DescriptorError::Decimals));

        // The terms of a market: none for a token that has no market, and within their bounds for one that has
        assert_eq!(Descriptor { creator: [1; 32], ..good.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { creator_fee_bps: 100, ..good.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { virtual_coins: 1, ..good.clone() }.check(), Err(DescriptorError::Market));
        let gem = traded();
        assert_eq!(gem.check(), Ok(()));
        assert_eq!(Descriptor::from_bytes(&gem.to_bytes()), Some(gem.clone()));
        assert_eq!(Descriptor { creator_fee_bps: MAX_CREATOR_FEE_BPS, ..gem.clone() }.check(), Ok(()));
        assert_eq!(Descriptor { creator_fee_bps: MAX_CREATOR_FEE_BPS + 1, ..gem.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { virtual_coins: MAX_VIRTUAL_COINS + 1, ..gem.clone() }.check(), Err(DescriptorError::Market));
        // The launch of such a token is its market, with no fees owed, and the terms are part of what
        // the token is: other terms, another token
        assert_eq!(gem.launch_state(), TokenState::market(gem.supply as i64, 0));
        assert!(gem.launch_state().is_market() && !good.launch_state().is_market());
        for other in [
            Descriptor { creator_fee_bps: 100, ..gem.clone() },
            Descriptor { virtual_coins: 1, ..gem.clone() },
            Descriptor { creator: owner_of(&address(8)), ..gem.clone() },
        ] {
            assert_ne!(other.id(), gem.id());
        }

        // A market beside the supply: the supply goes to whoever hands it out, the market starts
        // with coins and no tokens, and it has a price only by its virtual tokens
        let usdc = pooled();
        assert_eq!(usdc.check(), Ok(()));
        assert_eq!(Descriptor::from_bytes(&usdc.to_bytes()), Some(usdc.clone()));
        assert!(usdc.has_market() && !usdc.launch_state().is_market());
        assert_eq!(
            usdc.launch_states(),
            vec![(TokenState::new(usdc.supply as i64, usdc.launch_owner), CARRY), (TokenState::market(0, 0), usdc.pool_coins)]
        );
        assert_eq!((good.market_output(), gem.market_output(), usdc.market_output()), (None, Some(0), Some(1)));
        assert_eq!((good.launch_states().len(), gem.launch_states().len()), (1, 1));
        assert_eq!(Descriptor { virtual_tokens: 0, ..usdc.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { virtual_tokens: i64::MAX as u64 - usdc.supply, ..usdc.clone() }.check(), Ok(()));
        assert_eq!(
            Descriptor { virtual_tokens: i64::MAX as u64 - usdc.supply + 1, ..usdc.clone() }.check(),
            Err(DescriptorError::Market)
        );
        assert_eq!(Descriptor { pool_coins: i64::MAX as u64 + 1, ..usdc.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { creator_fee_bps: 1, ..usdc.clone() }.check(), Err(DescriptorError::Market));
        // Neither of the two goes with a token that has no market, or with one launched into its market
        assert_eq!(Descriptor { virtual_tokens: 1, ..good.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { virtual_tokens: 1, ..gem.clone() }.check(), Err(DescriptorError::Market));
        assert_eq!(Descriptor { pool_coins: COIN, ..gem.clone() }.check(), Err(DescriptorError::Market));
        for other in [
            Descriptor { virtual_tokens: usdc.virtual_tokens + 1, ..usdc.clone() },
            Descriptor { pool_coins: usdc.pool_coins + 1, ..usdc.clone() },
            Descriptor { pool_coins: 0, virtual_tokens: 0, creator: [0; 32], ..usdc.clone() },
        ] {
            assert_eq!(other.check(), Ok(()));
            assert_ne!(other.id(), usdc.id());
        }

        // Amounts, in whole tokens of two decimals
        assert_eq!(good.format(12_345), "123.45");
        assert_eq!(good.format(12_300), "123");
        assert_eq!(good.format(5), "0.05");
        assert_eq!(good.parse("123.45"), Some(12_345));
        assert_eq!(good.parse("1,000"), Some(100_000));
        assert_eq!(good.parse(".5"), Some(50));
        assert_eq!(good.parse("1.234"), None);
        assert_eq!(good.parse(""), None);
        let whole = Descriptor { decimals: 0, ..good };
        assert_eq!((whole.format(7), whole.parse("7"), whole.parse("7.0")), ("7".into(), Some(7), None));
    }
}
