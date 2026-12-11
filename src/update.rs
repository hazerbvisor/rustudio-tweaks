//! Update notice: on every start, rustudio asks GitHub for the latest
//! release. When it is newer than this build, a small notice at the top
//! right offers it. Update downloads this platform's file, checks it against
//! the release's SHA256SUMS, puts it in place of the running copy and asks
//! for a restart. A build from source (running out of a cargo `target`
//! folder) gets `git pull` instructions instead. Dismissing the notice hides
//! it for 12 hours. `RUSTUDIO_NO_UPDATE_CHECK=1` turns the check off;
//! `RUSTUDIO_UPDATE_URL` points it at another release feed (for testing).

use rustudio_engine::theme;
use egui::{Align2, RichText};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// GitHub's latest release: never a draft or a pre-release, so a stable
/// build is only ever offered stable releases.
const FEED: &str = "https://api.github.com/repos/rustudio-org/rustudio/releases/latest";
/// Android early-release beta manifest hosted on web.rustudio.org.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const ANDROID_FEED: &str = "https://web.rustudio.org/android/latest.json";
const SNOOZE: Duration = Duration::from_secs(12 * 3600);

#[derive(Clone)]
pub struct Release {
    pub version: String,
    pub page: String,
    /// Optional monotonic Android `versionCode` for beta builds of the same version.
    version_code: u64,
    /// Optional short release notes shown in the notice.
    notes: Option<String>,
    /// This platform's download: (file name, URL).
    asset: Option<(String, String)>,
    /// Direct hex SHA-256 (used by Android manifest) or URL to a `SHA256SUMS` file.
    sha256: Option<String>,
    sums: Option<String>,
}

#[derive(Clone)]
enum Stage {
    Checking { manual: bool },
    Current,
    UpToDate(Instant),
    Available(Release),
    Downloading(Release),
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    NeedPermission(Release, PathBuf),
    Installed(Release, Option<PathBuf>),
    Failed(Release, String),
    CheckFailed(String),
}

pub struct Updater {
    stage: Arc<Mutex<Stage>>,
    hidden: bool,
    progress: Arc<Progress>,
}

/// Bytes of the download so far, and its size once the server says.
#[derive(Default)]
struct Progress {
    done: std::sync::atomic::AtomicU64,
    total: std::sync::atomic::AtomicU64,
}

impl Progress {
    fn fraction(&self) -> Option<f32> {
        use std::sync::atomic::Ordering::Relaxed;
        let t = self.total.load(Relaxed);
        (t > 0).then(|| (self.done.load(Relaxed) as f32 / t as f32).min(1.0))
    }
}

fn progress_text(p: &Progress) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    let mb = |b: u64| b as f64 / 1_048_576.0;
    match (p.done.load(Relaxed), p.total.load(Relaxed)) {
        (d, 0) => format!("{:.1} MB", mb(d)),
        (d, t) => format!("{:.1} of {:.1} MB", mb(d), mb(t)),
    }
}

/// Where the newly installed executable is, once an update has been put in
/// place: a restart must start that one, not the renamed old file.
static INSTALLED_EXE: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn installed_exe() -> Option<PathBuf> {
    INSTALLED_EXE.lock().ok()?.clone()
}

pub enum Action {
    None,
    Restart,
}

impl Updater {
    pub fn start() -> Self {
        let stage = Arc::new(Mutex::new(Stage::Checking { manual: false }));
        // RUSTUDIO_NO_UPDATE_CHECK / RUSTUDIO_UI_SHOTS, or the rustudio option.
        let off = cfg!(target_os = "ios") || !rustudio_core::rustudio_settings::update_check();
        if off {
            *stage.lock().unwrap() = Stage::Current;
        } else {
            spawn_check(stage.clone(), false);
        }
        Updater { stage, hidden: snoozed(), progress: Arc::default() }
    }

