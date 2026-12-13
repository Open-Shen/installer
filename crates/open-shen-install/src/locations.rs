use std::path::{Path, PathBuf};

pub use imp::{read, read_server, remove, remove_server, server_needs_admin, write, write_server};

use crate::error::{Error, fs_error};

/// Where an install is, as written for YS Compass and the offline client.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Locations {
    pub install_dir: PathBuf,
    pub user_dir: PathBuf,
    pub game_dir: Option<PathBuf>,
    pub version: String,
}

/// HKLM values the offline client trusts to start the server, so only an admin can change them.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub exe: PathBuf,
    pub sha256: String,
    pub user_dir: PathBuf,
}

/// Does `exe` name `install_dir`'s server? Windows paths ignore case.
fn names_server(exe: &Path, install_dir: &Path) -> bool {
    let server = crate::paths::server_exe(install_dir);
    if cfg!(windows) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(exe) == lower(&server)
    } else {
        exe == server
    }
}

/// The values with `ServerSha256` of `install_dir`'s server now, if they name it and it changed.
pub fn rehashed(install_dir: &Path, wine_prefix: Option<&Path>) -> Result<Option<Server>, Error> {
    let Some(live) = read_server(wine_prefix).filter(|s| names_server(&s.exe, install_dir)) else {
        return Ok(None);
    };
    let exe = crate::paths::server_exe(install_dir);
    let sha256 = crate::astrolabe::sha256_file(&exe).map_err(fs_error("read", &exe))?;
    Ok((live.sha256 != sha256).then_some(Server { sha256, ..live }))
}

