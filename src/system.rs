use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// Where an install is, as written for YS Compass and the offline client.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Locations {
    pub install_dir: PathBuf,
    pub user_dir: PathBuf,
    pub game_dir: Option<PathBuf>,
    pub version: String,
}

pub fn remove_file_quiet(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

pub fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub use imp::*;

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result, bail};
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    use super::Locations;
    use crate::paths;

    const KEY: &str = "Software\\Open Shen";
    const UNINSTALL_KEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Open Shen";

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    pub fn write_locations(loc: &Locations, _wine_prefix: Option<&Path>) -> Result<()> {
        let (key, _) = hkcu()
            .create_subkey(KEY)
            .context("create HKCU\\Software\\Open Shen")?;
        key.set_value("InstallDir", &loc.install_dir.as_os_str())?;
        key.set_value("UserDir", &loc.user_dir.as_os_str())?;
        match &loc.game_dir {
            Some(dir) => key.set_value("GameDir", &dir.as_os_str())?,
            None => {
                let _ = key.delete_value("GameDir");
            }
        }
        key.set_value("Version", &loc.version)?;
        Ok(())
    }

    pub fn read_locations() -> Option<Locations> {
        let key = hkcu().open_subkey(KEY).ok()?;
        let dir = |name: &str| key.get_value::<String, _>(name).ok().map(PathBuf::from);
        Some(Locations {
            install_dir: dir("InstallDir")?,
            user_dir: dir("UserDir").unwrap_or_default(),
            game_dir: dir("GameDir"),
            version: key.get_value("Version").unwrap_or_default(),
        })
    }

    pub fn remove_locations(_wine_prefix: Option<&Path>) -> Result<()> {
        match hkcu().delete_subkey_all(KEY) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn shortcut_path() -> PathBuf {
        paths::roaming_data().join("Microsoft\\Windows\\Start Menu\\Programs\\YS Compass.lnk")
    }

    pub fn create_shortcut(compass: &Path) -> Result<()> {
        let mut link = mslnk::ShellLink::new(compass).context("build YS Compass shortcut")?;
        link.set_working_dir(compass.parent().map(|p| p.display().to_string()));
        link.set_name(Some("YS Compass".into()));
        link.create_lnk(shortcut_path())
            .context("write Start Menu shortcut")?;
        Ok(())
    }

    pub fn remove_shortcut() -> Result<()> {
        super::remove_file_quiet(&shortcut_path())
    }

    pub fn add_to_programs(installer: &Path, install_dir: &Path) -> Result<()> {
        let (key, _) = hkcu()
            .create_subkey(UNINSTALL_KEY)
            .context("create uninstall entry")?;
        let exe = format!("\"{}\"", installer.display());
        key.set_value("DisplayName", &"Open Shen")?;
        key.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"))?;
        key.set_value("Publisher", &"Open Shen")?;
        key.set_value("DisplayIcon", &installer.as_os_str())?;
        key.set_value("InstallLocation", &install_dir.as_os_str())?;
        key.set_value("UninstallString", &format!("{exe} uninstall --gui"))?;
        key.set_value("QuietUninstallString", &format!("{exe} uninstall"))?;
        key.set_value("ModifyPath", &exe)?;
        key.set_value("NoRepair", &1u32)?;
        Ok(())
    }

    pub fn remove_from_programs() -> Result<()> {
        match hkcu().delete_subkey_all(UNINSTALL_KEY) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    }

    /// Runs this exe with `args` through a UAC prompt and waits for its exit code.
    pub fn run_elevated(args: &[&str]) -> Result<u32> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, INFINITE, WaitForSingleObject,
        };
        use windows_sys::Win32::UI::Shell::{
            SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let exe = std::env::current_exe()?;
        let params = args
            .iter()
            .map(|a| format!("\"{}\"", a.trim_end_matches('\\')))
            .collect::<Vec<_>>()
            .join(" ");
        let (verb, file, params) = (
            wide("runas"),
            wide(&exe.display().to_string()),
            wide(&params),
        );
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: info is fully initialised and the wide strings outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            bail!(
                "administrator permission was refused: {}",
                std::io::Error::last_os_error()
            );
        }
        let mut code = 1u32;
        // SAFETY: hProcess is valid because SEE_MASK_NOCLOSEPROCESS was set and the call succeeded.
        unsafe {
            WaitForSingleObject(info.hProcess, INFINITE);
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
        }
        Ok(code)
    }

    /// The "open" verb, since the game's manifest asks for admin and CreateProcess won't prompt.
    pub fn launch_game(exe: &Path, _prefix: Option<&Path>) -> Result<()> {
        use windows_sys::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let dir = exe.parent().unwrap_or(exe);
        let (verb, file, dir) = (
            wide("open"),
            wide(&exe.display().to_string()),
            wide(&dir.display().to_string()),
        );
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpDirectory = dir.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        // SAFETY: info is fully initialised and the wide strings outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            bail!("{}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Windows can't delete a running exe, so a detached PowerShell finishes once we exit.
    pub fn delete_after_exit(exe: &Path, dir: &Path) -> Result<()> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;

        let script = format!(
            "Wait-Process -Id {} -ErrorAction SilentlyContinue; Remove-Item -LiteralPath $env:OSI_EXE -Force; \
             if (-not (Get-ChildItem -LiteralPath $env:OSI_DIR -Force)) {{ Remove-Item -LiteralPath $env:OSI_DIR -Force }}",
            std::process::id(),
        );
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .env("OSI_EXE", exe)
            .env("OSI_DIR", dir)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .context("schedule removal of the installer")?;
        Ok(())
    }

    pub fn attach_console() {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: plain Win32 call; failure just means no parent console.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result, bail};

    use super::Locations;
    use crate::paths;

    /// Linux stand-in for HKCU\Software\Open Shen.
    pub fn locations_file() -> PathBuf {
        paths::roaming_data().join("open-shen").join("install.toml")
    }

    pub fn write_locations(loc: &Locations, wine_prefix: Option<&Path>) -> Result<()> {
        let file = locations_file();
        std::fs::create_dir_all(file.parent().expect("has parent"))?;
        std::fs::write(&file, toml::to_string(loc)?)
            .with_context(|| format!("write {}", file.display()))?;
        if let Some(prefix) = wine_prefix {
            write_wine_keys(prefix, loc)?;
        }
        Ok(())
    }

    pub fn read_locations() -> Option<Locations> {
        toml::from_str(&std::fs::read_to_string(locations_file()).ok()?).ok()
    }

    pub fn remove_locations(wine_prefix: Option<&Path>) -> Result<()> {
        let file = locations_file();
        super::remove_file_quiet(&file)?;
        let _ = std::fs::remove_dir(file.parent().expect("has parent"));
        if let Some(prefix) = wine_prefix {
            edit_user_reg(prefix, None)?;
        }
        Ok(())
    }

    /// `/home/a/b` -> `Z:\home\a\b`, the path the game sees under Wine.
    pub fn wine_path(path: &Path) -> String {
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

    pub(super) fn write_wine_keys(prefix: &Path, loc: &Locations) -> Result<()> {
        let mut values = vec![
            ("InstallDir", wine_path(&loc.install_dir)),
            ("UserDir", wine_path(&loc.user_dir)),
            ("Version", loc.version.clone()),
        ];
        if let Some(game) = &loc.game_dir {
            values.push(("GameDir", wine_path(game)));
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut section = format!("[Software\\\\Open Shen] {stamp}\n");
        for (name, value) in values {
            section.push_str(&format!("\"{name}\"=\"{}\"\n", reg_escape(&value)));
        }
        edit_user_reg(prefix, Some(&section))
    }

    /// Drops our section from user.reg and appends `section` if given.
    // ponytail: edits the file directly; a running wineserver rewrites it on exit and drops this.
    pub(super) fn edit_user_reg(prefix: &Path, section: Option<&str>) -> Result<()> {
        let file = prefix.join("user.reg");
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && section.is_none() => {
                return Ok(());
            }
            Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
        };
        if !text.starts_with("WINE REGISTRY") {
            bail!("{} is not a Wine registry file", file.display());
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
        std::fs::rename(&tmp, &file).with_context(|| format!("write {}", file.display()))
    }

    fn desktop_entry() -> PathBuf {
        paths::local_data()
            .join("applications")
            .join("ys-compass.desktop")
    }

    pub(super) fn desktop_entry_text(compass: &Path) -> String {
        let quoted = compass
            .display()
            .to_string()
            .replace('\\', "\\\\\\\\")
            .replace('"', "\\\\\"")
            .replace('`', "\\\\`")
            .replace('$', "\\\\$")
            .replace('%', "%%");
        format!(
            "[Desktop Entry]\nType=Application\nName=YS Compass\nComment=Launcher for Open Shen\n\
             Exec=\"{quoted}\"\nPath={}\nTerminal=false\nCategories=Game;\n",
            compass.parent().unwrap_or(Path::new("/")).display()
        )
    }

    pub fn create_shortcut(compass: &Path) -> Result<()> {
        let file = desktop_entry();
        std::fs::create_dir_all(file.parent().expect("has parent"))?;
        std::fs::write(&file, desktop_entry_text(compass))
            .with_context(|| format!("write {}", file.display()))
    }

    pub fn remove_shortcut() -> Result<()> {
        super::remove_file_quiet(&desktop_entry())
    }

    pub fn add_to_programs(_installer: &Path, _install_dir: &Path) -> Result<()> {
        Ok(())
    }

    pub fn remove_from_programs() -> Result<()> {
        Ok(())
    }

    pub fn run_elevated(_args: &[&str]) -> Result<u32> {
        bail!(
            "no permission to change the game folder; run the installer as a user who can write to it"
        )
    }

    /// Plain wine in the game's prefix; launchers with their own runner may set up more.
    pub fn launch_game(exe: &Path, prefix: Option<&Path>) -> Result<()> {
        let prefix = prefix.context("the game's Wine prefix is unknown")?;
        std::process::Command::new("wine")
            .arg(exe)
            .current_dir(exe.parent().unwrap_or(exe))
            .env("WINEPREFIX", prefix)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("start wine")?;
        Ok(())
    }

    pub fn delete_after_exit(exe: &Path, dir: &Path) -> Result<()> {
        super::remove_file_quiet(exe)?;
        let _ = std::fs::remove_dir(dir);
        Ok(())
    }

    pub fn attach_console() {}
}

#[cfg(all(test, not(windows)))]
mod tests {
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
        imp::edit_user_reg(&prefix, None).unwrap();
        assert!(
            !std::fs::read_to_string(prefix.join("user.reg"))
                .unwrap()
                .contains("Open Shen")
        );
        std::fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn desktop_exec_escapes_field_codes() {
        let text = imp::desktop_entry_text(Path::new("/games/100%/ys-compass"));
        assert!(
            text.contains("Exec=\"/games/100%%/ys-compass\"\n"),
            "{text}"
        );
    }

    #[test]
    fn wine_path_maps_to_z_drive() {
        assert_eq!(imp::wine_path(Path::new("/home/u/x")), "Z:\\home\\u\\x");
    }
}
