//! Update check against the latest GitHub release. Runs once on launch and
//! from Settings / the tray; results show in the update wizard.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use gpui::{App, Global, Timer};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/ijon007/hush-voice/releases/latest";

#[derive(Clone)]
pub(crate) struct Release {
    pub version: String,
    /// Release page (fallback when the installer can't be fetched).
    pub url: String,
    /// Direct download of the Hush-Setup-*.exe asset, when attached.
    pub installer: Option<String>,
    /// Release notes (GitHub markdown).
    pub notes: String,
    /// Installer size in bytes, when GitHub reports it.
    pub size: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Idle,
    Checking,
    UpToDate,
    Failed,
}

pub(crate) struct Updates {
    pub status: Status,
    /// Set only when the latest release is newer than this build.
    pub available: Option<Release>,
    /// Installer download in flight.
    pub downloading: bool,
    /// Installer downloaded and launched; Hush is about to quit.
    pub installing: bool,
    /// Last download / launch failure, shown by the wizard.
    pub error: Option<String>,
    /// Download progress in permille (0 when the size is unknown).
    pub progress: Arc<AtomicU32>,
    /// Bytes downloaded / expected (0 when unknown).
    pub done_bytes: Arc<AtomicU64>,
    pub total_bytes: Arc<AtomicU64>,
}

impl Updates {
    pub(crate) fn bytes(&self) -> (u64, u64) {
        (self.done_bytes.load(Ordering::Relaxed), self.total_bytes.load(Ordering::Relaxed))
    }
}

impl Global for Updates {}

/// `delay` postpones the launch check (login: the network may not be up yet).
/// A newer release found by this automatic check opens the update wizard.
pub(crate) fn init(cx: &mut App, delay: Duration) {
    cx.set_global(Updates {
        status: Status::Idle,
        available: None,
        downloading: false,
        installing: false,
        error: None,
        progress: Arc::new(AtomicU32::new(0)),
        done_bytes: Arc::new(AtomicU64::new(0)),
        total_bytes: Arc::new(AtomicU64::new(0)),
    });
    // Debug builds: HUSH_FAKE_UPDATE=0.2.0 pretends that release exists.
    #[cfg(debug_assertions)]
    if let Ok(version) = std::env::var("HUSH_FAKE_UPDATE") {
        cx.global_mut::<Updates>().available = Some(Release {
            version: version.trim_start_matches('v').to_string(),
            url: "https://github.com/ijon007/hush-voice/releases/latest".into(),
            installer: None,
            notes: String::new(),
            size: None,
        });
        return;
    }
    cx.spawn(async move |cx| {
        Timer::after(delay).await;
        let _ = cx.update(|cx| run_check(cx, true));
    })
    .detach();
}

/// Standalone previews: an empty state, no network.
pub(crate) fn init_preview(cx: &mut App) {
    cx.set_global(Updates {
        status: Status::Idle,
        available: None,
        downloading: false,
        installing: false,
        error: None,
        progress: Arc::new(AtomicU32::new(0)),
        done_bytes: Arc::new(AtomicU64::new(0)),
        total_bytes: Arc::new(AtomicU64::new(0)),
    });
}

pub(crate) fn updates(cx: &App) -> &Updates {
    cx.global::<Updates>()
}

/// Manual check (Settings, tray, wizard "Try again").
pub(crate) fn check(cx: &mut App) {
    run_check(cx, false);
}

