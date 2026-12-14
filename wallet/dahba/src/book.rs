//! The wallet's block rewards, found in the node's book of them
//! (`kaspa_consensus_core::wallet_book`) and not by reading every block.
//!
//! A wallet that passes over the blocks which hold rewards and nothing else
//! (`kaspa_consensus_core::wallet_skip`) asks the book for the addresses those blocks name, holds
//! each against its key, and of the stretches that name one of its own asks for the lines: from
//! a line it makes the reward's note as every node made it, and with the note what spending it
//! will show. Such a coin is counted (`state::Dormant`): it is in the balance from then on, and
//! the wallet makes its path so that it can be paid with ([`Wallet::wake_question`]).
//!
//! A short stretch is read before the wallet takes it, rewards and payments at once. A long
//! one (a phrase typed in anew has the whole chain to go through) the wallet takes at once,
//! with its payments, and owes itself the rewards (`state::Owed`): those it reads from the
//! newest down while it is open ([`Wallet::fill_question`]), so that what was mined last shows
//! first and can be paid with, and the chain's first days, which are tens of megabytes of
//! addresses, come last.
//!
//! The work comes a little at a time ([`Pass::step`]): a browser's wallet answers its screens
//! between.

use crate::{
    Wallet,
    state::{Made, OwnedNote},
    tree::NoteTree,
};
use dahba_shielded::{
    orchard::{
        Address,
        keys::{Diversifier, FullViewingKey, IncomingViewingKey},
        note::ExtractedNoteCommitment,
    },
    mined::{Mined, MinedKey},
    reward::reward_note,
};
use kaspa_consensus_core::{
    shielded::SHIELDED_ADDRESS_SIZE,
    wallet_book::{
        self, BUCKET, BookAnswer, BookLines, BookNodes, BookQuestion, CHUNK, ChunkAddresses, PART_LEVEL_LEAST, PART_LEVEL_MOST,
        SHORT_ADDRESS_SIZE, ShortAddress, chunk_of, part_of,
    },
    wallet_skip::{STILL_BEING_MADE, TreeNode},
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{GetWalletSkipResponse, api::rpc::RpcApi};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use web_time::Instant;

/// A node knows the book from this revision of its API on
pub(crate) const BOOK_SINCE: (u16, u16) = (1, 7);

/// A stretch of this many blocks or more (by blue score) is taken at once, and its rewards
/// read after ([`Wallet::fill_question`])
pub(crate) const OWES_FROM: u64 = 500_000;

/// How many addresses are held against the wallet's key at a time, and how many notes are made:
/// a tenth of a second or so of all cores, two seconds of a browser that has one
const AT_A_TIME: usize = 4_096;

/// How long one question of the wallet's works on the book before it gives way
const WORKS_FOR: Duration = Duration::from_millis(700);

/// How many coins a wallet wakes with one question
const WAKES_AT_A_TIME: usize = 256;

/// The part of the tree a wallet asks for to wake a coin: the 256 leaves around it
const WAKE_LEVEL: u8 = 8;

/// The keys that tell a reward to be the wallet's and what spending it shows
pub(crate) struct BookKeys {
    pub receiving: IncomingViewingKey,
    pub viewing: FullViewingKey,
    /// The viewing key, made ready for the nullifiers of many rewards at a time
    mined: MinedKey,
}

/// How many rewards' nullifiers are made together: they share what their address costs and one
/// division (`dahba_shielded::mined`). A batch is so many runs that every core has several.
const RUN: usize = 64;

impl BookKeys {
    fn new(receiving: IncomingViewingKey, viewing: FullViewingKey) -> Self {
        let mined = MinedKey::new(&viewing);
        Self { receiving, viewing, mined }
    }

    /// The rewards these lines pay, each with the nullifier that spending it will show: on
    /// every core, a run at a time. The first of them is made the library's way as well, and
    /// where the two differ all of them are: a machine that worked a run out wrongly would be
    /// slow, and not count a coin by a nullifier the chain never shows.
    fn found(&self, lines: &[Line]) -> Vec<Option<Found>> {
        let Some(first) = lines.first() else { return Vec::new() };
        let rewards: Vec<Mined<'_>> =
            lines.iter().map(|line| Mined { coinbase_id: line.transaction_id, index: line.output, address: &line.address, value: line.value }).collect();
        let nullifiers: Vec<Option<[u8; 32]>> = rewards.par_chunks(RUN).flat_map_iter(|run| self.mined.nullifiers(run)).collect();
        if nullifiers.first() != Some(&first.nullifier(self)) {
            return lines.par_iter().map(|line| Some(line.found(line.nullifier(self)?))).collect();
        }
        lines.iter().zip(nullifiers).map(|(line, nullifier)| Some(line.found(nullifier?))).collect()
    }

    /// The one address the wallet has with this diversifier
    fn address(&self, diversifier: [u8; 11]) -> Address {
        self.receiving.address(Diversifier::from_bytes(diversifier))
    }

    /// The wallet's address that an address in the short form may be: it is, where the whole
    /// address is this one's
    fn own(&self, short: &ShortAddress) -> Option<Address> {
        let address = self.address(short[..11].try_into().expect("eleven bytes"));
        (address.to_raw_address_bytes()[11..SHORT_ADDRESS_SIZE] == short[11..]).then_some(address)
    }
}

/// A reward of the wallet's as the book has it
#[derive(Clone, Debug)]
pub struct Found {
    /// The number of the chain block that pays it
    pub number: u64,
    /// The block holds more than rewards: a wallet that passes over reads it whole
    pub holds: bool,
    pub position: u64,
    pub value: u64,
    pub nullifier: [u8; 32],
    pub transaction_id: Hash,
    pub output: u32,
    /// Which of the wallet's addresses it pays
    pub diversifier: [u8; 11],
    pub time: u64,
    pub daa_score: u64,
}

/// A reward that names an address of the wallet's: what its note is made from
struct Line {
    number: u64,
    holds: bool,
    position: u64,
    value: u64,
    transaction_id: Hash,
    output: u32,
    time: u64,
    daa_score: u64,
    /// The address it pays, as the chain has it
    address: [u8; SHIELDED_ADDRESS_SIZE],
}

impl Line {
    /// The note, what spending it shows, and its leaf in the tree
    fn note(&self, keys: &BookKeys) -> Option<(OwnedNote, TreeNode)> {
        let address = self.address;
        let note = reward_note(self.transaction_id, self.output, &address, self.value)?;
        let nullifier = note.nullifier(&keys.viewing).to_bytes();
        let leaf = ExtractedNoteCommitment::from(note.commitment()).to_bytes();
        let (rho, rseed) = (note.rho().to_bytes(), *note.rseed().as_bytes());
        Some((OwnedNote { recipient: address.to_vec(), value: self.value, rho, rseed, position: self.position, nullifier }, leaf))
    }

    /// What spending the reward will show, made the library's way. `None` for a reward that
    /// is no note.
    fn nullifier(&self, keys: &BookKeys) -> Option<[u8; 32]> {
        let note = reward_note(self.transaction_id, self.output, &self.address, self.value)?;
        Some(note.nullifier(&keys.viewing).to_bytes())
    }

    fn found(&self, nullifier: [u8; 32]) -> Found {
        Found {
            number: self.number,
            holds: self.holds,
            position: self.position,
            value: self.value,
            nullifier,
            transaction_id: self.transaction_id,
            output: self.output,
            diversifier: self.address[..11].try_into().expect("eleven bytes"),
            time: self.time,
            daa_score: self.daa_score,
        }
    }
}

/// The lines that pay one of these addresses, which are the wallet's by their number in the
/// chunk's list: where the whole address the lines came with is that address
fn lines_of(lines: &BookLines, own: &HashMap<u32, Address>) -> Vec<Line> {
    let mut found = Vec::new();
    // Each address's bytes once: a miner that keeps its address is paid at it thousands of times
    let mut whole: HashMap<u32, [u8; SHIELDED_ADDRESS_SIZE]> = HashMap::new();
    for block in &lines.blocks {
        for coinbase in &block.coinbases {
            for reward in &coinbase.rewards {
                let Some(address) = own.get(&reward.address) else { continue };
                let address = whole.entry(reward.address).or_insert_with(|| address.to_raw_address_bytes());
                if lines.address(reward.address) != Some(&*address) {
                    continue;
                }
                found.push(Line {
                    number: block.number,
                    holds: block.holds,
                    position: block.size_before.saturating_add(reward.leaf.into()),
                    value: reward.value,
                    transaction_id: coinbase.id,
                    output: reward.output,
                    time: block.timestamp,
                    daa_score: block.daa_score,
                    address: *address,
                });
            }
        }
    }
    found
}

/// The buckets of a chunk's list that hold one of these numbers, the ones next to each other
/// as one: from which number up to before which
fn buckets_of(numbers: impl Iterator<Item = u32>) -> VecDeque<(u32, u32)> {
    let buckets: BTreeSet<u32> = numbers.map(|number| number / BUCKET).collect();
    let mut ranges: VecDeque<(u32, u32)> = VecDeque::new();
    for bucket in buckets {
        let (from, to) = (bucket.saturating_mul(BUCKET), bucket.saturating_add(1).saturating_mul(BUCKET));
        match ranges.back_mut() {
            Some(last) if last.1 == from => last.1 = to,
            _ => ranges.push_back((from, to)),
        }
    }
    ranges
}

async fn ask(rpc: &impl RpcApi, question: BookQuestion) -> Option<BookAnswer> {
    wallet_book::decode_answer(&rpc.get_wallet_book(wallet_book::encode_question(&question)).await.ok()?)
}

async fn ask_lines(rpc: &impl RpcApi, question: BookQuestion) -> Option<BookLines> {
    match ask(rpc, question).await? {
        BookAnswer::Lines(lines) => BookLines::decode(&lines),
        _ => None,
    }
}

/// The reading of the book for one stretch of chain: after the block `low` up to `high`
pub(crate) struct Pass {
    low: Hash,
    high: Hash,
    /// From the newest chunk down
    down: bool,
    /// The numbers of the two blocks, once the node has said them
    numbers: Option<(u64, u64)>,
    /// The chunk to ask the addresses from next
    from: Option<u64>,
    /// No more addresses to ask for
    asked: bool,
    /// The chunks whose addresses the node gave and the wallet has yet to hold against its key
    waiting: VecDeque<ChunkAddresses>,
    /// Of the first of them: how many addresses were held against the key, and which may be
    /// the wallet's, by their number in the chunk's list
    held: usize,
    own: HashMap<u32, Address>,
    /// The buckets of its list whose lines are still to ask for, and the lines so far
    buckets: Option<VecDeque<(u32, u32)>>,
    got: Vec<Line>,
    /// The lines of that chunk that are the wallet's, and how many of their notes were made
    lines: Option<(Vec<Line>, usize)>,
    /// The rewards of the chunk being read, and of the chunks read
    reading: Vec<Found>,
    found: Vec<Found>,
    /// The last chunk read, and how many addresses the chunks read had since that was last told
    read: Option<u64>,
    told: Option<u64>,
    held_since: u64,
    /// How many addresses are not held against the key yet: given and waiting, and those of
    /// the chunks to come where the node has counted them
    waits: u64,
    left: Option<u64>,
}

/// What a step of a pass came to
enum Went {
    /// More to do
    More,
    /// Every chunk of the stretch is read
    Read,
    /// The node did not answer, or not with what was asked: the pass stays as it is
    Failed,
    /// A block of the stretch is not on the node's chain
    Gone,
}

/// What a moment's work on the stretch a wallet is passing over came to
pub(crate) enum Step {
    /// More to do
    More,
    /// Every reward of the stretch that is the wallet's, in the tree's order
    Done(GetWalletSkipResponse, Vec<Found>),
    /// The stretch is a long one: the wallet takes it now and reads its rewards after
    Owing(GetWalletSkipResponse),
    Failed,
    Gone,
}

impl Pass {
    fn new(low: Hash, high: Hash, down: bool, from: Option<u64>) -> Self {
        Self {
            low,
            high,
            down,
            numbers: None,
            from,
            asked: false,
            waiting: VecDeque::new(),
            held: 0,
            own: HashMap::new(),
            buckets: None,
            got: Vec::new(),
            lines: None,
            reading: Vec::new(),
            found: Vec::new(),
            read: None,
            told: None,
            held_since: 0,
            waits: 0,
            left: None,
        }
    }

    /// A little of the work: one question to the node, or one batch of addresses or of notes
    async fn step(&mut self, rpc: &impl RpcApi, keys: &BookKeys) -> Went {
        // Notes to make
        if let Some((lines, made)) = self.lines.as_mut() {
            let batch = &lines[*made..lines.len().min(*made + AT_A_TIME)];
            let found = keys.found(batch);
            *made += batch.len();
            let all = *made >= lines.len();
            // The rewards the wallet takes from the book: those of the stretch's blocks that it
            // passes over
            if let Some((low, high)) = self.numbers {
                self.reading.extend(found.into_iter().flatten().filter(|found| found.number > low && found.number <= high && !found.holds));
            }
            if all {
                self.lines = None;
                self.next_chunk();
            }
            return Went::More;
        }
        let Some(chunk) = self.waiting.front() else {
            if self.asked {
                return Went::Read;
            }
            let question = BookQuestion::Addresses { low: self.low, high: self.high, from: self.from, down: self.down };
            return match ask(rpc, question).await {
                Some(BookAnswer::Addresses(answer)) => {
                    // One after the other, from the one asked for: anything else is no answer
                    let first = self.from.unwrap_or(match self.down {
                        true => chunk_of(answer.high_number),
                        false => chunk_of(answer.low_number.saturating_add(1)),
                    });
                    let in_order = answer.chunks.iter().enumerate().all(|(nth, chunk)| {
                        let nth = nth as u64;
                        Some(chunk.chunk) == if self.down { first.checked_sub(nth) } else { first.checked_add(nth) }
                    });
                    if !in_order
                        || (answer.chunks.is_empty() && answer.next.is_some())
                        || answer.chunks.iter().any(|chunk| chunk.addresses.len() % SHORT_ADDRESS_SIZE != 0)
                    {
                        return Went::Failed;
                    }
                    self.numbers = Some((answer.low_number, answer.high_number));
                    self.asked = answer.next.is_none();
                    self.from = answer.next;
                    self.waits += answer.chunks.iter().map(|chunk| chunk.addresses().len() as u64).sum::<u64>();
                    self.left = if self.asked { Some(0) } else { answer.left };
                    self.waiting.extend(answer.chunks);
                    Went::More
                }
                Some(BookAnswer::Gone) => Went::Gone,
                _ => Went::Failed,
            };
        };
        let number = chunk.chunk;
        // Lines to ask for, a run of buckets at a time
        if let Some(buckets) = self.buckets.as_mut() {
            let Some(&(from, to)) = buckets.front() else {
                self.buckets = None;
                self.lines = Some((std::mem::take(&mut self.got), 0));
                return Went::More;
            };
            let lines = ask_lines(rpc, BookQuestion::Lines { high: self.high, chunk: number, from, to }).await;
            let Some(lines) = lines.filter(|lines| lines.chunk == number && lines.first <= from) else { return Went::Failed };
            self.got.extend(lines_of(&lines, &self.own));
            buckets.pop_front();
            return Went::More;
        }
        // Addresses to hold against the key
        let addresses: Vec<ShortAddress> = chunk.addresses().skip(self.held).take(AT_A_TIME).copied().collect();
        let (all, inline) = (chunk.addresses().len(), !chunk.lines.is_empty());
        if !addresses.is_empty() {
            let own: Vec<Option<Address>> = addresses.par_iter().map(|address| keys.own(address)).collect();
            self.own.extend((self.held as u32..).zip(own).filter_map(|(number, own)| Some((number, own?))));
            self.held += addresses.len();
            if self.held < all {
                return Went::More;
            }
        }
        if self.own.is_empty() {
            self.next_chunk();
            return Went::More;
        }
        // The chunk may name the wallet. Its lines came along where they are few
        if inline {
            let lines = self.waiting.front().and_then(|chunk| BookLines::decode(&chunk.lines));
            let Some(lines) = lines.filter(|lines| lines.chunk == number && lines.first == 0) else { return Went::Failed };
            self.lines = Some((lines_of(&lines, &self.own), 0));
        } else {
            self.buckets = Some(buckets_of(self.own.keys().copied()));
        }
        Went::More
    }

    fn next_chunk(&mut self) {
        if let Some(chunk) = self.waiting.pop_front() {
            let addresses = chunk.addresses().len() as u64;
            self.read = Some(chunk.chunk);
            self.held_since += addresses;
            self.waits = self.waits.saturating_sub(addresses);
        }
        self.found.append(&mut self.reading);
        self.held = 0;
        self.own.clear();
    }
}

/// What a wallet that takes its rewards from the book keeps for it
pub struct Book {
    pub(crate) keys: BookKeys,
    /// The stretch being passed over, from one question of the wallet's to the next
    pass: futures::lock::Mutex<Option<(Pass, GetWalletSkipResponse)>>,
    /// The stretch whose rewards the wallet owes itself, likewise
    owed: futures::lock::Mutex<Option<Pass>>,
    /// The chunks the wallet read to wake coins, kept while it wakes more of the same
    woke: Mutex<BTreeMap<u64, Arc<BookLines>>>,
}

impl Book {
    pub(crate) fn new(receiving: IncomingViewingKey, viewing: FullViewingKey) -> Self {
        Self { keys: BookKeys::new(receiving, viewing), pass: Default::default(), owed: Default::default(), woke: Default::default() }
    }

    /// Works for a moment on the rewards of the stretch from `low` to where `skip`, the node's
    /// answer to the question that passes over, leaves the wallet at `high`. `skip` is asked
    /// for where no pass of that stretch is under way; it says as well whether the stretch is
    /// one the wallet takes at once and reads the rewards of after.
    pub(crate) async fn work<R: RpcApi>(
        &self,
        rpc: &R,
        low: Hash,
        skip: impl AsyncFnOnce() -> Option<(GetWalletSkipResponse, Option<Hash>, bool)>,
    ) -> Step {
        let mut pass = self.pass.lock().await;
        if pass.as_ref().is_none_or(|(pass, _)| pass.low != low) {
            *pass = None;
            let Some((answer, high, owing)) = skip().await else { return Step::Failed };
            // An answer that takes the wallet nowhere has no stretch to find rewards in
            let Some(high) = high else { return Step::Done(answer, Vec::new()) };
            if owing {
                return Step::Owing(answer);
            }
            *pass = Some((Pass::new(low, high, false, None), answer));
        }
        let began = Instant::now();
        loop {
            let (reading, _) = pass.as_mut().expect("made above");
            match reading.step(rpc, &self.keys).await {
                Went::More if began.elapsed() < WORKS_FOR => continue,
                Went::More => return Step::More,
                Went::Failed => return Step::Failed,
                Went::Gone => {
                    *pass = None;
                    return Step::Gone;
                }
                Went::Read => {
                    let (mut reading, answer) = pass.take().expect("made above");
                    reading.found.sort_unstable_by_key(|found| found.position);
                    return Step::Done(answer, reading.found);
                }
            }
        }
    }

    /// Works for a moment on the rewards a wallet owes itself: those of the stretch from `low`
    /// to `high`, of which the chunks from `from` up are read
    async fn fill(&self, rpc: &impl RpcApi, low: Hash, high: Hash, from: Option<u64>) -> Filled {
        let mut pass = self.owed.lock().await;
        if pass.as_ref().is_none_or(|pass| (pass.low, pass.high, pass.told) != (low, high, from)) {
            let mut reading = Pass::new(low, high, true, None);
            reading.told = from;
            match from {
                // Chunk zero is read: nothing is under it
                Some(0) => reading.asked = true,
                Some(from) => reading.from = Some(from - 1),
                None => {}
            }
            *pass = Some(reading);
        }
        let reading = pass.as_mut().expect("made above");
        let began = Instant::now();
        let went = loop {
            match reading.step(rpc, &self.keys).await {
                Went::More if began.elapsed() < WORKS_FOR => continue,
                went => break went,
            }
        };
        match went {
            Went::Failed if reading.found.is_empty() && reading.held_since == 0 => return Filled::Failed,
            Went::Gone => {
                *pass = None;
                return Filled::Gone;
            }
            _ => {}
        }
        let done = matches!(went, Went::Read);
        reading.told = reading.read.or(reading.told);
        let filled = Filled::Read {
            found: std::mem::take(&mut reading.found),
            read_from: reading.told,
            held: std::mem::take(&mut reading.held_since),
            waits: reading.left.map(|left| left.saturating_add(reading.waits)),
            done,
        };
        if done {
            *pass = None;
        }
        filled
    }
}

/// What a wallet asks to find the rewards it owes itself (`state::Owed`)
pub struct FillQuestion {
    low: Hash,
    high: Hash,
    from: Option<u64>,
    book: Arc<Book>,
}

/// What a moment's reading of the book gave for it
pub struct FillAnswer {
    low: Hash,
    high: Hash,
    from: Option<u64>,
    filled: Filled,
}

impl FillAnswer {
    /// The node gave nothing this time: asked again later, not at once
    pub fn is_nothing(&self) -> bool {
        matches!(self.filled, Filled::Failed | Filled::Gone)
    }
}

enum Filled {
    Read {
        /// The wallet's rewards in the chunks read
        found: Vec<Found>,
        /// The chunks from this one up are read
        read_from: Option<u64>,
        /// How many addresses those chunks had, and how many the rest of the stretch has, where
        /// the node has said
        held: u64,
        waits: Option<u64>,
        /// The whole stretch is read
        done: bool,
    },
    Failed,
    Gone,
}

/// What a wallet asks to make counted coins into notes it can pay with
pub struct WakeQuestion {
    cursor: Hash,
    size: u64,
    /// By position: where it is, the nullifier it is counted by, what it is worth, and what its
    /// note is made from where the wallet kept that
    coins: Vec<(u64, [u8; 32], u64, Option<Made>)>,
    book: Arc<Book>,
}

/// What the node gave for it, read: the notes, each with the nodes beside its path
pub struct WakeAnswer {
    cursor: Hash,
    size: u64,
    /// Each with its leaf, and from the leaves up the nodes beside its path
    notes: Vec<(OwnedNote, TreeNode, Vec<Option<TreeNode>>)>,
    /// Coins that are not where the wallet counted them: counted no longer
    not_there: Vec<[u8; 32]>,
}

/// What a node says of its book of block rewards (`Wallet::book_says`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookSays {
    /// It answers from it
    Yes,
    /// It has one that is behind the chain at the moment
    NotYet,
    /// It gave nothing: it has none, or could not be reached
    No,
}

