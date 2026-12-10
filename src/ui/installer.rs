use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use open_shen_install::config::{Config, Versions};
use open_shen_install::state::{self, State};
use open_shen_install::{detect, paths};

use super::customize::CustomizeView;
use super::widgets::{
    LogKind, countdown_button, heading, live_error, live_status, log_console, muted, title_bar,
};
use crate::install::{self, Event};

const COUNTDOWN: Duration = Duration::from_secs(3);
const DISMISS: Duration = Duration::from_secs(10);
const WIDTH: f32 = 420.;
const HEIGHT: f32 = 230.;
const LOG_SIZE: (f32, f32) = (560., 460.);
const MIN_HEIGHT: f32 = 190.;
const STATUS_CHARS: usize = 140;
const BUTTON_REMS: f32 = 16.;

#[derive(Clone, Copy, PartialEq)]
pub enum Start {
    Auto,
    Uninstall,
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Install,
    Uninstall,
}

enum Phase {
    /// None until the first tick, so the 3 seconds start once the window is up.
    Countdown(Option<Instant>),
    Customizing,
    Ready,
    /// Install was asked for before the game search finished.
    Detecting,
    NeedGame(Option<SharedString>),
    Running(Job),
    /// None once the user touches the window, so reading or saving the log isn't cut short.
    Done(Job, Option<Instant>),
    Failed(Job, SharedString),
    Maintenance,
    ConfirmUninstall,
    NotInstalled,
}

#[derive(Default)]
struct Status {
    label: String,
    index: usize,
    count: usize,
    fraction: f32,
    log: Vec<(LogKind, String)>,
    /// The redacted copy written when the job ends.
    log_file: Option<PathBuf>,
    result: Option<Result<(), String>>,
    /// The finished install started the game.
    launched: bool,
}

/// A panicked install thread still leaves a readable log.
fn lock(progress: &Mutex<Status>) -> MutexGuard<'_, Status> {
    progress
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Status {
    fn overall(&self) -> f32 {
        if self.count == 0 {
            0.
        } else {
            (self.index as f32 + self.fraction.clamp(0., 1.)) / self.count as f32
        }
    }
}

pub struct InstallerView {
    phase: Phase,
    config: Config,
    installed: Option<State>,
    /// None while the background search runs.
    detected: Option<Option<PathBuf>>,
    progress: Arc<Mutex<Status>>,
    show_log: bool,
    purge: bool,
    log_scroll: ScrollHandle,
    log_len: usize,
    _ticker: Task<()>,
    _detect: Task<()>,
    _picker: Option<Task<()>>,
    _quit_prompt: Option<Task<()>>,
    _save_log: Option<Task<()>>,
    customize: Option<Entity<CustomizeView>>,
    /// The size last applied, so a manual resize sticks until the screen changes.
    sized: Option<(f32, f32)>,
}

pub fn open(start: Start, config: Config, cx: &mut App) {
    let installed = state::find_installed();
    let phase = match (&installed, start) {
        (Some(_), Start::Uninstall) => Phase::ConfirmUninstall,
        (Some(_), Start::Auto) => Phase::Maintenance,
        (None, Start::Uninstall) => Phase::NotInstalled,
        (None, Start::Auto) => Phase::Countdown(None),
    };
    let (w, h) = phase_size(&phase);
    let options = super::window_options(size(px(w), px(h)), size(px(WIDTH), px(MIN_HEIGHT)), cx);
    gpui_kit::open_window(options, cx, |window, cx| {
        super::follow_system_appearance(window, cx);
        window.set_window_title("Open Shen");
        let view = cx.new(|cx| InstallerView::new(phase, installed, config, (w, h), window, cx));
        let weak = view.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |v, cx| v.confirm_close(window, cx))
                .unwrap_or(true)
        });
        view
    })
    .expect("open the installer window");
}

