//! Speech-to-text: the model catalog (download, storage) and inference.
//! Inference runs on transcribe.cpp, one ggml engine that reads the model
//! family from the file (Whisper, Parakeet, Cohere Transcribe, Qwen3-ASR...),
//! so a new model is just a catalog entry. TinyASR (Telegram's tiny int4
//! Zipformer, CPU only) runs on its own Rust library instead: see `tiny`.
//! Everything here is blocking; callers run it off the UI thread.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use transcribe_cpp::{
    Backend, DeviceType, Error as TcError, Feature, Model, ModelOptions, RunExtension, RunOptions, Session,
    SessionOptions, TimestampKind, WhisperRunOptions,
};

use crate::theme::app_dir;

/// Where a model sits on the speed / accuracy ladder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tier {
    VeryLight,
    Light,
    Balanced,
    Heavy,
    Heaviest,
}

impl Tier {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Tier::VeryLight => "Very light",
            Tier::Light => "Light",
            Tier::Balanced => "Balanced",
            Tier::Heavy => "Heavy",
            Tier::Heaviest => "Heaviest",
        }
    }
}

/// Which inference engine runs a catalog model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Engine {
    /// transcribe.cpp (ggml): one GGUF file, GPU or CPU.
    Ggml,
    /// tinyasr: an unpacked `.tzf` recognizer plus Silero VAD, CPU only.
    TinyAsr,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ModelInfo {
    pub id: &'static str,
    pub engine: Engine,
    pub name: &'static str,
    pub tier: Tier,
    /// Short speed / accuracy note shown next to the tier.
    pub badge: &'static str,
    /// Language summary shown in Settings.
    pub languages: &'static str,
    /// Hugging Face repo and file (GGUF) the model downloads from. For
    /// TinyASR, `file` is the unpacked recognizer (downloaded as `<file>.gz`).
    pub repo: &'static str,
    pub file: &'static str,
    /// Exact download size in bytes (TinyASR: both gzipped files).
    pub bytes: u64,
    /// Codes from `LANG_CHOICES` this model can be told to expect.
    pub langs: &'static [&'static str],
    /// A whisper.cpp `.bin` from older Hush versions that serves this
    /// entry until the GGUF is downloaded.
    pub legacy_file: Option<&'static str>,
}

impl ModelInfo {
    pub(crate) fn size_mb(&self) -> u32 {
        (self.bytes / 1_048_576) as u32
    }

    pub(crate) fn url(&self) -> String {
        match self.engine {
            Engine::Ggml => format!("https://huggingface.co/handy-computer/{}/resolve/main/{}", self.repo, self.file),
            Engine::TinyAsr => format!("https://huggingface.co/{}/resolve/main/models/{}.gz", self.repo, self.file),
        }
    }

    /// "Very light · Fastest · 14 languages"
    pub(crate) fn detail(&self) -> String {
        format!("{} \u{00b7} {} \u{00b7} {}", self.tier.label(), self.badge, self.languages)
    }
}

