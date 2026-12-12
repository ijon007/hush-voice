//! Custom tray right-click menu: a small frameless Hush-styled popup near the
//! cursor, clamped to the monitor's work area. Closes on item click, Escape, or
//! when another window takes the foreground (click outside).

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, FocusHandle, FontWeight, KeyDownEvent, Timer, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size, svg,
};

use crate::theme::{RADIUS_PX, Theme, theme};

/// Visible menu card size (logical px).
const MENU_W: f32 = 228.;
const ITEM_H: f32 = 34.;
const PAD: f32 = 5.;
const DIVIDER_H: f32 = 9.;
const HEADER_H: f32 = 44.;
/// Transparent margin around the card for its shadow.
const SHADOW: f32 = 12.;
/// Gap between the cursor and the card.
const GAP: f32 = 6.;

fn menu_h() -> f32 {
    HEADER_H + DIVIDER_H + ITEM_H * 3. + DIVIDER_H + PAD * 2. + 2.
}

/// --preview-tray: menu items only close the preview.
static PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Standalone preview at the cursor (--preview-tray).
pub(crate) fn open_preview(cx: &mut App) {
    PREVIEW.store(true, std::sync::atomic::Ordering::Relaxed);
    toggle(cx);
}

struct TrayMenuState(Option<WindowHandle<TrayMenu>>);
impl gpui::Global for TrayMenuState {}

#[derive(Clone, Copy)]
enum Item {
    Open,
    Updates,
    Quit,
}

pub(crate) struct TrayMenu {
    focus: FocusHandle,
    opened: Instant,
    closing: bool,
}

/// Show the menu (or close it if already open) for a tray click at the cursor.
pub(crate) fn toggle(cx: &mut App) {
    if let Some(h) = cx.try_global::<TrayMenuState>().and_then(|s| s.0) {
        cx.set_global(TrayMenuState(None));
        let _ = h.update(cx, |_, window, _| window.remove_window());
        return;
    }
    let (bounds, display_id) = placement(cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: None,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
            kind: WindowKind::PopUp,
            focus: true,
            show: true,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        },
        |window, cx| {
            prepare_popup(window);
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                TrayMenu { focus, opened: Instant::now(), closing: false }
            })
        },
    );
    if let Ok(handle) = opened {
        cx.set_global(TrayMenuState(Some(handle)));
        let _ = handle.update(cx, |_, window, _| crate::ui_kit::force_foreground(window));
        // Dismiss when focus moves elsewhere (click outside, Alt-Tab, Win key).
        cx.spawn(async move |cx| {
            loop {
                Timer::after(Duration::from_millis(80)).await;
                let keep = handle
                    .update(cx, |menu, window, _| {
                        menu.closing
                            || menu.opened.elapsed() < Duration::from_millis(350)
                            || crate::ui_kit::is_foreground(window)
                    })
                    .unwrap_or(false);
                if !keep {
                    let _ = cx.update(|cx| close(cx, handle));
                    break;
                }
            }
        })
        .detach();
    }
}

fn close(cx: &mut App, handle: WindowHandle<TrayMenu>) {
    if cx.try_global::<TrayMenuState>().and_then(|s| s.0) == Some(handle) {
        cx.set_global(TrayMenuState(None));
    }
    let _ = handle.update(cx, |_, window, _| window.remove_window());
}

/// Strip GPUI's popup frame bits so only our rounded card shows.
fn prepare_popup(_window: &Window) {
    #[cfg(windows)]
    if let Some(hwnd) = crate::ui_kit::hwnd_of(_window) {
        unsafe { crate::overlay::strip_window_frame(hwnd) };
    }
}

/// Window bounds: card's bottom-left corner just above-right of the cursor,
/// flipped / clamped so the whole card stays inside the work area.
#[cfg(windows)]
fn placement(cx: &App) -> (Bounds<gpui::Pixels>, Option<gpui::DisplayId>) {
    use windows::Win32::Foundation::{LPARAM, POINT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let fallback = || (Bounds::centered(None, size(px(MENU_W + SHADOW * 2.), px(menu_h() + SHADOW * 2.)), cx), None);
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return fallback();
    }
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return fallback();
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut monitors as *mut _ as isize));
    }
    let index = monitors.iter().position(|m| *m == monitor);
    let display = index.and_then(|i| cx.displays().get(i).cloned());
    let Some(display) = display else { return fallback() };
    let mon = info.rcMonitor;
    let logical_w = f32::from(display.bounds().size.width);
    let scale = if logical_w > 0. { (mon.right - mon.left) as f32 / logical_w } else { 1. };
    let work = info.rcWork;
    let to_l = |v: i32| v as f32 / scale;
    let (x, y) = place_card(
        (to_l(pt.x), to_l(pt.y)),
        (to_l(work.left), to_l(work.top), to_l(work.right), to_l(work.bottom)),
        (MENU_W, menu_h()),
    );
    let origin = point(px(x - SHADOW), px(y - SHADOW));
    (
        Bounds { origin, size: size(px(MENU_W + SHADOW * 2.), px(menu_h() + SHADOW * 2.)) },
        Some(display.id()),
    )
}

