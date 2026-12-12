//! Hush's own installer, replacing the Inno Setup wizard. The release's
//! `Hush-Setup-x.y.z.exe` is this same binary: started under a `Hush-Setup*`
//! name (or with `--install`) it shows the install wizard and copies itself to
//! %LOCALAPPDATA%\Programs\Hush. Other modes:
//!   --update             update wizard handoff: progress only, then relaunch
//!   --silent             no window, default options
//!   --uninstall          Add/Remove Programs entry
//!   --preview-installer  click through the wizard; nothing is written

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, FontWeight, SharedString, Timer, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size, svg,
};

use crate::theme::{RADIUS_PX, Theme, theme};
use crate::ui_kit::{checkbox_row, chip, primary_button, progress_bar, secondary_button, wizard_panel, wizard_titlebar};

pub(crate) const UPDATE_FLAG: &str = "--update";
const INSTALL_FLAG: &str = "--install";
const SILENT_FLAG: &str = "--silent";
const UNINSTALL_FLAG: &str = "--uninstall";
const PREVIEW_FLAGS: [&str; 2] = ["--preview-installer", "--preview"];

/// Same key Inno Setup used, so the Apps & features entry is replaced, not doubled.
const UNINSTALL_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{8F1C6B2E-5A0D-4F2B-9C3E-6A7D1B2C3D4E}_is1";
const APP_EXE: &str = "hush-voice.exe";

const W: f32 = 600.;
const H: f32 = 460.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Install,
    Update,
    Silent,
    Uninstall,
    Preview,
}

/// Which setup mode (if any) these args / this exe name ask for.
pub(crate) fn mode_from(args: &[String], exe_name: &str) -> Option<Mode> {
    let has = |f: &str| args.iter().skip(1).any(|a| a == f);
    if PREVIEW_FLAGS.iter().any(|f| has(f)) {
        return Some(Mode::Preview);
    }
    if has(UNINSTALL_FLAG) {
        return Some(Mode::Uninstall);
    }
    let setup_named = exe_name.to_ascii_lowercase().starts_with("hush-setup");
    if has(SILENT_FLAG) && (setup_named || has(INSTALL_FLAG)) {
        return Some(Mode::Silent);
    }
    if has(UPDATE_FLAG) {
        return Some(Mode::Update);
    }
    if has(INSTALL_FLAG) || setup_named {
        return Some(Mode::Install);
    }
    None
}

#[derive(Clone)]
pub(crate) struct Options {
    pub dir: PathBuf,
    pub desktop: bool,
    pub autostart: bool,
    pub launch: bool,
}

pub(crate) fn default_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Programs").join("Hush")
}

/// Run the requested mode; returns the process exit code.
pub(crate) fn run(mode: Mode) -> i32 {
    match mode {
        Mode::Silent => {
            let opts = Options { dir: default_dir(), desktop: false, autostart: true, launch: false };
            match install(&opts, false, &|_, _| {}) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("install failed: {e}");
                    1
                }
            }
        }
        _ => {
            crate::ui_kit::run_standalone(move |cx| open(cx, mode, if mode == Mode::Preview { 280. } else { 0. }));
            0
        }
    }
}

/// Open the wizard window in `mode` (`dx` shifts it sideways for previews).
pub(crate) fn open(cx: &mut App, mode: Mode, dx: f32) {
    let bounds = crate::ui_kit::centered_bounds(cx, W, H, dx);
    let title = if mode == Mode::Uninstall { "Uninstall Hush" } else { "Hush Setup" };
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, ..Default::default() }),
            is_resizable: false,
            is_minimizable: true,
            window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
            window_min_size: Some(size(px(W), px(H))),
            ..Default::default()
        },
        |window, cx| {
            crate::app_icon::apply(window);
            cx.new(|cx| {
                let mut w = SetupWizard::new(mode);
                if mode == Mode::Update {
                    w.start(cx);
                }
                w
            })
        },
    );
    // Closing the last setup window ends a standalone setup process.
    if opened.is_ok() {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    }
}

#[derive(Clone, PartialEq)]
enum Step {
    Welcome,
    Options,
    Working,
    Done,
    Failed(String),
    ConfirmUninstall,
}

type Shared = Arc<Mutex<(f32, String, Option<Result<(), String>>)>>;

struct SetupWizard {
    mode: Mode,
    step: Step,
    opts: Options,
    remove_data: bool,
    shared: Shared,
}

