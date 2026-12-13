use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths;

pub const DEFAULT_AUTOPATCH: &str = "https://autopatch.openshen.net";
pub const LATEST: &str = "latest";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Edition {
    #[default]
    Offline,
    Patch,
}

impl Edition {
    pub fn as_str(self) -> &'static str {
        match self {
            Edition::Offline => "offline",
            Edition::Patch => "patch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    ServerOnly,
    ClientOnly,
    LauncherOnly,
    #[default]
    Custom,
}

impl Preset {
    pub const ALL: [Preset; 4] = [
        Preset::ServerOnly,
        Preset::ClientOnly,
        Preset::LauncherOnly,
        Preset::Custom,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Preset::ServerOnly => "Host a server",
            Preset::ClientOnly => "Join a server",
            Preset::LauncherOnly => "Compass only",
            Preset::Custom => "Custom",
        }
    }

    /// (patch_game, install_server, install_launcher), or None for Custom.
    fn components(self) -> Option<(bool, bool, bool)> {
        match self {
            Preset::ServerOnly => Some((false, true, true)),
            Preset::ClientOnly => Some((true, false, true)),
            Preset::LauncherOnly => Some((false, false, true)),
            Preset::Custom => None,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Preset::ServerOnly => {
                "Installs the Open Shen server, its resources and YS Compass. The game is not touched."
            }
            Preset::ClientOnly => {
                "Patches the game to join a server someone else hosts, and installs YS Compass."
            }
            Preset::LauncherOnly => "Installs YS Compass, the launcher for managing Open Shen.",
            Preset::Custom => "Choose every option yourself. Starts from the recommended setup.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Versions {
    pub bin: String,
    pub client: String,
    pub compass: String,
    pub resources: String,
    pub gm: String,
}

impl Default for Versions {
    fn default() -> Self {
        Self {
            bin: LATEST.into(),
            client: LATEST.into(),
            compass: LATEST.into(),
            resources: LATEST.into(),
            gm: LATEST.into(),
        }
    }
}

/// Every installer option; also the TOML schema for `--config`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub preset: Preset,
    /// Folder holding GenshinImpact.exe or YuanShen.exe. None = auto-detect.
    pub game_dir: Option<PathBuf>,
    pub install_dir: PathBuf,
    pub user_dir: PathBuf,
    pub patch_game: bool,
    pub edition: Edition,
    /// Should the GM panel be chainloaded by the patch?
    pub gm_panel: bool,
    pub install_server: bool,
    /// None = Open Shen Resources from autopatch.
    pub resources_url: Option<String>,
    pub install_launcher: bool,
    pub copy_installer: bool,
    pub add_to_programs: bool,
    pub shortcut: bool,
    pub registry: bool,
    /// Uninstall only: also delete user_dir.
    pub purge_user_data: bool,
    /// Linux only: Wine prefix that gets the registry keys. None = auto-detect.
    pub wine_prefix: Option<PathBuf>,
    pub versions: Versions,
    pub autopatch_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            preset: Preset::Custom,
            game_dir: None,
            install_dir: paths::default_install_dir(),
            user_dir: paths::default_user_dir(),
            patch_game: true,
            edition: Edition::Offline,
            gm_panel: true,
            install_server: true,
            resources_url: None,
            install_launcher: paths::compass_platform().is_some(),
            copy_installer: true,
            add_to_programs: cfg!(windows),
            shortcut: true,
            registry: true,
            purge_user_data: false,
            wine_prefix: None,
            versions: Versions::default(),
            autopatch_url: DEFAULT_AUTOPATCH.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opt {
    PatchGame,
    Edition,
    EditionOffline,
    GmPanel,
    InstallServer,
    Resources,
    InstallLauncher,
    CopyInstaller,
    AddToPrograms,
    Shortcut,
    Registry,
}

const REQ_PATCH: &str = "Requires 'Patch the game'";
const REQ_SERVER: &str = "Requires 'Install the server'";
const REQ_LAUNCHER: &str = "Requires 'Install launcher'";
const REQ_REGISTRY: &str = "Requires 'Save install locations'";
const REQ_UNINSTALLER: &str = "Requires 'Keep the uninstaller'";

impl Config {
    pub fn for_preset(preset: Preset) -> Self {
        Config {
            preset,
            ..Config::default()
        }
        .normalized()
    }

    /// Why `opt` can't be changed right now, or None if it can.
    pub fn locked(&self, opt: Opt) -> Option<&'static str> {
        let preset_fixed = self.preset != Preset::Custom;
        match opt {
            Opt::PatchGame | Opt::InstallServer if preset_fixed => Some("Set by the preset"),
            Opt::InstallLauncher if preset_fixed => Some("Set by the preset"),
            Opt::InstallLauncher if paths::compass_platform().is_none() => {
                Some("YS Compass has no build for this platform")
            }
            Opt::Edition | Opt::GmPanel if !self.patch_game => Some(REQ_PATCH),
            Opt::EditionOffline if self.preset == Preset::ClientOnly => Some(REQ_SERVER),
            Opt::EditionOffline if !self.patch_game => Some(REQ_PATCH),
            Opt::EditionOffline if !self.install_server => Some(REQ_SERVER),
            Opt::EditionOffline if !self.registry => Some(REQ_REGISTRY),
            Opt::Resources if !self.install_server => Some(REQ_SERVER),
            Opt::Shortcut if !self.install_launcher => Some(REQ_LAUNCHER),
            Opt::CopyInstaller if !self.registry => Some(REQ_REGISTRY),
            Opt::AddToPrograms if !cfg!(windows) => Some("Windows only"),
            Opt::AddToPrograms if !self.registry => Some(REQ_REGISTRY),
            Opt::AddToPrograms if !self.copy_installer => Some(REQ_UNINSTALLER),
            _ => None,
        }
    }

    /// Forces every locked option to the only value it can hold.
    pub fn normalized(mut self) -> Self {
        if let Some((patch, server, launcher)) = self.preset.components() {
            (self.patch_game, self.install_server, self.install_launcher) =
                (patch, server, launcher);
        }
        if self.locked(Opt::InstallLauncher).is_some() && paths::compass_platform().is_none() {
            self.install_launcher = false;
        }
        if self.locked(Opt::EditionOffline).is_some() && self.edition == Edition::Offline {
            self.edition = Edition::Patch;
        }
        if self.locked(Opt::GmPanel).is_some() {
            self.gm_panel = false;
        }
        if self.locked(Opt::Shortcut).is_some() {
            self.shortcut = false;
        }
        if self.locked(Opt::CopyInstaller).is_some() {
            self.copy_installer = false;
        }
        if self.locked(Opt::AddToPrograms).is_some() {
            self.add_to_programs = false;
        }
        self
    }

    /// Blocking problems that need the user before install can start.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.patch_game && !self.install_server && !self.install_launcher {
            out.push("Choose at least one thing to install.".into());
        }
        if self.patch_game {
            match &self.game_dir {
                None => out.push("Select the game's GenshinImpact.exe or YuanShen.exe.".into()),
                Some(dir) if paths::game_data_dir(dir).is_none() => out.push(format!(
                    "{} doesn't contain GenshinImpact.exe or YuanShen.exe.",
                    dir.display()
                )),
                _ => {}
            }
        }
        let game = self.game_dir.as_deref().filter(|_| self.patch_game);
        if self.install_dir.as_os_str().is_empty() {
            out.push("Choose a folder for Open Shen.".into());
        } else if game.is_some_and(|g| overlaps(&self.install_dir, g)) {
            out.push("The install folder and the game folder must be separate folders.".into());
        } else if self.install_server && overlaps(&self.install_dir, &self.user_dir) {
            out.push("The install folder and the data folder must be separate folders.".into());
        } else if let Err(e) = paths::check_writable(&self.install_dir) {
            out.push(format!(
                "Can't write to {}: {e}",
                self.install_dir.display()
            ));
        } else if !paths::state_file(&self.install_dir).is_file()
            && !only_has(&self.install_dir, paths::is_ours)
        {
            out.push(format!(
                "{} already has other files in it. Choose an empty folder or the existing Open Shen folder.",
                self.install_dir.display()
            ));
        }
        if self.install_server {
            if self.user_dir.as_os_str().is_empty() {
                out.push("Choose a folder for the server data.".into());
            } else if game.is_some_and(|g| overlaps(&self.user_dir, g)) {
                out.push("The data folder and the game folder must be separate folders.".into());
            } else if let Err(e) = paths::check_writable(&self.user_dir) {
                out.push(format!("Can't write to {}: {e}", self.user_dir.display()));
            } else if !(only_has(&self.user_dir, |n| {
                matches!(n, "resources.part" | "resources.zip.part")
            }) || paths::is_data_dir(&self.user_dir))
            {
                out.push(format!(
                    "{} already has other files in it. Choose an empty folder or the existing data folder.",
                    self.user_dir.display()
                ));
            }
            if let Some(url) = &self.resources_url
                && !(url.starts_with("https://") || url.starts_with("http://"))
            {
                out.push("The resources link must start with https:// or http://.".into());
            }
        }
        out
    }
}

