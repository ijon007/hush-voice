//! User preferences, persisted as `key=value` lines in
//! `%APPDATA%\hush-voice\settings`. Changes save immediately.

use gpui::{App, Global};

use crate::chord::{Chord, DEFAULT_HOLD, DEFAULT_TOGGLE};
use crate::theme::app_dir;

/// Where the recording pill sits: horizontal at mid-bottom or mid-top, or a
/// vertical capsule at mid-left or mid-right of the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OverlayPosition {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl OverlayPosition {
    pub(crate) const ALL: [OverlayPosition; 4] = [
        OverlayPosition::Bottom,
        OverlayPosition::Top,
        OverlayPosition::Left,
        OverlayPosition::Right,
    ];

    /// Left/Right: a vertical capsule instead of a horizontal one.
    pub(crate) fn is_vertical(self) -> bool {
        matches!(self, OverlayPosition::Left | OverlayPosition::Right)
    }

    /// Name shown in Settings.
    pub(crate) fn label(self) -> &'static str {
        match self {
            OverlayPosition::Bottom => "Bottom",
            OverlayPosition::Top => "Top",
            OverlayPosition::Left => "Left",
            OverlayPosition::Right => "Right",
        }
    }

    /// Value stored in the settings file.
    pub(crate) fn key(self) -> &'static str {
        match self {
            OverlayPosition::Bottom => "bottom",
            OverlayPosition::Top => "top",
            OverlayPosition::Left => "left",
            OverlayPosition::Right => "right",
        }
    }

    /// Anything unknown falls back to the original bottom position.
    pub(crate) fn from_key(value: &str) -> Self {
        match value {
            "top" => OverlayPosition::Top,
            "left" => OverlayPosition::Left,
            "right" => OverlayPosition::Right,
            _ => OverlayPosition::Bottom,
        }
    }
}

/// How dictated text is cleaned up before it is inserted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Style {
    Formal,
    Casual,
    /// Shown as "Lowercase"; stored as "verbatim" for old settings files.
    Lowercase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeepHistory {
    Forever,
    Days30,
    Days7,
}

impl KeepHistory {
    pub(crate) fn days(self) -> Option<i64> {
        match self {
            KeepHistory::Forever => None,
            KeepHistory::Days30 => Some(30),
            KeepHistory::Days7 => Some(7),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Prefs {
    /// Short chime when the pill opens and closes.
    pub sound_cues: bool,
    pub overlay_position: OverlayPosition,
    /// Input device name; `None` follows the Windows default.
    pub mic: Option<String>,
    /// Selected model id.
    pub model: String,
    pub style: Style,
    /// Path of a user-picked model file, GGUF or whisper.cpp .bin (model id "custom").
    pub custom_model: Option<String>,
    /// "auto" or an ISO code; ignored by English-only models.
    pub language: String,
    /// Paste into the focused app; off = copy to the clipboard only.
    pub paste: bool,
    pub keep_history: KeepHistory,
    /// Close/minimize hides the window to the tray instead of quitting.
    pub minimize_to_tray: bool,
    /// A login launch (`--autostart`) stays in the tray instead of opening the window.
    pub start_minimized: bool,
    /// Hold to dictate, e.g. `Ctrl + Space`.
    pub hold_shortcut: String,
    /// Press to lock dictation on/off, e.g. `Ctrl + Win + Alt`.
    pub toggle_shortcut: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            sound_cues: true,
            overlay_position: OverlayPosition::default(),
            mic: None,
            model: crate::engine::DEFAULT_CPU.into(),
            style: Style::Formal,
            custom_model: None,
            // Auto-detect costs an extra encoder pass (2-4x slower on CPU).
            language: "en".into(),
            paste: true,
            keep_history: KeepHistory::Forever,
            minimize_to_tray: true,
            start_minimized: true,
            hold_shortcut: DEFAULT_HOLD.into(),
            toggle_shortcut: DEFAULT_TOGGLE.into(),
        }
    }
}

impl Prefs {
    pub(crate) fn hold_chord(&self) -> Chord {
        Chord::parse_or_default(&self.hold_shortcut, Chord::hold_default())
    }

    pub(crate) fn toggle_chord(&self) -> Chord {
        Chord::parse_or_default(&self.toggle_shortcut, Chord::toggle_default())
    }
}

impl Global for Prefs {}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(load());
}

pub(crate) fn prefs(cx: &App) -> &Prefs {
    cx.global::<Prefs>()
}

