//! Screens that reach an installed app without a new program.
//!
//! The screens are the page the window shows: its HTML, script and styles. They are built into
//! the program, and a new program has to be built for every kind of machine, which takes the
//! better part of an hour. A change to the screens alone does not need that. The download site
//! may offer a *screens pack*: one file holding the screens, made for one version of the program
//! and numbered. An app that finds a pack for its own version, with a higher number than the one
//! it shows, offers it as an update. At a press it fetches the pack, keeps it in its data folder
//! and shows it, without a restart: the node, the wallet and the miner go on.
//!
//! A pack is taken only with a signature of the update key, the key a whole new version is taken
//! with. Who can sign the one can sign the other, so nothing new is trusted. The signed bytes
//! name the program's version and the pack's number: a pack cannot be given to another version or
//! passed off as a newer one. The kept pack is checked again every time the app opens.
//!
//! Screens that do not come up are dropped. A page shown from a pack has to report in
//! (`screens_ready`) within [`COMES_UP_WITHIN`] seconds; if it does not, the app goes back to the
//! screens it was built with and does not take that pack again.

use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tauri::{
    Assets,
    utils::assets::{AssetKey, AssetsIter, CspHash},
};

/// Seconds a page shown from a pack has to report in
pub const COMES_UP_WITHIN: u64 = 60;

const FOLDER: &str = "screens";
const PACK: &str = "pack.json";
const SIGNATURE: &str = "pack.sig";
/// Packs that did not come up, one "<version> <number>" a line
const DROPPED: &str = "dropped";
/// The page every pack must hold
const FIRST_PAGE: &str = "/index.html";

/// The file as it is signed
#[derive(Deserialize)]
struct Packed {
    /// The version of the program these screens were made for
    app: String,
    /// Counts up with every pack made for that version
    number: u64,
    /// Path inside the screens folder -> the file, base64
    files: HashMap<String, String>,
}

/// A pack that passed its checks
pub struct Pack {
    pub number: u64,
    /// "/index.html" -> the file
    files: HashMap<String, Vec<u8>>,
}

/// Text that is handed around as base64: the update key's public half, and a signature
fn unwrapped(base64: &str) -> Result<String, String> {
    let bytes = STANDARD.decode(base64.trim()).map_err(|err| err.to_string())?;
    String::from_utf8(bytes).map_err(|err| err.to_string())
}

/// Reads a pack. It is taken only when `signature` is the update key's over exactly these bytes,
/// and when it was made for `version` of the program.
pub fn open(bytes: &[u8], signature: &str, key: &str, version: &str) -> Result<Pack, String> {
    let key = PublicKey::decode(&unwrapped(key)?).map_err(|err| err.to_string())?;
    let signature = Signature::decode(&unwrapped(signature)?).map_err(|err| err.to_string())?;
    // Checked as the updater checks a whole new version
    key.verify(bytes, &signature, true).map_err(|err| format!("the signature does not fit: {err}"))?;
    let packed: Packed = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    if packed.app != version {
        return Err(format!("made for version {}, this is {version}", packed.app));
    }
    if packed.number == 0 {
        return Err("a pack is numbered from 1".into());
    }
    let mut files = HashMap::with_capacity(packed.files.len());
    for (path, file) in packed.files {
        let file = STANDARD.decode(file).map_err(|err| format!("{path}: {err}"))?;
        files.insert(format!("/{}", path.trim_start_matches('/')), file);
    }
    if !files.contains_key(FIRST_PAGE) {
        return Err("no first page".into());
    }
    Ok(Pack { number: packed.number, files })
}

/// The number a pack is offered under: the program's version with the number after a plus sign,
/// "0.2.3+4". Nothing when it is not for this version of the program.
pub fn offered_number(program: &semver::Version, offered: &semver::Version) -> Option<u64> {
    let same =
        (program.major, program.minor, program.patch, &program.pre) == (offered.major, offered.minor, offered.patch, &offered.pre);
    if !same {
        return None;
    }
    offered.build.as_str().parse().ok().filter(|number| *number > 0)
}

