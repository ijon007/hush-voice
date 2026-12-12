//! One Hush per user. A second launch hands over to the running one instead
//! of fighting it for the hotkey and tray icon: it signals a named event (so the
//! running Hush shows its window) and exits. Windows only; debug builds use their
//! own names so `cargo run` never collides with an installed Hush.

use std::sync::atomic::{AtomicBool, Ordering};

static SHOW_REQUESTED: AtomicBool = AtomicBool::new(false);

/// True once if another launch asked this instance to show its window.
pub(crate) fn take_show_request() -> bool {
    SHOW_REQUESTED.swap(false, Ordering::Relaxed)
}

fn object_name(kind: &str, dev: bool) -> String {
    format!("Local\\HushVoice.{kind}{}", if dev { ".dev" } else { "" })
}

/// Claim the per-user instance slot. `true`: this process is the one to run.
/// `false`: Hush is already running; with `ask_to_show` the running copy was
/// told to open its window, and the caller should exit.
#[cfg(windows)]
pub(crate) fn claim(ask_to_show: bool) -> bool {
    let dev = cfg!(debug_assertions);
    claim_named(&object_name("Instance", dev), &object_name("Show", dev), ask_to_show)
}

#[cfg(not(windows))]
pub(crate) fn claim(_ask_to_show: bool) -> bool {
    true
}

#[cfg(windows)]
fn claim_named(mutex_name: &str, event_name: &str, ask_to_show: bool) -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    use windows::core::HSTRING;

    let (mutex_name, event_name) = (HSTRING::from(mutex_name), HSTRING::from(event_name));
    unsafe {
        // Event first: a launch racing the first one can then always signal it.
        let event = CreateEventW(None, false, false, &event_name).ok();
        // Both handles stay open until the process exits; that is the claim.
        if CreateMutexW(None, false, &mutex_name).is_err() {
            // Can't tell: never block a launch on a failed check.
            return true;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if ask_to_show && let Some(ev) = event {
                // This launch was user-initiated; let the running copy take focus.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetEvent(ev);
            }
            return false;
        }
        if let Some(ev) = event {
            let raw = ev.0 as isize;
            let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || {
                while WaitForSingleObject(HANDLE(raw as *mut _), INFINITE) == WAIT_OBJECT_0 {
                    SHOW_REQUESTED.store(true, Ordering::Relaxed);
                }
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_release_use_different_names() {
        assert_eq!(object_name("Instance", false), "Local\\HushVoice.Instance");
        assert_eq!(object_name("Instance", true), "Local\\HushVoice.Instance.dev");
        assert_ne!(object_name("Show", false), object_name("Instance", false));
    }

    #[cfg(windows)]
    #[test]
    fn second_claim_loses_and_signals_the_first() {
        let id = std::process::id();
        let (m, e) = (format!("Local\\HushVoice.test.m{id}"), format!("Local\\HushVoice.test.e{id}"));
        assert!(claim_named(&m, &e, true), "first claim owns the slot");
        assert!(!take_show_request());
        assert!(!claim_named(&m, &e, true), "second claim must lose");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !take_show_request() {
            assert!(std::time::Instant::now() < deadline, "running instance never got the show request");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
