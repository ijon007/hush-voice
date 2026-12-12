//! System tray icon (dark tile) with Open Hush / Check for updates / Quit (a custom menu on Windows), and hiding the main
//! window to the tray. The hotkey keeps working while the window is hidden.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use gpui::{App, Timer, Window};

/// Main window HWND (0 until the first render).
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// True while the user has hidden the main window to the tray. Only an
/// explicit show (tray click / "Open Hush") clears it.
static HIDDEN_TO_TRAY: AtomicBool = AtomicBool::new(false);

/// The main window was created hidden at launch and has never been presented.
static NEVER_SHOWN: AtomicBool = AtomicBool::new(false);

/// GPUI's window procedure, which our subclass forwards to.
#[cfg(windows)]
static PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);

/// Wraps GPUI's window procedure for the main window. After sleep / monitor
/// power-off, Windows sends WM_DISPLAYCHANGE and GPUI 0.2.2 answers a
/// "monitor disconnected" with ShowWindow(SW_SHOWNORMAL), which pops a window
/// hidden to the tray back open. While the window is hidden to the tray we
/// strip SWP_SHOWWINDOW from every position change, so nothing but show_main()
/// can make it visible again.
#[cfg(windows)]
unsafe extern "system" fn main_wndproc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, SWP_SHOWWINDOW, WINDOWPOS, WM_WINDOWPOSCHANGING, WNDPROC,
    };
    if msg == WM_WINDOWPOSCHANGING && HIDDEN_TO_TRAY.load(Ordering::Relaxed) && lparam.0 != 0 {
        let pos = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
        pos.flags &= !SWP_SHOWWINDOW;
    }
    let prev: WNDPROC = unsafe { std::mem::transmute(PREV_WNDPROC.load(Ordering::Relaxed)) };
    unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
}

/// Remember the main window so the tray can show/hide it.
#[cfg(windows)]
pub(crate) fn register_main(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        let raw = win32.hwnd.get();
        if MAIN_HWND.swap(raw, Ordering::Relaxed) != raw {
            use windows::Win32::UI::WindowsAndMessaging::{GWLP_WNDPROC, SetWindowLongPtrW};
            let h = windows::Win32::Foundation::HWND(raw as *mut _);
            let prev = unsafe { SetWindowLongPtrW(h, GWLP_WNDPROC, main_wndproc as *const () as usize as isize) };
            PREV_WNDPROC.store(prev, Ordering::Relaxed);
        }
    }
}

/// GPUI 0.2.2's X11 window panics in window_handle() ("not implemented"), so
/// Linux finds the XID itself (platform::linux::own_main_window) on first hide.
#[cfg(not(windows))]
pub(crate) fn register_main(_window: &Window) {}

#[cfg(windows)]
fn hwnd() -> Option<windows::Win32::Foundation::HWND> {
    let raw = MAIN_HWND.load(Ordering::Relaxed);
    (raw != 0).then(|| windows::Win32::Foundation::HWND(raw as *mut _))
}

/// The main window is being created hidden (login / --minimized launch).
pub(crate) fn start_hidden() {
    HIDDEN_TO_TRAY.store(true, Ordering::Relaxed);
    NEVER_SHOWN.store(cfg!(windows), Ordering::Relaxed);
}

/// True once if the hidden-at-launch window has not been presented yet.
pub(crate) fn take_never_shown() -> bool {
    NEVER_SHOWN.swap(false, Ordering::Relaxed)
}

/// Allow the window to become visible again (see `main_wndproc`).
pub(crate) fn clear_hidden() {
    HIDDEN_TO_TRAY.store(false, Ordering::Relaxed);
}

/// Safety net after the first presentation: if the window still isn't visible,
/// show it the plain way.
pub(crate) fn ensure_visible() {
    #[cfg(windows)]
    if !HIDDEN_TO_TRAY.load(Ordering::Relaxed)
        && let Some(h) = hwnd()
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
        };
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(h);
            }
        }
    }
}

/// Linux: X11 ignores `show: false`, so hide the window once it is mapped.
#[cfg(target_os = "linux")]
pub(crate) fn hide_main_soon(cx: &mut App) {
    cx.spawn(async move |_| {
        for _ in 0..40 {
            Timer::after(Duration::from_millis(100)).await;
            if crate::platform::linux::own_main_window() != 0 {
                hide_main();
                return;
            }
        }
    })
    .detach();
}

/// Hide the main window (it stays alive; the tray brings it back).
pub(crate) fn hide_main() {
    HIDDEN_TO_TRAY.store(true, Ordering::Relaxed);
    #[cfg(windows)]
    if let Some(h) = hwnd() {
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut xid = MAIN_HWND.load(Ordering::Relaxed);
        if xid == 0 {
            xid = crate::platform::linux::own_main_window();
            MAIN_HWND.store(xid, Ordering::Relaxed);
        }
        if xid != 0 {
            crate::platform::linux::hide_window(xid);
        }
    }
}