    /// Manually checks for an update right now, clearing any active snooze and
    /// displaying checking / up-to-date / error feedback.
    pub fn check_now(&mut self) {
        if cfg!(target_os = "ios") {
            return;
        }
        self.hidden = false;
        let _ = std::fs::remove_file(snooze_file());
        let cur = self.stage.lock().unwrap().clone();
        if matches!(cur, Stage::Downloading(_) | Stage::Checking { manual: true }) {
            return;
        }
        *self.stage.lock().unwrap() = Stage::Checking { manual: true };
        spawn_check(self.stage.clone(), true);
    }

    /// The notice, if there is something to show. Call once per frame.
    pub fn show(&mut self, ctx: &egui::Context) -> Action {
        let stage = self.stage.lock().unwrap().clone();
        match &stage {
            Stage::Checking { manual: false } | Stage::Current => return Action::None,
            Stage::Checking { manual: true } => ctx.request_repaint_after(Duration::from_millis(120)),
            Stage::UpToDate(at) => {
                if at.elapsed() >= Duration::from_secs(4) {
                    *self.stage.lock().unwrap() = Stage::Current;
                    return Action::None;
                }
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            Stage::Available(_) if self.hidden => return Action::None,
            Stage::Downloading(_) => ctx.request_repaint_after(Duration::from_millis(100)),
            _ => {}
        }
        let mut action = Action::None;
        let mut close = false;
        let ours = env!("CARGO_PKG_VERSION");
        let screen = ctx.content_rect();
        let touch = rustudio_core::rustudio_settings::touch_device() || cfg!(target_os = "android");
        let portrait = screen.height() > screen.width();
        let width = if touch {
            (screen.width() - 24.0).clamp(260.0, 340.0)
        } else {
            320.0
        };
        let insets = if touch {
            crate::android_bridge::safe_insets_for(ctx)
        } else {
            [0.0; 4]
        };
        let top_y = if touch {
            insets[1] + 54.0
        } else {
            66.0
        };
        let (anchor, offset) = if touch && portrait {
            (Align2::CENTER_TOP, [0.0, top_y])
        } else {
            (Align2::RIGHT_TOP, [-(12.0 + insets[2]), top_y])
        };
        egui::Area::new(egui::Id::new("update notice"))
            .anchor(anchor, offset)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let stripe = match &stage {
                    Stage::Failed(..) | Stage::CheckFailed(_) => theme::error(),
                    Stage::UpToDate(_) => theme::success(),
                    _ => theme::accent(),
                };
                let frame = egui::Frame::new()
                    .fill(theme::panel_dark())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(6)
                    .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: egui::Color32::from_black_alpha(110) })
                    .inner_margin(egui::Margin { left: 16, right: 12, top: 12, bottom: 12 })
                    .show(ui, |ui| {
                        ui.set_width(width - 28.0);
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                        // Header: logo, title and subtitle, close.
                        let (title, subtitle) = match &stage {
                            Stage::Checking { .. } => ("Checking for updates…".to_string(), format!("Current version {ours}")),
                            Stage::UpToDate(_) => ("You're up to date".to_string(), format!("Rustudio {ours} is the latest build.")),
                            Stage::Available(r) => {
                                let sub = if r.version_code > 0 && r.version == ours {
                                    format!("{ours} (build {})", r.version_code)
                                } else {
                                    format!("{ours}  →  {}", r.version)
                                };
                                ("Update available".to_string(), sub)
                            }
                            Stage::Downloading(r) => (format!("Downloading {}", r.version), progress_text(&self.progress)),
                            Stage::NeedPermission(r, _) => (
                                format!("Permission needed ({})", r.version),
                                "Allow 'Install unknown apps' in Android Settings.".to_string(),
                            ),
                            Stage::Installed(r, _) => (
                                "Update ready".to_string(),
                                if cfg!(target_os = "android") {
                                    format!("Confirm Android's prompt to install {}.", r.version)
                                } else {
                                    format!("{} starts when rustudio restarts.", r.version)
                                },
                            ),
                            Stage::Failed(..) => ("Update failed".to_string(), "Nothing was changed.".to_string()),
                            Stage::CheckFailed(_) => ("Update check failed".to_string(), "Could not reach update server.".to_string()),
                            Stage::Current => unreachable!(),
                        };
                        ui.horizontal(|ui| {
                            crate::icons::logo(ui, 30.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                let color = if matches!(stage, Stage::Failed(..) | Stage::CheckFailed(_)) {
                                    theme::error()
                                } else {
                                    theme::text()
                                };
                                ui.label(RichText::new(title).size(14.0).strong().color(color));
                                ui.label(RichText::new(subtitle).size(12.0).color(theme::text_dim()));
                            });
                            if !matches!(stage, Stage::Downloading(_) | Stage::Checking { .. }) {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                    let x = ui.add(egui::Button::new(rustudio_engine::ti::text("x", 12.0).color(theme::text_dim())).frame(false));
                                    let tip = if matches!(stage, Stage::Available(_)) { "Hide for 12 hours" } else { "Close" };
                                    if x.on_hover_text(tip).clicked() {
                                        close = true;
                                    }
                                });
                            }
                        });
                        // Body.
                        match &stage {
                            Stage::Checking { .. } => {
                                ui.add_space(6.0);
                                ui.add(egui::ProgressBar::new(0.0).desired_height(4.0).fill(theme::accent()).corner_radius(2).animate(true));
                            }
                            Stage::Downloading(_) => {
                                ui.add_space(6.0);
                                let f = self.progress.fraction();
                                let bar = egui::ProgressBar::new(f.unwrap_or(0.0)).desired_height(4.0).fill(theme::accent()).corner_radius(2);
                                ui.add(if f.is_none() { bar.animate(true) } else { bar });
                            }
                            Stage::NeedPermission(_, _) => {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("Once 'Allow from this source' is enabled, return here and tap Install.")
                                        .size(12.0)
                                        .color(theme::text_dim()),
                                );
                            }
                            Stage::Failed(_, e) | Stage::CheckFailed(e) => {
                                ui.add_space(4.0);
                                ui.label(RichText::new(e).size(12.0).color(theme::text()));
                            }
                            Stage::Available(_) if source_build() => {
                                ui.add_space(4.0);
                                ui.label(RichText::new("This copy was built from source. Update it with:").size(12.0).color(theme::text_dim()));
                                egui::Frame::new().fill(theme::bg()).corner_radius(3).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new("git pull && cargo build --release").monospace().size(12.0).color(theme::text()));
                                });
                            }
                            Stage::Available(r) if r.asset.is_none() => {
                                ui.add_space(4.0);
                                ui.label(RichText::new("There's no download for this platform yet.").size(12.0).color(theme::text_dim()));
                            }
                            Stage::Available(r) => {
                                if let Some(notes) = r.notes.as_deref().filter(|s| !s.trim().is_empty()) {
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(notes).size(12.0).color(theme::text_dim()));
                                }
                            }
                            _ => {}
                        }
                        // Buttons, right-aligned.
                        if !matches!(stage, Stage::Downloading(_) | Stage::Checking { .. } | Stage::UpToDate(_)) {
                            ui.add_space(8.0);
                            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let primary = |text: &str| egui::Button::new(RichText::new(text).color(theme::text_on(theme::accent()))).fill(theme::accent()).min_size(egui::vec2(84.0, 26.0));
                                let secondary = |text: &str| egui::Button::new(RichText::new(text).color(theme::text())).fill(egui::Color32::TRANSPARENT).min_size(egui::vec2(0.0, 26.0));
                                match &stage {
                                    Stage::Available(r) => {
                                        if !source_build() && r.asset.is_some() && ui.add(primary("Update")).clicked() {
                                            self.install(r.clone());
                                        }
                                        if !r.page.is_empty() && !cfg!(target_os = "android") && ui.add(secondary("What's new")).clicked() {
                                            ctx.open_url(egui::OpenUrl::new_tab(&r.page));
                                        }
                                        if cfg!(target_os = "android") && ui.add(secondary("Later")).clicked() {
                                            close = true;
                                        }
                                    }
                                    Stage::NeedPermission(r, apk_path) => {
                                        if ui.add(primary("Install")).clicked() {
                                            self.retry_android_install(r.clone(), apk_path.clone());
                                        }
                                        if ui.add(secondary("Cancel")).clicked() {
                                            close = true;
                                        }
                                    }
                                    Stage::Installed(r, apk_path) => {
                                        if cfg!(target_os = "android") {
                                            if let Some(p) = apk_path {
                                                if ui.add(primary("Install again")).clicked() {
                                                    self.retry_android_install(r.clone(), p.clone());
                                                }
                                            }
                                            if ui.add(secondary("Close")).clicked() {
                                                close = true;
                                            }
                                        } else {
                                            if ui.add(primary("Restart now")).clicked() {
                                                action = Action::Restart;
                                            }
                                            if ui.add(secondary("Later")).clicked() {
                                                close = true;
                                            }
                                        }
                                    }
                                    Stage::Failed(r, _) => {
                                        if cfg!(target_os = "android") {
                                            if ui.add(primary("Retry")).clicked() {
                                                self.install(r.clone());
                                            }
                                        } else if ui.add(primary("Download page")).clicked() {
                                            ctx.open_url(egui::OpenUrl::new_tab(&r.page));
                                        }
                                    }
                                    Stage::CheckFailed(_) => {
                                        if ui.add(primary("Retry")).clicked() {
                                            self.check_now();
                                        }
                                    }
                                    _ => {}
                                }
                            });
                        }
                    });
                // Accent stripe down the left edge.
                let r = frame.response.rect;
                let stripe_rect = egui::Rect::from_min_max(r.min + egui::vec2(1.0, 1.0), egui::pos2(r.min.x + 4.0, r.max.y - 1.0));
                ui.painter().rect_filled(stripe_rect, egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 }, stripe);
            });
        if close {
            match stage {
                Stage::Available(_) => {
                    self.hidden = true;
                    snooze();
                }
                _ => *self.stage.lock().unwrap() = Stage::Current,
            }
        }
        action
    }

    fn install(&self, r: Release) {
        *self.stage.lock().unwrap() = Stage::Downloading(r.clone());
        let s = self.stage.clone();
        let progress = self.progress.clone();
        std::thread::Builder::new()
            .name("update install".into())
            .spawn(move || {
                #[cfg(target_os = "android")]
                {
                    let next = match download_android_apk(&r, &progress) {
                        Ok(apk_path) => match rustudio_core::android_ffi::install_apk(&apk_path) {
                            Ok(()) => Stage::Installed(r, Some(apk_path)),
                            Err(e) if e == "PERMISSION_REQUIRED" => Stage::NeedPermission(r, apk_path),
                            Err(e) => Stage::Failed(r, e),
                        },
                        Err(e) => Stage::Failed(r, e),
                    };
                    *s.lock().unwrap() = next;
                }
                #[cfg(not(target_os = "android"))]
                {
                    let next = match install(&r, &progress) {
                        Ok(exe) => {
                            *INSTALLED_EXE.lock().unwrap() = Some(exe);
                            Stage::Installed(r, None)
                        }
                        Err(e) => Stage::Failed(r, e),
                    };
                    *s.lock().unwrap() = next;
                }
            })
            .ok();
    }

    fn retry_android_install(&self, r: Release, apk_path: PathBuf) {
        #[cfg(target_os = "android")]
        {
            let s = self.stage.clone();
            std::thread::Builder::new()
                .name("update apk install".into())
                .spawn(move || {
                    let next = match rustudio_core::android_ffi::install_apk(&apk_path) {
                        Ok(()) => Stage::Installed(r, Some(apk_path)),
                        Err(e) if e == "PERMISSION_REQUIRED" => Stage::NeedPermission(r, apk_path),
                        Err(e) => Stage::Failed(r, e),
                    };
                    *s.lock().unwrap() = next;
                })
                .ok();
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (r, apk_path);
        }
    }
}

