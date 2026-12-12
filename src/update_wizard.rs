//! Update wizard: a small Hush-styled window for "Check for updates", the
//! launch-time check, and installing. `--preview-update` opens it standalone
//! with mock data and a state switcher (nothing is downloaded or installed).

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, FontWeight, SharedString, Timer, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowOptions, div, prelude::*, px, size, svg,
};

use crate::theme::{RADIUS_PX, Theme, theme};
use crate::ui_kit::{chip, fmt_bytes, primary_button, progress_bar, secondary_button, wizard_panel, wizard_titlebar};
use crate::update::{Release, Status, VERSION};

const W: f32 = 520.;
const H: f32 = 560.;

#[derive(Clone, PartialEq)]
pub(crate) enum Stage {
    Checking,
    Available,
    Downloading { progress: f32, done: u64, total: u64 },
    Installing,
    UpToDate,
    Failed(String),
}

impl Stage {
    fn key(&self) -> &'static str {
        match self {
            Stage::Checking => "checking",
            Stage::Available => "available",
            Stage::Downloading { .. } => "downloading",
            Stage::Installing => "installing",
            Stage::UpToDate => "uptodate",
            Stage::Failed(_) => "failed",
        }
    }
}

pub(crate) struct UpdateWizard {
    /// Preview mode: mock release + local stage, nothing touches the network.
    preview: Option<(Release, Stage)>,
    sim_started: Option<Instant>,
}

struct WizardState(Option<WindowHandle<UpdateWizard>>);
impl gpui::Global for WizardState {}

/// Open (or focus) the wizard inside the running app. `check`: start a fresh
/// check (manual "Check for updates"); otherwise show what is already known.
pub(crate) fn open(cx: &mut App, check: bool) {
    if check && crate::update::updates(cx).available.is_none() && !crate::update::updates(cx).downloading {
        crate::update::check(cx);
    }
    if let Some(h) = cx.try_global::<WizardState>().and_then(|s| s.0)
        && h.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let handle = open_window(cx, None, 0., true);
    cx.set_global(WizardState(handle));
}

/// Launch-time check found a newer release: show the wizard once per version
/// (unless the user said "Later" to that version before).
pub(crate) fn offer(cx: &mut App, version: &str) {
    if dismissed_version().as_deref() == Some(version) {
        return;
    }
    if cx.try_global::<WizardState>().and_then(|s| s.0).is_some() {
        return;
    }
    let handle = open_window(cx, None, 0., false);
    cx.set_global(WizardState(handle));
}

/// Standalone preview window (`--preview-update`).
pub(crate) fn open_preview(cx: &mut App, dx: f32) {
    let mock = Release {
        version: "0.2.0".into(),
        url: "https://github.com/ijon007/hush-voice/releases".into(),
        installer: None,
        notes: "## What's Changed\n* feat: run speech models on transcribe.cpp with a 5-model catalog by @ijon007 in https://github.com/ijon007/hush-voice/pull/4\n* feat: custom tray menu, update and install wizards by @ijon007 in https://github.com/ijon007/hush-voice/pull/5\n* fix: overlay stays on the active monitor\n\n**Full Changelog**: https://github.com/ijon007/hush-voice/compare/v0.1.9...v0.2.0".into(),
        size: Some(31 * 1024 * 1024),
    };
    open_window(cx, Some((mock, Stage::Available)), dx, true);
}

fn open_window(
    cx: &mut App,
    preview: Option<(Release, Stage)>,
    dx: f32,
    focus: bool,
) -> Option<WindowHandle<UpdateWizard>> {
    let bounds = crate::ui_kit::centered_bounds(cx, W, H, dx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Hush Update".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            focus,
            is_resizable: false,
            is_minimizable: true,
            window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
            window_min_size: Some(size(px(W), px(H))),
            ..Default::default()
        },
        |window, cx| {
            crate::app_icon::apply(window);
            cx.new(|_| UpdateWizard { preview, sim_started: None })
        },
    )
    .ok()
}

