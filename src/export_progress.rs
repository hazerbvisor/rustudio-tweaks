//! Native editor export jobs. The DOM snapshot preserves instance references;
//! no live document, VM or GPU state is handed to the worker.
use std::{cell::RefCell, fs::{self, OpenOptions}, io::{self, Write}, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}, mpsc}, time::{Duration, Instant}};
use egui::{Align, Align2, Color32, CornerRadius, Frame, Id, Layout, Margin, Order, RichText, Sense, Shadow, Stroke, Vec2, vec2};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;
use rustudio_engine::{theme, ti};
use crate::mesh_export::{MeshExporter, ObjExporter, GltfExporter};

const CANCELLED: &str = "Export cancelled";
const LONG_JOB: Duration = Duration::from_secs(1);
const AUTO_DISMISS: Duration = Duration::from_secs(5);
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Format { Obj, Gltf, Roblox, Bundle }
impl Format {
    fn label(self) -> &'static str { match self { Self::Obj => "OBJ", Self::Gltf => "glTF / GLB", Self::Roblox => "Roblox model", Self::Bundle => "Model and assets" } }
}
#[derive(Clone)]
struct Progress { label: String, fraction: Option<f32>, detail: String }
struct Report { message: String, skipped: usize }
enum Event { Progress(Progress), Finished(Result<Report, String>) }
struct Reporter {
    tx: mpsc::Sender<Event>, ctx: egui::Context, cancel: Arc<AtomicBool>,
    last: Option<Instant>, progress: Progress,
}
thread_local! { static REPORTER: RefCell<Option<Reporter>> = const { RefCell::new(None) }; }

pub(crate) fn check() -> Result<(), String> {
    REPORTER.with(|slot| {
        if slot.borrow().as_ref().is_some_and(|r| r.cancel.load(Ordering::Relaxed)) { Err(CANCELLED.into()) } else { Ok(()) }
    })
}
fn due() -> bool {
    REPORTER.with(|s| s.borrow().as_ref().is_some_and(|r| r.last.is_none_or(|last| last.elapsed() >= Duration::from_millis(50))))
}
fn publish(r: &mut Reporter, force: bool) {
    let now = Instant::now();
    if force || r.last.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(50)) {
        let _ = r.tx.send(Event::Progress(r.progress.clone()));
        r.last = Some(now);
        r.ctx.request_repaint();
    }
}
pub(crate) fn phase(label: &str, detail: &str) {
    REPORTER.with(|s| if let Some(r) = s.borrow_mut().as_mut() {
        let changed = r.last.is_none();
        r.progress = Progress { label: label.into(), fraction: None, detail: detail.into() };
        publish(r, changed);
    });
}
pub(crate) fn item(label: &str, detail: &str, done: usize, total: usize) {
    REPORTER.with(|s| if let Some(r) = s.borrow_mut().as_mut() {
        r.progress = Progress { label: label.into(), fraction: (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0)), detail: format!("{detail} ({done}/{total})") };
        publish(r, false);
    });
}
pub(crate) fn active() -> bool { REPORTER.with(|s| s.borrow().is_some()) }

/// Bounded writes make cancellation effective during large output files, not
/// just between objects. The caller owns the temporary file and its cleanup.
pub(crate) struct CancelWriter<W> { inner: W, label: String, written: usize, total: Option<usize> }
impl<W> CancelWriter<W> {
    pub(crate) fn new(inner: W, label: String, total: Option<usize>) -> Self {
        if let Some(total) = total { item("Writing bytes", &label, 0, total); }
        else { phase("Writing", &label); }
        Self { inner, label, written: 0, total }
    }
}
impl<W: Write> Write for CancelWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        check().map_err(io::Error::other)?;
        let n = self.inner.write(&buf[..buf.len().min(CHUNK)])?;
        self.written = self.written.saturating_add(n);
        if due() {
            if let Some(total) = self.total { item("Writing bytes", &self.label, self.written, total); }
            else { phase("Writing", &format!("{} — {} bytes", self.label, self.written)); }
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> { check().map_err(io::Error::other)?; self.inner.flush() }
}

