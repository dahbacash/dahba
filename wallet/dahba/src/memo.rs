//! Notes on private payments: a few words from whoever pays for whoever is paid.
//!
//! In the code they are memos, as in Zcash, whose format this is (ZIP 302). "Note" already means
//! two other things here: a private piece of funds ([`crate::OwnedNote`]), and the line in the
//! open that the keeper of a token reads off a public payment (`token::note_payload`).
//!
//! Every output of a private payment carries 512 bytes that are sealed for its two sides: whoever
//! gets it reads them with the key that finds the payment, whoever made it with the wallet's
//! outgoing key. An output that says nothing carries as many, with the mark for "nothing" in
//! them. So a payment with a note is as long as one without and costs the same, and nobody else
//! can tell which of the two it is.
//!
//! A payment of coins has the words at the start, in UTF-8, and zeroes after them. One of a token
//! says there what the token is ([`Descriptor`]), and has the words right after that: a wallet
//! of before reads the descriptor and looks at nothing past it.
//!
//! What a wallet reads in a note is somebody else's text, and anybody may have written it. What
//! would change how the text around it reads (line ends, signs that turn the direction of
//! writing, signs nobody sees) is taken out, of what is sent as of what came ([`plain`]).
//!
//! # A wallet that was closed
//!
//! A wallet that reads the chain block by block gets its payments whole, and the notes with them.
//! One that was closed for a while passes over most of the chain, and is given of each payment of
//! coins only what says whose it is (`kaspa_consensus_core::wallet_skip`). The notes it lacks it
//! fetches after that ([`Wallet::memo_question`]). Were it to ask for the one payment that is its
//! own, the node would learn which one that is. So it asks for every payment of a part of the
//! chain, [`TOGETHER`] blocks with payments or more of them. And where there were fewer than that
//! since it was closed, for all of them, whether or not one is its own: what it asks then says
//! nothing.

use crate::{
    Error, Wallet,
    keys::Keys,
    state::{Payment, State},
    token::{DESCRIPTOR_LEN, DESCRIPTOR_MARK, Descriptor},
};
use dahba_shielded::{encoding::decode, orchard::keys::Scope};
use kaspa_consensus_core::{
    network::NetworkType,
    shielded::{PoolBundles, REWARD_ANCHOR_INTERVAL, payload_bundles},
    subnets::{SUBNETWORK_ID_SHIELDED, SubnetworkId},
    tx::TransactionId,
    wallet_chain::WalletChainBlock,
    wallet_skip,
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcChainBlockAcceptedTransactions, api::rpc::RpcApi};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// The most words a note holds, in bytes of UTF-8. The same for coins and for tokens, whose
/// descriptor leaves this much room and a little more.
pub const MEMO_LEN: usize = 280;

/// What an output of a private payment carries for its two sides
pub(crate) type Field = [u8; 512];

const _: () = assert!(DESCRIPTOR_MARK.len() + DESCRIPTOR_LEN + MEMO_LEN <= size_of::<Field>());

/// How an output says that it carries nothing (ZIP 302): no text begins with this byte
const NOTHING: u8 = 0xf6;

/// How many chain blocks with payments a wallet reads the notes of at least, where it reads the
/// note of one payment of its own in them
const TOGETHER: usize = 32;

/// The answer to a wallet that fetches notes ends this many blocks past the ones it asks for: the
/// node counts down from its newest block, which may be a few ahead of where its answers are from
const PAST_THE_END: u64 = 20;

/// How many notes the wallet keeps: the newest
const WORDS_KEPT: usize = 2_000;
/// How many parts of the chain whose notes it has yet to fetch: the newest. A phrase typed in
/// again with a long history has the notes of its newest payments and not of all.
const UNREAD_KEPT: usize = 50;

/// A chain block of the main network from before any wallet wrote a note, and its DAA score:
/// `ad5bc51c2a194fac7eb7f8def47d94d741488f1b479d106111a908404d7d99e9`, of December 14, 2026.
/// Nothing is fetched for a payment of before it.
const BEFORE_ANY_ON_MAINNET: (Hash, u64) = (
    Hash::from_bytes([
        0xad, 0x5b, 0xc5, 0x1c, 0x2a, 0x19, 0x4f, 0xac, 0x7e, 0xb7, 0xf8, 0xde, 0xf4, 0x7d, 0x94, 0xd7, 0x41, 0x48, 0x8f, 0x1b, 0x47,
        0x9d, 0x10, 0x61, 0x11, 0xa9, 0x08, 0x40, 0x4d, 0x7d, 0x99, 0xe9,
    ]),
    7_200_371,
);

/// A note to go with a private payment: never empty, and no longer than [`MEMO_LEN`]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memo(String);

