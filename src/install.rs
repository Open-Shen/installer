use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{Config, Edition, LATEST};
use crate::net::{self, Stream};
use crate::system::{self, Locations};
use crate::{detect, paths};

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

fn log(report: Report, msg: impl Into<String>) {
    report(Event::Log(msg.into()));
}

fn warn(report: Report, msg: impl Into<String>) {
    report(Event::Warn(msg.into()));
}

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

pub fn read_state(install_dir: &Path) -> Option<State> {
    toml::from_str(&std::fs::read_to_string(paths::state_file(install_dir)).ok()?).ok()
}

/// The existing install, found through the registry keys or the default folder.
pub fn find_installed() -> Option<State> {
    system::read_locations()
        .and_then(|loc| read_state(&loc.install_dir))
        .or_else(|| read_state(&paths::default_install_dir()))
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Prepare,
    RestorePrevious,
    Download(Stream),
    Patch,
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
            Step::Patch => "Patching the game".into(),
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
            Step::Download(Stream::Bin),
            Step::Download(Stream::Resources),
        ]);
    }
    if c.install_launcher {
        steps.push(Step::Download(Stream::Compass));
    }
    if c.patch_game {
        steps.extend([Step::Download(Stream::Client(c.edition)), Step::Patch]);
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

pub fn resolve(mut config: Config) -> Result<(Config, Option<PathBuf>)> {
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
    Ok((config, prefix))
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
    let (config, wine_prefix) = resolve(config)?;
    let prior = read_state(&config.install_dir).or_else(find_installed);
    let mut steps = plan(&config);
    if stale_game(prior.as_ref(), &config).is_some() {
        steps.insert(1, Step::RestorePrevious);
    }
    let mut client_sha = prior.as_ref().and_then(|p| p.client_sha256.clone());
    for (index, step) in steps.iter().copied().enumerate() {
        report(Event::Step {
            index,
            count: steps.len(),
            label: step.label(),
        });
        run_step(
            step,
            &config,
            prior.as_ref(),
            wine_prefix.as_deref(),
            &mut client_sha,
            report,
        )
        .with_context(|| format!("{} failed", step.label()))?;
        report(Event::Fraction(1.0));
    }
    Ok(())
}

fn run_step(
    step: Step,
    c: &Config,
    prior: Option<&State>,
    wine_prefix: Option<&Path>,
    client_sha: &mut Option<String>,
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
            restore_game_elevating(&old, from, client_sha.as_deref(), report)?;
            *client_sha = None;
            Ok(())
        }
        Step::Download(stream) => {
            let dest = match stream {
                Stream::Bin => paths::server_exe(&c.install_dir),
                Stream::Compass => paths::compass_exe(&c.install_dir),
                Stream::Resources => c.user_dir.join("resources.zip"),
                Stream::Client(_) => client_staging(&c.install_dir),
            };
            let custom = c
                .resources_url
                .as_ref()
                .filter(|_| stream == Stream::Resources);
            let manifest = match custom {
                Some(_) => None,
                None => net::fetch_manifest(&c.autopatch_url, stream)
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
                None => net::plan(&c.autopatch_url, stream, version, manifest.as_ref()),
            };
            if let (Some(m), None) = (&manifest, dl.expect) {
                let want = if version == LATEST {
                    m.latest.as_str()
                } else {
                    version
                };
                bail!(
                    "version {want} of the {} isn't in its manifest",
                    stream.label()
                );
            }
            log(report, format!("GET {}", dl.url));
            let hash = net::download(&dl, &dest, |done, total| {
                if let Some(total) = total.filter(|t| *t > 0) {
                    report(Event::Fraction(done as f32 / total as f32));
                }
            })?;
            log(report, format!("Saved {} (sha256 {hash})", dest.display()));
            if matches!(stream, Stream::Bin | Stream::Compass) {
                system::make_executable(&dest)?;
            }
            Ok(())
        }
        Step::Patch => {
            let game = c
                .game_dir
                .as_deref()
                .expect("resolve() requires a game folder to patch");
            let staged = client_staging(&c.install_dir);
            let new_sha =
                patch_game_elevating(game, &staged, &c.install_dir, client_sha.as_deref(), report)?;
            *client_sha = Some(new_sha);
            write_state(c, client_sha, wine_prefix)?;
            system::remove_file_quiet(&staged)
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
            system::write_locations(&locations(c), wine_prefix)
        }
        Step::Programs => {
            system::add_to_programs(&paths::installer_exe(&c.install_dir), &c.install_dir)
        }
        Step::Finish => write_state(c, client_sha, wine_prefix),
    }
}

