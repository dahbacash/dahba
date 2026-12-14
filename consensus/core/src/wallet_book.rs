//! The book of block rewards: what a wallet needs of the chain to find the rewards that are its
//! own without reading every block.
//!
//! A reward is public to the last bit: the address in the block, the amount by the schedule, and
//! the rest of its note made from the coinbase transaction that pays it
//! ([`crate::shielded::reward_note_seeds`]). So whether a reward is a wallet's is a question
//! about its address alone, and an address that was named in a thousand blocks is one question.
//! A wallet that reads block by block asks it of every reward, takes every leaf, and makes every
//! inner node of the tree: for a phrase typed into a browser that is hours once the chain holds
//! millions of rewards, of which the chain's payments are seconds.
//!
//! A node that keeps the tree for wallets (`wallet_skip`) keeps the rewards beside it, by chain
//! block, and hands them out in three parts:
//!
//! - **The addresses** of a stretch of chain, each once, by chunk of [`CHUNK`] chain blocks
//!   ([`BookQuestion::Addresses`]). As much of an address as tells a wallet that it may be its
//!   own ([`ShortAddress`]). A wallet holds each against its key, on all cores. Every wallet
//!   asks for the same chunks: the question says nothing of the wallet. Upwards, or downwards
//!   from the newest, which is how a wallet that has the whole chain to go through finds what
//!   it mined last first.
//! - **The lines** of a chunk ([`BookQuestion::Lines`]), for the addresses numbered so in the
//!   chunk's list: each of those addresses whole, and for every reward that names one the
//!   coinbase transaction, the output, the amount, and where its leaf is in the tree. A wallet
//!   asks by [`BUCKET`]s of addresses, for the ones that hold an address of its own, and from a
//!   line makes the reward's note itself. A chunk whose lines are few carries them with its
//!   addresses, and nothing is asked.
//! - **The tree** around a reward ([`BookQuestion::Nodes`]): every node of the part of the tree
//!   the reward's leaf is in (the 2^level leaves under one node), and the node beside that
//!   part's path at each level above. With them the wallet has the path that proves the
//!   reward's spend.
//!
//! What a node learns from the second and third question is that one of a few hundred
//! addresses of a chunk, and one of a few hundred leaves of the tree, is the wallet's. It never
//! learns which.
//!
//! A node that gave a wrong line leaves the wallet with a coin it cannot spend, or without one
//! it has: the wallet finds it when it reads the chain itself. A wrong node of the tree is a
//! path that proves nothing. Neither can make a wallet lose funds.

use crate::{shielded::SHIELDED_ADDRESS_SIZE, wallet_skip::TreeNode};
use borsh::{BorshDeserialize, BorshSerialize};
use kaspa_hashes::Hash;

/// How many chain blocks a chunk of the book holds: the blocks numbered `chunk * CHUNK` up to
/// the one before `(chunk + 1) * CHUNK`, counted from the chain's first block (number zero)
pub const CHUNK: u64 = 16_384;

/// A wallet asks for the lines of this many addresses at a time, by their numbers in the
/// chunk's list: the first [`BUCKET`], the second, and so on
pub const BUCKET: u32 = 256;

/// The parts of the tree a node gives whole ([`BookQuestion::Nodes`]) are the leaves under one
/// node of a level from this
pub const PART_LEVEL_LEAST: u8 = 6;
/// to this
pub const PART_LEVEL_MOST: u8 = 14;

/// The addresses of an answer end with the chunk that takes them past this many bytes
pub const BYTES_AN_ANSWER: usize = 1024 * 1024;

/// The lines of a chunk go with its addresses where they are at most this many bytes
pub const LINES_WITH_ADDRESSES: usize = 4 * 1024;

