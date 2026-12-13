use std::ffi::OsString;
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use open_shen_install::detect;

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

/// Quotes `arg` so `CommandLineToArgvW` reads it back unchanged.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn quote_arg(arg: &str) -> String {
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            // Backslashes only escape when a quote follows, so double them and escape it.
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// The `flatpak override` that applies `flag` (`--filesystem=`...) to `dirs` for `app`.
fn flatpak_override_args(app: &str, flag: &str, dirs: &[&Path]) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["override", "--user"].map(Into::into).into();
    for dir in dirs {
        let mut arg = OsString::from(flag);
        arg.push(dir);
        args.push(arg);
    }
    args.push(app.into());
    args
}

/// `args` as one line a user can paste into a shell.
fn shell_line(program: &str, args: &[OsString]) -> String {
    let mut line = program.to_string();
    for arg in args {
        let arg = arg.to_string_lossy();
        let plain = arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_.=-:+@%,".contains(c));
        line.push(' ');
        if plain {
            line.push_str(&arg);
        } else {
            line.push_str(&format!("'{}'", arg.replace('\'', "'\\''")));
        }
    }
    line
}

/// Paths flatpak reserves for its own runtime.
const FLATPAK_RESERVED: [&str; 10] = [
    "/app", "/bin", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/sbin", "/usr",
];

/// Why flatpak can't take `dir` as a `--filesystem` value.
fn flatpak_refuses(dir: &Path) -> Option<&'static str> {
    if dir.to_string_lossy().contains(':') {
        Some("it reads everything after a ':' as a mode suffix, so use a folder without one")
    } else if FLATPAK_RESERVED.iter().any(|r| dir.starts_with(r)) {
        Some("it reserves that location, so use a folder outside /usr, /etc and /app")
    } else {
        None
    }
}

/// Does flatpak know `app`? Err when `flatpak` itself can't be run.
fn flatpak_knows(app: &str) -> Result<bool> {
    let out = std::process::Command::new("flatpak")
        .args(["info", app])
        .output()
        .map_err(|e| {
            anyhow!(
                "Flatpak isn't installed or isn't visible from here ({e}), so the {app} \
                 folder in ~/.var/app looks like a leftover of a removed launcher. \
                 Nothing was granted"
            )
        })?;
    Ok(out.status.success())
}

fn flatpak_override(app: &str, flag: &str, dirs: &[&Path]) -> Result<()> {
    if !detect::is_flatpak_id(app) {
        bail!("'{app}' isn't a Flatpak app id");
    }
    let args = flatpak_override_args(app, flag, dirs);
    let out = std::process::Command::new("flatpak").args(&args).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("{} ({})", stderr.trim(), out.status);
    }
    Ok(())
}

/// Lets a Flatpak launcher see `dirs`, which its sandbox hides by default.
pub fn grant_flatpak_access(app: &str, dirs: &[&Path]) -> Result<()> {
    if !detect::is_flatpak_id(app) {
        bail!("'{app}' isn't a Flatpak app id");
    }
    if let Some((dir, why)) = dirs
        .iter()
        .find_map(|d| flatpak_refuses(d).map(|why| (d, why)))
    {
        bail!(
            "Flatpak can't be given {} ({why}), so {app} can't see it",
            dir.display()
        );
    }
    let manual = shell_line(
        "flatpak",
        &flatpak_override_args(app, "--filesystem=", dirs),
    );
    if !flatpak_knows(app)? {
        bail!(
            "Flatpak has no app called {app}, so its folder in ~/.var/app looks like a \
             leftover. If the launcher really is a Flatpak, run this yourself: {manual}"
        );
    }
    flatpak_override(app, "--filesystem=", dirs)
        .map_err(|e| anyhow!("{e}. Run this yourself: {manual}"))
}

/// Takes back what `grant_flatpak_access` gave `app`.
pub fn revoke_flatpak_access(app: &str, dirs: &[&Path]) -> Result<()> {
    if !detect::is_flatpak_id(app) {
        bail!("'{app}' isn't a Flatpak app id");
    }
    let dirs: Vec<&Path> = dirs
        .iter()
        .copied()
        .filter(|d| flatpak_refuses(d).is_none())
        .collect();
    if dirs.is_empty() || !flatpak_knows(app)? {
        return Ok(());
    }
    flatpak_override(app, "--nofilesystem=", &dirs)
}