fn spawn_check(stage: Arc<Mutex<Stage>>, manual: bool) {
    std::thread::Builder::new()
        .name("update check".into())
        .spawn(move || {
            remove_leftovers();
            let next = match check() {
                Ok(Some(r)) => Stage::Available(r),
                Ok(None) => {
                    if manual {
                        Stage::UpToDate(Instant::now())
                    } else {
                        Stage::Current
                    }
                }
                Err(e) => {
                    log::warn!("update check: {e}");
                    if manual {
                        Stage::CheckFailed(e)
                    } else {
                        Stage::Current
                    }
                }
            };
            *stage.lock().unwrap() = next;
        })
        .ok();
}

fn agent() -> ureq::Agent {
    rustudio_account::http::agent_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(600)))
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build(),
    )
}

fn get(url: &str) -> Result<Vec<u8>, String> {
    let mut resp = agent().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    resp.body_mut().with_config().limit(1 << 30).read_to_vec().map_err(|e| format!("{url}: {e}"))
}

/// `get`, counting bytes into `progress` as they arrive.
fn download(url: &str, progress: &Progress) -> Result<Vec<u8>, String> {
    use std::io::Read;
    use std::sync::atomic::Ordering::Relaxed;
    let mut resp = agent().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let total = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(0);
    progress.total.store(total, Relaxed);
    progress.done.store(0, Relaxed);
    let mut reader = resp.body_mut().with_config().limit(1 << 30).reader();
    let mut out = Vec::with_capacity(total as usize);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("{url}: {e}"))?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        progress.done.store(out.len() as u64, Relaxed);
    }
    Ok(out)
}

