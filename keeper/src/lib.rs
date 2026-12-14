//! The keeper of a token that stands for dollars held elsewhere, and of the market that sells
//! coins for it (`wallet/dahba/src/market.rs`).
//!
//! The keeper's wallet launched the token and holds all of its supply that nobody else holds.
//! Dollars arrive on another chain: the keeper hands the same amount of the token out, here.
//! Tokens come back to the keeper with a note that says where the dollars go out: the keeper
//! lists them, for whoever pays the dollars out to pay them and say so. What is out of the
//! keeper's hands, the supply less what it holds, is what the dollars held elsewhere must cover.
//!
//! What it is built to never do is pay twice for one thing. So:
//!
//! - Whatever it hands out is asked for under a reference (the deposit it is for), and the
//!   reference is written down before anything is sent. The same reference asked again gets the
//!   same answer, and a different amount under it is refused.
//! - One transaction is on its way at a time. It is written down whole before the node sees it,
//!   and nothing else is sent until the chain has it. A keeper that stops in between starts
//!   again by handing the node that same transaction, never a new one for the same thing.
//! - Its wallet is its own: nothing else spends from it.

use dahba_wallet::{Error as WalletError, MarketStep, Source, State, Wallet};
use kaspa_consensus_core::{
    network::NetworkType,
    tx::{Transaction, TransactionOutpoint},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{GetFixedPointResponse, RpcAddress, api::rpc::RpcApi};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How long a transaction the node took may be missing from the chain before it is handed to
/// the node again, in seconds: a node that restarted has forgotten what waited in it
pub const HANDS_AGAIN_AFTER: u64 = 60;
/// How long what was handed out is remembered, in seconds: whoever asks, asks again within
/// minutes if they got no answer, and never after they got one
pub const REMEMBERS_FOR: u64 = 90 * 24 * 3600;
/// The longest reference
pub const LONGEST_REFERENCE: usize = 200;

/// What somebody asks the keeper to hand out
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// What it is for: one deposit, named the same way every time it is asked
    pub reference: String,
    /// An address of this network, public or private
    pub address: String,
    /// Of the token, in its smallest unit
    pub amount: u64,
    /// Coins that go with it, in sompi: a new holder's first network fees. May be none.
    pub coins: u64,
}

/// What was handed out for one reference, or is being
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handed {
    pub address: String,
    pub amount: u64,
    pub coins: u64,
    /// The payment of the token, once the chain has it
    pub token_tx: Option<String>,
    /// The payment of the coins, once the chain has it
    pub coins_tx: Option<String>,
    /// When it was first asked for, in seconds since 1970
    pub at: u64,
}

impl Handed {
    /// Whether all of it is on the chain
    pub fn is_done(&self) -> bool {
        self.token_tx.is_some() && (self.coins == 0 || self.coins_tx.is_some())
    }
}

/// What a transaction on its way is
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Part {
    /// Coins of the keeper's moved to where a payment needs them, before the payment itself
    Ahead,
    Token,
    Coins,
    /// The market's fees paid out to the platform
    Fees,
}

/// The one transaction that was written down to be sent and is not known to be on the chain
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InFlight {
    pub part: Part,
    /// What it was handed out for; none for the fees
    pub reference: Option<String>,
    pub id: String,
    /// The transaction whole, as the node takes it
    pub transaction: String,
    /// What it spends of the keeper's own: all gone from the wallet once the chain has it
    pub spends: Vec<TransactionOutpoint>,
    /// What it spends that anyone may spend (the market): gone while the keeper's own are still
    /// there means somebody else moved it first, and this transaction can never be valid
    pub others: Vec<TransactionOutpoint>,
    pub handed_at: u64,
    /// Whether the node took it
    pub taken: bool,
}

/// What the keeper wrote down. Kept as a file beside the wallet's state.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Book {
    pub handed: BTreeMap<String, Handed>,
    pub in_flight: Option<InFlight>,
    /// When the market's fees were last paid out, in seconds since 1970
    pub fees_paid_at: u64,
}

