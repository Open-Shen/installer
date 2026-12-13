use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use open_shen_install::config::{Config, Edition, LATEST, Opt, Preset};
use open_shen_install::net::{self, Stream};
use open_shen_install::paths;

use super::installer::InstallerView;
use super::widgets::{error_text, heading, help, muted, section_title};

const LATEST_LABEL: &str = "Latest";
const LEFT_REMS: f32 = 22.;
const PART_REMS: f32 = 15.;

type VersionSelect = Entity<SelectState<Vec<SharedString>>>;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Presets,
    Options,
}

#[derive(Clone, Copy)]
enum Picker {
    Game,
    InstallDir,
    UserDir,
}

pub struct CustomizeView {
    installer: WeakEntity<InstallerView>,
    page: Page,
    preset: Preset,
    config: Config,
    resources_url: Entity<InputState>,
    custom_resources: bool,
    bin_version: VersionSelect,
    client_version: VersionSelect,
    compass_version: VersionSelect,
    resources_version: VersionSelect,
    gm_version: VersionSelect,
    /// Client versions per edition, filled in as manifests arrive.
    client_versions: [Vec<SharedString>; 2],
    problems: Vec<String>,
    _tasks: Vec<Task<()>>,
    _picker: Option<Task<()>>,
}

/// `items`, plus `current` when it is a pinned version they don't list.
fn with_pinned(mut items: Vec<SharedString>, current: &str) -> Vec<SharedString> {
    if current != LATEST && !items.iter().any(|i| i.as_ref() == current) {
        items.push(current.to_string().into());
    }
    items
}

fn edition_index(e: Edition) -> usize {
    match e {
        Edition::Offline => 0,
        Edition::Patch => 1,
    }
}

impl CustomizeView {
    pub fn new(
        installer: WeakEntity<InstallerView>,
        config: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |value: SharedString,
                     placeholder: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let select = |pinned: &str, window: &mut Window, cx: &mut Context<Self>| {
            let items = with_pinned(vec![SharedString::from(LATEST_LABEL)], pinned);
            let index = items.len() - 1;
            cx.new(|cx| SelectState::new(items, Some(IndexPath::new(index)), window, cx))
        };
        let v = config.versions.clone();
        let mut this = Self {
            installer,
            page: Page::Presets,
            preset: config.preset,
            resources_url: input(
                config.resources_url.clone().unwrap_or_default().into(),
                "https://example.com/resources.zip",
                window,
                cx,
            ),
            custom_resources: config.resources_url.is_some(),
            bin_version: select(&v.bin, window, cx),
            client_version: select(&v.client, window, cx),
            compass_version: select(&v.compass, window, cx),
            resources_version: select(&v.resources, window, cx),
            gm_version: select(&v.gm, window, cx),
            client_versions: [vec![LATEST_LABEL.into()], vec![LATEST_LABEL.into()]],
            config,
            problems: Vec::new(),
            _tasks: Vec::new(),
            _picker: None,
        };
        let streams = [
            Stream::Bin,
            Stream::Client(Edition::Offline),
            Stream::Client(Edition::Patch),
            Stream::Compass,
            Stream::Resources,
            Stream::Gm,
        ];
        for stream in streams {
            let base = this.config.autopatch_url.clone();
            this._tasks.push(cx.spawn_in(window, async move |this, cx| {
                let fetched = cx
                    .background_spawn(async move { net::fetch_manifest(&base, stream) })
                    .await;
                let Ok(manifest) = fetched else { return };
                let items: Vec<SharedString> = std::iter::once(SharedString::from(LATEST_LABEL))
                    .chain(manifest.versions.into_iter().map(|r| r.version.into()))
                    .collect();
                this.update_in(cx, |this, window, cx| {
                    this.versions_arrived(stream, items, window, cx)
                })
                .ok();
            }));
        }
        this
    }

    fn versions_arrived(
        &mut self,
        stream: Stream,
        items: Vec<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match stream {
            Stream::Bin => &self.bin_version,
            Stream::Compass | Stream::CompassAppImage => &self.compass_version,
            Stream::Resources => &self.resources_version,
            Stream::Gm => &self.gm_version,
            Stream::Client(edition) => {
                self.client_versions[edition_index(edition)] = items.clone();
                if edition != self.config.edition {
                    return;
                }
                &self.client_version
            }
        };
        let items = with_pinned(items, &Self::version_of(target, cx));
        target.update(cx, |s, cx| s.set_items(items, window, cx));
        cx.notify();
    }

