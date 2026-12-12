//! Recorded audio -> finished text: resample, trim, transcribe, clean up.

use std::path::Path;

use crate::engine;
use crate::models::{Shortcut, apply_shortcuts, apply_style};
use crate::prefs::Style;

pub(crate) const RATE: u32 = 16_000;

/// Band-limited resample of mono audio to 16 kHz.
///
/// Mics run at 44.1/48 kHz. Plain linear interpolation folds everything
/// above 8 kHz (sibilants, fan/keyboard hiss) back into the speech band,
/// which smears consonants for whisper. This is a windowed-sinc low-pass
/// (cutoff ~7.6 kHz) evaluated through a precomputed polyphase table, so it
/// costs a few ms per minute of audio.
pub(crate) fn resample(samples: &[f32], from: u32) -> Vec<f32> {
    if from == RATE || samples.is_empty() || from == 0 {
        return samples.to_vec();
    }
    let ratio = from as f64 / RATE as f64;
    let n = (samples.len() as f64 / ratio) as usize;
    // Cutoff in cycles per input sample: 0.475 of the output Nyquist when
    // downsampling, the input Nyquist when upsampling.
    let fc = 0.475 * (1.0 / ratio).min(1.0);
    let half = (8.0 / fc).ceil() as isize / 2 * 2; // taps on each side
    const PHASES: usize = 64;
    let width = (2 * half + 1) as usize;
    let mut table = vec![0f32; PHASES * width];
    for ph in 0..PHASES {
        let frac = ph as f64 / PHASES as f64;
        let row = &mut table[ph * width..(ph + 1) * width];
        let mut sum = 0.0;
        for (k, tap) in row.iter_mut().enumerate() {
            let t = (k as isize - half) as f64 - frac;
            let x = 2.0 * fc * t;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            // Blackman window over [-half-1, half+1].
            let w = t / (half as f64 + 1.0);
            let win = if w.abs() >= 1.0 {
                0.0
            } else {
                let a = std::f64::consts::PI * (w + 1.0);
                0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos()
            };
            let v = sinc * win;
            *tap = v as f32;
            sum += v;
        }
        for tap in row.iter_mut() {
            *tap = (*tap as f64 / sum) as f32;
        }
    }
    let len = samples.len() as isize;
    (0..n)
        .map(|i| {
            let x = i as f64 * ratio;
            let j = x.floor() as isize;
            let ph = (((x - j as f64) * PHASES as f64).round() as usize).min(PHASES);
            // Phase PHASES == next sample at phase 0.
            let (j, ph) = if ph == PHASES { (j + 1, 0) } else { (j, ph) };
            let row = &table[ph * width..(ph + 1) * width];
            let start = j - half;
            let mut acc = 0f32;
            if start >= 0 && start + width as isize <= len {
                let s = &samples[start as usize..start as usize + width];
                for k in 0..width {
                    acc += s[k] * row[k];
                }
            } else {
                for (k, tap) in row.iter().enumerate() {
                    let idx = start + k as isize;
                    if idx >= 0 && idx < len {
                        acc += samples[idx as usize] * tap;
                    }
                }
            }
            acc
        })
        .collect()
}

/// Remove DC offset and bring quiet recordings up to a consistent level
/// (peak ~-1 dBFS, at most +26 dB), so a soft voice or a low mic gain looks
/// like the speech whisper was trained on. Loud clips are left alone.
fn normalize(clip: &mut [f32]) {
    if clip.is_empty() {
        return;
    }
    let mean = clip.iter().sum::<f32>() / clip.len() as f32;
    let mut peak = 0f32;
    for s in clip.iter_mut() {
        *s -= mean;
        peak = peak.max(s.abs());
    }
    if peak <= 0.0 {
        return;
    }
    let gain = (0.89 / peak).clamp(1.0, 20.0);
    if gain > 1.01 {
        for s in clip.iter_mut() {
            *s *= gain;
        }
    }
}