fn dismissed_path() -> Option<std::path::PathBuf> {
    Some(crate::theme::app_dir()?.join("update-dismissed"))
}

fn dismissed_version() -> Option<String> {
    std::fs::read_to_string(dismissed_path()?).ok().map(|s| s.trim().to_string())
}

fn remember_dismissed(version: &str) {
    if let Some(p) = dismissed_path() {
        let _ = std::fs::write(p, version);
    }
}

/// GitHub's generated notes, cleaned up for display: headings, bullets
/// without "by @user in <url>", links reduced to their text, no changelog line.
pub(crate) fn note_lines(md: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    for raw in md.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("**Full Changelog**") || line.starts_with("<!--") {
            continue;
        }
        if let Some(h) = line.strip_prefix('#') {
            out.push((true, h.trim_start_matches('#').trim().to_string()));
            continue;
        }
        let body = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")).unwrap_or(line);
        let body = match body.find(" by @") {
            Some(i) => &body[..i],
            None => body,
        };
        let mut text = String::new();
        let mut rest = body;
        while let Some(start) = rest.find('[') {
            let Some(mid) = rest[start..].find("](") else { break };
            let Some(end) = rest[start + mid..].find(')') else { break };
            text.push_str(&rest[..start]);
            text.push_str(&rest[start + 1..start + mid]);
            rest = &rest[start + mid + end + 1..];
        }
        text.push_str(rest);
        let text = text.replace("**", "").replace('`', "");
        if !text.trim().is_empty() {
            out.push((false, text.trim().to_string()));
        }
    }
    out
}

impl UpdateWizard {
    fn stage(&self, cx: &App) -> (Stage, Option<Release>) {
        if let Some((r, s)) = &self.preview {
            return (s.clone(), Some(r.clone()));
        }
        let u = crate::update::updates(cx);
        let stage = if u.installing {
            Stage::Installing
        } else if u.downloading {
            let (done, total) = u.bytes();
            Stage::Downloading { progress: u.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000., done, total }
        } else if let Some(e) = &u.error {
            Stage::Failed(e.clone())
        } else if u.available.is_some() {
            Stage::Available
        } else {
            match u.status {
                Status::Checking | Status::Idle => Stage::Checking,
                Status::UpToDate => Stage::UpToDate,
                Status::Failed => Stage::Failed("Couldn't reach GitHub. Check your connection and try again.".into()),
            }
        };
        (stage, u.available.clone())
    }

    fn set_preview(&mut self, stage: Stage, cx: &mut Context<Self>) {
        if let Some((_, s)) = self.preview.as_mut() {
            *s = stage;
            self.sim_started = None;
            cx.notify();
        }
    }

    /// Preview: fake a download over ~4s, then "Installing", then stop.
    fn simulate_download(&mut self, cx: &mut Context<Self>) {
        let started = Instant::now();
        self.sim_started = Some(started);
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(50)).await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.sim_started != Some(started) {
                            return false;
                        }
                        let total = this.preview.as_ref().and_then(|(r, _)| r.size).unwrap_or(30 << 20);
                        let p = (started.elapsed().as_secs_f32() / 4.).min(1.);
                        let eased = 1. - (1. - p).powi(2);
                        if let Some((_, s)) = this.preview.as_mut() {
                            *s = if p >= 1. {
                                Stage::Installing
                            } else {
                                Stage::Downloading { progress: eased, done: (total as f32 * eased) as u64, total }
                            };
                        }
                        cx.notify();
                        p < 1.
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_primary(&mut self, stage: &Stage, window: &mut Window, cx: &mut Context<Self>) {
        let preview = self.preview.is_some();
        match stage {
            Stage::Available if preview => self.simulate_download(cx),
            Stage::Available => crate::update::install(cx),
            Stage::Failed(_) if preview => self.set_preview(Stage::Checking, cx),
            Stage::Failed(_) => {
                let has_update = crate::update::updates(cx).available.is_some();
                cx.global_mut::<crate::update::Updates>().error = None;
                if has_update { crate::update::install(cx) } else { crate::update::check(cx) }
            }
            Stage::UpToDate => window.remove_window(),
            _ => {}
        }
    }