/// Languages the Settings picker offers, as (ISO code, label).
pub(crate) const LANG_CHOICES: [(&str, &str); 6] = [
    ("auto", "Auto"),
    ("en", "English"),
    ("sq", "Albanian"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
];

const EU: &[&str] = &["auto", "en", "es", "fr", "de"];
const EN: &[&str] = &["auto", "en"];
const ALL: &[&str] = &["auto", "en", "sq", "es", "fr", "de"];

/// TinyASR's English pack (English, Russian, Ukrainian; Hush asks for English).
const TINYASR_REPO: &str = "TelegramMessenger/TinyASR";
/// Silero VAD, downloaded next to the TinyASR pack (`<file>.gz` too).
pub(crate) const TINYASR_VAD: &str = "silero_vad.onnx";
const TINYASR_VAD_BYTES: u64 = 1_936_861;
const TINYASR_PACK_BYTES: u64 = 33_400_935;

/// Six models, lightest first: TinyASR (a ~34 MB CPU-only extra), then five
/// strong Q8_0 (near-lossless) GGUFs from handy-computer, the transcribe.cpp
/// maintainers, WER-verified against the reference implementations.
pub(crate) const MODELS: [ModelInfo; 6] = [
    ModelInfo {
        id: "tinyasr",
        engine: Engine::TinyAsr,
        name: "TinyASR",
        tier: Tier::VeryLight,
        badge: "Tiny download, CPU only",
        languages: "English",
        repo: TINYASR_REPO,
        file: "en-ru-uk.tzf",
        bytes: TINYASR_PACK_BYTES + TINYASR_VAD_BYTES,
        langs: EN,
        legacy_file: None,
    },
    ModelInfo {
        id: "cohere-nano",
        engine: Engine::Ggml,
        name: "Cohere Transcribe 2 Nano",
        tier: Tier::VeryLight,
        badge: "Fastest",
        languages: "14 languages",
        repo: "cohere-transcribe-2.0-nano-gguf",
        file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        bytes: 527_797_280,
        langs: EU,
        legacy_file: None,
    },
    ModelInfo {
        id: "parakeet-ultra",
        engine: Engine::Ggml,
        name: "Parakeet Ultra",
        tier: Tier::Light,
        badge: "Fast and accurate",
        languages: "25 European languages",
        repo: "parakeet-ultra-gguf",
        file: "parakeet-ultra-Q8_0.gguf",
        bytes: 740_363_168,
        langs: EU,
        legacy_file: None,
    },
    ModelInfo {
        id: "whisper-turbo",
        engine: Engine::Ggml,
        name: "Whisper Large v3 Turbo",
        tier: Tier::Balanced,
        badge: "Every language",
        languages: "99 languages incl. Albanian",
        repo: "whisper-large-v3-turbo-gguf",
        file: "whisper-large-v3-turbo-Q8_0.gguf",
        bytes: 886_381_728,
        langs: ALL,
        legacy_file: Some("ggml-large-v3-turbo-q5_0.bin"),
    },
    ModelInfo {
        id: "qwen3-asr",
        engine: Engine::Ggml,
        name: "Qwen3-ASR 1.7B",
        tier: Tier::Heavy,
        badge: "Accurate",
        languages: "30 languages",
        repo: "Qwen3-ASR-1.7B-gguf",
        file: "Qwen3-ASR-1.7B-Q8_0.gguf",
        bytes: 2_185_030_624,
        langs: EU,
        legacy_file: None,
    },
    ModelInfo {
        id: "cohere-2",
        engine: Engine::Ggml,
        name: "Cohere Transcribe 2",
        tier: Tier::Heaviest,
        badge: "Most accurate",
        languages: "14 languages",
        repo: "cohere-transcribe-2.0-gguf",
        file: "cohere-transcribe-2.0-Q8_0.gguf",
        bytes: 2_352_361_856,
        langs: EU,
        legacy_file: None,
    },
];

pub(crate) const CUSTOM_ID: &str = "custom";

/// Fresh install with a GPU: fast, accurate and multilingual.
pub(crate) const DEFAULT_GPU: &str = "parakeet-ultra";
/// Fresh install on CPU only: the lightest strong model.
pub(crate) const DEFAULT_CPU: &str = "cohere-nano";

pub(crate) fn model_info(id: &str) -> Option<ModelInfo> {
    MODELS.iter().copied().find(|m| m.id == id)
}

/// What an id saved by an older Hush (3-tier whisper picker) becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Legacy {
    /// Same model family is in the catalog.
    Catalog(&'static str),
    /// No catalog twin; keep using the old whisper.cpp file if it's on disk.
    File(&'static str),
    Unknown,
}

pub(crate) fn legacy_model(id: &str) -> Legacy {
    match id {
        "best" | "accurate" | "large" | "large-v3-turbo" | "turbo" => Legacy::Catalog("whisper-turbo"),
        "fast" => Legacy::File("ggml-base.en-q5_1.bin"),
        "balanced" | "small" => Legacy::File("ggml-small-q5_1.bin"),
        "parakeet" | "parakeet-v3" => Legacy::Catalog("parakeet-ultra"),
        "nano" => Legacy::Catalog("cohere-nano"),
        _ => Legacy::Unknown,
    }
}

pub(crate) fn models_dir() -> Option<PathBuf> {
    Some(app_dir()?.join("models"))
}

/// Path of a legacy file in the models folder, if it's on disk.
pub(crate) fn legacy_file_path(file: &str) -> Option<String> {
    let p = models_dir()?.join(file);
    p.is_file().then(|| p.to_string_lossy().into_owned())
}

pub(crate) fn model_path(m: &ModelInfo) -> Option<PathBuf> {
    Some(models_dir()?.join(m.file))
}

/// The file a catalog model runs from: the GGUF, else its legacy file.
/// TinyASR needs its recognizer and the VAD both on disk.
fn installed_path(m: &ModelInfo) -> Option<PathBuf> {
    if m.engine == Engine::TinyAsr {
        let tzf = model_path(m)?;
        return (tzf.is_file() && models_dir()?.join(TINYASR_VAD).is_file()).then_some(tzf);
    }
    let gguf = model_path(m)?;
    if gguf.is_file() {
        return Some(gguf);
    }
    let old = models_dir()?.join(m.legacy_file?);
    old.is_file().then_some(old)
}

pub(crate) fn is_installed(m: &ModelInfo) -> bool {
    installed_path(m).is_some()
}

/// Installed only through the older whisper.cpp file (GGUF not downloaded).
pub(crate) fn uses_legacy_file(m: &ModelInfo) -> bool {
    installed_path(m).is_some_and(|p| Some(p) != model_path(m))
}

/// The file to transcribe with for a model id, if it exists on disk.
pub(crate) fn resolve(id: &str, custom: Option<&str>) -> Option<PathBuf> {
    if id == CUSTOM_ID {
        let path = PathBuf::from(custom?);
        return path.is_file().then_some(path);
    }
    installed_path(&model_info(id)?)
}

/// `.en` whisper files only speak English, so the language choice is moot.
/// Hush runs TinyASR in English only, so it counts too.
pub(crate) fn is_english_only(path: &Path) -> bool {
    is_tinyasr(path) || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(".en"))
}

/// A TinyASR recognizer (`.tzf`) rather than a ggml file.
pub(crate) fn is_tinyasr(path: &Path) -> bool {
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case("tzf"))
}

