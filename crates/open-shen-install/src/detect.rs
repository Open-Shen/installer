use std::path::{Component, Path, PathBuf};

use crate::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Region {
    Global,
    China,
    /// The CN build, distributed through Bilibili's HoYoPlay channel.
    Bilibili,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    HoYoPlay,
    LegacyLauncher,
    Epic,
    UnityLog,
    DriveScan,
    Twintail,
    AnimeGameLauncher,
    Steam,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameInstall {
    pub game_dir: PathBuf,
    pub region: Region,
    pub source: Source,
    /// Linux only: the WINEPREFIX that runs this game, when a launcher tells us.
    pub wine_prefix: Option<PathBuf>,
}

struct Candidate {
    game_dir: PathBuf,
    source: Source,
    wine_prefix: Option<PathBuf>,
    flatpak_app: Option<String>,
}

/// The first valid game install, launchers before guessed folders.
pub fn find_game() -> Option<GameInstall> {
    candidates().into_iter().find_map(validate)
}

/// Every valid game install, launchers before guessed folders, each folder once.
pub fn find_games() -> Vec<GameInstall> {
    dedupe(candidates())
}

fn dedupe(candidates: Vec<Candidate>) -> Vec<GameInstall> {
    let mut found: Vec<GameInstall> = Vec::new();
    for install in candidates.into_iter().filter_map(validate) {
        let duplicate = found
            .iter_mut()
            .find(|game| same_dir(&game.game_dir, &install.game_dir));
        match duplicate {
            Some(game) => game.wine_prefix = game.wine_prefix.take().or(install.wine_prefix),
            None => found.push(install),
        }
    }

    found
}

fn validate(candidate: Candidate) -> Option<GameInstall> {
    Some(GameInstall {
        region: region(&candidate.game_dir)?,
        game_dir: candidate.game_dir,
        source: candidate.source,
        wine_prefix: candidate.wine_prefix,
    })
}

/// The region of the game in `game_dir`, or `None` when it holds no game.
pub fn region(game_dir: &Path) -> Option<Region> {
    let data = paths::game_data_dir(game_dir)?;
    if data.ends_with("GenshinImpact_Data") {
        return Some(Region::Global);
    }

    let bytes = std::fs::read(game_dir.join("config.ini")).unwrap_or_default();
    let ini = String::from_utf8_lossy(&bytes);
    let bilibili = general_value(&ini, "cps")
        .is_some_and(|cps| cps.eq_ignore_ascii_case("bilibili"))
        || general_value(&ini, "channel") == Some("14");
    Some(if bilibili {
        Region::Bilibili
    } else {
        Region::China
    })
}

/// The value of `key` in the `[General]` section of a `config.ini`.
fn general_value<'a>(ini: &'a str, key: &str) -> Option<&'a str> {
    let mut in_general = false;
    for line in ini.lines().map(|l| l.trim_start_matches('\u{feff}').trim()) {
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_general = section.trim().eq_ignore_ascii_case("General");
        } else if in_general
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            return Some(value.trim());
        }
    }

    None
}

/// The prefix that runs `game_dir`, from the launcher that owns it or from the path itself.
pub fn wine_prefix_for(game_dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let known = candidates()
        .into_iter()
        .filter(|c| same_dir(&c.game_dir, game_dir))
        .find_map(|c| c.wine_prefix);
    known.or_else(|| prefix_from_drive_c(game_dir))
}

/// The Flatpak apps that may run `game_dir`: each launcher listing it, or holding it in its data.
pub fn flatpak_apps_for(game_dir: &Path) -> Vec<String> {
    if cfg!(windows) {
        return Vec::new();
    }
    flatpak_apps_among(candidates(), game_dir, flatpak_app(game_dir))
}

/// Does `id` look like a reverse-DNS Flatpak id, safe to hand to `flatpak` as an argument?
pub fn is_flatpak_id(id: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
    };
    id.split('.').count() >= 3 && id.split('.').all(part) && !id.starts_with('-')
}