/// True when one folder is the other or sits inside it.
fn overlaps(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        if cfg!(windows) {
            PathBuf::from(p.to_string_lossy().to_lowercase())
        } else {
            p
        }
    };
    let nested = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
    // absolute() keeps `..` on Unix; canonicalize resolves it when both exist.
    nested(&norm(a), &norm(b))
        || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if nested(&a, &b))
}

/// True when `dir` is missing or every entry in it passes `allowed`.
fn only_has(dir: &Path, allowed: impl Fn(&str) -> bool) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    entries
        .flatten()
        .all(|e| e.file_name().to_str().is_some_and(&allowed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_full_offline_install() {
        let c = Config::default().normalized();
        assert!(c.patch_game && c.install_server && c.registry && c.copy_installer);
        assert_eq!(c.edition, Edition::Offline);
        assert_eq!(c.add_to_programs, cfg!(windows));
    }

    #[test]
    fn no_registry_forbids_offline_and_uninstaller() {
        let c = Config {
            registry: false,
            ..Config::default()
        }
        .normalized();
        assert_eq!(c.edition, Edition::Patch);
        assert!(!c.copy_installer && !c.add_to_programs);
    }

    #[test]
    fn programs_entry_needs_copied_installer() {
        let c = Config {
            copy_installer: false,
            ..Config::default()
        }
        .normalized();
        assert!(!c.add_to_programs);
    }

    #[test]
    fn client_only_never_offline() {
        let c = Config::for_preset(Preset::ClientOnly);
        assert!(c.patch_game && !c.install_server);
        assert_eq!(c.install_launcher, paths::compass_platform().is_some());
        assert_eq!(c.edition, Edition::Patch);
        assert!(c.locked(Opt::EditionOffline).is_some());
        assert!(c.locked(Opt::Resources).is_some());
    }

    #[test]
    fn server_only_does_not_need_game() {
        let root = scratch("server-only");
        let c = Config {
            user_dir: root.join("data"),
            install_dir: root.join("install"),
            ..Config::for_preset(Preset::ServerOnly)
        };
        assert!(!c.patch_game && c.install_server);
        assert!(c.locked(Opt::Edition).is_some());
        assert!(c.problems().is_empty(), "{:?}", c.problems());
    }

    #[test]
    fn launcher_off_disables_shortcut() {
        let c = Config {
            install_launcher: false,
            ..Config::default()
        }
        .normalized();
        assert!(!c.shortcut);
    }

    #[test]
    fn nothing_selected_is_a_problem() {
        let c = Config {
            patch_game: false,
            install_server: false,
            install_launcher: false,
            install_dir: scratch("nothing").join("install"),
            ..Config::default()
        };
        assert_eq!(c.problems().len(), 1);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("osi-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folders_must_not_overlap_or_hold_foreign_files() {
        let root = scratch("folders");
        let base = Config {
            install_dir: root.join("install"),
            user_dir: root.join("data"),
            game_dir: Some(root.join("game")),
            ..Config::default()
        };
        let ok = |c: &Config| c.problems().iter().all(|p| p.contains("GenshinImpact.exe"));
        assert!(ok(&base), "{:?}", base.problems());
        assert!(!ok(&Config {
            install_dir: root.join("game/sub"),
            ..base.clone()
        }));
        assert!(!ok(&Config {
            install_dir: root.clone(),
            ..base.clone()
        }));
        assert!(!ok(&Config {
            user_dir: root.join("install"),
            ..base.clone()
        }));
        assert!(!ok(&Config {
            install_dir: PathBuf::new(),
            ..base.clone()
        }));

        std::fs::create_dir_all(root.join("install")).unwrap();
        std::fs::write(root.join("install/open-shen.part"), b"").unwrap();
        assert!(ok(&base), "a failed install must stay retryable");
        std::fs::write(root.join("install/notes.txt"), b"").unwrap();
        assert!(!ok(&base));
        std::fs::write(paths::state_file(&root.join("install")), b"").unwrap();
        assert!(ok(&base));

        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/resources.part"), b"").unwrap();
        assert!(ok(&base), "a killed download must stay retryable");
        std::fs::write(root.join("data/resources.zip.part"), b"").unwrap();
        assert!(ok(&base), "a killed download must stay retryable");
        std::fs::write(root.join("data/save.dat"), b"").unwrap();
        assert!(!ok(&base));
        std::fs::write(root.join("data/resources.zip"), b"").unwrap();
        assert!(!ok(&base), "resources.zip alone doesn't make a folder ours");
        std::fs::write(root.join("data").join(paths::DATA_MARKER), b"").unwrap();
        assert!(ok(&base));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dot_dot_paths_still_overlap() {
        let root = scratch("dotdot");
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::create_dir_all(root.join("game")).unwrap();
        assert!(overlaps(&root.join("x/../game"), &root.join("game")));
        assert!(!overlaps(&root.join("x"), &root.join("game")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preset_from_toml_forces_its_components() {
        let c: Config = toml::from_str("preset = \"server-only\"\npatch_game = true\n").unwrap();
        let c = c.normalized();
        assert!(!c.patch_game && c.install_server);
        assert_eq!(c.install_launcher, paths::compass_platform().is_some());
    }

    #[test]
    fn toml_round_trips_and_defaults_fill_in() {
        let c: Config =
            toml::from_str("edition = \"patch\"\n[versions]\nbin = \"0.4.0\"\n").unwrap();
        assert_eq!(c.edition, Edition::Patch);
        assert_eq!(c.versions.bin, "0.4.0");
        assert_eq!(c.versions.client, LATEST);
        let back: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }
}
