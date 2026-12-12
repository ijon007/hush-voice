#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app_icon;
mod platform;
mod crashlog;
mod assets;
mod chord;
mod hotkey;
mod launch;
mod main_window;
mod models;
mod engine;
mod escape;
mod history;
mod paste;
mod overlay;
mod pipeline;
mod prefs;
mod single_instance;
mod sounds;
mod text_field;
mod theme;
mod installer;
mod tray;
mod tray_menu;
mod ui_kit;
mod update;
mod update_wizard;
mod widgets;

use std::time::Duration;

use gpui::{
    App, Application, Bounds, Global, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions,
    prelude::*, px, size,
};

use hotkey::register_hotkey;
use main_window::MainWindow;
use overlay::{PERSIST_OVERLAY, show_overlay};

fn main() {
    launch::trace("process main");
    crashlog::install();
    #[cfg(target_os = "linux")]
    {
        // Several threads (ours, GTK tray, global-hotkey) talk Xlib.
        unsafe { x11::xlib::XInitThreads() };
        crashlog::debug(&format!("start v{} cpus={:?}", env!("CARGO_PKG_VERSION"), std::thread::available_parallelism().ok()));
    }
    // Debug tools (no window):
    //   hush-voice --transcribe <file.wav> [model-id-or-path] [language]
    //   hush-voice --download <fast|balanced|best>
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--transcribe" {
        std::process::exit(cli_transcribe(&args[2], args.get(3).map(String::as_str), args.get(4).cloned()));
    }
    if args.len() >= 3 && args[1] == "--download" {
        std::process::exit(cli_download(&args[2]));
    }
    // Setup modes (Hush-Setup-*.exe, --install, --update, --uninstall,
    // --preview-installer) and the update wizard preview run on their own,
    // without the tray / hotkey / single-instance claim.
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    if let Some(mode) = installer::mode_from(&args, &exe_name) {
        std::process::exit(installer::run(mode));
    }
    if args.iter().skip(1).any(|a| a == "--preview-update") {
        ui_kit::run_standalone(|cx| {
            update::init_preview(cx);
            update_wizard::open_preview(cx, -300.);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
        return;
    }
    if args.iter().skip(1).any(|a| a == "--preview-tray") {
        ui_kit::run_standalone(|cx| {
            update::init_preview(cx);
            tray_menu::open_preview(cx);
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
        return;
    }
    let launch = launch::LaunchArgs::from_env();
    // A second copy would fight the first for the hotkey and tray icon. Hand over
    // to the running one (it shows its window, unless this is a login or
    // --minimized launch) and exit.
    if !single_instance::claim(!(launch.autostart || launch.minimized)) {
        return;
    }
    launch::trace("instance claimed");
    Application::new().with_assets(assets::Assets).run(move |cx: &mut App| {
        launch::trace("gpui ready");
        cx.text_system()
            .add_fonts(assets::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect())
            .expect("embedded fonts load");
        theme::init(cx);
        prefs::init(cx);
        // Installs from before --autostart existed: upgrade the startup command in place.
        prefs::autostart::refresh_command();
        let hidden = launch.start_hidden(prefs::prefs(cx).start_minimized);
        launch::trace("prefs loaded");
        let keep = prefs::prefs(cx).keep_history;
        history::init(cx, keep);
        register_hotkey(cx);
        launch::trace("hotkey ready");
        // At login the network is often not up yet, so a check now would just fail
        // silently and never retry; wait a bit then.
        update::init(cx, if launch.autostart { Duration::from_secs(30) } else { Duration::ZERO });
        tray::init(cx);
        launch::trace("tray ready");

        // Hotkey, tray and update checks are live before the (slowest) window.
        open_main(cx, hidden);
        launch::trace(if hidden { "main window created (hidden)" } else { "main window created" });

        if PERSIST_OVERLAY {
            show_overlay(cx);
        }
        prewarm_model(cx, Duration::from_millis(if launch.autostart { 8_000 } else { 1_500 }));

        if !hidden {
            cx.activate(true);
        }
    });
}

/// The main window's handle, so the tray can bring it back.
struct MainHandle(WindowHandle<MainWindow>);

impl Global for MainHandle {}

/// Create the main window. `hidden` creates it without ever presenting it (no
/// flash, no focus steal); `show_main_window` presents it on first use.
pub(crate) fn open_main(cx: &mut App, hidden: bool) {
    let (w, h) = window_size(cx);
    let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
    if hidden {
        tray::start_hidden();
    }
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Hush".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            show: !hidden,
            focus: !hidden,
            is_resizable: false,
            is_minimizable: true,
            // Linux: draw our own titlebar instead of the WM's (Windows
            // keeps GPUI's default, which hides the native caption).
            window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
            window_min_size: Some(size(px(MIN_W.min(w)), px(MIN_H.min(h)))),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| MainWindow::new(window, cx)),
    );
    match opened {
        Ok(handle) => {
            cx.set_global(MainHandle(handle));
            // X11 ignores `show: false`; hide it as soon as it is mapped.
            #[cfg(target_os = "linux")]
            if hidden {
                tray::hide_main_soon(cx);
            }
        }
        Err(e) => eprintln!("could not open the main window: {e}"),
    }
}

/// Bring the main window to the front: first presentation of a window created
/// hidden at launch, restore from the tray, or re-create it if it is gone.
pub(crate) fn show_main_window(cx: &mut App) {
    let existing = cx.try_global::<MainHandle>().map(|h| h.0);
    if let Some(handle) = existing {
        if tray::take_never_shown() {
            tray::clear_hidden();
            if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
                // activate_window applies the saved bounds and shows it; make sure.
                cx.spawn(async move |_| {
                    gpui::Timer::after(Duration::from_millis(400)).await;
                    tray::ensure_visible();
                })
                .detach();
                return;
            }
        } else if handle.update(cx, |_, _, _| ()).is_ok() {
            tray::show_main();
            return;
        }
    }
    open_main(cx, false);
    cx.activate(true);
}