// ---------------------------------------------------------------- download

pub(crate) struct Download {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    /// 0 running, 1 done, 2 failed, 3 cancelled.
    pub status: AtomicU8,
}

impl Download {
    pub(crate) fn progress(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.;
        }
        self.downloaded.load(Ordering::Relaxed) as f32 / total as f32
    }

    pub(crate) fn running(&self) -> bool {
        self.status.load(Ordering::Relaxed) == 0
    }
}

/// Start downloading `m` on a background thread. Writes `<file>.part`, then
/// renames it into place, so a half-finished file is never picked up.
pub(crate) fn start_download(m: ModelInfo) -> Arc<Download> {
    let dl = Arc::new(Download {
        downloaded: AtomicU64::new(0),
        total: AtomicU64::new(m.bytes),
        cancel: AtomicBool::new(false),
        status: AtomicU8::new(0),
    });
    let state = dl.clone();
    std::thread::spawn(move || {
        let result = download_blocking(&m, &state);
        let status = match result {
            Ok(()) => 1,
            Err(_) if state.cancel.load(Ordering::Relaxed) => 3,
            Err(err) => {
                eprintln!("hush: download {} failed: {err}", m.file);
                2
            }
        };
        state.status.store(status, Ordering::Relaxed);
    });
    dl
}

