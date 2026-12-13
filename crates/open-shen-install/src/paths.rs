use std::path::{Path, PathBuf};

use crate::astrolabe;
use crate::error::{Error, fs_error};

pub const EXE: &str = std::env::consts::EXE_SUFFIX;

pub fn server_exe(install_dir: &Path) -> PathBuf {
    install_dir.join(format!("open-shen{EXE}"))
}

pub fn compass_exe(install_dir: &Path) -> PathBuf {
    install_dir.join(format!("ys-compass{EXE}"))
}

pub fn installer_exe(install_dir: &Path) -> PathBuf {
    install_dir.join(format!("open-shen-installer{EXE}"))
}

pub fn state_file(install_dir: &Path) -> PathBuf {
    install_dir.join("installer-state.toml")
}

/// Files the installer puts in install_dir; uninstall deletes only these.
pub fn is_ours(name: &str) -> bool {
    const STEMS: [&str; 5] = [
        "open-shen",
        "ys-compass",
        "open-shen-installer",
        "open-shen-client",
        "resources",
    ];
    let exes = ["open-shen", "ys-compass", "open-shen-installer"].map(|n| format!("{n}{EXE}"));
    // Compass's own updater stages these beside its exe.
    let compass_update = ["new", "old"].map(|ext| format!("ys-compass{EXE}.{ext}"));
    exes.iter().chain(&compass_update).any(|e| e == name)
        || [
            astrolabe::ORIGINAL,
            astrolabe::LEGACY_ORIGINAL,
            "open-shen-client.dll",
            "open-shen-gm.dll",
            "installer-state.toml",
        ]
        .contains(&name)
        || name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| matches!(ext, "part" | "old") && STEMS.contains(&stem))
        || name.strip_suffix(".part").is_some_and(is_ours)
}

pub const DATA_MARKER: &str = ".open-shen-data";

/// A data folder install made, so purge may delete it whole.
pub fn is_data_dir(dir: &Path) -> bool {
    let default = default_user_dir();
    dir.join(DATA_MARKER).is_file()
        || matches!((dir.canonicalize(), default.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

pub fn bin_platform() -> &'static str {
    match (cfg!(windows), cfg!(target_arch = "aarch64")) {
        (true, _) => "windows-x86",
        (false, true) => "linux-arm64",
        (false, false) => "linux-x86",
    }
}

/// Compass's AppImage build, a separate autopatch platform from its plain Linux binary.
pub const COMPASS_APPIMAGE_PLATFORM: &str = "linux-x86-appimage";

pub fn compass_platform() -> Option<&'static str> {
    match bin_platform() {
        "linux-arm64" => None,
        other => Some(other),
    }
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn home() -> PathBuf {
    env_dir(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default()
}

/// %LOCALAPPDATA%, or $XDG_DATA_HOME on Linux.
pub fn local_data() -> PathBuf {
    if cfg!(windows) {
        env_dir("LOCALAPPDATA").unwrap_or_else(|| home().join("AppData").join("Local"))
    } else {
        env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local").join("share"))
    }
}

/// %APPDATA%, or $XDG_CONFIG_HOME on Linux.
pub fn roaming_data() -> PathBuf {
    if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(|| home().join("AppData").join("Roaming"))
    } else {
        env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
    }
}

pub fn default_install_dir() -> PathBuf {
    local_data().join("Genshin Impact").join("open-shen")
}

pub fn default_user_dir() -> PathBuf {
    roaming_data().join("Genshin Impact").join("open-shen")
}

/// The game's `*_Data` folder, which proves `dir` is a game install.
pub fn game_data_dir(dir: &Path) -> Option<PathBuf> {
    [
        ("GenshinImpact.exe", "GenshinImpact_Data"),
        ("YuanShen.exe", "YuanShen_Data"),
    ]
    .into_iter()
    .find(|(exe, data)| dir.join(exe).is_file() && dir.join(data).is_dir())
    .map(|(_, data)| dir.join(data))
}

pub fn game_exe(game_dir: &Path) -> Option<PathBuf> {
    ["GenshinImpact.exe", "YuanShen.exe"]
        .into_iter()
        .map(|exe| game_dir.join(exe))
        .find(|exe| exe.is_file())
}

pub fn astrolabe(game_dir: &Path) -> Option<PathBuf> {
    game_data_dir(game_dir).map(|d| d.join("Plugins").join("Astrolabe.dll"))
}

/// Accepts the game folder or the exe inside it.
pub fn game_dir_from_pick(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let dir = if name.eq_ignore_ascii_case("GenshinImpact.exe")
        || name.eq_ignore_ascii_case("YuanShen.exe")
    {
        path.parent()?.to_path_buf()
    } else {
        path.to_path_buf()
    };
    game_data_dir(&dir).map(|_| dir)
}

pub fn remove_file_quiet(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fs_error("delete", path)(e)),
        _ => Ok(()),
    }
}

