use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{Error, fs_error};
use crate::paths;

/// A line for the caller's log.
pub enum Note {
    Log(String),
    /// Something went sideways but the swap carried on.
    Warn(String),
}

fn log(report: &dyn Fn(Note), msg: impl Into<String>) {
    report(Note::Log(msg.into()));
}

fn warn(report: &dyn Fn(Note), msg: impl Into<String>) {
    report(Note::Warn(msg.into()));
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Backs up the game's Astrolabe.dll once, then drops the client in its place.
pub fn patch_game(
    game: &Path,
    client: &Path,
    install_dir: &Path,
    prior: Option<&str>,
    report: &dyn Fn(Note),
) -> Result<String, Error> {
    let astro = paths::astrolabe(game).ok_or(Error::NotAGame)?;
    let orig = astro.with_extension("dll.orig");
    let new_sha = sha256_file(client).map_err(fs_error("read the downloaded client", client))?;
    if astro.is_file() {
        let current = sha256_file(&astro)?;
        let ours = prior == Some(current.as_str()) || current == new_sha;
        // Someone else's .orig: renaming would clobber it and copying would lose the live dll.
        if !ours && orig.is_file() && prior.is_none() && sha256_file(&orig)? != current {
            return Err(Error::ForeignBackup(orig));
        }
        if ours && !orig.is_file() {
            warn(
                report,
                "The game's original Astrolabe.dll is missing; uninstall can't restore it",
            );
        } else if !ours && !(orig.is_file() && prior.is_none()) {
            // Fresh install, or a game update put its own dll back: either way it's the original.
            std::fs::rename(&astro, &orig).map_err(fs_error("rename", &astro))?;
            log(
                report,
                format!("Renamed the game's Astrolabe.dll to {}", orig.display()),
            );
        }
    } else if !orig.is_file() {
        warn(report, "The game has no Astrolabe.dll to back up");
    }
    if orig.is_file() {
        let backup = install_dir.join("Astrolabe.dll.orig");
        std::fs::copy(&orig, &backup).map_err(fs_error("back up to", &backup))?;
    }
    std::fs::copy(client, &astro).map_err(fs_error("write", &astro))?;
    log(
        report,
        format!("Installed the client as {}", astro.display()),
    );
    Ok(new_sha)
}

/// Puts the game's own Astrolabe.dll back, unless a game update already replaced ours.
pub fn restore_game(
    game: &Path,
    install_dir: &Path,
    client_sha: Option<&str>,
    report: &dyn Fn(Note),
) -> Result<(), Error> {
    let Some(astro) = paths::astrolabe(game) else {
        warn(
            report,
            format!("{} is no longer a game folder, skipping", game.display()),
        );
        return Ok(());
    };
    let orig = astro.with_extension("dll.orig");
    if let Some(sha) = client_sha
        && astro.is_file()
        && let current = sha256_file(&astro)?
        && current != sha
        && (!orig.is_file() || sha256_file(&orig)? != current)
    {
        paths::remove_file_quiet(&orig)?;
        log(
            report,
            "Astrolabe.dll is the game's own again, leaving it; removed the old backup",
        );
        return Ok(());
    }
    let backup = install_dir.join("Astrolabe.dll.orig");
    if orig.is_file() {
        std::fs::rename(&orig, &astro).map_err(fs_error("restore", &astro))?;
    } else if backup.is_file() {
        std::fs::copy(&backup, &astro).map_err(fs_error("restore", &astro))?;
    } else {
        warn(
            report,
            "No original Astrolabe.dll found; the game may need a file check in its launcher",
        );
        return Ok(());
    }
    log(report, format!("Restored {}", astro.display()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn quiet(_: Note) {}

    #[test]
    fn patch_refuses_when_a_foreign_orig_would_lose_the_live_dll() {
        let root = std::env::temp_dir().join(format!("osi-foreign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(astro.with_extension("dll.orig"), b"someone else's").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        assert!(patch_game(&game, &client, &root, None, &quiet).is_err());
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert_eq!(
            std::fs::read(astro.with_extension("dll.orig")).unwrap(),
            b"someone else's"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fake_game(root: &Path) -> PathBuf {
        let game = root.join("game");
        std::fs::create_dir_all(game.join("GenshinImpact_Data/Plugins")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        std::fs::write(
            game.join("GenshinImpact_Data/Plugins/Astrolabe.dll"),
            b"original",
        )
        .unwrap();
        game
    }

    #[test]
    fn patch_repatch_and_restore_keep_the_original() {
        let root = std::env::temp_dir().join(format!("osi-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod v1").unwrap();
        let astro = paths::astrolabe(&game).unwrap();
        let orig = astro.with_extension("dll.orig");

        let sha1 = patch_game(&game, &client, &install, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v1");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
        assert_eq!(
            std::fs::read(install.join("Astrolabe.dll.orig")).unwrap(),
            b"original"
        );

        // Repair with a newer client: the original must not be overwritten by our own dll.
        std::fs::write(&client, b"mod v2").unwrap();
        let sha2 = patch_game(&game, &client, &install, Some(&sha1), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");

        // Game update replaced the dll: that becomes the new original.
        std::fs::write(&astro, b"original v2").unwrap();
        patch_game(&game, &client, &install, Some(&sha2), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original v2");

        restore_game(&game, &install, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original v2");
        assert!(!orig.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_leaves_a_dll_the_game_replaced() {
        let root = std::env::temp_dir().join(format!("osi-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let orig = astro.with_extension("dll.orig");
        std::fs::write(&orig, b"old original").unwrap();
        restore_game(&game, &root, Some("not-the-current-hash"), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(!orig.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_puts_back_an_original_that_matches_the_backup() {
        let root = std::env::temp_dir().join(format!("osi-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(astro.with_extension("dll.orig"), b"original").unwrap();
        let logs = std::sync::Mutex::new(Vec::new());
        let report = |note: Note| {
            if let Note::Log(line) = note {
                logs.lock().unwrap().push(line);
            }
        };
        restore_game(&game, &root, Some("not-the-current-hash"), &report).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(
            logs.lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("Restored")),
            "{logs:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
