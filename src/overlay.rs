pub(crate) mod audio;

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, BoxShadow, Context, Corners, Global, Pixels, Timer, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, canvas, div,
    fill, hsla, point, prelude::*, px, rgb, size, svg,
};

use crate::prefs::{OverlayPosition, prefs};
use crate::{engine, history, paste, pipeline};
use crate::sounds::{Cue, play};
use crate::theme::Theme;

use audio::MicMeter;

/// ponytail: true = pill stays up for screenshots (skips hide on key-up)
pub(crate) const PERSIST_OVERLAY: bool = false;

/// Window includes padding so the pill’s soft shadow isn’t clipped by the region.
const OVERLAY_WIDTH: f32 = 224.;
const OVERLAY_HEIGHT: f32 = 48.;
/// Pill height (whole px; ~22% shorter than the old 36px).
const PILL_H: f32 = 28.;
const OVERLAY_BOTTOM_MARGIN: f32 = 48.;
const OVERLAY_TOP_MARGIN: f32 = 24.;

pub(crate) struct OverlayState {
    pub handle: Option<WindowHandle<RecordingPill>>,
    /// Locked via the toggle shortcut: releasing the hold shortcut won't dismiss it.
    pub locked: bool,
    /// Foreground window when recording started (paste target, 0 = unknown).
    pub target: isize,
    /// Whisper runs in flight, each with the pill window it shows in. An id that
    /// is no longer here was canceled: its result must never be typed or saved.
    jobs: Tracker<WindowHandle<RecordingPill>>,
    /// Pill windows currently showing an alert card (canceled / error) until
    /// its hold timer ends. A new recording dismisses them early.
    cards: Tracker<WindowHandle<RecordingPill>>,
}

impl OverlayState {
    pub(crate) fn idle() -> Self {
        Self { handle: None, locked: false, target: 0, jobs: Tracker::new(), cards: Tracker::new() }
    }
}

impl Global for OverlayState {}

/// Live items keyed by a unique, never reused id.
struct Tracker<T> {
    next: u64,
    live: Vec<(u64, T)>,
}

impl<T> Tracker<T> {
    const fn new() -> Self {
        Self { next: 0, live: Vec::new() }
    }

    fn start(&mut self, item: T) -> u64 {
        self.next += 1;
        self.live.push((self.next, item));
        self.next
    }

    /// The item, but only the first time and never after it was drained.
    fn finish(&mut self, id: u64) -> Option<T> {
        let i = self.live.iter().position(|(live, _)| *live == id)?;
        Some(self.live.remove(i).1)
    }

    fn drain(&mut self) -> Vec<T> {
        self.live.drain(..).map(|(_, item)| item).collect()
    }

    fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
}

pub(crate) struct RecordingPill {
    shaped: bool,
    /// Linux without a compositor: last capsule we clipped the window to.
    shape: Option<(i32, i32, i32, i32)>,
    /// Shows the lock glyph (toggle-shortcut mode).
    locked: bool,
    /// Live mic level; `None` if no mic / permission denied (flat bars).
    meter: Option<MicMeter>,
    /// Per-bar smoothed heights 0..1 (fast attack, slow release).
    bars: [f32; BAR_COUNT],
    /// Per-bar random weights, re-rolled every ~90ms for natural motion.
    weights: [f32; BAR_COUNT],
    rng: u32,
    last_frame: Instant,
    last_roll: Instant,
    level_meter: LevelMeter,
    /// Entrance start; drives the fade + rise in.
    opened_at: Instant,
    /// Set when hiding; drives the quick fade + drop out.
    closing_at: Option<Instant>,
    /// Recording stopped, whisper is running: bars shimmer.
    transcribing: Option<Instant>,
    /// No model on disk: the pill shows a hint instead of bars.
    no_model: bool,
    /// Expanded alert card (canceled / error) and when it started opening.
    alert: Option<(Alert, Instant)>,
    /// Pill width when the alert started, so the card grows out of it.
    alert_from_w: Option<f32>,
    #[cfg(debug_assertions)]
    last_log: Instant,
}

const BAR_COUNT: usize = 7;
const BAR_W: f32 = 2.;
const BAR_GAP: f32 = 3.;
const BAR_MIN: f32 = 2.;
const BAR_MAX: f32 = 20.;

/// Speech level from mic dBFS, relative to an adaptive ambient floor.
///
/// - Floor drops fast (~0.3s) toward quieter levels and rises slowly (~6s),
///   only while the gate is closed, so speech never drags it up.
/// - Gate opens at floor + 9 dB, closes below floor + 5 dB (hysteresis).
/// - Open: floor + 6 dB .. floor + 30 dB maps to 0..1 with a soft curve,
///   so normal talking lands around 70-100%.
pub(crate) struct LevelMeter {
    pub floor_db: f32,
    pub open: bool,
    /// Seconds of audio seen; the first ~150ms just seed the floor.
    warmup: f32,
}