fn download_blocking(m: &ModelInfo, dl: &Download) -> Result<(), String> {
    let dir = models_dir().ok_or("no app data dir")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if m.engine == Engine::TinyAsr {
        // VAD first (small), then the pack; each is unpacked while it streams.
        let vad_url = format!("https://huggingface.co/{}/resolve/main/models/{TINYASR_VAD}.gz", m.repo);
        fetch_gz_into(&vad_url, &dir, TINYASR_VAD, dl)?;
        return fetch_gz_into(&m.url(), &dir, m.file, dl);
    }
    let part = dir.join(format!("{}.part", m.file));
    let result = fetch_to(&m.url(), &part, dl);
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result?;
    std::fs::rename(&part, dir.join(m.file)).map_err(|e| e.to_string())
}

fn fetch_to(url: &str, part: &Path, dl: &Download) -> Result<(), String> {
    let resp = ureq::get(url).call().map_err(|e| e.to_string())?;
    let expected = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok());
    if let Some(len) = expected {
        dl.total.store(len, Ordering::Relaxed);
    }
    let mut out = std::fs::File::create(part).map_err(|e| e.to_string())?;
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0u64;
    loop {
        if dl.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        dl.downloaded.fetch_add(n as u64, Ordering::Relaxed);
    }
    out.flush().map_err(|e| e.to_string())?;
    // A dropped connection ends the stream early without an error.
    if expected.is_some_and(|len| len != got) {
        return Err(format!("incomplete download ({got} bytes)"));
    }
    Ok(())
}

/// Download a gzipped file and unpack it to `dir/name` (via `name.part`).
/// Progress counts the compressed bytes against the model's total.
fn fetch_gz_into(url: &str, dir: &Path, name: &str, dl: &Download) -> Result<(), String> {
    let part = dir.join(format!("{name}.part"));
    let result = fetch_gz_to(url, &part, dl);
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result?;
    std::fs::rename(&part, dir.join(name)).map_err(|e| e.to_string())
}

fn fetch_gz_to(url: &str, part: &Path, dl: &Download) -> Result<(), String> {
    struct Counting<'a, R> {
        inner: R,
        dl: &'a Download,
        got: u64,
    }
    impl<R: Read> Read for Counting<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.dl.cancel.load(Ordering::Relaxed) {
                return Err(std::io::Error::other("cancelled"));
            }
            let n = self.inner.read(buf)?;
            self.got += n as u64;
            self.dl.downloaded.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }
    let resp = ureq::get(url).call().map_err(|e| e.to_string())?;
    let expected = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok());
    let mut src = Counting { inner: resp.into_reader(), dl, got: 0 };
    let mut out = std::io::BufWriter::new(std::fs::File::create(part).map_err(|e| e.to_string())?);
    // The gzip trailer's CRC and length are checked at the end of the stream.
    let mut gz = flate2::read::GzDecoder::new(&mut src);
    std::io::copy(&mut gz, &mut out).map_err(|e| e.to_string())?;
    drop(gz);
    out.flush().map_err(|e| e.to_string())?;
    if expected.is_some_and(|len| len != src.got) {
        return Err(format!("incomplete download ({} bytes)", src.got));
    }
    Ok(())
}

/// Delete a catalog model (and the older whisper.cpp file it may run from).
pub(crate) fn delete_model(m: &ModelInfo) {
    let mut paths: Vec<PathBuf> = model_path(m).into_iter().collect();
    if let (Some(dir), Some(old)) = (models_dir(), m.legacy_file) {
        paths.push(dir.join(old));
    }
    // The VAD only serves TinyASR, so it goes with it.
    if let (Some(dir), Engine::TinyAsr) = (models_dir(), m.engine) {
        paths.push(dir.join(TINYASR_VAD));
    }
    for path in paths {
        unload_if(&path);
        let _ = std::fs::remove_file(path);
    }
}

// --------------------------------------------------------------- inference