fn write_state(c: &Config, client_sha: &Option<String>, wine_prefix: Option<&Path>) -> Result<()> {
    let state = State {
        installer_version: env!("CARGO_PKG_VERSION").into(),
        config: Config {
            purge_user_data: false,
            ..c.clone()
        },
        client_sha256: client_sha.clone().filter(|_| c.patch_game),
        wine_prefix: wine_prefix.map(Path::to_path_buf),
    };
    let file = paths::state_file(&c.install_dir);
    std::fs::write(&file, toml::to_string(&state)?)
        .with_context(|| format!("write {}", file.display()))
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

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn needs_elevation(dir: &Path) -> bool {
    cfg!(windows)
        && paths::check_writable(dir)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

fn patch_game_elevating(
    game: &Path,
    client: &Path,
    install_dir: &Path,
    prior: Option<&str>,
    report: Report,
) -> Result<String> {
    let plugins = paths::astrolabe(game).and_then(|a| a.parent().map(Path::to_path_buf));
    if !plugins.as_deref().is_some_and(needs_elevation) {
        return patch_game(game, client, install_dir, prior, report);
    }
    log(
        report,
        "The game folder needs administrator permission, asking Windows",
    );
    let args = [
        "__patch",
        &game.display().to_string(),
        &client.display().to_string(),
        &install_dir.display().to_string(),
        prior.unwrap_or("-"),
    ]
    .map(|s| s.to_string());
    let code = system::run_elevated(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
    if code != 0 {
        bail!("the elevated patch step exited with code {code}");
    }
    sha256_file(client)
}

/// Backs up the game's Astrolabe.dll once, then drops the client in its place.
pub fn patch_game(
    game: &Path,
    client: &Path,
    install_dir: &Path,
    prior: Option<&str>,
    report: Report,
) -> Result<String> {
    let astro = paths::astrolabe(game)
        .context("the game folder has no GenshinImpact_Data or YuanShen_Data")?;
    let orig = astro.with_extension("dll.orig");
    let new_sha = sha256_file(client).context("read the downloaded client")?;
    if astro.is_file() {
        let current = sha256_file(&astro)?;
        let ours = prior == Some(current.as_str()) || current == new_sha;
        // Someone else's .orig: renaming would clobber it and copying would lose the live dll.
        if !ours && orig.is_file() && prior.is_none() && sha256_file(&orig)? != current {
            bail!(
                "{} already exists and differs from the game's Astrolabe.dll, so neither can be \
                 backed up safely. Move one of them out of the Plugins folder and try again.",
                orig.display()
            );
        }
        if ours && !orig.is_file() {
            warn(
                report,
                "The game's original Astrolabe.dll is missing; uninstall can't restore it",
            );
        } else if !ours && !(orig.is_file() && prior.is_none()) {
            // Fresh install, or a game update put its own dll back: either way it's the original.
            std::fs::rename(&astro, &orig)
                .with_context(|| format!("rename {}", astro.display()))?;
            log(
                report,
                format!("Renamed the game's Astrolabe.dll to {}", orig.display()),
            );
        }
    } else if !orig.is_file() {
        warn(report, "The game has no Astrolabe.dll to back up");
    }
    if orig.is_file() {
        let backup = install_dir.join("Astrolabe.dll.orig");
        std::fs::copy(&orig, &backup)
            .with_context(|| format!("back up to {}", backup.display()))?;
    }
    std::fs::copy(client, &astro).with_context(|| format!("write {}", astro.display()))?;
    log(
        report,
        format!("Installed the client as {}", astro.display()),
    );
    Ok(new_sha)
}

/// Puts the game's own Astrolabe.dll back, unless a game update already replaced ours.
pub fn restore_game(
    game: &Path,
    install_dir: &Path,
    client_sha: Option<&str>,
    report: Report,
) -> Result<()> {
    let Some(astro) = paths::astrolabe(game) else {
        warn(
            report,
            format!("{} is no longer a game folder, skipping", game.display()),
        );
        return Ok(());
    };
    let orig = astro.with_extension("dll.orig");
    if let Some(sha) = client_sha
        && astro.is_file()
        && let current = sha256_file(&astro)?
        && current != sha
        && (!orig.is_file() || sha256_file(&orig)? != current)
    {
        system::remove_file_quiet(&orig)?;
        log(
            report,
            "Astrolabe.dll is the game's own again, leaving it; removed the old backup",
        );
        return Ok(());
    }
    let backup = install_dir.join("Astrolabe.dll.orig");
    if orig.is_file() {
        std::fs::rename(&orig, &astro).with_context(|| format!("restore {}", astro.display()))?;
    } else if backup.is_file() {
        std::fs::copy(&backup, &astro).with_context(|| format!("restore {}", astro.display()))?;
    } else {
        warn(
            report,
            "No original Astrolabe.dll found; the game may need a file check in its launcher",
        );
        return Ok(());
    }
    log(report, format!("Restored {}", astro.display()));
    Ok(())
}

fn restore_game_elevating(
    game: &Path,
    install_dir: &Path,
    client_sha: Option<&str>,
    report: Report,
) -> Result<()> {
    let plugins = paths::astrolabe(game).and_then(|a| a.parent().map(Path::to_path_buf));
    if !plugins.as_deref().is_some_and(needs_elevation) {
        return restore_game(game, install_dir, client_sha, report);
    }
    log(
        report,
        "The game folder needs administrator permission, asking Windows",
    );
    let (g, i) = (
        game.display().to_string(),
        install_dir.display().to_string(),
    );
    let code = system::run_elevated(&["__restore", &g, &i, client_sha.unwrap_or("-")])?;
    if code != 0 {
        bail!("the elevated restore step exited with code {code}");
    }
    Ok(())
}

pub fn uninstall(state: &State, purge_user_data: bool, report: Report) -> Result<()> {
    let c = &state.config;
    sandbox_guard(c)?;
    let mut steps: Vec<(&str, Box<dyn Fn() -> Result<()> + '_>)> = Vec::new();
    if let (true, Some(game)) = (c.patch_game, c.game_dir.as_deref()) {
        // Runs first and aborts on failure, so the backup in the install folder survives.
        let sha = state.client_sha256.as_deref();
        steps.push((
            "Restoring the game",
            Box::new(move || restore_game_elevating(game, &c.install_dir, sha, report)),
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
        Box::new(|| system::remove_locations(state.wine_prefix.as_deref())),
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
        match system::remove_file_quiet(&path) {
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
    system::remove_file_quiet(&paths::state_file(dir))?;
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

    #[test]
    fn patch_refuses_when_a_foreign_orig_would_lose_the_live_dll() {
        let root = std::env::temp_dir().join(format!("osi-foreign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(astro.with_extension("dll.orig"), b"someone else's").unwrap();
        let client = root.join("client.dll");
        std::fs::write(&client, b"mod").unwrap();
        assert!(patch_game(&game, &client, &root, None, &quiet).is_err());
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert_eq!(
            std::fs::read(astro.with_extension("dll.orig")).unwrap(),
            b"someone else's"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fake_game(root: &Path) -> PathBuf {
        let game = root.join("game");
        std::fs::create_dir_all(game.join("GenshinImpact_Data/Plugins")).unwrap();
        std::fs::write(game.join("GenshinImpact.exe"), b"").unwrap();
        std::fs::write(
            game.join("GenshinImpact_Data/Plugins/Astrolabe.dll"),
            b"original",
        )
        .unwrap();
        game
    }

    #[test]
    fn patch_repatch_and_restore_keep_the_original() {
        let root = std::env::temp_dir().join(format!("osi-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let client = install.join("client.dll");
        std::fs::write(&client, b"mod v1").unwrap();
        let astro = paths::astrolabe(&game).unwrap();
        let orig = astro.with_extension("dll.orig");

        let sha1 = patch_game(&game, &client, &install, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"mod v1");
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");
        assert_eq!(
            std::fs::read(install.join("Astrolabe.dll.orig")).unwrap(),
            b"original"
        );

        // Repair with a newer client: the original must not be overwritten by our own dll.
        std::fs::write(&client, b"mod v2").unwrap();
        let sha2 = patch_game(&game, &client, &install, Some(&sha1), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original");

        // Game update replaced the dll: that becomes the new original.
        std::fs::write(&astro, b"original v2").unwrap();
        patch_game(&game, &client, &install, Some(&sha2), &quiet).unwrap();
        assert_eq!(std::fs::read(&orig).unwrap(), b"original v2");

        restore_game(&game, &install, None, &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original v2");
        assert!(!orig.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_leaves_a_dll_the_game_replaced() {
        let root = std::env::temp_dir().join(format!("osi-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        let orig = astro.with_extension("dll.orig");
        std::fs::write(&orig, b"old original").unwrap();
        restore_game(&game, &root, Some("not-the-current-hash"), &quiet).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(!orig.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_puts_back_an_original_that_matches_the_backup() {
        let root = std::env::temp_dir().join(format!("osi-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = fake_game(&root);
        let astro = paths::astrolabe(&game).unwrap();
        std::fs::write(astro.with_extension("dll.orig"), b"original").unwrap();
        let logs = std::sync::Mutex::new(Vec::new());
        let report = |e: Event| {
            if let Event::Log(line) = e {
                logs.lock().unwrap().push(line);
            }
        };
        restore_game(&game, &root, Some("not-the-current-hash"), &report).unwrap();
        assert_eq!(std::fs::read(&astro).unwrap(), b"original");
        assert!(
            logs.lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("Restored")),
            "{logs:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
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
        let (patch, _) = resolve(Config {
            edition: Edition::Patch,
            ..c
        })
        .unwrap();
        assert!(patch.install_dir.is_absolute());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plan_follows_options() {
        let c = Config::for_preset(crate::config::Preset::LauncherOnly);
        let labels: Vec<String> = plan(&c).iter().map(|s| s.label()).collect();
        assert!(labels.contains(&"Downloading YS Compass".to_string()));
        assert!(
            !labels
                .iter()
                .any(|l| l.contains("Patching") || l.contains("server"))
        );
    }
}