    fn on_later(&mut self, release: Option<&Release>, window: &mut Window) {
        if self.preview.is_none()
            && let Some(r) = release
        {
            remember_dismissed(&r.version);
        }
        window.remove_window();
    }
}

impl Render for UpdateWizard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let (stage, release) = self.stage(cx);
        // Live download: keep repainting while bytes arrive.
        if self.preview.is_none() && matches!(stage, Stage::Downloading { .. } | Stage::Checking) {
            window.request_animation_frame();
        }
        let new_version = release.as_ref().map(|r| r.version.clone());
        let preview = self.preview.is_some();

        let header = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .px(px(24.))
            .pt(px(22.))
            .pb(px(18.))
            .child(crate::ui_kit::logo_tile(t, 48.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(match &stage {
                                Stage::Checking => "Checking for updates\u{2026}",
                                Stage::Available => "A new version of Hush is ready",
                                Stage::Downloading { .. } => "Downloading update\u{2026}",
                                Stage::Installing => "Installing update\u{2026}",
                                Stage::UpToDate => "You're up to date",
                                Stage::Failed(_) => "Update didn't finish",
                            }),
                    )
                    .child(version_badge(t, &stage, new_version.as_deref())),
            );

        let body: AnyElement = match &stage {
            Stage::Checking => centered_note(t, None, "Asking GitHub for the latest release.").into_any_element(),
            Stage::Available => notes_card(t, release.as_ref()).into_any_element(),
            Stage::Downloading { progress, done, total } => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .px(px(24.))
                .pt(px(8.))
                .child(progress_bar(t, *progress))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(format!("{:.0}%", progress * 100.))
                        .child(if *total > 0 {
                            format!("{} of {}", fmt_bytes(*done), fmt_bytes(*total))
                        } else {
                            fmt_bytes(*done)
                        }),
                )
                .child(div().pt(px(12.)).child(notes_card(t, release.as_ref())))
                .into_any_element(),
            Stage::Installing => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .px(px(24.))
                .pt(px(8.))
                .child(progress_bar(t, 1.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(t.text_secondary)
                        .child("Hush will close, install the update and reopen on its own."),
                )
                .into_any_element(),
            Stage::UpToDate => centered_note(
                t,
                Some("icons/check.svg"),
                format!("Hush {VERSION} is the newest version."),
            )
            .into_any_element(),
            Stage::Failed(msg) => centered_note(t, Some("icons/alert.svg"), msg.clone()).into_any_element(),
        };

        let rel_for_later = release.clone();
        let stage_for_primary = stage.clone();
        let (primary, secondary): (Option<&'static str>, Option<&'static str>) = match &stage {
            Stage::Checking => (None, Some("Cancel")),
            Stage::Available => (Some("Update now"), Some("Later")),
            Stage::Downloading { .. } => (Some("Downloading\u{2026}"), None),
            Stage::Installing => (Some("Restarting\u{2026}"), None),
            Stage::UpToDate => (Some("Done"), None),
            Stage::Failed(_) => (Some("Try again"), Some("Close")),
        };
        let busy = matches!(stage, Stage::Downloading { .. } | Stage::Installing);
        let release_url = release.as_ref().map(|r| r.url.clone());
        let footer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(20.))
            .py(px(16.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div().flex_1().children(
                    (matches!(stage, Stage::Available | Stage::Failed(_)) && release_url.is_some()).then(|| {
                        let url = release_url.clone().unwrap_or_default();
                        div()
                            .id("release-page")
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .hover(move |s| s.text_color(t.text))
                            .cursor_pointer()
                            .child("View on GitHub")
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    }),
                ),
            )
            .children(secondary.map(|label| {
                secondary_button(t, "wiz-secondary", label, true)
                    .on_click(cx.listener(move |this, _, window, _| this.on_later(rel_for_later.as_ref(), window)))
            }))
            .children(primary.map(|label| {
                primary_button(t, "wiz-primary", label, !busy).on_click(cx.listener(move |this, _, window, cx| {
                    this.on_primary(&stage_for_primary, window, cx)
                }))
            }));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .font_family("Instrument Sans")
            .child(wizard_titlebar(t, "Hush Update", preview.then_some("Preview"), |window, _| {
                window.remove_window()
            }))
            .child(
                wizard_panel(t, 
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(div().flex_1().min_h(px(0.)).child(body))
                        .children(preview.then(|| self.preview_switcher(t, &stage, cx)))
                        .child(footer),
                ),
            )
    }
}