/// How much of a shielded address tells a wallet that it may be its own: the diversifier (11
/// bytes), from which the wallet's key makes the one address it has with it, and the first two
/// bytes of the rest, to hold that address against. One address in 65,536 of another wallet
/// passes: what a wallet takes for its own here it holds against the whole address, which
/// comes with the lines ([`BookLines::addresses`]). No number of bytes short of all would
/// keep somebody from making an address that passes for another wallet's and mining to it.
pub const SHORT_ADDRESS_SIZE: usize = 13;
pub type ShortAddress = [u8; SHORT_ADDRESS_SIZE];

/// The short form of a reward's address, as its script has it
pub fn short_address(address: &[u8; SHIELDED_ADDRESS_SIZE]) -> ShortAddress {
    address[..SHORT_ADDRESS_SIZE].try_into().expect("an address is longer")
}

/// The chunk a chain block of this number is in
pub fn chunk_of(number: u64) -> u64 {
    number / CHUNK
}

/// The part of the tree a leaf at this position is in, where a part is the leaves under one
/// node of `level`
pub fn part_of(position: u64, level: u8) -> u64 {
    position >> level
}

/// What a wallet asks of the book. Every question names `high`, a chain block the wallet has
/// read: the answer is of the chain up to it and no further.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum BookQuestion {
    /// The addresses of the chunks after the chain block `low`, from chunk `from` on: upwards
    /// (from the chunk of the block after `low` where none is named), or `down` to it (from
    /// the chunk of `high`)
    Addresses { low: Hash, high: Hash, from: Option<u64>, down: bool },
    /// The lines of a chunk that name the addresses numbered from `from` up to before `to` in
    /// the chunk's list, with those addresses
    Lines { high: Hash, chunk: u64, from: u32, to: u32 },
    /// All the lines of the chunk whose blocks added the leaf at `position`, with its addresses
    LinesAt { high: Hash, position: u64 },
    /// The nodes of these parts of the tree, as the tree is after `high`: a part is the leaves
    /// under one node of `level`. As many of them, from the first, as an answer holds.
    Nodes { high: Hash, level: u8, parts: Vec<u64> },
}

/// The addresses of one chunk
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ChunkAddresses {
    pub chunk: u64,
    /// Each address its blocks name in a reward, once, in the order they first do, in the short
    /// form: [`SHORT_ADDRESS_SIZE`] bytes each
    pub addresses: Vec<u8>,
    /// The chunk's lines ([`BookLines::encode`]) where they are few, else empty
    pub lines: Vec<u8>,
}