const GATE_OPEN_DB: f32 = 9.;
const GATE_CLOSE_DB: f32 = 5.;
const RANGE_START_DB: f32 = 6.;
const RANGE_SPAN_DB: f32 = 24.;

impl LevelMeter {
    pub(crate) fn new() -> Self {
        Self { floor_db: 0., open: false, warmup: 0. }
    }

    /// Returns the 0..1 level for this frame (exactly 0 while gated).
    pub(crate) fn update(&mut self, db: f32, dt: f32) -> f32 {
        // Seed the floor from the room (gate stays closed): skip the first 200ms
        // (device start-up buffers read near-silent), then take the quietest of
        // the next 150ms.
        if self.warmup < 0.35 {
            if self.warmup >= 0.2 {
                self.floor_db = if self.floor_db == 0. { db } else { self.floor_db.min(db) };
            }
            self.warmup += dt;
            return 0.;
        }
        let rel = db - self.floor_db;
        if self.open {
            // Steady noise (fan, hum) must not hold the gate open forever:
            // creep toward it slowly; real speech is far too short to matter.
            self.floor_db += (db - self.floor_db) * (1. - (-dt / 3.0).exp());
        }
        self.open = if self.open { rel > GATE_CLOSE_DB } else { rel > GATE_OPEN_DB };
        if !self.open {
            let tau = if db < self.floor_db { 0.3 } else { 6.0 };
            self.floor_db += (db - self.floor_db) * (1. - (-dt / tau).exp());
            self.floor_db = self.floor_db.clamp(-90., -25.);
            return 0.;
        }
        ((rel - RANGE_START_DB) / RANGE_SPAN_DB).clamp(0., 1.).powf(0.7)
    }
}

impl RecordingPill {
    fn new(locked: bool, mic: Option<String>, no_model: bool) -> Self {
        let now = Instant::now();
        Self {
            shaped: false,
            shape: None,
            locked,
            meter: if no_model { None } else { MicMeter::start(mic.as_deref()) },
            bars: [0.; BAR_COUNT],
            weights: [1.; BAR_COUNT],
            rng: 0x9e37_79b9,
            last_frame: now,
            last_roll: now,
            level_meter: LevelMeter::new(),
            opened_at: now,
            closing_at: None,
            transcribing: None,
            no_model,
            alert: None,
            alert_from_w: None,
            #[cfg(debug_assertions)]
            last_log: now,
        }
    }

    fn rand(&mut self) -> f32 {
        // xorshift32: cheap per-bar jitter, no extra crate.
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Advance the bar heights by one frame.
    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        if (now - self.last_roll).as_millis() >= 90 {
            self.last_roll = now;
            for i in 0..BAR_COUNT {
                self.weights[i] = 0.45 + 0.55 * self.rand();
            }
        }
        let rms = self.meter.as_ref().map(|m| m.level()).unwrap_or(0.);
        let db = 20. * rms.max(1e-6).log10();
        let level = self.level_meter.update(db, dt);
        #[cfg(debug_assertions)]
        if (now - self.last_log).as_millis() >= 250 {
            self.last_log = now;
            eprintln!(
                "hush meter: db={db:.1} floor={:.1} gate={} level={level:.2}",
                self.level_meter.floor_db,
                if self.level_meter.open { "open" } else { "closed" },
            );
        }
        for i in 0..BAR_COUNT {
            // Middle bars reach a little higher.
            let center = 1. - (i as f32 - (BAR_COUNT as f32 - 1.) / 2.).abs() * 0.12;
            let target = (level * self.weights[i] * center).min(1.);
            let tau = if target > self.bars[i] { 0.05 } else { 0.18 };
            self.bars[i] += (target - self.bars[i]) * (1. - (-dt / tau).exp());
        }
    }
}

/// Entrance: 200ms, exit: 120ms.
const ENTER_MS: f32 = 200.;
const EXIT_MS: f32 = 120.;
/// Entrance rises this far (px); exit drops half of it.
const RISE: f32 = 6.;
const LOCK_SIZE: f32 = 9.;
const NO_MODEL_W: f32 = 200.;
const LOCK_GAP: f32 = 6.;
const PILL_PAD_X: f32 = 12.;

/// Alert card (canceled / error): the pill grows into it.
const CARD_W: f32 = 196.;
const CARD_H: f32 = 34.;
const CARD_RADIUS: f32 = 12.;
const CARD_EXPAND_MS: f32 = 280.;
const CARD_ICON: f32 = 14.;
const CARD_GAP: f32 = 7.;
/// How long a card stays readable before the pill fades out.
const CANCELED_HOLD_MS: u64 = 1400;
const ERROR_HOLD_MS: u64 = 2400;
const ERROR_RED: u32 = 0xf87171;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Alert {
    error: bool,
    text: &'static str,
}