/// Why the keeper does not do what it is asked
#[derive(Debug)]
pub enum Refusal {
    /// What was asked makes no sense: said back to whoever asked
    Bad(&'static str),
    /// The reference was asked before with another address or amount
    Conflict,
    /// More than the keeper hands out at once
    TooMuch,
    /// The wallet cannot: not enough of the token or of coins, mostly
    Wallet(WalletError),
    /// The node did not answer
    Node(String),
    /// The keeper's folder cannot be written: nothing is sent that is not written down first
    Disk(io::Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bad(why) => f.write_str(why),
            Self::Conflict => f.write_str("That reference was asked before with another address or amount."),
            Self::TooMuch => f.write_str("That is more than the keeper hands out at once."),
            Self::Wallet(why) => write!(f, "the wallet: {why}"),
            Self::Node(why) => write!(f, "the node: {why}"),
            Self::Disk(why) => write!(f, "the keeper's folder: {why}"),
        }
    }
}

impl From<WalletError> for Refusal {
    fn from(why: WalletError) -> Self {
        Self::Wallet(why)
    }
}

/// How far a hand-out is
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// All of it is on the chain
    Done(Handed),
    /// A transaction is on its way: ask again
    Wait,
}

/// A payment of the token that came back to the keeper with a note
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Request {
    /// The transaction that paid it
    pub id: String,
    /// In the token's smallest unit
    pub amount: u64,
    /// As the payer wrote it: where the dollars go out
    pub note: String,
    /// The chain's count of blocks at the payment, and how many came after as far as the keeper read
    pub daa_score: u64,
    pub blocks_since: u64,
    /// Whether the payment can still drop out of the chain
    pub standing: Standing,
}

/// Whether a payment on the chain can still drop out of it
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    /// A fixed point of the network's key is at or over its block: nothing takes it out again
    Final,
    /// Fixed points are signed and none is over its block yet, or the node could not say
    Young,
    /// The key holds no block final (it ended the fixed points): how deep the payment is under
    /// the newest block is all there is to go by
    Unsigned,
}

/// What the node said of the network's fixed points before the keeper last read its chain (see
/// `kaspa_consensus_core::fixed_point`)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fixed {
    /// It did not say: it was not asked yet, did not answer, is of before the call, was told no
    /// fixed point, or does not have the block on its chain yet
    #[default]
    Unknown,
    /// The key ended the fixed points
    Off,
    /// Its chain has the fixed point on it, at this count of blocks (DAA score). The node follows
    /// no chain without that block, so the chain the keeper read after the node said so has the
    /// same blocks at and under this count for good.
    To(u64),
}

impl Fixed {
    pub fn of(said: &GetFixedPointResponse) -> Self {
        match said.block {
            _ if said.serial == 0 => Self::Unknown,
            None => Self::Off,
            Some(_) if said.on_chain => Self::To(said.daa_score),
            Some(_) => Self::Unknown,
        }
    }

    /// The standing of a payment that a chain block with this count of blocks took in
    pub fn standing(self, daa_score: u64) -> Standing {
        match self {
            Self::To(fixed) if daa_score <= fixed => Standing::Final,
            Self::To(_) | Self::Unknown => Standing::Young,
            Self::Off => Standing::Unsigned,
        }
    }
}

/// How often what the wallet read of the chain is written down, at most
const SAVES_EVERY: Duration = Duration::from_secs(5);

/// The node's API version and revision from which it says what it holds final (`get_fixed_point`)
const SAYS_FIXED_SINCE: (u16, u16) = (1, 5);

/// One move of the market, as it is told to whoever draws its chart. Amounts as text: they have
/// more figures than every reader's numbers hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketMove {
    pub id: String,
    pub daa_score: u64,
    /// Milliseconds since 1970
    pub time: u64,
    /// The tokens that trade, the fees owed (tokens), and the coins, before and after
    pub tokens_before: String,
    pub fees_before: String,
    pub coins_before: String,
    pub tokens_after: String,
    pub fees_after: String,
    pub coins_after: String,
}