/// Probes the nearest existing ancestor, so nothing is created before install starts.
pub fn check_writable(dir: &Path) -> std::io::Result<()> {
    let mut probe = dir;
    while !probe.exists() {
        probe = probe
            .parent()
            .ok_or_else(|| std::io::Error::other("no existing parent folder"))?;
    }
    let test = probe.join(format!(".open-shen-write-test-{}", unique()));
    std::fs::write(&test, b"")?;
    std::fs::remove_file(&test)
}

/// `<pid>-<n>`, new on every call; a process in another PID namespace can still repeat it.
pub(crate) fn unique() -> String {
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}", std::process::id())
}

/// Runs `create`, a `create_new` open, on fresh `name(unique())` paths until one is free.
pub(crate) fn write_temp(
    name: impl Fn(String) -> PathBuf,
    create: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<PathBuf, Error> {
    let mut tries = 0;
    loop {
        let path = name(unique());
        match create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 8 => tries += 1,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = std::fs::remove_file(&path);
                }
                return Err(fs_error("write", &path)(e));
            }
        }
    }
}

/// Places `bytes` at `path` whole and owner-only; false when a file was already there.
pub(crate) fn write_new(
    temp_name: impl Fn(String) -> PathBuf,
    path: &Path,
    bytes: &[u8],
) -> Result<bool, Error> {
    let tmp = write_temp(temp_name, |tmp| create_private(tmp, bytes))?;
    // A hard link, unlike a rename, fails rather than replace a file placed meanwhile.
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    let placed = match linked {
        // FAT has no hard links; create_new still never replaces, it just isn't atomic.
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => create_private(path, bytes),
        r => r,
    };
    match placed {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(fs_error("write", path)(e)),
    }
}

fn create_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_are_ours_only_for_our_names() {
        assert!(
            is_ours("open-shen.old")
                && is_ours("ys-compass.part")
                && is_ours("open-shen-client.part")
        );
        assert!(is_ours(&format!("open-shen{EXE}.part")) && is_ours("open-shen-client.dll.part"));
        assert!(!is_ours("notes.old") && !is_ours("game.part"));
        let compass = format!("ys-compass{EXE}");
        for suffix in [".new", ".new.part", ".old"] {
            assert!(is_ours(&format!("{compass}{suffix}")), "{suffix}");
        }
        assert!(!is_ours(&format!("open-shen{EXE}.new")) && !is_ours("ys-compass.new.old"));
    }

    #[test]
    fn a_taken_temp_name_is_left_alone() {
        let root = std::env::temp_dir().join(format!("osi-temp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let taken = root.join("taken");
        std::fs::write(&taken, b"theirs").unwrap();
        let first = std::cell::Cell::new(true);
        let create = |path: &Path| {
            let mut file = std::fs::File::create_new(path)?;
            std::io::Write::write_all(&mut file, b"ours")
        };
        let name = |n| {
            if first.replace(false) {
                taken.clone()
            } else {
                root.join(n)
            }
        };
        let tmp = write_temp(name, create).unwrap();
        assert_ne!(tmp, taken);
        assert_eq!(std::fs::read(&taken).unwrap(), b"theirs");
        assert_eq!(std::fs::read(&tmp).unwrap(), b"ours");
        std::fs::remove_dir_all(root).unwrap();
    }
}
