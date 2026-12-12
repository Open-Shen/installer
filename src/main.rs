#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod install;
mod redact;
mod system;
mod ui;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use open_shen_install::astrolabe::{self, Note};
use open_shen_install::config::Config;
use open_shen_install::{paths, state};

use crate::install::Event;

const HELP: &str = "\
Open Shen installer

Usage:
  open-shen-installer [--config=<path>]   Open the installer window
  open-shen-installer help                Show this help
  open-shen-installer install   [--config=<path>]
  open-shen-installer uninstall [--config=<path>]

install and uninstall run without a window and print progress here.
--config points at a TOML file with installation options; anything it
leaves out uses the defaults. See README.md for every key.
";

#[derive(Debug, PartialEq)]
enum Command {
    Gui(Option<PathBuf>),
    GuiUninstall,
    Help,
    Install(Option<PathBuf>),
    Uninstall(Option<PathBuf>),
    Patch(Vec<String>),
    Restore(Vec<String>),
    Server(Vec<String>),
}

fn parse(args: &[String]) -> Result<Command> {
    let (first, rest) = match args.split_first() {
        None => return Ok(Command::Gui(None)),
        Some((first, _)) if first.starts_with("--") && first != "--help" => ("gui", args),
        Some((first, rest)) => (first.as_str(), rest),
    };
    match first {
        "__patch" => return Ok(Command::Patch(rest.to_vec())),
        "__restore" => return Ok(Command::Restore(rest.to_vec())),
        "__server" => return Ok(Command::Server(rest.to_vec())),
        _ => {}
    }
    let mut config = None;
    let mut gui = false;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        if let Some(path) = arg.strip_prefix("--config=") {
            config = Some(PathBuf::from(path));
        } else if arg == "--config" {
            config = Some(it.next().context("--config needs a path")?.into());
        } else if arg == "--gui" && first == "uninstall" {
            gui = true;
        } else {
            bail!("unknown argument {arg:?}; run `open-shen-installer help`");
        }
    }
    Ok(match first {
        "gui" => Command::Gui(config),
        "help" | "--help" | "-h" => Command::Help,
        "install" => Command::Install(config),
        "uninstall" if gui => Command::GuiUninstall,
        "uninstall" => Command::Uninstall(config),
        other => bail!("unknown command {other:?}; run `open-shen-installer help`"),
    })
}

fn load_config(path: Option<PathBuf>) -> Result<Config> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let config = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    for key in unknown_keys(&text) {
        eprintln!(
            "warning: {} has unknown key {key:?}, ignoring it",
            path.display()
        );
    }
    Ok(config)
}

/// Top-level and [versions] keys this version doesn't know, typos usually.
fn unknown_keys(text: &str) -> Vec<String> {
    let every = Config {
        game_dir: Some(PathBuf::new()),
        resources_url: Some(String::new()),
        wine_prefix: Some(PathBuf::new()),
        ..Config::default()
    };
    let (Ok(toml::Value::Table(known)), Ok(given)) =
        (toml::Value::try_from(every), text.parse::<toml::Table>())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in &given {
        match known.get(key) {
            None => out.push(key.clone()),
            Some(toml::Value::Table(sub)) => {
                let extra = value
                    .as_table()
                    .into_iter()
                    .flatten()
                    .filter(|(k, _)| !sub.contains_key(*k));
                out.extend(extra.map(|(k, _)| format!("{key}.{k}")));
            }
            Some(_) => {}
        }
    }
    out
}

/// A config naming its own install folder never falls back to a different install.
fn uninstall_state(config: &Config, given: bool) -> Result<state::State> {
    let own = state::read(&config.install_dir).filter(|_| given);
    if given && own.is_none() && config.install_dir != paths::default_install_dir() {
        bail!(
            "No Open Shen install found in {}",
            config.install_dir.display()
        );
    }
    own.or_else(state::find_installed)
        .context("Open Shen isn't installed")
}

/// Prints progress and keeps each line for the redacted log file.
#[derive(Default)]
struct Console(std::sync::Mutex<Vec<String>>);

impl Console {
    fn report(&self, event: Event) {
        let line = match event {
            Event::Step {
                index,
                count,
                label,
            } => format!("[{}/{count}] {label}", index + 1),
            Event::Log(line) => format!("      {line}"),
            Event::Warn(line) => format!("      warning: {line}"),
            Event::Fraction(_) => return,
        };
        println!("{line}");
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line);
    }

    fn finish(self, result: Result<()>) -> Result<()> {
        let mut lines = self
            .0
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = &result {
            lines.push(format!("error: {e:#}"));
        }
        match redact::save_log(lines) {
            Ok(file) => println!("Log saved to {}, personal details removed", file.display()),
            Err(e) => eprintln!("warning: couldn't write the log file: {e}"),
        }
        result
    }
}

fn print_note(note: Note) {
    print_event(note.into());
}

fn print_event(event: Event) {
    Console::default().report(event);
}

