//! The GM panel, placed in the game folder and chainloaded by the client patch.

use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Value};

use crate::astrolabe::{copy_atomic, refuse_link_out};
use crate::error::{Error, fs_error};
use crate::paths;

/// Not Compass's `mods/gm_overlay.dll`: Compass deletes that one when it matches its own copy.
pub const ENTRY: &str = "mods/open-shen-gm.dll";

/// The patch reads its settings from beside the game executable.
const PATCH_CONFIG: &str = "config.toml";

/// Copies the panel into the game and lists it in the patch's `chainload`.
pub fn place(game: &Path, panel: &Path) -> Result<(), Error> {
    let config = game.join(PATCH_CONFIG);
    // Worked out before the copy, so a config we can't edit leaves no stray panel.
    let edited = edit_config(&config, true)?;
    let dest = game.join(ENTRY);
    let dir = dest.parent().expect("ENTRY sits in a folder");
    std::fs::create_dir_all(dir).map_err(fs_error("create", dir))?;
    refuse_link_out(game, dir)?;
    copy_atomic(panel, &dest)?;

    save_config(&config, edited)
}

/// Takes out the panel and its `chainload` entry, then `mods` if that left it empty.
pub fn remove(game: &Path) -> Result<(), Error> {
    let dest = game.join(ENTRY);
    let dir = dest.parent().expect("ENTRY sits in a folder");
    refuse_link_out(game, dir)?;
    let config = game.join(PATCH_CONFIG);
    let edited = edit_config(&config, false)?;
    save_config(&config, edited)?;
    paths::remove_file_quiet(&dest)?;
    // A linked `mods` is the user's, even when what it points at is empty.
    if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        let _ = std::fs::remove_dir(dir);
    }

    Ok(())
}

/// The config's new text, `None` if it stays as it is and empty if it should go.
fn edit_config(path: &Path, listed: bool) -> Result<Option<String>, Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !listed => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(fs_error("read", path)(e)),
    };
    // A config the user broke stays their problem unless it names our panel.
    if !listed && !text.to_ascii_lowercase().contains("open-shen-gm") {
        return Ok(None);
    }

    let mut edited = set_chainload(&text, listed).map_err(|e| match e {
        ChainloadError::Parse(source) => Error::PatchConfig {
            path: path.to_path_buf(),
            source,
        },
        ChainloadError::NotAList => Error::ChainloadNotAList(path.to_path_buf()),
    })?;
    // Nothing left but the list we added, so the file is ours to delete.
    if !listed && edited.split_whitespace().collect::<String>() == "chainload=[]" {
        edited.clear();
    }

    Ok((edited != text).then_some(edited))
}

fn save_config(path: &Path, edited: Option<String>) -> Result<(), Error> {
    match edited {
        Some(text) if text.is_empty() => paths::remove_file_quiet(path),
        Some(text) => write_atomic(path, &text),
        None => Ok(()),
    }
}

enum ChainloadError {
    Parse(toml_edit::TomlError),
    NotAList,
}

/// Adds or drops our entry, leaving comments and every other key as they were.
fn set_chainload(text: &str, listed: bool) -> Result<String, ChainloadError> {
    let mut document: DocumentMut = text.parse().map_err(ChainloadError::Parse)?;
    if !listed && !document.contains_key("chainload") {
        return Ok(text.to_owned());
    }

    let list = document
        .entry("chainload")
        .or_insert_with(|| Item::Value(Value::Array(Array::new())))
        .as_array_mut()
        .ok_or(ChainloadError::NotAList)?;
    // The patch runs on Windows, so case and slash direction don't tell two paths apart.
    let ours = |value: &Value| {
        value
            .as_str()
            .is_some_and(|path| path.replace('\\', "/").eq_ignore_ascii_case(ENTRY))
    };
    if !listed {
        let led = list.get(0).is_some_and(ours);
        list.retain(|value| !ours(value));
        // Dropping the first entry leaves the next one's leading space; a comment there stays.
        let blank = |value: &&mut Value| {
            let prefix = value.decor().prefix().and_then(|p| p.as_str());
            prefix.is_none_or(|p| p.trim().is_empty())
        };
        if let Some(first) = list.get_mut(0).filter(|first| led && blank(first)) {
            first.decor_mut().set_prefix("");
        }
    } else if !list.iter().any(ours) {
        list.push(ENTRY);
    }

    Ok(document.to_string())
}

/// Renames a temp file over `path`, so a link there is replaced, not followed.
fn write_atomic(path: &Path, text: &str) -> Result<(), Error> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    paths::remove_file_quiet(&tmp)?;
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| file.write_all(text.as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(fs_error("write", &tmp)(e));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fs_error("move into", path)(e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str =
        "# Beside the game.\naddress = \"10.0.0.2\"\nchainload = [\"mods/other.dll\"]\n";

    fn edit(text: &str, listed: bool) -> String {
        set_chainload(text, listed).ok().expect("valid config")
    }

    #[test]
    fn listing_appends_once_and_keeps_the_rest() {
        let added = edit(CONFIG, true);
        assert_eq!(
            added,
            CONFIG.replace(
                "[\"mods/other.dll\"]",
                "[\"mods/other.dll\", \"mods/open-shen-gm.dll\"]"
            )
        );
        assert_eq!(edit(&added, true), added);
        assert_eq!(edit(&added, false), CONFIG);
    }

    #[test]
    fn dropping_matches_any_case_or_slash() {
        let text = "chainload = [\"MODS\\\\Open-Shen-GM.dll\", \"x.dll\"]\n";
        assert_eq!(edit(text, false), "chainload = [\"x.dll\"]\n");
        assert_eq!(edit("port = 1\n", false), "port = 1\n");
    }

    #[test]
    fn dropping_a_later_entry_keeps_the_comment_above_the_first() {
        let text = "chainload = [\n    # ReShade\n    \"mods/a.dll\",\n    \"mods/open-shen-gm.dll\",\n]\n";
        assert_eq!(
            edit(text, false),
            "chainload = [\n    # ReShade\n    \"mods/a.dll\",\n]\n"
        );
        let text = "chainload = [\"mods/open-shen-gm.dll\", # ReShade\n    \"mods/a.dll\"]\n";
        assert_eq!(
            edit(text, false),
            "chainload = [ # ReShade\n    \"mods/a.dll\"]\n"
        );
    }

    #[test]
    fn a_chainload_that_isnt_a_list_is_refused() {
        assert!(matches!(
            set_chainload("chainload = \"x.dll\"\n", true),
            Err(ChainloadError::NotAList)
        ));
    }

    #[test]
    fn place_then_remove_leaves_the_game_as_it_was() {
        let root = std::env::temp_dir().join(format!("osi-gm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("game");
        std::fs::create_dir_all(&game).unwrap();
        let panel = root.join("panel.dll");
        std::fs::write(&panel, b"panel").unwrap();

        place(&game, &panel).unwrap();
        assert_eq!(std::fs::read(game.join(ENTRY)).unwrap(), b"panel");
        let config = std::fs::read_to_string(game.join(PATCH_CONFIG)).unwrap();
        assert_eq!(config, "chainload = [\"mods/open-shen-gm.dll\"]\n");

        remove(&game).unwrap();
        assert!(!game.join("mods").exists());
        assert!(!game.join(PATCH_CONFIG).exists());

        std::fs::write(game.join(PATCH_CONFIG), "broken [").unwrap();
        remove(&game).unwrap();
        assert!(place(&game, &panel).is_err());
        assert!(!game.join("mods").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
