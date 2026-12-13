use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{Error, fs_error};
use crate::paths;

/// A line for the caller's log.
#[derive(Debug)]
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

/// Must match `ORIGINAL_DLL` in open-shen-client's `proxy.rs`, which loads it beside the exe.
pub(crate) const ORIGINAL: &str = "AstrolabeOrig.dll";

/// Where installs before the client's layout kept the original, in Plugins and `install_dir`.
pub(crate) const LEGACY_ORIGINAL: &str = "Astrolabe.dll.orig";

pub fn sha256_file(path: &Path) -> io::Result<String> {
    sha256_reader(std::fs::File::open(path)?)
}

/// Hashes to the end of `reader`, say a `&File` the caller opened with its own share or QoS flags.
pub fn sha256_reader(mut reader: impl io::Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut reader, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Copies through a temp file renamed over `dst`, so a link at `dst` is replaced, not followed.
pub(crate) fn copy_atomic(src: &Path, dst: &Path) -> Result<(), Error> {
    let mut tmp = dst.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        // A link left at the temp path goes, rather than having the copy follow it.
        paths::remove_file_quiet(&tmp)?;
        std::fs::copy(src, &tmp).map_err(fs_error("copy to", &tmp))?;
        // Copying keeps Windows' read-only flag, which would then block the next repair.
        #[cfg(windows)]
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows only, no Unix mode bits"
        )]
        {
            let mut perms = std::fs::metadata(&tmp)?.permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&tmp, perms).map_err(fs_error("make writable", &tmp))?;
        }
        std::fs::rename(&tmp, dst).map_err(fs_error("move into", dst))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Renames, or copies and deletes when the two ends sit on different drives.
fn move_file(src: &Path, dst: &Path) -> Result<(), Error> {
    match std::fs::rename(src, dst) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_atomic(src, dst)?;
            paths::remove_file_quiet(src)
        }
        result => result.map_err(fs_error("move into", dst)),
    }
}

/// Refuses a Plugins folder that links out of the data folder, which may itself be a link.
fn refuse_outside_game(game: &Path, astro: &Path) -> Result<(), Error> {
    let plugins = astro.parent().expect("Astrolabe.dll sits in Plugins");
    let data = plugins.parent().expect("Plugins sits in the data folder");
    let real = data.canonicalize().map_err(fs_error("resolve", data))?;
    let owner = real.parent().expect("a data folder has a parent");
    // A data folder moved to another drive is fine, one inside a second install isn't.
    if owner != game.canonicalize().map_err(fs_error("resolve", game))?
        && paths::game_exe(owner).is_some()
    {
        return Err(Error::OutsideGame(data.to_path_buf()));
    }
    refuse_link_out(data, plugins)
}

/// Refuses `dir` when it resolves outside `root`.
pub(crate) fn refuse_link_out(root: &Path, dir: &Path) -> Result<(), Error> {
    let real = match dir.canonicalize() {
        Ok(real) => real,
        // Nothing to follow, and writing into it fails on its own.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(fs_error("resolve", dir)(e)),
    };
    let root = root.canonicalize().map_err(fs_error("resolve", root))?;
    if !real.starts_with(&root) {
        return Err(Error::OutsideGame(dir.to_path_buf()));
    }

    Ok(())
}

/// Moves the original an older install left in Plugins to where the client looks for it.
fn migrate(astro: &Path, orig: &Path, report: &dyn Fn(Note)) -> Result<(), Error> {
    let legacy = astro.with_file_name(LEGACY_ORIGINAL);
    if legacy.is_file() {
        if !orig.is_file() {
            move_file(&legacy, orig)?;
            log(
                report,
                format!("Moved {} to {}", legacy.display(), orig.display()),
            );
        } else if sha256_file(&legacy)? == sha256_file(orig)? {
            paths::remove_file_quiet(&legacy)?;
        } else {
            return Err(Error::TwoOriginals(legacy, orig.to_path_buf()));
        }
    }
    Ok(())
}

/// The backup in `install_dir`, under either name an install has used.
fn backup(install_dir: &Path) -> Option<PathBuf> {
    [ORIGINAL, LEGACY_ORIGINAL]
        .map(|name| install_dir.join(name))
        .into_iter()
        .find(|path| path.is_file())
}