impl Memo {
    /// The note that says these words. `None` where there are none.
    pub fn new(words: &str) -> Result<Option<Self>, Error> {
        let words = plain(words);
        match words.len() {
            0 => Ok(None),
            1..=MEMO_LEN => Ok(Some(Self(words))),
            _ => Err(Error::MemoTooLong),
        }
    }

    pub fn words(&self) -> &str {
        &self.0
    }
}

/// Words as they are sent and as they are shown: in one line, with one space between two, and
/// without the signs nobody sees. The two joiners stay, which letters of some scripts and many
/// emoji are put together with.
fn plain(text: &str) -> String {
    let unseen = |sign: char| {
        sign.is_control()
            || matches!(sign,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    };
    let mut plain = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        let before = plain.len();
        plain.extend(word.chars().filter(|sign| !unseen(*sign)));
        if plain.len() > before && before > 0 {
            plain.insert(before, ' ');
        }
    }
    plain
}

/// What an output of coins carries: the words, or the mark for none
pub(crate) fn of_coins(memo: Option<&Memo>) -> Field {
    let mut field = [0; 512];
    match memo {
        Some(Memo(words)) => field[..words.len()].copy_from_slice(words.as_bytes()),
        None => field[0] = NOTHING,
    }
    field
}

/// What an output of a token carries: what the token is, so that whoever receives it can show its
/// name and knows its rules without having seen its public side, and the words after that
pub(crate) fn of_token(descriptor: &Descriptor, memo: Option<&Memo>) -> Field {
    let mut field = [0; 512];
    let said = [&descriptor.to_marked_bytes()[..], memo.map_or("", Memo::words).as_bytes()].concat();
    field[..said.len()].copy_from_slice(&said);
    field
}

/// The words in what an output carries. `None` where it says nothing, or nothing that is text.
fn read(field: &Field) -> Option<String> {
    let said = match field.starts_with(&DESCRIPTOR_MARK) {
        true => &field[DESCRIPTOR_MARK.len() + DESCRIPTOR_LEN..],
        false => &field[..],
    };
    let length = said.iter().rposition(|byte| *byte != 0)?.saturating_add(1);
    let words = plain(std::str::from_utf8(&said[..length]).ok()?);
    (!words.is_empty()).then_some(words)
}

/// The note on a private payment this wallet got or made, read as either side of it. `bundles` are
/// the payment's whole: not as a node gives them in the short form, which leaves the notes out.
pub(crate) fn of_payment(bundles: &PoolBundles, keys: &Keys) -> Option<String> {
    // What comes back to the wallet as change is under other keys and says nothing
    let outgoing = keys.viewing_key.to_ovk(Scope::External);
    bundles.iter().find_map(|bundle| {
        let bundle = decode(&bundle.payload).ok()?;
        let got = bundle.decrypt_outputs_with_keys(std::slice::from_ref(&keys.receiving_key)).into_iter().find_map(|(.., field)| read(&field));
        let made = || bundle.recover_outputs_with_ovks(std::slice::from_ref(&outgoing)).into_iter().find_map(|(.., field)| read(&field));
        got.or_else(made)
    })
}

/// Whether a payment of coins may carry a note that this wallet can read. Not one that came to a
/// public address, not one that turned the wallet's own pieces into one, and not one out of its
/// private balance to a public address (`pays_public`: the transaction has a public output).
pub(crate) fn may_say(payment: &Payment, pays_public: bool) -> bool {
    let private = payment.public < 0 || payment.private > 0 || (payment.private < 0 && !pays_public);
    private && payment.public <= 0 && !payment.combining
}

/// The same for what a payment did to the wallet's holdings of a token, on their public side and
/// on their private one
pub(crate) fn token_may_say(public: i64, private: i64) -> bool {
    public <= 0 && (private != 0 || public < 0)
}

/// A part of the chain whose payments came to the wallet without their notes
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Unread {
    /// After this block
    after: Hash,
    /// up to the block of this blue score
    up_to: u64,
    /// The wallet's payments in it. There may be none (see the top of this file).
    payments: Vec<TransactionId>,
    /// Whether it may be a long one, of which is asked first where in it those payments are
    long: bool,
}

/// The notes on the wallet's private payments, as they are saved with what it knows of the chain
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Memos {
    /// Whether what the wallet knows was read with an eye to notes. It was not where it was saved
    /// by a wallet of before there were any: the payments that came since the first note could
    /// be are looked at once more ([`Wallet::look_for_memos`]).
    looked: bool,
    /// The words, by transaction, with the DAA score of the block that took it in
    words: HashMap<TransactionId, (u64, String)>,
    unread: Vec<Unread>,
}

impl Memos {
    /// What the note on a payment says
    pub fn of(&self, transaction: &TransactionId) -> Option<&str> {
        self.words.get(transaction).map(|(_, words)| words.as_str())
    }