impl Wallet {
    /// Whether the node answers from its book of block rewards now: a node that has one by its
    /// revision is still reading the chain into it for some minutes after it was first asked,
    /// and one that dropped the chain's first blocks never has it. Asked with the chain's first
    /// block ([`Self::first_block`]), of which the book holds nothing: the answer is a few bytes.
    pub async fn book_answers(rpc: &impl RpcApi, first: Hash) -> bool {
        Self::book_says(rpc, first).await == BookSays::Yes
    }

    /// The same, and where the node gave nothing, whether it said that it will: its tree or its
    /// book is behind the chain for a moment (a block came, another wallet is being answered),
    /// or it is reading the chain into its book. Worth asking again before the wallet finds
    /// its rewards the long way.
    pub async fn book_says(rpc: &impl RpcApi, first: Hash) -> BookSays {
        let question = wallet_book::encode_question(&BookQuestion::Addresses { low: first, high: first, from: None, down: false });
        match rpc.get_wallet_book(question).await {
            Ok(answer) => match wallet_book::decode_answer(&answer) {
                Some(BookAnswer::Addresses(_)) => BookSays::Yes,
                _ => BookSays::No,
            },
            Err(error) if error.to_string().contains(STILL_BEING_MADE) => BookSays::NotYet,
            Err(_) => BookSays::No,
        }
    }

