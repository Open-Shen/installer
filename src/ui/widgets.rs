use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Kit's Linux close button skips should_close, so `on_close` decides instead.
/// Our own bar on every OS: a drag strip and one close button, no native controls.
pub fn title_bar(
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .flex_shrink_0()
        .h(px(36.))
        .pr_1()
        .items_center()
        .child(
            div()
                .id("drag-area")
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag)
                // Windows moves through the Drag hit test; the others need asking.
                .when(!cfg!(windows), |el| {
                    el.on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                }),
        )
        .child(
            Button::new("close-window")
                .ghost()
                .small()
                .icon(IconName::WindowClose)
                .accessibility_label("Close")
                .on_click(on_close),
        )
}

pub fn heading_font() -> SharedString {
    "Rubik".into()
}

pub fn heading(id: &'static str, label: impl Into<SharedString>) -> impl IntoElement {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(label.clone())
        .text_xl()
        .font_family(heading_font())
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

pub fn section_title(id: impl Into<ElementId>, label: impl Into<SharedString>) -> impl IntoElement {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(label.clone())
        .text_base()
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}

pub fn muted(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(Text::new(id.into(), label.into()))
}

/// A muted status line that screen readers announce as it changes.
pub fn live_status(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    LiveRegion::new(id, label)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

/// An error that interrupts the screen reader, for failures that block the task.
pub fn live_error(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    LiveRegion::new(id, label)
        .assertive()
        .text_sm()
        .text_color(cx.theme().danger)
}

pub fn help(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(Text::new(id.into(), label.into()))
}

pub fn error_text(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    div()
        .text_sm()
        .text_color(cx.theme().danger)
        .child(Text::new(id.into(), label.into()))
}

/// A ghost Button over a fill that drains right to left as `remaining` goes 1 -> 0.
pub fn countdown_button(
    id: &'static str,
    label: impl Into<SharedString>,
    remaining: f32,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .relative()
        .w_full()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.input)
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .bottom_0()
                .w(relative(remaining.clamp(0., 1.)))
                .bg(theme.progress_bar.opacity(0.22)),
        )
        .child(
            Button::new(id)
                .ghost()
                .w_full()
                .label(label)
                .on_click(on_click),
        )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LogKind {
    Step,
    Info,
    Warn,
    Error,
}

impl LogKind {
    /// How the line reads in the saved log file.
    pub fn prefix(self) -> &'static str {
        match self {
            LogKind::Step => "",
            LogKind::Info => "      ",
            LogKind::Warn => "      warning: ",
            LogKind::Error => "error: ",
        }
    }
}

/// The expandable install log, newest line at the bottom, coloured by kind.
pub fn log_console(
    lines: &[(LogKind, String)],
    scroll: &ScrollHandle,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id("install-log")
        .role(Role::Log)
        .aria_label("Install log")
        .flex_1()
        .min_h(rems(3.))
        .w_full()
        .p_2()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .text_left()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .vertical_scrollbar(scroll)
        .when(lines.is_empty(), |el| {
            el.child(Text::new(
                "install-log-empty".into(),
                "No output yet".into(),
            ))
        })
        // Lines only append, so the index is the line's identity.
        .children(lines.iter().enumerate().map(|(i, (kind, line))| {
            let (color, indent, text) = match kind {
                LogKind::Step => (theme.foreground, false, line.clone()),
                LogKind::Info => (theme.muted_foreground, true, line.clone()),
                LogKind::Warn => (theme.warning, true, format!("warning: {line}")),
                LogKind::Error => (theme.danger, false, format!("error: {line}")),
            };
            div()
                .text_color(color)
                .when(indent, |el| el.pl_4())
                .when(*kind == LogKind::Step, |el| {
                    el.mt_1().font_weight(FontWeight::MEDIUM)
                })
                .child(Text::new(
                    SharedString::from(format!("log-{i}")).into(),
                    text.into(),
                ))
        }))
}