impl SetupWizard {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            step: if mode == Mode::Uninstall { Step::ConfirmUninstall } else { Step::Welcome },
            opts: Options { dir: default_dir(), desktop: true, autostart: true, launch: true },
            remove_data: false,
            shared: Arc::new(Mutex::new((0., String::new(), None))),
        }
    }

    fn preview(&self) -> bool {
        self.mode == Mode::Preview
    }

    /// Start installing / uninstalling on a worker thread and poll it.
    fn start(&mut self, cx: &mut Context<Self>) {
        self.step = Step::Working;
        *self.shared.lock().unwrap() = (0., "Preparing\u{2026}".into(), None);
        let shared = self.shared.clone();
        let (mode, opts, remove_data) = (self.mode, self.opts.clone(), self.remove_data);
        std::thread::spawn(move || {
            let report = |p: f32, label: &str| {
                let mut s = shared.lock().unwrap();
                s.0 = p;
                s.1 = label.to_string();
            };
            let result = match mode {
                Mode::Preview => simulate(&report),
                Mode::Uninstall => uninstall(remove_data, &report),
                _ => install(&opts, mode == Mode::Update, &report),
            };
            shared.lock().unwrap().2 = Some(result);
        });
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(40)).await;
                let done = this
                    .update(cx, |this, cx| {
                        let result = this.shared.lock().unwrap().2.clone();
                        if let Some(r) = result {
                            this.step = match r {
                                Ok(()) => Step::Done,
                                Err(e) => Step::Failed(e),
                            };
                            if this.step == Step::Done && this.mode == Mode::Update {
                                // Update handoff: reopen Hush without asking.
                                launch_installed(&this.opts.dir);
                                cx.spawn(async |_, cx| {
                                    Timer::after(Duration::from_millis(900)).await;
                                    let _ = cx.update(|cx| cx.quit());
                                })
                                .detach();
                            }
                        }
                        cx.notify();
                        result_is_some(&this.shared)
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    fn finish(&mut self, window: &mut Window) {
        if self.mode == Mode::Install && self.opts.launch {
            launch_installed(&self.opts.dir);
        }
        window.remove_window();
    }

    fn pick_dir(&mut self, cx: &mut Context<Self>) {
        let start = self.opts.dir.parent().map(Path::to_path_buf).unwrap_or_default();
        let task = rfd::AsyncFileDialog::new().set_directory(start).set_title("Choose where to install Hush").pick_folder();
        cx.spawn(async move |this, cx| {
            if let Some(folder) = task.await {
                let mut dir = folder.path().to_path_buf();
                if !dir.ends_with("Hush") {
                    dir.push("Hush");
                }
                let _ = this.update(cx, |this, cx| {
                    this.opts.dir = dir;
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

fn result_is_some(shared: &Shared) -> bool {
    shared.lock().unwrap().2.is_some()
}

impl Render for SetupWizard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let uninstall = self.mode == Mode::Uninstall;
        let steps: &[&str] = if uninstall { &["Confirm", "Remove", "Done"] } else { &["Welcome", "Options", "Install", "Done"] };
        let current = match (&self.step, uninstall) {
            (Step::ConfirmUninstall, _) => 0,
            (Step::Welcome, _) => 0,
            (Step::Options, _) => 1,
            (Step::Working, true) => 1,
            (Step::Working, false) => 2,
            (Step::Done, true) | (Step::Failed(_), true) => 2,
            (Step::Done, false) | (Step::Failed(_), false) => 3,
        };
        let body = match self.step.clone() {
            Step::Welcome => self.welcome(t).into_any_element(),
            Step::Options => self.options(t, cx).into_any_element(),
            Step::ConfirmUninstall => self.confirm_uninstall(t, cx).into_any_element(),
            Step::Working => self.working(t).into_any_element(),
            Step::Done => self.done(t, cx).into_any_element(),
            Step::Failed(e) => message(t, "icons/alert.svg", "Something went wrong", e).into_any_element(),
        };
        let footer = self.footer(t, cx);
        let title = if uninstall { "Uninstall Hush" } else { "Hush Setup" };
        let working = self.step == Step::Working;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .font_family("Instrument Sans")
            .child(wizard_titlebar(t, title, self.preview().then_some("Preview"), move |window, _| {
                if !working {
                    window.remove_window()
                }
            }))
            .child(
                wizard_panel(t, 
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(stepper(t, steps, current))
                        .child(div().flex_1().min_h(px(0.)).px(px(32.)).child(body))
                        .child(footer),
                ),
            )
    }
}

impl SetupWizard {
    fn welcome(&self, t: Theme) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(14.))
            .child(crate::ui_kit::logo_tile(t, 60.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Install Hush"))
                    .child(chip(t, format!("v{}", crate::update::VERSION), false)),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(t.text_secondary)
                    .child("Hold a shortcut, speak, and your words are typed wherever you are. Speech is turned into text on this PC \u{2014} nothing leaves it."),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("No admin rights needed. Installs for your Windows account only."),
            )
    }

    fn options(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let dir: SharedString = self.opts.dir.display().to_string().into();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .pt(px(8.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Setup options"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child("Install location"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h(px(34.))
                                    .px(px(12.))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .rounded(px(8.))
                                    .bg(t.input_bg)
                                    .border_1()
                                    .border_color(t.border)
                                    .child(svg().path("icons/folder.svg").size(px(14.)).flex_none().text_color(t.text_muted))
                                    .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_size(px(13.)).text_color(t.text).child(dir)),
                            )
                            .child(
                                secondary_button(t, "pick-dir", "Change\u{2026}", true)
                                    .on_click(cx.listener(|this, _, _, cx| this.pick_dir(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(RADIUS_PX))
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .child(
                        checkbox_row(t, "opt-desktop", self.opts.desktop, "Create a desktop shortcut", None)
                            .border_b_1()
                            .border_color(t.border)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.opts.desktop = !this.opts.desktop;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_row(
                            t,
                            "opt-autostart",
                            self.opts.autostart,
                            "Start Hush when I sign in",
                            Some("So your dictation shortcut is always ready"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.opts.autostart = !this.opts.autostart;
                            cx.notify();
                        })),
                    ),
            )
    }

    fn confirm_uninstall(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(14.))
            .child(crate::ui_kit::logo_tile(t, 56.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("Remove Hush from this PC?"))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(t.text_secondary)
                    .child("Hush, its shortcuts and its startup entry will be removed."),
            )
            .child(
                div()
                    .rounded(px(RADIUS_PX))
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .child(
                        checkbox_row(
                            t,
                            "opt-data",
                            self.remove_data,
                            "Also delete my settings, history and models",
                            Some("Keep these if you plan to install Hush again"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.remove_data = !this.remove_data;
                            cx.notify();
                        })),
                    ),
            )
    }

    fn working(&self, t: Theme) -> impl IntoElement {
        let (p, label, _) = self.shared.lock().unwrap().clone();
        let title = match self.mode {
            Mode::Uninstall => "Removing Hush\u{2026}",
            Mode::Update => "Updating Hush\u{2026}",
            _ => "Installing Hush\u{2026}",
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(14.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(progress_bar(t, p))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(label)
                    .child(format!("{:.0}%", p * 100.)),
            )
    }

    fn done(&self, t: Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.mode == Mode::Uninstall {
            return message(t, "icons/check.svg", "Hush was removed", "Thanks for trying Hush.".into()).into_any_element();
        }
        if self.mode == Mode::Update {
            return message(t, "icons/check.svg", "Hush is up to date", "Reopening Hush\u{2026}".into()).into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(14.))
            .child(svg().path("icons/check.svg").size(px(44.)).text_color(t.text))
            .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("Hush is ready"))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(t.text_secondary)
                    .child("Hold your dictation shortcut in any app and start talking. Hush lives in the system tray."),
            )
            .child(
                div()
                    .rounded(px(RADIUS_PX))
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.border)
                    .overflow_hidden()
                    .child(checkbox_row(t, "opt-launch", self.opts.launch, "Launch Hush now", None).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.opts.launch = !this.opts.launch;
                            cx.notify();
                        },
                    ))),
            )
            .into_any_element()
    }

    fn footer(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (secondary, primary): (Option<&'static str>, &'static str) = match (&self.step, self.mode) {
            (Step::Welcome, _) => (Some("Cancel"), "Next"),
            (Step::Options, _) => (Some("Back"), "Install"),
            (Step::ConfirmUninstall, _) => (Some("Cancel"), "Uninstall"),
            (Step::Working, Mode::Uninstall) => (None, "Removing\u{2026}"),
            (Step::Working, _) => (None, "Installing\u{2026}"),
            (Step::Done, Mode::Update) => (None, "Restarting\u{2026}"),
            (Step::Done, _) => (None, "Finish"),
            (Step::Failed(_), _) => (Some("Close"), "Try again"),
        };
        let enabled = !matches!(self.step, Step::Working) && !(self.step == Step::Done && self.mode == Mode::Update);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(20.))
            .py(px(16.))
            .border_t_1()
            .border_color(t.border)
            .child(div().flex_1().text_size(px(12.)).text_color(t.text_muted).child(if self.preview() {
                "Preview \u{2014} nothing is installed"
            } else {
                ""
            }))
            .children(secondary.map(|label| {
                secondary_button(t, "setup-secondary", label, true).on_click(cx.listener(|this, _, window, cx| {
                    match this.step {
                        Step::Options => {
                            this.step = Step::Welcome;
                            cx.notify();
                        }
                        _ => window.remove_window(),
                    }
                }))
            }))
            .child(primary_button(t, "setup-primary", primary, enabled).on_click(cx.listener(
                move |this, _, window, cx| {
                    if !enabled {
                        return;
                    }
                    match this.step {
                        Step::Welcome => {
                            this.step = Step::Options;
                            cx.notify();
                        }
                        Step::Options | Step::ConfirmUninstall | Step::Failed(_) => this.start(cx),
                        Step::Done => this.finish(window),
                        Step::Working => {}
                    }
                },
            )))
    }
}