/// A release version that orders like semver for the tags rustudio uses:
/// `0.3.3-alpha.1 < 0.3.3-beta.1 < 0.3.3-rc.1 < 0.3.3`. A pre-release
/// sorts below its own release, so someone on an alpha is offered the
/// stable version once it is out. Build metadata (`+...`) is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    core: [u64; 3],
    /// (stage, number): alpha 0, beta 1, rc 2, unknown tags 0; a stable
    /// release is (3, 0), above every pre-release of the same core.
    pre: (u8, u64),
}

fn version_of(tag: &str) -> Option<Version> {
    let tag = tag.trim().trim_start_matches('v');
    let tag = tag.split('+').next()?;
    let (core, pre) = match tag.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (tag, None),
    };
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let core = [it.next()??, it.next()??, it.next()??];
    if it.next().is_some() {
        return None;
    }
    let pre = match pre {
        None => (3, 0),
        Some(pre) => {
            let pre = pre.to_ascii_lowercase();
            let name = pre.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
            let number = pre[name.len()..].trim_start_matches('.').split('.').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let stage = match name {
                "beta" => 1,
                "rc" => 2,
                _ => 0,
            };
            (stage, number)
        }
    };
    Some(Version { core, pre })
}

fn asset_suffix() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("macos-universal.zip")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x64.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("linux-aarch64.tar.gz")
    } else {
        None
    }
}