impl Alert {
    const CANCELED: Alert = Alert { error: false, text: "Canceled Transcription" };
    const TRANSCRIPTION_ERROR: Alert = Alert { error: true, text: "Transcription Error" };
    const MIC_ERROR: Alert = Alert { error: true, text: "Microphone Unavailable" };

    fn hold_ms(self) -> u64 {
        if self.error { ERROR_HOLD_MS } else { CANCELED_HOLD_MS }
    }

    fn icon(self) -> &'static str {
        if self.error { "icons/alert.svg" } else { "icons/x-bold.svg" }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Expand progress 0..1 of an alert card `ms` after it started opening.
fn card_progress(ms: f32) -> f32 {
    ease_out(ms / CARD_EXPAND_MS)
}

/// cubic-bezier(0.23, 1, 0.32, 1): strong ease-out.
fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.23, 1., 0.32, 1., t.clamp(0., 1.))
}

fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let bez = |a: f32, b: f32, t: f32| {
        let u = 1. - t;
        3. * u * u * t * a + 3. * u * t * t * b + t * t * t
    };
    // Solve x(t) = x by bisection (monotonic for 0 <= x1, x2 <= 1).
    let (mut lo, mut hi) = (0f32, 1f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.;
        if bez(x1, x2, mid) < x { lo = mid } else { hi = mid }
    }
    bez(y1, y2, (lo + hi) / 2.)
}

/// Round a logical length to whole device pixels.
fn snap(v: f32, scale: f32) -> f32 {
    (v * scale).round() / scale
}

/// Bar geometry in device pixels, so every bar is identical and crisp at any
/// DPI (fractional scales otherwise blur 2px bars into uneven 2-3px smears).
#[derive(Clone, Copy)]
struct BarMetrics {
    w: f32,
    gap: f32,
    min: f32,
    max: f32,
}

impl BarMetrics {
    fn new(scale: f32) -> Self {
        let dev = |v: f32| (v * scale).round().max(1.);
        // Heights even in device px so the vertical center lands on a pixel edge.
        let even = |v: f32| ((v * scale / 2.).round() * 2.).max(2.);
        Self {
            w: dev(BAR_W).max(2.),
            gap: dev(BAR_GAP),
            min: even(BAR_MIN),
            max: even(BAR_MAX),
        }
    }

    /// Group width in logical px.
    fn width(&self, scale: f32) -> f32 {
        (self.w * BAR_COUNT as f32 + self.gap * (BAR_COUNT as f32 - 1.)) / scale
    }
}

/// Voice meter painted as device-pixel-snapped capsules.
fn meter_bars(bars: [f32; BAR_COUNT], color: gpui::Rgba, m: BarMetrics, scale: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let to_dev = |p: Pixels| (p / px(1.)) * scale;
            let x0 = to_dev(bounds.origin.x).round();
            let cy = (to_dev(bounds.origin.y) + to_dev(bounds.size.height) / 2.).round();
            for (i, v) in bars.iter().enumerate() {
                let h_dev = ((m.min + (m.max - m.min) * v) / 2.).round() * 2.;
                let x = x0 + i as f32 * (m.w + m.gap);
                let y = cy - h_dev / 2.;
                let r = Bounds {
                    origin: point(px(x / scale), px(y / scale)),
                    size: size(px(m.w / scale), px(h_dev / scale)),
                };
                window.paint_quad(
                    fill(r, color).corner_radii(Corners::all(px(m.w / scale / 2.))),
                );
            }
        },
    )
    .w(px(m.width(scale)))
    .h(px(m.max / scale))
    .flex_none()
}

impl Render for RecordingPill {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        // Redraw every frame only while a mic is live (window exists = visible).
        if self.meter.is_some() {
            self.tick();
        } else if let Some(t0) = self.transcribing {
            // Gentle wave travelling across the bars while whisper runs.
            let t = (now - t0).as_secs_f32();
            for (i, bar) in self.bars.iter_mut().enumerate() {
                let wave = 0.5 + 0.5 * (t * 6.5 - i as f32 * 0.9).sin();
                let target = 0.08 + 0.22 * wave * (t * 4.).min(1.);
                *bar += (target - *bar) * 0.25;
            }
        }
        // Entrance / exit progress (1 = fully shown).
        let enter = ease_out((now - self.opened_at).as_secs_f32() * 1000. / ENTER_MS);
        let (shown, dy) = match self.closing_at {
            Some(t0) => {
                let k = ease_out((now - t0).as_secs_f32() * 1000. / EXIT_MS);
                let base = enter;
                (base * (1. - k), RISE / 2. * k)
            }
            None => (enter, RISE * (1. - enter)),
        };
        let animating = enter < 1. || self.closing_at.is_some();
        let alert_ms = self.alert.map(|(_, at)| (now - at).as_secs_f32() * 1000.);
        let k = alert_ms.map(card_progress);
        let expanding = alert_ms.is_some_and(|ms| ms < CARD_EXPAND_MS + 40.);
        if self.meter.is_some() || self.transcribing.is_some() || animating || expanding {
            window.request_animation_frame();
        }