impl From<&MarketStep> for MarketMove {
    fn from(step: &MarketStep) -> Self {
        let trading = |(tokens, fees, _): (i64, i64, u64)| tokens.saturating_sub(fees).to_string();
        Self {
            id: step.transaction_id.to_string(),
            daa_score: step.daa_score,
            time: step.time,
            tokens_before: trading(step.before),
            fees_before: step.before.1.to_string(),
            coins_before: step.before.2.to_string(),
            tokens_after: trading(step.after),
            fees_after: step.after.1.to_string(),
            coins_after: step.after.2.to_string(),
        }
    }
}

/// Writes a file whole or not at all, and has it on disk before it says so
fn keep(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut file = fs::File::create(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&new, path)
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = text.chars().map(|digit| digit.to_digit(16).and_then(|digit| u8::try_from(digit).ok())).collect();
    let digits = digits?;
    (digits.len() % 2 == 0).then(|| digits.chunks(2).map(|pair| pair.iter().fold(0u8, |byte, digit| (byte << 4) | digit)).collect())
}

/// A transaction as the book keeps it
pub fn written(transaction: &Transaction) -> io::Result<String> {
    Ok(to_hex(&borsh::to_vec(transaction)?))
}

/// The transaction the book kept
pub fn read_back(text: &str) -> Option<Transaction> {
    borsh::from_slice(&from_hex(text)?).ok()
}

pub struct Keeper {
    pub wallet: Wallet,
    pub book: Book,
    pub token: Hash,
    /// The most of the token one reference is handed, in its smallest unit
    pub most: u64,
    dir: PathBuf,
    /// Whether the wallet has read the chain since the keeper started
    pub read: bool,
    /// What the node held final when the chain was last read
    pub fixed: Fixed,
    /// Whether the node said that it knows the call that asks
    node_says_fixed: bool,
    /// When what the wallet read was last written down
    saved: Option<Instant>,
}

/// An address as the network writes it, public or private: both kinds are one kind of text (a
/// private address is that text in its private version), so one address is one text however it
/// was typed. None for what is no such text.
fn as_written(text: &str) -> Option<String> {
    RpcAddress::try_from(text.trim()).ok().map(|address| address.to_string())
}

