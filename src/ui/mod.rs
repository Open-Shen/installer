mod customize;
#[cfg(target_os = "linux")]
mod hypr;
mod installer;
mod widgets;

use anyhow::Result;
use std::borrow::Cow;

use gpui_kit::component::{Theme, ThemeRegistry, TitleBar};
use gpui_kit::*;

pub use installer::Start;

const THEME_SET: &str = include_str!("../../themes/theme.json");
const LIGHT: &str = "Open Shen Light";
const DARK: &str = "Open Shen Dark";

/// Inter and Rubik, as openshen.net uses them; static cuts of the site's variable fonts.
fn install_fonts(cx: &mut App) {
    let fonts: [&'static [u8]; 4] = [
        include_bytes!("../../assets/fonts/inter/Inter-400.ttf"),
        include_bytes!("../../assets/fonts/inter/Inter-500.ttf"),
        include_bytes!("../../assets/fonts/inter/Inter-600.ttf"),
        include_bytes!("../../assets/fonts/rubik/Rubik-600.ttf"),
    ];
    cx.text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
        .expect("bundled fonts load");
}

fn install_theme(cx: &mut App) {
    ThemeRegistry::global_mut(cx)
        .load_themes_from_str(THEME_SET)
        .expect("theme.json is a valid Kit ThemeSet");
    let registry = ThemeRegistry::global(cx);
    let light = registry
        .themes()
        .get(LIGHT)
        .cloned()
        .expect("light theme is in the set");
    let dark = registry
        .themes()
        .get(DARK)
        .cloned()
        .expect("dark theme is in the set");
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
    });
    // update() alone does not reload the colours; change() does.
    let mode = Theme::global(cx).mode;
    Theme::change(mode, None, cx);
}

fn follow_system_appearance(window: &mut Window, cx: &mut App) {
    // The window draws its own close button; no traffic lights.
    #[cfg(target_os = "macos")]
    window.set_native_titlebar_visibility(false);
    // Linux reads the appearance reliably only through a window.
    Theme::sync_system_appearance(Some(window), cx);
    window
        .observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx))
        .detach();
}

/// No native decorations anywhere; `widgets::title_bar` draws the only control.
fn window_options(size: Size<Pixels>, min_size: Size<Pixels>, cx: &App) -> WindowOptions {
    let base = TitleBar::window_options();
    // Stays resizable: a fixed window pins max to min on Wayland, which blocks growing for the log.
    WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size, cx)),
        window_min_size: Some(min_size),
        is_resizable: true,
        is_minimizable: true,
        window_decorations: Some(WindowDecorations::Client),
        ..base
    }
}

pub fn run(start: Start, config: open_shen_install::config::Config) -> Result<()> {
    application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            init(cx);
            install_fonts(cx);
            install_theme(cx);
            installer::open(start, config, cx);
            cx.activate(true);
        });
    Ok(())
}
