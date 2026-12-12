//! Launch flags (`--autostart`, `--minimized`), the "start hidden?" rule, the
//! command Windows runs at login, and an opt-in startup trace
//! (`HUSH_STARTUP_TRACE=1` writes %APPDATA%\hush-voice\logs\startup.log).

use std::sync::OnceLock;
use std::time::Instant;

pub(crate) const AUTOSTART_FLAG: &str = "--autostart";
pub(crate) const MINIMIZED_FLAG: &str = "--minimized";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchArgs {
    /// Started by the OS at login (the Run key / autostart entry adds this flag).
    pub autostart: bool,
    /// Explicit request to start in the tray, whatever the setting says.
    pub minimized: bool,
}

impl LaunchArgs {
    pub(crate) fn parse<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = Self::default();
        for a in args {
            match a.as_ref() {
                AUTOSTART_FLAG => out.autostart = true,
                MINIMIZED_FLAG => out.minimized = true,
                _ => {}
            }
        }
        out
    }

    pub(crate) fn from_env() -> Self {
        Self::parse(std::env::args().skip(1))
    }

    /// Whether the main window stays closed at launch. `start_minimized` is the
    /// "Start minimized to tray" setting; it only applies to login launches, so
    /// opening Hush by hand (Start menu, shortcut) always shows the window.
    pub(crate) fn start_hidden(self, start_minimized: bool) -> bool {
        self.minimized || (self.autostart && start_minimized)
    }
}

/// The Run-key command: the quoted exe path plus `--autostart`.
pub(crate) fn autostart_command(exe: &str) -> String {
    format!("\"{exe}\" {AUTOSTART_FLAG}")
}

/// An existing startup command (registered by an older Hush, without the flag)
/// upgraded in place; `None` if it already has the flag or is empty.
pub(crate) fn with_autostart_flag(command: &str) -> Option<String> {
    let command = command.trim();
    if command.is_empty() || command.split_whitespace().any(|a| a == AUTOSTART_FLAG) {
        return None;
    }
    Some(format!("{command} {AUTOSTART_FLAG}"))
}

/// Same upgrade for a Linux `.desktop` autostart file: every `Exec=` line
/// gets the flag. `None` when nothing needs changing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn desktop_with_flag(body: &str) -> Option<String> {
    let mut changed = false;
    let lines: Vec<String> = body
        .split('\n')
        .map(|line| {
            let missing = line.starts_with("Exec=")
                && !line.split_whitespace().any(|a| a == AUTOSTART_FLAG);
            if missing {
                changed = true;
                format!("{} {AUTOSTART_FLAG}", line.trim_end())
            } else {
                line.to_string()
            }
        })
        .collect();
    changed.then(|| lines.join("\n"))
}

static T0: OnceLock<Instant> = OnceLock::new();

/// Append "<ms since first call> <label>" to the startup log when
/// `HUSH_STARTUP_TRACE` is set; otherwise just a cheap env check.
pub(crate) fn trace(label: &str) {
    let t0 = *T0.get_or_init(Instant::now);
    if std::env::var_os("HUSH_STARTUP_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    let Some(dir) = crate::crashlog::logs_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) =
        std::fs::OpenOptions::new().create(true).append(true).open(dir.join("startup.log"))
    {
        let _ = writeln!(f, "{:>6} ms  {label}", t0.elapsed().as_millis());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flags_in_any_order() {
        assert_eq!(LaunchArgs::parse(Vec::<String>::new()), LaunchArgs::default());
        let a = LaunchArgs::parse(["--autostart"]);
        assert!(a.autostart && !a.minimized);
        let m = LaunchArgs::parse(["--minimized", "--other"]);
        assert!(m.minimized && !m.autostart);
        let both = LaunchArgs::parse(["--minimized", "--autostart"]);
        assert!(both.minimized && both.autostart);
    }

    #[test]
    fn ignores_debug_tool_args_and_lookalikes() {
        let a = LaunchArgs::parse(["--transcribe", "a.wav", "--autostarts", "autostart"]);
        assert_eq!(a, LaunchArgs::default());
    }

    #[test]
    fn manual_launch_always_shows_window() {
        let manual = LaunchArgs::parse(Vec::<String>::new());
        assert!(!manual.start_hidden(true));
        assert!(!manual.start_hidden(false));
    }

    #[test]
    fn login_launch_follows_the_setting() {
        let login = LaunchArgs::parse(["--autostart"]);
        assert!(login.start_hidden(true));
        assert!(!login.start_hidden(false));
    }

    #[test]
    fn minimized_flag_overrides_the_setting() {
        let m = LaunchArgs::parse(["--minimized"]);
        assert!(m.start_hidden(true));
        assert!(m.start_hidden(false));
    }

    #[test]
    fn formats_autostart_command() {
        assert_eq!(
            autostart_command("C:\\Users\\user\\AppData\\Local\\Programs\\Hush\\hush-voice.exe"),
            "\"C:\\Users\\user\\AppData\\Local\\Programs\\Hush\\hush-voice.exe\" --autostart"
        );
        // Paths with spaces stay quoted as one argument.
        assert_eq!(autostart_command("C:\\Program Files\\Hush\\h.exe"), "\"C:\\Program Files\\Hush\\h.exe\" --autostart");
    }

    #[test]
    fn upgrades_old_startup_command_once() {
        let old = "\"C:\\Users\\user\\AppData\\Local\\Programs\\Hush\\hush-voice.exe\"";
        let new = with_autostart_flag(old).unwrap();
        assert_eq!(new, format!("{old} --autostart"));
        assert_eq!(with_autostart_flag(&new), None);
        assert_eq!(with_autostart_flag("  "), None);
        // The upgraded command parses back as an autostart launch.
        assert!(LaunchArgs::parse(new.rsplit(' ').take(1)).autostart);
    }

    #[test]
    fn upgrades_desktop_exec_lines() {
        let old = "[Desktop Entry]\nName=Hush\nExec=\"/opt/hush\"\nIcon=hush-voice\n";
        let new = desktop_with_flag(old).unwrap();
        assert_eq!(new, "[Desktop Entry]\nName=Hush\nExec=\"/opt/hush\" --autostart\nIcon=hush-voice\n");
        assert_eq!(desktop_with_flag(&new), None);
        assert_eq!(desktop_with_flag("[Desktop Entry]\nName=Hush\n"), None);
    }
}