pub use imp::*;

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result, bail};
    use open_shen_install::paths;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    const UNINSTALL_KEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Open Shen";

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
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
        Ok(paths::remove_file_quiet(&shortcut_path())?)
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
            .map(|a| super::quote_arg(a))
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
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        // Retried for 30 s, since antivirus or Explorer can hold the exe after we exit.
        let script = format!(
            "Wait-Process -Id {} -ErrorAction SilentlyContinue; \
             foreach ($i in 1..60) {{ try {{ Remove-Item -LiteralPath $env:OSI_EXE -Force -ErrorAction Stop; break }} \
             catch {{ if ($i -eq 60) {{ $_ | Out-File -LiteralPath $env:OSI_LOG }} else {{ Start-Sleep -Milliseconds 500 }} }} }}; \
             if (-not (Get-ChildItem -LiteralPath $env:OSI_DIR -Force)) {{ Remove-Item -LiteralPath $env:OSI_DIR -Force }}",
            std::process::id(),
        );
        let spawn = |flags| {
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
                .env(
                    "OSI_LOG",
                    std::env::temp_dir().join("open-shen-installer-cleanup.log"),
                )
                // Our own folder would be its working folder, and Windows won't delete that.
                .current_dir(std::env::temp_dir())
                .creation_flags(flags)
                .spawn()
        };
        // Out of our job, so a launcher that kills our children on exit can't take it too.
        spawn(CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| spawn(CREATE_NO_WINDOW | DETACHED_PROCESS))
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
    use open_shen_install::paths;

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
        Ok(paths::remove_file_quiet(&desktop_entry())?)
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
        paths::remove_file_quiet(exe)?;
        let _ = std::fs::remove_dir(dir);
        Ok(())
    }

    pub fn attach_console() {}
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn quoted_args_keep_quotes_and_backslashes() {
        let cases = [
            ("", r#""""#),
            ("a b", r#""a b""#),
            (r"D:\", r#""D:\\""#),
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"x" --server=y"#, r#""x\" --server=y""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"a\\b", r#""a\\b""#),
        ];
        for (arg, quoted) in cases {
            assert_eq!(quote_arg(arg), quoted, "{arg}");
        }
    }

    #[test]
    fn flatpak_override_is_one_filesystem_arg_per_folder() {
        let args = flatpak_override_args(
            "app.twintaillauncher.ttl",
            "--filesystem=",
            &[
                Path::new("/h/.local/share/Genshin Impact/open-shen"),
                Path::new("/d"),
            ],
        );
        assert_eq!(
            args,
            [
                "override",
                "--user",
                "--filesystem=/h/.local/share/Genshin Impact/open-shen",
                "--filesystem=/d",
                "app.twintaillauncher.ttl",
            ]
        );
    }

    #[test]
    fn shell_line_quotes_only_what_needs_it() {
        let args = ["--filesystem=/a b/it's", "--user"].map(OsString::from);
        assert_eq!(
            shell_line("flatpak", &args),
            r"flatpak '--filesystem=/a b/it'\''s' --user"
        );
    }

    #[test]
    fn flatpak_override_can_take_access_back() {
        let args = flatpak_override_args("a.b.c", "--nofilesystem=", &[Path::new("/d")]);
        assert_eq!(args, ["override", "--user", "--nofilesystem=/d", "a.b.c"]);
    }

    #[test]
    fn flatpak_refuses_what_it_would_misread() {
        let refuses = |p: &str| flatpak_refuses(Path::new(p)).is_some();
        assert!(refuses("/home/me/Games:2/open-shen"));
        assert!(refuses("/mnt/a:ro"));
        for reserved in [
            "/usr",
            "/usr/share/open-shen",
            "/etc",
            "/app",
            "/proc/1",
            "/lib64",
        ] {
            assert!(refuses(reserved), "{reserved}");
        }
        assert!(!refuses("/home/me/.local/share/Genshin Impact/open-shen"));
        assert!(!refuses("/usrx/open-shen") && !refuses("/mnt/etc"));
    }

    #[test]
    fn a_colon_folder_is_refused_before_any_command_is_built() {
        let bad = Path::new("/home/me/Games:2/open-shen");
        let err = grant_flatpak_access("app.twintaillauncher.ttl", &[bad, Path::new("/d")])
            .unwrap_err()
            .to_string();
        assert!(err.contains("':'") && err.contains("without"), "{err}");
        assert!(!err.contains("flatpak override"), "{err}");
    }

    #[test]
    fn grant_and_revoke_refuse_an_id_that_could_be_an_option() {
        for app in ["--user", "a.b", "a.b.c d", ""] {
            assert!(
                grant_flatpak_access(app, &[Path::new("/d")]).is_err(),
                "{app}"
            );
            assert!(
                revoke_flatpak_access(app, &[Path::new("/d")]).is_err(),
                "{app}"
            );
        }
    }

    #[test]
    fn an_app_flatpak_doesnt_know_is_never_overridden() {
        let app = "no.such.app.openshen";
        let err = grant_flatpak_access(app, &[Path::new("/d")]).unwrap_err();
        assert!(err.to_string().contains("leftover"), "{err}");
        // Ok when flatpak says it has no such app, Err when flatpak isn't there at all.
        if let Err(e) = revoke_flatpak_access(app, &[Path::new("/d")]) {
            assert!(e.to_string().contains("Nothing was granted"), "{e}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn shell_line_round_trips_through_sh() {
        let tricky = [
            "plain",
            "a b",
            "it's",
            "$HOME `id` $(id)",
            "semi;colon && pipe|",
            "new\nline",
            "back\\slash \"dq\"",
            "--filesystem=/x y/é",
            "*?[a]",
            "",
        ];
        let mut args = vec![OsString::from("%s\\0")];
        args.extend(tricky.map(OsString::from));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(shell_line("printf", &args))
            .output()
            .unwrap();
        assert!(out.status.success());
        let got: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        let want: Vec<&[u8]> = tricky.iter().map(|t| t.as_bytes()).collect();
        assert_eq!(&got[..want.len()], &want[..]);
    }

    #[test]
    fn desktop_exec_escapes_field_codes() {
        let text = imp::desktop_entry_text(Path::new("/games/100%/ys-compass"));
        assert!(
            text.contains("Exec=\"/games/100%%/ys-compass\"\n"),
            "{text}"
        );
    }
}