/// `~/.var/app/<id>/...` -> `id`.
fn flatpak_app(path: &Path) -> Option<String> {
    flatpak_app_of(path, &paths::home())
}

/// `<home>/.var/app/<id>/...` -> `id`, and nothing when `home` is unset.
fn flatpak_app_of(path: &Path, home: &Path) -> Option<String> {
    if home.as_os_str().is_empty() {
        return None;
    }
    flatpak_app_in(path, &home.join(".var/app"))
}

/// `<var_app>/<id>/...` -> `id`, through symlinks like Silverblue's `/home` -> `/var/home`.
fn flatpak_app_in(path: &Path, var_app: &Path) -> Option<String> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let (path, var_app) = (real(path), real(var_app));
    let rest = path.strip_prefix(var_app).ok()?;
    // A '..' survives only when canonicalize failed, and it could climb out of the app's folder.
    if !rest.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let id = rest.components().next()?.as_os_str().to_str()?;
    is_flatpak_id(id).then(|| id.to_string())
}

/// Every app in `candidates` that lists `game_dir`, plus `own`, each once.
fn flatpak_apps_among(
    candidates: Vec<Candidate>,
    game_dir: &Path,
    own: Option<String>,
) -> Vec<String> {
    let listed = candidates
        .into_iter()
        .filter(|c| same_dir(&c.game_dir, game_dir))
        .filter_map(|c| c.flatpak_app);
    let mut apps: Vec<String> = Vec::new();
    for app in listed.chain(own) {
        if !apps.contains(&app) {
            apps.push(app);
        }
    }
    apps
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `/x/pfx/drive_c/Games/Genshin` -> `/x/pfx`.
fn prefix_from_drive_c(game_dir: &Path) -> Option<PathBuf> {
    game_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "drive_c"))
        .and_then(Path::parent)
        .filter(|p| p.join("user.reg").is_file())
        .map(Path::to_path_buf)
}

/// `dir/pfx` or `dir` itself, whichever holds the user.reg we write to.
#[cfg(not(windows))]
fn real_prefix(dir: PathBuf) -> Option<PathBuf> {
    [dir.join("pfx"), dir]
        .into_iter()
        .find(|p| p.join("user.reg").is_file())
}

/// `D:/Games/Genshin Impact game` from the log line naming its data folder.
#[cfg(any(windows, test))]
fn game_dir_in_log(text: &str) -> Option<&str> {
    ["/GenshinImpact_Data", "/YuanShen_Data"]
        .into_iter()
        .find_map(|marker| {
            let end = text.find(marker)?;
            let line = &text[text[..end].rfind(['\n', '\r']).map_or(0, |i| i + 1)..end];
            let colon = line
                .rfind(":/")
                .filter(|&i| i > 0 && line.as_bytes()[i - 1].is_ascii_alphabetic())?;
            Some(&line[colon - 1..])
        })
}

#[cfg(windows)]
fn candidates() -> Vec<Candidate> {
    let found = [
        (Source::HoYoPlay, win::hoyoplay()),
        (Source::LegacyLauncher, win::legacy_launcher()),
        (Source::Epic, win::epic()),
        (Source::UnityLog, win::unity_log()),
        (Source::DriveScan, win::drive_scan()),
    ];

    let mut out = Vec::new();
    for (source, dirs) in found {
        out.extend(dirs.into_iter().map(|game_dir| Candidate {
            game_dir,
            source,
            wine_prefix: None,
            flatpak_app: None,
        }));
    }

    out
}

#[cfg(not(windows))]
fn candidates() -> Vec<Candidate> {
    let mut out = linux::twintail();
    out.extend(linux::anime_game_launcher());
    out.extend(linux::steam());
    out
}