    /// What the wallet asks next to find the block rewards it owes itself: those of a long
    /// stretch of chain it took at once (`state::Owed`). `None` where it owes none.
    pub fn fill_question(&self) -> Option<FillQuestion> {
        let owed = self.state.owed.as_ref()?;
        Some(FillQuestion { low: owed.low, high: owed.high, from: owed.read_from, book: self.book.clone() })
    }

    /// Reads the node's book for a moment: the addresses of the next chunks down, each held
    /// against the wallet's key, and the lines of the ones that are its own
    pub async fn fill_ask(rpc: &impl RpcApi, question: &FillQuestion) -> FillAnswer {
        let FillQuestion { low, high, from, book } = question;
        FillAnswer { low: *low, high: *high, from: *from, filled: book.fill(rpc, *low, *high, *from).await }
    }

    /// Counts the rewards an answer found. Returns whether anything changed, how far it is
    /// included; nothing where the wallet owes something else by now.
    pub fn fill_apply(&mut self, answer: FillAnswer) -> bool {
        let FillAnswer { low, high, from, filled } = answer;
        if self.state.owed.as_ref().is_none_or(|owed| (owed.low, owed.high, owed.read_from) != (low, high, from)) {
            return false;
        }
        let Filled::Read { found, read_from, held, waits, done } = filled else { return false };
        let changed = self.state.count_owed(&found);
        match self.state.owed.as_mut().filter(|_| !done) {
            Some(owed) => {
                owed.read_from = read_from;
                owed.held = owed.held.saturating_add(held);
                if let Some(waits) = waits {
                    owed.addresses = Some(owed.held.saturating_add(waits));
                }
            }
            None => self.state.owed.0 = None,
        }
        // The place to go back to holds what was found so far, and all of it once it is all found
        if changed || done {
            self.earlier.keep_found(&self.state, done);
        }
        changed || done || held > 0
    }