/// Keeps the game's Astrolabe.dll beside the exe, then drops the client in its place.
pub fn patch_game(
    game: &Path,
    client: &Path,
    install_dir: &Path,
    prior: Option<&str>,
    report: &dyn Fn(Note),
) -> Result<String, Error> {
    let astro = paths::astrolabe(game).ok_or(Error::NotAGame)?;
    refuse_outside_game(game, &astro)?;
    let orig = game.join(ORIGINAL);
    let new_sha = sha256_file(client).map_err(fs_error("read the downloaded client", client))?;
    let current = if astro.is_file() {
        Some(sha256_file(&astro)?)
    } else {
        None
    };
    let ours = current
        .as_deref()
        .is_some_and(|current| prior == Some(current) || current == new_sha);
    if let Some(current) = &current
        && !ours
        && prior.is_none()
    {
        // Someone else's original: copying would clobber it and skipping would lose the live dll.
        for found in [orig.clone(), astro.with_file_name(LEGACY_ORIGINAL)] {
            if found.is_file() && sha256_file(&found)? != *current {
                return Err(Error::ForeignBackup(found));
            }
        }
    }

    migrate(&astro, &orig, report)?;
    let backup = backup(install_dir);
    if current.is_none() {
        if !orig.is_file() {
            warn(report, "The game has no Astrolabe.dll to back up");
        }
    } else if let Some(backup) = backup.filter(|_| ours && !orig.is_file()) {
        copy_atomic(&backup, &orig)?;
        log(
            report,
            format!("Put the backed up Astrolabe.dll back as {}", orig.display()),
        );
    } else if ours && !orig.is_file() {
        warn(
            report,
            "The game's original Astrolabe.dll is missing; uninstall can't restore it",
        );
    } else if !ours && !(orig.is_file() && prior.is_none()) {
        // Fresh install, or a game update put its own dll back: either way it's the original.
        copy_atomic(&astro, &orig)?;
        log(
            report,
            format!("Copied the game's Astrolabe.dll to {}", orig.display()),
        );
    }
    copy_atomic(client, &astro)?;
    log(
        report,
        format!("Installed the client as {}", astro.display()),
    );
    Ok(new_sha)
}