/// Epic and HoYoPlay keep the exe one or two folders below the path they record.
fn with_game_subdirs(dir: PathBuf) -> Vec<PathBuf> {
    let sub = [
        "games/Genshin Impact game",
        "Genshin Impact game",
        "Genshin Impact Game",
        "games/YuanShen",
        "YuanShen",
    ];
    let mut out = vec![dir.clone()];
    out.extend(sub.iter().map(|s| dir.join(s)));
    out
}

#[cfg(windows)]
mod win {
    use std::path::PathBuf;

    use winreg::RegKey;
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };

    use super::with_game_subdirs;

    fn clean(path: String) -> PathBuf {
        PathBuf::from(path.trim().trim_matches('"').replace('/', "\\"))
    }

    /// Walks HKCU\Software\{Cognosphere,miHoYo}\HYP for any hk4e key's GameInstallPath.
    pub fn hoyoplay() -> Vec<PathBuf> {
        fn walk(key: &RegKey, depth: u8, out: &mut Vec<PathBuf>) {
            if let Ok(path) = key.get_value::<String, _>("GameInstallPath") {
                out.push(clean(path));
            }
            if depth == 0 {
                return;
            }
            for name in key.enum_keys().flatten() {
                if let Ok(sub) = key.open_subkey(&name) {
                    walk(&sub, depth - 1, out);
                }
            }
        }
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let mut out = Vec::new();
        for vendor in ["Cognosphere", "miHoYo"] {
            if let Ok(hyp) = hkcu.open_subkey(format!("Software\\{vendor}\\HYP")) {
                // Bilibili nests the game five keys down: standalone\14_0\hk4e_cn\<id>\hk4e_cn.
                walk(&hyp, 5, &mut out);
            }
        }
        out
    }

    pub fn legacy_launcher() -> Vec<PathBuf> {
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        let mut out = Vec::new();
        for name in ["Genshin Impact", "原神"] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let path =
                    format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{name}");
                let Ok(key) = hklm.open_subkey_with_flags(path, KEY_READ | view) else {
                    continue;
                };
                let Ok(launcher) = key.get_value::<String, _>("InstallPath") else {
                    continue;
                };
                let launcher = clean(launcher);
                if let Ok(ini) = std::fs::read_to_string(launcher.join("config.ini")) {
                    let game = ini
                        .lines()
                        .find_map(|l| l.trim().strip_prefix("game_install_path="));
                    out.extend(game.map(|g| clean(g.to_string())));
                }
                out.push(launcher.join("Genshin Impact Game"));
            }
        }
        out
    }

    pub fn epic() -> Vec<PathBuf> {
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| "C:\\ProgramData".into());
        let dir = program_data.join("Epic\\EpicGamesLauncher\\Data\\Manifests");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(item) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let genshin = item["AppName"] == "41869934302e4b8cafac2d3c0e7c293d"
                || item["DisplayName"]
                    .as_str()
                    .is_some_and(|n| n.contains("Genshin"));
            if let (true, Some(loc)) = (genshin, item["InstallLocation"].as_str()) {
                out.extend(with_game_subdirs(clean(loc.to_string())));
            }
        }
        out
    }

    /// The game logs its own data folder path, e.g. `D:/Games/Genshin Impact game/GenshinImpact_Data/`.
    pub fn unity_log() -> Vec<PathBuf> {
        let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for name in ["Genshin Impact", "原神"] {
            let log = profile
                .join("AppData\\LocalLow\\miHoYo")
                .join(name)
                .join("output_log.txt");
            let Ok(bytes) = std::fs::read(log) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            out.extend(super::game_dir_in_log(&text).map(|dir| clean(dir.to_string())));
        }
        out
    }

    pub fn drive_scan() -> Vec<PathBuf> {
        const RELATIVE: [&str; 9] = [
            "Program Files\\HoYoPlay\\games\\Genshin Impact game",
            "HoYoPlay\\games\\Genshin Impact game",
            "Games\\HoYoPlay\\games\\Genshin Impact game",
            "Program Files\\Genshin Impact\\Genshin Impact game",
            "Program Files\\Genshin Impact\\games\\Genshin Impact game",
            "Genshin Impact\\Genshin Impact game",
            "Program Files\\Epic Games\\GenshinImpact\\games\\Genshin Impact game",
            "Epic Games\\GenshinImpact\\games\\Genshin Impact game",
            "Program Files\\miHoYo Launcher\\games\\Genshin Impact Game",
        ];
        let mut out = Vec::new();
        for letter in b'C'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", letter as char));
            if root.is_dir() {
                out.extend(RELATIVE.iter().map(|r| root.join(r)));
            }
        }
        out
    }
}