/// Change preferences, save them, and redraw every window.
pub(crate) fn update_prefs(cx: &mut App, f: impl FnOnce(&mut Prefs)) {
    f(cx.global_mut::<Prefs>());
    save(cx.global::<Prefs>());
    cx.refresh_windows();
}

fn path() -> Option<std::path::PathBuf> {
    Some(app_dir()?.join("settings"))
}

/// Model for a fresh install: Parakeet Ultra when a GPU is there, the
/// lightest strong model (Cohere Transcribe 2 Nano) on CPU only.
fn default_model() -> &'static str {
    if crate::engine::gpu_available() { crate::engine::DEFAULT_GPU } else { crate::engine::DEFAULT_CPU }
}

fn load() -> Prefs {
    let raw = path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    parse_with(&raw, default_model, crate::engine::legacy_file_path)
}

/// Parse a settings file without looking at the models folder (tests).
#[cfg(test)]
fn parse(raw: &str, first_run_model: impl Fn() -> &'static str) -> Prefs {
    parse_with(raw, first_run_model, |_| None)
}

/// Parse a settings file. `first_run_model` is only called when no usable model
/// was saved (it probes the GPU). `legacy_file` finds an older whisper.cpp
/// file on disk, so a model id from the old 3-tier picker keeps working.
fn parse_with(
    raw: &str,
    first_run_model: impl Fn() -> &'static str,
    legacy_file: impl Fn(&str) -> Option<String>,
) -> Prefs {
    let mut p = Prefs::default();
    // Only probe the GPU when no model was ever saved (first run).
    if !raw.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "model" && !v.trim().is_empty())) {
        p.model = first_run_model().into();
    }
    for line in raw.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "sound_cues" => p.sound_cues = value == "true",
            "overlay_position" => p.overlay_position = OverlayPosition::from_key(value),
            "mic" => p.mic = (!value.is_empty()).then(|| value.to_string()),
            "model" if !value.is_empty() => p.model = value.to_string(),
            "custom_model" => p.custom_model = (!value.is_empty()).then(|| value.to_string()),
            "language" if !value.is_empty() => p.language = value.to_string(),
            "paste" => p.paste = value != "false",
            "minimize_to_tray" => p.minimize_to_tray = value != "false",
            "start_minimized" => p.start_minimized = value != "false",
            "keep_history" => {
                p.keep_history = match value {
                    "30" => KeepHistory::Days30,
                    "7" => KeepHistory::Days7,
                    _ => KeepHistory::Forever,
                }
            }
            "style" => {
                p.style = match value {
                    "casual" => Style::Casual,
                    "verbatim" | "lowercase" => Style::Lowercase,
                    _ => Style::Formal,
                }
            }
            "hold_shortcut" => {
                if let Some(c) = Chord::parse(value) {
                    p.hold_shortcut = c.display();
                }
            }
            "toggle_shortcut" => {
                if let Some(c) = Chord::parse(value) {
                    p.toggle_shortcut = c.display();
                }
            }
            _ => {}
        }
    }
    migrate_model(&mut p, first_run_model, legacy_file);
    p
}

/// Map a saved model id onto the current catalog: old 3-tier ids ("fast",
/// "balanced", "best") and anything unknown land on a valid model.
fn migrate_model(
    p: &mut Prefs,
    first_run_model: impl Fn() -> &'static str,
    legacy_file: impl Fn(&str) -> Option<String>,
) {
    use crate::engine::{CUSTOM_ID, DEFAULT_CPU, Legacy, legacy_model, model_info};
    if p.model == CUSTOM_ID || model_info(&p.model).is_some() {
        return;
    }
    p.model = match legacy_model(&p.model) {
        Legacy::Catalog(id) => id.to_string(),
        // No catalog twin: keep dictating with the old file, as a custom model.
        Legacy::File(file) => match (p.custom_model.is_none(), legacy_file(file)) {
            (true, Some(path)) => {
                p.custom_model = Some(path);
                CUSTOM_ID.to_string()
            }
            _ => first_run_model().to_string(),
        },
        Legacy::Unknown => first_run_model().to_string(),
    };
    if p.model != CUSTOM_ID && model_info(&p.model).is_none() {
        p.model = DEFAULT_CPU.to_string();
    }
}

/// Read-only load for headless tools (no GPUI app).
pub(crate) fn load_standalone() -> Prefs {
    load()
}

fn save(p: &Prefs) {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, serialize(p));
}