    /// Whether the notes of some payments are yet to be fetched
    pub fn lacks_some(&self) -> bool {
        !self.unread.is_empty()
    }

    pub(crate) fn keep(&mut self, transaction: TransactionId, daa_score: u64, words: String) {
        self.words.insert(transaction, (daa_score, words));
        if self.words.len() > WORDS_KEPT.saturating_mul(2) {
            let mut newest: Vec<(u64, TransactionId)> = self.words.iter().map(|(id, (daa_score, _))| (*daa_score, *id)).collect();
            newest.sort_unstable_by(|one, other| other.cmp(one));
            for (_, transaction) in newest.into_iter().skip(WORDS_KEPT) {
                self.words.remove(&transaction);
            }
        }
    }

    fn owe(&mut self, unread: Unread) {
        self.unread.retain(|other| (other.after, other.up_to, other.long) != (unread.after, unread.up_to, unread.long));
        self.unread.push(unread);
        self.unread.sort_by_key(|unread| unread.up_to);
        let old = self.unread.len().saturating_sub(UNREAD_KEPT);
        self.unread.drain(..old);
    }

    /// Takes over what another wallet of the phrase knows, or what this one knew
    pub(crate) fn add(&mut self, other: Memos) {
        self.looked |= other.looked;
        for (transaction, (daa_score, words)) in other.words {
            self.keep(transaction, daa_score, words);
        }
        for unread in other.unread {
            self.owe(unread);
        }
    }

    /// The same for a wallet that reads the chain anew: what notes say stays true, and what is yet
    /// to be fetched it comes by again
    pub(crate) fn words_alone(self) -> Self {
        Self { looked: true, words: self.words, unread: Vec::new() }
    }
}

/// A chain block that holds payments, and which of those are the wallet's and may carry a note
struct Holds {
    hash: Hash,
    blue_score: u64,
    ours: Vec<TransactionId>,
}

/// The parts of a stretch of chain the wallet fetches the notes of: the stretch after the block
/// `after`, whose blocks with payments are `blocks`. Each is of [`TOGETHER`] of them or more, and
/// where one begins goes by their count alone.
fn parts(after: Hash, blocks: &[Holds]) -> Vec<Unread> {
    let count = (blocks.len() / TOGETHER).max(1);
    let few = blocks.len() < TOGETHER;
    (0..count)
        .filter_map(|part| {
            let from = part.saturating_mul(TOGETHER);
            // What is left over goes with the last
            let to = if part.saturating_add(1) == count { blocks.len() } else { from.saturating_add(TOGETHER) };
            let here = blocks.get(from..to)?;
            let payments: Vec<TransactionId> = here.iter().flat_map(|block| block.ours.iter().copied()).collect();
            let after = from.checked_sub(1).and_then(|before| blocks.get(before)).map_or(after, |before| before.hash);
            (few || !payments.is_empty()).then_some(Unread { after, up_to: here.last()?.blue_score, payments, long: false })
        })
        .collect()
}

/// What a wallet asks to fetch notes that it lacks
pub struct MemoQuestion(Unread);

/// What the node gave for it
pub struct MemoAnswer {
    /// What was asked
    of: Unread,
    /// The wallet's payments in what was read, whole
    payments: Vec<Fetched>,
    /// What is to be asked after it
    left: Vec<Unread>,
}

struct Fetched {
    transaction: TransactionId,
    daa_score: u64,
    subnetwork: SubnetworkId,
    payload: Vec<u8>,
}

impl State {
    /// Notes of the blocks of a stretch the wallet has passed over which hold payments of its own
    /// whose notes did not come with them, for it to fetch ([`Wallet::memo_question`]). `after` is the
    /// block the stretch begins after, `since` the DAA score no note is from before of.
    pub(crate) fn owe_memos<'a>(&mut self, after: Hash, since: u64, blocks: impl Iterator<Item = &'a RpcChainBlockAcceptedTransactions>) {
        let lacks = |payment: &&Payment| payment.daa_score > since && self.memos.of(&payment.transaction_id).is_none();
        let payments: HashMap<TransactionId, &Payment> = self.payments.iter().filter(lacks).map(|payment| (payment.transaction_id, payment)).collect();
        let (mut after, mut held) = (after, Vec::new());
        for block in blocks {
            let header = &block.chain_block_header;
            let (Some(hash), Some(blue_score), Some(daa_score)) = (header.hash, header.blue_score, header.daa_score) else { return };
            // Nothing of before there were notes is fetched: the stretch begins after it
            if daa_score <= since {
                after = hash;
                continue;
            }
            // A payment of a token comes whole in the short form too, and was read with its note
            let coins = block.accepted_transactions.iter().filter(|transaction| transaction.subnetwork_id == Some(SUBNETWORK_ID_SHIELDED));
            let ours = coins.filter_map(|transaction| {
                let id = transaction.verbose_data.as_ref()?.transaction_id?;
                payments.get(&id).filter(|payment| may_say(payment, !transaction.outputs.is_empty())).map(|_| id)
            });
            held.push(Holds { hash, blue_score, ours: ours.collect() });
        }
        let unread = parts(after, &held);
        for unread in unread {
            self.memos.owe(unread);
        }
    }
}