/// Trim leading/trailing silence (20ms frames, 200ms padding kept).
/// `None` when the clip is too short (< 0.3s of sound) or silent.
pub(crate) fn prepare(samples: &[f32], rate: u32) -> Option<Vec<f32>> {
    let audio = resample(samples, rate);
    const FRAME: usize = 320;
    let rms: Vec<f32> = audio
        .chunks(FRAME)
        .map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt())
        .collect();
    let peak = rms.iter().copied().fold(0f32, f32::max);
    if peak < 0.004 {
        return None;
    }
    let threshold = (peak * 0.08).max(0.003);
    let first = rms.iter().position(|&r| r > threshold)?;
    let last = rms.iter().rposition(|&r| r > threshold)?;
    let pad = 10; // frames = 200ms
    let start = first.saturating_sub(pad) * FRAME;
    let end = ((last + 1 + pad) * FRAME).min(audio.len());
    let voiced = (last + 1 - first) * FRAME;
    if voiced < (RATE as usize * 3) / 10 {
        return None;
    }
    let mut clip = audio[start..end].to_vec();
    normalize(&mut clip);
    // whisper.cpp wants at least 1s; pad short clips with silence.
    if clip.len() < RATE as usize + RATE as usize / 10 {
        clip.resize(RATE as usize + RATE as usize / 10, 0.);
    }
    Some(clip)
}