enum Shown {
    /// Nothing was asked for yet
    Undecided,
    /// The screens the program was built with
    BuiltIn,
    Pack(Arc<Pack>),
}

/// Which screens the window is given, and what is known of a newer pack
pub struct Screens {
    shown: RwLock<Shown>,
    /// Whether the page shown now has reported in
    up: AtomicBool,
    /// The number of a newer pack on offer; 0 when there is none
    offered: AtomicU64,
}

impl Default for Screens {
    fn default() -> Self {
        Self { shown: RwLock::new(Shown::Undecided), up: AtomicBool::new(false), offered: AtomicU64::new(0) }
    }
}

impl Screens {
    /// The number of the pack on screen; 0 with the built-in screens
    pub fn number(&self) -> u64 {
        match &*self.shown.read().unwrap() {
            Shown::Pack(pack) => pack.number,
            _ => 0,
        }
    }

    /// The pack to answer from, if one is shown. The first question settles which screens this
    /// run starts with, so that one page is never put together from two sets of files.
    fn pack(&self) -> Option<Arc<Pack>> {
        if let Shown::Pack(pack) = &*self.shown.read().unwrap() {
            return Some(pack.clone());
        }
        let mut shown = self.shown.write().unwrap();
        match &*shown {
            Shown::Pack(pack) => Some(pack.clone()),
            Shown::BuiltIn => None,
            Shown::Undecided => {
                *shown = Shown::BuiltIn;
                None
            }
        }
    }

    /// At start: shows the pack kept in `dir` if it still passes its checks. Does nothing once the
    /// window has asked for a file.
    pub fn start(&self, dir: &Path, key: &str, version: &str) {
        let mut shown = self.shown.write().unwrap();
        if !matches!(*shown, Shown::Undecided) {
            return;
        }
        *shown = match kept(dir, key, version) {
            Some(pack) => Shown::Pack(Arc::new(pack)),
            None => Shown::BuiltIn,
        };
    }

    /// Keeps a fetched pack in `dir` and shows it from the next page load on. It has to pass the
    /// checks of [`open`], be newer than what is shown, and not be one that was dropped.
    pub fn take(&self, dir: &Path, bytes: &[u8], signature: &str, key: &str, version: &str) -> Result<u64, String> {
        let pack = open(bytes, signature, key, version)?;
        if pack.number <= self.number() {
            return Err("these screens are not newer".into());
        }
        if dropped(dir, version).contains(&pack.number) {
            return Err("these screens did not come up before".into());
        }
        let folder = dir.join(FOLDER);
        std::fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
        // The signature goes first: a pack without its signature is not shown, and a signature
        // beside the pack before it does not fit, so a half-written pair is never taken
        std::fs::write(folder.join(SIGNATURE), signature).map_err(|err| err.to_string())?;
        std::fs::write(folder.join(PACK), bytes).map_err(|err| err.to_string())?;
        let number = pack.number;
        *self.shown.write().unwrap() = Shown::Pack(Arc::new(pack));
        self.up.store(false, Ordering::Relaxed);
        self.offered.store(0, Ordering::Relaxed);
        Ok(number)
    }

    /// The page on screen says it came up
    pub fn reported(&self) {
        self.up.store(true, Ordering::Relaxed);
    }

    pub fn is_up(&self) -> bool {
        self.up.load(Ordering::Relaxed)
    }

    /// Goes back to the built-in screens and remembers the pack as one not to take again. Returns
    /// whether a pack was shown.
    pub fn drop_pack(&self, dir: &Path, version: &str) -> bool {
        let mut shown = self.shown.write().unwrap();
        let Shown::Pack(pack) = &*shown else { return false };
        let folder = dir.join(FOLDER);
        let mut list = std::fs::read_to_string(folder.join(DROPPED)).unwrap_or_default();
        list.push_str(&format!("{version} {}\n", pack.number));
        let _ = std::fs::write(folder.join(DROPPED), list);
        let _ = std::fs::remove_file(folder.join(PACK));
        let _ = std::fs::remove_file(folder.join(SIGNATURE));
        *shown = Shown::BuiltIn;
        true
    }

