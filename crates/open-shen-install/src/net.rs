use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::{Config, Edition, LATEST};
use crate::error::{Error, fs_error};
use crate::paths;

static USER_AGENT: OnceLock<String> = OnceLock::new();

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    let user_agent = USER_AGENT.get_or_init(|| {
        format!(
            "open-shen-installer/{} ({}-{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    });
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .user_agent(user_agent.clone())
        .build()
        .into()
});

/// Sets the HTTP user agent, refused once it's set or the first request has gone out.
pub fn set_user_agent(user_agent: String) -> Result<(), String> {
    USER_AGENT.set(user_agent)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Bin,
    Client(Edition),
    Compass,
    /// Compass's Linux AppImage, which only Compass's own updater fetches.
    CompassAppImage,
    Resources,
    Gm,
}

impl Stream {
    pub fn label(self) -> &'static str {
        match self {
            Stream::Bin => "Open Shen server",
            Stream::Client(_) => "client patch",
            Stream::Compass | Stream::CompassAppImage => "YS Compass",
            Stream::Resources => "server resources",
            Stream::Gm => "GM panel",
        }
    }

    /// The path after the host, with `{v}` standing in for the version.
    fn path(self, manifest: bool) -> String {
        let prefix = if manifest { "/manifest" } else { "" };
        let v = if manifest { "" } else { "/{v}" };
        match self {
            Stream::Bin => format!("{prefix}/bin/{}{v}", paths::bin_platform()),
            Stream::Compass => {
                format!(
                    "{prefix}/compass/{}{v}",
                    paths::compass_platform().unwrap_or("linux-x86")
                )
            }
            Stream::CompassAppImage => {
                format!("{prefix}/compass/{}{v}", paths::COMPASS_APPIMAGE_PLATFORM)
            }
            Stream::Resources => format!("{prefix}/resources{v}"),
            Stream::Gm => format!("{prefix}/gm{v}"),
            Stream::Client(e) => format!("{prefix}/client{v}?edition={}", e.as_str()),
        }
    }

    pub fn version(self, config: &Config) -> &str {
        match self {
            Stream::Bin => &config.versions.bin,
            Stream::Client(_) => &config.versions.client,
            Stream::Compass | Stream::CompassAppImage => &config.versions.compass,
            Stream::Resources => &config.versions.resources,
            Stream::Gm => &config.versions.gm,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Manifest {
    pub schema: u32,
    pub latest: String,
    pub versions: Vec<Release>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Release {
    pub version: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub released: Option<String>,
}

impl Manifest {
    fn resolve<'a>(&'a self, version: &'a str) -> &'a str {
        if version == LATEST {
            &self.latest
        } else {
            version
        }
    }

    pub fn release(&self, version: &str) -> Option<&Release> {
        let want = self.resolve(version);
        self.versions.iter().find(|r| r.version == want)
    }
}

/// Sends a GET; a 4xx or 5xx becomes `Error::Status`, with the start of a plain text body.
fn get(url: &str, timeout: Option<Duration>) -> Result<ureq::http::Response<ureq::Body>, Error> {
    let mut resp = AGENT
        .get(url)
        .config()
        .http_status_as_error(false)
        .timeout_global(timeout)
        .build()
        .call()
        .map_err(|source| Error::Request {
            url: url.to_owned(),
            source,
        })?;
    let status = resp.status().as_u16();
    if status < 400 {
        return Ok(resp);
    }

    // An HTML or XML error page from a proxy or blob store makes a useless reason.
    let plain = resp
        .headers()
        .get(ureq::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"));
    let mut body = Vec::new();
    if plain {
        let _ = resp
            .body_mut()
            .as_reader()
            .take(1024)
            .read_to_end(&mut body);
    }
    let reason = String::from_utf8_lossy(&body).trim().to_owned();
    Err(Error::Status {
        url: url.to_owned(),
        status,
        reason: Some(reason).filter(|r| !r.is_empty()),
    })
}

pub fn fetch_manifest(base: &str, stream: Stream) -> Result<Manifest, Error> {
    let url = format!("{}{}", base.trim_end_matches('/'), stream.path(true));
    let mut resp = get(&url, Some(Duration::from_secs(10)))?;
    let manifest: Manifest = resp.body_mut().read_json().map_err(|source| Error::Parse {
        url: url.clone(),
        source,
    })?;
    if manifest.schema != 1 {
        return Err(Error::Schema {
            url,
            schema: manifest.schema,
        });
    }
    Ok(manifest)
}

pub struct Download<'a> {
    pub url: String,
    /// The release the bytes must match, or None to download unverified.
    pub expect: Option<&'a Release>,
}

/// Picks the concrete URL for a stream and the release it must match.
pub fn plan<'a>(
    base: &str,
    stream: Stream,
    version: &str,
    manifest: Option<&'a Manifest>,
) -> Result<Download<'a>, Error> {
    let expect = manifest
        .map(|m| {
            let want = m.resolve(version);
            m.release(want).ok_or_else(|| Error::NotInManifest {
                what: stream.label(),
                version: want.to_owned(),
            })
        })
        .transpose()?;
    let concrete = expect.map_or(version, |r| r.version.as_str());
    // A leading dot rules out `..`, which a URL would resolve as a parent folder.
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    if concrete.is_empty() || concrete.starts_with('.') || !concrete.chars().all(safe) {
        return Err(Error::BadVersion {
            what: stream.label(),
            version: concrete.to_owned(),
        });
    }
    let url = format!(
        "{}{}",
        base.trim_end_matches('/'),
        stream.path(false).replace("{v}", concrete)
    );
    Ok(Download { url, expect })
}

fn part_path(dest: &Path) -> PathBuf {
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    part.into()
}

/// Streams `dl.url` to `dest`, and `progress` can cancel it between chunks.
pub fn download(
    dl: &Download,
    dest: &Path,
    mut progress: impl FnMut(u64, Option<u64>) -> ControlFlow<()>,
) -> Result<String, Error> {
    let mut resp = get(&dl.url, None)?;
    let length = resp.body().content_length();
    if let (Some(r), Some(got)) = (dl.expect, length)
        && got > r.size
    {
        return Err(Error::Size {
            url: dl.url.clone(),
            got,
            want: r.size,
        });
    }
    let total = length.or(dl.expect.map(|r| r.size));
    let part = part_path(dest);
    let legacy = dest.with_extension("part");
    if legacy != part {
        // Older builds named the part file this way.
        let _ = std::fs::remove_file(legacy);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(&part).map_err(fs_error("create", &part))?;
    let mut reader = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let result = (|| -> Result<(), Error> {
        if progress(0, total).is_break() {
            return Err(Error::Cancelled);
        }
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            done += n as u64;
            // Stop before a broken or hostile redirect target fills the disk.
            if let Some(r) = dl.expect.filter(|r| done > r.size) {
                return Err(Error::Size {
                    url: dl.url.clone(),
                    got: done,
                    want: r.size,
                });
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])?;
            if progress(done, total).is_break() {
                return Err(Error::Cancelled);
            }
        }
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let hash = format!("{:x}", hasher.finalize());
    let verdict = result.and_then(|()| match dl.expect {
        Some(r) if r.size != done => Err(Error::Size {
            url: dl.url.clone(),
            got: done,
            want: r.size,
        }),
        Some(r) if !r.sha256.eq_ignore_ascii_case(&hash) => Err(Error::Checksum {
            url: dl.url.clone(),
        }),
        None if done == 0 => Err(Error::Empty {
            url: dl.url.clone(),
        }),
        _ => Ok(()),
    });
    if let Err(e) = verdict {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let old = dest.with_extension("old");
    let aside = cfg!(windows) && dest.extension().is_some_and(|e| e == "exe") && dest.exists() && {
        // Windows won't overwrite a running exe but will rename it.
        let _ = std::fs::remove_file(&old);
        std::fs::rename(dest, &old).is_ok()
    };
    std::fs::rename(&part, dest)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&part);
            if aside {
                let _ = std::fs::rename(&old, dest);
            }
        })
        .map_err(fs_error("move into", dest))?;
    if aside {
        // Still running if this fails; the next update or uninstall gets it.
        let _ = std::fs::remove_file(&old);
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        serde_json::from_str(
            r#"{"schema":1,"latest":"0.4.0","versions":[
                {"version":"0.4.0","sha256":"aa","size":2,"released":"2026-11-30T18:00:00Z"},
                {"version":"0.3.2","sha256":"bb","size":3,"future_field":true}]}"#,
        )
        .unwrap()
    }

    /// Serves `body` to one request on a free local port and returns its URL.
    fn serve(body: Vec<u8>) -> String {
        serve_status("200 OK", body)
    }

    fn serve_status(status: &'static str, body: Vec<u8>) -> String {
        serve_typed(status, "text/plain; charset=utf-8", body)
    }

    fn serve_typed(status: &'static str, mime: &'static str, body: Vec<u8>) -> String {
        let length = format!("Content-Length: {}\r\n", body.len());
        serve_raw(
            format!("HTTP/1.1 {status}\r\nContent-Type: {mime}\r\n{length}\r\n"),
            body,
        )
    }

    /// No Content-Length, so the body runs until the connection closes.
    fn serve_unsized(body: Vec<u8>) -> String {
        serve_raw("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".into(), body)
    }

    fn serve_raw(head: String, body: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 4096]);
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        url
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("osi-net-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_error_status_carries_its_body() {
        let url = serve_status("404 Not Found", b"No release yet.\n".to_vec());
        let err = fetch_manifest(&url, Stream::Resources).unwrap_err();
        assert!(matches!(err, Error::Status { status: 404, .. }), "{err:?}");
        assert!(
            err.to_string().ends_with(" answered 404: No release yet."),
            "{err}"
        );

        let dl = Download {
            url: serve_status("503 Service Unavailable", Vec::new()),
            expect: None,
        };
        let err = download(&dl, &scratch("status").join("x"), |_, _| {
            ControlFlow::Continue(())
        });
        assert!(err.unwrap_err().to_string().ends_with(" answered 503"));
    }

    #[test]
    fn an_error_page_that_isnt_plain_text_gives_no_reason() {
        for mime in [
            "text/html; charset=utf-8",
            "application/xml",
            "text/plain-ish",
        ] {
            let url = serve_typed("403 Forbidden", mime, b"<Error>\nDenied</Error>".to_vec());
            let err = fetch_manifest(&url, Stream::Resources).unwrap_err();
            assert!(
                matches!(err, Error::Status { reason: None, .. }),
                "{mime}: {err:?}"
            );
        }
        let url = serve_typed("404 Not Found", "Text/Plain", b"gone".to_vec());
        let err = fetch_manifest(&url, Stream::Resources).unwrap_err();
        assert!(err.to_string().ends_with(" answered 404: gone"), "{err}");
    }

    #[test]
    fn a_body_past_the_release_size_stops_the_download() {
        let release = Release {
            version: "0.4.0".into(),
            sha256: "aa".into(),
            size: 10,
            released: None,
        };
        let dir = scratch("oversize");
        let dest = dir.join("big.zip");
        let dl = Download {
            url: serve_unsized(vec![0; 1 << 20]),
            expect: Some(&release),
        };
        let mut most = 0;
        let result = download(&dl, &dest, |done, _| {
            most = done;
            ControlFlow::Continue(())
        });
        assert!(
            matches!(result, Err(Error::Size { want: 10, .. })),
            "{result:?}"
        );
        assert!(most <= 10, "{most}");
        assert!(dir.exists() && !part_path(&dest).exists() && !dest.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_content_length_past_the_release_size_fails_before_any_write() {
        let release = Release {
            version: "0.4.0".into(),
            sha256: "aa".into(),
            size: 10,
            released: None,
        };
        let dir = scratch("too-long");
        let dest = dir.join("big.zip");
        let dl = Download {
            url: serve(vec![0; 1 << 20]),
            expect: Some(&release),
        };
        let result = download(&dl, &dest, |_, _| panic!("no progress before the check"));
        assert!(
            matches!(
                result,
                Err(Error::Size {
                    got: 1048576,
                    want: 10,
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(!dir.exists());
    }

    #[test]
    fn failed_move_removes_the_part() {
        let dir = scratch("move");
        let dest = dir.join("busy");
        std::fs::create_dir_all(dest.join("inside")).unwrap();
        let dl = Download {
            url: serve(b"hi".to_vec()),
            expect: None,
        };
        let result = download(&dl, &dest, |_, _| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::File { .. })), "{result:?}");
        assert!(!part_path(&dest).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn download_removes_a_part_under_the_old_name() {
        let dir = scratch("legacy");
        let dest = dir.join("resources.zip");
        let legacy = dest.with_extension("part");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&legacy, b"stale").unwrap();
        let dl = Download {
            url: serve(b"hi".to_vec()),
            expect: None,
        };
        download(&dl, &dest, |_, _| ControlFlow::Continue(())).unwrap();
        assert!(!legacy.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_unverified_body_is_refused() {
        let dir = scratch("empty");
        let dest = dir.join("resources.zip");
        let dl = Download {
            url: serve(Vec::new()),
            expect: None,
        };
        let result = download(&dl, &dest, |_, _| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::Empty { .. })), "{result:?}");
        assert!(!part_path(&dest).exists() && !dest.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_lands_before_the_first_chunk() {
        let dir = scratch("cancel-early");
        let dest = dir.join("big.zip");
        let dl = Download {
            url: serve(vec![0; 1 << 20]),
            expect: None,
        };
        let result = download(&dl, &dest, |done, _| {
            if done == 0 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(!part_path(&dest).exists() && !dest.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_stops_and_removes_the_part() {
        let release = Release {
            version: "0.4.0".into(),
            sha256: "aa".into(),
            size: 1 << 20,
            released: None,
        };
        for expect in [None, Some(&release)] {
            let dir = scratch("cancel");
            let dest = dir.join("big.zip");
            let dl = Download {
                url: serve(vec![0; 1 << 20]),
                expect,
            };
            let mut calls = 0;
            let result = download(&dl, &dest, |_, _| {
                calls += 1;
                ControlFlow::Break(())
            });
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            assert_eq!(calls, 1);
            assert!(!part_path(&dest).exists() && !dest.exists());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn latest_resolves_to_concrete_url() {
        let m = manifest();
        let dl = plan(
            "https://x/",
            Stream::Client(Edition::Offline),
            LATEST,
            Some(&m),
        )
        .unwrap();
        assert_eq!(dl.url, "https://x/client/0.4.0?edition=offline");
        assert_eq!(dl.expect.unwrap().sha256, "aa");
    }

    #[test]
    fn no_manifest_downloads_latest_unverified() {
        let dl = plan("https://x", Stream::Resources, LATEST, None).unwrap();
        assert_eq!(dl.url, "https://x/resources/latest");
        assert!(dl.expect.is_none());
    }

    #[test]
    fn part_keeps_the_whole_file_name() {
        assert_eq!(
            part_path(Path::new("d/a.tar.gz")),
            Path::new("d/a.tar.gz.part")
        );
        assert_eq!(
            part_path(Path::new("open-shen.exe")),
            Path::new("open-shen.exe.part")
        );
    }

    #[test]
    fn version_missing_from_manifest_is_refused() {
        let m = manifest();
        let result = plan("https://x", Stream::Resources, "9.9.9", Some(&m));
        assert!(matches!(result, Err(Error::NotInManifest { .. })));
    }

    #[test]
    fn bad_version_names_its_stream() {
        let err = plan("https://x", Stream::Resources, "..", None)
            .err()
            .unwrap();
        assert_eq!(
            err.to_string(),
            r#"version ".." of the server resources isn't valid"#
        );
    }

    #[test]
    fn unlisted_latest_is_refused_by_its_number() {
        let mut m = manifest();
        m.latest = "0.5.0".into();
        let result = plan("https://x", Stream::Resources, LATEST, Some(&m));
        assert!(matches!(&result, Err(Error::NotInManifest { version, .. }) if version == "0.5.0"));
    }

    #[test]
    fn unsafe_versions_never_reach_a_url() {
        let bad = [
            "../x",
            "..",
            ".",
            ".hidden",
            "",
            "1.0?edition=patch",
            "1.0/2",
            "1.0 2",
            "%2e%2e",
            "1.\u{0663}",
        ];
        for bad in bad {
            let result = plan("https://x", Stream::Resources, bad, None);
            assert!(matches!(result, Err(Error::BadVersion { .. })), "{bad:?}");
        }
        let mut m = manifest();
        m.latest = "../../x".into();
        m.versions[0].version = m.latest.clone();
        let result = plan("https://x", Stream::Resources, LATEST, Some(&m));
        assert!(matches!(result, Err(Error::BadVersion { .. })));
        assert!(plan("https://x", Stream::Resources, "0.4.0-rc_1", None).is_ok());
        assert!(plan("https://x", Stream::Resources, "0.5.0+build.3", None).is_ok());
    }

    #[test]
    fn manifest_paths() {
        assert_eq!(Stream::Resources.path(true), "/manifest/resources");
        assert_eq!(
            Stream::Client(Edition::Patch).path(true),
            "/manifest/client?edition=patch"
        );
        assert!(Stream::Bin.path(true).starts_with("/manifest/bin/"));
        assert_eq!(
            Stream::CompassAppImage.path(false),
            "/compass/linux-x86-appimage/{v}"
        );
    }
}
