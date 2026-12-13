use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, fs_error};
use crate::{locations, paths};

/// The Flatpak overrides an install made, so uninstall can take them back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlatpakGrant {
    pub apps: Vec<String>,
    pub dirs: Vec<PathBuf>,
}

/// What a finished install leaves in `installer-state.toml`, read back by repair and uninstall.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub installer_version: String,
    pub config: Config,
    /// Hash of the Astrolabe.dll we put in the game; anything else there is the game's own.
    pub client_sha256: Option<String>,
    /// Hash of the `open-shen.toml` we wrote; YS Compass owns a file that still matches it.
    pub server_config_sha256: Option<String>,
    pub wine_prefix: Option<PathBuf>,
    pub flatpak: FlatpakGrant,
}

pub fn read(install_dir: &Path) -> Option<State> {
    toml::from_str(&std::fs::read_to_string(paths::state_file(install_dir)).ok()?).ok()
}

pub fn write(state: &State) -> Result<(), Error> {
    let file = paths::state_file(&state.config.install_dir);
    let tmp = file.with_extension("toml.tmp");
    std::fs::write(&tmp, toml::to_string(state)?).map_err(fs_error("write", &tmp))?;
    std::fs::rename(&tmp, &file).map_err(fs_error("write", &file))
}

/// The existing install, found through the registry keys or the default folder.
pub fn find_installed() -> Option<State> {
    locations::read()
        .and_then(|loc| read(&loc.install_dir))
        .or_else(|| read(&paths::default_install_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_from_before_flatpak_grants_still_reads() {
        let old = "installer_version = \"0.1.0\"\nwine_prefix = \"/pfx\"\n";
        let state: State = toml::from_str(old).unwrap();
        assert_eq!(state.flatpak, FlatpakGrant::default());
        assert_eq!(state.wine_prefix, Some("/pfx".into()));
    }

    #[test]
    fn a_state_file_from_before_the_server_config_still_reads() {
        let old = "installer_version = \"0.2.5\"\nclient_sha256 = \"ab12\"\n";
        let state: State = toml::from_str(old).unwrap();
        assert_eq!(state.server_config_sha256, None);
        assert_eq!(state.client_sha256.as_deref(), Some("ab12"));
    }

    #[test]
    fn flatpak_grants_survive_a_round_trip() {
        let state = State {
            flatpak: FlatpakGrant {
                apps: vec!["a.b.c".into()],
                dirs: vec!["/x y/open-shen".into()],
            },
            ..State::default()
        };
        let back: State = toml::from_str(&toml::to_string(&state).unwrap()).unwrap();
        assert_eq!(back.flatpak, state.flatpak);
    }
}
