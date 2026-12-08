//! The chain's places as files beside a node: written here, handed out by the node.
//!
//! A chain's place (`dahba_wallet::chain_place`) is what a wallet that owns nothing has read of
//! the chain up to a block. This program is such a wallet. It reads the chain from the node it
//! runs beside and leaves what it has read in the node's folder of places, one file for a block
//! every ten seconds or so (`kaspa_consensus_core::wallet_place::chain_place_file` names them).
//! The node hands the newest one under a given block to any wallet that asks.
//!
//! It is a program of its own and not a part of the node, so that nothing it does can stop a
//! node: without it, or with it stopped, wallets made new pass over the chain as they did before.
//!
//! Which files stay: the newest [`RECENT`], which is every one of the last ten minutes, for a
//! wallet that is made and opened at once; and of older ones, the first of every ten minutes for
//! two days, for a wallet whose phrase was written down slowly: it passes over what lies between
//! that place and the block it was made at, which is little, in place of the whole chain.

use dahba_wallet::ChainPlaceLeft;
use kaspa_consensus_core::wallet_place::{chain_place_file, chain_place_of};
use kaspa_hashes::Hash;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

/// A place is left when the wallet has read this much further, in blue score: ten seconds of blocks
pub const EVERY: u64 = 100;
/// How many of the newest places stay
pub const RECENT: usize = 64;
/// Of older ones, the first of every stretch of this much blue score stays: ten minutes of blocks ...
pub const SPARSE_EVERY: u64 = 6_000;
/// ... for this many stretches: two days
pub const SPARSE: u64 = 288;

/// What ends the name of a file that is still being written
const UNFINISHED: &str = ".part";

/// The places in a folder: blue score, block, and file, newest first. A folder that is not there holds none.
pub fn places(dir: &Path) -> Vec<(u64, Hash, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut places: Vec<(u64, Hash, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let (blue_score, cursor) = chain_place_of(entry.file_name().to_str()?)?;
            Some((blue_score, cursor, entry.path()))
        })
        .collect();
    places.sort_unstable_by(|one, other| other.0.cmp(&one.0));
    places
}

/// The newest place of a folder that can be read, with its blue score
pub fn newest(dir: &Path) -> Option<(u64, Vec<u8>)> {
    places(dir).into_iter().find_map(|(blue_score, _, file)| Some((blue_score, fs::read(file).ok()?)))
}

/// Writes a place into the folder: whole or not at all, since the node reads the folder at any time
pub fn leave(dir: &Path, place: &ChainPlaceLeft) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let name = chain_place_file(place.blue_score, &place.cursor);
    let unfinished = dir.join(format!("{name}{UNFINISHED}"));
    fs::write(&unfinished, &place.bytes)?;
    fs::rename(unfinished, dir.join(name))
}

/// The blue scores of the places that stay, of those there are (newest first)
fn staying(blue_scores: &[u64]) -> HashSet<u64> {
    let mut staying: HashSet<u64> = blue_scores.iter().take(RECENT).copied().collect();
    let Some(newest) = blue_scores.first() else { return staying };
    let oldest_stretch = (newest / SPARSE_EVERY).saturating_sub(SPARSE);
    // Oldest first: the first of every stretch
    let mut stretch = None;
    for &blue_score in blue_scores.iter().rev() {
        let of = blue_score / SPARSE_EVERY;
        if of >= oldest_stretch && stretch != Some(of) {
            staying.insert(blue_score);
            stretch = Some(of);
        }
    }
    staying
}

/// Takes the places that no longer stay out of the folder, and what a write that was cut off left
pub fn tidy(dir: &Path) {
    let places = places(dir);
    let blue_scores: Vec<u64> = places.iter().map(|(blue_score, ..)| *blue_score).collect();
    let staying = staying(&blue_scores);
    for (blue_score, _, file) in places {
        if !staying.contains(&blue_score) {
            let _ = fs::remove_file(file);
        }
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|data| data.modified()).ok().and_then(|at| at.elapsed().ok());
        if entry.file_name().to_string_lossy().ends_with(UNFINISHED) && old.is_some_and(|old| old.as_secs() > 60) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(blue_score: u64) -> ChainPlaceLeft {
        ChainPlaceLeft { blue_score, cursor: Hash::from_u64_word(blue_score), bytes: blue_score.to_le_bytes().to_vec() }
    }

    #[test]
    fn the_newest_stay_and_of_the_older_the_first_of_every_ten_minutes() {
        // One every hundred, for a little over an hour
        let blue_scores: Vec<u64> = (0..400u64).rev().map(|step| 1_000_000 + step * EVERY).collect();
        let staying = staying(&blue_scores);
        // The newest 64, whole
        assert!(blue_scores.iter().take(RECENT).all(|blue_score| staying.contains(blue_score)));
        // Of the rest, one for every stretch of 6,000 that has any: the first in it
        let older: Vec<u64> = blue_scores.iter().skip(RECENT).copied().filter(|blue_score| staying.contains(blue_score)).collect();
        assert!(older.iter().all(|blue_score| *blue_score == 1_000_000 || blue_score % SPARSE_EVERY == 0), "{older:?}");
        // 1,000,000 begins amid a stretch; then 1,002,000 to 1,032,000
        assert_eq!(older.len(), 7, "{older:?}");
        // Nothing of before two days
        let long_ago = [10_000_000, 10_000_000 - (SPARSE + 2) * SPARSE_EVERY];
        assert_eq!(super::staying(&long_ago), HashSet::from([10_000_000, 10_000_000 - (SPARSE + 2) * SPARSE_EVERY]));
        let many: Vec<u64> = (0..RECENT as u64 + 1).map(|step| 10_000_000 - step).chain([10_000_000 - (SPARSE + 2) * SPARSE_EVERY]).collect();
        assert!(!super::staying(&many).contains(&(10_000_000 - (SPARSE + 2) * SPARSE_EVERY)));
        assert!(super::staying(&[]).is_empty());
    }

    #[test]
    fn places_are_written_whole_found_newest_first_and_tidied() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("chain");
        assert!(places(&dir).is_empty() && newest(&dir).is_none());
        for step in 0..(RECENT as u64 + 10) {
            leave(&dir, &left(5_000 + step * EVERY)).unwrap();
        }
        // Something that is no place is left alone and never read as one
        fs::write(dir.join("notes.txt"), b"x").unwrap();
        let newest_score = 5_000 + (RECENT as u64 + 9) * EVERY;
        assert_eq!(newest(&dir), Some((newest_score, newest_score.to_le_bytes().to_vec())));
        let found = places(&dir);
        assert_eq!(found.len(), RECENT + 10);
        assert!(found.windows(2).all(|pair| pair[0].0 > pair[1].0));
        assert_eq!(found[0].1, Hash::from_u64_word(newest_score));

        tidy(&dir);
        let found: Vec<u64> = places(&dir).into_iter().map(|(blue_score, ..)| blue_score).collect();
        // The newest 64, which begin at 6,000, and the first of the stretch before them: 5,000
        assert_eq!(found.len(), RECENT + 1);
        assert!(found.contains(&5_000) && found.contains(&6_000) && !found.contains(&5_100));
        assert!(dir.join("notes.txt").exists());
    }
}
