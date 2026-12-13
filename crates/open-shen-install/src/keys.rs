use std::io::Write as _;
use std::path::{Path, PathBuf};

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rsa::{KeyPair, KeySize};

use crate::error::{Error, fs_error};

/// Open Shen's committed `resources/keys/client` set, the public halves the server encrypts to.
const CLIENT_KEYS: [(u32, &[u8]); 4] = [
    (2, include_bytes!("../keys/client/2.der")),
    (3, include_bytes!("../keys/client/3.der")),
    (4, include_bytes!("../keys/client/4.der")),
    (5, include_bytes!("../keys/client/5.der")),
];

/// Where the server, which runs from `<user_dir>/server`, reads its `keys_dir`.
pub fn dir(user_dir: &Path) -> PathBuf {
    user_dir.join("server").join("resources").join("keys")
}

/// Writes the keys `dir` lacks and returns them; a key already there, as `.der` or `.pem`, stays.
pub fn place(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let client = dir.join("client");
    std::fs::create_dir_all(&client).map_err(fs_error("create", &client))?;
    let mut written = Vec::new();
    for name in ["server", "password"] {
        let path = dir.join(format!("{name}.der"));
        let pem = dir.join(format!("{name}.pem")).exists();
        if !pem && !intact(&path)? && write(dir, &path, &generate()?)? {
            written.push(path);
        }
    }
    let files = client_files(&client);
    for (id, der) in CLIENT_KEYS {
        let path = client.join(format!("{id}.der"));
        let other = files.iter().any(|(p, n)| *n == Some(id) && *p != path);
        if !other && !intact(&path)? && write(dir, &path, der)? {
            written.push(path);
        }
    }
    Ok(written)
}

/// Files in `client/` that stop the server: a name it reads no id from, or an id twice.
pub fn rejected(dir: &Path) -> Vec<PathBuf> {
    let files = client_files(&dir.join("client"));
    let twice = |id| files.iter().filter(|(_, n)| *n == Some(id)).count() > 1;
    files
        .iter()
        .filter(|(_, id)| id.is_none_or(twice))
        .map(|(path, _)| path.clone())
        .collect()
}

/// Each file in `client/` with the id the server reads from its name, `03.der` being 3.
fn client_files(client: &Path) -> Vec<(PathBuf, Option<u32>)> {
    let Ok(entries) = std::fs::read_dir(client) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|entry| {
            let path = entry.path();
            let name = entry.file_name();
            let id = name
                .to_str()
                .and_then(|n| n.rsplit_once('.'))
                .filter(|(stem, ext)| {
                    matches!(*ext, "der" | "pem")
                        && !stem.is_empty()
                        && stem.bytes().all(|b| b.is_ascii_digit())
                })
                .and_then(|(stem, _)| stem.parse().ok())
                .filter(|_| path.is_file());
            (path, id)
        })
        .collect();
    files.sort();
    files
}

/// Is the `.der` at `path` whole? One a crash left empty or cut off is deleted to be redone.
fn intact(path: &Path) -> Result<bool, Error> {
    let der = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        r => r.map_err(fs_error("read", path))?,
    };
    // Every key format is one DER SEQUENCE, and the server reads PEM under any name.
    if whole_der(&der) || der.starts_with(b"-----BEGIN") {
        return Ok(true);
    }
    crate::paths::remove_file_quiet(path)?;
    Ok(false)
}

/// Is `der` exactly one DER SEQUENCE, length and all?
fn whole_der(der: &[u8]) -> bool {
    let (header, body) = match der {
        [0x30, n @ 0..=0x7f, ..] => (2, usize::from(*n)),
        [0x30, n @ 0x81..=0x84, rest @ ..] => {
            let count = usize::from(n - 0x80);
            let Some(len) = rest.get(..count) else {
                return false;
            };
            let body = len.iter().fold(0, |sum, &b| sum << 8 | usize::from(b));
            (2 + count, body)
        }
        _ => return false,
    };
    der.len() == header + body
}

/// A fresh RSA-2048 key with e = 65537, as PKCS#8 DER.
fn generate() -> Result<Vec<u8>, Error> {
    let key = KeyPair::generate(KeySize::Rsa2048).map_err(|_| Error::KeyGen)?;
    let der = key.as_der().map_err(|_| Error::KeyGen)?;
    Ok(der.as_ref().to_vec())
}

/// False when another installer placed `path` first.
fn write(dir: &Path, path: &Path, der: &[u8]) -> Result<bool, Error> {
    // In `dir`, since the server refuses any stray file in `client/`.
    let tmp = crate::paths::write_temp(
        |n| dir.join(format!(".open-shen-key-{n}.part")),
        |tmp| write_new(tmp, der),
    )?;
    // A hard link, unlike a rename, fails rather than replace a key placed meanwhile.
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    let placed = match linked {
        // FAT has no hard links; create_new still never replaces, it just isn't atomic.
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => write_new(path, der),
        r => r,
    };
    match placed {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(fs_error("write", path)(e)),
    }
}

