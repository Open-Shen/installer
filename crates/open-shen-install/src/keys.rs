use std::io::Write as _;
use std::path::{Path, PathBuf};

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rsa::{KeyPair, KeySize};

use crate::error::{Error, fs_error};

/// Open Shen's committed `resources/keys/client` set, the public halves the game encrypts to.
const CLIENT_KEYS: [(&str, &[u8]); 4] = [
    ("2", include_bytes!("../keys/client/2.der")),
    ("3", include_bytes!("../keys/client/3.der")),
    ("4", include_bytes!("../keys/client/4.der")),
    ("5", include_bytes!("../keys/client/5.der")),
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
        if !exists(dir, name) && write(dir, &path, &generate()?)? {
            written.push(path);
        }
    }
    for (id, der) in CLIENT_KEYS {
        let path = client.join(format!("{id}.der"));
        if !exists(&client, id) && write(dir, &path, der)? {
            written.push(path);
        }
    }
    Ok(written)
}

fn exists(dir: &Path, stem: &str) -> bool {
    ["der", "pem"]
        .iter()
        .any(|ext| dir.join(format!("{stem}.{ext}")).exists())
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
    let tmp = dir.join(format!(".open-shen-key-{}.part", std::process::id()));
    crate::paths::remove_file_quiet(&tmp)?;
    if let Err(e) = write_new(&tmp, der) {
        let _ = std::fs::remove_file(&tmp);
        return Err(fs_error("write", &tmp)(e));
    }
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
    options.open(path)?.write_all(der)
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
    fn keys_already_there_are_kept() {
        let root = scratch("keep");
        let dir = dir(&root);
        std::fs::create_dir_all(dir.join("client")).unwrap();
        std::fs::write(dir.join("server.der"), b"mine").unwrap();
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
        assert_eq!(std::fs::read(dir.join("server.der")).unwrap(), b"mine");
        assert!(!dir.join("password.der").exists() && !dir.join("client/3.der").exists());
        let server = std::fs::read(dir.join("server.der")).unwrap();
        assert!(place(&dir).unwrap().is_empty());
        assert_eq!(std::fs::read(dir.join("server.der")).unwrap(), server);
        std::fs::remove_dir_all(root).unwrap();
    }
}