    /// Of the block rewards the wallet owes itself, how much it has found: nothing at 0, all
    /// at 1. `None` where it owes none.
    pub fn owed_part(&self) -> Option<f64> {
        self.state.owed.as_ref().map(|owed| owed.part())
    }

    /// The coins the wallet only counts that it would wake next, so that it can pay with them:
    /// the ones worth the most, of those worth the same the older, as many as it keeps notes
    /// ([`Self::keep_awake_at_most`]) and a batch at a time. `None` where it counts none or keeps
    /// as many notes as it may.
    pub fn wake_question(&self) -> Option<WakeQuestion> {
        let book = self.book.clone();
        let room = self.awake_at_most.unwrap_or(usize::MAX).saturating_sub(self.state.notes.len()).min(WAKES_AT_A_TIME);
        let cursor = self.state.cursor?;
        if room == 0 || self.state.dormant.is_empty() {
            return None;
        }
        // The `room` that come first, without a list of them all: a wallet counts millions
        let mut first: std::collections::BinaryHeap<(std::cmp::Reverse<u64>, u64, [u8; 32])> = std::collections::BinaryHeap::with_capacity(room + 1);
        for (nullifier, position, value) in self.state.dormant.coins() {
            let coin = (std::cmp::Reverse(value), position, *nullifier);
            if first.len() < room {
                first.push(coin);
            } else if first.peek().is_some_and(|last| coin < *last) {
                first.pop();
                first.push(coin);
            }
        }
        let coins: Vec<(u64, u64, [u8; 32])> = first.into_sorted_vec().into_iter().map(|(value, position, nullifier)| (value.0, position, nullifier)).collect();
        let mut coins: Vec<(u64, [u8; 32], u64, Option<Made>)> =
            coins.into_iter().map(|(value, position, nullifier)| (position, nullifier, value, self.state.made.get(&nullifier).cloned())).collect();
        coins.sort_unstable_by_key(|coin| coin.0);
        Some(WakeQuestion { cursor, size: self.state.tree.size(), coins, book })
    }

