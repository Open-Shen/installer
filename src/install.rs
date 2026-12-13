use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use open_shen_install::astrolabe::{self, Note};
use open_shen_install::config::{Config, Edition};
use open_shen_install::locations::{self, Locations, Server};
use open_shen_install::net::{self, Stream};
use open_shen_install::state::{self, FlatpakGrant, State};
use open_shen_install::{detect, gm, keys, paths, server_config};

use crate::system;

pub enum Event {
    /// Step `index` of `count` started.
    Step {
        index: usize,
        count: usize,
        label: String,
    },
    /// Progress within the current step, 0 to 1.
    Fraction(f32),
    Log(String),
    /// Something went sideways but the job carries on.
    Warn(String),
}

pub type Report<'a> = &'a (dyn Fn(Event) + Sync);

impl From<Note> for Event {
    fn from(note: Note) -> Self {
        match note {
            Note::Log(line) => Event::Log(line),
            Note::Warn(line) => Event::Warn(line),
        }
    }
}

fn log(report: Report, msg: impl Into<String>) {
    report(Event::Log(msg.into()));
}

fn warn(report: Report, msg: impl Into<String>) {
    report(Event::Warn(msg.into()));
}

/// Starts the game after a fully offline install, the one-click finish; true once it's started.
pub fn launch_game(state: &State, report: Report) -> bool {
    let c = &state.config;
    if !(c.patch_game && c.edition == Edition::Offline) {
        return false;
    }
    let Some(exe) = c.game_dir.as_deref().and_then(paths::game_exe) else {
        return false;
    };
    if std::env::var_os("OPEN_SHEN_SANDBOX").is_some() {
        log(report, format!("Sandbox: would start {}", exe.display()));
        return true;
    }
    match system::launch_game(&exe, state.wine_prefix.as_deref()) {
        Ok(()) => {
            log(report, format!("Started {}", exe.display()));
            true
        }
        Err(e) => {
            warn(report, format!("Couldn't start the game: {e:#}"));
            false
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Prepare,
    RestorePrevious,
    Download(Stream),
    ServerKeys,
    ServerConfig,
    Patch,
    TrustServer,
    CopyInstaller,
    Shortcut,
    Registry,
    Programs,
    Finish,
}

impl Step {
    fn label(self) -> String {
        match self {
            Step::Prepare => "Preparing folders".into(),
            Step::RestorePrevious => "Restoring the previously patched game".into(),
            Step::Download(s) => format!("Downloading {}", s.label()),
            Step::ServerKeys => "Creating server keys".into(),
            Step::ServerConfig => "Writing the server config".into(),
            Step::Patch => "Patching the game".into(),
            Step::TrustServer => "Updating the trusted server".into(),
            Step::CopyInstaller => "Copying the uninstaller".into(),
            Step::Shortcut => "Adding the YS Compass shortcut".into(),
            Step::Registry => "Saving install locations".into(),
            Step::Programs => "Adding Open Shen to installed apps".into(),
            Step::Finish => "Finishing up".into(),
        }
    }
}

fn plan(c: &Config) -> Vec<Step> {
    let mut steps = vec![Step::Prepare];
    if c.install_server {
        steps.extend([
            Step::ServerKeys,
            Step::ServerConfig,
            Step::Download(Stream::Resources),
        ]);
    }
    if c.install_launcher {
        steps.push(Step::Download(Stream::Compass));
    }
    if c.patch_game {
        steps.push(Step::Download(Stream::Client(c.edition)));
    }
    if c.patch_game && c.gm_panel {
        steps.push(Step::Download(Stream::Gm));
    }
    // Last, so no other step can fail between a new exe and the one that trusts its hash.
    if c.install_server {
        steps.push(Step::Download(Stream::Bin));
    }
    if c.patch_game {
        steps.push(Step::Patch);
    }
    // After the patch step, so a drop there never costs a second UAC prompt here.
    if c.install_server && !writes_server(c) {
        steps.push(Step::TrustServer);
    }
    let optional = [
        (c.copy_installer, Step::CopyInstaller),
        (c.shortcut, Step::Shortcut),
        (c.registry, Step::Registry),
        (c.add_to_programs, Step::Programs),
    ];
    steps.extend(optional.into_iter().filter(|(on, _)| *on).map(|(_, s)| s));
    steps.push(Step::Finish);
    steps
}

fn client_staging(install_dir: &Path) -> PathBuf {
    install_dir.join("open-shen-client.dll")
}

fn gm_staging(install_dir: &Path) -> PathBuf {
    install_dir.join("open-shen-gm.dll")
}

/// Fills in what the user left to us: the game folder and, on Linux, its Wine prefix.
/// scripts/sandbox.py sets OPEN_SHEN_SANDBOX so a picked real game can't be touched.
fn sandbox_guard(config: &Config) -> Result<()> {
    let Some(root) = std::env::var_os("OPEN_SHEN_SANDBOX").map(PathBuf::from) else {
        return Ok(());
    };
    let paths = [
        Some(&config.install_dir),
        Some(&config.user_dir),
        config.game_dir.as_ref(),
        config.wine_prefix.as_ref(),
    ];
    if let Some(outside) = paths.into_iter().flatten().find(|p| !p.starts_with(&root)) {
        bail!(
            "Sandbox: {} is outside {}. Pick the sandbox game.",
            outside.display(),
            root.display()
        );
    }
    Ok(())
}

/// The config with its blanks filled in, the game's Wine prefix, and its Flatpak launcher.
pub fn resolve(mut config: Config) -> Result<(Config, Option<PathBuf>, Vec<String>)> {
    config = config.normalized();
    if config.patch_game && config.game_dir.is_none() {
        config.game_dir = detect::find_game().map(|g| g.game_dir);
    }
    config.install_dir = absolute(config.install_dir);
    config.user_dir = absolute(config.user_dir);
    config.game_dir = config.game_dir.map(absolute);
    config.wine_prefix = config.wine_prefix.map(absolute);
    let problems = config.problems();
    if !problems.is_empty() {
        bail!("{}", problems.join(" "));
    }
    sandbox_guard(&config)?;
    let prefix = config.wine_prefix.clone().or_else(|| {
        config
            .game_dir
            .as_deref()
            .filter(|_| config.registry)
            .and_then(detect::wine_prefix_for)
    });
    if cfg!(not(windows))
        && config.patch_game
        && config.edition == Edition::Offline
        && config.registry
        && prefix.is_none()
    {
        bail!(
            "Couldn't find the game's Wine prefix, which the offline edition needs. \
             Set wine_prefix in the config or choose the patch edition."
        );
    }
    let flatpak_apps = flatpak_targets(&config, detect::flatpak_apps_for);
    Ok((config, prefix, flatpak_apps))
}

/// The Flatpak apps to grant the install folders to; only the offline edition's server needs it.
fn flatpak_targets(c: &Config, lookup: impl Fn(&Path) -> Vec<String>) -> Vec<String> {
    let game = c.game_dir.as_deref().filter(|_| writes_server(c));
    game.map(lookup).unwrap_or_default()
}

/// Empty stays empty so problems() can still ask for a folder.
fn absolute(path: PathBuf) -> PathBuf {
    if path.as_os_str().is_empty() {
        path
    } else {
        std::path::absolute(&path).unwrap_or(path)
    }
}

/// The game a previous install patched that this one won't patch.
fn stale_game(prior: Option<&State>, config: &Config) -> Option<PathBuf> {
    let old = prior
        .filter(|p| p.config.patch_game)?
        .config
        .game_dir
        .clone()?;
    let kept = config.patch_game
        && config
            .game_dir
            .as_deref()
            .is_some_and(|new| same_file(&old, new) || old == new);
    (!kept).then_some(old)
}

pub fn install(config: Config, report: Report) -> Result<()> {
    let (config, wine_prefix, flatpak_apps) = resolve(config)?;
    let prior = state::read(&config.install_dir).or_else(state::find_installed);
    let mut steps = plan(&config);
    if stale_game(prior.as_ref(), &config).is_some() {
        steps.insert(1, Step::RestorePrevious);
    }
    let mut client_sha = prior.as_ref().and_then(|p| p.client_sha256.clone());
    let mut config_sha = prior.as_ref().and_then(|p| p.server_config_sha256.clone());
    let mut flatpaks = Flatpaks {
        apps: flatpak_apps,
        granted: Vec::new(),
    };
    for (index, step) in steps.iter().copied().enumerate() {
        report(Event::Step {
            index,
            count: steps.len(),
            label: step.label(),
        });
        let result = run_step(
            step,
            &config,
            prior.as_ref(),
            wine_prefix.as_deref(),
            &mut flatpaks,
            &mut client_sha,
            &mut config_sha,
            report,
        );
        if let (Err(e), Step::Download(Stream::Gm)) = (&result, step) {
            // Gone, so the patch step leaves the game's panel alone.
            let _ = paths::remove_file_quiet(&gm_staging(&config.install_dir));
            warn(report, format!("Couldn't download the GM panel: {e:#}"));
            continue;
        }
        result.with_context(|| format!("{} failed", step.label()))?;
        report(Event::Fraction(1.0));
    }
    Ok(())
}

/// The Flatpak apps holding the game, and those whose grant this install made.
struct Flatpaks {
    apps: Vec<String>,
    granted: Vec<String>,
}

fn run_step(
    step: Step,
    c: &Config,
    prior: Option<&State>,
    wine_prefix: Option<&Path>,
    flatpaks: &mut Flatpaks,
    client_sha: &mut Option<String>,
    config_sha: &mut Option<String>,
    report: Report,
) -> Result<()> {
    match step {
        Step::Prepare => {
            std::fs::create_dir_all(&c.install_dir)
                .with_context(|| format!("create {}", c.install_dir.display()))?;
            log(
                report,
                format!("Install folder: {}", c.install_dir.display()),
            );
            if c.install_server {
                std::fs::create_dir_all(&c.user_dir)
                    .with_context(|| format!("create {}", c.user_dir.display()))?;
                let marker = c.user_dir.join(paths::DATA_MARKER);
                std::fs::write(&marker, b"")
                    .with_context(|| format!("write {}", marker.display()))?;
                log(report, format!("Data folder: {}", c.user_dir.display()));
            }
            if let Some(game) = &c.game_dir {
                log(report, format!("Game folder: {}", game.display()));
            }
            Ok(())
        }
        Step::RestorePrevious => {
            let old = stale_game(prior, c).expect("planned only when a previous game is stale");
            // The backup sits in the folder that patched it, which a repair may have moved.
            let from = prior.map_or(&c.install_dir, |p| &p.config.install_dir);
            let server = restore_key(c, prior, wine_prefix);
            let old_prefix = prior.and_then(|p| p.wine_prefix.as_deref());
            restore_game_elevating(
                &old,
                from,
                client_sha.as_deref(),
                &server,
                old_prefix,
                report,
            )?;
            *client_sha = None;
            Ok(())
        }
        Step::Download(stream) => {
            let dest = match stream {
                Stream::Bin => paths::server_exe(&c.install_dir),
                Stream::Compass | Stream::CompassAppImage => paths::compass_exe(&c.install_dir),
                Stream::Resources => c.user_dir.join("resources.zip"),
                Stream::Client(_) => client_staging(&c.install_dir),
                Stream::Gm => gm_staging(&c.install_dir),
            };
            let custom = c
                .resources_url
                .as_ref()
                .filter(|_| stream == Stream::Resources);
            let manifest = match custom {
                Some(_) => None,
                None => net::fetch_manifest(&c.autopatch_url, stream)
                    .map_err(anyhow::Error::from)
                    .inspect_err(|e| {
                        warn(
                            report,
                            format!("No manifest, downloading unverified: {e:#}"),
                        )
                    })
                    .ok(),
            };
            let version = stream.version(c);
            let dl = match custom {
                Some(url) => net::Download {
                    url: url.clone(),
                    expect: None,
                },
                None => net::plan(&c.autopatch_url, stream, version, manifest.as_ref())?,
            };
            log(report, format!("GET {}", dl.url));
            let hash = net::download(&dl, &dest, |done, total| {
                if let Some(total) = total.filter(|t| *t > 0) {
                    report(Event::Fraction(done as f32 / total as f32));
                }
                ControlFlow::Continue(())
            })?;
            log(report, format!("Saved {} (sha256 {hash})", dest.display()));
            if matches!(stream, Stream::Bin | Stream::Compass) {
                system::make_executable(&dest)?;
            }
            Ok(())
        }
        Step::ServerKeys => {
            let dir = keys::dir(&c.user_dir);
            for key in keys::place(&dir)? {
                log(report, format!("Wrote {}", key.display()));
            }
            for file in keys::rejected(&dir) {
                warn(
                    report,
                    format!(
                        "The server won't start until {} is moved out: client keys need \
                         a number of their own as their name, then .der or .pem",
                        file.display()
                    ),
                );
            }
            Ok(())
        }
        Step::ServerConfig => {
            let path = c.user_dir.join("server").join("open-shen.toml");
            let resources = c.user_dir.join("resources.zip");
            let wrote = server_config::write_default(&path, &resources)?;
            let verb = if wrote.is_some() { "Wrote" } else { "Kept" };
            log(report, format!("{verb} {}", path.display()));
            if wrote.is_some() {
                *config_sha = wrote;
            }
            Ok(())
        }
        Step::Patch => {
            let game = c
                .game_dir
                .as_deref()
                .expect("resolve() requires a game folder to patch");
            let staged = client_staging(&c.install_dir);
            let panel = c.gm_panel.then(|| gm_staging(&c.install_dir));
            if writes_server(c) {
                // Only a moved Wine prefix gets here with a drop, and Wine never needs UAC.
                let old_prefix = prior.and_then(|p| p.wine_prefix.as_deref());
                restore_key(c, prior, wine_prefix).apply(&c.install_dir, old_prefix, report)?;
            }
            let (server, prefix) = patch_key(c, prior, wine_prefix);
            let new_sha = patch_game_elevating(
                game,
                &staged,
                panel.as_deref(),
                &c.install_dir,
                client_sha.as_deref(),
                &server,
                prefix,
                report,
            )?;
            *client_sha = Some(new_sha);
            write_state(
                c,
                client_sha,
                config_sha,
                wine_prefix,
                flatpak_grant(prior, c, &flatpaks.granted),
            )?;
            // Here rather than in the elevated step, which only touches the game and HKLM.
            astrolabe::back_up(game, &c.install_dir)?;
            paths::remove_file_quiet(&gm_staging(&c.install_dir))?;
            Ok(paths::remove_file_quiet(&staged)?)
        }
        Step::TrustServer => {
            let prefix = kept_prefix(prior, wine_prefix);
            // A refused UAC prompt mustn't cost the uninstaller and state the steps after this.
            if let Err(e) = trust_server_elevating(&c.install_dir, prefix, report) {
                warn(
                    report,
                    format!("Couldn't update the trusted server hash: {e:#}"),
                );
            }
            Ok(())
        }
        Step::CopyInstaller => {
            let me = std::env::current_exe()?;
            let dest = paths::installer_exe(&c.install_dir);
            if same_file(&me, &dest) {
                log(report, "Already running the installed copy");
                return Ok(());
            }
            std::fs::copy(&me, &dest).with_context(|| format!("copy to {}", dest.display()))?;
            system::make_executable(&dest)
        }
        Step::Shortcut => system::create_shortcut(&paths::compass_exe(&c.install_dir)),
        Step::Registry => {
            if cfg!(not(windows)) && wine_prefix.is_none() {
                warn(
                    report,
                    "Couldn't find the game's Wine prefix; only install.toml was written",
                );
            }
            locations::write(&locations(c), wine_prefix)?;
            // The sandbox hides both folders from the game; a failed grant mustn't undo the install.
            let granted = grant_flatpaks(c, &flatpaks.apps, report);
            flatpaks.granted.extend(granted);
            Ok(())
        }
        Step::Programs => {
            system::add_to_programs(&paths::installer_exe(&c.install_dir), &c.install_dir)
        }
        Step::Finish => {
            let prefix = kept_prefix(prior, wine_prefix);
            write_state(
                c,
                client_sha,
                config_sha,
                prefix,
                flatpak_grant(prior, c, &flatpaks.granted),
            )
        }
    }
}

/// Grants each app the install folders; a refusal warns, since it mustn't undo the install.
fn grant_flatpaks(c: &Config, apps: &[String], report: Report) -> Vec<String> {
    let mut granted = Vec::new();
    for app in apps {
        match system::grant_flatpak_access(app, &[&c.install_dir, &c.user_dir]) {
            Ok(()) => granted.push(app.clone()),
            Err(e) => warn(
                report,
                format!("{app} can't see the Open Shen folders: {e:#}"),
            ),
        }
    }
    granted
}

/// A run with no game to find a prefix from keeps the one the last install used.
fn kept_prefix<'a>(prior: Option<&'a State>, wine_prefix: Option<&'a Path>) -> Option<&'a Path> {
    wine_prefix.or(prior.and_then(|p| p.wine_prefix.as_deref()))
}

/// What the last install granted plus what this one did, so a reinstall forgets nothing.
fn flatpak_grant(prior: Option<&State>, c: &Config, granted: &[String]) -> FlatpakGrant {
    let mut grant = prior.map(|p| p.flatpak.clone()).unwrap_or_default();
    for app in granted {
        if !grant.apps.contains(app) {
            grant.apps.push(app.clone());
        }
    }
    let dirs = [&c.install_dir, &c.user_dir];
    for dir in dirs.into_iter().filter(|_| !granted.is_empty()) {
        if !grant.dirs.contains(dir) {
            grant.dirs.push(dir.clone());
        }
    }
    grant
}

/// Takes the grants back; a failure warns, since uninstall has the folders to delete.
fn revoke_flatpaks(grant: &FlatpakGrant, report: Report) {
    let dirs: Vec<&Path> = grant.dirs.iter().map(PathBuf::as_path).collect();
    for app in &grant.apps {
        if let Err(e) = system::revoke_flatpak_access(app, &dirs) {
            warn(report, format!("Couldn't take back {app}'s access: {e:#}"));
        }
    }
}

fn write_state(
    c: &Config,
    client_sha: &Option<String>,
    config_sha: &Option<String>,
    wine_prefix: Option<&Path>,
    flatpak: FlatpakGrant,
) -> Result<()> {
    let state = State {
        installer_version: env!("CARGO_PKG_VERSION").into(),
        config: Config {
            purge_user_data: false,
            ..c.clone()
        },
        client_sha256: client_sha.clone().filter(|_| c.patch_game),
        server_config_sha256: config_sha.clone(),
        wine_prefix: wine_prefix.map(Path::to_path_buf),
        flatpak,
    };
    state::write(&state)?;
    Ok(())
}

fn locations(c: &Config) -> Locations {
    Locations {
        install_dir: c.install_dir.clone(),
        user_dir: c.user_dir.clone(),
        game_dir: c.game_dir.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// What a patch or restore does to the HKLM values the offline client trusts.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerKey {
    Keep,
    /// Hash the installed server and point the client at it and this data folder.
    Write(PathBuf),
    /// Drop the values while they point at the server in this install folder.
    Drop(PathBuf),
}

/// Only the offline edition with install locations points the client at the server.
fn writes_server(c: &Config) -> bool {
    c.patch_game && c.edition == Edition::Offline && c.registry
}

impl ServerKey {
    /// The trailing arguments of `__patch` and `__restore`.
    fn to_args(&self) -> Vec<String> {
        match self {
            Self::Keep => Vec::new(),
            Self::Write(user_dir) => vec![format!("--server={}", user_dir.display())],
            Self::Drop(owner) => vec![format!("--drop-server={}", owner.display())],
        }
    }

    pub fn from_args(args: &[String]) -> Result<Self> {
        match args {
            [] => Ok(Self::Keep),
            [arg] => {
                if let Some(user_dir) = arg.strip_prefix("--server=") {
                    Ok(Self::Write(user_dir.into()))
                } else if let Some(owner) = arg.strip_prefix("--drop-server=") {
                    Ok(Self::Drop(owner.into()))
                } else {
                    bail!("bad server argument {arg:?}")
                }
            }
            _ => bail!("bad server arguments {args:?}"),
        }
    }

    fn needs_admin(&self, install_dir: &Path) -> Result<bool> {
        Ok(match self {
            Self::Keep => false,
            Self::Write(user_dir) => {
                let server = Server::hash(install_dir, user_dir)?;
                locations::server_needs_admin(Some(&server), install_dir)
            }
            Self::Drop(owner) => locations::server_needs_admin(None, owner),
        })
    }

    /// Runs before the game is touched, elevated on Windows when HKLM needs it.
    pub fn apply(
        &self,
        install_dir: &Path,
        wine_prefix: Option<&Path>,
        report: Report,
    ) -> Result<()> {
        match self {
            Self::Keep => {}
            Self::Write(user_dir) => {
                let server = Server::hash(install_dir, user_dir)?;
                locations::write_server(&server, wine_prefix)?;
                log(
                    report,
                    format!(
                        "Trusted {} (sha256 {}) for the offline client",
                        server.exe.display(),
                        server.sha256
                    ),
                );
            }
            Self::Drop(owner) => locations::remove_server(owner, wine_prefix)?,
        }
        Ok(())
    }
}

/// Drops what the last install wrote, in its prefix, unless this one rewrites them in place.
fn restore_key(c: &Config, prior: Option<&State>, wine_prefix: Option<&Path>) -> ServerKey {
    match prior.filter(|p| writes_server(&p.config)) {
        Some(p) if !(writes_server(c) && p.wine_prefix.as_deref() == wine_prefix) => {
            ServerKey::Drop(p.config.install_dir.clone())
        }
        _ => ServerKey::Keep,
    }
}

/// The patch step's key and the prefix it goes to; drops happen where the last install wrote.
fn patch_key<'a>(
    c: &Config,
    prior: Option<&'a State>,
    wine_prefix: Option<&'a Path>,
) -> (ServerKey, Option<&'a Path>) {
    if writes_server(c) {
        return (ServerKey::Write(c.user_dir.clone()), wine_prefix);
    }
    match restore_key(c, prior, wine_prefix) {
        ServerKey::Keep => (ServerKey::Keep, None),
        drop => (drop, prior.and_then(|p| p.wine_prefix.as_deref())),
    }
}

/// What `__server` gets after its error file.
pub fn server_args(install_dir: &Path) -> Vec<String> {
    vec![install_dir.display().to_string()]
}

pub fn server_dir_arg(args: &[String]) -> Result<&Path> {
    let [install_dir] = args else {
        bail!("bad __server arguments")
    };
    Ok(Path::new(install_dir))
}

fn trust_server_elevating(
    install_dir: &Path,
    wine_prefix: Option<&Path>,
    report: Report,
) -> Result<()> {
    let Some(server) = locations::rehashed(install_dir, wine_prefix)? else {
        return Ok(());
    };
    if !locations::server_needs_admin(Some(&server), install_dir) {
        return trust_server(install_dir, wine_prefix, report);
    }
    log(
        report,
        "Updating the trusted server needs administrator permission, asking Windows",
    );
    run_elevated("server", &server_args(install_dir))
}

/// The elevated `__server`: hashes the exe itself and changes only values already naming it.
pub fn trust_server(install_dir: &Path, wine_prefix: Option<&Path>, report: Report) -> Result<()> {
    if let Some(server) = locations::rehashed(install_dir, wine_prefix)? {
        locations::write_server(&server, wine_prefix)?;
        log(
            report,
            format!(
                "Trusted {} (sha256 {}) for the offline client",
                server.exe.display(),
                server.sha256
            ),
        );
    }
    Ok(())
}

fn needs_elevation(dir: &Path) -> bool {
    cfg!(windows)
        && paths::check_writable(dir)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// Places the GM panel when given one, else takes ours out; failures only warn.
pub fn apply_gm(game: &Path, panel: Option<&Path>, report: Report) {
    match panel {
        // The download failed and said so, so we leave whatever panel is there.
        Some(panel) if !panel.exists() => {}
        Some(panel) => match gm::place(game, panel) {
            Ok(()) => log(
                report,
                format!(
                    "Installed the GM panel as {}",
                    game.join(gm::ENTRY).display()
                ),
            ),
            Err(e) => warn(report, format!("Couldn't install the GM panel: {e}")),
        },
        None => {
            if let Err(e) = gm::remove(game) {
                warn(report, format!("Couldn't remove the GM panel: {e}"));
            }
        }
    }
}

fn patch_game_elevating(
    game: &Path,
    client: &Path,
    panel: Option<&Path>,
    install_dir: &Path,
    prior: Option<&str>,
    server: &ServerKey,
    wine_prefix: Option<&Path>,
    report: Report,
) -> Result<String> {
    let plugins = paths::astrolabe(game).and_then(|a| a.parent().map(Path::to_path_buf));
    if !(needs_elevation(game)
        || plugins.as_deref().is_some_and(needs_elevation)
        || server.needs_admin(install_dir)?)
    {
        // Key first, so a failure here leaves the game unpatched and the state still true.
        server.apply(install_dir, wine_prefix, report)?;
        let note = |note: Note| report(note.into());
        let sha = astrolabe::patch_game(game, client, install_dir, prior, &note)?;
        apply_gm(game, panel, report);
        return Ok(sha);
    }
    log(
        report,
        "Patching needs administrator permission, asking Windows",
    );
    let mut args = [
        game.display().to_string(),
        client.display().to_string(),
        install_dir.display().to_string(),
        prior.unwrap_or("-").to_string(),
        panel.map_or("-".into(), |p| p.display().to_string()),
    ]
    .to_vec();
    args.extend(server.to_args());
    run_elevated("patch", &args)?;
    Ok(astrolabe::sha256_file(client)?)
}

fn restore_game_elevating(
    game: &Path,
    install_dir: &Path,
    client_sha: Option<&str>,
    server: &ServerKey,
    wine_prefix: Option<&Path>,
    report: Report,
) -> Result<()> {
    let plugins = paths::astrolabe(game).and_then(|a| a.parent().map(Path::to_path_buf));
    if !(needs_elevation(game)
        || plugins.as_deref().is_some_and(needs_elevation)
        || server.needs_admin(install_dir)?)
    {
        // Dropped first, so a failed restore doesn't leave the values behind.
        server.apply(install_dir, wine_prefix, report)?;
        apply_gm(game, None, report);
        let note = |note: Note| report(note.into());
        return Ok(astrolabe::restore_game(
            game,
            install_dir,
            client_sha,
            &note,
        )?);
    }
    log(
        report,
        "Restoring needs administrator permission, asking Windows",
    );
    let mut args = [
        game.display().to_string(),
        install_dir.display().to_string(),
        client_sha.unwrap_or("-").to_string(),
    ]
    .to_vec();
    args.extend(server.to_args());
    run_elevated("restore", &args)
}

pub fn elevated_error_file() -> PathBuf {
    std::env::temp_dir().join(format!("open-shen-elevated-{}.txt", std::process::id()))
}

/// The elevated step writes its error only to a file `elevated_error_file` could have named.
pub fn is_elevated_error_file(path: &Path) -> bool {
    let pid = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("open-shen-elevated-")?.strip_suffix(".txt"));
    path.parent() == Some(std::env::temp_dir().as_path())
        && pid.is_some_and(|pid| pid.parse::<u32>().is_ok())
}

/// Runs `__<step>` elevated and reads its error back from the file `report_to` writes.
fn run_elevated(step: &str, args: &[String]) -> Result<()> {
    let error_file = elevated_error_file();
    paths::remove_file_quiet(&error_file)?;
    let (command, error_path) = (format!("__{step}"), error_file.display().to_string());
    let mut all = vec![command.as_str(), error_path.as_str()];
    all.extend(args.iter().map(String::as_str));
    let code = system::run_elevated(&all)?;
    let error = std::fs::read_to_string(&error_file).ok();
    let _ = paths::remove_file_quiet(&error_file);
    match error {
        _ if code == 0 => Ok(()),
        Some(error) => bail!("the elevated {step} step failed: {error}"),
        None => bail!("the elevated {step} step exited with code {code}"),
    }
}

type UninstallStep<'a> = (&'a str, Box<dyn Fn() -> Result<()> + 'a>);

pub fn uninstall(state: &State, purge_user_data: bool, report: Report) -> Result<()> {
    let c = &state.config;
    sandbox_guard(c)?;
    let mut steps: Vec<UninstallStep> = Vec::new();
    if let (true, Some(game)) = (c.patch_game, c.game_dir.as_deref()) {
        // Runs first and aborts on failure, so the backup in the install folder survives.
        let sha = state.client_sha256.as_deref();
        steps.push((
            "Restoring the game",
            Box::new(move || {
                let prefix = state.wine_prefix.as_deref();
                let server = if writes_server(c) {
                    ServerKey::Drop(c.install_dir.clone())
                } else {
                    ServerKey::Keep
                };
                restore_game_elevating(game, &c.install_dir, sha, &server, prefix, report)
            }),
        ));
    }
    if !state.flatpak.apps.is_empty() {
        steps.push((
            "Revoking Flatpak access",
            Box::new(|| {
                revoke_flatpaks(&state.flatpak, report);
                Ok(())
            }),
        ));
    }
    steps.push(("Removing shortcuts", Box::new(system::remove_shortcut)));
    if purge_user_data {
        steps.push((
            "Deleting server data",
            Box::new(|| remove_user_dir(&c.user_dir, report)),
        ));
    }
    // Locations go last so a failed delete can still find the install and retry.
    steps.push((
        "Deleting Open Shen",
        Box::new(|| remove_install_dir(&c.install_dir, report)),
    ));
    if cfg!(windows) {
        steps.push((
            "Removing the installed apps entry",
            Box::new(system::remove_from_programs),
        ));
    }
    steps.push((
        "Removing install locations",
        Box::new(|| Ok(locations::remove(state.wine_prefix.as_deref())?)),
    ));
    for (index, (label, run)) in steps.iter().enumerate() {
        report(Event::Step {
            index,
            count: steps.len(),
            label: (*label).into(),
        });
        run().with_context(|| format!("{label} failed"))?;
        report(Event::Fraction(1.0));
    }
    if !purge_user_data && c.install_server {
        log(
            report,
            format!("Kept server data in {}", c.user_dir.display()),
        );
    }
    Ok(())
}

/// Deletes only what install put there, state file last, then the folder if that left it empty.
fn remove_install_dir(dir: &Path, report: Report) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        r => r.with_context(|| format!("read {}", dir.display()))?,
    };
    // Windows can't delete the exe it is running from, so that one waits for exit.
    let running = std::env::current_exe().ok().filter(|_| cfg!(windows));
    let mut deferred = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let ours = entry.file_name().to_str().is_some_and(paths::is_ours);
        if !ours || !entry.file_type().is_ok_and(|t| t.is_file()) || path == paths::state_file(dir)
        {
            continue;
        }
        if running.as_deref().is_some_and(|me| same_file(me, &path)) {
            deferred = Some(path);
            continue;
        }
        match paths::remove_file_quiet(&path) {
            // A running server or YS Compass keeps its exe locked on Windows.
            Err(e) if cfg!(windows) => warn(
                report,
                format!(
                    "Couldn't delete {}: {e:#}. Close it and delete it by hand.",
                    path.display()
                ),
            ),
            r => r?,
        }
    }
    paths::remove_file_quiet(&paths::state_file(dir))?;
    // Best effort from here: the state is gone, so failing now would strand a half-uninstall.
    if let Some(exe) = deferred {
        log(
            report,
            format!("{} is removed once the installer closes", exe.display()),
        );
        if let Err(e) = system::delete_after_exit(&exe, dir) {
            warn(
                report,
                format!("Couldn't schedule deleting {}: {e:#}", exe.display()),
            );
        }
        return Ok(());
    }
    if std::fs::read_dir(dir).is_ok_and(|mut e| e.next().is_some()) {
        log(
            report,
            format!("Kept {} because it has other files in it", dir.display()),
        );
    } else if let Err(e) = std::fs::remove_dir(dir) {
        warn(report, format!("Couldn't delete {}: {e}", dir.display()));
    }
    Ok(())
}