impl InstallerView {
    fn new(
        phase: Phase,
        installed: Option<State>,
        config: Config,
        sized: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ticker = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let detect = cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async {
                    detect::find_games().into_iter().next().map(|g| g.game_dir)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.detection_done(found, window, cx)
            })
            .ok();
        });
        Self {
            phase,
            config,
            installed,
            detected: None,
            progress: Arc::default(),
            show_log: false,
            purge: false,
            log_scroll: ScrollHandle::new(),
            log_len: 0,
            _ticker: ticker,
            _detect: detect,
            _picker: None,
            _quit_prompt: None,
            _save_log: None,
            customize: None,
            sized: Some(sized),
        }
    }

    fn running(&self) -> bool {
        matches!(self.phase, Phase::Running(_))
    }

    /// True when the window may close; while a job runs, asks first and quits on yes.
    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.running() {
            return true;
        }
        if self._quit_prompt.is_none() {
            let answer = window.prompt(
                PromptLevel::Warning,
                "Install in progress",
                Some("Quitting now can leave Open Shen half installed."),
                &["Keep installing", "Quit anyway"],
                cx,
            );
            self._quit_prompt = Some(cx.spawn(async move |this, cx| {
                let quit = matches!(answer.await, Ok(1));
                this.update(cx, |this, cx| {
                    this._quit_prompt = None;
                    if quit {
                        cx.quit();
                    }
                })
                .ok();
            }));
        }
        false
    }

    fn detection_done(
        &mut self,
        found: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.detected = Some(found.clone());
        match &self.phase {
            Phase::Detecting => self.begin_install(window, cx),
            Phase::Customizing => {
                if let (Some(dir), Some(view)) = (found, self.customize.clone()) {
                    view.update(cx, |v, cx| v.fill_game(dir, cx));
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.size_for(cx);
        if self.sized != Some(target) {
            self.sized = Some(target);
            #[cfg(target_os = "linux")]
            let handled = super::hypr::resize(target.0, target.1);
            #[cfg(not(target_os = "linux"))]
            let handled = false;
            if !handled {
                window.resize(size(px(target.0), px(target.1)));
            }
        }
        match self.phase {
            Phase::Countdown(None) => self.phase = Phase::Countdown(Some(Instant::now())),
            Phase::Countdown(Some(start)) => {
                if start.elapsed() >= COUNTDOWN && self.detected.is_some() {
                    self.begin_install(window, cx);
                }
                cx.notify();
            }
            Phase::Running(job) => {
                let mut p = lock(&self.progress);
                if p.log.len() != self.log_len {
                    self.log_len = p.log.len();
                    self.log_scroll.scroll_to_bottom();
                }
                match p.result.take() {
                    Some(Ok(())) => self.phase = Phase::Done(job, Some(Instant::now())),
                    Some(Err(e)) => {
                        self.phase = Phase::Failed(job, e.into());
                        drop(p);
                        self.set_log(true);
                    }
                    None => {}
                }
                cx.notify();
            }
            Phase::Done(_, Some(at)) => {
                if at.elapsed() >= DISMISS {
                    cx.quit();
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn hold_done(&mut self, cx: &mut Context<Self>) {
        if let Phase::Done(_, at @ Some(_)) = &mut self.phase {
            *at = None;
            cx.notify();
        }
    }

    fn set_log(&mut self, show: bool) {
        if self.show_log == show {
            return;
        }
        self.show_log = show;
    }

    /// Each screen gets a window that fits it; Customize and the log get room.
    fn size_for(&self, cx: &App) -> (f32, f32) {
        if let Some(view) = &self.customize {
            return view.read(cx).size();
        }
        if self.show_log {
            return LOG_SIZE;
        }
        phase_size(&self.phase)
    }

    /// Countdown is over or the user pressed Install: find the game, then start.
    fn begin_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.patch_game && self.config.game_dir.is_none() {
            let Some(found) = self.detected.clone() else {
                self.phase = Phase::Detecting;
                cx.notify();
                return;
            };
            self.config.game_dir = found;
        }
        if self.config.patch_game && self.config.game_dir.is_none() {
            self.phase = Phase::NeedGame(None);
            self.pick_game(window, cx);
            return;
        }
        self.start(Job::Install, cx);
    }

    fn pick_game(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self._picker.as_ref().is_some_and(|t| !t.is_ready()) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select GenshinImpact.exe or YuanShen.exe".into()),
        });
        self._picker = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(e)) => {
                    let message = format!("Couldn't open the file picker: {e}. Set game_dir in a --config file instead.");
                    this.update(cx, |this, cx| {
                        if matches!(this.phase, Phase::NeedGame(_)) {
                            this.phase = Phase::NeedGame(Some(clip(&message).into()));
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
                _ => None,
            };
            let Some(path) = picked else { return };
            this.update(cx, |this, cx| {
                if !matches!(this.phase, Phase::NeedGame(_) | Phase::Detecting) {
                    return;
                }
                match paths::game_dir_from_pick(&path) {
                    Some(dir) => {
                        this.config.game_dir = Some(dir);
                        this.start(Job::Install, cx);
                    }
                    None => {
                        this.phase = Phase::NeedGame(Some(
                            "That isn't GenshinImpact.exe or YuanShen.exe. Select the game's exe to continue.".into(),
                        ))
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        *lock(&self.progress) = Status::default();
        self.log_len = 0;
        self.phase = Phase::Running(job);
        let progress = self.progress.clone();
        let config = self.config.clone();
        let installed = self.installed.clone();
        let purge = self.purge;
        std::thread::spawn(move || {
            let report = |event: Event| {
                let mut p = lock(&progress);
                match event {
                    Event::Step {
                        index,
                        count,
                        label,
                    } => {
                        p.log
                            .push((LogKind::Step, format!("[{}/{count}] {label}", index + 1)));
                        (p.index, p.count, p.label, p.fraction) = (index, count, label, 0.);
                    }
                    Event::Fraction(f) => p.fraction = f,
                    Event::Log(line) => p.log.push((LogKind::Info, line)),
                    Event::Warn(line) => p.log.push((LogKind::Warn, line)),
                }
            };
            let is_install = job == Job::Install;
            let install_dir = config.install_dir.clone();
            let job = std::panic::AssertUnwindSafe(|| match (job, installed) {
                (Job::Install, _) => install::install(config, &report),
                (Job::Uninstall, Some(state)) => install::uninstall(&state, purge, &report),
                (Job::Uninstall, None) => Err(anyhow::anyhow!("Open Shen isn't installed")),
            });
            let result = std::panic::catch_unwind(job).unwrap_or_else(|panic| {
                let why = panic
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown error".into());
                Err(anyhow::anyhow!("the installer crashed: {why}"))
            });
            let launched = is_install
                && result.is_ok()
                && state::read(&install_dir).is_some_and(|s| install::launch_game(&s, &report));
            let mut p = lock(&progress);
            p.launched = launched;
            if let Err(e) = &result {
                p.log.push((LogKind::Error, format!("{e:#}")));
            }
            let lines: Vec<String> = p
                .log
                .iter()
                .map(|(kind, line)| format!("{}{line}", kind.prefix()))
                .collect();
            match crate::redact::save_log(lines) {
                Ok(file) => {
                    p.log.push((
                        LogKind::Info,
                        format!("Log saved to {}, personal details removed", file.display()),
                    ));
                    p.log_file = Some(file);
                }
                Err(e) => p
                    .log
                    .push((LogKind::Warn, format!("Couldn't write the log file: {e}"))),
            }
            p.result = Some(result.map_err(|e| format!("{e:#}")));
        });
        cx.notify();
    }

    fn open_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut config = self.config.clone();
        if config.game_dir.is_none() {
            config.game_dir = self.detected.clone().flatten();
        }
        self.phase = Phase::Customizing;
        self._picker = None;
        let installer = cx.entity().downgrade();
        self.customize = Some(cx.new(|cx| CustomizeView::new(installer, config, window, cx)));
        cx.notify();
    }

    /// False when `from` isn't the Customize view this installer is waiting on.
    pub fn customize_done(
        &mut self,
        from: EntityId,
        config: Option<Config>,
        cx: &mut Context<Self>,
    ) -> bool {
        let current = self
            .customize
            .as_ref()
            .is_some_and(|v| v.entity_id() == from);
        if !matches!(self.phase, Phase::Customizing) || !current {
            return false;
        }
        self.customize = None;
        match config {
            Some(config) => {
                self.config = config;
                self.start(Job::Install, cx);
            }
            None => self.phase = Phase::Ready,
        }
        cx.notify();
        true
    }

    fn repair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = &self.installed {
            // Update means latest, so a pinned version from the last run is dropped.
            self.config = Config {
                versions: Versions::default(),
                ..state.config.clone()
            };
            if self
                .config
                .game_dir
                .as_deref()
                .is_some_and(|d| paths::game_data_dir(d).is_none())
            {
                self.config.game_dir = None;
            }
        }
        self.begin_install(window, cx);
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.phase {
            Phase::Countdown(start) => {
                let left = start.map_or(COUNTDOWN, |s| COUNTDOWN.saturating_sub(s.elapsed()));
                let secs = left.as_secs_f32().ceil().max(1.) as u32;
                let remaining = if cx.reduce_motion() {
                    secs as f32 / COUNTDOWN.as_secs_f32()
                } else {
                    left.as_secs_f32() / COUNTDOWN.as_secs_f32()
                };
                let text = match (left.is_zero(), secs) {
                    (true, _) => "Looking for the game…".to_string(),
                    (false, 1) => "Installing in 1 second…".to_string(),
                    (false, n) => format!("Installing in {n} seconds…"),
                };
                // Announced once, not every second.
                let spoken = if left.is_zero() {
                    "Looking for the game…"
                } else {
                    "Installing shortly"
                };
                stack()
                    .child(
                        LiveRegion::new("status", spoken)
                            .absolute()
                            .size_0()
                            .overflow_hidden(),
                    )
                    .child(muted("countdown-text", text, cx))
                    .child(div().w(rems(BUTTON_REMS)).child(countdown_button(
                        "customize",
                        "Customize installation…",
                        remaining,
                        cx.listener(|this, _, window, cx| this.open_customize(window, cx)),
                        cx,
                    )))
                    .into_any_element()
            }
            // Render shows the Customize view in place of the body.
            Phase::Customizing => div().into_any_element(),
            Phase::Detecting => stack()
                .child(live_status("status", "Looking for the game…", cx))
                .child(self.game_actions(cx))
                .into_any_element(),
            Phase::Ready => stack()
                .child(
                    Button::new("install")
                        .primary()
                        .w(rems(BUTTON_REMS))
                        .label("Install")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.begin_install(window, cx)),
                        ),
                )
                .child(self.customize_link("Customize installation…", cx))
                .into_any_element(),
            Phase::NeedGame(err) => stack()
                .child(match err {
                    Some(e) => live_error("status", e.clone(), cx).into_any_element(),
                    None => muted(
                        "status",
                        "Couldn't find the game. Select the game to continue.",
                        cx,
                    )
                    .into_any_element(),
                })
                .child(self.game_actions(cx))
                .into_any_element(),
            Phase::Running(_) => {
                let p = lock(&self.progress);
                let pct = (p.overall() * 100.).round();
                let step = if p.count == 0 {
                    "Starting…".to_string()
                } else {
                    format!("Step {} of {}: {}", p.index + 1, p.count, p.label)
                };
                self.log_stack()
                    .child(live_status("status", step, cx))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Progress::new("progress")
                                        .value(pct)
                                        .accessibility_label("Install progress"),
                                ),
                            )
                            .child(
                                div()
                                    .w(rems(2.5))
                                    .text_sm()
                                    .child(Text::new("percent".into(), format!("{pct}%").into())),
                            ),
                    )
                    .child(self.log_actions(cx))
                    .when(self.show_log, |el| {
                        el.child(log_console(&p.log, &self.log_scroll, cx))
                    })
                    .into_any_element()
            }
            Phase::Done(job, at) => {
                let left = at.map_or(Duration::ZERO, |at| DISMISS.saturating_sub(at.elapsed()));
                let launched = lock(&self.progress).launched;
                let text = match job {
                    Job::Install if launched => "Open Shen is installed. Starting the game…",
                    Job::Install => "Open Shen is installed",
                    Job::Uninstall => "Open Shen is uninstalled",
                };
                let log = lock(&self.progress).log.clone();
                self.log_stack()
                    .child(live_status("status", text, cx))
                    .child(div().w(rems(BUTTON_REMS)).child(countdown_button(
                        "done",
                        "Done",
                        left.as_secs_f32() / DISMISS.as_secs_f32(),
                        |_, _, cx| cx.quit(),
                        cx,
                    )))
                    .child(self.log_actions(cx))
                    .when(self.show_log, |el| {
                        el.child(log_console(&log, &self.log_scroll, cx))
                    })
                    .into_any_element()
            }
            Phase::Failed(job, message) => {
                let job = *job;
                let log = lock(&self.progress).log.clone();
                let what = if job == Job::Install {
                    "Couldn't install"
                } else {
                    "Couldn't uninstall"
                };
                self.log_stack()
                    .child(live_error(
                        "status",
                        clip(&format!("{what}: {message}")),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("close")
                                    .outline()
                                    .label("Close")
                                    .on_click(|_, _, cx| cx.quit()),
                            )
                            .child(Button::new("retry").primary().label("Retry").on_click(
                                cx.listener(move |this, _, window, cx| match job {
                                    Job::Install => this.begin_install(window, cx),
                                    Job::Uninstall => this.start(job, cx),
                                }),
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_4()
                            .when(job == Job::Install, |el| {
                                el.child(self.customize_link("Customize…", cx))
                            })
                            .child(self.log_actions(cx)),
                    )
                    .when(self.show_log, |el| {
                        el.child(log_console(&log, &self.log_scroll, cx))
                    })
                    .into_any_element()
            }
            Phase::Maintenance => {
                let dir = self
                    .installed
                    .as_ref()
                    .map(|s| s.config.install_dir.display().to_string())
                    .unwrap_or_default();
                stack()
                    .child(muted("status", format!("Installed in {dir}"), cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("uninstall")
                                    .outline()
                                    .label("Uninstall…")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.phase = Phase::ConfirmUninstall;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("repair")
                                    .primary()
                                    .label("Update / Repair")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.repair(window, cx)),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            Phase::ConfirmUninstall => {
                let has_data = self
                    .installed
                    .as_ref()
                    .is_some_and(|s| s.config.install_server);
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(muted(
                        "status",
                        "Uninstall Open Shen? The game gets its original files back.",
                        cx,
                    ))
                    .when(has_data, |el| {
                        el.child(
                            Checkbox::new("purge")
                                .label("Also delete server data")
                                .checked(self.purge)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.purge = *checked;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_end()
                            .child(Button::new("cancel").outline().label("Cancel").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.phase = Phase::Maintenance;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                Button::new("confirm-uninstall")
                                    .danger()
                                    .label("Uninstall")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.start(Job::Uninstall, cx)
                                        }),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            Phase::NotInstalled => stack()
                .child(muted("status", "Open Shen isn't installed", cx))
                .child(
                    Button::new("close")
                        .outline()
                        .w(rems(BUTTON_REMS))
                        .label("Close")
                        .on_click(|_, _, cx| cx.quit()),
                )
                .into_any_element(),
        }
    }

    /// Fills the window when the log is open, so the log gets the spare height.
    fn log_stack(&self) -> Div {
        stack().when(self.show_log, |el| el.flex_1().min_h_0())
    }

    fn game_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .items_center()
            .gap_2()
            .child(
                Button::new("pick-game")
                    .primary()
                    .w(rems(BUTTON_REMS))
                    .label("Select game…")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_game(window, cx))),
            )
            .child(self.customize_link("Customize installation…", cx))
    }

    fn customize_link(&self, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("customize")
            .text()
            .small()
            .label(label)
            .on_click(cx.listener(|this, _, window, cx| this.open_customize(window, cx)))
    }

    /// Show/Hide log, and Save log… once the redacted file exists.
    fn log_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let saved = !self.running() && lock(&self.progress).log_file.is_some();
        h_flex()
            .gap_4()
            .child(self.log_toggle(cx))
            .when(saved, |el| {
                el.child(
                    Button::new("save-log")
                        .text()
                        .small()
                        .label("Save log…")
                        .on_click(cx.listener(|this, _, _, cx| this.save_log(cx))),
                )
            })
    }

    fn save_log(&mut self, cx: &mut Context<Self>) {
        let Some(src) = lock(&self.progress).log_file.clone() else {
            return;
        };
        let answer = cx.prompt_for_new_path(&paths::home(), Some("open-shen-installer.log"));
        let progress = self.progress.clone();
        self._save_log = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = answer.await else {
                return;
            };
            let line = match std::fs::copy(&src, &dest) {
                Ok(_) => (
                    LogKind::Info,
                    format!("Saved the log to {}", dest.display()),
                ),
                Err(e) => (
                    LogKind::Warn,
                    format!("Couldn't save the log to {}: {e}", dest.display()),
                ),
            };
            lock(&progress).log.push(line);
            this.update(cx, |_, cx| cx.notify()).ok();
        }));
    }

    fn log_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("toggle-log")
            .text()
            .small()
            .label(if self.show_log {
                "Hide log"
            } else {
                "Show log"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                let show = !this.show_log;
                this.set_log(show);
                cx.notify();
            }))
    }
}