fn write_new(path: &Path, der: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(der)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use rsa::pkcs8::DecodePrivateKey as _;
    use rsa::pkcs8::spki::DecodePublicKey as _;
    use rsa::traits::PublicKeyParts as _;
    use rsa::{PrivateKey, PublicKey};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("osi-keys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn generated_keys_load_the_way_the_server_reads_them() {
        let root = scratch("load");
        let dir = dir(&root);
        assert_eq!(place(&dir).unwrap().len(), 6);
        let keys: Vec<PrivateKey> = ["server.der", "password.der"]
            .iter()
            .map(|name| PrivateKey::from_pkcs8_der(&std::fs::read(dir.join(name)).unwrap()))
            .collect::<Result<_, _>>()
            .unwrap();
        for key in &keys {
            assert_eq!(key.n().bit_width(), 2048);
            assert_eq!(*key.e_bytes(), [1, 0, 1]);
        }
        assert_ne!(keys[0].n_bytes(), keys[1].n_bytes());
        assert_eq!(
            listing(&dir.join("client")),
            ["2.der", "3.der", "4.der", "5.der"]
        );
        for (id, _) in CLIENT_KEYS {
            let der = std::fs::read(dir.join("client").join(format!("{id}.der"))).unwrap();
            PublicKey::from_public_key_der(&der).unwrap();
        }
        assert_eq!(listing(&dir), ["client", "password.der", "server.der"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_keys() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = scratch("mode");
        let dir = dir(&root);
        place(&dir).unwrap();
        for name in ["server.der", "password.der"] {
            let mode = std::fs::metadata(dir.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_key_a_crash_cut_short_is_written_again() {
        let root = scratch("damaged");
        let dir = dir(&root);
        place(&dir).unwrap();
        let server = std::fs::read(dir.join("server.der")).unwrap();
        std::fs::write(dir.join("server.der"), b"").unwrap();
        std::fs::write(dir.join("password.der"), &server[..server.len() / 2]).unwrap();
        std::fs::write(dir.join("client/4.der"), b"").unwrap();
        let mut written = place(&dir).unwrap();
        written.sort();
        let want = ["client/4.der", "password.der", "server.der"].map(|n| dir.join(n));
        assert_eq!(written, want);
        PrivateKey::from_pkcs8_der(&std::fs::read(dir.join("password.der")).unwrap()).unwrap();
        assert_eq!(
            std::fs::read(dir.join("client/4.der")).unwrap(),
            CLIENT_KEYS[2].1
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_client_key_counts_by_the_id_the_server_reads() {
        let root = scratch("ids");
        let client = dir(&root).join("client");
        std::fs::create_dir_all(client.join("7.der")).unwrap();
        for name in ["03.der", "0004.pem", "readme.txt", ".der", "x5.der"] {
            std::fs::write(client.join(name), b"mine").unwrap();
        }
        place(&dir(&root)).unwrap();
        let exists = |name: &str| client.join(name).exists();
        assert!(exists("2.der") && !exists("3.der") && !exists("4.der"));
        let names = |dir: &Path| -> Vec<String> {
            rejected(dir)
                .iter()
                .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names(&dir(&root)),
            [".der", "7.der", "readme.txt", "x5.der"]
        );
        std::fs::write(client.join("2.pem"), b"mine").unwrap();
        assert_eq!(names(&dir(&root)).len(), 6);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn threads_placing_keys_at_once_each_finish() {
        let root = scratch("threads");
        let dir = dir(&root);
        let written: usize = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|_| s.spawn(|| place(&dir))).collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap().len())
                .sum()
        });
        assert_eq!(written, 6);
        assert_eq!(listing(&dir), ["client", "password.der", "server.der"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keys_already_there_are_kept() {
        let root = scratch("keep");
        let dir = dir(&root);
        std::fs::create_dir_all(dir.join("client")).unwrap();
        let mine = [0x30, 2, 5, 0];
        std::fs::write(dir.join("server.der"), mine).unwrap();
        std::fs::write(dir.join("password.pem"), b"mine").unwrap();
        std::fs::write(dir.join("client/3.pem"), b"mine").unwrap();
        assert!(!write(&dir, &dir.join("server.der"), b"ours").unwrap());
        let written = place(&dir).unwrap();
        let names: Vec<_> = written
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap())
            .collect();
        let want = ["client/2.der", "client/4.der", "client/5.der"].map(Path::new);
        assert_eq!(names, want);
        assert_eq!(std::fs::read(dir.join("server.der")).unwrap(), mine);
        assert!(!dir.join("password.der").exists() && !dir.join("client/3.der").exists());
        let server = std::fs::read(dir.join("server.der")).unwrap();
        assert!(place(&dir).unwrap().is_empty());
        assert_eq!(std::fs::read(dir.join("server.der")).unwrap(), server);
        std::fs::remove_dir_all(root).unwrap();
    }
}