        // Always dark, regardless of the app theme.
        let t = Theme::DARK;
        let cream = rgb(0xfaf6f0);
        if !self.shaped {
            self.shaped = clip_overlay_to_capsule(window);
        }

        let scale = window.scale_factor();
        let m = BarMetrics::new(scale);
        let lock_w = if self.locked { snap(LOCK_SIZE, scale) + snap(LOCK_GAP, scale) } else { 0. };
        let rest_w = if self.no_model {
            snap(NO_MODEL_W, scale)
        } else {
            snap(PILL_PAD_X * 2. + m.width(scale) + lock_w, scale)
        };
        let rest_h = snap(PILL_H, scale);
        if k.is_some() && self.alert_from_w.is_none() {
            self.alert_from_w = Some(rest_w);
        }
        // Pill -> card: width and height grow, the capsule softens to a card.
        let (pill_w, pill_h, radius) = match k {
            Some(k) => {
                let from = self.alert_from_w.unwrap_or(rest_w);
                (
                    snap(lerp(from, CARD_W, k), scale),
                    snap(lerp(PILL_H, CARD_H, k), scale),
                    lerp(rest_h / 2., CARD_RADIUS, k),
                )
            }
            None => (rest_w, rest_h, rest_h / 2.),
        };
        let alert = self.alert.map(|(a, _)| a);
        let border: gpui::Hsla = match (alert, k) {
            (Some(a), Some(k)) if a.error => hsla(0.0, 0.72, 0.64, 0.14 + 0.36 * k),
            _ => t.border_strong.into(),
        };
        let (no_model, bars) = (self.no_model, self.bars);
        let left = snap((OVERLAY_WIDTH - pill_w) / 2., scale);
        let top = snap((OVERLAY_HEIGHT - pill_h) / 2. + dy, scale);

        // No compositor: transparency shows as a box, so clip the X window
        // itself to the capsule (resting position, device pixels).
        #[cfg(target_os = "linux")]
        if self.shaped {
            // Clip to the final card size while an alert is up.
            let (cw, ch) = if k.is_some() {
                (snap(CARD_W, scale), snap(CARD_H, scale))
            } else {
                (pill_w, pill_h)
            };
            let clip_left = snap((OVERLAY_WIDTH - cw) / 2., scale);
            let rest_top = snap((OVERLAY_HEIGHT - ch) / 2., scale);
            let key = (
                (clip_left * scale).round() as i32,
                (rest_top * scale).round() as i32,
                (cw * scale).round() as i32,
                (ch * scale).round() as i32,
            );
            if self.shape != Some(key) {
                let b = window.bounds();
                let (ww, wh) = (f32::from(b.size.width) as i32, f32::from(b.size.height) as i32);
                if crate::platform::linux::shape_overlay(ww, wh, key) {
                    self.shape = Some(key);
                }
            }
        }

        // Outer transparent canvas; inner material floats with a soft shadow.
        div().size_full().relative().child(
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(pill_w))
                .h(px(pill_h))
                .opacity(shown)
                .flex()
                .items_center()
                .px(px(snap(PILL_PAD_X, scale)))
                .gap(px(snap(LOCK_GAP, scale)))
                // Full capsule: radius = height / 2.
                .rounded(px(radius))
                .overflow_hidden()
                .bg(t.bg)
                .border_1()
                .border_color(border)
                .shadow(vec![BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.28 * shown),
                    offset: point(px(0.), px(4.)),
                    blur_radius: px(16.),
                    spread_radius: px(0.),
                }])
                .when(self.locked && k.is_none(), |el| {
                    el.child(
                        svg()
                            .path("icons/lock.svg")
                            .size(px(snap(LOCK_SIZE, scale)))
                            .flex_none()
                            .text_color(cream),
                    )
                })
                .when(self.no_model && k.is_none(), |el| {
                    el.justify_center().child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(cream)
                            .child("Download a model in Settings"),
                    )
                })
                .when(!self.no_model && k.is_none(), |el| el.child(meter_bars(self.bars, cream, m, scale)))
                // Alert card: the bars fade out while the icon + text fade in.
                .when_some(k.zip(alert), |el, (k, alert)| {
                    let bars_alpha = (1. - k * 3.).max(0.);
                    let text_alpha = ((k - 0.35) / 0.65).clamp(0., 1.);
                    let accent = if alert.error { rgb(ERROR_RED) } else { cream };
                    el.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(0.))
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(bars_alpha)
                            .when(!no_model && bars_alpha > 0., |l| l.child(meter_bars(bars, cream, m, scale))),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(0.))
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(snap(CARD_GAP, scale)))
                            .opacity(text_alpha)
                            .child(
                                svg()
                                    .path(alert.icon())
                                    .size(px(snap(CARD_ICON, scale)))
                                    .flex_none()
                                    .text_color(accent),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(cream)
                                    .whitespace_nowrap()
                                    .child(alert.text),
                            ),
                    )
                }),
        )
    }
}