    /// The client list differs per edition; a version the new one lacks falls back to Latest.
    fn refresh_client_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = Self::version_of(&self.client_version, cx);
        let items = self.client_versions[edition_index(self.config.edition)].clone();
        // A pinned version only survives while the new edition's list is still unfetched.
        let unfetched = items.len() == 1 && current == self.config.versions.client;
        let keep = unfetched || items.iter().any(|i| i.as_ref() == current);
        let items = with_pinned(items, if keep { &current } else { LATEST });
        self.client_version.update(cx, |s, cx| {
            s.set_items(items, window, cx);
            if !keep {
                s.set_selected_index(Some(IndexPath::default()), window, cx);
            }
        });
    }

    fn choose_preset(&mut self, preset: Preset, window: &mut Window, cx: &mut Context<Self>) {
        self.preset = preset;
        let c = &self.config;
        let next = Config {
            game_dir: c.game_dir.clone(),
            wine_prefix: c.wine_prefix.clone(),
            autopatch_url: c.autopatch_url.clone(),
            versions: c.versions.clone(),
            ..Config::for_preset(preset)
        };
        self.set(window, cx, |c| *c = next);
    }

    fn set(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Config)) {
        let edition = self.config.edition;
        f(&mut self.config);
        self.config = self.config.clone().normalized();
        if self.config.edition != edition {
            self.refresh_client_versions(window, cx);
        }
        cx.notify();
    }

    /// Detection finished after this window opened; fills the game only if the field is empty.
    pub fn fill_game(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if self.config.game_dir.is_none() {
            self.config.game_dir = Some(dir);
            cx.notify();
        }
    }

    fn browse(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: matches!(picker, Picker::Game),
            directories: !matches!(picker, Picker::Game),
            multiple: false,
            prompt: Some(match picker {
                Picker::Game => "Select GenshinImpact.exe or YuanShen.exe".into(),
                _ => "Select folder".into(),
            }),
        });
        self._picker = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = match rx.await {
                Ok(Ok(Some(picked))) => picked,
                Ok(Err(e)) => {
                    this.update(cx, |this, cx| {
                        this.problems = vec![format!(
                            "Couldn't open the file picker: {e}. Set the path in a --config file instead."
                        )];
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => return,
            };
            let Some(path) = picked.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                match picker {
                    Picker::Game => match paths::game_dir_from_pick(&path) {
                        Some(dir) => this.config.game_dir = Some(dir),
                        None => {
                            this.problems =
                                vec!["That isn't GenshinImpact.exe or YuanShen.exe.".into()];
                            cx.notify();
                            return;
                        }
                    },
                    Picker::InstallDir => this.config.install_dir = path,
                    Picker::UserDir => this.config.user_dir = path,
                }
                this.problems.clear();
                cx.notify();
            })
            .ok();
        }));
    }

    fn version_of(select: &VersionSelect, cx: &App) -> String {
        match select.read(cx).selected_value() {
            Some(v) if v.as_ref() != LATEST_LABEL => v.to_string(),
            _ => LATEST.into(),
        }
    }

    /// The config as the form shows it, inputs included.
    fn collect(&self, cx: &App) -> Config {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let mut c = self.config.clone();
        c.resources_url = self.custom_resources.then(|| text(&self.resources_url));
        c.versions.bin = Self::version_of(&self.bin_version, cx);
        c.versions.client = Self::version_of(&self.client_version, cx);
        c.versions.compass = Self::version_of(&self.compass_version, cx);
        c.versions.resources = Self::version_of(&self.resources_version, cx);
        c.versions.gm = Self::version_of(&self.gm_version, cx);
        c.normalized()
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let config = self.collect(cx);
        self.problems = config.problems();
        if !self.problems.is_empty() {
            cx.notify();
            return;
        }
        let me = cx.entity_id();
        match self
            .installer
            .update(cx, |v, cx| v.customize_done(me, Some(config), cx))
        {
            Ok(true) => {}
            Ok(false) => {
                self.problems = vec![
                    "The installer isn't waiting for these options anymore. Close this window."
                        .into(),
                ];
                cx.notify();
            }
            Err(_) => {
                self.problems = vec!["The installer window was closed. Close this window and run the installer again.".into()];
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        self.installer
            .update(cx, |v, cx| v.customize_done(me, None, cx))
            .ok();
    }

    pub fn size(&self) -> (f32, f32) {
        if self.page == Page::Presets {
            return (500., 440.);
        }
        let c = &self.config;
        let parts = if self.preset == Preset::Custom {
            3
        } else {
            [c.patch_game, c.install_server, c.install_launcher]
                .iter()
                .filter(|on| **on)
                .count()
        };
        // Left column, then one column per installable part, at 16 px a rem.
        let width = 48. + LEFT_REMS * 16. + parts as f32 * (PART_REMS * 16. + 32.);
        let height = if self.preset == Preset::Custom {
            600.
        } else {
            520.
        };
        (width.max(560.), height)
    }

    fn presets_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_4()
            .child(muted("presets-intro", "What do you want to set up?", cx))
            .children(Preset::ALL.map(|preset| {
                let id = match preset {
                    Preset::ServerOnly => "server-only",
                    Preset::ClientOnly => "client-only",
                    Preset::LauncherOnly => "launcher-only",
                    Preset::Custom => "custom",
                };
                v_flex()
                    .gap_1()
                    .child(
                        Radio::new(SharedString::from(format!("preset-{id}")))
                            .label(preset.title())
                            .checked(self.preset == preset)
                            .on_change(cx.listener(move |this, _, window, cx| {
                                this.choose_preset(preset, window, cx)
                            })),
                    )
                    .child(div().pl_6().child(help(
                        SharedString::from(format!("preset-{id}-help")),
                        preset.description(),
                        cx,
                    )))
            }))
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        about: &'static str,
        opt: Opt,
        value: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locked = self.config.locked(opt);
        v_flex()
            .gap_1()
            .child(
                Checkbox::new(id)
                    .label(label)
                    .checked(value)
                    .disabled(locked.is_some())
                    .when_some(locked, |el, why| el.aria_description(why))
                    .on_change(cx.listener(move |this, next: &bool, window, cx| {
                        let next = *next;
                        this.set(window, cx, |c| match opt {
                            Opt::PatchGame => c.patch_game = next,
                            Opt::GmPanel => c.gm_panel = next,
                            Opt::InstallServer => c.install_server = next,
                            Opt::InstallLauncher => c.install_launcher = next,
                            Opt::CopyInstaller => c.copy_installer = next,
                            Opt::AddToPrograms => c.add_to_programs = next,
                            Opt::Shortcut => c.shortcut = next,
                            Opt::Registry => c.registry = next,
                            Opt::Edition | Opt::EditionOffline | Opt::Resources => {}
                        });
                    })),
            )
            .when_some(
                locked.or((!about.is_empty()).then_some(about)),
                |el, text| {
                    el.child(div().pl_6().child(help(
                        SharedString::from(format!("{id}-help")),
                        text,
                        cx,
                    )))
                },
            )
    }

    /// Folder name in the accent, the full path left to the picker; long paths read badly here.
    fn path_field(
        &self,
        id: &'static str,
        label: &'static str,
        path: Option<&Path>,
        picker: Picker,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        // Primary's iris is a fill colour; link is the shade that reads as text.
        let color = if disabled {
            theme.muted_foreground
        } else {
            theme.link
        };
        let name: SharedString = path
            .and_then(|p| p.file_name())
            .map_or("No selection".into(), |n| {
                n.to_string_lossy().into_owned().into()
            });
        v_flex()
            .gap_1()
            .child(div().text_sm().child(Text::new(
                SharedString::from(format!("{id}-label")).into(),
                label.into(),
            )))
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::Folder).text_color(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(Text::new(
                                SharedString::from(format!("{id}-value")).into(),
                                name,
                            )),
                    )
                    .child(
                        Button::new(id)
                            .outline()
                            .small()
                            .label("Browse…")
                            .accessibility_label(match picker {
                                Picker::Game => "Browse for game",
                                Picker::InstallDir => "Browse for install folder",
                                Picker::UserDir => "Browse for data folder",
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.browse(picker, window, cx)
                            })),
                    ),
            )
    }

    fn version_field(
        &self,
        id: &'static str,
        label: &'static str,
        select: &VersionSelect,
        disabled: bool,
    ) -> impl IntoElement {
        h_flex()
            .gap_4()
            .justify_between()
            .child(div().text_sm().child(Text::new(
                SharedString::from(format!("{id}-label")).into(),
                label.into(),
            )))
            .child(
                div().w(rems(10.)).child(
                    Select::new(select)
                        .accessibility_label(label)
                        .disabled(disabled),
                ),
            )
    }

    fn options_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &self.config;
        let custom = self.preset == Preset::Custom;
        let show_game = custom || c.patch_game;
        let show_server = custom || c.install_server;
        let show_launcher = custom || c.install_launcher;
        let offline_lock = c.locked(Opt::EditionOffline);
        let edition_lock = c.locked(Opt::Edition);
        let res_lock = c.locked(Opt::Resources);
        let section = |id: &'static str, title: &'static str| {
            v_flex().gap_3().child(section_title(id, title))
        };
        // Custom lists each part; a preset already decided which ones install.
        let toggle = |el: Div, id, label, about, opt, value, cx: &mut Context<Self>| {
            el.when(custom, |el| {
                el.child(self.check(id, label, about, opt, value, cx))
            })
        };

        let locations = section("locations", "Locations")
            .when(show_game, |el| {
                el.child(self.path_field(
                    "game-dir",
                    "Game",
                    c.game_dir.as_deref(),
                    Picker::Game,
                    !c.patch_game,
                    cx,
                ))
            })
            .child(self.path_field(
                "install-dir",
                "Install folder",
                Some(&c.install_dir),
                Picker::InstallDir,
                false,
                cx,
            ))
            .when(show_server, |el| {
                el.child(self.path_field(
                    "user-dir",
                    "Data folder",
                    Some(&c.user_dir),
                    Picker::UserDir,
                    !c.install_server,
                    cx,
                ))
            });
        let system = section("system", "System")
            .child(self.check(
                "registry",
                "Save install locations",
                "Allows uninstalling Open Shen and offline mode",
                Opt::Registry,
                c.registry,
                cx,
            ))
            .child(self.check(
                "copy-installer",
                "Keep the uninstaller",
                "Copies this installer into the install folder for repair and uninstall",
                Opt::CopyInstaller,
                c.copy_installer,
                cx,
            ))
            .when(cfg!(windows), |el| {
                el.child(self.check(
                    "add-to-programs",
                    "Add Open Shen to installed apps",
                    "Lets you uninstall Open Shen from Windows Settings",
                    Opt::AddToPrograms,
                    c.add_to_programs,
                    cx,
                ))
            });

        let mut parts: Vec<AnyElement> = Vec::new();
        if show_game {
            let game = toggle(
                section("game", "Game"),
                "patch-game",
                "Patch the game",
                "Installs the Open Shen client mod",
                Opt::PatchGame,
                c.patch_game,
                cx,
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .child(Text::new("edition-label".into(), "Patch edition".into())),
                    )
                    .child(
                        RadioGroup::vertical("edition")
                            .child(
                                Radio::new("edition-offline")
                                    .label("Offline (fully managed)")
                                    .disabled(offline_lock.is_some())
                                    .when_some(edition_lock.or(offline_lock), |el, why| {
                                        el.aria_description(why)
                                    }),
                            )
                            .child(
                                Radio::new("edition-patch")
                                    .label("Patch (needs external server)")
                                    .when_some(edition_lock, |el, why| el.aria_description(why)),
                            )
                            .selected_index(Some(edition_index(c.edition)))
                            .disabled(edition_lock.is_some())
                            .on_change(cx.listener(|this, ix: &usize, window, cx| {
                                let edition = if *ix == 0 {
                                    Edition::Offline
                                } else {
                                    Edition::Patch
                                };
                                if edition == Edition::Patch
                                    || this.config.locked(Opt::EditionOffline).is_none()
                                {
                                    this.set(window, cx, |c| c.edition = edition);
                                }
                            })),
                    )
                    .when_some(edition_lock.or(offline_lock), |el, why| {
                        el.child(div().pl_6().child(help("edition-help", why, cx)))
                    }),
            )
            .child(self.version_field(
                "client-version",
                "Client version",
                &self.client_version,
                !c.patch_game,
            ))
            .child(self.check(
                "gm-panel",
                "Install the GM panel",
                "An in-game panel for server commands",
                Opt::GmPanel,
                c.gm_panel,
                cx,
            ))
            .child(self.version_field(
                "gm-version",
                "GM panel version",
                &self.gm_version,
                !(c.patch_game && c.gm_panel),
            ));
            parts.push(game.into_any_element());
        }
        if show_server {
            let server =
                toggle(
                    section("server", "Server"),
                    "install-server",
                    "Install the server",
                    "The Open Shen server and required data",
                    Opt::InstallServer,
                    c.install_server,
                    cx,
                )
                .child(self.version_field(
                    "bin-version",
                    "Server version",
                    &self.bin_version,
                    !c.install_server,
                ))
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .child(Text::new("resources-label".into(), "Resources".into())),
                        )
                        .child(
                            RadioGroup::vertical("resources")
                                .child(
                                    Radio::new("resources-default")
                                        .label("Open Shen Resources")
                                        .when_some(res_lock, |el, why| el.aria_description(why)),
                                )
                                .child(
                                    Radio::new("resources-custom")
                                        .label("Custom link")
                                        .when_some(res_lock, |el, why| el.aria_description(why)),
                                )
                                .selected_index(Some(usize::from(self.custom_resources)))
                                .disabled(res_lock.is_some())
                                .on_change(cx.listener(|this, ix: &usize, _, cx| {
                                    this.custom_resources = *ix == 1;
                                    cx.notify();
                                })),
                        )
                        .when(self.custom_resources, |el| {
                            el.child(div().mt_2().child(
                                Input::new(&self.resources_url).disabled(res_lock.is_some()),
                            ))
                        })
                        .when_some(res_lock, |el, why| {
                            el.child(div().pl_6().child(help("resources-help", why, cx)))
                        }),
                )
                .when(!self.custom_resources, |el| {
                    el.child(self.version_field(
                        "resources-version",
                        "Resources version",
                        &self.resources_version,
                        !c.install_server,
                    ))
                });
            parts.push(server.into_any_element());
        }
        if show_launcher {
            let launcher = toggle(
                section("launcher", "YS Compass"),
                "install-launcher",
                "Install launcher",
                "YS Compass manages the game and server",
                Opt::InstallLauncher,
                c.install_launcher,
                cx,
            )
            .child(self.version_field(
                "compass-version",
                "YS Compass version",
                &self.compass_version,
                !c.install_launcher,
            ))
            .child(self.check(
                "shortcut",
                "Add YS Compass to the Start Menu",
                "",
                Opt::Shortcut,
                c.shortcut,
                cx,
            ));
            parts.push(launcher.into_any_element());
        }

        v_flex()
            .gap_4()
            .child(muted(
                "preset-chosen",
                format!("Preset: {}", self.preset.title()),
                cx,
            ))
            .child(
                h_flex()
                    .items_start()
                    .gap_8()
                    .child(
                        v_flex()
                            .w(rems(LEFT_REMS))
                            .flex_shrink_0()
                            .gap_6()
                            .child(locations)
                            .child(system),
                    )
                    .children(
                        parts
                            .into_iter()
                            .map(|part| div().flex_1().min_w(rems(PART_REMS)).child(part)),
                    ),
            )
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (back_label, next_label) = match self.page {
            Page::Presets => ("Cancel", "Next"),
            Page::Options => ("Back", "Install"),
        };
        v_flex()
            .px_6()
            .pb_4()
            .bg(theme.background)
            .child(div().h(px(1.)).my_4().bg(theme.border))
            .children(self.problems.iter().enumerate().map(|(i, p)| {
                error_text(SharedString::from(format!("problem-{i}")), p.clone(), cx)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("back")
                            .outline()
                            .label(back_label)
                            .on_click(cx.listener(|this, _, _, cx| match this.page {
                                Page::Presets => this.cancel(cx),
                                Page::Options => {
                                    this.page = Page::Presets;
                                    this.problems.clear();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("next")
                            .primary()
                            .label(next_label)
                            .on_click(cx.listener(|this, _, _, cx| match this.page {
                                Page::Presets => {
                                    this.page = Page::Options;
                                    cx.notify();
                                }
                                Page::Options => this.submit(cx),
                            })),
                    ),
            )
    }
}

impl Render for CustomizeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match self.page {
            Page::Presets => self.presets_page(cx).into_any_element(),
            Page::Options => self.options_page(cx).into_any_element(),
        };
        let footer = self.footer(cx).into_any_element();
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .px_6()
                    .pb_3()
                    .child(heading("customize-title", "Customize Installation")),
            )
            .child(
                div()
                    .id("customize-scroll")
                    .flex_1()
                    .min_h_0()
                    .px_6()
                    .pb_6()
                    .overflow_y_scrollbar()
                    .child(page),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn requirement_reasons_name_real_option_labels() {
        let config = include_str!("../../crates/open-shen-install/src/config.rs");
        let labels: Vec<&str> = config
            .split("\"Requires '")
            .skip(1)
            .map(|rest| &rest[..rest.find('\'').expect("reason closes its quote")])
            .collect();
        assert_eq!(labels.len(), 5);
        for label in labels {
            assert!(
                include_str!("customize.rs").contains(&format!("\"{label}\",")),
                "{label}"
            );
        }
    }
}