fn stepper(t: Theme, steps: &[&'static str], current: usize) -> impl IntoElement {
    div().flex().items_center().gap(px(6.)).px(px(32.)).pt(px(22.)).pb(px(6.)).children(
        steps.iter().enumerate().map(|(i, label)| {
            let active = i == current;
            let past = i < current;
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(active || past, |el| el.bg(t.primary).text_color(t.primary_text))
                        .when(!(active || past), |el| el.border_1().border_color(t.border_strong).text_color(t.text_muted))
                        .child(if past {
                            svg().path("icons/tick.svg").size(px(11.)).text_color(t.primary_text).into_any_element()
                        } else {
                            div().child(format!("{}", i + 1)).into_any_element()
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active { t.text } else { t.text_muted })
                        .child(*label),
                )
                .when(i + 1 < steps.len(), |el| el.child(div().w(px(22.)).h(px(1.)).mx(px(4.)).bg(t.border_strong)))
        }),
    )
}

fn message(t: Theme, icon: &'static str, title: &'static str, body: String) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(12.))
        .child(svg().path(icon).size(px(40.)).text_color(t.text))
        .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().text_size(px(14.)).line_height(px(21.)).text_color(t.text_secondary).child(body))
}

// ---- the actual work -------------------------------------------------------

fn simulate(report: &dyn Fn(f32, &str)) -> Result<(), String> {
    let steps = ["Closing Hush", "Copying Hush", "Creating shortcuts", "Registering with Windows", "Finishing up"];
    let start = Instant::now();
    loop {
        let p = (start.elapsed().as_secs_f32() / 3.2).min(1.);
        let i = ((p * steps.len() as f32) as usize).min(steps.len() - 1);
        report(p, &format!("{}\u{2026}", steps[i]));
        if p >= 1. {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn launch_installed(dir: &Path) {
    let _ = std::process::Command::new(dir.join(APP_EXE)).current_dir(dir).spawn();
}

#[cfg(windows)]
fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}

/// Ask other running Hush copies to go away (never this process).
#[cfg(windows)]
fn stop_running_hush() {
    let me = std::process::id();
    let _ = hidden(std::process::Command::new("taskkill").args([
        "/F",
        "/FI",
        &format!("IMAGENAME eq {APP_EXE}"),
        "/FI",
        &format!("PID ne {me}"),
    ]))
    .output();
}

#[cfg(windows)]
fn install(opts: &Options, update: bool, report: &dyn Fn(f32, &str)) -> Result<(), String> {
    use std::io::{Read, Write};
    let src = std::env::current_exe().map_err(|e| format!("Can't find the installer file: {e}"))?;
    std::fs::create_dir_all(&opts.dir).map_err(|e| format!("Can't create {}: {e}", opts.dir.display()))?;
    let dest = opts.dir.join(APP_EXE);
    if src == dest {
        return Err("Hush is already installed here.".into());
    }

    report(0.02, "Closing Hush\u{2026}");
    // The update wizard quits Hush right after starting us; give it a moment.
    let deadline = Instant::now() + Duration::from_secs(if update { 6 } else { 1 });
    let tmp = opts.dir.join("hush-voice.exe.new");
    loop {
        let free = !dest.exists() || std::fs::OpenOptions::new().write(true).open(&dest).is_ok();
        if free {
            break;
        }
        if Instant::now() > deadline {
            stop_running_hush();
            std::thread::sleep(Duration::from_millis(600));
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    report(0.08, "Copying Hush\u{2026}");
    let total = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(1).max(1);
    {
        let mut input = std::fs::File::open(&src).map_err(|e| format!("Can't read the installer: {e}"))?;
        let mut out = std::fs::File::create(&tmp).map_err(|e| format!("Can't write to {}: {e}", opts.dir.display()))?;
        let mut buf = vec![0u8; 512 * 1024];
        let mut done = 0u64;
        loop {
            let n = input.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| format!("Copy failed: {e}"))?;
            done += n as u64;
            report(0.08 + 0.72 * done as f32 / total as f32, "Copying Hush\u{2026}");
        }
    }
    let mut replaced = false;
    for _ in 0..25 {
        let _ = std::fs::remove_file(&dest);
        if std::fs::rename(&tmp, &dest).is_ok() {
            replaced = true;
            break;
        }
        stop_running_hush();
        std::thread::sleep(Duration::from_millis(200));
    }
    if !replaced {
        let _ = std::fs::remove_file(&tmp);
        return Err("Hush is still running and couldn't be replaced. Quit it from the tray and try again.".into());
    }
    // Inno Setup's uninstaller from older versions is replaced by ours.
    for old in ["unins000.exe", "unins000.dat"] {
        let _ = std::fs::remove_file(opts.dir.join(old));
    }

    let dest_s = dest.display().to_string();
    if !update {
        report(0.84, "Creating shortcuts\u{2026}");
        let mut links = vec![start_menu_link()];
        if opts.desktop {
            links.push(desktop_link());
        }
        for link in links.into_iter().flatten() {
            create_shortcut(&link, &dest, &opts.dir);
        }
        reg::set_run(opts.autostart.then(|| crate::launch::autostart_command(&dest_s)).as_deref());
    } else if reg::run_enabled() {
        reg::set_run(Some(&crate::launch::autostart_command(&dest_s)));
    }

    report(0.94, "Registering with Windows\u{2026}");
    let size_kb = (total / 1024) as u32;
    reg::write_uninstall(&opts.dir, &dest_s, size_kb);
    report(1.0, "Done");
    Ok(())
}

#[cfg(windows)]
fn uninstall(remove_data: bool, report: &dyn Fn(f32, &str)) -> Result<(), String> {
    report(0.1, "Closing Hush\u{2026}");
    stop_running_hush();
    std::thread::sleep(Duration::from_millis(400));
    report(0.35, "Removing shortcuts\u{2026}");
    for link in [start_menu_link(), desktop_link()].into_iter().flatten() {
        let _ = std::fs::remove_file(link);
    }
    report(0.55, "Cleaning up Windows entries\u{2026}");
    reg::set_run(None);
    let dir = reg::install_location()
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
        .unwrap_or_else(default_dir);
    reg::delete_uninstall();
    if remove_data {
        report(0.75, "Deleting settings and models\u{2026}");
        if let Some(data) = crate::theme::app_dir() {
            let _ = std::fs::remove_dir_all(data);
        }
    }
    report(0.9, "Removing files\u{2026}");
    // We may be running from that folder: delete it once this process exits.
    if dir.join(APP_EXE).exists() && dir.file_name().is_some_and(|n| n == "Hush") {
        let cmd = format!("ping 127.0.0.1 -n 3 > nul & rmdir /s /q \"{}\"", dir.display());
        let _ = hidden(std::process::Command::new("cmd").args(["/c", &cmd])).spawn();
    }
    report(1.0, "Done");
    Ok(())
}

#[cfg(not(windows))]
fn install(_: &Options, _: bool, _: &dyn Fn(f32, &str)) -> Result<(), String> {
    Err("The Hush installer is Windows-only; use the Linux packages.".into())
}

#[cfg(not(windows))]
fn uninstall(_: bool, _: &dyn Fn(f32, &str)) -> Result<(), String> {
    Err("The Hush uninstaller is Windows-only.".into())
}

#[cfg(windows)]
fn start_menu_link() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Hush.lnk"))
}

#[cfg(windows)]
fn desktop_link() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(profile).join("Desktop\\Hush.lnk"))
}

