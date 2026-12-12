//! Esc cancels a dictation, but only while one is recording or transcribing.
//!
//! The key is only taken over while "armed" (see `set_armed`). When Hush is
//! idle nothing is installed and Esc goes to whatever app is in front.
//!
//! Windows: a low-level keyboard hook swallows Esc while armed, so the app in
//! front doesn't also see it (and it works while Ctrl/Alt/Win of the hold chord
//! are down, which a plain RegisterHotKey wouldn't). Linux: the key state is
//! polled, so Esc still reaches the focused app there.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// Hush is recording or transcribing, so Esc means "cancel".
static ARMED: AtomicBool = AtomicBool::new(false);
/// An Esc press waiting to be picked up by `take_pressed`.
static PRESSED: AtomicBool = AtomicBool::new(false);

/// Arm or disarm Esc. Cheap to call every frame.
pub(crate) fn set_armed(on: bool) {
    ARMED.store(on, SeqCst);
    sync(on);
}

/// True once per Esc press while armed.
pub(crate) fn take_pressed() -> bool {
    poll();
    ARMED.load(SeqCst) && PRESSED.swap(false, SeqCst)
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};

    use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, SetWindowsHookExW,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use super::{ARMED, PRESSED};

    static HOOK: AtomicIsize = AtomicIsize::new(0);
    /// We swallowed an Esc key-down, so its key-up (and repeats) must not leak
    /// to the app in front either, even if we were disarmed in between.
    static SWALLOWING: AtomicBool = AtomicBool::new(false);

    pub(super) fn sync(on: bool) {
        let installed = HOOK.load(SeqCst) != 0;
        if on && !installed {
            let module = unsafe { GetModuleHandleW(None) }.ok().map(|m| HINSTANCE(m.0));
            if let Ok(hook) = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module, 0) } {
                HOOK.store(hook.0 as isize, SeqCst);
            }
        } else if !on && installed && !SWALLOWING.load(SeqCst) {
            // Keep the hook until the swallowed Esc is released.
            let hook = HOOK.swap(0, SeqCst);
            if hook != 0 {
                let _ = unsafe { UnhookWindowsHookEx(HHOOK(hook as *mut _)) };
            }
            PRESSED.store(false, SeqCst);
        }
    }

    pub(super) fn poll() {}

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            // Synthetic Esc (other tools, remote desktop) is never ours to take.
            if key.vkCode == VK_ESCAPE.0 as u32 && key.flags.0 & LLKHF_INJECTED.0 == 0 {
                match wparam.0 as u32 {
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        if ARMED.load(SeqCst) {
                            SWALLOWING.store(true, SeqCst);
                            PRESSED.store(true, SeqCst);
                            return LRESULT(1);
                        }
                        if SWALLOWING.load(SeqCst) {
                            return LRESULT(1);
                        }
                    }
                    WM_KEYUP | WM_SYSKEYUP => {
                        if SWALLOWING.swap(false, SeqCst) {
                            return LRESULT(1);
                        }
                    }
                    _ => {}
                }
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    use super::{ARMED, PRESSED};

    static WAS_DOWN: AtomicBool = AtomicBool::new(false);

    pub(super) fn sync(on: bool) {
        if !on {
            WAS_DOWN.store(false, SeqCst);
            PRESSED.store(false, SeqCst);
        }
    }

    /// Rising edge of the physical Esc key.
    pub(super) fn poll() {
        if !ARMED.load(SeqCst) {
            return;
        }
        let down = crate::platform::linux::key_down("escape");
        if down && !WAS_DOWN.swap(true, SeqCst) {
            PRESSED.store(true, SeqCst);
        } else if !down {
            WAS_DOWN.store(false, SeqCst);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub(super) fn sync(_on: bool) {}
    pub(super) fn poll() {}
}

use imp::{poll, sync};