impl Keeper {
    /// Opens the keeper's folder: the wallet as it last read the chain, and the book. A state
    /// that does not open is read again from the chain; a book that does not open is an error,
    /// because what it knows is nowhere else.
    pub fn open(phrase: &str, network: NetworkType, token: Hash, most: u64, dir: &Path) -> Result<Self, Refusal> {
        fs::create_dir_all(dir).map_err(Refusal::Disk)?;
        let state = fs::read(dir.join("wallet.state")).ok().and_then(|bytes| bincode::deserialize::<State>(&bytes).ok());
        let book = match fs::read(dir.join("book.json")) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|why| Refusal::Disk(io::Error::new(io::ErrorKind::InvalidData, why)))?
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => Book::default(),
            Err(why) => return Err(Refusal::Disk(why)),
        };
        let mut wallet = Wallet::new(phrase, network, state.unwrap_or_default())?;
        // The keeper's phrase is no miner's: no block reward is its own, and it passes over the
        // blocks that hold rewards and nothing else
        wallet.pass_over_rewards(true);
        // The payments that come with a note are what the keeper is asked to pay out
        wallet.keep_noted();
        // and the moves of the market are what its chart is drawn from
        wallet.keep_steps();
        Ok(Self {
            wallet,
            book,
            token,
            most,
            dir: dir.to_owned(),
            read: false,
            fixed: Fixed::Unknown,
            node_says_fixed: false,
            saved: None,
        })
    }

    fn save_book(&self) -> Result<(), Refusal> {
        let bytes = serde_json::to_vec_pretty(&self.book).map_err(|why| Refusal::Disk(io::Error::other(why)))?;
        keep(&self.dir.join("book.json"), &bytes).map_err(Refusal::Disk)
    }

    fn save_state(&self) {
        match bincode::serialize(&self.wallet.state) {
            Ok(bytes) => {
                if let Err(why) = keep(&self.dir.join("wallet.state"), &bytes) {
                    eprintln!("could not keep what the wallet read: {why}");
                }
            }
            Err(why) => eprintln!("could not write the wallet's state down: {why}"),
        }
    }

    /// Reads what the chain has that the wallet has not, and keeps it
    pub async fn read_chain(&mut self, rpc: &impl RpcApi) -> Result<(), Refusal> {
        // Asked before the chain is read, and kept once it was: the node's chain does not leave
        // the block it named, so what is read after the answer has it
        let fixed = self.ask_fixed(rpc).await;
        let changed = self.wallet.sync(rpc).await.map_err(|why| Refusal::Node(why.to_string()))?;
        self.fixed = fixed;
        // What was read is on the chain to be read again: it is written down now and then, not
        // at each of ten blocks a second
        if !self.read || (changed && self.saved.is_none_or(|at| at.elapsed() >= SAVES_EVERY)) {
            self.save_state();
            self.saved = Some(Instant::now());
        }
        self.read = true;
        Ok(())
    }

    /// What the node holds final now
    async fn ask_fixed(&mut self, rpc: &impl RpcApi) -> Fixed {
        if !self.node_says_fixed {
            // A node of before the call hangs up at it: asked only where the node says it knows it
            let knows =
                rpc.get_server_info().await.is_ok_and(|node| (node.rpc_api_version, node.rpc_api_revision) >= SAYS_FIXED_SINCE);
            if !knows {
                return Fixed::Unknown;
            }
            self.node_says_fixed = true;
        }
        match rpc.get_fixed_point().await {
            Ok(said) => Fixed::of(&said),
            Err(_) => {
                // The node may be another one now
                self.node_says_fixed = false;
                Fixed::Unknown
            }
        }
    }

    /// Whether the wallet has this output as its own to spend
    fn owns(&self, outpoint: &TransactionOutpoint) -> bool {
        let state = &self.wallet.state;
        state.utxos.contains_key(outpoint) || state.tokens.holdings.get(outpoint).is_some_and(|holding| holding.path.is_some())
    }

    /// Whether the wallet has this output at all: its own, or one anyone may spend that it follows
    fn has(&self, outpoint: &TransactionOutpoint) -> bool {
        self.wallet.state.utxos.contains_key(outpoint) || self.wallet.state.tokens.holdings.contains_key(outpoint)
    }

    /// Reads the chain and settles the transaction on its way, if there is one. Answers whether
    /// nothing is on its way now: only then may anything else be sent.
    pub async fn settle(&mut self, rpc: &impl RpcApi, now: u64) -> Result<bool, Refusal> {
        self.read_chain(rpc).await?;
        let Some(flight) = self.book.in_flight.clone() else { return Ok(true) };
        let landed = flight.spends.iter().all(|outpoint| !self.has(outpoint));
        let untouched = flight.spends.iter().all(|outpoint| self.has(outpoint));
        let overtaken = untouched && flight.others.iter().any(|outpoint| !self.has(outpoint));
        if landed {
            if let Some(entry) = flight.reference.as_ref().and_then(|reference| self.book.handed.get_mut(reference)) {
                match flight.part {
                    Part::Token => entry.token_tx = Some(flight.id.clone()),
                    Part::Coins => entry.coins_tx = Some(flight.id.clone()),
                    Part::Ahead | Part::Fees => {}
                }
            }
            if flight.part == Part::Fees {
                self.book.fees_paid_at = now;
            }
            println!("on the chain: {:?} {}", flight.part, flight.id);
        } else if overtaken {
            // Somebody moved the market first. Nothing of the keeper's left with this transaction
            // and nothing can: what it spends beside the keeper's own is spent.
            println!("overtaken, and dropped: {:?} {}", flight.part, flight.id);
        } else {
            let again = !flight.taken || now.saturating_sub(flight.handed_at) >= HANDS_AGAIN_AFTER;
            if let Some(transaction) = read_back(&flight.transaction).filter(|_| again) {
                // A node that has it already says so by refusing: that changes nothing
                let taken = rpc.submit_transaction((&transaction).into(), false).await.is_ok();
                if let Some(flight) = self.book.in_flight.as_mut() {
                    flight.taken = flight.taken || taken;
                    flight.handed_at = now;
                }
                self.save_book()?;
            }
            return Ok(false);
        }
        self.book.in_flight = None;
        self.book.handed.retain(|_, entry| !entry.is_done() || entry.at.saturating_add(REMEMBERS_FOR) > now);
        self.save_book()?;
        Ok(true)
    }

    /// Writes a transaction down as the one on its way, and only then hands it to the node
    async fn hand(
        &mut self,
        rpc: &impl RpcApi,
        part: Part,
        reference: Option<&str>,
        transaction: Transaction,
        now: u64,
    ) -> Result<(), Refusal> {
        let spent = || transaction.inputs.iter().map(|input| input.previous_outpoint);
        let spends: Vec<TransactionOutpoint> = spent().filter(|outpoint| self.owns(outpoint)).collect();
        let others: Vec<TransactionOutpoint> = spent().filter(|outpoint| self.has(outpoint) && !self.owns(outpoint)).collect();
        if spends.is_empty() || self.book.in_flight.is_some() {
            return Err(Refusal::Bad("The keeper sends one transaction at a time, and it spends coins of its own."));
        }
        let id = transaction.id().to_string();
        self.book.in_flight = Some(InFlight {
            part,
            reference: reference.map(str::to_owned),
            id: id.clone(),
            transaction: written(&transaction).map_err(Refusal::Disk)?,
            spends,
            others,
            handed_at: now,
            taken: false,
        });
        if let Err(why) = self.save_book() {
            // Not written down: not sent
            self.book.in_flight = None;
            return Err(why);
        }
        match rpc.submit_transaction((&transaction).into(), false).await {
            Ok(_) => {
                if let Some(flight) = self.book.in_flight.as_mut() {
                    flight.taken = true;
                }
                self.save_book()?;
                println!("sent: {part:?} {id}");
            }
            // It stays written down, and is handed to the node again when the keeper next looks
            Err(why) => eprintln!("the node did not take {part:?} {id}: {why}"),
        }
        Ok(())
    }

    /// Hands out what is asked, one step a call: the token, then the coins that go with it. A
    /// reference that was handed out already is answered with what it was handed.
    pub async fn hand_out(&mut self, rpc: &impl RpcApi, ask: &Ask, now: u64) -> Result<Step, Refusal> {
        if ask.reference.is_empty() || ask.reference.len() > LONGEST_REFERENCE {
            return Err(Refusal::Bad("A hand-out needs a reference of up to 200 letters."));
        }
        if ask.amount == 0 {
            return Err(Refusal::Bad("A hand-out is of more than nothing."));
        }
        if ask.amount > self.most {
            return Err(Refusal::TooMuch);
        }
        // Public or private: what is handed to a private address goes into the token's private
        // side, and the chain then names no receiver
        let Ok(to) = self.wallet.parse_destination(&ask.address) else {
            return Err(Refusal::Bad("That is not an address of this network."));
        };
        // As the network writes it: one address is one entry, however it was typed
        let Some(address) = as_written(&ask.address) else {
            return Err(Refusal::Bad("That is not an address of this network."));
        };
        if self.is_own(&address) {
            return Err(Refusal::Bad("That is the keeper's own address."));
        }
        match self.book.handed.get(&ask.reference) {
            Some(entry) if entry.address != address || entry.amount != ask.amount || entry.coins != ask.coins => {
                return Err(Refusal::Conflict);
            }
            Some(entry) if entry.is_done() => return Ok(Step::Done(entry.clone())),
            Some(_) => {}
            None => {
                let entry = Handed { address, amount: ask.amount, coins: ask.coins, token_tx: None, coins_tx: None, at: now };
                self.book.handed.insert(ask.reference.clone(), entry);
                self.save_book()?;
            }
        }
        if !self.settle(rpc, now).await? {
            return Ok(Step::Wait);
        }
        let Some(entry) = self.book.handed.get(&ask.reference).cloned() else { return Ok(Step::Wait) };
        if entry.is_done() {
            return Ok(Step::Done(entry));
        }
        let feerate = rpc.get_fee_estimate().await.map_err(|why| Refusal::Node(why.to_string()))?.priority_bucket.feerate;
        let (part, transaction) = if entry.token_tx.is_none() {
            let plan = self.wallet.plan_token(self.token, Source::Public, to, entry.amount, feerate)?;
            match &plan.first {
                Some(first) => (Part::Ahead, self.wallet.build(first)?),
                None => (Part::Token, self.wallet.build_token(&plan)?),
            }
        } else {
            let plan = self.wallet.plan(Source::Public, to, entry.coins, feerate)?;
            (Part::Coins, self.wallet.build(&plan)?)
        };
        self.hand(rpc, part, Some(&ask.reference), transaction, now).await?;
        Ok(Step::Wait)
    }

    /// Has the market's fees paid out to the platform, where it owes `least` of the token or
    /// more and nothing else is on its way. Answers the fees it sent the payout of.
    pub async fn pay_fees(&mut self, rpc: &impl RpcApi, least: u64, now: u64) -> Result<Option<u64>, Refusal> {
        if !self.settle(rpc, now).await? {
            return Ok(None);
        }
        let Some(at) = self.wallet.newest_market(rpc, self.token).await? else { return Ok(None) };
        let fees = at.2.fees;
        if fees == 0 || fees < least {
            return Ok(None);
        }
        let feerate = rpc.get_fee_estimate().await.map_err(|why| Refusal::Node(why.to_string()))?.priority_bucket.feerate;
        let plan = self.wallet.plan_payout(self.token, Some(&at), feerate)?;
        let (part, transaction) = match &plan.first {
            Some(first) => (Part::Ahead, self.wallet.build(first)?),
            None => (Part::Fees, self.wallet.build_token(&plan)?),
        };
        self.hand(rpc, part, None, transaction, now).await?;
        Ok((part == Part::Fees).then_some(fees))
    }

    /// The payments of the token that came back with a note and were not said to be dealt with,
    /// oldest first, each with whether it can still drop out of the chain (`Standing`): whoever
    /// pays the dollars out waits until it cannot.
    pub fn requests(&self) -> Vec<Request> {
        let read_to = self.wallet.state.daa_score;
        let mut requests: Vec<Request> = self
            .wallet
            .noted()
            .iter()
            .filter(|noted| noted.token == self.token)
            .map(|noted| Request {
                id: noted.transaction_id.to_string(),
                amount: noted.amount,
                note: String::from_utf8_lossy(&noted.note).into_owned(),
                daa_score: noted.daa_score,
                blocks_since: read_to.saturating_sub(noted.daa_score),
                standing: self.fixed.standing(noted.daa_score),
            })
            .collect();
        requests.sort_by(|a, b| (a.daa_score, &a.id).cmp(&(b.daa_score, &b.id)));
        requests
    }

    /// Takes a request off the list: its dollars were paid out, or it was answered some other
    /// way. Whether it was on the list.
    pub fn dealt_with(&mut self, id: &str) -> bool {
        let Ok(id) = id.parse::<Hash>() else { return false };
        let before = self.wallet.noted().len();
        self.wallet.forget_noted(id, self.token);
        let was_there = self.wallet.noted().len() < before;
        if was_there {
            self.save_state();
        }
        was_there
    }

    /// The address as the wallet writes it, for an address of this network, public or private,
    /// that the token can be handed to; none for anything else. Asked before dollars are taken in
    /// for it.
    pub fn address(&self, text: &str) -> Option<String> {
        self.wallet.parse_destination(text).ok()?;
        let written = as_written(text)?;
        (!self.is_own(&written)).then_some(written)
    }

    /// Whether the address, as the wallet writes it, is the one the keeper itself is paid at
    fn is_own(&self, written: &str) -> bool {
        written == self.wallet.public_address().to_string() || written == self.wallet.private_address()
    }

    /// The moves of the token's market that were read off the chain and not yet taken, oldest
    /// first, `most` of them at most: trades, payouts of its fees, and the keeper's own moves
    pub fn steps(&self, most: usize) -> Vec<MarketMove> {
        let steps = self.wallet.steps().iter().filter(|step| step.token == self.token).take(most);
        steps.map(MarketMove::from).collect()
    }

    /// Forgets the moves up to and with the one of transaction `through`: whoever took them has
    /// them. How many were forgotten; none if that transaction is not on the list.
    pub fn steps_taken(&mut self, through: &str) -> usize {
        let Ok(through) = through.parse::<Hash>() else { return 0 };
        let Some(last) = self.wallet.steps().iter().rposition(|step| step.transaction_id == through) else { return 0 };
        let count = last.saturating_add(1);
        self.wallet.forget_steps(count);
        self.save_state();
        count
    }

    /// What the keeper holds of the token, in its smallest unit
    pub fn held(&self) -> u64 {
        self.wallet.token_balances().into_iter().find(|balance| balance.id == self.token).map_or(0, |balance| balance.public)
    }

    /// What is out of the keeper's hands: the supply less what it holds. The dollars held
    /// elsewhere cover this, the market's tokens and the fees owed in it included.
    pub fn out(&self) -> Option<u64> {
        self.wallet.token(self.token)?.supply.checked_sub(self.held())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_written_as_letters_and_read_back() {
        let bytes = [0u8, 1, 15, 16, 127, 128, 255];
        assert_eq!(to_hex(&bytes), "00010f107f80ff");
        assert_eq!(from_hex(&to_hex(&bytes)), Some(bytes.to_vec()));
        assert_eq!(from_hex("0"), None);
        assert_eq!(from_hex("zz"), None);
    }

    #[test]
    fn a_request_is_final_once_a_fixed_point_is_at_or_over_its_block() {
        let block = Some(Hash::from_bytes([7; 32]));
        let said = |serial, block, on_chain, daa_score| GetFixedPointResponse { serial, block, on_chain, daa_score, blue_score: 0 };
        // The node was told nothing, or does not have the block on its chain yet: it cannot say
        assert_eq!(Fixed::of(&said(0, None, false, 0)), Fixed::Unknown);
        assert_eq!(Fixed::of(&said(9, block, false, 0)), Fixed::Unknown);
        // The key ended the fixed points
        assert_eq!(Fixed::of(&said(9, None, false, 0)), Fixed::Off);
        assert_eq!(Fixed::of(&said(9, block, true, 500)), Fixed::To(500));

        assert_eq!(Fixed::To(500).standing(499), Standing::Final);
        assert_eq!(Fixed::To(500).standing(500), Standing::Final);
        assert_eq!(Fixed::To(500).standing(501), Standing::Young);
        assert_eq!(Fixed::Unknown.standing(1), Standing::Young, "a node that cannot say is waited for");
        assert_eq!(Fixed::Off.standing(1), Standing::Unsigned);
        assert_eq!(
            serde_json::to_string(&[Standing::Final, Standing::Young, Standing::Unsigned]).unwrap(),
            r#"["final","young","unsigned"]"#
        );
    }

    #[test]
    fn a_hand_out_is_done_once_all_of_it_is_on_the_chain() {
        let mut entry = Handed { address: "a".into(), amount: 5, coins: 0, token_tx: None, coins_tx: None, at: 0 };
        assert!(!entry.is_done());
        entry.token_tx = Some("t".into());
        assert!(entry.is_done());
        entry.coins = 3;
        assert!(!entry.is_done());
        entry.coins_tx = Some("c".into());
        assert!(entry.is_done());
    }
}