/// The elevated step has no console, so its error goes to the file the installer named.
fn report_to(args: &[String], step: impl FnOnce(&[String]) -> Result<()>) -> Result<()> {
    use std::io::Write as _;

    let [error_file, rest @ ..] = args else {
        bail!("missing the error file")
    };
    if !install::is_elevated_error_file(error_file.as_ref()) {
        bail!("{error_file} isn't the installer's error file in the temp folder");
    }
    let result = step(rest);
    if let Err(e) = &result {
        // create_new, so a file someone put there first is never written through.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(error_file);
        let _ = file.and_then(|mut f| write!(f, "{e:#}"));
    }
    result
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Gui(path) => ui::run(ui::Start::Auto, load_config(path)?),
        Command::GuiUninstall => ui::run(ui::Start::Uninstall, Config::default()),
        Command::Help => {
            print!("{HELP}");
            Ok(())
        }
        Command::Install(path) => {
            let console = Console::default();
            let result = install::install(load_config(path)?, &|e| console.report(e));
            console.finish(result)?;
            println!("Open Shen is installed.");
            Ok(())
        }
        Command::Uninstall(path) => {
            let given = path.is_some();
            let config = load_config(path)?;
            let state = uninstall_state(&config, given)?;
            let console = Console::default();
            let result = install::uninstall(&state, config.purge_user_data, &|e| console.report(e));
            console.finish(result)?;
            println!("Open Shen is uninstalled.");
            Ok(())
        }
        Command::Patch(args) => report_to(&args, |args| {
            let [game, client, install_dir, prior, panel, server @ ..] = args else {
                bail!("bad __patch arguments")
            };
            let server = install::ServerKey::from_args(server)?;
            let prior = (prior != "-").then_some(prior.as_str());
            let panel = (panel != "-").then(|| Path::new(panel));
            server.apply(install_dir.as_ref(), None, &print_event)?;
            astrolabe::patch_game(
                game.as_ref(),
                client.as_ref(),
                install_dir.as_ref(),
                prior,
                &print_note,
            )?;
            install::apply_gm(game.as_ref(), panel, &print_event);
            Ok(())
        }),
        Command::Restore(args) => report_to(&args, |args| {
            let [game, install_dir, sha, server @ ..] = args else {
                bail!("bad __restore arguments")
            };
            let server = install::ServerKey::from_args(server)?;
            let sha = (sha != "-").then_some(sha.as_str());
            server.apply(install_dir.as_ref(), None, &print_event)?;
            install::apply_gm(game.as_ref(), None, &print_event);
            astrolabe::restore_game(game.as_ref(), install_dir.as_ref(), sha, &print_note)?;
            Ok(())
        }),
        Command::Server(args) => report_to(&args, |args| {
            install::trust_server(install::server_dir_arg(args)?, None, &print_event)
        }),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        system::attach_console();
    }
    match parse(&args).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn cli_shapes() {
        assert_eq!(parse(&[]).unwrap(), Command::Gui(None));
        assert_eq!(
            parse(&args("--config=c.toml")).unwrap(),
            Command::Gui(Some("c.toml".into()))
        );
        assert_eq!(parse(&args("help")).unwrap(), Command::Help);
        assert_eq!(
            parse(&args("install --config=a.toml")).unwrap(),
            Command::Install(Some("a.toml".into()))
        );
        assert_eq!(
            parse(&args("uninstall --config b.toml")).unwrap(),
            Command::Uninstall(Some("b.toml".into()))
        );
        assert_eq!(
            parse(&args("uninstall --gui")).unwrap(),
            Command::GuiUninstall
        );
        assert!(parse(&args("install --gui")).is_err());
        assert!(parse(&args("frobnicate")).is_err());
    }

    #[test]
    fn uninstall_config_never_falls_back_to_another_install() {
        let dir = std::env::temp_dir().join(format!("osi-uninstall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = Config {
            install_dir: dir.clone(),
            ..Config::default()
        };
        let err = uninstall_state(&config, true).unwrap_err().to_string();
        assert!(err.starts_with("No Open Shen install found in"), "{err}");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(paths::state_file(&dir), "").unwrap();
        assert!(uninstall_state(&config, true).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn elevated_errors_reach_the_named_file() {
        let file = install::elevated_error_file();
        let _ = std::fs::remove_file(&file);
        let args = [file.display().to_string(), "x".into()];
        report_to(&args, |rest| {
            assert_eq!(rest, ["x"]);
            Ok(())
        })
        .unwrap();
        assert!(!file.exists());
        let failed = report_to(&args, |_| {
            Err(anyhow::anyhow!("no access")).context("patch")
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "patch: no access");
        // Never written through something already there.
        let _ = report_to(&args, |_| bail!("again"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "patch: no access");
        std::fs::remove_file(&file).unwrap();
        let dir = std::env::temp_dir().join(format!("osi-elevated-{}", std::process::id()));
        for elsewhere in [
            dir.join("open-shen-elevated-1.txt"),
            dir.join("../open-shen-elevated-1.txt"),
        ] {
            let args = [elsewhere.display().to_string()];
            assert!(report_to(&args, |_| panic!("ran the step")).is_err());
            assert!(!elsewhere.exists());
        }
    }

    #[test]
    fn server_arguments_reach_the_elevated_step_unchanged() {
        let dir = std::path::Path::new("C:\\Open \"Shen\" \\x");
        let error = install::elevated_error_file().display().to_string();
        let mut argv = vec!["__server".to_string(), error];
        argv.extend(install::server_args(dir));
        let Command::Server(args) = parse(&argv).unwrap() else {
            panic!("not __server")
        };
        report_to(&args, |rest| {
            assert_eq!(install::server_dir_arg(rest).unwrap(), dir);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unknown_config_keys_are_named() {
        let text = "game_dir = \"x\"\ntypo = 1\n[versions]\nbin = \"1\"\nbni = \"2\"\n";
        assert_eq!(
            unknown_keys(text),
            vec!["typo".to_string(), "versions.bni".to_string()]
        );
        assert!(toml::from_str::<Config>(text).is_ok());
    }
}