    /// Asks the node for what makes those coins notes: the tree's nodes around each, and for
    /// a coin the wallet kept nothing to make the note from, the lines of the chunk that paid
    /// it. `None` where the node did not answer, or its tree is not at the block the wallet has
    /// read to.
    pub async fn wake_ask(rpc: &impl RpcApi, question: &WakeQuestion) -> Option<WakeAnswer> {
        let WakeQuestion { cursor, size, coins, book } = question;
        let high = *cursor;
        let keys = &book.keys;
        let mut lines: Vec<Line> = Vec::with_capacity(coins.len());
        let mut unmade: Vec<u64> = Vec::new();
        for (position, _, value, made) in coins {
            match made {
                Some(Made { transaction_id, output, diversifier }) => lines.push(Line {
                    number: 0,
                    holds: false,
                    position: *position,
                    value: *value,
                    transaction_id: *transaction_id,
                    output: *output,
                    time: 0,
                    daa_score: 0,
                    address: keys.address(*diversifier).to_raw_address_bytes(),
                }),
                None => unmade.push(*position),
            }
        }
        let mut rest = unmade.as_slice();
        while let Some(&position) = rest.first() {
            // The chunk that paid the first of them, and every coin of the batch it paid
            let kept = {
                let kept = book.woke.lock().expect("nothing fails with it held");
                kept.values().find(|lines| lines.blocks.first().is_some_and(|block| block.size_before <= position) && position < lines_end(lines)).cloned()
            };
            let chunk = match kept {
                Some(lines) => lines,
                None => {
                    let lines = Arc::new(ask_lines(rpc, BookQuestion::LinesAt { high, position }).await?);
                    let mut kept = book.woke.lock().expect("nothing fails with it held");
                    // A few chunks are kept: coins are woken in the tree's order
                    while kept.len() >= 4 {
                        kept.pop_first();
                    }
                    kept.insert(lines.chunk, lines.clone());
                    lines
                }
            };
            let end = lines_end(&chunk);
            let here = rest.iter().take_while(|position| **position < end).count();
            if here == 0 {
                // The chunk the node gave does not hold the leaf it was asked by
                return None;
            }
            let (wanted, later) = rest.split_at(here);
            rest = later;
            for block in &chunk.blocks {
                for coinbase in &block.coinbases {
                    for reward in &coinbase.rewards {
                        let position = block.size_before.saturating_add(reward.leaf.into());
                        if wanted.binary_search(&position).is_err() {
                            continue;
                        }
                        // The address the line names is the wallet's, or the coin is not this line's
                        let Some(whole) = chunk.address(reward.address) else { continue };
                        let address = keys.address(whole[..11].try_into().expect("eleven bytes"));
                        if address.to_raw_address_bytes() != *whole {
                            continue;
                        }
                        lines.push(Line {
                            number: block.number,
                            holds: block.holds,
                            position,
                            value: reward.value,
                            transaction_id: coinbase.id,
                            output: reward.output,
                            time: block.timestamp,
                            daa_score: block.daa_score,
                            address: *whole,
                        });
                    }
                }
            }
        }
        let made: Vec<Option<(OwnedNote, TreeNode)>> = lines.par_iter().map(|line| line.note(keys)).collect();
        let mut made: HashMap<u64, (OwnedNote, TreeNode)> = made.into_iter().flatten().map(|made| (made.0.position, made)).collect();
        // A coin whose line makes another note than the one counted is not the wallet's to
        // wake: the book it was counted from, or this one, is not the chain's
        let mut not_there = Vec::new();
        let mut there = Vec::with_capacity(coins.len());
        for (position, nullifier, ..) in coins {
            match made.remove(position).filter(|(note, _)| note.nullifier == *nullifier) {
                Some(made) => there.push(made),
                None => not_there.push(*nullifier),
            }
        }
        // The tree around each: the part its leaf is in, whole, and beside that part's path
        let mut wanted: Vec<u64> = there.iter().map(|(note, _)| part_of(note.position, WAKE_LEVEL)).collect::<BTreeSet<u64>>().into_iter().collect();
        let mut parts: HashMap<u64, BookNodes> = HashMap::new();
        while !wanted.is_empty() {
            let BookAnswer::Nodes(nodes) = ask(rpc, BookQuestion::Nodes { high, level: WAKE_LEVEL, parts: wanted.clone() }).await? else { return None };
            let given = nodes.len();
            if given == 0 || given > wanted.len() {
                return None;
            }
            for (nodes, part) in nodes.into_iter().zip(wanted.drain(..given)) {
                if (nodes.level, nodes.part, nodes.size) != (WAKE_LEVEL, part, *size) {
                    return None;
                }
                parts.insert(part, nodes);
            }
        }
        let mut notes = Vec::with_capacity(there.len());
        for (note, leaf) in there {
            let nodes = &parts[&part_of(note.position, WAKE_LEVEL)];
            // The leaf the tree has there is this note's, or the coin is not there
            if nodes.node(0, note.position) != Some(leaf) {
                not_there.push(note.nullifier);
                continue;
            }
            let beside = (0..NoteTree::DEPTH).map(|level| nodes.node(level, (note.position >> level) ^ 1)).collect();
            notes.push((note, leaf, beside));
        }
        Some(WakeAnswer { cursor: high, size: *size, notes, not_there })
    }