// Use the existing Roblox serializers, with identical root selection and
// extension semantics, but stream to a temporary file instead of truncating
// the destination. No format or plugin API change.
fn roblox(doc: &Document, roots: &[Ref], path: &Path) -> Result<Report, String> {
    check()?;
    let roots = doc.top_level(roots);
    phase("Serializing Roblox model", "Preparing model data");
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (temp, mut file) = loop {
        check()?;
        let p = path.with_file_name(format!(".rustudio_model_{}_{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        match OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(f) => break (p, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    };
    struct Cleanup(PathBuf);
    impl Drop for Cleanup { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }
    let _cleanup = Cleanup(temp.clone());
    {
        let mut out = io::BufWriter::with_capacity(CHUNK, CancelWriter::new(&mut file, path.display().to_string(), None));
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rbxmx")) {
            rustudio_core::doc::xml_to_writer(&doc.dom, &roots, &mut out)?;
        } else {
            rustudio_core::doc::binary_to_writer(&mut out, &doc.dom, &roots).map_err(|e| e.to_string())?;
        }
        out.flush().map_err(|e| e.to_string())?;
    }
    check()?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    check()?;
    fs::rename(&temp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Report { message: format!("Saved to '{}'", path.display()), skipped: 0 })
}

struct Job {
    rx: mpsc::Receiver<Event>,
    cancel: Arc<AtomicBool>,
    progress: Progress,
    format: Format,
    result: Option<Result<(), String>>,
    dismiss_elapsed: Duration,
    last_tick: Option<Instant>,
}
#[derive(Default)]
pub(crate) struct ExportJobs { job: Option<Job> }
impl ExportJobs {
    pub(crate) fn busy(&self) -> bool { self.job.as_ref().is_some_and(|j| j.result.is_none()) }
    pub(crate) fn start(&mut self, doc: &Document, roots: Vec<Ref>, path: PathBuf, format: Format, ctx: egui::Context) -> Result<(), String> {
        if self.busy() { return Err("An export is already running".into()); }
        // WeakDom::clone keeps IDs and the shared property maps. Taking the
        // snapshot on the editor thread is required for a consistent revision.
        let dom = doc.dom.clone();
        let doc_path = doc.path.clone();
        let kind = doc.kind;
        let cloud = doc.cloud.clone();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let initial = Progress { label: "Preparing export".into(), fraction: None, detail: path.display().to_string() };
        let progress = initial.clone();
        std::thread::Builder::new().name("rustudio-export".into()).spawn(move || {
            REPORTER.with(|s| *s.borrow_mut() = Some(Reporter { tx: tx.clone(), ctx: ctx.clone(), cancel: worker_cancel.clone(), last: None, progress }));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check()?;
                let mut snapshot = Document::from_weak_dom(dom);
                snapshot.path = doc_path; snapshot.kind = kind; snapshot.cloud = cloud;
                let scale = |key| std::env::var(key).ok().map(|s| s.parse::<f32>().unwrap_or(f32::NAN)).unwrap_or(0.28);
                let report = match format {
                    Format::Obj => (ObjExporter { meters_per_stud: scale("RUSTUDIO_OBJ_METERS_PER_STUD") }).export(&snapshot, &roots, &path),
                    Format::Gltf => (GltfExporter { meters_per_stud: scale("RUSTUDIO_GLTF_METERS_PER_STUD") }).export(&snapshot, &roots, &path),
                    Format::Bundle => {
                        let bundle = crate::asset_bundle::build(&snapshot, &roots)?;
                        crate::mesh_export::write_atomic(&path, &bundle.bytes)?;
                        return Ok(Report { message: bundle.summary(&path.display().to_string()), skipped: 0 });
                    }
                    Format::Roblox => return roblox(&snapshot, &roots, &path),
                }?;
                Ok(Report { message: format!("Exported {} objects to {}", report.count, report.path.display()), skipped: report.skipped })
            })).unwrap_or_else(|_| Err("Export worker panicked".into()));
            // A completed atomic rename wins over a late cancellation request.
            let result = result.map_err(|e| if worker_cancel.load(Ordering::Relaxed) { CANCELLED.into() } else { e });
            REPORTER.with(|s| *s.borrow_mut() = None);
            let _ = tx.send(Event::Finished(result));
            ctx.request_repaint();
        }).map_err(|e| format!("Unable to start export worker: {e}"))?;
        self.job = Some(Job {
            rx,
            cancel,
            progress: initial,
            format,
            result: None,
            dismiss_elapsed: Duration::ZERO,
            last_tick: None,
        });
        Ok(())
    }
    pub(crate) fn poll(&mut self, ctx: &egui::Context) -> Option<Result<(String, usize), String>> {
        let job = self.job.as_mut()?;
        if job.result.is_some() { return None; }
        loop {
            match job.rx.try_recv() {
                Ok(Event::Progress(p)) => job.progress = p,
                Ok(Event::Finished(result)) => {
                    if let Ok(report) = &result { job.progress.detail = report.message.clone(); }
                    job.result = Some(result.as_ref().map(|_| ()).map_err(|e| e.clone()));
                    job.dismiss_elapsed = Duration::ZERO;
                    job.last_tick = Some(Instant::now());
                    return Some(result.map(|r| (r.message, r.skipped)));
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let error = "Export worker disconnected".to_owned();
                    job.result = Some(Err(error.clone()));
                    return Some(Err(error));
                }
            }
        }
        ctx.request_repaint_after(LONG_JOB);
        None
    }

    fn paint_icon(ui: &mut egui::Ui, name: &str, size: f32, color: Color32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let has_tabler = ui.ctx().fonts(|f| {
            f.definitions()
                .families
                .contains_key(&egui::FontFamily::Name("tabler".into()))
        });
        if has_tabler {
            ti::paint(ui.painter(), rect, name, color);
        } else {
            ui.painter().circle_filled(rect.center(), size * 0.32, color);
        }
    }

    fn close_button(ui: &mut egui::Ui) -> bool {
        let (rect, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(rect, 4.0, theme::hover_bg());
        }
        let col = if resp.hovered() { theme::text() } else { theme::text_dim() };
        let has_tabler = ui.ctx().fonts(|f| {
            f.definitions()
                .families
                .contains_key(&egui::FontFamily::Name("tabler".into()))
        });
        if has_tabler {
            ti::paint(ui.painter(), rect.shrink(3.5), "x", col);
        } else {
            let r = rect.shrink(6.0);
            let s = Stroke::new(1.5, col);
            ui.painter().line_segment([r.left_top(), r.right_bottom()], s);
            ui.painter().line_segment([r.right_top(), r.left_bottom()], s);
        }
        resp.on_hover_text("Dismiss").clicked()
    }

    fn card_body(job: &Job, ui: &mut egui::Ui, remaining_frac: Option<f32>) -> bool {
        let cancelling = job.cancel.load(Ordering::Relaxed);
        let mut dismiss = false;
        let (icon_name, accent, title) = match &job.result {
            Some(Ok(())) => (
                Some("circle-check"),
                theme::success(),
                format!("{} exported", job.format.label()),
            ),
            Some(Err(e)) if e == CANCELLED => (
                Some("circle-x"),
                theme::text_dim(),
                CANCELLED.to_string(),
            ),
            Some(Err(_)) => (
                Some("alert-circle"),
                theme::error(),
                format!("{} export failed", job.format.label()),
            ),
            None => (
                None,
                theme::accent(),
                if cancelling {
                    "Cancelling export…".to_string()
                } else {
                    format!("Exporting {}…", job.format.label())
                },
            ),
        };

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.vertical(|ui| {
                ui.add_space(1.0);
                if let Some(icon) = icon_name {
                    Self::paint_icon(ui, icon, 17.0, accent);
                } else {
                    ui.add(egui::Spinner::new().size(15.0).color(accent));
                }
            });

            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&title).size(12.5).strong().color(theme::text()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if job.result.is_some() {
                            if Self::close_button(ui) {
                                dismiss = true;
                            }
                        } else if ui
                            .add_enabled(
                                !cancelling,
                                egui::Button::new(RichText::new("Cancel").size(11.0))
                                    .min_size(vec2(48.0, 20.0)),
                            )
                            .clicked()
                        {
                            job.cancel.store(true, Ordering::Relaxed);
                            ui.ctx().request_repaint();
                        }
                    });
                });

                match &job.result {
                    Some(Ok(())) => {
                        let detail = job.progress.detail.trim();
                        if !detail.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(detail).size(11.5).color(theme::text_dim()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(detail);
                        }
                    }
                    Some(Err(e)) if e != CANCELLED => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(e).size(11.5).color(theme::error()),
                            )
                            .wrap(),
                        );
                    }
                    Some(Err(_)) => {}
                    None => {
                        let sub = if job.progress.detail.is_empty() {
                            job.progress.label.as_str()
                        } else {
                            job.progress.detail.as_str()
                        };
                        ui.add(
                            egui::Label::new(RichText::new(sub).size(11.5).color(theme::text_dim()))
                                .truncate(),
                        )
                        .on_hover_text(sub);
                        if let Some(f) = job.progress.fraction {
                            ui.add_space(2.0);
                            ui.add(
                                egui::ProgressBar::new(f)
                                    .desired_height(5.0)
                                    .corner_radius(3)
                                    .fill(theme::accent()),
                            );
                        }
                    }
                }
            });
        });

        // Subtle countdown hairline along the bottom for auto-dismissing toasts.
        if let Some(frac) = remaining_frac {
            ui.add_space(6.0);
            let (bar_rect, _) = ui.allocate_exact_size(
                vec2(ui.available_width().max(1.0), 2.0),
                Sense::hover(),
            );
            let p = ui.painter();
            p.rect_filled(bar_rect, 1.0, theme::divider().gamma_multiply(0.55));
            let fill_rect = egui::Rect::from_min_size(
                bar_rect.min,
                vec2(bar_rect.width() * frac.clamp(0.0, 1.0), bar_rect.height()),
            );
            p.rect_filled(fill_rect, 1.0, accent.gamma_multiply(0.8));
        }

        dismiss
    }

    /// Floating bottom-right toast for export progress and completion. Never docks
    /// or shifts the workspace layout, and auto-dismisses after 5s on success/cancel
    /// (pausing while hovered). Errors stay visible until explicitly dismissed.
    pub(crate) fn toast(&mut self, ctx: &egui::Context) {
        let Some(job) = self.job.as_mut() else { return; };
        let auto_dismiss = matches!(&job.result, Some(Ok(())))
            || matches!(&job.result, Some(Err(e)) if e == CANCELLED);
        let remaining_frac = if auto_dismiss {
            let rem = AUTO_DISMISS.saturating_sub(job.dismiss_elapsed);
            Some(rem.as_secs_f32() / AUTO_DISMISS.as_secs_f32())
        } else {
            None
        };

        let border_col = match &job.result {
            Some(Ok(())) => theme::success().gamma_multiply(0.45),
            Some(Err(e)) if e != CANCELLED => theme::error().gamma_multiply(0.6),
            _ => theme::divider(),
        };
        let card_w = (ctx.content_rect().width() - 28.0).clamp(220.0, 340.0);

        let mut dismiss = false;
        let area_resp = egui::Area::new(Id::new("export_progress_toast"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -34.0))
            .interactable(true)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(theme::panel())
                    .stroke(Stroke::new(1.0, border_col))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 9))
                    .shadow(Shadow {
                        offset: [0, 4],
                        blur: 14,
                        spread: 0,
                        color: Color32::from_black_alpha(if theme::is_dark() { 110 } else { 45 }),
                    })
                    .show(ui, |ui| {
                        ui.set_width(card_w);
                        dismiss = Self::card_body(job, ui, remaining_frac);
                    });
            });

        let hovered = area_resp.response.hovered() || area_resp.response.contains_pointer();
        if auto_dismiss {
            let now = Instant::now();
            if let Some(prev) = job.last_tick {
                if !hovered {
                    job.dismiss_elapsed = job.dismiss_elapsed.saturating_add(now.saturating_duration_since(prev));
                }
            }
            job.last_tick = Some(now);
            if job.dismiss_elapsed >= AUTO_DISMISS {
                dismiss = true;
            } else if !hovered {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }

        if dismiss {
            self.job = None;
        }
    }

    pub(crate) fn modal(&mut self, ctx: &egui::Context, force: bool) {
        if !force {
            self.toast(ctx);
            return;
        }
        let Some(job) = self.job.as_ref() else { return; };
        let response = egui::Modal::new(Id::new("export_progress")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(240.0, 340.0));
            Self::card_body(job, ui, None)
        });
        if response.inner { self.job = None; }
    }
}
impl Drop for ExportJobs {
    fn drop(&mut self) { if let Some(job) = &self.job { job.cancel.store(true, Ordering::Relaxed); } }
}