#[cfg(not(windows))]
mod linux {
    use std::path::PathBuf;

    use super::{Candidate, Source, real_prefix, with_game_subdirs};
    use crate::paths::{home, local_data};

    pub fn twintail() -> Vec<Candidate> {
        let dbs = [
            local_data().join("twintaillauncher/storage.db"),
            home().join(".var/app/app.twintaillauncher.ttl/data/twintaillauncher/storage.db"),
        ];
        let mut out = Vec::new();
        for db in dbs.iter().filter(|db| db.is_file()) {
            let Ok(conn) = rusqlite::Connection::open_with_flags(
                db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ) else {
                continue;
            };
            let sql = "SELECT i.directory, i.runner_prefix_path FROM install i \
                       JOIN manifest m ON m.id = i.manifest_id WHERE m.filename LIKE 'hk4e%'";
            let Ok(mut stmt) = conn.prepare(sql) else {
                continue;
            };
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            });
            for (dir, prefix) in rows.into_iter().flatten().flatten() {
                // Twintail stores the compatdata folder for Proton, the prefix itself for Wine.
                let prefix = prefix.and_then(|p| real_prefix(p.into()));
                out.push(Candidate {
                    game_dir: dir.into(),
                    source: Source::Twintail,
                    wine_prefix: prefix,
                    flatpak_app: super::flatpak_app(db),
                });
            }
        }
        out
    }

    pub fn anime_game_launcher() -> Vec<Candidate> {
        let dirs = [
            std::env::var_os("LAUNCHER_FOLDER").map(PathBuf::from),
            Some(local_data().join("anime-game-launcher")),
            Some(
                home()
                    .join(".var/app/moe.launcher.an-anime-game-launcher/data/anime-game-launcher"),
            ),
        ];
        let mut out = Vec::new();
        for dir in dirs.into_iter().flatten() {
            let Ok(text) = std::fs::read_to_string(dir.join("config.json")) else {
                continue;
            };
            let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let prefix = json["game"]["wine"]["prefix"]
                .as_str()
                .and_then(|p| real_prefix(p.into()));
            for region in ["global", "china"] {
                if let Some(path) = json["game"]["path"][region].as_str() {
                    out.push(Candidate {
                        game_dir: path.into(),
                        source: Source::AnimeGameLauncher,
                        wine_prefix: prefix.clone(),
                        flatpak_app: super::flatpak_app(&dir),
                    });
                }
            }
        }
        out
    }

    pub fn steam() -> Vec<Candidate> {
        let roots = [
            local_data().join("Steam"),
            home().join(".steam/steam"),
            home().join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ];
        let mut out = Vec::new();
        for root in roots.iter().filter(|r| r.is_dir()) {
            let Ok(users) = std::fs::read_dir(root.join("userdata")) else {
                continue;
            };
            for user in users.flatten() {
                let Ok(bytes) = std::fs::read(user.path().join("config/shortcuts.vdf")) else {
                    continue;
                };
                for (appid, exe) in shortcuts(&bytes) {
                    let exe = PathBuf::from(exe.trim_matches('"'));
                    let Some(dir) = exe.parent() else { continue };
                    let prefix = real_prefix(root.join(format!("steamapps/compatdata/{appid}")));
                    for game_dir in with_game_subdirs(dir.to_path_buf()) {
                        out.push(Candidate {
                            game_dir,
                            source: Source::Steam,
                            wine_prefix: prefix.clone(),
                            flatpak_app: super::flatpak_app(root),
                        });
                    }
                }
            }
        }
        out
    }

    /// (appid, Exe) of each non-Steam shortcut that points at the game or its launcher.
    pub(super) fn shortcuts(buf: &[u8]) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        let mut pos = 0;
        let Some(root) = parse_map(buf, &mut pos) else {
            return out;
        };
        for (_, entry) in root
            .into_iter()
            .filter_map(|(k, v)| match v {
                Val::Map(m) if k.eq_ignore_ascii_case("shortcuts") => Some(m),
                _ => None,
            })
            .flatten()
        {
            let Val::Map(fields) = entry else { continue };
            let get = |name: &str| {
                fields
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            };
            let (Some(Val::Int(appid)), Some(Val::Str(exe))) = (get("appid"), get("exe")) else {
                continue;
            };
            let lower = exe.to_ascii_lowercase();
            if lower.contains("genshin") || lower.contains("yuanshen") || lower.contains("hoyoplay")
            {
                out.push((*appid, exe.clone()));
            }
        }
        out
    }

    #[derive(Debug)]
    enum Val {
        Map(Vec<(String, Val)>),
        Str(String),
        Int(u32),
    }

    fn cstr(buf: &[u8], pos: &mut usize) -> Option<String> {
        let len = buf.get(*pos..)?.iter().position(|&b| b == 0)?;
        let s = String::from_utf8_lossy(&buf[*pos..*pos + len]).into_owned();
        *pos += len + 1;
        Some(s)
    }

    fn parse_map(buf: &[u8], pos: &mut usize) -> Option<Vec<(String, Val)>> {
        let mut out = Vec::new();
        loop {
            // Real files drop the root map's end byte, so EOF closes it.
            let Some(&kind) = buf.get(*pos) else {
                return Some(out);
            };
            *pos += 1;
            if kind == 0x08 {
                return Some(out);
            }
            let key = cstr(buf, pos)?;
            let val = match kind {
                0x00 => Val::Map(parse_map(buf, pos)?),
                0x01 => Val::Str(cstr(buf, pos)?),
                0x02 => {
                    let raw = buf.get(*pos..*pos + 4)?;
                    *pos += 4;
                    Val::Int(u32::from_le_bytes(raw.try_into().ok()?))
                }
                _ => return None,
            };
            out.push((key, val));
        }
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    fn game_folder(name: &str, exe: &str, ini: Option<&str>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("osi-region-{name}-{}", std::process::id()));
        let data = exe.replace(".exe", "_Data");
        std::fs::create_dir_all(dir.join(data)).unwrap();
        std::fs::write(dir.join(exe), b"").unwrap();
        if let Some(ini) = ini {
            std::fs::write(dir.join("config.ini"), ini).unwrap();
        }
        dir
    }

    #[test]
    fn region_reads_the_exe_then_config_ini() {
        let cases = [
            ("global", "GenshinImpact.exe", None, Region::Global),
            (
                "cn",
                "YuanShen.exe",
                Some("[General]\nchannel=1\ncps=mihoyo\nsub_channel=1\n"),
                Region::China,
            ),
            ("cn-bare", "YuanShen.exe", None, Region::China),
            (
                "bili",
                "YuanShen.exe",
                Some("[General]\nchannel=14\ncps=bilibili\n"),
                Region::Bilibili,
            ),
            (
                "bili-cps",
                "YuanShen.exe",
                Some("\u{feff}[General]\r\ncps = bilibili\r\n"),
                Region::Bilibili,
            ),
            (
                "bili-case",
                "YuanShen.exe",
                Some("[General]\ncps=Bilibili\n"),
                Region::Bilibili,
            ),
            (
                "bili-channel",
                "YuanShen.exe",
                Some("\u{feff}[general]\r\nchannel=14\r\n"),
                Region::Bilibili,
            ),
            (
                "other-section",
                "YuanShen.exe",
                Some("[Other]\ncps=bilibili\n"),
                Region::China,
            ),
            (
                "left-general",
                "YuanShen.exe",
                Some("[General]\n[Other]\ncps=bilibili\n"),
                Region::China,
            ),
        ];
        for (name, exe, ini, expected) in cases {
            let dir = game_folder(name, exe, ini);
            assert_eq!(region(&dir), Some(expected), "{name}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn region_reads_config_ini_past_a_bad_byte() {
        let dir = game_folder("bad-byte", "YuanShen.exe", None);
        std::fs::write(
            dir.join("config.ini"),
            b"[General]\nname=\xff\ncps=bilibili\n",
        )
        .unwrap();
        assert_eq!(region(&dir), Some(Region::Bilibili));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn region_keeps_an_install_with_an_unreadable_config_ini() {
        let dir = game_folder("ini-dir", "YuanShen.exe", None);
        std::fs::create_dir(dir.join("config.ini")).unwrap();
        assert_eq!(region(&dir), Some(Region::China));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn region_needs_a_game_folder() {
        let dir = std::env::temp_dir().join(format!("osi-region-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(region(&dir), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn flatpak_ids_are_reverse_dns() {
        for ok in [
            "app.twintaillauncher.ttl",
            "com.valvesoftware.Steam",
            "a.b.c-d_e",
        ] {
            assert!(is_flatpak_id(ok), "{ok}");
        }
        for bad in [
            "", "a", "a.b", "a..b", ".a.b", "a.b.", "-a.b.c", "a.b.c d", "a.b/c", "..", "a.b.c:d",
        ] {
            assert!(!is_flatpak_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn flatpak_app_is_the_folder_under_var_app() {
        let var_app = Path::new("/h/.var/app");
        let app = |p: &str| flatpak_app_in(Path::new(p), var_app);
        let ttl = Some("app.twintaillauncher.ttl".to_string());
        assert_eq!(
            app("/h/.var/app/app.twintaillauncher.ttl/data/twintaillauncher/storage.db"),
            ttl
        );
        assert_eq!(app("/h/.var/app/app.twintaillauncher.ttl"), ttl);
        assert_eq!(app("/h/.var/app"), None);
        assert_eq!(app("/h/.var/application/x/y"), None);
        assert_eq!(app("/h/.local/share/twintaillauncher/storage.db"), None);
    }

    #[test]
    fn flatpak_app_rejects_what_isnt_an_app_folder() {
        let var_app = Path::new("/h/.var/app");
        let app = |p: &str| flatpak_app_in(Path::new(p), var_app);
        assert_eq!(app("/h/.var/app/../x/y"), None);
        assert_eq!(app("/h/.var/app/a.b.c/../../../etc"), None);
        assert_eq!(app("/h/.var/app/notanid/x"), None);
        assert_eq!(app("/h/.var/app/a.b/x"), None);
        assert_eq!(app("/h/.var/app/--user.x.y/x"), None);
    }

    #[test]
    fn flatpak_app_needs_a_home() {
        let game = Path::new(".var/app/a.b.c/data/game");
        assert_eq!(flatpak_app_of(game, Path::new("")), None);
    }

    #[cfg(unix)]
    #[test]
    fn flatpak_app_follows_a_symlinked_home() {
        let root = std::env::temp_dir().join(format!("osi-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("var-home");
        let game = real.join(".var/app/a.b.c/data/game");
        std::fs::create_dir_all(&game).unwrap();
        let link = root.join("home");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let id = Some("a.b.c".to_string());
        // The launcher's db says /home, HOME says /var/home, and the other way round.
        assert_eq!(
            flatpak_app_of(&link.join(".var/app/a.b.c/data/game"), &real),
            id
        );
        assert_eq!(flatpak_app_of(&game, &link), id);
        assert_eq!(flatpak_app_of(&root.join("elsewhere"), &real), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_launcher_holding_a_folder_gets_the_grant() {
        let dir = Path::new("/nope/game");
        let candidate = |game: &str, app: Option<&str>| Candidate {
            game_dir: game.into(),
            source: Source::Twintail,
            wine_prefix: None,
            flatpak_app: app.map(String::from),
        };
        let apps = flatpak_apps_among(
            vec![
                candidate("/nope/game", Some("a.b.c")),
                candidate("/nope/game", None),
                candidate("/nope/game", Some("x.y.z")),
                candidate("/nope/game", Some("a.b.c")),
                candidate("/nope/other", Some("o.t.h")),
            ],
            dir,
            Some("x.y.z".into()),
        );
        assert_eq!(apps, ["a.b.c", "x.y.z"]);
        assert!(flatpak_apps_among(Vec::new(), dir, None).is_empty());
        let own = flatpak_apps_among(Vec::new(), dir, Some("o.w.n".into()));
        assert_eq!(own, ["o.w.n"]);
    }

    #[test]
    fn parses_binary_shortcuts() {
        let mut b = vec![0x00];
        b.extend(b"shortcuts\0");
        b.push(0x00);
        b.extend(b"0\0");
        b.push(0x02);
        b.extend(b"appid\0");
        b.extend(3_000_000_001u32.to_le_bytes());
        b.push(0x01);
        b.extend(b"Exe\0\"/games/Genshin Impact game/GenshinImpact.exe\"\0");
        b.extend([0x08, 0x08]);
        let found = linux::shortcuts(&b);
        assert_eq!(
            found,
            vec![(
                3_000_000_001,
                "\"/games/Genshin Impact game/GenshinImpact.exe\"".into()
            )]
        );
    }

    #[test]
    fn prefix_from_drive_c_needs_a_real_prefix() {
        let root = std::env::temp_dir().join(format!("osi-pfx-{}", std::process::id()));
        let game = root.join("pfx/drive_c/Games/Genshin");
        std::fs::create_dir_all(&game).unwrap();
        assert_eq!(prefix_from_drive_c(&game), None);
        std::fs::write(root.join("pfx/user.reg"), "").unwrap();
        assert_eq!(prefix_from_drive_c(&game), Some(root.join("pfx")));
        assert_eq!(real_prefix(root.clone()), Some(root.join("pfx")));
        assert_eq!(real_prefix(root.join("pfx")), Some(root.join("pfx")));
        assert_eq!(real_prefix(root.join("pfx/drive_c")), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_duplicate_folder_fills_in_the_wine_prefix() {
        let root = std::env::temp_dir().join(format!("osi-dedupe-{}", std::process::id()));
        let game = root.join("game");
        std::fs::create_dir_all(game.join("GenshinImpact_Data")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        let candidate = |source, wine_prefix| Candidate {
            game_dir: game.clone(),
            source,
            wine_prefix,
            flatpak_app: None,
        };

        let found = dedupe(vec![
            candidate(Source::Steam, None),
            candidate(Source::Twintail, Some(root.join("pfx"))),
        ]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source, Source::Steam);
        assert_eq!(found[0].wine_prefix, Some(root.join("pfx")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unity_log_path_keeps_spaces() {
        let log = "noise\n[Subsystems] Discovering subsystems at path D:/My Games/Genshin Impact game/GenshinImpact_Data/UnitySubsystems\n";
        assert_eq!(
            game_dir_in_log(log),
            Some("D:/My Games/Genshin Impact game")
        );
        assert_eq!(game_dir_in_log("path é:/x/GenshinImpact_Data"), None);
    }
}