#[cfg(target_os = "linux")]
static LINUX_TARGET: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

fn overlay_display(cx: &App) -> Option<std::rc::Rc<dyn gpui::PlatformDisplay>> {
    let displays = cx.displays();
    #[cfg(windows)]
    if let Some(i) = windows_active_monitor_index() {
        if let Some(d) = displays.get(i) {
            return Some(d.clone());
        }
    }
    // Linux: the monitor under the mouse pointer.
    #[cfg(target_os = "linux")]
    if let Some((x, y)) = crate::platform::linux::cursor_pos() {
        let p = point(px(x as f32), px(y as f32));
        if let Some(d) = displays.iter().find(|d| d.bounds().contains(&p)) {
            return Some(d.clone());
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = displays;
    cx.primary_display()
}

fn overlay_bounds_for(screen: Bounds<gpui::Pixels>, pos: OverlayPosition) -> Bounds<gpui::Pixels> {
    let pill = size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT));
    // Snap to a 4px grid: whole device pixels at 100/125/150/175/200%.
    let grid = |v: Pixels| px(((v / px(1.)) / 4.).round() * 4.);
    Bounds {
        origin: point(
            grid(screen.origin.x + (screen.size.width - pill.width) / 2.),
            grid(match pos {
                OverlayPosition::Bottom => {
                    screen.origin.y + screen.size.height - pill.height - px(OVERLAY_BOTTOM_MARGIN)
                }
                OverlayPosition::Top => screen.origin.y + px(OVERLAY_TOP_MARGIN),
            }),
        ),
        size: pill,
    }
}

/// Index in `EnumDisplayMonitors` order, same as GPUI's `DisplayId`.
#[cfg(windows)]
fn windows_active_monitor_index() -> Option<usize> {
    use windows::Win32::Foundation::{LPARAM, POINT};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

    unsafe {
        let fg = GetForegroundWindow();
        let mut monitor = if fg.is_invalid() {
            HMONITOR::default()
        } else {
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        };
        if monitor.is_invalid() {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt).ok()?;
            monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        }
        if monitor.is_invalid() {
            return None;
        }

        let mut monitors: Vec<HMONITOR> = Vec::new();
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitors),
            LPARAM(&mut monitors as *mut _ as isize),
        );
        monitors.iter().position(|h| *h == monitor)
    }
}

#[cfg(windows)]
unsafe extern "system" fn collect_monitors(
    hmonitor: windows::Win32::Graphics::Gdi::HMONITOR,
    _hdc: windows::Win32::Graphics::Gdi::HDC,
    _place: *mut windows::Win32::Foundation::RECT,
    data: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    let monitors = data.0 as *mut Vec<windows::Win32::Graphics::Gdi::HMONITOR>;
    unsafe { (*monitors).push(hmonitor) };
    windows::core::BOOL(1)
}

/// Hold-to-dictate: show the pill (no-op if already up).
pub(crate) fn show_overlay(cx: &mut App) {
    open_overlay(cx, false);
}