fn serialize(p: &Prefs) -> String {
    format!(
        "sound_cues={}\noverlay_position={}\nmic={}\nmodel={}\nstyle={}\ncustom_model={}\nlanguage={}\npaste={}\nkeep_history={}\nminimize_to_tray={}\nstart_minimized={}\nhold_shortcut={}\ntoggle_shortcut={}\n",
        p.sound_cues,
        p.overlay_position.key(),
        p.mic.as_deref().unwrap_or(""),
        p.model,
        match p.style {
            Style::Formal => "formal",
            Style::Casual => "casual",
            Style::Lowercase => "verbatim",
        },
        p.custom_model.as_deref().unwrap_or(""),
        p.language,
        p.paste,
        match p.keep_history {
            KeepHistory::Forever => "forever",
            KeepHistory::Days30 => "30",
            KeepHistory::Days7 => "7",
        },
        p.minimize_to_tray,
        p.start_minimized,
        p.hold_shortcut,
        p.toggle_shortcut,
    )
}

/// Launch at login, stored where Windows reads it: the per-user Run key. The
/// command carries `--autostart` so a login launch can stay in the tray.
pub(crate) mod autostart {
    #[cfg(windows)]
    const RUN_KEY: windows::core::PCWSTR =
        windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    #[cfg(windows)]
    const VALUE: windows::core::PCWSTR = windows::core::w!("Hush");

