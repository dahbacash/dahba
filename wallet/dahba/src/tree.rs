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
use rayon::prelude::*;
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

/// Parents made ahead of the leaves that will ask for them: by level, left child and right child
/// (see [`NoteTree::parents_of`])
#[derive(Default)]
pub(crate) struct Parents(HashMap<(u8, Node, Node), Node>);

impl Parents {
    /// How many were made
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    fn of(&self, level: u8, left: &Node, right: &MerkleHashOrchard) -> Option<MerkleHashOrchard> {
        if self.0.is_empty() {
            return None;
        }
        decode(self.0.get(&(level, *left, right.to_bytes()))?)
    }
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
    /// How many levels the tree has
    pub const DEPTH: u8 = DEPTH;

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

    /// The subtrees whose roots a tree of `size` leaves is waiting for, one a level at most: at
    /// each level the one that holds the next leaf, or is the first after it, where that is a
    /// right child. Any note of the wallet that still lacks a node beside its path lacks one of
    /// these, and which they are follows from the size alone: asking a node for them says nothing
    /// of which notes are the wallet's.
    ///
    /// Of those, the levels whose subtree is whole in a tree of `later` leaves, from the leaves up.
    pub fn completed_between(size: u64, later: u64) -> Vec<(u8, u64)> {
        kaspa_consensus_core::wallet_skip::waited_for(size, later)
    }

    /// Moves the tree on to `size` leaves without the leaves between: with the right edge of the
    /// tree of that size (`edge`: from the leaves up, the root of each full subtree that waits for
    /// its right neighbour there, one for every bit set in `size`), and the roots that the
    /// wallet's notes may have been waiting for and that are whole by then (`roots`: those of
    /// [`Self::completed_between`] this tree's size and `size`, in that order).
    ///
    /// None of the leaves passed over may be a note of the wallet: this keeps no path for them.
    /// What it leaves is the tree that adding every leaf would have left. `None`, with nothing
    /// changed, if `size` is behind the tree or the nodes are not the ones described.
    pub fn jump(&mut self, size: u64, edge: &[Node], roots: &[Node]) -> Option<()> {
        if size < self.edge.size || size >> DEPTH != 0 {
            return None;
        }
        let wanted = Self::completed_between(self.edge.size, size);
        if edge.len() != size.count_ones() as usize || roots.len() != wanted.len() {
            return None;
        }
        if !edge.iter().chain(roots).all(|node| decode(node).is_some()) {
            return None;
        }
        if size == self.edge.size {
            return Some(());
        }
        for (&(level, index), root) in wanted.iter().zip(roots) {
            if let Some(sibling) = self.siblings.get_mut(&(level, index)) {
                sibling.root = Some(*root);
            }
        }
        let mut waiting = vec![[0; 32]; DEPTH as usize];
        let mut given = edge.iter();
        for level in 0..DEPTH {
            if (size >> level) & 1 == 1 {
                waiting[level as usize] = *given.next()?;
            }
        }
        self.edge = Edge { size, waiting };
        Some(())
    }

    /// The right edge of the tree as [`Self::jump`] takes it
    pub fn edge_nodes(&self) -> Vec<Node> {
        (0..DEPTH).filter(|&level| self.edge.waits_at(level)).map(|level| self.edge.waiting[level as usize]).collect()
    }

    /// How many leaves the tree has
    pub fn size(&self) -> u64 {
        self.edge.size
    }