impl ChunkAddresses {
    pub fn addresses(&self) -> impl ExactSizeIterator<Item = &ShortAddress> {
        self.addresses.chunks_exact(SHORT_ADDRESS_SIZE).map(|address| address.try_into().expect("as many bytes"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BookAddresses {
    /// The numbers of the chain blocks the question named
    pub low_number: u64,
    pub high_number: u64,
    /// One after the other
    pub chunks: Vec<ChunkAddresses>,
    /// Where there is more of the stretch: the chunk to ask from next
    pub next: Option<u64>,
    /// How many addresses the chunks from `next` on have, the way the question goes: what a
    /// wallet shows its progress by. `None` while the node has not counted them all, which
    /// it does a little with every question.
    pub left: Option<u64>,
}

/// A reward as the book has it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BookReward {
    /// Which output of the coinbase transaction pays it
    pub output: u32,
    /// Which of the leaves its chain block adds to the tree is its own
    pub leaf: u32,
    /// Its address, by its number in the chunk's list
    pub address: u32,
    pub value: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookCoinbase {
    pub id: Hash,
    pub rewards: Vec<BookReward>,
}

/// A chain block that pays rewards
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookBlock {
    pub number: u64,
    /// The block holds something besides rewards: a wallet that passes over is given it whole
    /// (`wallet_skip`), and finds the rewards in it there
    pub holds: bool,
    /// How many leaves the tree has before the block
    pub size_before: u64,
    pub timestamp: u64,
    pub daa_score: u64,
    pub coinbases: Vec<BookCoinbase>,
}

/// The lines of a chunk
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BookLines {
    pub chunk: u64,
    /// The number of the chain block the question named: the lines are of the blocks up to it
    pub high_number: u64,
    /// The number in the chunk's list of the first address given
    pub first: u32,
    /// The addresses the lines name, whole, [`SHIELDED_ADDRESS_SIZE`] bytes each: the ones
    /// numbered from `first` on in the chunk's list, as many as were asked for
    pub addresses: Vec<u8>,
    /// In chain order: the blocks that pay one of those addresses, with the rewards that do
    pub blocks: Vec<BookBlock>,
}

fn put(bytes: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

/// A number that may go down from the one before: its sign goes last
fn put_signed(bytes: &mut Vec<u8>, value: i64) {
    put(bytes, ((value << 1) ^ (value >> 63)) as u64);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn number(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            value |= u64::from(byte & 0x7f).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn signed(&mut self) -> Option<i64> {
        let value = self.number()?;
        Some((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    fn small(&mut self) -> Option<u32> {
        u32::try_from(self.number()?).ok()
    }

    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(bytes)
    }
}

impl BookLines {
    /// The whole address with this number in the chunk's list, if the lines came with it
    pub fn address(&self, number: u32) -> Option<&[u8; SHIELDED_ADDRESS_SIZE]> {
        let at = usize::try_from(number.checked_sub(self.first)?).ok()?.checked_mul(SHIELDED_ADDRESS_SIZE)?;
        self.addresses.get(at..at.checked_add(SHIELDED_ADDRESS_SIZE)?)?.try_into().ok()
    }

    /// The lines as a node sends them: numbers in as few bytes as they take, each block's by
    /// how far it is from the block before, and an amount by its number in a list of the
    /// chunk's amounts, which are few. Forty bytes a block and four a reward, where the block
    /// read whole is some two hundred.
    pub fn encode(&self) -> Vec<u8> {
        let mut values: Vec<u64> = Vec::new();
        let mut value_at = std::collections::HashMap::new();
        for reward in self.blocks.iter().flat_map(|block| &block.coinbases).flat_map(|coinbase| &coinbase.rewards) {
            value_at.entry(reward.value).or_insert_with(|| {
                values.push(reward.value);
                values.len() as u64 - 1
            });
        }
        let mut bytes = Vec::with_capacity(self.addresses.len() + self.blocks.len() * 48);
        put(&mut bytes, self.chunk);
        put(&mut bytes, self.high_number);
        put(&mut bytes, self.first.into());
        put(&mut bytes, (self.addresses.len() / SHIELDED_ADDRESS_SIZE) as u64);
        bytes.extend_from_slice(&self.addresses[..self.addresses.len() / SHIELDED_ADDRESS_SIZE * SHIELDED_ADDRESS_SIZE]);
        put(&mut bytes, values.len() as u64);
        values.iter().for_each(|value| put(&mut bytes, *value));
        put(&mut bytes, self.blocks.len() as u64);
        let (mut number, mut size, mut timestamp, mut daa_score) = (self.chunk.saturating_mul(CHUNK), 0u64, 0u64, 0u64);
        for block in &self.blocks {
            put(&mut bytes, block.number.wrapping_sub(number));
            bytes.push(block.holds as u8);
            put_signed(&mut bytes, block.size_before.wrapping_sub(size) as i64);
            put_signed(&mut bytes, block.timestamp.wrapping_sub(timestamp) as i64);
            put_signed(&mut bytes, block.daa_score.wrapping_sub(daa_score) as i64);
            (number, size, timestamp, daa_score) = (block.number, block.size_before, block.timestamp, block.daa_score);
            put(&mut bytes, block.coinbases.len() as u64);
            for coinbase in &block.coinbases {
                bytes.extend_from_slice(&coinbase.id.as_bytes());
                put(&mut bytes, coinbase.rewards.len() as u64);
                for reward in &coinbase.rewards {
                    put(&mut bytes, reward.output.into());
                    put(&mut bytes, reward.leaf.into());
                    put(&mut bytes, reward.address.into());
                    put(&mut bytes, value_at[&reward.value]);
                }
            }
        }
        bytes
    }

    /// What [`Self::encode`] wrote. `None` for bytes that are something else.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut read = Reader(bytes);
        let (chunk, high_number) = (read.number()?, read.number()?);
        let first = read.small()?;
        let addresses = usize::try_from(read.number()?).ok()?.checked_mul(SHIELDED_ADDRESS_SIZE)?;
        let addresses = read.bytes(addresses)?.to_vec();
        // No count is believed further than the bytes that are there
        let count = |read: &Reader, count: u64, at_least: usize| {
            usize::try_from(count).ok().filter(|count| count.checked_mul(at_least).is_some_and(|bytes| bytes <= read.0.len()))
        };
        let values = read.number()?;
        let values = count(&read, values, 1)?;
        let values: Vec<u64> = (0..values).map(|_| read.number()).collect::<Option<_>>()?;
        let blocks = read.number()?;
        let blocks = count(&read, blocks, 6)?;
        let (mut number, mut size, mut timestamp, mut daa_score) = (chunk.checked_mul(CHUNK)?, 0u64, 0u64, 0u64);
        let mut read_blocks = Vec::with_capacity(blocks);
        for _ in 0..blocks {
            number = number.checked_add(read.number()?)?;
            let holds = match read.bytes(1)?[0] {
                0 => false,
                1 => true,
                _ => return None,
            };
            size = size.wrapping_add(read.signed()? as u64);
            timestamp = timestamp.wrapping_add(read.signed()? as u64);
            daa_score = daa_score.wrapping_add(read.signed()? as u64);
            let coinbases = read.number()?;
            let coinbases = count(&read, coinbases, 33)?;
            let mut read_coinbases = Vec::with_capacity(coinbases);
            for _ in 0..coinbases {
                let id = Hash::from_slice(read.bytes(32)?);
                let rewards = read.number()?;
                let rewards = count(&read, rewards, 4)?;
                let rewards = (0..rewards)
                    .map(|_| {
                        let (output, leaf, address) = (read.small()?, read.small()?, read.small()?);
                        let value = *values.get(usize::try_from(read.number()?).ok()?)?;
                        Some(BookReward { output, leaf, address, value })
                    })
                    .collect::<Option<_>>()?;
                read_coinbases.push(BookCoinbase { id, rewards });
            }
            read_blocks.push(BookBlock { number, holds, size_before: size, timestamp, daa_score, coinbases: read_coinbases });
        }
        read.0.is_empty().then_some(Self { chunk, high_number, first, addresses, blocks: read_blocks })
    }

}

/// The nodes of a part of the tree (the leaves under the node numbered `part` of `level`), and
/// beside its path
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BookNodes {
    pub level: u8,
    pub part: u64,
    /// How many leaves the tree has after the chain block the question named
    pub size: u64,
    /// By level, from the leaves up to the one under the part's own node: the nodes of the
    /// part at that level that are whole in a tree of that size, the first of them at
    /// `part << (self.level - level)`, 32 bytes each
    pub within: Vec<Vec<u8>>,
    /// From the part's level up: the node beside the path, where it is whole in that tree
    pub beside: Vec<Option<TreeNode>>,
}

impl BookNodes {
    /// The node at `level` and `index` of its level, if the answer has it
    pub fn node(&self, level: u8, index: u64) -> Option<TreeNode> {
        if level >= self.level {
            let on_path = self.part >> (level - self.level);
            if index != on_path ^ 1 {
                return None;
            }
            return *self.beside.get(usize::from(level - self.level))?;
        }
        let first = self.part << (self.level - level);
        let at = usize::try_from(index.checked_sub(first)?).ok()?.checked_mul(32)?;
        self.within.get(usize::from(level))?.get(at..at.checked_add(32)?)?.try_into().ok()
    }
}

/// What the node answers
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum BookAnswer {
    /// A chain block the question named is not on the node's chain
    Gone,
    Addresses(BookAddresses),
    /// As [`BookLines::encode`] writes them
    Lines(Vec<u8>),
    /// Of the parts asked for, from the first: as many as an answer holds, one at least
    Nodes(Vec<BookNodes>),
}

pub fn encode_question(question: &BookQuestion) -> Vec<u8> {
    borsh::to_vec(question).expect("writing into memory does not fail")
}

pub fn decode_question(bytes: &[u8]) -> Option<BookQuestion> {
    borsh::from_slice(bytes).ok()
}

pub fn encode_answer(answer: &BookAnswer) -> Vec<u8> {
    borsh::to_vec(answer).expect("writing into memory does not fail")
}

pub fn decode_answer(bytes: &[u8]) -> Option<BookAnswer> {
    borsh::from_slice(bytes).ok()
}

/// The rewards of one chain block, as a node keeps them beside the tree: the coinbase
/// transactions it accepted that pay any, and for each reward the output, which of the block's
/// leaves is its own, the amount and the address
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct KeptRewards {
    pub timestamp: u64,
    pub daa_score: u64,
    pub coinbases: Vec<(Hash, Vec<KeptReward>)>,
}

impl KeptRewards {
    pub fn encode(&self) -> Vec<u8> {
        borsh::to_vec(self).expect("writing into memory does not fail")
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        borsh::from_slice(bytes).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct KeptReward {
    pub output: u32,
    pub leaf: u32,
    pub value: u64,
    pub address: [u8; SHIELDED_ADDRESS_SIZE],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines() -> BookLines {
        let reward = |output, leaf, address, value| BookReward { output, leaf, address, value };
        BookLines {
            chunk: 3,
            high_number: 3 * CHUNK + 900,
            first: 0,
            addresses: (0..3 * SHIELDED_ADDRESS_SIZE as u8).collect(),
            blocks: vec![
                BookBlock {
                    number: 3 * CHUNK,
                    holds: false,
                    size_before: 1_000_000,
                    timestamp: 1_796_900_000_000,
                    daa_score: 5_000_000,
                    coinbases: vec![BookCoinbase {
                        id: Hash::from_u64_word(1),
                        rewards: vec![reward(0, 0, 0, 5_000_000_000), reward(1, 1, 1, 5_000_000_000)],
                    }],
                },
                // A block whose time is before the last one's, with two coinbase transactions,
                // one of them paying nothing, and leaves of payments between its rewards
                BookBlock {
                    number: 3 * CHUNK + 7,
                    holds: true,
                    size_before: 1_000_009,
                    timestamp: 1_796_899_999_000,
                    daa_score: 5_000_012,
                    coinbases: vec![
                        BookCoinbase { id: Hash::from_u64_word(2), rewards: vec![reward(3, 4, 2, 1), reward(9, 300, 0, u64::MAX)] },
                        BookCoinbase { id: Hash::from_u64_word(3), rewards: vec![] },
                    ],
                },
            ],
        }
    }

    #[test]
    fn lines_read_back() {
        let lines = lines();
        let bytes = lines.encode();
        assert_eq!(BookLines::decode(&bytes), Some(lines.clone()));
        // The first block: a number each, the transaction, and four bytes a reward
        assert!(bytes.len() < 3 * SHIELDED_ADDRESS_SIZE + 2 * 32 + 32 + 110, "{} bytes", bytes.len());
        assert_eq!(lines.address(2).map(|address| address[0]), Some(2 * SHIELDED_ADDRESS_SIZE as u8));
        assert_eq!(lines.address(3), None);
        let later = BookLines { first: 256, ..lines.clone() };
        assert_eq!(BookLines::decode(&later.encode()), Some(later.clone()));
        assert_eq!((later.address(255), later.address(256).map(|address| address[0])), (None, Some(0)));
        let empty = BookLines { chunk: 9, high_number: 1, ..Default::default() };
        assert_eq!(BookLines::decode(&empty.encode()), Some(empty));
        // Cut short, or with something after: not lines
        assert_eq!(BookLines::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(BookLines::decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(BookLines::decode(&[]), None);
        // A count of more than the bytes hold is not believed, whatever it says
        assert_eq!(BookLines::decode(&[0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x0f]), None);
    }

    #[test]
    fn a_question_and_an_answer_read_back() {
        let (low, high) = (Hash::from_u64_word(1), Hash::from_u64_word(2));
        for question in [
            BookQuestion::Addresses { low, high, from: None, down: false },
            BookQuestion::Addresses { low, high, from: Some(7), down: true },
            BookQuestion::Lines { high, chunk: 4, from: 256, to: 512 },
            BookQuestion::LinesAt { high, position: 123_456 },
            BookQuestion::Nodes { high, level: 8, parts: vec![9, 11] },
        ] {
            assert_eq!(decode_question(&encode_question(&question)), Some(question));
        }
        let addresses = BookAddresses {
            low_number: 5,
            high_number: 50_000,
            chunks: vec![ChunkAddresses { chunk: 0, addresses: vec![7; 2 * SHORT_ADDRESS_SIZE], lines: lines().encode() }],
            next: Some(1),
            left: Some(9),
        };
        assert_eq!(addresses.chunks[0].addresses().len(), 2);
        for answer in [BookAnswer::Gone, BookAnswer::Addresses(addresses), BookAnswer::Lines(lines().encode())] {
            assert_eq!(decode_answer(&encode_answer(&answer)), Some(answer));
        }
        assert_eq!(decode_question(&[9, 9]), None);
        assert_eq!(decode_answer(&[]), None);
    }

    #[test]
    fn the_nodes_of_a_part_are_found_by_level_and_index() {
        const SHARD_LEVEL: u8 = 8;
        let shard = 5u64;
        let node = |level: u8, index: u64| -> TreeNode {
            let mut node = [level; 32];
            node[..8].copy_from_slice(&index.to_le_bytes());
            node
        };
        // A tree that ends three leaves into the shard's second half
        let size = (shard << SHARD_LEVEL) + (1 << (SHARD_LEVEL - 1)) + 3;
        let within = (0..SHARD_LEVEL)
            .map(|level| {
                let first = shard << (SHARD_LEVEL - level);
                (first..size >> level).flat_map(|index| node(level, index)).collect()
            })
            .collect();
        let beside = (SHARD_LEVEL..32)
            .map(|level| {
                let index = (shard >> (level - SHARD_LEVEL)) ^ 1;
                ((index + 1) << level <= size).then(|| node(level, index))
            })
            .collect();
        let nodes = BookNodes { level: SHARD_LEVEL, part: shard, size, within, beside };
        let first = shard << SHARD_LEVEL;
        assert_eq!(nodes.node(0, first), Some(node(0, first)));
        assert_eq!(nodes.node(0, size - 1), Some(node(0, size - 1)));
        assert_eq!(nodes.node(0, size), None);
        assert_eq!(nodes.node(0, first - 1), None);
        // The shard's first half is whole, its second is not
        assert_eq!(nodes.node(SHARD_LEVEL - 1, shard << 1), Some(node(SHARD_LEVEL - 1, shard << 1)));
        assert_eq!(nodes.node(SHARD_LEVEL - 1, (shard << 1) + 1), None);
        // Beside the path: shard 5 has shard 4 beside it, whole; above, 2 and 3 have 3 and 2
        assert_eq!(nodes.node(SHARD_LEVEL, 4), Some(node(SHARD_LEVEL, 4)));
        assert_eq!(nodes.node(SHARD_LEVEL, 5), None);
        assert_eq!(nodes.node(SHARD_LEVEL + 1, 3), None, "not whole in a tree that ends in shard 5");
        assert_eq!(nodes.node(SHARD_LEVEL + 2, 0), Some(node(SHARD_LEVEL + 2, 0)));
    }
}