#[cfg(test)]
pub(crate) fn with_test_reporter<T>(cancel: Arc<AtomicBool>, f: impl FnOnce() -> T) -> T {
    let (tx, _rx) = mpsc::channel();
    REPORTER.with(|s| *s.borrow_mut() = Some(Reporter { tx, ctx: egui::Context::default(), cancel, last: None, progress: Progress { label: String::new(), fraction: None, detail: String::new() } }));
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { REPORTER.with(|s| *s.borrow_mut() = None); } }
    let _reset = Reset;
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn export_writer_checks_cancel_between_chunks() {
        let cancel = Arc::new(AtomicBool::new(false));
        with_test_reporter(cancel.clone(), || {
            let mut data = Vec::new();
            let mut writer = CancelWriter::new(&mut data, "test".into(), Some(CHUNK * 2));
            assert_eq!(writer.write(&vec![1; CHUNK * 2]).unwrap(), CHUNK);
            cancel.store(true, Ordering::Relaxed);
            assert!(writer.write_all(b"not written").is_err());
            drop(writer);
            assert_eq!(data.len(), CHUNK);
        });
    }
    #[test] fn export_roblox_model_cancel_does_not_replace_destination() {
        let path = std::env::temp_dir().join(format!("rustudio-export-cancel-{}-{}.rbxmx", std::process::id(), rbx_dom_weak::types::Ref::new()));
        fs::write(&path, b"existing").unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let doc = Document::empty();
        with_test_reporter(cancel, || assert!(roblox(&doc, &[], &path).is_err()));
        assert_eq!(fs::read(&path).unwrap(), b"existing");
        fs::remove_file(path).unwrap();
    }

    #[test] fn export_toast_renders_and_auto_dismisses_on_success_only() {
        let ctx = egui::Context::default();
        let (_tx, rx) = mpsc::channel();
        let mut jobs = ExportJobs {
            job: Some(Job {
                rx,
                cancel: Arc::new(AtomicBool::new(false)),
                progress: Progress {
                    label: "Exported".into(),
                    fraction: None,
                    detail: "Saved to '/tmp/noob.rbxm'".into(),
                },
                format: Format::Roblox,
                result: Some(Ok(())),
                dismiss_elapsed: Duration::from_secs(0),
                last_tick: None,
            }),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            jobs.toast(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(jobs.job.is_some(), "toast stays visible before AUTO_DISMISS");

        jobs.job.as_mut().unwrap().dismiss_elapsed = AUTO_DISMISS;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            jobs.toast(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(jobs.job.is_none(), "success toast auto-dismisses after AUTO_DISMISS");

        let (_tx2, rx2) = mpsc::channel();
        let mut err_jobs = ExportJobs {
            job: Some(Job {
                rx: rx2,
                cancel: Arc::new(AtomicBool::new(false)),
                progress: Progress {
                    label: String::new(),
                    fraction: None,
                    detail: String::new(),
                },
                format: Format::Roblox,
                result: Some(Err("Permission denied".into())),
                dismiss_elapsed: AUTO_DISMISS + Duration::from_secs(10),
                last_tick: None,
            }),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            err_jobs.toast(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(err_jobs.job.is_some(), "error toast stays visible until manually dismissed");
    }
}