    /// Remembers the number of a newer pack on offer, or that there is none. Returns whether that
    /// is news.
    pub fn found(&self, number: Option<u64>) -> bool {
        let number = number.unwrap_or(0);
        self.offered.swap(number, Ordering::Relaxed) != number
    }

    pub fn offered(&self) -> u64 {
        self.offered.load(Ordering::Relaxed)
    }
}

/// The numbers of the packs for `version` that did not come up on this machine
pub fn dropped(dir: &Path, version: &str) -> Vec<u64> {
    let list = std::fs::read_to_string(dir.join(FOLDER).join(DROPPED)).unwrap_or_default();
    list.lines().filter_map(|line| line.strip_prefix(version)?.strip_prefix(' ')?.parse().ok()).collect()
}

/// The pack kept in `dir`, if it passes its checks today. One made for another version of the
/// program is deleted: the program that replaced it has its own screens.
fn kept(dir: &Path, key: &str, version: &str) -> Option<Pack> {
    let folder: PathBuf = dir.join(FOLDER);
    let bytes = std::fs::read(folder.join(PACK)).ok()?;
    let signature = std::fs::read_to_string(folder.join(SIGNATURE)).ok()?;
    match open(&bytes, &signature, key, version) {
        Ok(pack) if !dropped(dir, version).contains(&pack.number) => Some(pack),
        Ok(_) => None,
        Err(err) => {
            log::warn!("The kept screens are not shown: {err}");
            let _ = std::fs::remove_file(folder.join(PACK));
            let _ = std::fs::remove_file(folder.join(SIGNATURE));
            None
        }
    }
}

/// What the window is given when it asks for a file of the screens: the pack's when one is shown,
/// else the built-in one
struct Served<F: Fn(&tauri::App) + Send + Sync + 'static> {
    screens: Arc<Screens>,
    built_in: Box<dyn Assets<tauri::Wry>>,
    at_start: F,
}

/// Stands in the built-in screens' place for the moment it takes to put [`Served`] in front of them
struct Nothing;

impl Assets<tauri::Wry> for Nothing {
    fn get(&self, _: &AssetKey) -> Option<Cow<'_, [u8]>> {
        None
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }

    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

/// Puts `screens` in front of the screens the program was built with. `at_start` is run once,
/// before the window gets its first file: the place to call [`Screens::start`].
pub fn serve<F: Fn(&tauri::App) + Send + Sync + 'static>(
    context: &mut tauri::Context<tauri::Wry>,
    screens: Arc<Screens>,
    at_start: F,
) {
    let built_in = context.set_assets(Box::new(Nothing));
    context.set_assets(Box::new(Served { screens, built_in, at_start }));
}

