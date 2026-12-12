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
    exes.iter().any(|e| e == name)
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
    static PROBES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let test = probe.join(format!(".open-shen-write-test-{}-{n}", std::process::id()));
    std::fs::write(&test, b"")?;
    std::fs::remove_file(&test)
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
    }
}
