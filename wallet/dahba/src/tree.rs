//! The note commitment tree, as much of it as a wallet needs.
//!
//! The chain's tree gets a leaf for every shielded output and for every block reward, which is ten a
//! second from rewards alone. A wallet has to follow all of it, because a spend is proven with the
//! path from the wallet's own leaf up to a root. It does not have to keep it. This keeps the right
//! edge of the tree (one node per level, all that adding a leaf needs) and, for each note of the
//! wallet, the nodes beside its path. Its size goes with the number of notes the wallet holds, not
//! with the age of the chain.

use dahba_shielded::{
    incrementalmerkletree::Hashable,
    orchard::tree::{MerkleHashOrchard, MerklePath},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const DEPTH: u8 = 32;

/// A node of the tree, as its bytes
pub type Node = [u8; 32];

fn decode(node: &Node) -> Option<MerkleHashOrchard> {
    Option::from(MerkleHashOrchard::from_bytes(node))
}

/// The parent of two nodes at `level` (leaves are at level zero)
fn combine(level: u8, left: &MerkleHashOrchard, right: &MerkleHashOrchard) -> MerkleHashOrchard {
    MerkleHashOrchard::combine(level.into(), left, right)
}

/// The root of a subtree of this height with no leaves in it
fn empty(level: u8) -> MerkleHashOrchard {
    MerkleHashOrchard::empty_root(level.into())
}

/// The right edge of a tree with `size` leaves: at each level, the root of the full subtree left of
/// where the next leaf goes, where there is one waiting for its right neighbour. There is one at
/// level `l` exactly when bit `l` of `size` is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Edge {
    size: u64,
    waiting: Vec<Node>,
}

impl Edge {
    fn waits_at(&self, level: u8) -> bool {
        (self.size >> level) & 1 == 1
    }

    fn waiting_at(&self, level: u8) -> MerkleHashOrchard {
        decode(&self.waiting[level as usize]).expect("the tree only stores nodes it made")
    }

    /// The root of the subtree of this height which holds the newest leaf, with the leaves still to
    /// come counted as empty. `None` for an empty tree.
    fn newest_subtree_root(&self, height: u8) -> Option<MerkleHashOrchard> {
        let mut root: Option<MerkleHashOrchard> = None;
        for level in 0..height {
            root = match (self.waits_at(level), root) {
                (true, right) => Some(combine(level, &self.waiting_at(level), &right.unwrap_or_else(|| empty(level)))),
                (false, Some(left)) => Some(combine(level, &left, &empty(level))),
                (false, None) => None,
            };
        }
        root
    }
}