impl Server {
    /// Hashes the server exe in `install_dir` as it is now, so call it after the download.
    pub fn hash(install_dir: &Path, user_dir: &Path) -> Result<Self, Error> {
        let exe = crate::paths::server_exe(install_dir);
        let sha256 = crate::astrolabe::sha256_file(&exe).map_err(fs_error("read", &exe))?;
        Ok(Self {
            exe,
            sha256,
            user_dir: user_dir.to_path_buf(),
        })
    }
}

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};

    use std::io::ErrorKind::NotFound;

    use winreg::RegKey;
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_CREATE_SUB_KEY, KEY_READ,
        KEY_SET_VALUE, KEY_WOW64_64KEY,
    };
    use winreg::types::ToRegValue;

    use super::{Locations, Server, names_server};
    use crate::Error;

    const KEY: &str = "Software\\Open Shen";
    const SERVER_VALUES: [&str; 3] = ["ServerPath", "ServerSha256", "UserDir"];

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    fn hklm() -> RegKey {
        RegKey::predef(HKEY_LOCAL_MACHINE)
    }

    fn set(
        key: &RegKey,
        hive: &'static str,
        name: &'static str,
        value: &impl ToRegValue,
    ) -> Result<(), Error> {
        key.set_value(name, value)
            .map_err(|source| Error::SetValue { hive, name, source })
    }

    pub fn write(loc: &Locations, _wine_prefix: Option<&Path>) -> Result<(), Error> {
        let (key, _) = hkcu()
            .create_subkey(KEY)
            .map_err(|source| Error::CreateKey {
                hive: "HKCU",
                source,
            })?;
        set(&key, "HKCU", "InstallDir", &loc.install_dir.as_os_str())?;
        set(&key, "HKCU", "UserDir", &loc.user_dir.as_os_str())?;
        match &loc.game_dir {
            Some(dir) => set(&key, "HKCU", "GameDir", &dir.as_os_str())?,
            None => {
                let _ = key.delete_value("GameDir");
            }
        }
        set(&key, "HKCU", "Version", &loc.version)?;
        Ok(())
    }

    /// The values the offline client trusts now, from the 64-bit view.
    pub fn read_server(_wine_prefix: Option<&Path>) -> Option<Server> {
        let key = hklm()
            .open_subkey_with_flags(KEY, KEY_READ | KEY_WOW64_64KEY)
            .ok()?;
        let [path, sha, user] = SERVER_VALUES;
        let get = |name: &str| key.get_value::<String, _>(name).ok();
        Some(Server {
            exe: get(path)?.into(),
            sha256: get(sha).unwrap_or_default(),
            user_dir: get(user).unwrap_or_default().into(),
        })
    }

    fn points_into(install_dir: &Path) -> bool {
        read_server(None).is_some_and(|s| names_server(&s.exe, install_dir))
    }

    /// Needs admin unless the values already match. Always the 64-bit view, which the game reads.
    pub fn write_server(server: &Server, _wine_prefix: Option<&Path>) -> Result<(), Error> {
        if read_server(None).as_ref() == Some(server) {
            return Ok(());
        }
        let (key, _) = hklm()
            .create_subkey_with_flags(KEY, KEY_ALL_ACCESS | KEY_WOW64_64KEY)
            .map_err(|source| Error::CreateKey {
                hive: "HKLM",
                source,
            })?;
        let [path, sha, user] = SERVER_VALUES;
        set(&key, "HKLM", path, &server.exe.as_os_str())?;
        set(&key, "HKLM", sha, &server.sha256)?;
        if !server.user_dir.as_os_str().is_empty() {
            set(&key, "HKLM", user, &server.user_dir.as_os_str())?;
        }
        Ok(())
    }

    /// Drops the values while they point into `install_dir`, then the key once it's empty.
    pub fn remove_server(install_dir: &Path, _wine_prefix: Option<&Path>) -> Result<(), Error> {
        if !points_into(install_dir) {
            return Ok(());
        }
        let key = match hklm().open_subkey_with_flags(KEY, KEY_ALL_ACCESS | KEY_WOW64_64KEY) {
            Err(e) if e.kind() == NotFound => return Ok(()),
            r => r?,
        };
        for name in SERVER_VALUES {
            match key.delete_value(name) {
                Err(e) if e.kind() != NotFound => return Err(e.into()),
                _ => {}
            }
        }
        let info = key.query_info()?;
        drop(key);
        if info.values == 0 && info.sub_keys == 0 {
            match hklm().delete_subkey_with_flags(KEY, KEY_WOW64_64KEY) {
                Err(e) if e.kind() != NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Does writing `want` (None: dropping `install_dir`'s values) change HKLM and need UAC?
    pub fn server_needs_admin(want: Option<&Server>, install_dir: &Path) -> bool {
        let change = match want {
            Some(server) => read_server(None).as_ref() != Some(server),
            None => points_into(install_dir),
        };
        let writable = match hklm().open_subkey_with_flags(KEY, KEY_SET_VALUE | KEY_WOW64_64KEY) {
            Ok(_) => true,
            Err(e) if e.kind() == NotFound => hklm()
                .open_subkey_with_flags("Software", KEY_CREATE_SUB_KEY | KEY_WOW64_64KEY)
                .is_ok(),
            Err(_) => false,
        };
        change && !writable
    }

    pub fn read() -> Option<Locations> {
        let key = hkcu().open_subkey(KEY).ok()?;
        let dir = |name: &str| key.get_value::<String, _>(name).ok().map(PathBuf::from);
        Some(Locations {
            install_dir: dir("InstallDir")?,
            user_dir: dir("UserDir").unwrap_or_default(),
            game_dir: dir("GameDir"),
            version: key.get_value("Version").unwrap_or_default(),
        })
    }

    pub fn remove(_wine_prefix: Option<&Path>) -> Result<(), Error> {
        match hkcu().delete_subkey_all(KEY) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    use super::{Locations, Server, names_server};
    use crate::error::{Error, fs_error};
    use crate::paths;

    /// Linux stand-in for HKCU\Software\Open Shen.
    fn locations_file() -> PathBuf {
        paths::roaming_data().join("open-shen").join("install.toml")
    }

    pub fn write(loc: &Locations, wine_prefix: Option<&Path>) -> Result<(), Error> {
        let file = locations_file();
        std::fs::create_dir_all(file.parent().expect("has parent"))?;
        std::fs::write(&file, toml::to_string(loc)?).map_err(fs_error("write", &file))?;
        if let Some(prefix) = wine_prefix {
            write_wine_keys(prefix, loc)?;
        }
        Ok(())
    }

    pub fn read() -> Option<Locations> {
        toml::from_str(&std::fs::read_to_string(locations_file()).ok()?).ok()
    }

    pub fn remove(wine_prefix: Option<&Path>) -> Result<(), Error> {
        let file = locations_file();
        paths::remove_file_quiet(&file)?;
        let _ = std::fs::remove_dir(file.parent().expect("has parent"));
        if let Some(prefix) = wine_prefix {
            edit_reg(&prefix.join("user.reg"), None)?;
        }
        Ok(())
    }

    /// Wine keeps HKLM in system.reg, where `Software` is the 64-bit view the game reads.
    pub fn write_server(server: &Server, wine_prefix: Option<&Path>) -> Result<(), Error> {
        let Some(prefix) = wine_prefix else {
            return Ok(());
        };
        let mut values = vec![
            ("ServerPath", wine_path(&server.exe)),
            ("ServerSha256", server.sha256.clone()),
        ];
        // Empty only when read back from values that had none.
        if !server.user_dir.as_os_str().is_empty() {
            values.push(("UserDir", wine_path(&server.user_dir)));
        }
        edit_reg(&prefix.join("system.reg"), Some(&reg_section(&values)))
    }

    /// The values in the prefix's system.reg, with `Z:\` paths mapped back to Unix ones.
    pub fn read_server(wine_prefix: Option<&Path>) -> Option<Server> {
        parse_server(&std::fs::read_to_string(wine_prefix?.join("system.reg")).ok()?)
    }

    pub(super) fn parse_server(text: &str) -> Option<Server> {
        let values = reg_values(text);
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        Some(Server {
            exe: unix_path(get("ServerPath")?),
            sha256: get("ServerSha256").unwrap_or_default().into(),
            user_dir: get("UserDir").map(unix_path).unwrap_or_default(),
        })
    }

    /// Drops the values only while they point at the server in `install_dir`.
    pub fn remove_server(install_dir: &Path, wine_prefix: Option<&Path>) -> Result<(), Error> {
        let Some(prefix) = wine_prefix else {
            return Ok(());
        };
        let file = prefix.join("system.reg");
        match std::fs::read_to_string(&file) {
            Ok(text) if parse_server(&text).is_some_and(|s| names_server(&s.exe, install_dir)) => {
                edit_reg(&file, None)
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fs_error("read", &file)(e)),
            _ => Ok(()),
        }
    }

    /// Wine has no UAC, and the prefix belongs to the user anyway.
    pub fn server_needs_admin(_want: Option<&Server>, _install_dir: &Path) -> bool {
        false
    }

    /// `/home/a/b` -> `Z:\home\a\b`, the path the game sees under Wine; `C:\x` stays as is.
    pub(super) fn wine_path(path: &Path) -> String {
        let path = path.display().to_string();
        match path.as_bytes() {
            [drive, b':', ..] if drive.is_ascii_alphabetic() => path,
            _ => format!("Z:{path}").replace('/', "\\"),
        }
    }

    /// The reverse of `wine_path`; a path on another drive is kept as written.
    fn unix_path(path: &str) -> PathBuf {
        match path.strip_prefix("Z:").or_else(|| path.strip_prefix("z:")) {
            Some(rest) => rest.replace('\\', "/").into(),
            None => path.into(),
        }
    }

    /// The `"name"="value"` lines of our section, unescaped.
    fn reg_values(text: &str) -> Vec<(String, String)> {
        let mut inside = false;
        let mut values = Vec::new();
        for line in text.lines() {
            if line.starts_with('[') {
                inside = line
                    .to_ascii_lowercase()
                    .starts_with("[software\\\\open shen]");
            } else if inside
                && let Some((name, value)) = line.split_once("\"=\"")
                && let (Some(name), Some(value)) = (name.strip_prefix('"'), value.strip_suffix('"'))
            {
                values.push((name.to_owned(), reg_unescape(value)));
            }
        }
        values
    }

    /// Undoes Wine's .reg string escapes, as wineserver's `parse_strW` reads them.
    fn reg_unescape(s: &str) -> String {
        let mut units = Vec::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            let c = match chars.next_if(|_| c == '\\') {
                None => c,
                Some(e @ '0'..='7') => {
                    units.push(digits(&mut chars, 8, 2, e as u16 - u16::from(b'0')));
                    continue;
                }
                Some('x') if chars.peek().is_some_and(char::is_ascii_hexdigit) => {
                    units.push(digits(&mut chars, 16, 4, 0));
                    continue;
                }
                Some('a') => '\x07',
                Some('b') => '\x08',
                Some('e') => '\x1b',
                Some('f') => '\x0c',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('v') => '\x0b',
                Some(other) => other,
            };
            units.extend(c.encode_utf16(&mut [0; 2]).iter());
        }
        String::from_utf16_lossy(&units)
    }

    /// Up to `max` more digits of an escape, onto `value`.
    fn digits(
        chars: &mut std::iter::Peekable<std::str::Chars>,
        radix: u32,
        max: usize,
        mut value: u16,
    ) -> u16 {
        for _ in 0..max {
            let Some(d) = chars.next_if(|c| c.is_digit(radix)) else {
                break;
            };
            value = value * radix as u16 + d.to_digit(radix).expect("checked") as u16;
        }
        value
    }

    /// user.reg string escaping: backslash and quote escaped, non-ASCII as 4-digit \x units.
    fn reg_escape(s: &str) -> String {
        let mut out = String::new();
        for unit in s.encode_utf16() {
            match unit {
                0x5c => out.push_str("\\\\"),
                0x22 => out.push_str("\\\""),
                0x20..=0x7e => out.push(unit as u8 as char),
                _ => out.push_str(&format!("\\x{unit:04x}")),
            }
        }
        out
    }

    /// Writes our keys into the prefix's user.reg, replacing any earlier copy.
    pub(super) fn write_wine_keys(prefix: &Path, loc: &Locations) -> Result<(), Error> {
        let mut values = vec![
            ("InstallDir", wine_path(&loc.install_dir)),
            ("UserDir", wine_path(&loc.user_dir)),
            ("Version", loc.version.clone()),
        ];
        if let Some(game) = &loc.game_dir {
            values.push(("GameDir", wine_path(game)));
        }
        edit_reg(&prefix.join("user.reg"), Some(&reg_section(&values)))
    }

    /// Our `Software\Open Shen` section of a Wine .reg file, holding `values`.
    fn reg_section(values: &[(&str, String)]) -> String {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut section = format!("[Software\\\\Open Shen] {stamp}\n");
        for (name, value) in values {
            section.push_str(&format!("\"{name}\"=\"{}\"\n", reg_escape(value)));
        }
        section
    }

    /// Drops our section from a Wine .reg file and appends `section` if given.
    // ponytail: edits the file directly; a running wineserver rewrites it on exit and drops this.
    pub(super) fn edit_reg(file: &Path, section: Option<&str>) -> Result<(), Error> {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && section.is_none() => {
                return Ok(());
            }
            Err(e) => return Err(fs_error("read", file)(e)),
        };
        let mut out = String::with_capacity(text.len());
        let mut skipping = false;
        for line in text.split_inclusive('\n') {
            if line.starts_with('[') {
                skipping = line
                    .to_ascii_lowercase()
                    .starts_with("[software\\\\open shen]");
            }
            if !skipping {
                out.push_str(line);
            }
        }
        if section.is_none() && out.len() == text.len() {
            return Ok(());
        }
        if !text.starts_with("WINE REGISTRY") {
            return Err(Error::NotWineRegistry(file.to_path_buf()));
        }
        if let Some(section) = section {
            if !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str(section);
        }
        let tmp = paths::write_temp(
            |n| file.with_extension(format!("reg.open-shen-{n}")),
            |tmp| std::io::Write::write_all(&mut std::fs::File::create_new(tmp)?, out.as_bytes()),
        )?;
        let result = std::fs::rename(&tmp, file).map_err(fs_error("write", file));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn user_reg_section_is_replaced_not_duplicated() {
        let prefix = std::env::temp_dir().join(format!("osi-reg-{}", std::process::id()));
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(
            prefix.join("user.reg"),
            "WINE REGISTRY Version 2\n\n[Software\\\\Wine] 1\n\"A\"=\"b\"\n\n[Software\\\\Open Shen] 1\n\"Old\"=\"x\"\n",
        )
        .unwrap();
        let loc = Locations {
            install_dir: "/home/u/Open \"Shen\"".into(),
            user_dir: "/home/u/données".into(),
            game_dir: None,
            version: "1".into(),
        };
        imp::write_wine_keys(&prefix, &loc).unwrap();
        imp::write_wine_keys(&prefix, &loc).unwrap();
        let text = std::fs::read_to_string(prefix.join("user.reg")).unwrap();
        assert_eq!(text.matches("[Software\\\\Open Shen]").count(), 1);
        assert!(!text.contains("Old"));
        assert!(text.contains("[Software\\\\Wine] 1\n\"A\"=\"b\""));
        assert!(
            text.contains(r#""InstallDir"="Z:\\home\\u\\Open \"Shen\"""#),
            "{text}"
        );
        assert!(text.contains(r#"donn\x00e9es"#), "{text}");
        imp::edit_reg(&prefix.join("user.reg"), None).unwrap();
        assert!(
            !std::fs::read_to_string(prefix.join("user.reg"))
                .unwrap()
                .contains("Open Shen")
        );
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn system_reg_gets_the_server_values_and_user_reg_is_left_alone() {
        let root = std::env::temp_dir().join(format!("osi-sysreg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (prefix, install) = (root.join("pfx"), root.join("install"));
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        let user_reg =
            "WINE REGISTRY Version 2\n\n[Software\\\\Open Shen] 1\n\"InstallDir\"=\"x\"\n";
        std::fs::write(prefix.join("user.reg"), user_reg).unwrap();
        std::fs::write(
            prefix.join("system.reg"),
            "WINE REGISTRY Version 2\n\n[Software\\\\Classes] 1\n\"A\"=\"b\"\n",
        )
        .unwrap();
        std::fs::write(crate::paths::server_exe(&install), b"abc").unwrap();

        let server = Server::hash(&install, &root.join("data")).unwrap();
        assert_eq!(
            server.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        write_server(&server, Some(&prefix)).unwrap();
        write_server(&server, Some(&prefix)).unwrap();
        let text = std::fs::read_to_string(prefix.join("system.reg")).unwrap();
        let reg_path = |p: &Path| imp::wine_path(p).replace('\\', "\\\\");
        assert_eq!(text.matches("[Software\\\\Open Shen]").count(), 1, "{text}");
        assert!(
            text.contains("[Software\\\\Classes] 1\n\"A\"=\"b\""),
            "{text}"
        );
        let exe = reg_path(&install.join("open-shen"));
        assert!(
            text.contains(&format!("\"ServerPath\"=\"{exe}\"")),
            "{text}"
        );
        assert!(text.contains(&format!("\"ServerSha256\"=\"{}\"", server.sha256)));
        let data = reg_path(&root.join("data"));
        assert!(text.contains(&format!("\"UserDir\"=\"{data}\"")), "{text}");
        let user_reg_now = || std::fs::read_to_string(prefix.join("user.reg")).unwrap();
        assert_eq!(user_reg_now(), user_reg);

        remove_server(&root.join("other"), Some(&prefix)).unwrap();
        let text = std::fs::read_to_string(prefix.join("system.reg")).unwrap();
        assert!(text.contains("ServerSha256"), "{text}");
        remove_server(&install, Some(&prefix)).unwrap();
        let text = std::fs::read_to_string(prefix.join("system.reg")).unwrap();
        assert!(
            !text.contains("Open Shen") && text.contains("Classes"),
            "{text}"
        );
        assert_eq!(user_reg_now(), user_reg);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dropping_an_absent_section_leaves_the_file_alone() {
        let root = std::env::temp_dir().join(format!("osi-noreg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("system.reg");
        std::fs::write(&file, "not a registry file\n").unwrap();
        imp::edit_reg(&file, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "not a registry file\n"
        );
        let names: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, ["system.reg"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn server_values_read_back_as_written() {
        let root = std::env::temp_dir().join(format!("osi-readsrv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (prefix, install) = (root.join("pfx"), root.join("Open \"Shen\" données"));
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        assert_eq!(read_server(Some(&prefix)), None);
        std::fs::write(prefix.join("system.reg"), "WINE REGISTRY Version 2\n").unwrap();
        assert_eq!(read_server(Some(&prefix)), None);
        std::fs::write(crate::paths::server_exe(&install), b"abc").unwrap();
        let server = Server::hash(&install, &root.join("data")).unwrap();
        write_server(&server, Some(&prefix)).unwrap();
        assert_eq!(read_server(Some(&prefix)), Some(server));
        assert_eq!(read_server(None), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn server_values_survive_wineserver_rewriting_them() {
        let root = std::env::temp_dir().join(format!("osi-winesrv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let text = "WINE REGISTRY Version 2\n\n[Software\\\\Open Shen] 1733900000\n#time=1db\n\
                    \"ServerPath\"=\"Z:\\\\home\\\\\\xe9\\\\open-shen\"\n\
                    \"UserDir\"=\"Z:\\\\home\\\\\\x00e9a\"\n\n\
                    [Software\\\\Other] 1\n\"ServerSha256\"=\"no\"\n";
        std::fs::write(root.join("system.reg"), text).unwrap();
        let want = Server {
            exe: "/home/é/open-shen".into(),
            sha256: String::new(),
            user_dir: "/home/éa".into(),
        };
        assert_eq!(read_server(Some(&root)), Some(want));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reg_strings_unescape_the_way_wine_reads_them() {
        let text = "WINE REGISTRY Version 2\n\n[Software\\\\Open Shen] 1\n\
                    \"ServerPath\"=\"Z:\\\\a\\\"b\\x41\\x00e9d\\n\\101\\xz\\t\"\n";
        let server = imp::parse_server(text).unwrap();
        assert_eq!(server.exe, Path::new("/a\"bAéd\nAxz\t"));
    }

    #[test]
    fn server_values_are_dropped_however_wine_escaped_them() {
        let root = std::env::temp_dir().join(format!("osi-dropesc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let text = "WINE REGISTRY Version 2\n\n[Software\\\\Open Shen] 1\n\
                    \"ServerPath\"=\"Z:\\\\d\\xe9\\\\open-shen\"\n";
        std::fs::write(root.join("system.reg"), text).unwrap();
        remove_server(Path::new("/d\u{e9}"), Some(&root)).unwrap();
        let left = std::fs::read_to_string(root.join("system.reg")).unwrap();
        assert!(!left.contains("Open Shen"), "{left}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wine_path_maps_to_z_drive() {
        assert_eq!(imp::wine_path(Path::new("/home/u/x")), "Z:\\home\\u\\x");
        assert_eq!(imp::wine_path(Path::new("C:\\x")), "C:\\x");
    }

    #[test]
    fn rewritten_values_keep_a_drive_path_and_a_missing_user_dir() {
        let root = std::env::temp_dir().join(format!("osi-rewrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for user_dir in ["\"UserDir\"=\"C:\\\\x\"\n", ""] {
            let text = format!(
                "WINE REGISTRY Version 2\n\n[Software\\\\Open Shen] 1\n\
                 \"ServerPath\"=\"Z:\\\\x\\\\open-shen\"\n{user_dir}"
            );
            std::fs::write(root.join("system.reg"), text).unwrap();
            let server = read_server(Some(&root)).unwrap();
            write_server(&server, Some(&root)).unwrap();
            let text = std::fs::read_to_string(root.join("system.reg")).unwrap();
            assert!(text.contains(user_dir), "{text}");
            assert_eq!(text.contains("UserDir"), !user_dir.is_empty(), "{text}");
            assert_eq!(read_server(Some(&root)), Some(server));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