fn phase_size(phase: &Phase) -> (f32, f32) {
    match phase {
        Phase::Countdown(_) | Phase::Done(..) => (WIDTH, MIN_HEIGHT),
        Phase::Running(_) => (460., 200.),
        Phase::Ready => (WIDTH, 200.),
        Phase::Detecting => (WIDTH, 220.),
        Phase::NeedGame(None) => (WIDTH, 220.),
        Phase::NeedGame(Some(_)) => (WIDTH, 240.),
        Phase::Failed(..) => (520., 260.),
        Phase::Maintenance => (460., 210.),
        Phase::NotInstalled => (WIDTH, MIN_HEIGHT),
        Phase::Customizing | Phase::ConfirmUninstall => (WIDTH, HEIGHT),
    }
}

fn stack() -> Div {
    v_flex().w_full().items_center().gap_4()
}

/// Long errors don't fit the window; the log has the full text.
fn clip(text: &str) -> String {
    match text.char_indices().nth(STATUS_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

impl Render for InstallerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .id("installer-root")
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.hold_done(cx)),
            )
            .on_key_down(cx.listener(|this, _, _, cx| this.hold_done(cx)))
            .child(title_bar(cx.listener(|this, _, window, cx| {
                if this.confirm_close(window, cx) {
                    window.remove_window();
                }
            })))
            .map(|el| match (&self.phase, &self.customize) {
                (Phase::Customizing, Some(view)) => {
                    el.child(div().flex_1().min_h_0().child(view.clone()))
                }
                // Approved as it was: left aligned, actions on the right.
                (Phase::ConfirmUninstall, _) => el.child(
                    v_flex()
                        .flex_1()
                        .px_6()
                        .pb_5()
                        .gap_2()
                        .child(heading("title", "Open Shen"))
                        .child(self.body(cx)),
                ),
                _ => el.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .items_center()
                        .justify_center()
                        .text_center()
                        .px_6()
                        .pb_6()
                        .gap_1()
                        .child(heading("title", "Open Shen"))
                        .child(self.body(cx)),
                ),
            })
    }
}