impl Wallet {
    /// A block of this network's chain from before any wallet wrote a note, and its DAA score: on
    /// any network but the main one the first block
    pub(crate) fn before_any_memo(&self) -> (Hash, u64) {
        match self.keys.network {
            NetworkType::Mainnet => BEFORE_ANY_ON_MAINNET,
            _ => (self.first_block(), 0),
        }
    }

    /// Has the notes fetched of the private payments that a wallet of before there were any read,
    /// where that is what this one goes on from: that one passed the words by. Done once for what a
    /// wallet has saved, before it reads on.
    pub(crate) fn look_for_memos(&mut self) {
        if std::mem::replace(&mut self.state.memos.looked, true) || self.state.cursor.is_none() {
            return;
        }
        let (after, since) = self.before_any_memo();
        // (What went to a public address is asked for as well: that it did is not in the history)
        let coins = self.state.payments.iter().filter(|payment| payment.daa_score > since && may_say(payment, false));
        let tokens = self.state.tokens.activity.iter().filter(|line| line.daa_score > since && token_may_say(line.public, line.private));
        let memos = &self.state.memos;
        let payments: HashSet<TransactionId> = coins
            .map(|payment| payment.transaction_id)
            .chain(tokens.map(|line| line.transaction_id))
            .filter(|transaction| memos.of(transaction).is_none())
            .collect();
        if !payments.is_empty() {
            let up_to = self.state.blue_score;
            self.state.memos.owe(Unread { after, up_to, payments: payments.into_iter().collect(), long: true });
        }
    }

    /// What the wallet asks next to fetch notes that did not come with their payments, the newest
    /// first. `None` where it lacks none.
    pub fn memo_question(&self) -> Option<MemoQuestion> {
        self.state.memos.unread.last().cloned().map(MemoQuestion)
    }

    /// Asks the node for the payments of that part of the chain. `None` where it gave nothing this
    /// time: to be asked again later, and not at once.
    pub async fn memo_ask(rpc: &impl RpcApi, question: &MemoQuestion) -> Option<MemoAnswer> {
        let MemoQuestion(unread) = question;
        let newest = rpc.get_sink_blue_score().await.ok()?;
        // Where an answer ends is said by how far under the newest block that is, and it ends two
        // anchor intervals under what was said
        let under = REWARD_ANCHOR_INTERVAL.saturating_mul(2).saturating_add(PAST_THE_END);
        let behind = Some(newest.saturating_sub(unread.up_to).saturating_sub(under));
        let answer = match unread.long {
            true => rpc.get_wallet_skip_short(unread.after, behind).await,
            false => rpc.get_wallet_skip(unread.after, behind).await,
        };
        let answer = answer.ok()?;
        // Its first block is not in the chain, or not in this node's: nobody can be asked
        if answer.removed {
            return Some(MemoAnswer { of: unread.clone(), payments: vec![], left: vec![] });
        }
        let (blocks, end): (Vec<WalletChainBlock>, _) = match unread.long {
            true => {
                let skip = wallet_skip::decode_short(&answer.skip)?;
                (skip.steps.into_iter().map(|step| step.block).collect(), skip.end)
            }
            false => {
                let skip = wallet_skip::decode(&answer.skip)?;
                (skip.steps.into_iter().map(|step| step.block).collect(), skip.end)
            }
        };
        // How far this answer goes. One that goes nowhere is of a node that is behind.
        let (last, reached) = match (end, blocks.last()) {
            (Some(end), _) => (end.hash, end.blue_score),
            (None, Some(block)) => (block.hash, block.blue_score),
            (None, None) => return None,
        };
        if last == unread.after {
            return None;
        }
        let mut lacks: HashSet<TransactionId> = unread.payments.iter().copied().collect();
        let (mut payments, mut held) = (Vec::new(), Vec::new());
        for mut block in blocks.into_iter().filter(|block| block.blue_score <= unread.up_to) {
            if !unread.long {
                wallet_skip::make_room_for_proofs(&mut block);
            }
            let WalletChainBlock { hash, blue_score, daa_score, transactions, .. } = block;
            let mut ours = Vec::new();
            for transaction in transactions {
                if !lacks.remove(&transaction.id) {
                    continue;
                }
                // Of a payment of coins the short form has no note: this is where it is
                if unread.long && transaction.subnetwork_id == SUBNETWORK_ID_SHIELDED {
                    ours.push(transaction.id);
                    continue;
                }
                let (subnetwork, payload) = (transaction.subnetwork_id, transaction.payload);
                payments.push(Fetched { transaction: transaction.id, daa_score, subnetwork, payload });
            }
            held.push(Holds { hash, blue_score, ours });
        }
        let mut left = match unread.long {
            true => parts(unread.after, &held),
            false => Vec::new(),
        };
        // What the node cut short is asked on from where it ended: a part to its end, whatever was
        // found in it, and a stretch for as long as a payment of it was not
        if reached < unread.up_to && (!unread.long || !lacks.is_empty()) {
            let payments = unread.payments.iter().copied().filter(|payment| lacks.contains(payment)).collect();
            left.push(Unread { after: last, payments, ..unread.clone() });
        }
        Some(MemoAnswer { of: unread.clone(), payments, left })
    }