    /// Makes the coins of an answer notes: each with its path, kept up from here on like any
    /// note's. Returns how many were woken; nothing where the wallet has read on since it asked.
    pub fn wake_apply(&mut self, answer: WakeAnswer) -> usize {
        if self.state.cursor != Some(answer.cursor) || self.state.tree.size() != answer.size {
            return 0;
        }
        let mut woken = 0;
        let mut changed = false;
        let notes: Vec<(OwnedNote, TreeNode, Vec<Option<TreeNode>>)> = answer
            .notes
            .into_iter()
            .filter(|(note, ..)| self.state.dormant.value_of(&note.nullifier) == Some(note.value) && !self.state.notes.contains_key(&note.nullifier))
            .collect();
        // Each path is held against the tree the wallet has before it is kept: nodes that are
        // not this tree's are found here, and not when a payment is proven with them and
        // turned down
        let leaves: Vec<(u64, TreeNode, &[Option<TreeNode>])> = notes.iter().map(|(note, leaf, beside)| (note.position, *leaf, beside.as_slice())).collect();
        let lead = self.state.tree.lead_to_the_root(&leaves);
        for ((note, _, beside), _) in notes.into_iter().zip(lead).filter(|(_, leads)| *leads) {
            if self.state.notes.contains_key(&note.nullifier) || self.state.tree.keep(note.position, &beside).is_none() {
                continue;
            }
            self.state.dormant.wake(&note.nullifier);
            self.state.notes.insert(note.nullifier, note);
            woken += 1;
        }
        // A coin that is not in the tree where it was counted was never the wallet's
        for nullifier in answer.not_there {
            changed |= self.state.dormant.wake(&nullifier).is_some();
        }
        if woken > 0 || changed {
            self.state.keep_made();
            // All of them, once none is left that is only counted
            let all = self.state.dormant.nullifiers().next().is_none();
            self.earlier.keep_found(&self.state, all);
        }
        woken
    }
}

/// The tree's size after the last block of these lines that pays: no leaf at or past it is
/// one of theirs. (Leaves of the chunk's later blocks that pay nothing are none of theirs either.)
fn lines_end(lines: &BookLines) -> u64 {
    let Some(last) = lines.blocks.last() else { return 0 };
    let leaves = last.coinbases.iter().flat_map(|coinbase| &coinbase.rewards).map(|reward| u64::from(reward.leaf) + 1).max().unwrap_or(0);
    last.size_before.saturating_add(leaves)
}

// What the wallet reads by: a chunk is so many chain blocks, a short address is less than a
// whole one, and the part of the tree it wakes a coin with is one a node gives
const _: () = assert!(
    CHUNK > 0 && SHORT_ADDRESS_SIZE < SHIELDED_ADDRESS_SIZE && WAKE_LEVEL >= PART_LEVEL_LEAST && WAKE_LEVEL <= PART_LEVEL_MOST && WAKE_LEVEL < NoteTree::DEPTH
);