/// Whether a GPU (Vulkan) is usable on this PC. Probed once.
/// `HUSH_CPU=1` forces the CPU path (debugging, benchmarks).
pub(crate) fn gpu_available() -> bool {
    static GPU: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *GPU.get_or_init(|| {
        if std::env::var_os("HUSH_CPU").is_some() {
            return false;
        }
        #[cfg(feature = "gpu")]
        {
            init_logging();
            let mut any = false;
            for d in transcribe_cpp::devices() {
                if matches!(d.device_type, DeviceType::Gpu | DeviceType::Igpu) {
                    eprintln!("hush: GPU {} ({}, {} MB)", d.description, d.kind, d.memory_total / 1_048_576);
                    any = true;
                }
            }
            any
        }
        #[cfg(not(feature = "gpu"))]
        false
    })
}

/// Route native logs into the (unset) `log` facade: quiet, like whisper-rs was.
/// `HUSH_NATIVE_LOG=1` keeps transcribe.cpp's own stderr output.
fn init_logging() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("HUSH_NATIVE_LOG").is_none() {
            transcribe_cpp::init_logging();
        }
    });
}

/// The one model kept warm between dictations. Switching models drops the
/// old one first, so only one sits in RAM / VRAM at a time.
struct Loaded {
    path: PathBuf,
    session: Session,
    gpu: bool,
    /// Language codes the model accepts as a hint (empty = none).
    languages: Vec<String>,
    whisper_prompt: bool,
    vocabulary: bool,
    context_prompt: bool,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

fn threads() -> i32 {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    // Linux: leave a core for the UI / X server (2-CPU VMs froze otherwise).
    let cores = if cfg!(target_os = "linux") { cores.saturating_sub(1).max(1) } else { cores };
    cores.min(8) as i32
}

fn load_with(path: &Path, backend: Backend) -> Result<Model, String> {
    let opts = ModelOptions { backend, ..Default::default() };
    Model::load_with(path, &opts).map_err(|e| format!("load model: {e}"))
}

fn load(path: &Path) -> Result<Loaded, String> {
    init_logging();
    // GPU first; any failure there (driver, VRAM) falls back to the CPU.
    let model = if gpu_available() {
        match load_with(path, Backend::Auto) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("hush: GPU load failed ({e}), using CPU");
                load_with(path, Backend::Cpu)?
            }
        }
    } else {
        load_with(path, Backend::Cpu)?
    };
    let gpu = model.device().is_ok_and(|d| matches!(d.device_type, DeviceType::Gpu | DeviceType::Igpu));
    let languages = model.capabilities().map(|c| c.languages).unwrap_or_default();
    let session = model
        .session_with(&SessionOptions { n_threads: threads(), ..Default::default() })
        .map_err(|e| format!("open session: {e}"))?;
    eprintln!("hush: loaded {} ({}) on {}", model.arch(), model.variant(), model.backend());
    Ok(Loaded {
        path: path.to_path_buf(),
        session,
        gpu,
        languages,
        whisper_prompt: model.supports(Feature::InitialPrompt),
        vocabulary: model.supports(Feature::Vocabulary),
        context_prompt: model.supports(Feature::ContextPrompt),
    })
}

/// Make `path` the loaded model. Returns whether it had to load.
fn ensure_loaded(slot: &mut Option<Loaded>, path: &Path) -> Result<bool, String> {
    if slot.as_ref().is_some_and(|l| l.path == path) {
        return Ok(false);
    }
    // Free the old model (ggml or TinyASR) before loading the next one.
    *slot = None;
    tiny::unload();
    *slot = Some(load(path)?);
    Ok(true)
}

fn unload_if(path: &Path) {
    tiny::unload_if(path);
    let mut slot = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|l| l.path == path) {
        *slot = None;
    }
}