/// Server data is deleted whole, but only from a folder that is clearly ours.
fn remove_user_dir(dir: &Path, report: Report) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if !paths::is_data_dir(dir) {
        log(
            report,
            format!(
                "Kept {}: it doesn't look like Open Shen server data",
                dir.display()
            ),
        );
        return Ok(());
    }
    std::fs::remove_dir_all(dir).with_context(|| format!("delete {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(_: Event) {}

    #[cfg(not(windows))]
    fn fake_game(root: &Path) -> PathBuf {
        let game = root.join("game");
        std::fs::create_dir_all(game.join("GenshinImpact_Data/Plugins")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        game
    }

    #[test]
    fn purge_keeps_a_folder_without_the_marker() {
        let root = std::env::temp_dir().join(format!("osi-purge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("resources.zip"), b"").unwrap();
        remove_user_dir(&root, &quiet).unwrap();
        assert!(root.exists());
        std::fs::write(root.join(paths::DATA_MARKER), b"").unwrap();
        remove_user_dir(&root, &quiet).unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn uninstall_deletes_only_our_files() {
        let root = std::env::temp_dir().join(format!("osi-rm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for name in [
            "installer-state.toml",
            "AstrolabeOrig.dll",
            "Astrolabe.dll.orig",
            "open-shen.part",
        ] {
            std::fs::write(root.join(name), b"").unwrap();
        }
        std::fs::write(paths::server_exe(&root), b"").unwrap();
        std::fs::write(root.join("mine.txt"), b"").unwrap();
        remove_install_dir(&root, &quiet).unwrap();
        let left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        std::fs::remove_file(root.join("mine.txt")).unwrap();
        remove_install_dir(&root, &quiet).unwrap();
        assert!(root.join("sub").exists());
        std::fs::remove_dir(root.join("sub")).unwrap();
        remove_install_dir(&root, &quiet).unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn repair_restores_a_game_it_no_longer_patches() {
        let prior = State {
            config: Config {
                patch_game: true,
                game_dir: Some("/old/game".into()),
                ..Config::default()
            },
            ..State::default()
        };
        let same = Config {
            patch_game: true,
            game_dir: Some("/old/game".into()),
            ..Config::default()
        };
        assert_eq!(stale_game(Some(&prior), &same), None);
        let moved = Config {
            game_dir: Some("/new/game".into()),
            ..same.clone()
        };
        assert_eq!(stale_game(Some(&prior), &moved), Some("/old/game".into()));
        let unpatched = Config {
            patch_game: false,
            ..same
        };
        assert_eq!(
            stale_game(Some(&prior), &unpatched),
            Some("/old/game".into())
        );
        assert_eq!(stale_game(None, &moved), None);
    }

    #[test]
    fn only_the_offline_edition_grants_flatpak_access() {
        use open_shen_install::config::Preset;
        let lookup = |_: &Path| vec!["a.b.c".to_string()];
        let offline = Config {
            game_dir: Some("/game".into()),
            ..Config::default()
        };
        assert_eq!(flatpak_targets(&offline, lookup), ["a.b.c"]);
        let patch = Config {
            edition: Edition::Patch,
            ..offline.clone()
        };
        let no_registry = Config {
            registry: false,
            ..offline.clone()
        };
        let no_patching = Config {
            patch_game: false,
            ..offline.clone()
        };
        let client_only = Config::for_preset(Preset::ClientOnly);
        let no_game = Config::default();
        for c in [patch, no_registry, no_patching, client_only, no_game] {
            assert!(flatpak_targets(&c, lookup).is_empty(), "{c:?}");
        }
    }

    #[test]
    fn the_state_keeps_every_flatpak_grant_it_ever_made() {
        let c = Config {
            install_dir: "/i".into(),
            user_dir: "/u".into(),
            ..Config::default()
        };
        let none = flatpak_grant(None, &c, &[]);
        assert_eq!(none, FlatpakGrant::default());
        let first = flatpak_grant(None, &c, &["a.b.c".into()]);
        assert_eq!(first.apps, ["a.b.c"]);
        assert_eq!(first.dirs, [Path::new("/i"), Path::new("/u")]);
        let prior = State {
            flatpak: first.clone(),
            ..State::default()
        };
        // A run that grants nothing keeps the old grant, and the same grant twice isn't doubled.
        assert_eq!(flatpak_grant(Some(&prior), &c, &[]), first);
        assert_eq!(flatpak_grant(Some(&prior), &c, &["a.b.c".into()]), first);
        let moved = Config {
            install_dir: "/i2".into(),
            ..c
        };
        let both = flatpak_grant(Some(&prior), &moved, &["x.y.z".into()]);
        assert_eq!(both.apps, ["a.b.c", "x.y.z"]);
        assert_eq!(both.dirs, ["/i", "/u", "/i2"].map(Path::new));
    }

    #[test]
    fn a_failed_revoke_warns_and_uninstall_carries_on() {
        let warnings = std::sync::Mutex::new(Vec::new());
        let report = |e: Event| {
            if let Event::Warn(w) = e {
                warnings.lock().unwrap().push(w);
            }
        };
        let grant = FlatpakGrant {
            apps: vec!["not an id".into(), "--user".into()],
            dirs: vec!["/d".into()],
        };
        revoke_flatpaks(&grant, &report);
        let warnings = warnings.into_inner().unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("not an id"), "{warnings:?}");
    }

    #[test]
    fn a_refused_flatpak_grant_warns_and_the_install_carries_on() {
        let warnings = std::sync::Mutex::new(Vec::new());
        let report = |e: Event| {
            if let Event::Warn(w) = e {
                warnings.lock().unwrap().push(w);
            }
        };
        let c = Config {
            install_dir: "/home/me/Games:2/open-shen".into(),
            user_dir: "/home/me/data".into(),
            ..Config::default()
        };
        let apps = ["a.b.c".to_string(), "no.such.app.openshen".to_string()];
        let granted = grant_flatpaks(&c, &apps, &report);
        assert!(granted.is_empty());
        let warnings = warnings.into_inner().unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("a.b.c") && warnings[0].contains("':'"));
    }

    #[cfg(not(windows))]
    #[test]
    fn offline_without_a_prefix_stops_before_touching_files() {
        let root = std::env::temp_dir().join(format!("osi-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let c = Config {
            game_dir: Some(game),
            install_dir: root.join("install"),
            user_dir: root.join("data"),
            ..Config::default()
        };
        let err = resolve(c.clone()).unwrap_err().to_string();
        assert!(err.contains("Wine prefix"), "{err}");
        assert!(!root.join("install").exists());
        let (patch, ..) = resolve(Config {
            edition: Edition::Patch,
            ..c
        })
        .unwrap();
        assert!(patch.install_dir.is_absolute());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A fake game with a server installed beside it and a Wine prefix holding `system_reg`.
    #[cfg(not(windows))]
    fn fake_setup(root: &Path, system_reg: &str) -> (PathBuf, PathBuf, PathBuf) {
        let _ = std::fs::remove_dir_all(root);
        let game = fake_game(root);
        let (install, prefix) = (root.join("install"), root.join("pfx"));
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(paths::server_exe(&install), b"abc").unwrap();
        std::fs::write(prefix.join("system.reg"), system_reg).unwrap();
        (game, install, prefix)
    }

    #[cfg(not(windows))]
    #[test]
    fn a_failed_server_key_leaves_the_game_unpatched() {
        let root = std::env::temp_dir().join(format!("osi-key-first-{}", std::process::id()));
        let (game, install, prefix) = fake_setup(&root, "not a registry file\n");
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(&astro, b"original").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        let server = ServerKey::Write(root.join("data"));
        let patched = patch_game_elevating(
            &game,
            &client,
            None,
            &install,
            None,
            &server,
            Some(&prefix),
            &quiet,
        );
        assert!(patched.is_err());
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_failed_restore_still_drops_the_server_values() {
        let root = std::env::temp_dir().join(format!("osi-drop-first-{}", std::process::id()));
        let (game, install, prefix) = fake_setup(&root, "WINE REGISTRY Version 2\n");
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(&astro, b"mod").unwrap();
        // Two originals that differ stop the restore before it touches anything.
        std::fs::write(astro.with_extension("dll.orig"), b"a").unwrap();
        std::fs::write(game.join("AstrolabeOrig.dll"), b"b").unwrap();
        let write = ServerKey::Write(root.join("data"));
        write.apply(&install, Some(&prefix), &quiet).unwrap();
        let drop = ServerKey::Drop(install.clone());
        let restored = restore_game_elevating(&game, &install, None, &drop, Some(&prefix), &quiet);
        assert!(restored.is_err());
        let system_reg = std::fs::read_to_string(prefix.join("system.reg")).unwrap();
        assert!(!system_reg.contains("Open Shen"), "{system_reg}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_offline_with_install_locations_writes_the_server_key() {
        // Not normalized, so each term is tested on its own.
        let offline = Config::default();
        assert!(writes_server(&offline));
        let patch = Config {
            edition: Edition::Patch,
            ..offline.clone()
        };
        let no_registry = Config {
            registry: false,
            ..offline.clone()
        };
        let no_patching = Config {
            patch_game: false,
            ..offline
        };
        let client_only = Config::for_preset(open_shen_install::config::Preset::ClientOnly);
        for c in [patch, no_registry, no_patching, client_only] {
            assert!(!writes_server(&c), "{c:?}");
        }
    }

    #[test]
    fn server_key_survives_the_elevated_command_line() {
        for key in [
            ServerKey::Keep,
            ServerKey::Drop("C:/Open Shen".into()),
            ServerKey::Write("C:/Users/a b/data".into()),
        ] {
            assert_eq!(ServerKey::from_args(&key.to_args()).unwrap(), key);
        }
        assert!(ServerKey::from_args(&["--sever=x".into()]).is_err());
        assert!(ServerKey::from_args(&["--drop-server".into(), "x".into()]).is_err());
    }

    #[test]
    fn restore_keeps_the_key_only_for_the_patch_step_to_rewrite() {
        let offline = Config::default().normalized();
        let prior = State {
            config: Config {
                install_dir: "/old".into(),
                ..Config::default()
            },
            wine_prefix: Some("/pfx".into()),
            ..State::default()
        };
        let pfx = Some(Path::new("/pfx"));
        assert_eq!(restore_key(&offline, Some(&prior), pfx), ServerKey::Keep);
        let other = Some(Path::new("/other"));
        let drop = ServerKey::Drop("/old".into());
        assert_eq!(restore_key(&offline, Some(&prior), other), drop);
        let patch = Config {
            edition: Edition::Patch,
            ..offline
        };
        assert_eq!(restore_key(&patch, Some(&prior), pfx), drop);
    }

    #[test]
    fn patch_step_drops_where_the_last_install_wrote() {
        let wrote = State {
            config: Config {
                install_dir: "/old".into(),
                ..Config::default()
            },
            wine_prefix: Some("/pfx".into()),
            ..State::default()
        };
        let pfx = Some(Path::new("/pfx"));
        let offline = Config {
            user_dir: "/data".into(),
            ..Config::default()
        };
        let write = (ServerKey::Write("/data".into()), pfx);
        assert_eq!(patch_key(&offline, Some(&wrote), pfx), write);
        assert_eq!(patch_key(&offline, None, pfx), write);
        // No install locations means no prefix found this time.
        let no_registry = Config {
            registry: false,
            ..offline.clone()
        }
        .normalized();
        let drop = (ServerKey::Drop("/old".into()), pfx);
        assert_eq!(patch_key(&no_registry, Some(&wrote), None), drop);
        let patch = Config {
            edition: Edition::Patch,
            ..offline
        };
        assert_eq!(patch_key(&patch, Some(&wrote), pfx), drop);
        assert_eq!(patch_key(&patch, None, pfx), (ServerKey::Keep, None));
        let never_wrote = State {
            config: patch.clone(),
            ..wrote
        };
        assert_eq!(
            patch_key(&patch, Some(&never_wrote), pfx),
            (ServerKey::Keep, None)
        );
    }

    #[test]
    fn only_a_server_install_that_writes_no_values_checks_them() {
        use open_shen_install::config::Preset;
        let checks = |c: &Config| plan(c).iter().any(|s| matches!(s, Step::TrustServer));
        let patch = Config {
            edition: Edition::Patch,
            ..Config::default()
        };
        assert!(checks(&Config::for_preset(Preset::ServerOnly)) && checks(&patch));
        assert!(!checks(&Config::default()) && !checks(&Config::for_preset(Preset::ClientOnly)));
        let steps = plan(&patch);
        let at = |want: fn(&Step) -> bool| steps.iter().position(want).unwrap();
        assert!(at(|s| matches!(s, Step::Patch)) < at(|s| matches!(s, Step::TrustServer)));
    }

    #[cfg(not(windows))]
    #[test]
    fn values_from_an_install_with_no_state_get_the_new_hash() {
        let root = std::env::temp_dir().join(format!("osi-rehash-{}", std::process::id()));
        let (_, install, prefix) = fake_setup(&root, "WINE REGISTRY Version 2\n");
        let stale = Server {
            sha256: "old".into(),
            ..Server::hash(&install, &root.join("kept")).unwrap()
        };
        locations::write_server(&stale, Some(&prefix)).unwrap();
        let c = Config {
            preset: open_shen_install::config::Preset::ServerOnly,
            install_dir: install.clone(),
            user_dir: root.join("data"),
            ..Config::default()
        }
        .normalized();
        run_step(
            Step::TrustServer,
            &c,
            None,
            Some(&prefix),
            &mut Flatpaks {
                apps: Vec::new(),
                granted: Vec::new(),
            },
            &mut None,
            &mut None,
            &quiet,
        )
        .unwrap();
        let live = locations::read_server(Some(&prefix)).unwrap();
        assert_eq!(live.sha256, Server::hash(&install, &root).unwrap().sha256);
        assert_eq!(live.user_dir, root.join("kept"));
        let other = Config {
            install_dir: root.join("other"),
            ..c
        };
        std::fs::create_dir_all(&other.install_dir).unwrap();
        std::fs::write(paths::server_exe(&other.install_dir), b"x").unwrap();
        run_step(
            Step::TrustServer,
            &other,
            None,
            Some(&prefix),
            &mut Flatpaks {
                apps: Vec::new(),
                granted: Vec::new(),
            },
            &mut None,
            &mut None,
            &quiet,
        )
        .unwrap();
        assert_eq!(locations::read_server(Some(&prefix)), Some(live));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_server_exe_lands_right_before_the_step_that_trusts_it() {
        use open_shen_install::config::Preset;
        let has_keys = |c: &Config| plan(c).iter().any(|s| matches!(s, Step::ServerKeys));
        assert!(!has_keys(&Config::for_preset(Preset::ClientOnly)));
        let patch = Config {
            edition: Edition::Patch,
            ..Config::default()
        };
        for c in [
            Config::default(),
            patch,
            Config::for_preset(Preset::ServerOnly),
        ] {
            let steps = plan(&c);
            let at = |want: fn(&Step) -> bool| steps.iter().position(want).unwrap();
            let bin = at(|s| matches!(s, Step::Download(Stream::Bin)));
            assert!(at(|s| matches!(s, Step::ServerKeys)) < bin, "{steps:?}");
            assert!(
                matches!(steps[bin + 1], Step::Patch | Step::TrustServer),
                "{steps:?}"
            );
        }
    }

    #[test]
    fn a_run_without_a_prefix_saves_the_last_one() {
        let root = std::env::temp_dir().join(format!("osi-keep-pfx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let c = Config {
            preset: open_shen_install::config::Preset::ServerOnly,
            install_dir: root.clone(),
            ..Config::default()
        }
        .normalized();
        std::fs::create_dir_all(&root).unwrap();
        let prior = State {
            wine_prefix: Some("/pfx".into()),
            ..State::default()
        };
        let mut flatpaks = Flatpaks {
            apps: Vec::new(),
            granted: Vec::new(),
        };
        run_step(
            Step::Finish,
            &c,
            Some(&prior),
            None,
            &mut flatpaks,
            &mut None,
            &mut None,
            &quiet,
        )
        .unwrap();
        let saved = state::read(&root).unwrap();
        assert_eq!(saved.wine_prefix.as_deref(), Some(Path::new("/pfx")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_server_config_hash_changes_only_when_the_file_is_written() {
        let root = std::env::temp_dir().join(format!("osi-config-sha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let c = Config {
            preset: open_shen_install::config::Preset::ServerOnly,
            install_dir: root.join("install"),
            user_dir: root.join("data"),
            ..Config::default()
        }
        .normalized();
        std::fs::create_dir_all(&c.install_dir).unwrap();
        let mut flatpaks = Flatpaks {
            apps: Vec::new(),
            granted: Vec::new(),
        };
        let mut run = |step, config_sha: &mut Option<String>| {
            run_step(
                step,
                &c,
                None,
                None,
                &mut flatpaks,
                &mut None,
                config_sha,
                &quiet,
            )
            .unwrap();
        };
        let file = c.user_dir.join("server").join("open-shen.toml");

        let mut written = Some("prior".to_owned());
        run(Step::ServerConfig, &mut written);
        assert_eq!(written, Some(astrolabe::sha256_file(&file).unwrap()));
        let mut kept = Some("prior".to_owned());
        run(Step::ServerConfig, &mut kept);
        assert_eq!(kept.as_deref(), Some("prior"));

        run(Step::Finish, &mut written);
        let saved = state::read(&c.install_dir).unwrap();
        assert_eq!(saved.server_config_sha256, written);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plan_follows_options() {
        let c = Config::for_preset(open_shen_install::config::Preset::LauncherOnly);
        let labels: Vec<String> = plan(&c).iter().map(|s| s.label()).collect();
        assert!(labels.contains(&"Downloading YS Compass".to_string()));
        assert!(
            !labels
                .iter()
                .any(|l| l.contains("Patching") || l.contains("server"))
        );
        let server = Config::for_preset(open_shen_install::config::Preset::ServerOnly);
        let labels: Vec<String> = plan(&server).iter().map(|s| s.label()).collect();
        assert!(labels.contains(&"Creating server keys".to_string()));
        assert!(labels.contains(&"Writing the server config".to_string()));
        assert!(labels.contains(&"Downloading YS Compass".to_string()));
        assert!(labels.contains(&"Adding the YS Compass shortcut".to_string()));
    }
}