/// .lnk via the WScript.Shell COM object (hidden PowerShell, no console flash).
#[cfg(windows)]
fn create_shortcut(link: &Path, target: &Path, dir: &Path) {
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.IconLocation='{},0';$s.Description='Hush voice dictation';$s.Save()",
        q(link),
        q(target),
        q(dir),
        q(target)
    );
    let _ = hidden(std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]))
        .output();
}

#[cfg(windows)]
mod reg {
    use std::path::{Path, PathBuf};

    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW,
        RegSetKeyValueW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

    fn set_sz(key: &HSTRING, name: &str, value: &str) {
        let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                &HSTRING::from(name),
                REG_SZ.0,
                Some(v.as_ptr() as *const _),
                (v.len() * 2) as u32,
            );
        }
    }

    fn set_dword(key: &HSTRING, name: &str, value: u32) {
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                &HSTRING::from(name),
                REG_DWORD.0,
                Some(&value as *const u32 as *const _),
                4,
            );
        }
    }

    fn get_sz(key: PCWSTR, name: PCWSTR) -> Option<String> {
        unsafe {
            let mut bytes = 0u32;
            RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, None, Some(&mut bytes)).ok().ok()?;
            let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
            let mut size = (buf.len() * 2) as u32;
            RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
                .ok()
                .ok()?;
            Some(String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string())
        }
    }

    pub(super) fn run_enabled() -> bool {
        get_sz(RUN_KEY, w!("Hush")).is_some()
    }

    pub(super) fn set_run(command: Option<&str>) {
        match command {
            Some(c) => set_sz(&HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), "Hush", c),
            None => unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Hush"));
            },
        }
    }

    pub(super) fn write_uninstall(dir: &Path, exe: &str, size_kb: u32) {
        let key = HSTRING::from(super::UNINSTALL_KEY);
        set_sz(&key, "DisplayName", "Hush");
        set_sz(&key, "DisplayVersion", crate::update::VERSION);
        set_sz(&key, "Publisher", "ijon007");
        set_sz(&key, "DisplayIcon", exe);
        set_sz(&key, "InstallLocation", &dir.display().to_string());
        set_sz(&key, "UninstallString", &format!("\"{exe}\" {}", super::UNINSTALL_FLAG));
        set_sz(&key, "QuietUninstallString", &format!("\"{exe}\" {}", super::UNINSTALL_FLAG));
        set_sz(&key, "URLInfoAbout", "https://github.com/ijon007/hush-voice");
        set_sz(&key, "URLUpdateInfo", "https://github.com/ijon007/hush-voice/releases");
        set_dword(&key, "EstimatedSize", size_kb);
        set_dword(&key, "NoModify", 1);
        set_dword(&key, "NoRepair", 1);
    }

    pub(super) fn install_location() -> Option<PathBuf> {
        let key = HSTRING::from(super::UNINSTALL_KEY);
        get_sz(PCWSTR(key.as_ptr()), w!("InstallLocation")).filter(|s| !s.is_empty()).map(PathBuf::from)
    }

    pub(super) fn delete_uninstall() {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(super::UNINSTALL_KEY));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, mode_from};

    fn args(a: &[&str]) -> Vec<String> {
        std::iter::once("x.exe").chain(a.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn setup_named_exe_installs() {
        assert_eq!(mode_from(&args(&[]), "Hush-Setup-0.2.0.exe"), Some(Mode::Install));
        assert_eq!(mode_from(&args(&[]), "hush-setup-0.2.0 (1).exe"), Some(Mode::Install));
        assert_eq!(mode_from(&args(&["--update"]), "Hush-Setup-0.2.0.exe"), Some(Mode::Update));
        assert_eq!(mode_from(&args(&["--silent"]), "Hush-Setup-0.2.0.exe"), Some(Mode::Silent));
    }

    #[test]
    fn normal_launches_are_not_setup() {
        assert_eq!(mode_from(&args(&[]), "hush-voice.exe"), None);
        assert_eq!(mode_from(&args(&["--autostart"]), "hush-voice.exe"), None);
        // --silent alone on the app does nothing special.
        assert_eq!(mode_from(&args(&["--silent"]), "hush-voice.exe"), None);
    }

    #[test]
    fn explicit_flags() {
        assert_eq!(mode_from(&args(&["--preview-installer"]), "hush-voice.exe"), Some(Mode::Preview));
        assert_eq!(mode_from(&args(&["--preview"]), "hush-voice.exe"), Some(Mode::Preview));
        assert_eq!(mode_from(&args(&["--uninstall"]), "hush-voice.exe"), Some(Mode::Uninstall));
        assert_eq!(mode_from(&args(&["--install"]), "hush-voice.exe"), Some(Mode::Install));
    }
}