/// Copies the game's original into `install_dir` the first time, after a patch.
pub fn back_up(game: &Path, install_dir: &Path) -> Result<(), Error> {
    let (orig, backup) = (game.join(ORIGINAL), install_dir.join(ORIGINAL));
    let legacy = install_dir.join(LEGACY_ORIGINAL);
    if legacy.is_file() && !backup.is_file() {
        std::fs::rename(&legacy, &backup).map_err(fs_error("move", &legacy))?;
    }
    // The first original we saw stays the backup, so a wrong guess later can't replace it.
    if orig.is_file() && !backup.is_file() {
        copy_atomic(&orig, &backup)?;
    }
    Ok(())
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
    refuse_outside_game(game, &astro)?;
    let orig = game.join(ORIGINAL);
    migrate(&astro, &orig, report)?;
    if let Some(sha) = client_sha
        && astro.is_file()
        && let current = sha256_file(&astro)?
        && current != sha
        && (!orig.is_file() || sha256_file(&orig)? != current)
    {
        // Could be our client under a stale hash, so the original stays too.
        warn(
            report,
            format!(
                "Astrolabe.dll isn't the client we installed, so we left it and any {ORIGINAL}"
            ),
        );
        return Ok(());
    }
    if orig.is_file() {
        move_file(&orig, &astro)?;
    } else if let Some(backup) = backup(install_dir) {
        copy_atomic(&backup, &astro)?;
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
        std::fs::write(game.join("AstrolabeOrig.dll"), b"someone else's").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        assert!(patch_game(&game, &client, &root, None, &quiet).is_err());
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"someone else's"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_refuses_a_foreign_legacy_orig_without_moving_it() {
        let root = std::env::temp_dir().join(format!("osi-foreign-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let legacy = paths::astrolabe(&game).unwrap().with_extension("dll.orig");
        std::fs::write(&legacy, b"someone else's").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        assert!(patch_game(&game, &client, &root, None, &quiet).is_err());
        assert_eq!(std::fs::read(&legacy).unwrap(), b"someone else's");
        assert!(!game.join("AstrolabeOrig.dll").exists());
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
        let orig = game.join("AstrolabeOrig.dll");

        let sha1 = patch_game(&game, &client, &install, None, &quiet).unwrap();
        back_up(&game, &install).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v1");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
        assert_eq!(
            std::fs::read(install.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );

        // Repair with a newer client: the original must not be overwritten by our own dll.
        std::fs::write(&client, b"mod v2").unwrap();
        let sha2 = patch_game(&game, &client, &install, Some(&sha1), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");

        // Game update replaced the dll: that becomes the new original.
        std::fs::write(&astro, b"original v2").unwrap();
        let sha3 = patch_game(&game, &client, &install, Some(&sha2), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original v2");

        restore_game(&game, &install, Some(&sha3), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original v2");
        assert!(!orig.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_leaves_an_unrecognised_dll_and_the_original() {
        let root = std::env::temp_dir().join(format!("osi-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let orig = game.join("AstrolabeOrig.dll");
        std::fs::write(&orig, b"old original").unwrap();
        let warned = std::sync::atomic::AtomicBool::new(false);
        let report = |note: Note| {
            if let Note::Warn(_) = note {
                warned.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        restore_game(&game, &root, Some("not-the-current-hash"), &report).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert_eq!(std::fs::read(&orig).unwrap(), b"old original");
        assert!(warned.into_inner());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_after_a_game_update_keeps_the_first_backup() {
        let root = std::env::temp_dir().join(format!("osi-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod v1").unwrap();
        let astro = paths::astrolabe(&game).unwrap();

        let sha = patch_game(&game, &client, &install, None, &quiet).unwrap();
        back_up(&game, &install).unwrap();
        std::fs::write(&astro, b"original v2").unwrap();
        patch_game(&game, &client, &install, Some(&sha), &quiet).unwrap();
        back_up(&game, &install).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v1");
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original v2"
        );
        assert_eq!(
            std::fs::read(install.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_keeps_both_originals_when_they_differ() {
        let root = std::env::temp_dir().join(format!("osi-differ-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod v1").unwrap();
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(&astro, b"mod v1").unwrap();
        std::fs::write(game.join("AstrolabeOrig.dll"), b"original a").unwrap();
        std::fs::write(install.join("AstrolabeOrig.dll"), b"original b").unwrap();
        let sha = sha256_file(&astro).unwrap();

        patch_game(&game, &client, &install, Some(&sha), &quiet).unwrap();
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original a"
        );
        assert_eq!(
            std::fs::read(install.join("AstrolabeOrig.dll")).unwrap(),
            b"original b"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_recovers_a_missing_original_from_the_backup() {
        let root = std::env::temp_dir().join(format!("osi-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod v1").unwrap();
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(&astro, b"mod v1").unwrap();
        std::fs::write(install.join("AstrolabeOrig.dll"), b"original").unwrap();
        let sha = sha256_file(&astro).unwrap();

        patch_game(&game, &client, &install, Some(&sha), &quiet).unwrap();
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_handles_a_yuanshen_install() {
        let root = std::env::temp_dir().join(format!("osi-cn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("game");
        let astro = game.join("YuanShen_Data/Plugins/Astrolabe.dll");
        std::fs::create_dir_all(astro.parent().unwrap()).unwrap();
        std::fs::write(game.join("YuanShen.exe"), b"").unwrap();
        std::fs::write(&astro, b"original").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();

        patch_game(&game, &client, &root, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod");
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn patch_refuses_a_plugins_folder_linked_into_another_game() {
        let root = std::env::temp_dir().join(format!("osi-link-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let other = root.join("other/Plugins");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("Astrolabe.dll"), b"other's").unwrap();
        let game = root.join("game");
        std::fs::create_dir_all(game.join("GenshinImpact_Data")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        std::os::unix::fs::symlink(&other, game.join("GenshinImpact_Data/Plugins")).unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();

        let result = patch_game(&game, &client, &root, None, &quiet);
        assert!(matches!(result, Err(Error::OutsideGame(_))), "{result:?}");
        assert_eq!(
            std::fs::read(other.join("Astrolabe.dll")).unwrap(),
            b"other's"
        );
        assert!(!game.join("AstrolabeOrig.dll").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_data_folder_linked_to_another_drive_takes_the_patch_and_restores() {
        let root = std::env::temp_dir().join(format!("osi-link-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let moved = root.join("elsewhere/GenshinImpact_Data");
        std::fs::create_dir_all(moved.join("Plugins")).unwrap();
        std::fs::write(moved.join("Plugins/Astrolabe.dll"), b"original").unwrap();
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        std::os::unix::fs::symlink(&moved, game.join("GenshinImpact_Data")).unwrap();
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        let astro = moved.join("Plugins/Astrolabe.dll");

        let sha = patch_game(&game, &client, &install, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod");
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        restore_game(&game, &install, Some(&sha), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");

        let other = root.join("other/Plugins");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::remove_dir_all(moved.join("Plugins")).unwrap();
        std::os::unix::fs::symlink(&other, moved.join("Plugins")).unwrap();
        let result = patch_game(&game, &client, &install, None, &quiet);
        assert!(matches!(result, Err(Error::OutsideGame(_))), "{result:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_data_folder_linked_into_another_install_is_refused() {
        let root = std::env::temp_dir().join(format!("osi-link-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let other = fake_game(&root.join("other"));
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        let data = other.join("GenshinImpact_Data");
        std::os::unix::fs::symlink(&data, game.join("GenshinImpact_Data")).unwrap();
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();

        let result = patch_game(&game, &client, &install, None, &quiet);
        assert!(matches!(result, Err(Error::OutsideGame(_))), "{result:?}");
        assert_eq!(
            std::fs::read(data.join("Plugins/Astrolabe.dll")).unwrap(),
            b"original"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_reader_hashes_like_its_file() {
        let root = std::env::temp_dir().join(format!("osi-reader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("x");
        std::fs::write(&path, b"abc").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        assert_eq!(sha256_reader(&file).unwrap(), sha256_file(&path).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn patch_replaces_a_linked_astrolabe_instead_of_writing_through_it() {
        let root = std::env::temp_dir().join(format!("osi-link-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let shared = root.join("shared.dll");
        std::fs::write(&shared, b"original").unwrap();
        std::fs::remove_file(&astro).unwrap();
        std::os::unix::fs::symlink(&shared, &astro).unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();

        patch_game(&game, &client, &root, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&shared).unwrap(), b"original");
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod");
        assert!(!astro.symlink_metadata().unwrap().is_symlink());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_moves_back_an_original_identical_to_the_live_dll() {
        let root = std::env::temp_dir().join(format!("osi-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let orig = game.join("AstrolabeOrig.dll");
        std::fs::write(&orig, b"original").unwrap();
        let logs = std::sync::Mutex::new(Vec::new());
        let report = |note: Note| {
            if let Note::Log(line) = note {
                logs.lock().unwrap().push(line);
            }
        };
        restore_game(&game, &root, Some("not-the-current-hash"), &report).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(!orig.exists());
        assert!(
            logs.lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("Restored")),
            "{logs:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The game as an installer before `AstrolabeOrig.dll` left it: patched, original in Plugins.
    fn old_layout(root: &Path) -> (PathBuf, PathBuf, String) {
        let game = fake_game(root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(astro.with_extension("dll.orig"), b"original").unwrap();
        std::fs::write(install.join("Astrolabe.dll.orig"), b"original").unwrap();
        std::fs::write(&astro, b"mod v1").unwrap();
        let sha = sha256_file(&astro).unwrap();
        (game, install, sha)
    }

    #[test]
    fn repatching_an_old_layout_moves_the_original_beside_the_exe() {
        let root = std::env::temp_dir().join(format!("osi-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, install, sha) = old_layout(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod v2").unwrap();

        patch_game(&game, &client, &install, Some(&sha), &quiet).unwrap();
        back_up(&game, &install).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v2");
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(install.join("AstrolabeOrig.dll")).unwrap(),
            b"original"
        );
        assert!(!astro.with_extension("dll.orig").exists());
        assert!(!install.join("Astrolabe.dll.orig").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_back_up_writes_the_install_folder() {
        let root = std::env::temp_dir().join(format!("osi-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, install, sha) = old_layout(&root);
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod v2").unwrap();

        patch_game(&game, &client, &install, Some(&sha), &quiet).unwrap();
        assert!(install.join(LEGACY_ORIGINAL).exists());
        assert!(!install.join(ORIGINAL).exists());
        back_up(&game, &install).unwrap();
        assert_eq!(std::fs::read(install.join(ORIGINAL)).unwrap(), b"original");
        assert!(!install.join(LEGACY_ORIGINAL).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restoring_an_old_layout_puts_the_original_back() {
        let root = std::env::temp_dir().join(format!("osi-old-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, install, sha) = old_layout(&root);
        let astro = paths::astrolabe(&game).unwrap();

        restore_game(&game, &install, Some(&sha), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(!astro.with_extension("dll.orig").exists());
        assert!(!game.join("AstrolabeOrig.dll").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_falls_back_to_an_old_layout_backup() {
        let root = std::env::temp_dir().join(format!("osi-old-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, install, sha) = old_layout(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::remove_file(astro.with_extension("dll.orig")).unwrap();

        restore_game(&game, &install, Some(&sha), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn two_different_originals_stop_the_swap() {
        let root = std::env::temp_dir().join(format!("osi-two-orig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (game, install, sha) = old_layout(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(game.join("AstrolabeOrig.dll"), b"someone else's").unwrap();

        assert!(restore_game(&game, &install, Some(&sha), &quiet).is_err());
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v1");
        assert_eq!(
            std::fs::read(astro.with_extension("dll.orig")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(game.join("AstrolabeOrig.dll")).unwrap(),
            b"someone else's"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