    #[cfg(windows)]
    pub(crate) fn enabled() -> bool {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
        unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, RRF_RT_REG_SZ, None, None, None) }
            .is_ok()
    }

    /// The registered startup command, if any.
    #[cfg(windows)]
    fn read_command() -> Option<String> {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
        unsafe {
            let mut bytes = 0u32;
            if !RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, RRF_RT_REG_SZ, None, None, Some(&mut bytes))
                .is_ok()
            {
                return None;
            }
            let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
            let mut size = (buf.len() * 2) as u32;
            if !RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
            .is_ok()
            {
                return None;
            }
            Some(String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string())
        }
    }

    #[cfg(windows)]
    fn write_command(command: &str) {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
        let cmd: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(cmd.as_ptr() as *const _),
                (cmd.len() * 2) as u32,
            );
        }
    }

    #[cfg(windows)]
    pub(crate) fn set(on: bool) {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            write_command(&crate::launch::autostart_command(&exe.display().to_string()));
        } else {
            use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};
            unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE);
            }
        }
    }

    /// If "launch at login" is on but registered by a Hush that predates
    /// `--autostart`, add the flag to the existing command (same exe path), so
    /// nobody has to toggle the setting off and on.
    pub(crate) fn refresh_command() {
        #[cfg(windows)]
        if let Some(current) = read_command()
            && let Some(upgraded) = crate::launch::with_autostart_flag(&current)
        {
            write_command(&upgraded);
        }
        #[cfg(target_os = "linux")]
        crate::platform::linux::refresh_autostart();
    }

    /// Linux: ~/.config/autostart/hush-voice.desktop (XDG autostart).
    #[cfg(target_os = "linux")]
    pub(crate) fn enabled() -> bool {
        crate::platform::linux::autostart_enabled()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set(on: bool) {
        crate::platform::linux::set_autostart(on)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub(crate) fn enabled() -> bool {
        false
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub(crate) fn set(_on: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_minimized_defaults_on() {
        assert!(Prefs::default().start_minimized);
    }

    #[test]
    fn old_settings_file_without_the_key_defaults_on() {
        let p = parse("sound_cues=true\nmodel=balanced\nminimize_to_tray=false\n", || "balanced");
        assert!(p.start_minimized);
        assert!(!p.minimize_to_tray);
    }

    #[test]
    fn start_minimized_parses_true_and_false() {
        assert!(!parse("start_minimized=false\nmodel=fast\n", || "balanced").start_minimized);
        assert!(parse("start_minimized=true\nmodel=fast\n", || "balanced").start_minimized);
    }

    #[test]
    fn start_minimized_round_trips_through_the_settings_file() {
        let mut p = Prefs::default();
        p.start_minimized = false;
        let text = serialize(&p);
        assert!(text.contains("start_minimized=false\n"));
        assert!(!parse(&text, || "balanced").start_minimized);
        p.start_minimized = true;
        assert!(parse(&serialize(&p), || "balanced").start_minimized);
    }

    #[test]
    fn overlay_position_defaults_to_bottom() {
        assert_eq!(Prefs::default().overlay_position, OverlayPosition::Bottom);
        assert_eq!(OverlayPosition::default(), OverlayPosition::Bottom);
        // Old settings files without the key keep the current look.
        assert_eq!(parse("model=fast\n", || "balanced").overlay_position, OverlayPosition::Bottom);
    }

    #[test]
    fn overlay_position_round_trips_through_the_settings_file() {
        for pos in OverlayPosition::ALL {
            let mut p = Prefs::default();
            p.overlay_position = pos;
            let text = serialize(&p);
            assert!(text.contains(&format!("overlay_position={}\n", pos.key())));
            assert_eq!(parse(&text, || "balanced").overlay_position, pos);
            assert_eq!(OverlayPosition::from_key(pos.key()), pos);
        }
    }

    #[test]
    fn overlay_position_keys_are_distinct_and_unknown_values_fall_back() {
        let keys: Vec<_> = OverlayPosition::ALL.iter().map(|p| p.key()).collect();
        assert_eq!(keys, ["bottom", "top", "left", "right"]);
        let labels: Vec<_> = OverlayPosition::ALL.iter().map(|p| p.label()).collect();
        assert_eq!(labels, ["Bottom", "Top", "Left", "Right"]);
        assert_eq!(parse("overlay_position=top\n", || "balanced").overlay_position, OverlayPosition::Top);
        for junk in ["", "middle", "LEFT", "diagonal"] {
            let p = parse(&format!("overlay_position={junk}\n"), || "balanced");
            assert_eq!(p.overlay_position, OverlayPosition::Bottom, "{junk:?}");
        }
        assert!(OverlayPosition::Left.is_vertical() && OverlayPosition::Right.is_vertical());
        assert!(!OverlayPosition::Bottom.is_vertical() && !OverlayPosition::Top.is_vertical());
    }

    #[test]
    fn first_run_model_only_probed_when_none_saved() {
        assert_eq!(parse("", || "parakeet-ultra").model, "parakeet-ultra");
        assert_eq!(parse("", || "cohere-nano").model, "cohere-nano");
        assert_eq!(parse("model=qwen3-asr\n", || panic!("must not probe the GPU")).model, "qwen3-asr");
    }

    #[test]
    fn every_catalog_model_round_trips() {
        for m in crate::engine::MODELS {
            let mut p = Prefs::default();
            p.model = m.id.to_string();
            assert_eq!(parse(&serialize(&p), || panic!("no probe")).model, m.id);
        }
    }

    #[test]
    fn old_best_becomes_whisper_turbo() {
        let p = parse("model=best\nlanguage=en\n", || panic!("no probe"));
        assert_eq!(p.model, "whisper-turbo");
        assert_eq!(p.custom_model, None);
    }

    #[test]
    fn old_fast_and_balanced_keep_their_file_as_a_custom_model() {
        let on_disk = |f: &str| Some(format!("C:/models/{f}"));
        let p = parse_with("model=fast\n", || panic!("no probe"), on_disk);
        assert_eq!(p.model, "custom");
        assert_eq!(p.custom_model.as_deref(), Some("C:/models/ggml-base.en-q5_1.bin"));
        let p = parse_with("model=balanced\n", || panic!("no probe"), on_disk);
        assert_eq!(p.model, "custom");
        assert_eq!(p.custom_model.as_deref(), Some("C:/models/ggml-small-q5_1.bin"));
    }

    #[test]
    fn old_ids_without_their_file_fall_back_to_the_default() {
        assert_eq!(parse("model=fast\n", || "parakeet-ultra").model, "parakeet-ultra");
        assert_eq!(parse("model=balanced\n", || "cohere-nano").model, "cohere-nano");
        // An existing custom file is never replaced by the old tier's file.
        let p = parse_with("model=balanced\ncustom_model=D:/mine.gguf\n", || "cohere-nano", |f| Some(f.into()));
        assert_eq!(p.model, "cohere-nano");
        assert_eq!(p.custom_model.as_deref(), Some("D:/mine.gguf"));
    }

    #[test]
    fn unknown_or_junk_model_ids_land_on_a_catalog_model() {
        for junk in ["accurate", "medium", "ggml-tiny", "BEST", "custom2"] {
            let p = parse(&format!("model={junk}\n"), || "cohere-nano");
            assert!(p.model == "custom" || crate::engine::model_info(&p.model).is_some(), "{junk} -> {}", p.model);
        }
        // Even a broken first-run value can't leave an invalid id behind.
        assert_eq!(parse("model=nope\n", || "balanced").model, "cohere-nano");
        assert_eq!(parse("model=custom\ncustom_model=D:/x.gguf\n", || panic!("no probe")).model, "custom");
    }
}
