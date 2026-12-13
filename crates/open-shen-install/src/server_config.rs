//! The all-in-one server's `open-shen.toml`, shared by the installer and YS Compass.

use std::fmt::{self, Write as _};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, fs_error};

pub const DEFAULT_HTTP_PORT: u16 = 8080;
pub const DEFAULT_GAME_PORT: u16 = 22102;
pub const DEFAULT_ADMIN_PORT: u16 = 22400;
/// Read by `[[admin.tokens]] token_env`, and the server won't start while it's unset.
pub const ADMIN_TOKEN_ENV: &str = "OPEN_SHEN_ADMIN_TOKEN";
pub const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 90_000;

/// The client version every dispatch region accepts, the one Open Shen targets.
const ACCEPT_VERSION: &str = "7.2";
const COMPASS_HEADER: &str =
    "# Written by YS Compass. Edits made here stop Compass from rewriting this file.";
const INSTALLER_HEADER: &str =
    "# Written by the Open Shen installer. YS Compass takes this file over until it's edited.";
/// Older builds wrote the local-only config without this line.
pub const GRANT_ALL: &str = "default_permissions = [\"*\"]\n";
/// Behind frp or playit every player comes from 127.0.0.1, so per-address limits are shared.
const TUNNEL_LOGIN_FAILURES: u32 = 1000;
const TUNNEL_CUR_REGION_LIMIT: u32 = 1000;
const TUNNEL_CONNECTS_PER_SECOND: u32 = 500;
const MULTI_SERVICES: [&str; 8] = [
    "mail",
    "social",
    "offline",
    "activity",
    "blueprint",
    "mp",
    "match",
    "gcg",
];

/// How players reach the server, which decides what it binds and its per-address limits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Only this machine can join.
    #[default]
    LocalOnly,
    Lan,
    Upnp,
    Frp,
    Playit,
    Tailscale,
    ZeroTier,
}

/// Where the admin API's token comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminToken {
    /// From `ADMIN_TOKEN_ENV`, which whoever starts the server sets.
    Env,
    /// Written into the file as plain text, so the server starts on its own.
    Inline,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("region `{0}` must be 1 to 32 lowercase letters, digits or `_`, not `global`")]
    Region(String),
    #[error("advertised host `{0}` is not a host name or IP address players can reach")]
    AdvertiseHost(String),
    #[error("advertised port 0 would send every player to a port nobody listens on")]
    AdvertisePort,
}

/// The server's settings, as YS Compass stores them in an install's settings.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSettings {
    /// `[server] region`: lowercase letters, digits and `_`, starting with a letter.
    pub region: String,
    pub http_port: u16,
    pub game_port: u16,
    /// The admin gRPC API's port, always on loopback.
    pub admin_port: u16,
    /// A host name or IP: an IP goes to `[gate] advertise_host`, a name to `advertise_domain`.
    pub advertise_host: Option<String>,
    pub advertise_port: Option<u16>,
    /// Should a login with an unknown name create the account? Always yes for `LocalOnly`.
    pub allow_new_accounts: bool,
    /// Lands in the file only with `AdminToken::Inline`.
    pub admin_token: String,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            region: "local".to_owned(),
            http_port: DEFAULT_HTTP_PORT,
            game_port: DEFAULT_GAME_PORT,
            admin_port: DEFAULT_ADMIN_PORT,
            advertise_host: None,
            advertise_port: None,
            allow_new_accounts: false,
            admin_token: generate_admin_token(),
        }
    }
}

impl ServerSettings {
    /// `[sdk] gate_address`: the advertised host and port, or loopback and the bound port.
    pub fn gate_address(&self) -> String {
        let host = self.advertise_host.as_deref().unwrap_or("127.0.0.1");
        let port = self.advertise_port.unwrap_or(self.game_port);
        if host.contains(':') {
            return format!("[{host}]:{port}");
        }

        format!("{host}:{port}")
    }
}