/// Free the warm ggml model (TinyASR is about to load).
fn unload_ggml() {
    *LOADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Load the model ahead of the first dictation (no-op if already warm).
pub(crate) fn preload(path: &Path) {
    if is_tinyasr(path) {
        if let Err(e) = tiny::preload(path) {
            eprintln!("hush: preload failed: {e}");
        }
        return;
    }
    let fresh = {
        let mut slot = LOADED.lock().unwrap_or_else(|e| e.into_inner());
        match ensure_loaded(&mut slot, path) {
            Ok(fresh) => fresh,
            Err(e) => {
                eprintln!("hush: preload failed: {e}");
                return;
            }
        }
    };
    if fresh {
        // One pass over silence warms GPU pipelines and buffers, so the
        // first real dictation is fast too.
        let _ = transcribe(path, &[0.0; 17_600], "en", "", &[]);
    }
}

pub(crate) struct Transcript {
    pub text: String,
    pub load_ms: u128,
    pub infer_ms: u128,
    pub gpu: bool,
}

/// Build the run options for one dictation. `prompt` is the dictionary as a
/// plain list (whisper's initial prompt); `words` the same terms for models
/// with a native vocabulary slot.
fn run_options(l: &Loaded, language: &str, prompt: &str, words: &[String]) -> RunOptions {
    let hint = (language != "auto" && l.languages.iter().any(|c| c == language)).then(|| language.to_string());
    let mut opts = RunOptions { language: hint, timestamps: TimestampKind::None, ..Default::default() };
    if l.whisper_prompt {
        opts.family = Some(RunExtension::Whisper(WhisperRunOptions {
            initial_prompt: (!prompt.is_empty()).then(|| prompt.to_string()),
            // Never carry the previous dictation's text into this one.
            condition_on_prev_tokens: Some(false),
            ..Default::default()
        }));
    } else if l.vocabulary && !words.is_empty() {
        opts.vocabulary = words.iter().map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).take(64).collect();
    } else if l.context_prompt && !prompt.is_empty() {
        opts.prompt = Some(prompt.to_string());
    }
    opts
}

/// Text of a run; a truncated or looping decode still returns what it got.
fn text_of(result: Result<transcribe_cpp::Transcript, TcError>) -> Result<String, TcError> {
    match result {
        Ok(t) => Ok(t.text),
        Err(TcError::OutputTruncated { partial: Some(t), .. } | TcError::OutputRepetition { partial: Some(t), .. }) => {
            Ok(t.text)
        }
        Err(e) => Err(e),
    }
}

/// Transcribe 16 kHz mono samples. `language` is "auto" or an ISO code (ignored
/// by models that can't take it); `prompt` / `words` bias spelling.
pub(crate) fn transcribe(
    path: &Path,
    samples: &[f32],
    language: &str,
    prompt: &str,
    words: &[String],
) -> Result<Transcript, String> {
    if is_tinyasr(path) {
        return tiny::transcribe(path, samples, words);
    }
    let t0 = Instant::now();
    let mut slot = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    ensure_loaded(&mut slot, path)?;
    let load_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let l = slot.as_mut().ok_or("model not loaded")?;
    let lang = if is_english_only(path) { "en" } else { language };
    let opts = run_options(l, lang, prompt, words);
    let text = match text_of(l.session.run(samples, &opts)) {
        Ok(text) => text,
        // A request shape this model can't take (language, prompt): retry plain.
        Err(TcError::Unsupported(e) | TcError::InvalidArgument(e)) => {
            eprintln!("hush: retrying without hints ({e})");
            text_of(l.session.run(samples, &RunOptions::default())).map_err(|e| e.to_string())?
        }
        Err(e) => return Err(e.to_string()),
    };
    Ok(Transcript { text: text.trim().to_string(), load_ms, infer_ms: t1.elapsed().as_millis(), gpu: l.gpu })
}

/// TinyASR: Telegram's on-device recognizer (int4 Zipformer, ~120 MB RAM,
/// CPU only). Kept warm like the ggml model, and only one of the two at a time.
mod tiny {
    use super::*;

    struct Warm {
        path: PathBuf,
        models: tinyasr::Models,
    }

    static WARM: Mutex<Option<Warm>> = Mutex::new(None);