/// Show, restore and focus the main window.
pub(crate) fn show_main() {
    HIDDEN_TO_TRAY.store(false, Ordering::Relaxed);
    #[cfg(windows)]
    if let Some(h) = hwnd() {
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
        };
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
    }
    #[cfg(target_os = "linux")]
    match MAIN_HWND.load(Ordering::Relaxed) {
        0 => crate::platform::linux::show_window(crate::platform::linux::own_main_window()),
        xid => crate::platform::linux::show_window(xid),
    }
}

/// Keeps the tray icon alive for the app's lifetime.
struct Tray {
    #[cfg(not(target_os = "linux"))]
    _icon: tray_icon::TrayIcon,
}

impl gpui::Global for Tray {}

/// Create the tray icon once (reused if it already exists) and pump its events.
pub(crate) fn init(cx: &mut App) {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    if cx.has_global::<Tray>() {
        return;
    }
    #[cfg(not(target_os = "linux"))]
    let (open, quit, menu) = {
        let open = MenuItem::new("Open Hush", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        let _ = menu.append_items(&[&open, &PredefinedMenuItem::separator(), &quit]);
        (open, quit, menu)
    };
    #[cfg(not(target_os = "linux"))]
    let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
    #[cfg(target_os = "linux")]
    let (open_id, quit_id) = (tray_icon::menu::MenuId::new("hush-open"), tray_icon::menu::MenuId::new("hush-quit"));
    #[cfg(not(target_os = "linux"))]
    {
        let mut builder = TrayIconBuilder::new().with_tooltip("Hush");
        // Windows: right-click opens our own Hush-styled menu (tray_menu.rs)
        // instead of the native Win32 popup.
        #[cfg(not(windows))]
        {
            builder = builder.with_menu(Box::new(menu)).with_menu_on_left_click(false);
        }
        #[cfg(windows)]
        drop(menu);
        // Exe resource 1 is the dark tile icon (build.rs).
        #[cfg(windows)]
        if let Ok(icon) = tray_icon::Icon::from_resource(1, None) {
            builder = builder.with_icon(icon);
        }
        let Ok(icon) = builder.build() else {
            eprintln!("tray: could not create the tray icon");
            return;
        };
        cx.set_global(Tray { _icon: icon });
    }
    // Linux: tray-icon (libayatana-appindicator) needs GTK and a GTK main loop,
    // which GPUI doesn't run, so the icon lives on its own thread. Menu / click
    // events still arrive through the same global receivers polled below.
    #[cfg(target_os = "linux")]
    {
        let (oid, qid) = (open_id.clone(), quit_id.clone());
        std::thread::Builder::new()
            .name("tray-gtk".into())
            .spawn(move || {
                if gtk::init().is_err() {
                    eprintln!("tray: GTK init failed, no tray icon");
                    return;
                }
                let open = MenuItem::with_id(oid, "Open Hush", true, None);
                let quit = MenuItem::with_id(qid, "Quit", true, None);
                let menu = Menu::new();
                let _ = menu.append_items(&[&open, &PredefinedMenuItem::separator(), &quit]);
                let mut builder = TrayIconBuilder::new()
                    .with_tooltip("Hush")
                    .with_title("Hush")
                    .with_menu(Box::new(menu));
                const RGBA: &[u8] = include_bytes!("../assets/logo/tray-64.rgba");
                if let Ok(icon) = tray_icon::Icon::from_rgba(RGBA.to_vec(), 64, 64) {
                    builder = builder.with_icon(icon);
                }
                match builder.build() {
                    Ok(_icon) => gtk::main(),
                    Err(e) => eprintln!("tray: could not create the tray icon: {e}"),
                }
            })
            .ok();
        cx.set_global(Tray {});
    }

    cx.spawn(async move |cx| {
        loop {
            Timer::after(Duration::from_millis(100)).await;
            let mut want_show = crate::single_instance::take_show_request();
            let mut want_menu = false;
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                match event {
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => {
                        want_show = true;
                    }
                    TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, .. } => {
                        want_menu = cfg!(windows);
                    }
                    _ => {}
                }
            }
            if want_menu {
                let _ = cx.update(|cx| crate::tray_menu::toggle(cx));
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == open_id {
                    want_show = true;
                } else if event.id == quit_id {
                    let _ = cx.update(|cx| cx.quit());
                    return;
                }
            }
            if want_show {
                let _ = cx.update(|cx| crate::show_main_window(cx));
            }
        }
    })
    .detach();
}