/// Load the selected speech model in the background shortly after launch, so the
/// first dictation of the session doesn't pay the model load. `delay` keeps it
/// off the login rush; no-op when no model is downloaded yet.
fn prewarm_model(cx: &App, delay: Duration) {
    let p = prefs::prefs(cx);
    let Some(path) = engine::resolve(&p.model, p.custom_model.as_deref()) else { return };
    let _ = std::thread::Builder::new().name("model-prewarm".into()).spawn(move || {
        std::thread::sleep(delay);
        launch::trace("model prewarm start");
        engine::preload(&path);
        launch::trace("model prewarm done");
    });
}

/// Designed size of the main window (logical px).
const WINDOW_W: f32 = 1042.;
const WINDOW_H: f32 = 756.;
/// Smallest the layout still works at.
const MIN_W: f32 = 760.;
const MIN_H: f32 = 520.;

/// Designed size, shrunk to fit the monitor's work area (taskbar excluded).
/// At 125% on a 1366x768 laptop the designed height doesn't fit.
fn window_size(cx: &App) -> (f32, f32) {
    let Some((aw, ah)) = work_area(cx) else { return (WINDOW_W, WINDOW_H) };
    // Leave a margin so the window doesn't touch the screen edges.
    let w = WINDOW_W.min(aw - 32.).max(MIN_W.min(aw));
    let h = WINDOW_H.min(ah - 32.).max(MIN_H.min(ah));
    (w, h)
}

/// Primary monitor work area in logical px.
#[cfg(windows)]
fn work_area(cx: &App) -> Option<(f32, f32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut r = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut r as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
    }
    // Work area is in physical px; the display bounds tell us the scale.
    let display = cx.primary_display()?;
    let logical_w = f32::from(display.bounds().size.width);
    let phys_w = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
        )
    } as f32;
    let scale = if logical_w > 0. && phys_w > 0. { phys_w / logical_w } else { 1. };
    Some(((r.right - r.left) as f32 / scale, (r.bottom - r.top) as f32 / scale))
}

#[cfg(not(windows))]
fn work_area(cx: &App) -> Option<(f32, f32)> {
    let s = cx.primary_display()?.bounds().size;
    Some((f32::from(s.width), f32::from(s.height) - 48.))
}

fn cli_transcribe(wav: &str, model: Option<&str>, lang: Option<String>) -> i32 {
    let prefs = prefs::load_standalone();
    let id = model.unwrap_or(&prefs.model);
    let path = engine::resolve(id, prefs.custom_model.as_deref())
        .or_else(|| Some(std::path::PathBuf::from(id)).filter(|p| p.is_file()));
    let Some(path) = path else {
        eprintln!("no model '{id}' on disk");
        return 2;
    };
    let mut reader = match hound::WavReader::open(wav) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("open {wav}: {e}");
            return 2;
        }
    };
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().filter_map(Result::ok).map(|s| s as f32 / max).collect()
        }
    };
    let ch = spec.channels.max(1) as usize;
    let mono: Vec<f32> = raw.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect();
    let settings = pipeline::Settings {
        style: prefs.style,
        shortcuts: main_window::load_shortcuts(),
        words: main_window::load_words(),
        // Optional third argument overrides the saved language.
        language: lang.unwrap_or_else(|| prefs.language.clone()),
    };
    let t0 = std::time::Instant::now();
    match pipeline::run(&path, &mono, spec.sample_rate, &settings) {
        Ok(Some(out)) => {
            println!("model: {}", path.display());
            println!("backend: {}", if out.gpu { "GPU (Vulkan)" } else { "CPU" });
            println!("audio: {:.2}s", out.seconds);
            println!("load: {} ms, inference: {} ms, total: {} ms", out.load_ms, out.infer_ms, t0.elapsed().as_millis());
            println!("raw: {}", out.raw);
            println!("text: {}", out.text);
            0
        }
        Ok(None) => {
            println!("(nothing to transcribe)");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn cli_download(id: &str) -> i32 {
    let Some(m) = engine::model_info(id) else {
        eprintln!("unknown model '{id}'");
        return 2;
    };
    let dl = engine::start_download(m);
    let t0 = std::time::Instant::now();
    while dl.running() {
        std::thread::sleep(std::time::Duration::from_millis(500));
        eprint!("\r{:.0}%   ", dl.progress() * 100.);
    }
    let ok = dl.status.load(std::sync::atomic::Ordering::Relaxed) == 1;
    eprintln!("\n{} in {:.1}s", if ok { "done" } else { "failed" }, t0.elapsed().as_secs_f32());
    if ok { 0 } else { 1 }
}