    /// The root of the tree as it is now, to hold against a node's. `None` for a tree with no leaves.
    pub fn root(&self) -> Option<Node> {
        self.edge.newest_subtree_root(DEPTH).map(|root| root.to_bytes())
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

    /// The parents that adding `leaves` to this tree, one after the other, will make: made here on
    /// all cores, level by level, where adding makes them one at a time. Making a parent is nearly
    /// all that a leaf costs the wallet, and a stretch of chain brings thousands.
    ///
    /// A parent is what its two children make, whenever and wherever it is made. So what is made
    /// here is right whatever is added afterwards: leaves other than these find no parent made
    /// ahead and cost what they always did.
    pub(crate) fn parents_of(&self, leaves: &[Node]) -> Parents {
        let mut parents = HashMap::new();
        // The full subtrees of one level that the leaves make, left to right. The first is at
        // `size >> level` of its level: a right child exactly where the edge has a node waiting.
        let mut run: Vec<MerkleHashOrchard> = leaves.iter().map_while(decode).collect();
        for level in 0..DEPTH {
            if run.is_empty() {
                break;
            }
            let mut pairs = Vec::with_capacity(run.len() / 2 + 1);
            let mut rest = run.as_slice();
            if self.edge.waits_at(level) {
                pairs.push((self.edge.waiting_at(level), run[0]));
                rest = &run[1..];
            }
            pairs.extend(rest.chunks_exact(2).map(|pair| (pair[0], pair[1])));
            let made: Vec<MerkleHashOrchard> = pairs.par_iter().map(|(left, right)| combine(level, left, right)).collect();
            parents.extend(
                pairs.iter().zip(&made).map(|((left, right), parent)| ((level, left.to_bytes(), right.to_bytes()), parent.to_bytes())),
            );
            run = made;
        }
        Parents(parents)
    }

    /// Adds the next leaf and returns its position. `own` says that it is a note of the wallet,
    /// whose path is then kept up from here on. `None`, with nothing changed, if the bytes are not a
    /// node or the tree is full.
    pub fn append(&mut self, leaf: &Node, own: bool) -> Option<u64> {
        self.append_with(leaf, own, &Parents::default())
    }

    /// [`Self::append`], taking the parents that were made ahead where they are the ones it needs
    pub(crate) fn append_with(&mut self, leaf: &Node, own: bool, parents: &Parents) -> Option<u64> {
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
            node = match parents.of(level, &self.edge.waiting[level as usize], &node) {
                Some(parent) => parent,
                None => combine(level, &left, &node),
            };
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

    /// Keeps the path of a leaf the tree has passed over, from here on like that of a note it
    /// added itself: `beside`, from the leaves up, the node beside the leaf's path at each level
    /// where that subtree is whole in a tree of this size. The others are still filling up, and
    /// come as they do for every note: with the leaves that are added, and with a jump.
    ///
    /// `None`, with nothing changed, where the leaf is not in the tree, or a node that is whole
    /// was not given or is no node.
    pub fn keep(&mut self, position: u64, beside: &[Option<Node>]) -> Option<()> {
        if position >= self.edge.size || beside.len() != DEPTH as usize {
            return None;
        }
        let whole = |level: u8| (((position >> level) ^ 1) + 1) << level <= self.edge.size;
        let roots: Vec<Option<MerkleHashOrchard>> = (0..DEPTH)
            .map(|level| match whole(level) {
                true => Some(Some(decode(beside[level as usize].as_ref()?)?)),
                false => Some(None),
            })
            .collect::<Option<_>>()?;
        for (level, root) in (0..DEPTH).zip(&roots) {
            self.need(level, (position >> level) ^ 1, root.as_ref());
        }
        Some(())
    }

    /// Whether each of these leaves is in the tree as it is now, by the nodes a node gave
    /// beside its path (as [`Self::keep`] takes them): what such nodes are held against before
    /// they are kept. For each leaf its position, the leaf, and the nodes.
    ///
    /// All of them are worked up to the root together, a level at a time and on all cores: the
    /// paths of leaves near each other meet a few levels up and are one path from there, so
    /// many leaves cost little more than a few. Where they do not come to the root, one of
    /// them is not the tree's, and each is worked up by itself to tell which.
    pub fn lead_to_the_root(&self, leaves: &[(u64, Node, &[Option<Node>])]) -> Vec<bool> {
        let size = self.edge.size;
        // The root of the subtree that holds the newest leaf, by height: where a node beside a
        // path is still filling up, it is that one
        let mut filling: Vec<Option<MerkleHashOrchard>> = Vec::with_capacity(DEPTH as usize);
        let mut root: Option<MerkleHashOrchard> = None;
        for level in 0..DEPTH {
            filling.push(root);
            root = match (self.edge.waits_at(level), root) {
                (true, right) => Some(combine(level, &self.edge.waiting_at(level), &right.unwrap_or_else(|| empty(level)))),
                (false, Some(left)) => Some(combine(level, &left, &empty(level))),
                (false, None) => None,
            };
        }
        let Some(root) = root else { return vec![false; leaves.len()] };
        let together = |which: &[usize]| -> bool {
            // At each level the nodes on the leaves' paths, each once, in the tree's order, with
            // a leaf whose path it is on
            let mut nodes: Vec<(u64, MerkleHashOrchard, usize)> = Vec::with_capacity(which.len());
            for &leaf in which {
                let (position, node, beside) = &leaves[leaf];
                let Some(node) = decode(node).filter(|_| *position < size && beside.len() == DEPTH as usize) else { return false };
                nodes.push((*position, node, leaf));
            }
            nodes.sort_unstable_by_key(|node| node.0);
            if nodes.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return false;
            }
            for level in 0..DEPTH {
                let parents: Vec<Option<Option<(u64, MerkleHashOrchard, usize)>>> = (0..nodes.len())
                    .into_par_iter()
                    .map(|at| {
                        let (index, node, leaf) = &nodes[at];
                        let beside_at = index ^ 1;
                        // The node beside it is on another leaf's path: worked out here too
                        let worked = match index & 1 {
                            0 => nodes.get(at + 1),
                            _ => at.checked_sub(1).and_then(|at| nodes.get(at)),
                        }
                        .filter(|other| other.0 == beside_at);
                        let given = leaves[*leaf].2[level as usize].as_ref();
                        let beside = if (beside_at + 1) << level <= size {
                            // Whole: given, and where it was worked out as well, the same node
                            let given = decode(given?)?;
                            if worked.is_some_and(|worked| worked.1 != given) {
                                return None;
                            }
                            given
                        } else if let Some(worked) = worked {
                            worked.1
                        } else if beside_at << level >= size {
                            empty(level)
                        } else {
                            filling[level as usize]?
                        };
                        Some(match (index & 1, worked.is_some()) {
                            // The two make one parent: the left one makes it
                            (1, true) => None,
                            (1, false) => Some((index >> 1, combine(level, &beside, node), *leaf)),
                            _ => Some((index >> 1, combine(level, node, &beside), *leaf)),
                        })
                    })
                    .collect();
                let Some(parents) = parents.into_iter().collect::<Option<Vec<_>>>() else { return false };
                nodes = parents.into_iter().flatten().collect();
            }
            nodes.len() == 1 && nodes[0].1 == root
        };
        let all: Vec<usize> = (0..leaves.len()).collect();
        if all.is_empty() || together(&all) {
            return vec![true; leaves.len()];
        }
        all.iter().map(|leaf| together(&[*leaf])).collect()
    }

    /// Whether the path kept for the leaf at `position` leads from `leaf` to the root of the
    /// tree as it is now: what a path handed to [`Self::keep`] is held against
    pub fn leads_to_the_root(&self, position: u64, leaf: &Node) -> bool {
        let (Some(mut node), Some(root)) = (decode(leaf), self.root()) else { return false };
        if position >= self.edge.size {
            return false;
        }
        for level in 0..DEPTH {
            let index = (position >> level) ^ 1;
            let (first, end) = (index << level, (index + 1) << level);
            let beside = if end <= self.edge.size {
                match self.siblings.get(&(level, index)).and_then(|sibling| sibling.root.as_ref()).and_then(decode) {
                    Some(beside) => beside,
                    None => return false,
                }
            } else if first >= self.edge.size {
                empty(level)
            } else {
                match self.edge.newest_subtree_root(level) {
                    Some(beside) => beside,
                    None => return false,
                }
            };
            node = match index & 1 {
                // The node beside is the right one
                1 => combine(level, &node, &beside),
                _ => combine(level, &beside, &node),
            };
        }
        node.to_bytes() == root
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

    /// Gives back the room of the paths that were forgotten: for after a great many at once
    pub(crate) fn shrink(&mut self) {
        self.siblings.shrink_to_fit();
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

    /// The root of every whole subtree of `leaves`, by level and index: what a node's index holds
    fn whole_subtrees(leaves: &[Node]) -> HashMap<(u8, u64), Node> {
        let mut roots = HashMap::new();
        let mut row: Vec<MerkleHashOrchard> = leaves.iter().map(|leaf| decode(leaf).unwrap()).collect();
        for level in 0..DEPTH {
            for (index, node) in row.iter().enumerate() {
                roots.insert((level, index as u64), node.to_bytes());
            }
            row = row.chunks_exact(2).map(|pair| combine(level, &pair[0], &pair[1])).collect();
            if row.is_empty() {
                break;
            }
        }
        roots
    }

    /// The right edge of the first `size` of the leaves whose whole subtrees are `roots`
    fn edge_of(roots: &HashMap<(u8, u64), Node>, size: u64) -> Vec<Node> {
        (0..DEPTH).filter(|level| (size >> level) & 1 == 1).map(|level| roots[&(level, (size >> level) - 1)]).collect()
    }

    /// Whether two trees are the same tree: as many leaves, the same nodes waiting on the edge
    /// (what an edge holds at a level where nothing waits is left over and means nothing), the
    /// same anchor and the same nodes beside the notes' paths
    fn same(one: &NoteTree, other: &NoteTree) -> bool {
        let edge = |edge: &Edge| (edge.size, (0..DEPTH).filter(|&level| edge.waits_at(level)).map(|level| edge.waiting[level as usize]).collect::<Vec<_>>());
        edge(&one.edge) == edge(&other.edge) && edge(&one.anchor) == edge(&other.anchor) && one.siblings == other.siblings
    }

    /// A leaf the tree passed over, kept afterwards with the nodes a node's index has beside its
    /// path, is kept as one the tree marked when it added it: the same nodes, and so the same
    /// path, whatever came between and whatever comes after.
    #[test]
    fn a_path_kept_later_is_the_path_kept_from_the_start() {
        let mut seed = 0x0bad_5eed_1234_5677u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..14 {
            let count = 2 + next() % 90;
            let leaves: Vec<Node> = (0..count).map(leaf).collect();
            let roots = whole_subtrees(&leaves);
            let own: Vec<u64> = (0..count).filter(|_| next() % 4 == 0 || round == 0).collect();
            // The second tree learns of the notes before `at` when it has that many leaves
            let at = 1 + next() % count;
            let (mut from_start, mut later) = (NoteTree::default(), NoteTree::default());
            let keep = |later: &mut NoteTree| {
                let beside_of = |position: u64| -> Vec<Option<Node>> {
                    (0..DEPTH)
                        .map(|level| {
                            let index = (position >> level) ^ 1;
                            ((index + 1) << level <= at).then(|| roots[&(level, index)])
                        })
                        .collect()
                };
                // All of them together lead to the root; with a leaf or a node that is not the
                // tree's among them, all but that one do
                let earlier: Vec<u64> = own.iter().copied().filter(|position| *position < at).collect();
                let beside: Vec<Vec<Option<Node>>> = earlier.iter().map(|position| beside_of(*position)).collect();
                let together = |wrong_leaf: Option<usize>, beside: &[Vec<Option<Node>>]| -> Vec<bool> {
                    let leaves: Vec<(u64, Node, &[Option<Node>])> = earlier
                        .iter()
                        .enumerate()
                        .map(|(i, position)| (*position, if wrong_leaf == Some(i) { leaf(1_000 + position) } else { leaves[*position as usize] }, beside[i].as_slice()))
                        .collect();
                    later.lead_to_the_root(&leaves)
                };
                assert!(together(None, &beside).iter().all(|leads| *leads), "round {round}");
                for wrong in 0..earlier.len() {
                    let lead = together(Some(wrong), &beside);
                    assert!(lead.iter().enumerate().all(|(i, leads)| *leads == (i != wrong)), "round {round}: wrong leaf {wrong}");
                    if let Some(level) = (0..DEPTH as usize).find(|level| beside[wrong][*level].is_some()) {
                        let mut other = beside.clone();
                        other[wrong][level] = Some(leaf(2_000 + wrong as u64));
                        let lead = together(None, &other);
                        assert!(lead.iter().enumerate().all(|(i, leads)| *leads == (i != wrong)), "round {round}: wrong node {wrong}");
                        other[wrong][level] = None;
                        assert!(!together(None, &other)[wrong]);
                    }
                }
                for &position in own.iter().filter(|position| **position < at) {
                    let beside = beside_of(position);
                    assert_eq!(later.keep(position, &beside), Some(()));
                    assert!(later.leads_to_the_root(position, &leaves[position as usize]));
                    assert!(!later.leads_to_the_root(position, &leaf(1_000 + position)));
                }
            };
            for i in 0..count {
                if i == at {
                    keep(&mut later);
                }
                from_start.append(&leaves[i as usize], own.contains(&i));
                later.append(&leaves[i as usize], own.contains(&i) && i >= at);
                if next() % 5 == 0 {
                    from_start.set_anchor();
                    later.set_anchor();
                }
            }
            if at == count {
                keep(&mut later);
            }
            assert!(same(&from_start, &later), "round {round}: {count} leaves, kept at {at}");
            for &position in &own {
                assert!(later.leads_to_the_root(position, &leaves[position as usize]));
                let (one, other) = (from_start.witness(position), later.witness(position));
                assert_eq!(one.is_some(), other.is_some());
                if let (Some(one), Some(other)) = (one, other) {
                    let leaf = &leaves[position as usize];
                    assert_eq!(root_of(&one, leaf), root_of(&other, leaf));
                }
            }
        }

        // Not a leaf the tree has, not a node for every level, a whole node missing, a node that is none
        let leaves: Vec<Node> = (0..6).map(leaf).collect();
        let roots = whole_subtrees(&leaves);
        let mut tree = NoteTree::default();
        leaves.iter().for_each(|leaf| assert!(tree.append(leaf, false).is_some()));
        let beside: Vec<Option<Node>> = (0..DEPTH).map(|level| roots.get(&(level, (2u64 >> level) ^ 1)).copied()).collect();
        let before = tree.clone();
        assert_eq!(tree.keep(6, &beside), None);
        assert_eq!(tree.keep(2, &beside[..31]), None);
        let mut missing = beside.clone();
        missing[1] = None;
        assert_eq!(tree.keep(2, &missing), None);
        let mut bad = beside.clone();
        bad[0] = Some([0xff; 32]);
        assert_eq!(tree.keep(2, &bad), None);
        assert!(same(&tree, &before) && tree.kept() == 0);
        assert_eq!(tree.keep(2, &beside), Some(()));
        assert!(tree.leads_to_the_root(2, &leaves[2]));
        // A node that is not the tree's is found by the root it leads to
        let mut wrong = beside.clone();
        wrong[1] = Some(leaf(77));
        let mut other = before.clone();
        assert_eq!(other.keep(2, &wrong), Some(()));
        assert!(!other.leads_to_the_root(2, &leaves[2]));
    }

    /// A wallet that passes over stretches of leaves that hold no note of its own ends with the
    /// tree of a wallet that added every leaf: the same edge, the same nodes beside its notes'
    /// paths, and so the same paths, wherever the stretches begin and end.
    #[test]
    fn jumping_leaves_the_tree_that_every_leaf_leaves() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..60u64 {
            let count = 1 + next() % 300;
            let leaves: Vec<Node> = (0..count).map(|i| leaf(i + round * 1000)).collect();
            let roots = whole_subtrees(&leaves);
            // Stretches, by turns read and passed over; a wallet's notes are only in the ones read
            let mut every = NoteTree::default();
            let mut jumping = NoteTree::default();
            let mut own = vec![];
            let mut at = 0u64;
            let mut reads = next() % 2 == 0;
            while at < count {
                let end = (at + 1 + next() % (1 + count / 4)).min(count);
                if reads {
                    for position in at..end {
                        let is_own = next() % 3 == 0;
                        assert_eq!(every.append(&leaves[position as usize], is_own), Some(position));
                        assert_eq!(jumping.append(&leaves[position as usize], is_own), Some(position));
                        if is_own {
                            own.push(position);
                        }
                    }
                } else {
                    for position in at..end {
                        assert_eq!(every.append(&leaves[position as usize], false), Some(position));
                    }
                    let wanted = NoteTree::completed_between(at, end);
                    let given: Vec<Node> = wanted.iter().map(|key| roots[key]).collect();
                    assert_eq!(jumping.jump(end, &edge_of(&roots, end), &given), Some(()), "round {round}, {at} to {end}");
                }
                // A note is spent now and then, and an anchor made
                if next() % 7 == 0 && !own.is_empty() {
                    let spent = own.swap_remove((next() % own.len() as u64) as usize);
                    every.forget(spent);
                    jumping.forget(spent);
                }
                if next() % 3 == 0 {
                    every.set_anchor();
                    jumping.set_anchor();
                }
                assert!(same(&jumping, &every), "round {round}, at {end} of {count}");
                assert!(jumping.edge_nodes() == edge_of(&roots, end), "round {round}, the edge at {end}");
                at = end;
                reads = !reads;
            }
            every.set_anchor();
            jumping.set_anchor();
            for &position in &own {
                let expected = merkle_path(&leaves, position as usize).unwrap();
                let own_leaf = &leaves[position as usize];
                assert_eq!(root_of(&jumping.witness(position).unwrap(), own_leaf), root_of(&expected, own_leaf), "round {round}, note {position}");
                assert_eq!(Some(root_of(&expected, own_leaf)), jumping.root());
            }
        }
    }

    /// A jump is refused, and changes nothing, when it goes back, or when the nodes given are not
    /// as many as the two sizes call for
    #[test]
    fn a_jump_takes_only_what_its_sizes_call_for() {
        let leaves: Vec<Node> = (0..40).map(leaf).collect();
        let roots = whole_subtrees(&leaves);
        let mut tree = NoteTree::default();
        for leaf in &leaves[..10] {
            tree.append(leaf, true);
        }
        let before = tree.clone();
        let wanted: Vec<Node> = NoteTree::completed_between(10, 40).iter().map(|key| roots[key]).collect();
        assert_eq!(tree.jump(9, &edge_of(&roots, 9), &[]), None);
        assert_eq!(tree.jump(40, &edge_of(&roots, 39), &wanted), None);
        assert_eq!(tree.jump(40, &edge_of(&roots, 40), &wanted[1..]), None);
        assert_eq!(tree.jump(40, &[[0xff; 32], [0xff; 32]], &wanted), None);
        assert!(tree == before);
        assert_eq!(tree.jump(10, &edge_of(&roots, 10), &[]), Some(()));
        assert!(tree == before);
        assert_eq!(tree.jump(40, &edge_of(&roots, 40), &wanted), Some(()));
        assert_eq!(tree.size(), 40);
    }

    /// Leaves added with their parents made ahead make the tree that leaves added one by one
    /// make, from any size on, the wallet's own among them, and when other leaves come than the
    /// ones the parents were made for. Every parent the leaves need is among those made ahead.
    #[test]
    fn parents_made_ahead_make_the_same_tree() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..40u64 {
            let (before, count) = (next() % 90, 1 + next() % 150);
            let mut one_by_one = NoteTree::default();
            for i in 0..before {
                one_by_one.append(&leaf(i), next() % 4 == 0).unwrap();
            }
            one_by_one.set_anchor();
            let mut ahead = one_by_one.clone();
            let leaves: Vec<Node> = (before..before + count).map(leaf).collect();
            let own: Vec<bool> = leaves.iter().map(|_| next() % 4 == 0).collect();
            let parents = ahead.parents_of(&leaves);
            // As many parents as the leaves complete subtrees: at each level, the full ones after less the full ones before
            let completed: u64 = (1..=DEPTH).map(|level| ((before + count) >> level) - (before >> level)).sum();
            assert_eq!(parents.0.len() as u64, completed, "round {round}: {count} leaves on {before}");
            for (leaf, own) in leaves.iter().zip(&own) {
                assert_eq!(ahead.append_with(leaf, *own, &parents), one_by_one.append(leaf, *own));
            }
            assert_eq!(ahead, one_by_one, "round {round}: {count} leaves on {before}");

            // Other leaves than the parents were made for: one more in between
            let mut other = one_by_one.clone();
            let parents = other.parents_of(&leaves);
            for (i, (leaf_, own)) in leaves.iter().zip(&own).enumerate() {
                if i as u64 == count / 2 {
                    assert_eq!(other.append_with(&leaf(1_000_000 + round), false, &parents), one_by_one.append(&leaf(1_000_000 + round), false));
                }
                assert_eq!(other.append_with(leaf_, *own, &parents), one_by_one.append(leaf_, *own));
            }
            assert_eq!(other, one_by_one);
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
