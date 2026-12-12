use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{action} {}", path.display())]
    File {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("GET {url}")]
    Request {
        url: String,
        #[source]
        source: ureq::Error,
    },
    #[error(
        "{url} answered {status}{}",
        reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
    )]
    Status {
        url: String,
        status: u16,
        reason: Option<String>,
    },
    #[error("parse {url}")]
    Parse {
        url: String,
        #[source]
        source: ureq::Error,
    },
    #[error("{url} uses manifest schema {schema}, expected 1")]
    Schema { url: String, schema: u32 },
    #[error("{url} is {got} bytes, the manifest says {want}")]
    Size { url: String, got: u64, want: u64 },
    #[error("{url} failed its checksum")]
    Checksum { url: String },
    #[error("{url} sent an empty file")]
    Empty { url: String },
    #[error("version {version} of the {what} isn't in its manifest")]
    NotInManifest { what: &'static str, version: String },
    #[error("version {version:?} of the {what} isn't valid")]
    BadVersion { what: &'static str, version: String },
    #[error("download cancelled")]
    Cancelled,
    #[error(transparent)]
    Toml(#[from] toml::ser::Error),
    #[error("couldn't generate an RSA key")]
    KeyGen,
    #[error("the game folder has no GenshinImpact_Data or YuanShen_Data")]
    NotAGame,
    #[error(
        "{} already exists and differs from the game's Astrolabe.dll, so neither can be \
         backed up safely. Move one of them away and try again.",
        .0.display()
    )]
    ForeignBackup(PathBuf),
    #[error(
        "{} and {} both hold a different Astrolabe.dll, so we can't tell which is the game's \
         original. Move one of them away and try again.",
        .0.display(),
        .1.display()
    )]
    TwoOriginals(PathBuf, PathBuf),
    #[error(
        "{} leads outside the game folder, so we won't write there",
        .0.display()
    )]
    OutsideGame(PathBuf),
    #[error("parse {}", path.display())]
    PatchConfig {
        path: PathBuf,
        #[source]
        source: toml_edit::TomlError,
    },
    #[error("{}: `chainload` isn't a list of paths", .0.display())]
    ChainloadNotAList(PathBuf),
    #[cfg(not(windows))]
    #[error("{} is not a Wine registry file", .0.display())]
    NotWineRegistry(PathBuf),
    #[cfg(windows)]
    #[error("create {hive}\\Software\\Open Shen")]
    CreateKey {
        hive: &'static str,
        #[source]
        source: io::Error,
    },
    #[cfg(windows)]
    #[error("write {name} under {hive}\\Software\\Open Shen")]
    SetValue {
        hive: &'static str,
        name: &'static str,
        #[source]
        source: io::Error,
    },
}

pub(crate) fn fs_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Error {
    move |source| Error::File {
        action,
        path: path.to_path_buf(),
        source,
    }
}
