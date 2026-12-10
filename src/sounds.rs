//! Start/stop cues as WAV buffers, played asynchronously so they never block
//! the UI. They are the embedded "rounded tock" samples: start
//! on pill open, a slightly lower close on finish.

#[derive(Clone, Copy)]
pub(crate) enum Cue {
    Start,
    Stop,
}

fn buffer(cue: Cue) -> &'static [u8] {
    match cue {
        Cue::Start => include_bytes!("../assets/sounds/pill-open.wav"),
        Cue::Stop => include_bytes!("../assets/sounds/pill-close.wav"),
    }
}

#[cfg(windows)]
pub(crate) fn play(cue: Cue) {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let buf = buffer(cue);
    unsafe {
        let _ = PlaySoundW(
            windows::core::PCWSTR(buf.as_ptr() as *const u16),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn play(cue: Cue) {
    let name = match cue {
        Cue::Start => "start",
        Cue::Stop => "stop",
    };
    crate::platform::linux::play_wav(name, buffer(cue));
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn play(_cue: Cue) {
    let _ = buffer;
}