impl<F: Fn(&tauri::App) + Send + Sync + 'static> Assets<tauri::Wry> for Served<F> {
    fn setup(&self, app: &tauri::App) {
        self.built_in.setup(app);
        (self.at_start)(app);
    }

    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        match self.screens.pack() {
            // A pack is the whole of the screens: what it does not hold is not there
            Some(pack) => pack.files.get(key.as_ref()).map(|file| Cow::Owned(file.clone())),
            None => self.built_in.get(key),
        }
    }

    fn iter(&self) -> Box<AssetsIter<'_>> {
        self.built_in.iter()
    }

    fn csp_hashes(&self, html_path: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        self.built_in.csp_hashes(html_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made once with the Tauri command line and a key that signs nothing else (password "test"):
    //   tauri signer generate --ci -p test -w test.key
    //   tauri signer sign -f test.key --app-version 9.9.9+2 pack.json
    const KEY: &str = include_str!("screens-test/key.pub");
    const PACK_BYTES: &[u8] = include_bytes!("screens-test/pack.json");
    const PACK_SIGNATURE: &str = include_str!("screens-test/pack.json.sig");
    const VERSION: &str = "9.9.9";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dahba-screens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_signed_pack_for_this_version_is_taken() {
        let pack = open(PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap();
        assert_eq!(pack.number, 2);
        assert_eq!(pack.files[FIRST_PAGE], b"<!doctype html><p>new screens</p>\n");
        assert_eq!(pack.files["/assets/app.js"], b"console.log(2)\n");
    }

    #[test]
    fn a_changed_pack_is_refused() {
        let mut changed = PACK_BYTES.to_vec();
        let at = changed.iter().position(|byte| *byte == b'2').unwrap();
        changed[at] = b'3';
        assert!(open(&changed, PACK_SIGNATURE, KEY, VERSION).err().unwrap().contains("signature"));
    }

    #[test]
    fn a_pack_for_another_version_is_refused() {
        assert!(open(PACK_BYTES, PACK_SIGNATURE, KEY, "9.9.8").err().unwrap().contains("made for version 9.9.9"));
    }

    #[test]
    fn a_pack_signed_with_another_key_is_refused() {
        // The app's own update key did not sign the test pack
        let config: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let real = config["plugins"]["updater"]["pubkey"].as_str().unwrap();
        assert!(open(PACK_BYTES, PACK_SIGNATURE, real, VERSION).is_err());
    }

    #[test]
    fn the_number_on_offer_is_read_for_this_version_only() {
        let version = |text: &str| semver::Version::parse(text).unwrap();
        assert_eq!(offered_number(&version("0.2.3"), &version("0.2.3+4")), Some(4));
        assert_eq!(offered_number(&version("0.2.3"), &version("0.2.4+4")), None);
        assert_eq!(offered_number(&version("0.2.3"), &version("0.2.3")), None);
        assert_eq!(offered_number(&version("0.2.3"), &version("0.2.3+0")), None);
        assert_eq!(offered_number(&version("0.2.3"), &version("0.2.3+x")), None);
    }

    #[test]
    fn a_taken_pack_is_shown_again_at_the_next_start_and_never_an_older_one() {
        let dir = folder("kept");
        let screens = Screens::default();
        assert_eq!(screens.take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap(), 2);
        assert_eq!(screens.number(), 2);
        assert!(!screens.is_up());
        // The same pack again is not newer
        assert!(screens.take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).is_err());

        let next = Screens::default();
        next.start(&dir, KEY, VERSION);
        assert_eq!(next.number(), 2);
        assert_eq!(next.pack().unwrap().files[FIRST_PAGE], b"<!doctype html><p>new screens</p>\n");

        // A program of another version does not show it, and clears it away
        let other = Screens::default();
        other.start(&dir, KEY, "9.9.10");
        assert_eq!(other.number(), 0);
        assert!(!dir.join(FOLDER).join(PACK).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_kept_pack_that_was_changed_is_not_shown() {
        let dir = folder("changed");
        Screens::default().take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap();
        let file = dir.join(FOLDER).join(PACK);
        let mut bytes = std::fs::read(&file).unwrap();
        let last = bytes.len() - 2;
        bytes[last] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let screens = Screens::default();
        screens.start(&dir, KEY, VERSION);
        assert_eq!(screens.number(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn screens_that_do_not_come_up_are_dropped_for_good() {
        let dir = folder("dropped");
        let screens = Screens::default();
        screens.take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap();
        assert!(screens.drop_pack(&dir, VERSION));
        assert_eq!(screens.number(), 0);
        assert!(!screens.drop_pack(&dir, VERSION));
        assert_eq!(dropped(&dir, VERSION), vec![2]);
        assert!(screens.take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap_err().contains("did not come up"));
        let next = Screens::default();
        next.start(&dir, KEY, VERSION);
        assert_eq!(next.number(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_first_file_asked_for_settles_the_screens() {
        let dir = folder("settled");
        Screens::default().take(&dir, PACK_BYTES, PACK_SIGNATURE, KEY, VERSION).unwrap();
        let screens = Screens::default();
        // The window asked before the kept pack was read: this run stays on the built-in screens
        assert!(screens.pack().is_none());
        screens.start(&dir, KEY, VERSION);
        assert_eq!(screens.number(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_offer_is_news_once() {
        let screens = Screens::default();
        assert!(screens.found(Some(3)));
        assert!(!screens.found(Some(3)));
        assert_eq!(screens.offered(), 3);
        assert!(screens.found(None));
        assert_eq!(screens.offered(), 0);
    }
}