#[cfg(windows)]
unsafe extern "system" fn collect(
    m: windows::Win32::Graphics::Gdi::HMONITOR,
    _: windows::Win32::Graphics::Gdi::HDC,
    _: *mut windows::Win32::Foundation::RECT,
    data: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    unsafe { (*(data.0 as *mut Vec<windows::Win32::Graphics::Gdi::HMONITOR>)).push(m) };
    windows::core::BOOL(1)
}

#[cfg(not(windows))]
fn placement(cx: &App) -> (Bounds<gpui::Pixels>, Option<gpui::DisplayId>) {
    (Bounds::centered(None, size(px(MENU_W + SHADOW * 2.), px(menu_h() + SHADOW * 2.)), cx), None)
}

/// Top-left of the card for a click at `cursor` inside `work` (l, t, r, b).
/// Prefers above-right of the cursor (taskbar at the bottom), flips below /
/// left when there's no room, then clamps with an 8px margin.
fn place_card(cursor: (f32, f32), work: (f32, f32, f32, f32), card: (f32, f32)) -> (f32, f32) {
    const MARGIN: f32 = 8.;
    let (cx, cy) = cursor;
    let (l, t, r, b) = work;
    let (w, h) = card;
    let mut x = cx + GAP;
    if x + w > r - MARGIN {
        x = cx - GAP - w;
    }
    let mut y = cy - GAP - h;
    if y < t + MARGIN {
        y = cy + GAP;
    }
    let x = x.clamp(l + MARGIN, (r - MARGIN - w).max(l + MARGIN));
    let y = y.clamp(t + MARGIN, (b - MARGIN - h).max(t + MARGIN));
    (x, y)
}

impl TrayMenu {
    fn run(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        cx.set_global(TrayMenuState(None));
        window.remove_window();
        if PREVIEW.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        cx.defer(move |cx| match item {
            Item::Open => crate::show_main_window(cx),
            Item::Updates => crate::update_wizard::open(cx, true),
            Item::Quit => cx.quit(),
        });
    }

    fn item(
        &self,
        t: Theme,
        id: &'static str,
        icon: &'static str,
        label: gpui::SharedString,
        trailing: Option<gpui::AnyElement>,
        item: Item,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .group(id)
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(ITEM_H))
            .px(px(10.))
            .rounded(px(7.))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text_secondary)
            .hover(move |s| s.bg(t.surface_selected).text_color(t.text))
            .active(|s| s.opacity(0.85))
            .cursor_pointer()
            .child(
                svg()
                    .path(icon)
                    .size(px(15.))
                    .flex_none()
                    .text_color(t.text_secondary)
                    .group_hover(id, move |s| s.text_color(t.text)),
            )
            .child(div().flex_1().child(label))
            .children(trailing)
            .on_click(cx.listener(move |this, _, window, cx| this.run(item, window, cx)))
    }
}

impl Render for TrayMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let available = cx
            .try_global::<crate::update::Updates>()
            .and_then(|u| u.available.as_ref().map(|r| r.version.clone()));
        let divider = || div().h(px(DIVIDER_H)).flex().items_center().px(px(6.)).child(div().h(px(1.)).w_full().bg(t.border));
        let update_label: gpui::SharedString = match &available {
            Some(v) => format!("Update to {v}").into(),
            None => "Check for updates".into(),
        };
        let dot = available.is_some().then(|| div().size(px(7.)).rounded_full().bg(t.text).into_any_element());
        div()
            .size_full()
            .p(px(SHADOW))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.closing = true;
                    cx.set_global(TrayMenuState(None));
                    window.remove_window();
                }
            }))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .p(px(PAD))
                    .rounded(px(RADIUS_PX))
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.border_strong)
                    .shadow_lg()
                    .text_color(t.text)
            .font_family("Instrument Sans")
                    .child(
                        div()
                            .h(px(HEADER_H))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .px(px(8.))
                            .child(crate::ui_kit::logo_tile(t, 26.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("Hush"))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(t.text_muted)
                                            .child(format!("Version {}", crate::update::VERSION)),
                                    ),
                            ),
                    )
                    .child(divider())
                    .child(self.item(t, "tray-open", "icons/home.svg", "Open Hush".into(), None, Item::Open, cx))
                    .child(self.item(t, "tray-update", "icons/download.svg", update_label, dot, Item::Updates, cx))
                    .child(divider())
                    .child(self.item(t, "tray-quit", "icons/power.svg", "Quit Hush".into(), None, Item::Quit, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::place_card;

    const WORK: (f32, f32, f32, f32) = (0., 0., 1920., 1040.);

    #[test]
    fn opens_above_right_of_a_taskbar_click() {
        let (x, y) = place_card((1500., 1060.), WORK, (228., 200.));
        assert_eq!(x, 1506.);
        // Clamped above the taskbar.
        assert!(y + 200. <= 1040. - 8.);
    }

    #[test]
    fn flips_left_at_the_right_edge() {
        let (x, _) = place_card((1915., 1060.), WORK, (228., 200.));
        assert!(x + 228. <= 1920. - 8.);
    }

    #[test]
    fn flips_below_for_a_top_taskbar() {
        let (_, y) = place_card((900., 10.), (0., 40., 1920., 1080.), (228., 200.));
        assert!(y >= 48.);
    }
}