fn run_check(cx: &mut App, automatic: bool) {
    if cx.global::<Updates>().status == Status::Checking {
        return;
    }
    {
        let u = cx.global_mut::<Updates>();
        u.status = Status::Checking;
        u.error = None;
    }
    cx.refresh_windows();
    let task = cx.background_executor().spawn(async { fetch_latest() });
    cx.spawn(async move |cx| {
        let latest = task.await;
        let _ = cx.update(|cx| {
            let u = cx.global_mut::<Updates>();
            let mut offer = None;
            match latest {
                Some(r) if is_newer(&r.version, VERSION) => {
                    offer = Some(r.version.clone());
                    u.available = Some(r);
                    u.status = Status::Idle;
                }
                Some(_) => {
                    u.available = None;
                    u.status = Status::UpToDate;
                }
                None => u.status = Status::Failed,
            }
            if automatic && let Some(v) = offer {
                crate::update_wizard::offer(cx, &v);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

fn fetch_latest() -> Option<Release> {
    let body = ureq::get(LATEST)
        .set("User-Agent", concat!("hush-voice/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(8))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let tag = json["tag_name"].as_str()?;
    let url = json["html_url"].as_str()?;
    let asset = json["assets"].as_array().and_then(|assets| {
        assets.iter().find(|a| {
            a["name"].as_str().is_some_and(|n| n.starts_with("Hush-Setup-") && n.ends_with(".exe"))
        })
    });
    Some(Release {
        version: tag.trim_start_matches('v').to_string(),
        url: url.to_string(),
        installer: asset.and_then(|a| a["browser_download_url"].as_str().map(str::to_string)),
        notes: json["body"].as_str().unwrap_or("").to_string(),
        size: asset.and_then(|a| a["size"].as_u64()),
    })
}

/// Download the installer to %TEMP%, run it in update mode and quit. On
/// failure the wizard shows the error with "Try again".
pub(crate) fn install(cx: &mut App) {
    let u = cx.global::<Updates>();
    let Some(release) = u.available.clone() else { return };
    if u.downloading || u.installing {
        return;
    }
    // Linux: no self-installer yet; the release page has the packages.
    let installer = if cfg!(windows) { release.installer.clone() } else { None };
    let Some(asset) = installer else {
        cx.open_url(&release.url);
        return;
    };
    let (progress, done, total) = (u.progress.clone(), u.done_bytes.clone(), u.total_bytes.clone());
    progress.store(0, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);
    total.store(release.size.unwrap_or(0), Ordering::Relaxed);
    {
        let u = cx.global_mut::<Updates>();
        u.downloading = true;
        u.error = None;
    }
    cx.refresh_windows();
    let task = cx.background_executor().spawn(async move { download(&asset, &progress, &done, &total) });
    // Repaint the progress while the download runs.
    cx.spawn(async move |cx| {
        loop {
            Timer::after(Duration::from_millis(150)).await;
            let running = cx
                .update(|cx| {
                    cx.refresh_windows();
                    cx.global::<Updates>().downloading
                })
                .unwrap_or(false);
            if !running {
                break;
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let file = task.await;
        let launched = cx
            .update(|cx| {
                let launched = file.as_ref().is_some_and(|path| {
                    std::process::Command::new(path).arg(crate::installer::UPDATE_FLAG).spawn().is_ok()
                });
                let u = cx.global_mut::<Updates>();
                u.downloading = false;
                if launched {
                    u.installing = true;
                } else {
                    u.error = Some(if file.is_some() {
                        "The installer couldn't start. Try again, or get it from the release page.".into()
                    } else {
                        "The download was interrupted. Check your connection and try again.".into()
                    });
                }
                cx.refresh_windows();
                launched
            })
            .unwrap_or(false);
        if launched {
            // Let "Restarting…" show, then step aside for the installer.
            Timer::after(Duration::from_millis(1200)).await;
            let _ = cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

fn download(url: &str, progress: &AtomicU32, done_bytes: &AtomicU64, total_bytes: &AtomicU64) -> Option<PathBuf> {
    let name = url.rsplit('/').next().filter(|n| n.ends_with(".exe")).unwrap_or("Hush-Setup.exe");
    let path = std::env::temp_dir().join(name);
    let part = path.with_extension("part");
    let resp = ureq::get(url)
        .set("User-Agent", concat!("hush-voice/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(600))
        .call()
        .ok()?;
    let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if total > 0 {
        total_bytes.store(total, Ordering::Relaxed);
    }
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&part).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done: u64 = 0;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                let _ = std::fs::remove_file(&part);
                return None;
            }
        };
        if file.write_all(&buf[..n]).is_err() {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        done += n as u64;
        done_bytes.store(done, Ordering::Relaxed);
        if total > 0 {
            progress.store((done * 1000 / total).min(1000) as u32, Ordering::Relaxed);
        }
    }
    drop(file);
    if total > 0 && done != total {
        let _ = std::fs::remove_file(&part);
        return None;
    }
    let _ = std::fs::remove_file(&path);
    std::fs::rename(&part, &path).ok()?;
    Some(path)
}

/// "1.10.0" > "1.9.3"; pre-release suffixes ("-beta") are ignored.
pub(crate) fn is_newer(candidate: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        let core = v.trim().trim_start_matches('v').split(['-', '+']).next().unwrap_or("");
        core.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    let (mut a, mut b) = (parts(candidate), parts(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v1.10.0", "1.9.3"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0-beta", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }
}