impl fmt::Debug for ServerSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSettings")
            .field("region", &self.region)
            .field("http_port", &self.http_port)
            .field("game_port", &self.game_port)
            .field("admin_port", &self.admin_port)
            .field("advertise_host", &self.advertise_host)
            .field("advertise_port", &self.advertise_port)
            .field("allow_new_accounts", &self.allow_new_accounts)
            .field("admin_token", &"<redacted>")
            .finish()
    }
}

/// Makes a random 64-character hex token for the admin API.
pub fn generate_admin_token() -> String {
    let mut bytes = [0_u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).expect("the OS random source is always available");

    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The complete `open-shen.toml` for the all-in-one, run from the server's working folder.
///
/// Databases and keys resolve from the working folder; `resources` is the pack or its zip.
pub fn open_shen_toml(
    settings: &ServerSettings,
    resources: &Path,
    method: Method,
    admin: AdminToken,
) -> Result<String, ConfigError> {
    let local_only_settings;
    let settings = if method == Method::LocalOnly {
        local_only_settings = ServerSettings {
            advertise_host: None,
            advertise_port: None,
            ..settings.clone()
        };
        &local_only_settings
    } else {
        settings
    };

    let region = &settings.region;
    if !is_region_name(region) {
        return Err(ConfigError::Region(region.clone()));
    }

    let mut gate_extra = String::new();
    if let Some(host) = &settings.advertise_host {
        let key = match host.parse::<IpAddr>() {
            Ok(ip) if !ip.is_unspecified() => "advertise_host",
            Err(_) if is_host_name(host) => "advertise_domain",
            _ => return Err(ConfigError::AdvertiseHost(host.clone())),
        };
        let _ = writeln!(gate_extra, "{key} = {}", quote(host));
    }
    match settings.advertise_port {
        Some(0) => return Err(ConfigError::AdvertisePort),
        Some(port) => {
            let _ = writeln!(gate_extra, "advertise_port = {port}");
        }
        None => {}
    }

    let (mut sdk_extra, mut dispatch_extra) = (String::new(), String::new());
    if matches!(method, Method::Frp | Method::Playit) {
        sdk_extra = format!("login_failures_per_address = {TUNNEL_LOGIN_FAILURES}\n");
        dispatch_extra = format!("cur_region_limit_per_minute = {TUNNEL_CUR_REGION_LIMIT}\n");
        let _ = write!(
            gate_extra,
            "\n[gate.kcp]\nconnects_per_second_per_ip = {TUNNEL_CONNECTS_PER_SECOND}\n"
        );
    }

    let services = MULTI_SERVICES.map(quote).join(", ");
    let resources = quote(&resources.to_string_lossy());
    let gate_address = quote(&settings.gate_address());
    let region_quoted = quote(region);
    let (http_port, game_port, admin_port) =
        (settings.http_port, settings.game_port, settings.admin_port);
    let token = match admin {
        AdminToken::Env => format!("token_env = \"{ADMIN_TOKEN_ENV}\""),
        AdminToken::Inline => format!("token = {}", quote(&settings.admin_token)),
    };
    // Open Shen's docs: never let untrusted players create accounts by logging in.
    let local_only = method == Method::LocalOnly;
    let auto_create = local_only || settings.allow_new_accounts;
    // Nobody else reaches a local-only server, so every account on it is the player's.
    if local_only {
        GRANT_ALL.clone_into(&mut sdk_extra);
    }
    // frpc and playit reach the server on loopback, so only the direct methods bind wider.
    let bind = match method {
        Method::LocalOnly | Method::Frp | Method::Playit => "127.0.0.1",
        Method::Lan | Method::Upnp | Method::Tailscale | Method::ZeroTier => "0.0.0.0",
    };

    Ok(format!(
        r#"{COMPASS_HEADER}

[server]
region = {region_quoted}
shutdown_timeout_ms = {DEFAULT_SHUTDOWN_TIMEOUT_MS}

[metrics]
enabled = false

[broker]
kind = "in_process"

[resources]
path = {resources}

[crypto]
keys_dir = "resources/keys"

[sdk]
regions = [{region_quoted}]
auto_create = {auto_create}
gate_address = {gate_address}
{sdk_extra}
[sdk.http]
listen = "{bind}:{http_port}"

[sdk.database]
url = "sqlite://data/accounts.db"

[dispatch]
{dispatch_extra}
[dispatch.regions.{region}]
title = "Open Shen"
accept_versions = ["{ACCEPT_VERSION}"]

[gate]
listen = "{bind}:{game_port}"
{gate_extra}
[node]

[multi]
services = [{services}]

[admin]
listen = "127.0.0.1:{admin_port}"

[[admin.tokens]]
name = "compass"
{token}
permissions = "*"

[dbgate.database]
url = "sqlite://data/region-{region}.db"

[game.tunnel]
listen = "mem"
"#
    ))
}

/// The installer's default for `resources`: local only, with a random inline admin token.
pub fn installer_default(resources: &Path) -> String {
    open_shen_toml(
        &ServerSettings::default(),
        resources,
        Method::LocalOnly,
        AdminToken::Inline,
    )
    .expect("the default settings are valid")
    .replacen(COMPASS_HEADER, INSTALLER_HEADER, 1)
}

/// Writes the installer's default to `path` unless a file is there; the sha256 when it wrote.
pub fn write_default(path: &Path, resources: &Path) -> Result<Option<String>, Error> {
    let dir = path.parent().unwrap_or(Path::new(""));
    std::fs::create_dir_all(dir).map_err(fs_error("create", dir))?;
    let text = installer_default(resources);
    let temp_name = |n: String| dir.join(format!(".open-shen-toml-{n}.part"));
    let written = crate::paths::write_new(temp_name, path, text.as_bytes())?;
    Ok(written.then(|| format!("{:x}", Sha256::digest(&text))))
}

/// Open Shen's region rule: a lowercase word of at most 32 bytes, and never `global`.
pub fn is_region_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name != "global"
        && name.len() <= 32
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Labels of letters, digits, `_` and inner `-`, where dotted digits must be IPv4.
pub fn is_host_name(host: &str) -> bool {
    let valid_label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !host.split('.').all(valid_label) {
        return false;
    }

    let numeric = host
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.');
    !numeric || host.parse::<Ipv4Addr>().is_ok()
}

/// A TOML string, literal when it holds a backslash so Windows paths read as written.
fn quote(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> ServerSettings {
        ServerSettings {
            admin_token: "unused".to_owned(),
            ..ServerSettings::default()
        }
    }

    fn generate(settings: &ServerSettings, method: Method) -> toml::Table {
        open_shen_toml(settings, Path::new("res.zip"), method, AdminToken::Env)
            .expect("valid settings")
            .parse()
            .expect("valid TOML")
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("osi-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_default_settings_match_the_golden_file() {
        let resources = Path::new("/home/user/.local/share/open-shen/resources.zip");
        let text = open_shen_toml(&settings(), resources, Method::LocalOnly, AdminToken::Env);
        assert_eq!(
            text.unwrap(),
            include_str!("../tests/fixtures/open-shen.default.toml")
        );
    }

    #[test]
    fn advertised_values_and_custom_ports_match_the_golden_file() {
        let settings = ServerSettings {
            region: "friends_1".to_owned(),
            http_port: 18080,
            game_port: 22202,
            advertise_host: Some("play.example.org".to_owned()),
            advertise_port: Some(41022),
            ..settings()
        };
        let resources = Path::new(r"C:\Users\Player\AppData\Roaming\Open Shen\resources.zip");
        let text = open_shen_toml(&settings, resources, Method::Frp, AdminToken::Env).unwrap();
        assert_eq!(
            text,
            include_str!("../tests/fixtures/open-shen.advertised.toml")
        );
        assert!(
            !text.contains("unused"),
            "an env token never reaches the file"
        );
    }

    #[test]
    fn an_inline_token_replaces_only_the_env_line() {
        let env = open_shen_toml(
            &settings(),
            Path::new("res.zip"),
            Method::Lan,
            AdminToken::Env,
        );
        let inline = open_shen_toml(
            &settings(),
            Path::new("res.zip"),
            Method::Lan,
            AdminToken::Inline,
        );
        let swapped = env.unwrap().replace(
            "token_env = \"OPEN_SHEN_ADMIN_TOKEN\"",
            "token = \"unused\"",
        );
        assert_eq!(inline.unwrap(), swapped);
    }

    #[test]
    fn the_installer_default_runs_alone_on_loopback() {
        let text = installer_default(Path::new(r"C:\Open Shen\resources.zip"));
        assert!(text.starts_with(&format!("{INSTALLER_HEADER}\n\n[server]")));
        let table: toml::Table = text.parse().expect("valid TOML");
        assert_eq!(
            table["resources"]["path"].as_str(),
            Some(r"C:\Open Shen\resources.zip")
        );
        let token = &table["admin"]["tokens"][0];
        assert_eq!(token["token"].as_str().map(str::len), Some(64));
        assert!(token.get("token_env").is_none(), "set exactly one");
        assert_eq!(table["admin"]["listen"].as_str(), Some("127.0.0.1:22400"));
        assert_eq!(
            table["sdk"]["http"]["listen"].as_str(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(table["sdk"]["auto_create"].as_bool(), Some(true));
    }

    #[test]
    fn each_installer_default_gets_its_own_token() {
        let resources = Path::new("res.zip");
        assert_ne!(installer_default(resources), installer_default(resources));
    }

    #[test]
    fn write_default_never_replaces_an_existing_file() {
        let dir = temp_dir("write");
        let path = dir.join("server").join("open-shen.toml");
        let resources = dir.join("resources.zip");

        let sha = write_default(&path, &resources).unwrap();
        let written = std::fs::read(&path).unwrap();
        assert_eq!(sha, Some(format!("{:x}", Sha256::digest(&written))));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        std::fs::write(&path, "# mine\n").unwrap();
        assert_eq!(write_default(&path, &resources).unwrap(), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# mine\n");
        let files = std::fs::read_dir(dir.join("server")).unwrap().count();
        assert_eq!(files, 1, "no temp file left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reachable_server_creates_accounts_only_when_allowed() {
        for method in [
            Method::Lan,
            Method::Upnp,
            Method::Frp,
            Method::Playit,
            Method::Tailscale,
            Method::ZeroTier,
        ] {
            for allow_new_accounts in [false, true] {
                let table = generate(
                    &ServerSettings {
                        allow_new_accounts,
                        ..settings()
                    },
                    method,
                );
                assert_eq!(
                    table["sdk"]["auto_create"].as_bool(),
                    Some(allow_new_accounts),
                    "{method:?}"
                );
                assert!(
                    !table["sdk"]
                        .as_table()
                        .unwrap()
                        .contains_key("default_permissions"),
                    "{method:?} grants nothing by default"
                );
            }
        }
    }

    #[test]
    fn only_the_direct_methods_bind_every_interface() {
        for (method, bind) in [
            (Method::LocalOnly, "127.0.0.1"),
            (Method::Lan, "0.0.0.0"),
            (Method::Upnp, "0.0.0.0"),
            (Method::Frp, "127.0.0.1"),
            (Method::Playit, "127.0.0.1"),
            (Method::Tailscale, "0.0.0.0"),
            (Method::ZeroTier, "0.0.0.0"),
        ] {
            let table = generate(&settings(), method);
            assert_eq!(
                table["sdk"]["http"]["listen"].as_str(),
                Some(format!("{bind}:8080").as_str()),
                "{method:?} HTTP"
            );
            assert_eq!(
                table["gate"]["listen"].as_str(),
                Some(format!("{bind}:22102").as_str()),
                "{method:?} game"
            );
        }
    }

    #[test]
    fn an_advertised_ip_goes_to_advertise_host_and_a_name_to_advertise_domain() {
        for (host, key, gate_address) in [
            ("fd00::5", "advertise_host", "[fd00::5]:22102"),
            ("203.0.113.9", "advertise_host", "203.0.113.9:22102"),
            (
                "play.example.org",
                "advertise_domain",
                "play.example.org:22102",
            ),
        ] {
            let settings = ServerSettings {
                advertise_host: Some(host.to_owned()),
                ..settings()
            };
            let table = generate(&settings, Method::Lan);
            let gate = table["gate"].as_table().expect("[gate]");
            assert_eq!(gate.get(key).and_then(|v| v.as_str()), Some(host), "{host}");
            assert_eq!(gate.len(), 2, "{host}: listen and {key} only");
            assert_eq!(table["sdk"]["gate_address"].as_str(), Some(gate_address));
        }
    }

    #[test]
    fn a_local_only_server_ignores_the_advertised_values() {
        let settings = ServerSettings {
            advertise_host: Some("play.example.org".to_owned()),
            advertise_port: Some(41022),
            ..settings()
        };
        let table = generate(&settings, Method::LocalOnly);
        let gate = table["gate"].as_table().expect("[gate]");
        assert_eq!(gate.len(), 1, "listen only: {gate:?}");
        assert_eq!(
            table["sdk"]["gate_address"].as_str(),
            Some("127.0.0.1:22102")
        );
    }

    #[test]
    fn an_advertised_value_open_shen_would_refuse_is_an_error() {
        let res = Path::new("res.zip");
        for host in ["0.0.0.0", "::", "bad host", "-x.org", "[::1]", ""] {
            let settings = ServerSettings {
                advertise_host: Some(host.to_owned()),
                ..settings()
            };
            let result = open_shen_toml(&settings, res, Method::Lan, AdminToken::Env);
            assert!(
                matches!(result, Err(ConfigError::AdvertiseHost(_))),
                "{host:?} accepted"
            );
        }

        let settings = ServerSettings {
            advertise_port: Some(0),
            ..settings()
        };
        let result = open_shen_toml(&settings, res, Method::Lan, AdminToken::Env);
        assert!(
            matches!(result, Err(ConfigError::AdvertisePort)),
            "port 0 accepted"
        );
    }

    #[test]
    fn a_tunnelled_server_raises_the_per_address_limits_every_player_shares() {
        for method in [Method::Frp, Method::Playit, Method::Lan] {
            let table = generate(&settings(), method);
            let failures = table["sdk"].get("login_failures_per_address");
            let connects = table["gate"]
                .get("kcp")
                .and_then(|kcp| kcp.get("connects_per_second_per_ip"));
            if method == Method::Lan {
                assert_eq!((failures, connects), (None, None), "Open Shen's defaults");
            } else {
                assert_eq!(failures.and_then(toml::Value::as_integer), Some(1000));
                assert_eq!(connects.and_then(toml::Value::as_integer), Some(500));
                let per_minute = table["dispatch"].get("cur_region_limit_per_minute");
                assert_eq!(per_minute.and_then(toml::Value::as_integer), Some(1000));
            }
        }
    }

    #[test]
    fn a_region_open_shen_would_refuse_is_an_error() {
        for region in ["", "global", "Dev", "1dev", "dev-1", &"a".repeat(33)] {
            let settings = ServerSettings {
                region: region.to_owned(),
                ..settings()
            };
            let result = open_shen_toml(
                &settings,
                Path::new("res.zip"),
                Method::LocalOnly,
                AdminToken::Env,
            );
            assert!(
                matches!(result, Err(ConfigError::Region(_))),
                "{region:?} accepted"
            );
        }
    }
}