    /// Reads the notes of the payments an answer brought. Returns whether there were any; nothing
    /// where the wallet no longer asks this.
    pub fn memo_apply(&mut self, answer: MemoAnswer) -> bool {
        let MemoAnswer { of, payments, left } = answer;
        let Some(asked) = self.state.memos.unread.iter().position(|unread| *unread == of) else { return false };
        self.state.memos.unread.remove(asked);
        for unread in left {
            self.state.memos.owe(unread);
        }
        let mut found = false;
        for Fetched { transaction, daa_score, subnetwork, payload } in payments {
            let words = payload_bundles(&subnetwork, &payload).ok().and_then(|bundles| of_payment(&bundles, &self.keys));
            if let Some(words) = words {
                self.state.memos.keep(transaction, daa_score, words);
                found = true;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Destination, Source, Utxo, lean, tokens::TokenActivity};
    use kaspa_consensus_core::{
        subnets::SUBNETWORK_ID_SHIELDED_POOLS,
        tx::{ScriptPublicKey, TransactionOutpoint},
        wallet_chain::{WalletChainOutput, WalletChainTransaction},
    };
    use kaspa_txscript::pay_to_address_script;

    const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";
    const OTHER: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art";
    const THIRD: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const COIN: u64 = 100_000_000;

    fn wallet(phrase: &str) -> Wallet {
        Wallet::new(phrase, NetworkType::Simnet, State::default()).unwrap()
    }

    fn words(text: &str) -> Option<String> {
        Memo::new(text).unwrap().map(|memo| memo.words().to_owned())
    }

    #[test]
    fn a_note_is_one_plain_line() {
        assert_eq!(words("  thanks\tfor\n\nthe   pizza  "), Some("thanks for the pizza".into()));
        // Signs that turn the direction of writing, or that nobody sees, are taken out
        assert_eq!(words("pay \u{202e}lanigiro\u{202c} me"), Some("pay lanigiro me".into()));
        assert_eq!(words("a \u{200b} b\u{feff}\u{2066}c\u{2069}"), Some("a bc".into()));
        assert_eq!(words("tag\u{e0041}\u{e0042}s \u{7}bell \u{85}next"), Some("tags bell next".into()));
        // The joiners stay: emoji and some scripts are made with them
        assert_eq!(words("👩\u{200d}💻 \u{928}\u{94d}\u{200c}\u{937}"), Some("👩\u{200d}💻 \u{928}\u{94d}\u{200c}\u{937}".into()));
        // No words are no note
        for nothing in ["", "   ", "\n\t", "\u{200b}\u{202e}"] {
            assert_eq!(words(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn a_note_holds_280_bytes() {
        assert_eq!(words(&"a".repeat(MEMO_LEN)).map(|words| words.len()), Some(MEMO_LEN));
        assert!(matches!(Memo::new(&"a".repeat(MEMO_LEN + 1)), Err(Error::MemoTooLong)));
        // Counted after it was made plain, and in bytes: an emoji is four of them
        assert!(Memo::new(&format!("  {}  ", "a ".repeat(MEMO_LEN / 2))).unwrap().is_some());
        assert!(Memo::new(&"😀".repeat(MEMO_LEN / 4)).unwrap().is_some());
        assert!(matches!(Memo::new(&"😀".repeat(MEMO_LEN / 4 + 1)), Err(Error::MemoTooLong)));
    }

    #[test]
    fn what_an_output_carries_reads_back() {
        let memo = Memo::new("for rent, december 🏠").unwrap();
        assert_eq!(read(&of_coins(memo.as_ref())), Some("for rent, december 🏠".into()));
        // An output that says nothing carries the mark for it, and so does one of before
        let nothing = of_coins(None);
        assert_eq!((nothing[0], read(&nothing)), (NOTHING, None));
        assert!(nothing[1..].iter().all(|byte| *byte == 0));
        // Of a token: what the token is, and the words after it, which a wallet of before passes by
        let descriptor = crate::token::tests::descriptor();
        let field = of_token(&descriptor, memo.as_ref());
        assert_eq!(Descriptor::from_marked_bytes(&field), Some(descriptor.clone()));
        assert_eq!(read(&field), Some("for rent, december 🏠".into()));
        let longest = Memo::new(&"z".repeat(MEMO_LEN)).unwrap();
        assert_eq!(read(&of_token(&descriptor, longest.as_ref())).map(|words| words.len()), Some(MEMO_LEN));
        assert_eq!(read(&of_token(&descriptor, None)), None);
        // What a wallet of before wrote for a token is what it writes for one without words
        let mut before = [0; 512];
        before[..DESCRIPTOR_MARK.len() + DESCRIPTOR_LEN].copy_from_slice(&descriptor.to_marked_bytes());
        assert_eq!(before, of_token(&descriptor, None));
        // Words somebody else wrote are made plain as they are read; bytes that are no text are none
        let mut field = [0; 512];
        field[..13].copy_from_slice(b"one\ntwo\x1b[2Jx ");
        assert_eq!(read(&field), Some("one two[2Jx".into()));
        assert_eq!(read(&[0xff; 512]), None);
        assert_eq!(read(&[0; 512]), None);
    }

    #[test]
    fn a_note_goes_to_a_private_address_only() {
        let other = wallet(OTHER);
        let public = Destination::Public(other.public_address());
        assert!(matches!(public.clone().saying("hello"), Err(Error::MemoInPublic)));
        // No words change nothing, whatever the address
        assert!(matches!(public.saying("  "), Ok(Destination::Public(_))));
        let private = Destination::Private(other.keys.private_address().into());
        assert_eq!(private.clone().saying("").unwrap().memo(), None);
        assert_eq!(private.clone().saying(" hello ").unwrap().memo().map(Memo::words), Some("hello"));
        assert!(matches!(private.saying(&"a".repeat(300)), Err(Error::MemoTooLong)));
    }

    /// The note of a payment, as it is built and proven, is read by the wallet that is paid and by
    /// the one that paid, and by no other. A payment with a note is not the one without it.
    #[test]
    fn both_sides_of_a_payment_read_its_note_and_nobody_else() {
        let (mut payer, paid, third) = (wallet(PHRASE), wallet(OTHER), wallet(THIRD));
        let script_public_key = pay_to_address_script(&payer.public_address());
        let path = payer.scripts[&script_public_key];
        let utxo = Utxo { amount: 10 * COIN, script_public_key, daa_score: 0, is_coinbase: false, path };
        payer.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(1), 0), utxo);

        let to = Destination::Private(paid.keys.private_address().into());
        let plain = payer.plan(Source::Public, to.clone(), COIN, 1.0).unwrap();
        let plan = payer.plan(Source::Public, to.saying("for the pizza\non friday").unwrap(), COIN, 1.0).unwrap();
        assert!(!plain.same_as(&plan) && plan.same_as(&plan.clone()));
        // A note costs nothing
        assert_eq!(plain.fee, plan.fee);

        let transaction = payer.build(&plan).unwrap();
        let bundles = payload_bundles(&transaction.subnetwork_id, &transaction.payload).unwrap();
        assert_eq!(of_payment(&bundles, &paid.keys).as_deref(), Some("for the pizza on friday"));
        assert_eq!(of_payment(&bundles, &payer.keys).as_deref(), Some("for the pizza on friday"));
        assert_eq!(of_payment(&bundles, &third.keys), None);
        let without = payer.build(&plain).unwrap();
        let bundles = payload_bundles(&without.subnetwork_id, &without.payload).unwrap();
        assert_eq!((of_payment(&bundles, &paid.keys), of_payment(&bundles, &payer.keys)), (None, None));
    }

    fn payment(word: u64, daa_score: u64, public: i64, private: i64) -> Payment {
        Payment { transaction_id: Hash::from_u64_word(word), time: 0, daa_score, public, private, combining: false }
    }

    #[test]
    fn which_payments_may_have_a_note() {
        // Private ones, either way, and into a private address out of the public balance
        assert!(may_say(&payment(1, 1, 0, 5), false));
        assert!(may_say(&payment(1, 1, 0, -5), false));
        assert!(may_say(&payment(1, 1, -5, 0), true));
        // Not what came to a public address, nor what went to one out of the private balance
        assert!(!may_say(&payment(1, 1, 5, 0), false));
        assert!(!may_say(&payment(1, 1, 0, -5), true));
        assert!(!may_say(&payment(1, 1, 5, -6), true));
        // Nor the wallet's pieces turned into one
        assert!(!may_say(&Payment { combining: true, ..payment(1, 1, 0, -1) }, false));
        // A token: in the private side or out of it, and out of the public side into another wallet's private one
        assert!(token_may_say(0, 5) && token_may_say(0, -5) && token_may_say(-5, 0));
        assert!(!token_may_say(5, 0) && !token_may_say(5, -5));
    }

    fn holds(count: u64, ours: &[u64]) -> Vec<Holds> {
        (0..count)
            .map(|number| Holds {
                hash: Hash::from_u64_word(number + 1_000),
                blue_score: number * 10,
                ours: ours.iter().filter(|our| **our == number).map(|our| Hash::from_u64_word(*our)).collect(),
            })
            .collect()
    }

    /// The parts of a stretch the notes of which are fetched: where one begins goes by how many
    /// blocks with payments there are, and not by where the wallet's own are
    #[test]
    fn notes_are_fetched_with_those_of_31_blocks_more() {
        let after = Hash::from_u64_word(1);
        let part = |after: Hash, up_to: u64, ours: &[u64]| Unread {
            after,
            up_to: up_to * 10,
            payments: ours.iter().map(|our| Hash::from_u64_word(*our)).collect(),
            long: false,
        };
        assert_eq!(parts(after, &holds(0, &[])), vec![]);
        // Fewer than 32: all of them are fetched, whether or not one is the wallet's
        assert_eq!(parts(after, &holds(5, &[])), vec![part(after, 4, &[])]);
        assert_eq!(parts(after, &holds(5, &[2])), vec![part(after, 4, &[2])]);
        assert_eq!(parts(after, &holds(31, &[30])), vec![part(after, 30, &[30])]);
        // From 32 on only the parts that hold one of the wallet's
        assert_eq!(parts(after, &holds(32, &[])), vec![]);
        assert_eq!(parts(after, &holds(32, &[0])), vec![part(after, 31, &[0])]);
        // What is left over goes with the last
        assert_eq!(parts(after, &holds(33, &[32])), vec![part(after, 32, &[32])]);
        assert_eq!(parts(after, &holds(63, &[3])), vec![part(after, 62, &[3])]);
        let block = |number: u64| Hash::from_u64_word(number + 1_000);
        assert_eq!(parts(after, &holds(64, &[40])), vec![part(block(31), 63, &[40])]);
        assert_eq!(parts(after, &holds(64, &[31, 32])), vec![part(after, 31, &[31]), part(block(31), 63, &[32])]);
        assert_eq!(parts(after, &holds(100, &[5, 99])), vec![part(after, 31, &[5]), part(block(63), 99, &[99])]);
    }

    #[test]
    fn a_wallet_keeps_the_newest_notes() {
        let mut memos = Memos::default();
        for number in 0..=(WORDS_KEPT * 2) as u64 {
            memos.keep(Hash::from_u64_word(number), number, format!("{number}"));
        }
        assert_eq!(memos.words.len(), WORDS_KEPT);
        assert_eq!(memos.of(&Hash::from_u64_word((WORDS_KEPT * 2) as u64)), Some(format!("{}", WORDS_KEPT * 2).as_str()));
        assert_eq!(memos.of(&Hash::from_u64_word(WORDS_KEPT as u64)), None);
        // And what it has yet to fetch of the newest stretches, each once
        let stretch = |up_to: u64| Unread { after: Hash::from_u64_word(up_to), up_to, payments: vec![], long: false };
        for up_to in (0..UNREAD_KEPT as u64 + 10).rev() {
            memos.owe(stretch(up_to));
        }
        memos.owe(Unread { payments: vec![Hash::from_u64_word(7)], ..stretch(UNREAD_KEPT as u64 + 9) });
        assert_eq!(memos.unread.len(), UNREAD_KEPT);
        assert_eq!(memos.unread.first().map(|unread| unread.up_to), Some(10));
        assert_eq!(memos.unread.last().map(|unread| unread.payments.len()), Some(1));
        // Another wallet's are taken over
        let mut other = Memos { looked: true, ..Memos::default() };
        other.keep(Hash::from_u64_word(1), 1, "one".into());
        let unread = memos.unread.len();
        memos.add(other);
        assert!(memos.looked && memos.lacks_some() && memos.unread.len() == unread);
        assert_eq!(memos.of(&Hash::from_u64_word(1)), Some("one"));
        // A wallet that reads anew keeps the words and comes by the rest again
        let anew = memos.words_alone();
        assert!(anew.looked && !anew.lacks_some() && anew.of(&Hash::from_u64_word(1)) == Some("one"));
    }

    #[test]
    fn a_state_saved_before_notes_opens_and_looks_for_them() {
        let mut state = State { cursor: Some(Hash::from_u64_word(9)), blue_score: 500, ..State::default() };
        state.tokens.followed = true;
        state.payments.push(payment(1, 10, 0, 5));
        state.payments.push(payment(2, 20, 5, 0));
        state.tokens.activity.push(TokenActivity {
            transaction_id: Hash::from_u64_word(3),
            time: 0,
            daa_score: 30,
            token: Hash::from_u64_word(4),
            public: 0,
            private: -5,
            launch: false,
        });
        let saved = bincode::serialize(&state).unwrap();
        // A wallet of before saved all but the notes, which are last
        let before: State = bincode::deserialize(&saved[..saved.len() - 17]).unwrap();
        assert!(!before.memos.looked && before.payments.len() == 2);
        let mut opened = Wallet::new(PHRASE, NetworkType::Simnet, before).unwrap();
        opened.look_for_memos();
        let question = opened.memo_question().map(|MemoQuestion(unread)| unread).unwrap();
        assert_eq!((question.after, question.up_to, question.long), (opened.first_block(), 500, true));
        let mut payments = question.payments.clone();
        payments.sort();
        let mut expected = vec![Hash::from_u64_word(1), Hash::from_u64_word(3)];
        expected.sort();
        assert_eq!(payments, expected);
        // Once
        opened.state.memos.unread.clear();
        opened.look_for_memos();
        assert!(opened.memo_question().is_none());
        // Saved now, the notes stay
        opened.state.memos.keep(Hash::from_u64_word(1), 10, "hi".into());
        let again: State = bincode::deserialize(&bincode::serialize(&opened.state).unwrap()).unwrap();
        assert!(again.memos.looked && again.memos.of(&Hash::from_u64_word(1)) == Some("hi"));
        // A wallet that has read nothing has nothing to look for
        let mut new = wallet(PHRASE);
        new.look_for_memos();
        assert!(new.state.memos.looked && new.memo_question().is_none());
    }

    #[test]
    fn the_first_block_notes_are_fetched_from_on_mainnet() {
        assert_eq!(BEFORE_ANY_ON_MAINNET.0.to_string(), "ad5bc51c2a194fac7eb7f8def47d94d741488f1b479d106111a908404d7d99e9");
    }

    fn block(number: u64, daa_score: u64, transactions: Vec<WalletChainTransaction>) -> RpcChainBlockAcceptedTransactions {
        let block = WalletChainBlock { hash: Hash::from_u64_word(number + 1_000), blue_score: number * 10, daa_score, timestamp: 0, transactions };
        lean::block(block, &mut HashMap::new())
    }

    fn transaction(word: u64, subnetwork_id: SubnetworkId, pays_public: bool) -> WalletChainTransaction {
        let output = WalletChainOutput { value: 1, script_public_key: ScriptPublicKey::from_vec(0, vec![1]), covenant: None, leaf: None };
        WalletChainTransaction {
            id: Hash::from_u64_word(word),
            subnetwork_id,
            inputs: vec![],
            outputs: if pays_public { vec![output] } else { vec![] },
            payload: vec![],
        }
    }

    /// What a wallet passed over: the blocks of before the first note are not fetched, nor
    /// payments whose notes it has or that cannot have one
    #[test]
    fn a_wallet_that_passed_over_owes_the_notes_of_its_payments() {
        let mut state = State::default();
        for (word, public, private) in [(10, 0, 5), (11, 0, -5), (12, 0, 7), (13, 0, 8), (2, 0, 9)] {
            state.payments.push(payment(word, word * 100, public, private));
        }
        state.memos.keep(Hash::from_u64_word(12), 1_200, "known".into());
        let blocks: Vec<RpcChainBlockAcceptedTransactions> = (0..40)
            .map(|number| match number {
                2 => block(number, 200, vec![transaction(2, SUBNETWORK_ID_SHIELDED, false)]),
                10 | 12 => block(number, number * 100, vec![transaction(number, SUBNETWORK_ID_SHIELDED, false)]),
                // To a public address, and a payment of a token, whose note came with it
                11 => block(number, number * 100, vec![transaction(number, SUBNETWORK_ID_SHIELDED, true)]),
                13 => block(number, number * 100, vec![transaction(number, SUBNETWORK_ID_SHIELDED_POOLS, false)]),
                _ => block(number, number * 100, vec![transaction(number + 500, SUBNETWORK_ID_SHIELDED, false)]),
            })
            .collect();
        // Nothing of before DAA score 450 is fetched: the stretch begins after block 4
        state.owe_memos(Hash::from_u64_word(1), 450, blocks.iter());
        let MemoQuestion(unread) = Wallet::new(PHRASE, NetworkType::Simnet, state.clone())
            .map(|mut wallet| {
                wallet.state.memos.0 = state.memos.0.clone();
                wallet.memo_question()
            })
            .unwrap()
            .unwrap();
        assert_eq!(unread, Unread { after: Hash::from_u64_word(1_004), up_to: 390, payments: vec![Hash::from_u64_word(10)], long: false });
        assert_eq!(state.memos.unread.len(), 1);
    }
}
