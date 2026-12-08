use std::path::{Path, PathBuf};

/// The bridge's own folder: the chain of its built-in node, and its logs
const BRIDGE_APP_FOLDER_NAME: &str = "dahba-bridge";
/// The chain of the built-in node, inside the bridge's folder
const NODE_FOLDER_NAME: &str = "node";
/// What the two were called until version 0.2.11, after the program the bridge was made from
const OLD_BRIDGE_APP_FOLDER_NAME: &str = "kaspa-stratum-bridge";
const OLD_NODE_FOLDER_NAME: &str = "kaspad";

fn get_home_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    return dirs::data_local_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")); // Fallback to current directory

    #[cfg(not(target_os = "windows"))]
    return dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")); // Fallback to current directory
}

/// A folder of that name in the place the system keeps a program's data: by its name on Windows,
/// with a dot before it elsewhere
fn app_dir_in(home: &Path, name: &str) -> PathBuf {
    if cfg!(target_os = "windows") { home.join(name) } else { home.join(format!(".{name}")) }
}

pub(crate) fn get_bridge_app_dir() -> PathBuf {
    app_dir_in(&get_home_dir(), BRIDGE_APP_FOLDER_NAME)
}

pub(crate) fn get_bridge_logs_dir() -> PathBuf {
    get_bridge_app_dir().join("logs")
}

pub(crate) fn default_inprocess_kaspad_appdir() -> PathBuf {
    get_bridge_app_dir().join(NODE_FOLDER_NAME)
}

/// A rig that ran a version before 0.2.11 keeps its chain: the bridge's folder under its old name
/// becomes the folder under the new one. To be called before anything is written to the folder,
/// since nothing is moved once the new one is there. Says what it did, for the log.
pub(crate) fn keep_the_folder_of_earlier_versions() -> Option<String> {
    match move_old_folder(&get_home_dir()) {
        Ok(None) => None,
        Ok(Some((old, new))) => Some(format!("The bridge's folder {} is now {}", old.display(), new.display())),
        Err(error) => Some(format!(
            "The folder of an earlier version ({}) could not be moved: {error}. The chain is fetched anew into {}",
            app_dir_in(&get_home_dir(), OLD_BRIDGE_APP_FOLDER_NAME).display(),
            get_bridge_app_dir().display()
        )),
    }
}

/// Moves the bridge's folder of an earlier version, in `home`, to its present name, and the node's
/// folder inside it. Gives the old and the new path when the bridge's folder was moved.
fn move_old_folder(home: &Path) -> std::io::Result<Option<(PathBuf, PathBuf)>> {
    let (old, new) = (app_dir_in(home, OLD_BRIDGE_APP_FOLDER_NAME), app_dir_in(home, BRIDGE_APP_FOLDER_NAME));
    let moved = old.is_dir() && !new.exists();
    if moved {
        std::fs::rename(&old, &new)?;
    }
    // The node's folder too, also in a folder that was moved by hand
    let (old_node, new_node) = (new.join(OLD_NODE_FOLDER_NAME), new.join(NODE_FOLDER_NAME));
    if old_node.is_dir() && !new_node.exists() {
        std::fs::rename(&old_node, &new_node)?;
    }
    Ok(moved.then_some((old, new)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test, empty
    fn home(test: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("dahba-bridge-test-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[test]
    fn the_folder_has_a_dahba_name() {
        let app_dir = get_bridge_app_dir();
        let name = app_dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.trim_start_matches('.'), "dahba-bridge");
        assert_eq!(default_inprocess_kaspad_appdir(), app_dir.join("node"));
        assert_eq!(get_bridge_logs_dir(), app_dir.join("logs"));
    }

    #[test]
    fn a_rig_with_the_old_folder_keeps_its_chain() {
        let home = home("old");
        let old = app_dir_in(&home, "kaspa-stratum-bridge");
        std::fs::create_dir_all(old.join("kaspad/dahba-mainnet/datadir")).unwrap();
        std::fs::write(old.join("kaspad/dahba-mainnet/datadir/CURRENT"), b"the chain").unwrap();
        std::fs::create_dir_all(old.join("logs")).unwrap();

        let new = app_dir_in(&home, "dahba-bridge");
        assert_eq!(move_old_folder(&home).unwrap(), Some((old.clone(), new.clone())));
        assert!(!old.exists());
        assert_eq!(std::fs::read(new.join("node/dahba-mainnet/datadir/CURRENT")).unwrap(), b"the chain");
        assert!(new.join("logs").is_dir() && !new.join("kaspad").exists());

        // A second start finds nothing to move
        assert_eq!(move_old_folder(&home).unwrap(), None);
        assert_eq!(std::fs::read(new.join("node/dahba-mainnet/datadir/CURRENT")).unwrap(), b"the chain");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_new_folder_is_never_written_over() {
        let home = home("both");
        let (old, new) = (app_dir_in(&home, "kaspa-stratum-bridge"), app_dir_in(&home, "dahba-bridge"));
        std::fs::create_dir_all(old.join("kaspad")).unwrap();
        std::fs::write(old.join("kaspad/chain"), b"old").unwrap();
        std::fs::create_dir_all(new.join("node")).unwrap();
        std::fs::write(new.join("node/chain"), b"new").unwrap();

        assert_eq!(move_old_folder(&home).unwrap(), None);
        assert_eq!(std::fs::read(new.join("node/chain")).unwrap(), b"new");
        assert_eq!(std::fs::read(old.join("kaspad/chain")).unwrap(), b"old");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_first_start_moves_nothing() {
        let home = home("first");
        assert_eq!(move_old_folder(&home).unwrap(), None);
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