fn open_overlay(cx: &mut App, locked: bool) {
    if cx.global::<OverlayState>().handle.is_some() {
        return;
    }
    dismiss_cards(cx);
    // Remember where the text should go before any Hush window appears.
    cx.global_mut::<OverlayState>().target = paste::foreground();

    let display = overlay_display(cx);
    let bounds = display
        .as_ref()
        .map(|d| overlay_bounds_for(d.bounds(), prefs(cx).overlay_position))
        .unwrap_or_else(|| {
            Bounds::centered(None, size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)), cx)
        });
    #[cfg(target_os = "linux")]
    if let Ok(mut t) = LINUX_TARGET.lock() {
        // The WM may place the window elsewhere; remember where it belongs.
        *t = Some((f32::from(bounds.origin.x) as i32, f32::from(bounds.origin.y) as i32));
    }
    let mic = prefs(cx).mic.clone();
    let cues = prefs(cx).sound_cues;
    let model = engine::resolve(&prefs(cx).model, prefs(cx).custom_model.as_deref());
    let no_model = model.is_none();
    if let Some(path) = model {
        // Warm the model while the user talks.
        std::thread::spawn(move || engine::preload(&path));
    }
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: display.map(|d| d.id()),
                titlebar: None,
                // Linux: transparent so a compositor shows just the pill;
                // no WM frame (Windows keeps its own frame stripping below).
                window_background: if cfg!(target_os = "linux") {
                    WindowBackgroundAppearance::Transparent
                } else {
                    WindowBackgroundAppearance::Opaque
                },
                window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
                kind: WindowKind::PopUp,
                focus: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            |window, cx| {
                apply_overlay_dwm(window);
                cx.new(|_| RecordingPill::new(locked, mic, no_model))
            },
        )
        .ok();

    if cues && handle.is_some() && !no_model {
        play(Cue::Start);
    }
    if let Some(handle) = handle.clone() {
        // Wait until HWND has a real client size before SetWindowRgn.
        cx.spawn(async move |cx| {
            for _ in 0..12 {
                Timer::after(Duration::from_millis(16)).await;
                let done = handle
                    .update(cx, |pill, window, _| {
                        if !pill.shaped && clip_overlay_to_capsule(window) {
                            pill.shaped = true;
                        }
                        pill.shaped
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    crate::crashlog::debug(&format!("pill: shown (opened={}, model={})", handle.is_some(), !no_model));
    let state = cx.global_mut::<OverlayState>();
    state.handle = handle;
    state.locked = locked;
}

/// Hold released: hide unless locked.
pub(crate) fn hide_overlay(cx: &mut App) {
    if PERSIST_OVERLAY || cx.global::<OverlayState>().locked {
        return;
    }
    force_hide_overlay(cx);
}

/// Recording or transcribing right now: the only time Esc means "cancel".
pub(crate) fn cancellable(cx: &App) -> bool {
    let s = cx.global::<OverlayState>();
    s.handle.is_some() || !s.jobs.is_empty()
}

/// Esc: stop recording and/or abandon every transcription in flight. Nothing
/// from them is typed or saved. Returns false when there was nothing to cancel.
pub(crate) fn cancel_active(cx: &mut App) -> bool {
    let (recording, jobs) = {
        let s = cx.global_mut::<OverlayState>();
        s.locked = false;
        (s.handle.take(), s.jobs.drain())
    };
    let windows: Vec<_> = recording.into_iter().chain(jobs).collect();
    if windows.is_empty() {
        return false;
    }
    // Same cue as ending a recording, if sound cues are on.
    if prefs(cx).sound_cues {
        play(Cue::Stop);
    }
    crate::crashlog::debug(&format!("pill: canceled ({} window(s))", windows.len()));
    for handle in windows {
        show_alert(cx, handle, Alert::CANCELED);
    }
    true
}

/// Turn a pill window into an expanded alert card, hold it, then fade it out.
fn show_alert(cx: &mut App, handle: WindowHandle<RecordingPill>, alert: Alert) {
    let shown = handle
        .update(cx, |pill, _, cx| {
            // Dropping the meter stops the mic and discards the audio.
            pill.meter = None;
            pill.transcribing = None;
            pill.alert = Some((alert, Instant::now()));
            cx.notify();
        })
        .is_ok();
    if !shown {
        return;
    }
    let id = cx.global_mut::<OverlayState>().cards.start(handle.clone());
    cx.spawn(async move |cx| {
        Timer::after(Duration::from_millis(alert.hold_ms())).await;
        let _ = cx.update(|cx| {
            // Already dismissed by a new recording: nothing left to close.
            if let Some(handle) = cx.global_mut::<OverlayState>().cards.finish(id) {
                close_pill(cx, handle);
            }
        });
    })
    .detach();
}

/// A new recording takes over: any alert card still up is closed right away.
fn dismiss_cards(cx: &mut App) {
    for handle in cx.global_mut::<OverlayState>().cards.drain() {
        close_pill(cx, handle);
    }
}

pub(crate) fn overlay_visible_unlocked(cx: &App) -> bool {
    let s = cx.global::<OverlayState>();
    s.handle.is_some() && !s.locked
}

/// Toggle shortcut: lock on (opening or upgrading a held pill), or off.
pub(crate) fn toggle_lock(cx: &mut App) {
    let state = cx.global::<OverlayState>();
    match (state.handle.clone(), state.locked) {
        (Some(_), true) => force_hide_overlay(cx),
        (Some(handle), false) => {
            cx.global_mut::<OverlayState>().locked = true;
            let _ = handle.update(cx, |pill, _, cx| {
                pill.locked = true;
                cx.notify();
            });
        }
        (None, _) => open_overlay(cx, true),
    }
}

fn force_hide_overlay(cx: &mut App) {
    cx.global_mut::<OverlayState>().locked = false;
    let Some(handle) = cx.global_mut::<OverlayState>().handle.take() else { return };
    let target = cx.global::<OverlayState>().target;
    // Release the mic and grab what was said.
    let captured = handle
        .update(cx, |pill, _, _| pill.meter.take().map(|m| m.take_samples()))
        .ok()
        .flatten();
    let p = prefs(cx).clone();
    let model = engine::resolve(&p.model, p.custom_model.as_deref());
    // A model but no audio at all: the mic never opened (missing or blocked).
    let mic_failed = captured.is_none() && model.is_some();
    let (Some((samples, rate)), Some(model)) = (captured, model) else {
        crate::crashlog::debug(&format!("pill: closed (no audio or no model, mic_failed={mic_failed})"));
        if mic_failed {
            show_alert(cx, handle, Alert::MIC_ERROR);
        } else {
            close_pill(cx, handle);
        }
        return;
    };
    // A tap shorter than ~0.3 s has no speech; don't spin up Whisper for it.
    if cfg!(target_os = "linux") && (samples.len() as u64) * 10 < rate as u64 * 3 {
        crate::crashlog::debug(&format!("pill: closed (too short: {} samples)", samples.len()));
        close_pill(cx, handle);
        return;
    }
    crate::crashlog::debug(&format!("transcribe: start {} samples @ {rate} Hz", samples.len()));
    if p.sound_cues {
        play(Cue::Stop);
    }
    let _ = handle.update(cx, |pill, _, cx| {
        pill.transcribing = Some(Instant::now());
        cx.notify();
    });
    let job = cx.global_mut::<OverlayState>().jobs.start(handle.clone());
    let settings = pipeline::Settings {
        style: p.style,
        shortcuts: crate::main_window::load_shortcuts(),
        words: crate::main_window::load_words(),
        language: p.language.clone(),
    };
    let label = engine::model_info(&p.model)
        .map(|m| m.name.to_string())
        .unwrap_or_else(|| {
            model.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        });
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { pipeline::run(&model, &samples, rate, &settings) })
            .await;
        crate::crashlog::debug(match &result {
            Ok(Some(_)) => "transcribe: done",
            Ok(None) => "transcribe: empty",
            Err(_) => "transcribe: failed",
        });
        let _ = cx.update(|cx| {
            // Esc canceled this job while whisper was still running.
            if cx.global_mut::<OverlayState>().jobs.finish(job).is_none() {
                crate::crashlog::debug("transcribe: canceled, result dropped");
                return;
            }
            match &result {
                Err(_) => show_alert(cx, handle, Alert::TRANSCRIPTION_ERROR),
                _ => close_pill(cx, handle),
            }
            match result {
                Ok(Some(out)) => {
                    paste::deliver(cx, &out.text, p.paste, target);
                    history::add(cx, &out.text, out.seconds, &label);
                }
                Ok(None) => {}
                Err(err) => eprintln!("hush: transcription failed: {err}"),
            }
        });
    })
    .detach();
}

/// Fade the pill out, then close its window.
fn close_pill(cx: &mut App, handle: WindowHandle<RecordingPill>) {
    let _ = handle.update(cx, |pill, _, cx| {
        pill.meter = None;
        pill.closing_at = Some(Instant::now());
        cx.notify();
    });
    cx.spawn(async move |cx| {
        Timer::after(Duration::from_millis(EXIT_MS as u64 + 20)).await;
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
}

fn apply_overlay_dwm(_window: &Window) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Dwm::{
            DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
        };

        let Some(hwnd) = overlay_hwnd(_window) else {
            return;
        };
        unsafe {
            strip_window_frame(hwnd);
            let policy = DWMNCRP_DISABLED;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                &policy as *const _ as _,
                std::mem::size_of_val(&policy) as u32,
            );
            let color = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &color as *const _ as _,
                std::mem::size_of_val(&color) as u32,
            );
            let corner = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as _,
                std::mem::size_of_val(&corner) as u32,
            );
        }
        raise_overlay_window(hwnd);
    }
}