/// A subtree root beside the path of one or more notes of the wallet
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Sibling {
    /// How many notes need it
    notes: u32,
    /// The root, once every leaf of the subtree is there
    root: Option<Node>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteTree {
    edge: Edge,
    /// The edge as it was at the newest anchor: the tree a spend is proven against
    anchor: Edge,
    /// By level and by index within the level
    siblings: HashMap<(u8, u64), Sibling>,
}

impl NoteTree {
    /// The tree of a block of the chain, from the right edge a node gives for it (its
    /// `get_shielded_frontier`): the position of the newest leaf (8 bytes, little endian), that leaf,
    /// then from the leaves up the root of every full subtree left of the leaf's path. A wallet
    /// that starts reading the chain at that block goes on from here: it can prove the spend of
    /// any note that comes later, and knows nothing of the ones before. No anchor yet; the next one
    /// the chain makes is the first. `None` if the bytes are not such an edge.
    pub fn from_frontier(frontier: &[u8]) -> Option<Self> {
        if frontier.is_empty() {
            return Some(Self::default());
        }
        let position = u64::from_le_bytes(frontier.get(..8)?.try_into().ok()?);
        if position >> DEPTH != 0 {
            return None;
        }
        let mut nodes = frontier[8..].chunks_exact(32);
        if !nodes.remainder().is_empty() {
            return None;
        }
        let mut next = || -> Option<MerkleHashOrchard> { decode(nodes.next()?.try_into().ok()?) };
        // Up from the newest leaf. While the path comes from the right, the subtree on its left is
        // full and the two make the node above. The first time it comes from the left, that node is
        // full and waits for its right neighbour. Above it, a full subtree on the left is one that waits.
        let mut node = Some(next()?);
        let mut waiting = vec![[0; 32]; DEPTH as usize];
        for level in 0..DEPTH {
            let from_the_right = (position >> level) & 1 == 1;
            match (node, from_the_right) {
                (Some(right), true) => node = Some(combine(level, &next()?, &right)),
                (Some(full), false) => {
                    waiting[level as usize] = full.to_bytes();
                    node = None;
                }
                (None, true) => waiting[level as usize] = next()?.to_bytes(),
                (None, false) => {}
            }
        }
        if nodes.next().is_some() {
            return None;
        }
        Some(Self { edge: Edge { size: position.checked_add(1)?, waiting }, ..Default::default() })
    }

    /// How many leaves the tree has
    pub fn size(&self) -> u64 {
        self.edge.size
    }

    /// How many leaves the newest anchor covers. A note past it cannot be spent yet.
    pub fn anchored(&self) -> u64 {
        self.anchor.size
    }

    /// Makes the tree as it is now the one spends are proven against
    pub fn set_anchor(&mut self) {
        self.anchor = self.edge.clone();
    }

    /// How many subtree roots are kept for the wallet's notes
    pub fn kept(&self) -> usize {
        self.siblings.len()
    }

    fn need(&mut self, level: u8, index: u64, root: Option<&MerkleHashOrchard>) {
        let sibling = self.siblings.entry((level, index)).or_insert(Sibling { notes: 0, root: None });
        sibling.notes = sibling.notes.saturating_add(1);
        if let Some(root) = root {
            sibling.root = Some(root.to_bytes());
        }
    }

    fn completed(&mut self, level: u8, index: u64, root: &MerkleHashOrchard) {
        if let Some(sibling) = self.siblings.get_mut(&(level, index)) {
            sibling.root = Some(root.to_bytes());
        }
    }

    /// Adds the next leaf and returns its position. `own` says that it is a note of the wallet,
    /// whose path is then kept up from here on. `None`, with nothing changed, if the bytes are not a
    /// node or the tree is full.
    pub fn append(&mut self, leaf: &Node, own: bool) -> Option<u64> {
        let position = self.edge.size;
        if position >> DEPTH != 0 {
            return None;
        }
        if self.edge.waiting.is_empty() {
            self.edge.waiting = vec![[0; 32]; DEPTH as usize];
        }
        let mut node = decode(leaf)?;
        // The leaf may be what an earlier note waits for at its side, and so may every subtree it completes
        self.completed(0, position, &node);
        let mut level = 0;
        while (position >> level) & 1 == 1 {
            // A right child: its left neighbour is full and waiting
            let left = self.edge.waiting_at(level);
            if own {
                self.need(level, (position >> level) ^ 1, Some(&left));
            }
            node = combine(level, &left, &node);
            level += 1;
            self.completed(level, position >> level, &node);
        }
        // A left child, which now waits for its right neighbour (level 32 is the root of a full tree,
        // which waits for nothing)
        if level < DEPTH {
            self.edge.waiting[level as usize] = node.to_bytes();
        }
        if own {
            for level in level..DEPTH {
                let index = position >> level;
                if index & 1 == 1 {
                    let left = self.edge.waiting_at(level);
                    self.need(level, index ^ 1, Some(&left));
                } else {
                    // Still to come
                    self.need(level, index ^ 1, None);
                }
            }
        }
        self.edge.size = position.checked_add(1)?;
        Some(position)
    }

    /// Stops keeping the path of the note at `position` (it was spent)
    pub fn forget(&mut self, position: u64) {
        for level in 0..DEPTH {
            let key = (level, (position >> level) ^ 1);
            if let Some(sibling) = self.siblings.get_mut(&key) {
                sibling.notes = sibling.notes.saturating_sub(1);
                if sibling.notes == 0 {
                    self.siblings.remove(&key);
                }
            }
        }
    }

    /// The path that proves the wallet's note at `position` to be in the tree of the newest anchor.
    /// `None` if the anchor does not cover the note, or the note's path was not kept.
    pub fn witness(&self, position: u64) -> Option<MerklePath> {
        if position >= self.anchor.size {
            return None;
        }
        let mut path = Vec::with_capacity(DEPTH as usize);
        for level in 0..DEPTH {
            let index = (position >> level) ^ 1;
            let (first, end) = (index << level, (index.checked_add(1)?) << level);
            path.push(if end <= self.anchor.size {
                // Full at the anchor
                decode(self.siblings.get(&(level, index))?.root.as_ref()?)?
            } else if first >= self.anchor.size {
                empty(level)
            } else {
                // Partly filled at the anchor: it is the subtree the anchor's newest leaf is in
                self.anchor.newest_subtree_root(level)?
            });
        }
        Some(MerklePath::from_parts(u32::try_from(position).ok()?, path.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dahba_shielded::{merkle_path, orchard::note::ExtractedNoteCommitment};

    /// A valid node that is different for every `i`
    fn leaf(i: u64) -> Node {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&i.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
        bytes[8] = 1;
        bytes
    }

    fn root_of(path: &MerklePath, leaf: &Node) -> [u8; 32] {
        path.root(Option::from(ExtractedNoteCommitment::from_bytes(leaf)).unwrap()).to_bytes()
    }

    /// Whatever the wallet's notes are and wherever the anchor is, the path this tree gives for a
    /// note leads to the same root as the path from a tree rebuilt out of every leaf.
    #[test]
    fn paths_match_a_tree_built_from_every_leaf() {
        // A cheap generator of the same choices on every run
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..12 {
            let count = 1 + next() % 70;
            let mut tree = NoteTree::default();
            let mut leaves = vec![];
            let mut own = vec![];
            let mut anchored = 0usize;
            for i in 0..count {
                let is_own = next() % 3 == 0 || round == 0;
                assert_eq!(tree.append(&leaf(i), is_own), Some(i));
                leaves.push(leaf(i));
                if is_own {
                    own.push(i);
                }
                if next() % 5 == 0 {
                    tree.set_anchor();
                    anchored = leaves.len();
                }
                // Spend one of the wallet's notes now and then
                if next() % 11 == 0 && !own.is_empty() {
                    let spent = own.swap_remove((next() % own.len() as u64) as usize);
                    tree.forget(spent);
                }
            }
            assert_eq!((tree.size(), tree.anchored()), (count, anchored as u64));
            for &position in &own {
                let path = tree.witness(position);
                if position >= anchored as u64 {
                    assert!(path.is_none(), "a note the anchor does not cover has no path yet");
                    continue;
                }
                let expected = merkle_path(&leaves[..anchored], position as usize).unwrap();
                let own_leaf = &leaves[position as usize];
                assert_eq!(
                    root_of(&path.unwrap(), own_leaf),
                    root_of(&expected, own_leaf),
                    "round {round}, note {position} of {anchored}"
                );
            }
            // Only what the remaining notes need is kept: at most a node per level for each
            assert!(tree.kept() <= own.len() * DEPTH as usize);
            if own.is_empty() {
                assert_eq!(tree.kept(), 0);
            }
        }
    }

    /// A tree started from the edge a node gives for a block is the tree that was built leaf by
    /// leaf: the same edge, and for the notes that come after it the same paths.
    #[test]
    fn a_tree_goes_on_from_the_edge_of_a_block() {
        use dahba_shielded::incrementalmerkletree::frontier::Frontier;

        assert_eq!(NoteTree::from_frontier(&[]), Some(NoteTree::default()));
        let mut whole = NoteTree::default();
        let mut node_side = Frontier::<MerkleHashOrchard, 32>::empty();
        let mut leaves = vec![];
        for start in 1..=70u64 {
            let first = leaf(start - 1);
            whole.append(&first, false).unwrap();
            assert!(node_side.append(decode(&first).unwrap()));
            leaves.push(first);

            // The edge as the node's tip record holds it (`PoolHead::to_tip`)
            let edge = node_side.value().unwrap();
            let mut bytes = u64::from(edge.position()).to_le_bytes().to_vec();
            bytes.extend_from_slice(&edge.leaf().to_bytes());
            edge.ommers().iter().for_each(|ommer| bytes.extend_from_slice(&ommer.to_bytes()));

            let mut late = NoteTree::from_frontier(&bytes).unwrap();
            // The same nodes wait at the same levels (what an edge holds at a level where nothing
            // waits is left over and never read)
            let waiting = |edge: &Edge| {
                (0..DEPTH).filter(|&level| edge.waits_at(level)).map(|level| edge.waiting[level as usize]).collect::<Vec<_>>()
            };
            assert_eq!((late.edge.size, waiting(&late.edge)), (whole.edge.size, waiting(&whole.edge)), "after {start} leaves");
            assert_eq!((late.size(), late.anchored()), (start, 0));
            // A piece of an edge, or one with a node too many, is none
            assert_eq!(NoteTree::from_frontier(&bytes[..bytes.len() - 1]), None);
            assert_eq!(NoteTree::from_frontier(&[bytes.as_slice(), &first].concat()), None);

            // Notes of the wallet that arrive later are proven like in a tree of every leaf
            let mut later = leaves.clone();
            for i in 0..(1 + start % 9) {
                let own = leaf(1000 + start * 100 + i);
                assert_eq!(late.append(&own, true), Some(start + i));
                later.push(own);
            }
            late.set_anchor();
            for position in start..later.len() as u64 {
                let own_leaf = &later[position as usize];
                assert_eq!(
                    root_of(&late.witness(position).unwrap(), own_leaf),
                    root_of(&merkle_path(&later, position as usize).unwrap(), own_leaf),
                    "started after {start} leaves, note {position}"
                );
            }
        }
    }

    #[test]
    fn a_leaf_that_is_not_a_node_is_refused() {
        let mut tree = NoteTree::default();
        assert_eq!(tree.append(&[0xff; 32], true), None);
        assert_eq!((tree.size(), tree.kept()), (0, 0));
        assert!(tree.witness(0).is_none());
    }

    /// Prints what following the chain costs a wallet per leaf. A measurement, not a test:
    /// `cargo test --release -p dahba-wallet tree_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement, run by name"]
    fn tree_cost() {
        let mut tree = NoteTree::default();
        let count = 200_000u64;
        let started = std::time::Instant::now();
        for i in 0..count {
            // One leaf in a hundred is the wallet's
            tree.append(&leaf(i), i % 100 == 0).unwrap();
        }
        tree.set_anchor();
        let per_leaf = started.elapsed().as_secs_f64() * 1e6 / count as f64;
        let size = bincode::serialize(&tree).unwrap().len();
        println!("{count} leaves, {} of them the wallet's: {per_leaf:.0} microseconds a leaf, {} KB kept", count / 100, size / 1024);
        let started = std::time::Instant::now();
        (0..count).step_by(100).for_each(|position| assert!(tree.witness(position).is_some()));
        println!("a path for a spend: {:.0} microseconds", started.elapsed().as_secs_f64() * 1e6 / (count / 100) as f64);
    }
}