    fn lock() -> std::sync::MutexGuard<'static, Option<Warm>> {
        WARM.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn unload() {
        *lock() = None;
    }

    pub(super) fn unload_if(path: &Path) {
        let mut slot = lock();
        if slot.as_ref().is_some_and(|w| w.path == path) {
            *slot = None;
        }
    }

    fn ensure(slot: &mut Option<Warm>, path: &Path) -> Result<(), String> {
        if slot.as_ref().is_some_and(|w| w.path == path) {
            return Ok(());
        }
        *slot = None;
        unload_ggml();
        let vad = path.with_file_name(TINYASR_VAD);
        let mut models = tinyasr::Models::load_file(path, &vad).map_err(|e| format!("load TinyASR: {e}"))?;
        models.set_threads(threads().max(1) as usize);
        eprintln!("hush: loaded TinyASR ({}) on CPU", models.langs().join(", "));
        *slot = Some(Warm { path: path.to_path_buf(), models });
        Ok(())
    }

    pub(super) fn preload(path: &Path) -> Result<(), String> {
        ensure(&mut lock(), path)
    }

    /// Dictionary terms as TinyASR hotwords (context biasing during beam search).
    fn hotwords(words: &[String]) -> Vec<&str> {
        words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()).take(64).collect()
    }

    /// Join recognized words: a space between them unless a word joins on.
    pub(super) fn join_words(words: &[tinyasr::Word]) -> String {
        let mut text = String::new();
        for w in words {
            if !text.is_empty() && !w.join {
                text.push(' ');
            }
            text.push_str(w.text.trim());
        }
        text
    }

    pub(super) fn transcribe(path: &Path, samples: &[f32], words: &[String]) -> Result<Transcript, String> {
        let t0 = Instant::now();
        let mut slot = lock();
        ensure(&mut slot, path)?;
        let load_ms = t0.elapsed().as_millis();
        let t1 = Instant::now();
        let warm = slot.as_ref().ok_or("model not loaded")?;
        let mut run = tinyasr::Transcription::new(&warm.models, "en", tinyasr::DEFAULT_BEAM)?;
        let hot = hotwords(words);
        if !hot.is_empty() {
            run.set_context_phrases(&hot, tinyasr::DEFAULT_CONTEXT_SCORE);
        }
        run.push(samples);
        run.finish();
        let all: Vec<tinyasr::Word> = run.by_ref().flatten().collect();
        Ok(Transcript { text: join_words(&all), load_ms, infer_ms: t1.elapsed().as_millis(), gpu: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_six_models_lightest_first() {
        assert_eq!(MODELS.len(), 6);
        let tiers: Vec<_> = MODELS.iter().map(|m| m.tier).collect();
        assert_eq!(
            tiers,
            [Tier::VeryLight, Tier::VeryLight, Tier::Light, Tier::Balanced, Tier::Heavy, Tier::Heaviest]
        );
        for pair in MODELS.windows(2) {
            assert!(pair[0].bytes < pair[1].bytes, "{} should be smaller than {}", pair[0].id, pair[1].id);
        }
    }

    #[test]
    fn catalog_ids_and_files_are_unique_ggufs() {
        let mut ids: Vec<_> = MODELS.iter().map(|m| m.id).collect();
        let mut files: Vec<_> = MODELS.iter().map(|m| m.file).collect();
        ids.sort();
        ids.dedup();
        files.sort();
        files.dedup();
        assert_eq!(ids.len(), 6);
        assert_eq!(files.len(), 6);
        for m in MODELS.iter().filter(|m| m.engine == Engine::Ggml) {
            assert!(m.file.ends_with("-Q8_0.gguf"), "{}", m.file);
            assert!(m.repo.ends_with("-gguf"), "{}", m.repo);
            assert_ne!(m.id, CUSTOM_ID);
            assert!(m.url().starts_with("https://huggingface.co/handy-computer/"));
            assert!(m.url().ends_with(m.file));
            assert!(m.size_mb() > 400, "{} is a toy-sized model", m.id);
            assert!(!m.name.is_empty() && !m.badge.is_empty() && !m.languages.is_empty());
        }
    }

    #[test]
    fn model_languages_are_picker_choices() {
        let codes: Vec<_> = LANG_CHOICES.iter().map(|(c, _)| *c).collect();
        for m in MODELS {
            assert_eq!(m.langs.first(), Some(&"auto"), "{} must offer auto-detect", m.id);
            assert!(m.langs.contains(&"en"));
            for l in m.langs {
                assert!(codes.contains(l), "{} offers unknown language {l}", m.id);
            }
        }
        // Albanian only where the model knows it.
        let sq: Vec<_> = MODELS.iter().filter(|m| m.langs.contains(&"sq")).map(|m| m.id).collect();
        assert_eq!(sq, ["whisper-turbo"]);
    }

    #[test]
    fn defaults_and_legacy_ids_point_into_the_catalog() {
        assert!(model_info(DEFAULT_GPU).is_some());
        assert!(model_info(DEFAULT_CPU).is_some());
        for id in ["best", "accurate", "large-v3-turbo", "parakeet", "nano"] {
            match legacy_model(id) {
                Legacy::Catalog(new) => assert!(model_info(new).is_some(), "{id} -> {new}"),
                other => panic!("{id}: {other:?}"),
            }
        }
        assert_eq!(legacy_model("best"), Legacy::Catalog("whisper-turbo"));
        assert_eq!(legacy_model("fast"), Legacy::File("ggml-base.en-q5_1.bin"));
        assert_eq!(legacy_model("balanced"), Legacy::File("ggml-small-q5_1.bin"));
        assert_eq!(legacy_model("whatever"), Legacy::Unknown);
        for m in MODELS {
            assert_eq!(legacy_model(m.id), Legacy::Unknown, "catalog ids are not legacy");
        }
    }

    #[test]
    fn tinyasr_is_an_english_cpu_extra_not_a_default() {
        let m = model_info("tinyasr").unwrap();
        assert_eq!(m.engine, Engine::TinyAsr);
        assert_eq!(m.langs, ["auto", "en"]);
        assert_eq!(m.size_mb(), 33);
        assert_eq!(m.url(), "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-ru-uk.tzf.gz");
        assert!(is_tinyasr(Path::new("C:/models/en-ru-uk.tzf")));
        assert!(is_english_only(Path::new("C:/models/en-ru-uk.tzf")));
        assert!(!is_tinyasr(Path::new("C:/models/whisper-large-v3-turbo-Q8_0.gguf")));
        assert_ne!(DEFAULT_GPU, m.id);
        assert_ne!(DEFAULT_CPU, m.id);
        assert_eq!(MODELS.iter().filter(|m| m.engine == Engine::TinyAsr).count(), 1);
    }

    #[test]
    fn tinyasr_words_join_with_spaces_unless_marked() {
        let w = |text: &str, join| tinyasr::Word { text: text.into(), start: 0., end: 0., join };
        assert_eq!(tiny::join_words(&[w("Hello", false), w("world.", false)]), "Hello world.");
        assert_eq!(tiny::join_words(&[w("a", false), w("b", true)]), "ab");
        assert_eq!(tiny::join_words(&[]), "");
    }

    #[test]
    fn whisper_turbo_keeps_the_old_large_v3_turbo_file() {
        let m = model_info("whisper-turbo").unwrap();
        assert_eq!(m.legacy_file, Some("ggml-large-v3-turbo-q5_0.bin"));
        assert!(MODELS.iter().filter(|m| m.legacy_file.is_some()).count() == 1);
    }

    #[test]
    fn detail_reads_tier_badge_languages() {
        let m = model_info("cohere-nano").unwrap();
        assert_eq!(m.detail(), "Very light \u{00b7} Fastest \u{00b7} 14 languages");
        assert_eq!(m.size_mb(), 503);
    }
}