/// GPUI gives the popup WS_CAPTION + WS_EX_WINDOWEDGE, which Windows draws as a
/// hairline frame around the transparent pill window. Strip every frame bit.
#[cfg(windows)]
unsafe fn strip_window_frame(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_BORDER, WS_CAPTION,
        WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_WINDOWEDGE,
        WS_THICKFRAME,
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let frame = (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME).0 as isize;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let ex_frame =
            (WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_DLGMODALFRAME | WS_EX_STATICEDGE).0 as isize;
        if style & frame == 0 && ex & ex_frame == 0 {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !ex_frame);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Finish window setup once the HWND has a real size (DWM attrs + topmost).
fn clip_overlay_to_capsule(_window: &Window) -> bool {
    // Linux: WMs ignore the requested origin for managed windows, so move it
    // ourselves and keep it above everything, out of the taskbar.
    #[cfg(target_os = "linux")]
    {
        let b = _window.bounds();
        let (x, y) = LINUX_TARGET
            .lock()
            .ok()
            .and_then(|t| *t)
            .unwrap_or((f32::from(b.origin.x) as i32, f32::from(b.origin.y) as i32));
        crate::platform::linux::place_overlay(
            x,
            y,
            f32::from(b.size.width) as i32,
            f32::from(b.size.height) as i32,
        )
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = _window;
        true
    }

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

        apply_overlay_dwm(_window);

        let Some(hwnd) = overlay_hwnd(_window) else {
            return false;
        };

        let mut rect = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
            return false;
        }

        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width < 40 || height < 40 {
            return false;
        }

        // No SetWindowRgn: GDI regions are aliased and were cutting the pill's
        // anti-aliased edge and shadow into a jagged outline. The window is
        // transparent, so GPUI's own AA rounding is all we need.
        raise_overlay_window(hwnd);
        true
    }
}