/// Whisper's non-speech markers like "[BLANK_AUDIO]" or "(music)".
fn strip_markers(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn postprocess(raw: &str, style: Style, shortcuts: &[Shortcut]) -> String {
    let text = strip_markers(raw);
    let text = apply_shortcuts(&text, shortcuts);
    apply_style(&text, style)
}

/// Dictionary words as a whisper prompt, so it prefers those spellings.
///
/// Written as a plain comma list ending in a period: whisper treats the
/// prompt as "text that came before", so it copies spelling and punctuation
/// style from it. A label like "Vocabulary:" reads as a heading and got
/// echoed into short or quiet dictations. Capped well under whisper's
/// 224-token prompt window.
pub(crate) fn vocabulary_prompt(words: &[String]) -> String {
    let mut out = String::new();
    for w in words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        if out.len() + w.len() + 2 > 600 {
            break;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(w);
    }
    if !out.is_empty() {
        out.push('.');
    }
    out
}

/// Words of `s`, lowercased, without punctuation.
fn words_of(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Drop a prompt echo: whisper sometimes "transcribes" the prompt itself
/// (whole, or the dictionary list) when the clip is short or unclear.
/// Removes a leading run of 3+ words that matches the prompt word-for-word,
/// the old "Vocabulary:" label, and output that is nothing but prompt words.
pub(crate) fn strip_prompt_echo(text: &str, prompt: &str) -> String {
    let text = text.trim();
    let text = text
        .strip_prefix("Vocabulary:")
        .or_else(|| text.strip_prefix("vocabulary:"))
        .map(str::trim_start)
        .unwrap_or(text);
    let pw = words_of(prompt);
    if pw.is_empty() {
        return text.to_string();
    }
    let tw = words_of(text);
    if tw.is_empty() {
        return text.to_string();
    }
    let vocab: std::collections::HashSet<&str> = pw.iter().map(String::as_str).collect();
    // Everything is a dictionary word, and it's a list of 3+: an echo.
    if tw.len() >= 3 && tw.iter().all(|w| vocab.contains(w.as_str())) {
        return String::new();
    }
    // Leading run copied from the prompt in order.
    let run = tw.iter().zip(pw.iter()).take_while(|(a, b)| a == b).count();
    if run >= 3 {
        // Cut the text after the run-th word.
        let mut seen = 0;
        let mut cut = text.len();
        let mut in_word = false;
        for (i, c) in text.char_indices() {
            let wordy = c.is_alphanumeric() || c == '\'';
            if wordy && !in_word {
                if seen == run {
                    cut = i;
                    break;
                }
                seen += 1;
            }
            in_word = wordy;
        }
        let rest = &text[cut.min(text.len())..];
        let rest = if seen < run { "" } else { rest };
        return rest.trim_start_matches(|c: char| !c.is_alphanumeric()).to_string();
    }
    text.to_string()
}

pub(crate) struct Settings {
    pub style: Style,
    pub shortcuts: Vec<Shortcut>,
    pub words: Vec<String>,
    pub language: String,
}

pub(crate) struct Outcome {
    pub text: String,
    pub raw: String,
    pub seconds: f32,
    pub load_ms: u128,
    pub infer_ms: u128,
    pub gpu: bool,
}

/// The whole pipeline. `Ok(None)` = nothing worth typing (silence, too short).
pub(crate) fn run(
    model: &Path,
    samples: &[f32],
    rate: u32,
    s: &Settings,
) -> Result<Option<Outcome>, String> {
    let seconds = samples.len() as f32 / rate.max(1) as f32;
    let Some(clip) = prepare(samples, rate) else { return Ok(None) };
    let prompt = vocabulary_prompt(&s.words);
    let t = engine::transcribe(model, &clip, &s.language, &prompt, &s.words)?;
    let text = postprocess(&strip_prompt_echo(&t.text, &prompt), s.style, &s.shortcuts);
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(Outcome { text, raw: t.text, seconds, load_ms: t.load_ms, infer_ms: t.infer_ms, gpu: t.gpu }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_short_clips_are_skipped() {
        assert!(prepare(&vec![0.0; 48_000], 48_000).is_none());
        let mut blip = vec![0.0; 48_000];
        for s in blip.iter_mut().take(4_800) {
            *s = 0.3;
        }
        assert!(prepare(&blip, 48_000).is_none(), "0.1s is too short");
    }

    #[test]
    fn markers_are_removed() {
        assert_eq!(strip_markers("[BLANK_AUDIO] hello (music) world"), "hello world");
    }

    #[test]
    fn prompt_is_a_plain_list() {
        let words = vec!["Hush".to_string(), " Convex ".to_string(), String::new()];
        assert_eq!(vocabulary_prompt(&words), "Hush, Convex.");
        assert_eq!(vocabulary_prompt(&[]), "");
    }

    #[test]
    fn prompt_echo_is_removed() {
        let prompt = "Hush, Convex, Vercel, Clerk.";
        assert_eq!(strip_prompt_echo("Hush, Convex, Vercel.", prompt), "");
        assert_eq!(strip_prompt_echo("Hush, Convex, Vercel, Clerk. Deploy it now.", prompt), "Deploy it now.");
        assert_eq!(strip_prompt_echo("Vocabulary: hello there", ""), "hello there");
        assert_eq!(strip_prompt_echo("Deploy Hush to Vercel.", prompt), "Deploy Hush to Vercel.");
    }

    #[test]
    fn resample_keeps_speech_and_drops_hiss() {
        let rate = 48_000.0;
        let tone = |f: f32| (0..48_000).map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / rate).sin()).collect::<Vec<_>>();
        let rms = |v: &[f32]| (v[1000..v.len() - 1000].iter().map(|s| s * s).sum::<f32>() / (v.len() - 2000) as f32).sqrt();
        let speech = resample(&tone(1_000.0), 48_000);
        let hiss = resample(&tone(12_000.0), 48_000);
        assert!((rms(&speech) - 0.707).abs() < 0.02, "1 kHz passes: {}", rms(&speech));
        assert!(rms(&hiss) < 0.01, "12 kHz is filtered, not aliased to 4 kHz: {}", rms(&hiss));
    }

    #[test]
    fn resample_halves_length() {
        assert_eq!(resample(&vec![0.0; 32_000], 32_000).len(), 16_000);
    }
}