impl UpdateWizard {
    fn preview_switcher(&self, t: Theme, current: &Stage, cx: &mut Context<Self>) -> impl IntoElement {
        let total = 31u64 << 20;
        let states: [(&'static str, Stage); 6] = [
            ("Checking", Stage::Checking),
            ("Available", Stage::Available),
            ("Downloading", Stage::Downloading { progress: 0.42, done: total * 42 / 100, total }),
            ("Installing", Stage::Installing),
            ("Up to date", Stage::UpToDate),
            ("Error", Stage::Failed("The download was interrupted. Check your connection and try again.".into())),
        ];
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .mx(px(20.))
            .mb(px(12.))
            .p(px(4.))
            .rounded(px(10.))
            .bg(t.track)
            .border_1()
            .border_color(t.border)
            .child(div().px(px(6.)).text_size(px(11.)).text_color(t.text_muted).child("Preview state"))
            .children(states.into_iter().map(|(label, stage)| {
                let selected = stage.key() == current.key();
                div()
                    .id(label)
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if selected { t.text } else { t.text_secondary })
                    .when(selected, |el| el.bg(t.surface_selected).border_1().border_color(t.border_strong))
                    .when(!selected, |el| el.hover(move |s| s.bg(t.surface_hover)))
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_preview(stage.clone(), cx)))
            }))
    }
}

fn version_badge(t: Theme, stage: &Stage, new: Option<&str>) -> impl IntoElement {
    let row = div().flex().items_center().gap(px(6.)).child(chip(t, format!("v{VERSION}"), false));
    match (stage, new) {
        (Stage::UpToDate | Stage::Checking, _) | (_, None) => row,
        (_, Some(v)) => row
            .child(div().text_size(px(12.)).text_color(t.text_muted).child("\u{2192}"))
            .child(chip(t, format!("v{v}"), true)),
    }
}

fn centered_note(t: Theme, icon: Option<&'static str>, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .px(px(40.))
        .children(icon.map(|i| svg().path(i).size(px(36.)).text_color(t.text)))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(t.text_secondary)
                .text_center()
                .child(text.into()),
        )
}

fn notes_card(t: Theme, release: Option<&Release>) -> impl IntoElement {
    let lines = release.map(|r| note_lines(&r.notes)).unwrap_or_default();
    let lines = if lines.is_empty() { vec![(false, "Bug fixes and improvements.".to_string())] } else { lines };
    div().px(px(20.)).size_full().pb(px(12.)).child(
        div()
            .id("release-notes")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(16.))
            .rounded(px(RADIUS_PX))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .overflow_y_scroll()
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child("What's new"),
            )
            .children(lines.into_iter().map(|(heading, text)| {
                if heading {
                    div()
                        .pt(px(4.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(text)
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .gap(px(8.))
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(t.text_secondary)
                        .child(div().flex_none().pt(px(7.)).child(div().size(px(4.)).rounded_full().bg(t.text_muted)))
                        .child(div().flex_1().min_w(px(0.)).child(text))
                        .into_any_element()
                }
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::note_lines;

    #[test]
    fn cleans_generated_release_notes() {
        let md = "## What's Changed\r\n* feat: thing by @ijon007 in https://github.com/x/y/pull/3\r\n- [Docs](https://x) and **bold**\r\n\r\n**Full Changelog**: https://github.com/x/y/compare/a...b";
        assert_eq!(
            note_lines(md),
            vec![
                (true, "What's Changed".to_string()),
                (false, "feat: thing".to_string()),
                (false, "Docs and bold".to_string()),
            ]
        );
    }
}