#[cfg(windows)]
fn raise_overlay_window(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    };

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

#[cfg(windows)]
fn overlay_hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;

    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(HWND(win32.hwnd.get() as *mut _))
}

#[cfg(test)]
mod tests {
    use super::{
        Alert, CARD_EXPAND_MS, LevelMeter, OVERLAY_HEIGHT, OVERLAY_WIDTH, Tracker, card_progress,
        overlay_bounds_for,
    };
    use crate::prefs::OverlayPosition;
    use gpui::{Bounds, point, px, size};

    /// Room tone around -55 dB with +-3 dB jitter, then speech around -30 dB.
    #[test]
    fn silence_stays_flat_and_speech_moves() {
        let mut m = LevelMeter::new();
        let dt = 1. / 60.;
        // Device start-up reads ~-80 dB, then steady -42 dB room noise (seen
        // live): must stay closed from the first visible frame.
        let mut tail: f32 = 0.;
        for i in 0..600 {
            let db = if i < 8 { -80. } else { -42. };
            tail = tail.max(m.update(db, dt));
        }
        assert_eq!(tail, 0., "steady noise must close the gate");
        let mut m = LevelMeter::new();
        let mut max_silent: f32 = 0.;
        for i in 0..240 {
            let jitter = ((i * 7919) % 13) as f32 / 13. * 6. - 3.;
            max_silent = max_silent.max(m.update(-55. + jitter, dt));
        }
        assert_eq!(max_silent, 0., "gate must stay closed on room tone");
        let mut speech = Vec::new();
        for i in 0..60 {
            let jitter = ((i * 104729) % 11) as f32 / 11. * 8. - 4.;
            speech.push(m.update(-30. + jitter, dt));
        }
        let avg = speech.iter().sum::<f32>() / speech.len() as f32;
        assert!(avg > 0.7, "normal speech should reach 70%+, got {avg}");
        // A fan switching on (steady +15 dB) closes the gate again within ~5s.
        let mut last = 1.;
        for _ in 0..600 {
            last = m.update(-40., dt);
        }
        assert_eq!(last, 0., "steady fan noise must be absorbed into the floor");
    }

    #[test]
    fn alert_card_opens_smoothly_and_holds_long_enough_to_read() {
        assert!(card_progress(0.) < 1e-4);
        assert!((card_progress(CARD_EXPAND_MS) - 1.).abs() < 1e-3);
        let mut last = 0.;
        for ms in (0..=CARD_EXPAND_MS as u32).step_by(10) {
            let p = card_progress(ms as f32);
            assert!(p >= last, "expand never goes backwards");
            last = p;
        }
        assert!((1200..=1500).contains(&Alert::CANCELED.hold_ms()));
        assert!(Alert::TRANSCRIPTION_ERROR.hold_ms() > Alert::CANCELED.hold_ms());
        assert_eq!(Alert::CANCELED.text, "Canceled Transcription");
        assert!(Alert::MIC_ERROR.error && !Alert::CANCELED.error);
    }

    #[test]
    fn canceled_job_cannot_finish_later() {
        let mut jobs = Tracker::new();
        let a = jobs.start("a");
        let b = jobs.start("b");
        assert_eq!(jobs.drain(), vec!["a", "b"]);
        assert!(jobs.is_empty());
        assert_eq!(jobs.finish(a), None, "late result of a canceled job is dropped");
        let c = jobs.start("c");
        assert_ne!(c, a);
        assert_ne!(c, b);
        assert_eq!(jobs.finish(c), Some("c"));
        assert_eq!(jobs.finish(c), None, "a job finishes once");
    }

    #[test]
    fn pill_follows_the_given_monitor() {
        let second = Bounds {
            origin: point(px(1920.), px(0.)),
            size: size(px(1920.), px(1080.)),
        };
        let bounds = overlay_bounds_for(second, OverlayPosition::Bottom);
        assert_eq!(bounds.size, size(px(OVERLAY_WIDTH), px(OVERLAY_HEIGHT)));
        assert!(
            bounds.origin.x >= px(1920.),
            "pill must sit on the second monitor, got x={}",
            f32::from(bounds.origin.x)
        );
        assert!(bounds.origin.x < px(1920. + 1920. - OVERLAY_WIDTH));
    }
}
