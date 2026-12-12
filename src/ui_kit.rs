//! Shared pieces for Hush's small utility windows (tray menu, update and
//! install wizards): buttons, checkbox, progress bar, title bar and the
//! Win32 helpers those frameless windows need. Same tokens as the main window.

use gpui::{
    App, FontWeight, MouseButton, SharedString, Window, WindowControlArea, div, prelude::*, px, svg,
};

use crate::theme::{RADIUS_SM_PX, Theme};

/// Filled ink button for the main action.
pub(crate) fn primary_button(
    t: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(34.))
        .px(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_SM_PX))
        .bg(t.primary)
        .text_color(t.primary_text)
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .when(enabled, |el| {
            el.hover(move |s| s.bg(t.primary_active)).active(|s| s.opacity(0.88)).cursor_pointer()
        })
        .when(!enabled, |el| el.opacity(0.4))
        .child(label.into())
}

/// Quiet bordered button for secondary actions.
pub(crate) fn secondary_button(
    t: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(34.))
        .px(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_SM_PX))
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text)
        .when(enabled, |el| {
            el.hover(move |s| s.bg(t.surface_hover)).active(|s| s.opacity(0.8)).cursor_pointer()
        })
        .when(!enabled, |el| el.opacity(0.4))
        .child(label.into())
}

/// Square checkbox + label + optional hint, the whole row clickable.
pub(crate) fn checkbox_row(
    t: Theme,
    id: &'static str,
    checked: bool,
    label: &'static str,
    hint: Option<&'static str>,
) -> gpui::Stateful<gpui::Div> {
    let box_ = div()
        .size(px(18.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(if checked { t.primary } else { t.border_strong })
        .when(checked, |el| el.bg(t.primary))
        .when(checked, |el| {
            el.child(svg().path("icons/tick.svg").size(px(12.)).text_color(t.primary_text))
        });
    div()
        .id(id)
        .flex()
        .items_start()
        .gap(px(12.))
        .px(px(14.))
        .py(px(12.))
        .cursor_pointer()
        .hover(move |s| s.bg(t.surface_hover))
        .child(div().pt(px(1.)).child(box_))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(label),
                )
                .children(hint.map(|h| div().text_size(px(12.)).text_color(t.text_muted).child(h))),
        )
}

/// Rounded track with an ink fill; `value` in 0..=1.
pub(crate) fn progress_bar(t: Theme, value: f32) -> impl IntoElement {
    let v = value.clamp(0., 1.);
    div()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(t.track)
        .border_1()
        .border_color(t.border)
        .overflow_hidden()
        .child(div().h_full().w(gpui::relative(v)).rounded_full().bg(t.primary))
}

/// Small pill label ("Preview", "v0.2.0").
pub(crate) fn chip(t: Theme, label: impl Into<SharedString>, strong: bool) -> impl IntoElement {
    div()
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .rounded_full()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .when(strong, |el| el.bg(t.primary).text_color(t.primary_text))
        .when(!strong, |el| el.bg(t.track).border_1().border_color(t.border).text_color(t.text_secondary))
        .child(label.into())
}

/// Title bar for the wizard windows: logo + title, drag area, close button.
pub(crate) fn wizard_titlebar(
    t: Theme,
    title: &'static str,
    badge: Option<&'static str>,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id("wiz-titlebar")
        .flex()
        .items_center()
        .w_full()
        .h(px(36.))
        .flex_none()
        .bg(t.bg)
        .child(
            div()
                .id("wiz-drag")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .pl(px(16.))
                .gap(px(7.))
                .window_control_area(WindowControlArea::Drag)
                .when(cfg!(target_os = "linux"), |el| {
                    el.on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                })
                .child(svg().path("logo/mark.svg").w(px(20.)).h(px(18.)).flex_none().text_color(t.text))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(title),
                )
                .children(badge.map(|b| div().ml(px(4.)).child(chip(t, b, false)))),
        )
        .child(crate::widgets::window_btn(t, "win-close", "\u{2715}", on_close))
}

/// Inset content panel, as in the main window.
pub(crate) fn wizard_panel(t: Theme, content: impl IntoElement) -> gpui::Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .px(px(8.))
        .pb(px(8.))
        .child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .rounded(px(12.))
                .bg(t.panel)
                .border_1()
                .border_color(t.border)
                .overflow_hidden()
                .child(content),
        )
}

/// Open a small standalone app (fonts, theme, embedded assets) for preview /
/// setup modes that must not touch the running Hush.
pub(crate) fn run_standalone(open: impl FnOnce(&mut App) + 'static) {
    gpui::Application::new().with_assets(crate::assets::Assets).run(move |cx: &mut App| {
        cx.text_system()
            .add_fonts(crate::assets::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect())
            .expect("embedded fonts load");
        crate::theme::init(cx);
        open(cx);
        cx.activate(true);
    });
}

/// Logical bounds for a window of `size` centered on the primary display,
/// nudged by `dx` logical px (keeps preview windows from stacking).
pub(crate) fn centered_bounds(cx: &App, w: f32, h: f32, dx: f32) -> gpui::Bounds<gpui::Pixels> {
    let mut b = gpui::Bounds::centered(None, gpui::size(px(w), px(h)), cx);
    b.origin.x += px(dx);
    b
}

#[cfg(windows)]
pub(crate) fn hwnd_of(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else { return None };
    Some(windows::Win32::Foundation::HWND(win32.hwnd.get() as *mut _))
}

/// Bring a window to the front and give it keyboard focus.
pub(crate) fn force_foreground(_window: &Window) {
    #[cfg(windows)]
    if let Some(h) = hwnd_of(_window) {
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
            SetForegroundWindow, SetWindowPos,
        };
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// True while this window is the OS foreground window.
pub(crate) fn is_foreground(_window: &Window) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        return hwnd_of(_window).is_some_and(|h| unsafe { GetForegroundWindow() } == h);
    }
    #[cfg(not(windows))]
    _window.is_window_active()
}

/// "12.4 MB"
pub(crate) fn fmt_bytes(b: u64) -> String {
    let mb = b as f64 / (1024. * 1024.);
    if mb >= 1024. { format!("{:.2} GB", mb / 1024.) } else { format!("{mb:.1} MB") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_bytes() {
        assert_eq!(super::fmt_bytes(0), "0.0 MB");
        assert_eq!(super::fmt_bytes(12 * 1024 * 1024 + 400 * 1024), "12.4 MB");
        assert_eq!(super::fmt_bytes(3 * 1024 * 1024 * 1024 / 2), "1.50 GB");
    }
}

/// The Hush app tile: ink square with the wave mark (the tray / taskbar icon).
pub(crate) fn logo_tile(t: Theme, size: f32) -> impl IntoElement {
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(size * 0.26))
        .bg(t.primary)
        .child(svg().path("logo/mark.svg").w(px(size * 0.56)).h(px(size * 0.5)).text_color(t.primary_text))
}