fn check() -> Result<Option<Release>, String> {
    #[cfg(target_os = "android")]
    {
        return check_android();
    }
    #[cfg(not(target_os = "android"))]
    {
        let url = std::env::var("RUSTUDIO_UPDATE_URL").unwrap_or_else(|_| FEED.into());
        let feed: serde_json::Value = serde_json::from_slice(&get(&url)?).map_err(|e| format!("{url}: {e}"))?;
        let tag = feed["tag_name"].as_str().ok_or("release without tag_name")?;
        let (Some(latest), Some(ours)) = (version_of(tag), version_of(env!("CARGO_PKG_VERSION"))) else {
            return Err(format!("can't compare versions {tag} and {}", env!("CARGO_PKG_VERSION")));
        };
        // A feed that does list a pre-release (RUSTUDIO_UPDATE_URL) offers it
        // only to someone already on a pre-release.
        let stable = ours.pre == (3, 0);
        if latest <= ours || (stable && feed["prerelease"].as_bool() == Some(true)) {
            return Ok(None);
        }
        let assets: Vec<(String, String)> = feed["assets"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| Some((x["name"].as_str()?.to_string(), x["browser_download_url"].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let asset = asset_suffix().and_then(|suf| assets.iter().find(|(n, _)| n.ends_with(suf)).cloned());
        let sums = assets.iter().find(|(n, _)| n == "SHA256SUMS").map(|(_, u)| u.clone());
        Ok(Some(Release {
            version: tag.trim_start_matches('v').to_string(),
            page: feed["html_url"].as_str().unwrap_or("https://github.com/rustudio-org/rustudio/releases").to_string(),
            version_code: 0,
            notes: None,
            asset,
            sha256: None,
            sums,
        }))
    }
}

#[cfg(target_os = "android")]
fn check_android() -> Result<Option<Release>, String> {
    let url = std::env::var("RUSTUDIO_UPDATE_URL").unwrap_or_else(|_| ANDROID_FEED.into());
    let feed: serde_json::Value = serde_json::from_slice(&get(&url)?).map_err(|e| format!("{url}: {e}"))?;
    let remote_ver_str = feed["version"].as_str().ok_or("manifest missing version")?;
    let remote_code = feed["version_code"].as_u64().unwrap_or(0);
    let local_ver_str = env!("CARGO_PKG_VERSION");
    let local_code = rustudio_core::android_ffi::app_version_code();
    let (Some(latest), Some(ours)) = (version_of(remote_ver_str), version_of(local_ver_str)) else {
        return Err(format!("can't compare versions {remote_ver_str} and {local_ver_str}"));
    };
    let newer = if latest != ours {
        latest > ours
    } else {
        remote_code > local_code
    };
    if !newer {
        return Ok(None);
    }
    let abi = rustudio_core::android_ffi::primary_abi();
    let apks = &feed["apks"];
    let entry = apks
        .get(&abi)
        .or_else(|| apks.get("universal"))
        .or_else(|| (abi == "arm64-v8a").then(|| apks.get("arm64-v8a")).flatten());
    let (asset, sha256) = match entry {
        Some(e) => {
            let name = e["name"].as_str().unwrap_or("rustudio-update.apk").to_string();
            let dl_url = e["url"].as_str().map(str::to_string);
            let sum = e["sha256"].as_str().map(|s| s.trim().to_ascii_lowercase());
            (dl_url.map(|u| (name, u)), sum)
        }
        None => (None, None),
    };
    Ok(Some(Release {
        version: remote_ver_str.trim_start_matches('v').to_string(),
        page: feed["page"].as_str().unwrap_or("").to_string(),
        version_code: remote_code,
        notes: feed["notes"].as_str().map(str::to_string),
        asset,
        sha256,
        sums: None,
    }))
}

#[cfg(target_os = "android")]
fn download_android_apk(r: &Release, progress: &Progress) -> Result<PathBuf, String> {
    let (name, url) = r.asset.clone().ok_or("no APK for this device architecture")?;
    let want = r
        .sha256
        .clone()
        .filter(|s| s.len() == 64)
        .ok_or("update manifest is missing a valid SHA-256 checksum")?;
    let data = download(&url, progress)?;
    let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!("{name}: checksum mismatch, nothing was installed"));
    }
    let dir = rustudio_core::paths::cache().join("updates");
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't create update cache dir: {e}"))?;
    let safe_name = name.replace(['/', '\\'], "_");
    let path = dir.join(safe_name);
    std::fs::write(&path, &data).map_err(|e| format!("can't write APK to cache: {e}"))?;
    Ok(path)
}

/// Running out of a cargo `target/{debug,release}` folder: built from source.
fn source_build() -> bool {
    if cfg!(target_os = "android") {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let parts: Vec<_> = exe.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
    parts.windows(2).any(|w| w[0] == "target" && (w[1] == "release" || w[1] == "debug"))
}

fn snooze_file() -> PathBuf {
    rustudio_core::paths::config().join("rustudio").join("update-dismissed")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn snoozed() -> bool {
    std::fs::read_to_string(snooze_file())
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .is_some_and(|t| now() < t + SNOOZE.as_secs())
}

fn snooze() {
    let f = snooze_file();
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(f, now().to_string());
}

/// The folder whose contents an update replaces: the `.app` bundle on macOS,
/// else the executable's folder.
fn install_root() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).map_err(|e| format!("can't find rustudio's own file: {e}"))?;
    if cfg!(target_os = "macos") {
        exe.ancestors()
            .find(|p| p.extension().is_some_and(|x| x == "app"))
            .map(Path::to_path_buf)
            .ok_or_else(|| "rustudio isn't running from an .app bundle".into())
    } else {
        exe.parent().map(Path::to_path_buf).ok_or_else(|| "rustudio's folder is unknown".into())
    }
}

/// Old copies an earlier update renamed out of the way.
fn remove_leftovers() {
    #[cfg(target_os = "android")]
    {
        let dir = rustudio_core::paths::cache().join("updates");
        let _ = std::fs::remove_dir_all(dir);
        return;
    }
    #[cfg(not(target_os = "android"))]
    {
        let Ok(root) = install_root() else { return };
        if cfg!(target_os = "macos") {
            let _ = std::fs::remove_dir_all(root.with_extension("app.old"));
        } else if let Ok(dir) = std::fs::read_dir(&root) {
            for e in dir.flatten() {
                if e.file_name().to_string_lossy().ends_with(".update-old") {
                    let path = e.path();
                    if path.is_dir() {
                        let _ = std::fs::remove_dir_all(path);
                    } else {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
fn install(r: &Release, progress: &Progress) -> Result<PathBuf, String> {
    let (name, url) = r.asset.clone().ok_or("no download for this platform")?;
    let root = install_root()?;
    let data = download(&url, progress)?;
    let sums_url = r.sums.clone().ok_or("the release has no SHA256SUMS")?;
    let sums = String::from_utf8_lossy(&get(&sums_url)?).to_string();
    let want = sums
        .lines()
        .find_map(|l| {
            let mut it = l.split_whitespace();
            let (h, f) = (it.next()?, it.next()?);
            (f.trim_start_matches('*') == name).then(|| h.to_ascii_lowercase())
        })
        .ok_or_else(|| format!("{name} isn't in SHA256SUMS"))?;
    let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!("{name}: checksum mismatch, nothing was changed"));
    }
    // Unpack next to the install so the final renames stay on one disk.
    let stage = root.parent().ok_or("no folder above the install")?.join(format!(".rustudio-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("can't write next to {}: {e}", root.display()))?;
    let result = unpack_and_swap(&data, &name, &stage, &root);
    let _ = std::fs::remove_dir_all(&stage);
    result
}

fn unpack_and_swap(data: &[u8], name: &str, stage: &Path, root: &Path) -> Result<PathBuf, String> {
    let archive = stage.join(name);
    std::fs::write(&archive, data).map_err(|e| e.to_string())?;
    let out = stage.join("out");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let status = if cfg!(target_os = "macos") {
        std::process::Command::new("ditto").arg("-x").arg("-k").arg(&archive).arg(&out).status()
    } else {
        // Windows 10+ ships bsdtar as tar.exe, which reads zip too.
        std::process::Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(&out).status()
    };
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(format!("unpacking {name} failed ({s})")),
        Err(e) => return Err(format!("can't run the unpacker: {e}")),
    }
    if cfg!(target_os = "macos") {
        let new_app = out.join("rustudio.app");
        if !new_app.is_dir() {
            return Err(format!("{name} has no rustudio.app"));
        }
        let old = root.with_extension("app.old");
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(root, &old).map_err(|e| format!("can't move {}: {e}", root.display()))?;
        if let Err(e) = std::fs::rename(&new_app, root) {
            let _ = std::fs::rename(&old, root);
            return Err(format!("can't put the new app in place: {e}"));
        }
        return Ok(root.join("Contents/MacOS/rustudio"));
    }
    // Linux / Windows: one folder holding the executable and its data files.
    let folder = std::fs::read_dir(&out)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .ok_or_else(|| format!("{name} has no folder inside"))?;
    let exe_name = if cfg!(windows) { "rustudio.exe" } else { "rustudio" };
    if !folder.join(exe_name).is_file() {
        return Err(format!("{name} has no {exe_name}"));
    }
    for file in [exe_name, "api-dump.json"] {
        let src = folder.join(file);
        let dst = root.join(file);
        if !src.is_file() {
            continue;
        }
        let tmp = root.join(format!("{file}.update-new"));
        std::fs::copy(&src, &tmp).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
        if dst.exists() {
            // A running executable can be renamed (Windows too), not overwritten.
            std::fs::rename(&dst, root.join(format!("{file}.update-old"))).map_err(|e| format!("can't move {}: {e}", dst.display()))?;
        }
        std::fs::rename(&tmp, &dst).map_err(|e| format!("can't put {} in place: {e}", dst.display()))?;
    }
    let src_plugins = folder.join("plugins");
    if src_plugins.is_dir() {
        let dst = root.join("plugins");
        let tmp = root.join("plugins.update-new");
        let old = root.join("plugins.update-old");
        let _ = std::fs::remove_dir_all(&tmp);
        copy_dir_all(&src_plugins, &tmp)
            .map_err(|e| format!("can't copy plugins to {}: {e}", tmp.display()))?;
        let had_old = dst.exists();
        if had_old {
            let _ = std::fs::remove_dir_all(&old);
            std::fs::rename(&dst, &old)
                .map_err(|e| format!("can't move {}: {e}", dst.display()))?;
        }
        if let Err(e) = std::fs::rename(&tmp, &dst) {
            if had_old {
                let _ = std::fs::rename(&old, &dst);
            }
            return Err(format!("can't put {} in place: {e}", dst.display()));
        }
    }
    Ok(root.join(exe_name))
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_all(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        let core = |v: &str| version_of(v).map(|v| v.core);
        assert_eq!(core("v0.1.0"), Some([0, 1, 0]));
        assert_eq!(core("0.10.2"), Some([0, 10, 2]));
        assert_eq!(core("v1.2.3-rc1"), Some([1, 2, 3]));
        assert!(version_of("v0.2.0") > version_of("v0.1.9"));
        assert!(version_of("v0.10.0") > version_of("v0.9.0"));
        assert_eq!(version_of("latest"), None);
        assert_eq!(version_of("0.1"), None);
    }

    #[test]
    fn pre_releases_compare() {
        let v = |s: &str| version_of(s).unwrap();
        assert_eq!(v("0.3.3-alpha.1").core, [0, 3, 3]);
        // A pre-release sorts below its own release and above the last one.
        assert!(v("v0.3.3-alpha.1") < v("v0.3.3"));
        assert!(v("v0.3.3-alpha.1") > v("v0.3.2"));
        assert!(v("v0.3.3-alpha.1") < v("v0.3.3-alpha.2"));
        assert!(v("v0.3.3-alpha.2") < v("v0.3.3-beta.1"));
        assert!(v("v0.3.3-beta.1") < v("v0.3.3-rc.1"));
        assert!(v("v0.3.3-rc.1") < v("v0.3.3"));
        assert!(v("v0.3.3-alpha.10") > v("v0.3.3-alpha.9"));
        assert_eq!(v("v1.2.3-rc1"), v("v1.2.3-rc.1"));
        assert_eq!(v("0.3.3+build.5"), v("0.3.3"));
        // Someone on the alpha is offered the stable release (the feed's
        // releases/latest never lists pre-releases); a stable user is not
        // offered an older alpha.
        assert!(v("v0.3.3") > v("0.3.3-alpha.1"));
        assert!(v("v0.4.0") > v("0.3.3-alpha.1"));
        assert!(v("v0.3.2") <= v("0.3.2"));
        // This build's own version parses, whatever its suffix.
        assert!(version_of(env!("CARGO_PKG_VERSION")).is_some());
    }
}
