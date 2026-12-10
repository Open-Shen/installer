use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, fs_error};
use crate::{locations, paths};

/// What a finished install leaves in `installer-state.toml`, read back by repair and uninstall.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub installer_version: String,
    pub config: Config,
    /// Hash of the Astrolabe.dll we put in the game; anything else there is the game's own.
    pub client_sha256: Option<String>,
    pub wine_prefix: Option<PathBuf>,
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
