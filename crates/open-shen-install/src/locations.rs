use std::path::PathBuf;

pub use imp::{read, remove, write};

/// Where an install is, as written for YS Compass and the offline client.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Locations {
    pub install_dir: PathBuf,
    pub user_dir: PathBuf,
    pub game_dir: Option<PathBuf>,
    pub version: String,
}

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};

    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::types::ToRegValue;

    use super::Locations;
    use crate::Error;

    const KEY: &str = "Software\\Open Shen";

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    fn set(key: &RegKey, name: &'static str, value: &impl ToRegValue) -> Result<(), Error> {
        key.set_value(name, value)
            .map_err(|source| Error::SetValue { name, source })
    }

    pub fn write(loc: &Locations, _wine_prefix: Option<&Path>) -> Result<(), Error> {
        let (key, _) = hkcu().create_subkey(KEY).map_err(Error::CreateKey)?;
        set(&key, "InstallDir", &loc.install_dir.as_os_str())?;
        set(&key, "UserDir", &loc.user_dir.as_os_str())?;
        match &loc.game_dir {
            Some(dir) => set(&key, "GameDir", &dir.as_os_str())?,
            None => {
                let _ = key.delete_value("GameDir");
            }
        }
        set(&key, "Version", &loc.version)?;
        Ok(())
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

    use super::Locations;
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

    /// `/home/a/b` -> `Z:\home\a\b`, the path the game sees under Wine.
    pub(super) fn wine_path(path: &Path) -> String {
        format!("Z:{}", path.display()).replace('/', "\\")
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
        if !text.starts_with("WINE REGISTRY") {
            return Err(Error::NotWineRegistry(file.to_path_buf()));
        }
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
        if let Some(section) = section {
            if !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str(section);
        }
        let tmp = file.with_extension("reg.open-shen");
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, file).map_err(fs_error("write", file))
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
    fn wine_path_maps_to_z_drive() {
        assert_eq!(imp::wine_path(Path::new("/home/u/x")), "Z:\\home\\u\\x");
    }
}
